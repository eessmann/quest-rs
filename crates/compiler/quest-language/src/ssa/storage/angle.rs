//! Angle operands for coherent instructions, phase terms and exact captures.
use super::{
	Error, Reader, Result, Writer,
	io::{Budget, Output, bytes},
};
use crate::{
	angle::{Angle, AngleExpr},
	rational::RBig,
	semantic::retained::sum,
	symbolic::{
		Expr, Owner, Symbol,
		storage::{Kind, Source},
	},
};
use dashu_base::BitTest;
use dashu_int::IBig;
use std::collections::BTreeMap;

use crate::ssa::RoutineProgram;
const ROOT: u8 = 0;
const PARAMETER: u8 = 8;
const SUM: u8 = 9;
const SCALE: u8 = 10;
const OPEN: u8 = 11;
const PI: u8 = 1;
const NEGATIVE: u8 = 2;
const AFFINE: u8 = 3;
const RADIANS: u8 = 4;
const OPAQUE: u8 = 5;
const NEGATED_OPAQUE: u8 = 6;
const CLOSED: u8 = 7;

fn invalid(_: impl std::fmt::Display) -> Error {
	Error::invalid("invalid stored angle")
}

impl<W: Output> Writer<'_, W> {
	pub(crate) fn integer(&mut self, value: &IBig) -> Result<()> {
		// Converting the integer and hashing its bytes are separate linear passes.
		if self.comparing() {
			self.budget.work(value.bit_len().div_ceil(64).max(1))?;
		}
		let scratch = bytes::<[u8; 4]>(value.bit_len().div_ceil(8).saturating_add(32))?;
		self.budget.reserve(scratch)?;
		let data = value.to_le_bytes();
		self.index(data.len())?;
		self.bytes(&data)?;
		drop(data);
		self.budget.release(scratch);
		Ok(())
	}
	fn ratio(&mut self, value: &RBig) -> Result<()> {
		self.integer(value.numerator())?;
		let bits = value.denominator().bit_len();
		if self.comparing() {
			// Charge the copy before converting the unsigned denominator.
			self.budget.work(bits.div_ceil(64).max(1))?;
		}
		let den = bytes::<[u8; 2]>(bits.div_ceil(8).saturating_add(32))?;
		self.budget.reserve(den)?;
		self.integer(&value.denominator().clone().into())?;
		self.budget.release(den);
		Ok(())
	}
}
impl Reader<'_> {
	pub(crate) fn integer(&mut self) -> Result<IBig> {
		let len = self.index()?;
		let cap = quest_mathcore::exact::Limits::default().max_coefficient_bits;
		if u64::try_from(len).unwrap_or(u64::MAX) > cap.div_ceil(8).saturating_add(1) {
			return Err(Error::budget("angle coefficient width"));
		}
		let data = self.bytes(len)?;
		let limbs = len.div_ceil(8).max(1);
		self.budget.work(limbs.saturating_mul(limbs))?;
		self.budget
			.reserve(bytes::<[u8; 4]>(len.saturating_add(32))?)?;
		let value = IBig::from_le_bytes(data);
		if u64::try_from(value.bit_len()).unwrap_or(u64::MAX) > cap {
			return Err(Error::budget("angle coefficient width"));
		}
		if &*value.to_le_bytes() != data {
			return Err(Error::invalid("noncanonical integer"));
		}
		Ok(value)
	}
	fn ratio(&mut self) -> Result<RBig> {
		let num = self.integer()?;
		let den = self.integer()?;
		if den <= IBig::ZERO {
			return Err(Error::invalid("angle denominator"));
		}
		self.budget.check(256 * 1024)?;
		let value = RBig::from_parts_signed(num.clone(), den.clone());
		if *value.numerator() != num || IBig::from(value.denominator().clone()) != den {
			return Err(Error::invalid("noncanonical rational"));
		}
		Ok(value)
	}
}

// A source stays borrowed for the lifetime of the writer. Addresses serve
// only as in-memory lookup keys and cannot be recycled during a write.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Key<'p>(*const Source, usize, std::marker::PhantomData<&'p Source>);
impl<'p> Key<'p> {
	const fn new(source: &'p Source, scope: usize) -> Self {
		// Closed subexpressions can be shared across tables and banks.
		let scope = if source.has_parameters() { scope } else { 0 };
		Self(std::ptr::from_ref(source), scope, std::marker::PhantomData)
	}
}
#[derive(Clone, Copy)]
enum Parameters<'a> {
	Closed,
	Formals(&'a RoutineProgram),
	Caller(u64),
}

impl<'p, W: Output> Writer<'p, W> {
	/// A finite call has its own parameter namespace. The borrowed source
	/// nodes (including cancelled terms) stay live across the whole group.
	pub(crate) fn actuals(&mut self, owner: u64, angles: &'p [Angle]) -> Result<()> {
		self.identity(super::Identity::Owner(owner))?;
		let table = self.formal_scope;
		// Zero is never an SSA formal scope. Finite nodes already retain
		// their owner, so repeated uses of the same source can share.
		self.formal_scope = 0;
		let result = self.list(angles, |w, angle| {
			w.write_source(angle, Parameters::Caller(owner))
		});
		self.formal_scope = table;
		result
	}

	pub fn closed(&mut self, angle: &'p Angle) -> Result<()> {
		self.write_source(angle, Parameters::Closed)
	}
	pub fn expression(&mut self, angle: &'p Angle, table: &RoutineProgram) -> Result<()> {
		self.write_source(angle, Parameters::Formals(table))
	}
	fn write_source(&mut self, angle: &'p Angle, scope: Parameters<'_>) -> Result<()> {
		self.budget.work(1)?;
		let expr = match angle.expression() {
			AngleExpr::Opaque(value) => {
				self.tag(OPAQUE)?;
				return self.word(value.to_bits());
			}
			AngleExpr::Negative(inner) => {
				let AngleExpr::Opaque(value) = **inner else {
					return Err(Error::invalid("invalid opaque source"));
				};
				self.tag(NEGATED_OPAQUE)?;
				if self.first_allocation(inner.as_ref())? {
					self.word(value.to_bits())?;
				}
				return Ok(());
			}
			AngleExpr::Symbolic(expr) => expr,
		};
		self.budget.work(expr.source_node_count())?;
		if expr.has_source_parameters() {
			if matches!(scope, Parameters::Closed) {
				return Err(Error::invalid("open angle capture"));
			}
			self.tag(OPEN)?;
		} else {
			self.tag(CLOSED)?;
			// Only the persisted record needs a replay value for the loader.
			// Compare the checked source directly, including all coefficients.
			if self.comparing() {
				self.flag(expr.negative_exact_zero())?;
			} else {
				self.budget.check(replay_bytes(expr, &self.budget)?)?;
				self.word(angle.evaluate(&BTreeMap::new()).map_err(invalid)?.to_bits())?;
			}
		}
		// A wrapper and its source DAG can have different sharing. Keep
		// the formal references scoped independently to the current table.
		self.first_allocation(expr.as_ref())?;
		// Iterative postorder. A shared subtree already has its ordinal
		// when encountered through a second edge or in a later operand.
		let mut stack = Vec::new();
		self.budget.grow(&mut stack, 1)?;
		stack.push((expr.source(), false));
		while let Some((source, ready)) = stack.pop() {
			let key = Key::new(source, self.formal_scope);
			if self.ordinals.contains_key(&key) {
				continue;
			}
			if !ready {
				self.budget.grow(&mut stack, 3)?;
				stack.push((source, true));
				match &source.kind {
					Kind::Negative(child) | Kind::Scale(child, _) => stack.push((child, false)),
					Kind::Sum(left, right) => {
						stack.push((right, false));
						stack.push((left, false));
					}
					_ => {}
				}
				continue;
			}
			// Formal references are local to each checked edition. Preserve
			// sharing of the underlying immutable nodes across those editions
			// separately, including leaves below distinct angle wrappers.
			if self.comparing() && source.has_parameters() {
				self.tag(OPEN)?;
				self.first_allocation(source)?;
			}
			self.node(source, scope)?;
			self.budget
				.tree_entry::<Key<'p>, usize>(self.ordinals.len())?;
			self.ordinals.insert(key, self.ordinals.len());
		}
		self.budget
			.release(bytes::<(&Source, bool)>(stack.capacity())?);
		self.tag(ROOT)?;
		self.reference(expr.source())
	}
	fn reference(&mut self, source: &'p Source) -> Result<()> {
		self.index(
			*self
				.ordinals
				.get(&Key::new(source, self.formal_scope))
				.ok_or_else(|| Error::invalid("missing source ordinal"))?,
		)
	}
	fn node(&mut self, source: &'p Source, scope: Parameters<'_>) -> Result<()> {
		match &source.kind {
			Kind::Pi(value) => {
				self.tag(PI)?;
				self.ratio(value)
			}
			Kind::Radians(value) => {
				self.tag(RADIANS)?;
				self.ratio(value)
			}
			Kind::Affine(r, p) => {
				self.tag(AFFINE)?;
				self.ratio(r)?;
				self.ratio(p)
			}
			Kind::Negative(child) => {
				self.tag(NEGATIVE)?;
				self.reference(child)
			}
			Kind::Scale(child, multiple) => {
				self.tag(SCALE)?;
				self.reference(child)?;
				self.ratio(multiple)
			}
			Kind::Sum(left, right) => {
				self.tag(SUM)?;
				self.reference(left)?;
				self.reference(right)
			}
			Kind::Parameter(symbol) => {
				let index = usize::try_from(symbol.index()).map_err(invalid)?;
				let valid = match scope {
					Parameters::Closed => false,
					Parameters::Formals(p) => {
						p.angle_owner == symbol.owner().id() && index < p.slots.len()
					}
					Parameters::Caller(owner) => owner == symbol.owner().id(),
				};
				if !valid {
					return Err(Error::invalid("unknown angle parameter"));
				}
				self.tag(PARAMETER)?;
				self.index(index)
			}
		}
	}
}

fn replay_bytes(expr: &Expr, budget: &Budget) -> Result<usize> {
	let nodes = expr.source_node_count().max(2);
	budget.check(bytes::<[usize; 2]>(nodes)?)?;
	let heap = expr.retained_bytes().map_err(invalid)?;
	// Include independent replay, exact conversion temporaries and
	// transient maps for cancelled terms no longer in the final summary.
	sum([
		bytes::<[u8; 4]>(heap)?,
		bytes::<[u8; 512]>(nodes)?,
		256 * 1024,
	])
}

pub(super) struct Node {
	expr: Expr,
	used: bool,
	replay_work: usize,
}

// Upper bounds before normalization. A sum can add one carry bit
// and terms can only disappear during normalization.
#[derive(Clone, Copy)]
struct Shape {
	bits: usize,
	terms: usize,
}

impl Shape {
	fn ratio(value: &RBig) -> Self {
		Self {
			bits: value
				.numerator()
				.bit_len()
				.max(value.denominator().bit_len()),
			terms: 0,
		}
	}
	fn expr(value: &Expr) -> Self {
		let mut bits = Self::ratio(value.constant())
			.bits
			.max(Self::ratio(value.pi_coefficient()).bits);
		let mut terms = 0usize;
		for (_, c) in value.terms() {
			terms = terms.saturating_add(1);
			bits = bits.max(Self::ratio(c).bits);
		}
		Self { bits, terms }
	}
	fn combined(self, right: Self) -> Result<Self> {
		Ok(Self {
			bits: sum([self.bits, right.bits, 1])?,
			terms: sum([self.terms, right.terms])?,
		})
	}
	fn admit(self, budget: &mut Budget) -> Result<usize> {
		let count = sum([self.terms, 2])?;
		let limbs = self.bits.div_ceil(64).max(1);
		let work = count
			.checked_mul(limbs.saturating_mul(limbs))
			.ok_or_else(|| Error::budget("angle arithmetic"))?;
		budget.work(work)?;
		// Both the affine engine and the replay summary retain coefficients.
		// Allow for a source leaf, B-tree nodes, spare vector capacity and
		// two signed integers per coefficient in each copy.
		let coefficient = bytes::<[u8; 128]>(limbs)?;
		let retained = sum([
			1024,
			bytes::<[u8; 768]>(self.terms)?,
			count
				.checked_mul(coefficient)
				.ok_or_else(|| Error::budget("angle storage"))?,
		])?;
		budget.reserve(retained)?;
		budget.check(sum([bytes::<[u8; 4]>(retained)?, 256 * 1024])?)?;
		Ok(work)
	}
}

impl Reader<'_> {
	pub fn closed(&mut self) -> Result<Angle> {
		self.read_source(None)
	}
	pub fn expression(&mut self, table: &RoutineProgram) -> Result<Angle> {
		self.read_source(Some(table))
	}
	fn read_source(&mut self, table: Option<&RoutineProgram>) -> Result<Angle> {
		self.budget.work(1)?;
		let bits = match self.tag()? {
			OPAQUE => return Angle::radians(f64::from_bits(self.word()?)).map_err(invalid),
			NEGATED_OPAQUE => {
				self.budget
					.reserve(sum([size_of::<AngleExpr>(), size_of::<[usize; 2]>()])?)?;
				return Angle::radians(f64::from_bits(self.word()?))
					.and_then(|value| value.negated())
					.map_err(invalid);
			}
			CLOSED => Some(self.word()?),
			OPEN if table.is_some() => None,
			_ => return Err(Error::invalid("unknown angle tag")),
		};
		let first = self.nodes.len();
		let (expr, work) = loop {
			let tag = self.tag()?;
			if tag == ROOT {
				break self.reference()?;
			}
			self.budget.work(1)?;
			let (expr, replay_work) = self.node(tag, table)?;
			self.budget.grow(&mut self.nodes, 1)?;
			self.nodes.push(Node {
				expr,
				used: false,
				replay_work,
			});
		};
		if self.nodes.iter().skip(first).any(|node| !node.used) {
			return Err(Error::invalid("unused angle source"));
		}
		// Replaying a shared node follows every incoming edge, even if its
		// result cancels. Charge those operations before traversing the source.
		self.budget.work(work)?;
		self.budget.reserve(sum([
			size_of::<crate::angle::SymbolicAngle>(),
			size_of::<[usize; 2]>(),
		])?)?;
		self.budget.check(replay_bytes(&expr, &self.budget)?)?;
		match bits {
			Some(bits) => Angle::restored_constant(expr, bits).map_err(invalid),
			None => Angle::restored_parameterized(
				expr,
				table
					.ok_or_else(|| Error::invalid("open capture"))?
					.angle_owner,
			)
			.map_err(invalid),
		}
	}
	// Only preceding nodes are available. Self, forward and cyclic
	// references therefore fail before any child is dereferenced.
	fn reference(&mut self) -> Result<(Expr, usize)> {
		let ordinal = self.index()?;
		let node = self
			.nodes
			.get_mut(ordinal)
			.ok_or_else(|| Error::invalid("unknown source ordinal"))?;
		node.used = true;
		Ok((node.expr.clone(), node.replay_work))
	}
	fn node(&mut self, tag: u8, table: Option<&RoutineProgram>) -> Result<(Expr, usize)> {
		let (expr, work) = match tag {
			PI | RADIANS => {
				let value = self.ratio()?;
				let work = Shape::ratio(&value).admit(&mut self.budget)?;
				(
					if tag == PI {
						Expr::pi(value)
					} else {
						Expr::radians(value)
					},
					work,
				)
			}
			AFFINE => {
				let radians = self.ratio()?;
				let pi = self.ratio()?;
				let work = Shape {
					terms: 0,
					bits: Shape::ratio(&radians).bits.max(Shape::ratio(&pi).bits),
				}
				.admit(&mut self.budget)?;
				(Expr::affine(radians, pi), work)
			}
			NEGATIVE => {
				let (child, prior) = self.reference()?;
				if matches!(child.source().kind, Kind::Negative(_)) {
					return Err(Error::invalid("redundant source negation"));
				}
				let work = Shape::expr(&child).admit(&mut self.budget)?;
				(child.neg(), sum([prior, work])?)
			}
			SCALE => {
				let (child, prior) = self.reference()?;
				let multiple = self.ratio()?;
				let work = Shape::expr(&child)
					.combined(Shape::ratio(&multiple))?
					.admit(&mut self.budget)?;
				(
					child.scale_ratio(
						multiple.numerator().clone(),
						multiple.denominator().clone().into(),
					),
					sum([prior, work])?,
				)
			}
			SUM => {
				let (left, a) = self.reference()?;
				let (right, b) = self.reference()?;
				let work = Shape::expr(&left)
					.combined(Shape::expr(&right))?
					.admit(&mut self.budget)?;
				(left.add(&right), sum([a, b, work])?)
			}
			PARAMETER => {
				let index = self.index()?;
				let program = table
					.filter(|p| index < p.slots.len())
					.ok_or_else(|| Error::invalid("unknown formal slot"))?;
				let work = Shape { terms: 1, bits: 1 }.admit(&mut self.budget)?;
				let id = program.angle_parameter(program.slot_id(index))?;
				(
					Expr::parameter(Symbol::new(
						Owner::new(id.owner()),
						u64::try_from(id.index()).map_err(invalid)?,
					)),
					work,
				)
			}
			_ => return Err(Error::invalid("unknown source tag")),
		};
		Ok((expr.map_err(invalid)?, work))
	}
}

use crate::BoundAngleTarget as Target;
const ABSENT: u8 = 0;
const DYADIC: u8 = 1;
const RATIONAL_PI: u8 = 2;
const AFFINE_PI: u8 = 3;

impl<W: Output> Writer<'_, W> {
	pub fn bound(&mut self, radians: f64, target: Option<&Target>) -> Result<()> {
		self.budget.work(1)?;
		self.word(radians.to_bits())?;
		match target {
			None => self.tag(ABSENT),
			Some(Target::DyadicRadians { bits }) => {
				self.tag(DYADIC)?;
				self.word(*bits)
			}
			Some(Target::RationalPi {
				numerator,
				denominator,
			}) => {
				self.tag(RATIONAL_PI)?;
				self.integer(numerator)?;
				self.integer(denominator)
			}
			Some(Target::AffinePi {
				radians_numerator,
				radians_denominator,
				pi_numerator,
				pi_denominator,
			}) => {
				self.tag(AFFINE_PI)?;
				self.integer(radians_numerator)?;
				self.integer(radians_denominator)?;
				self.integer(pi_numerator)?;
				self.integer(pi_denominator)
			}
		}
	}
}
impl Reader<'_> {
	// Preserve unreduced integer pairs. The independent routine verifier
	// checks the target against these exact execution bits on publication.
	pub fn bound(&mut self) -> Result<(f64, Option<Target>)> {
		self.budget.work(1)?;
		let radians = f64::from_bits(self.word()?);
		let target = match self.tag()? {
			ABSENT => None,
			DYADIC => Some(Target::DyadicRadians { bits: self.word()? }),
			RATIONAL_PI => Some(Target::RationalPi {
				numerator: self.integer()?,
				denominator: self.integer()?,
			}),
			AFFINE_PI => Some(Target::AffinePi {
				radians_numerator: self.integer()?,
				radians_denominator: self.integer()?,
				pi_numerator: self.integer()?,
				pi_denominator: self.integer()?,
			}),
			_ => return Err(Error::invalid("unknown bound target")),
		};
		Ok((radians, target))
	}
}

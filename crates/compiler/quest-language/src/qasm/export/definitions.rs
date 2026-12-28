//! One name per original entry. Record every alias before walking a single
//! edge, so an earlier parent can refer to a later named child.
mod bindings;
use super::{Result, Writer, unsupported};
use crate::{
	angle::AngleExpr,
	quantum::ControlState,
	semantic::template::{Invocation, MacroLocation},
	ssa::{
		self, CoherentBody, CoherentOperation as Op, RoutineAngle, RoutineBinding, RoutineBody,
		RoutineId, RoutineKind,
		bindings::{Action, Site, Target},
	},
	syntax::StatementKind as S,
};
use std::{
	borrow::Cow,
	collections::{HashMap, HashSet},
};

pub(super) struct Definitions<'a> {
	pub source: &'a Invocation,
	aliases: HashMap<&'a str, RoutineId>,
	caller_functions: HashSet<&'a str>,
	names: HashMap<RoutineId, Cow<'a, str>>,
	pub(super) namespace: usize,
}

fn imports(
	source: &Invocation,
) -> impl Iterator<Item = ((&str, Option<crate::SourceSpan>, bool), &RoutineId)> {
	source
		.syntax()
		.statements
		.iter()
		.filter_map(|s| match &s.kind {
			S::Routine {
				name, capture_span, ..
			} => Some((name.as_str(), capture_span.or(s.span), false)),
			S::ProcedureImport { name, .. } => Some((name.as_str(), s.span, true)),
			_ => None,
		})
		.zip(source.declarations())
}
fn locate(
	source: &Invocation,
	span: Option<crate::SourceSpan>,
	mut diagnostic: Box<crate::Diagnostic>,
) -> Box<crate::Diagnostic> {
	diagnostic.occurrence = span;
	diagnostic.sources = source.sources().clone();
	Box::new(MacroLocation::attach(*diagnostic, source.locations()))
}
impl<'a> Definitions<'a> {
	pub fn new(source: &'a Invocation) -> Result<Self> {
		let mut aliases = HashMap::new();
		let mut names = HashMap::new();
		let count = source.declarations().len();
		aliases.try_reserve(count).map_err(super::allocation)?;
		names.try_reserve(count).map_err(super::allocation)?;
		let table = source.verified().program();
		let namespace = namespace(source)?;
		// Calls are resolved in a single function namespace on reimport. Avoid
		// giving an imported gate the spelling of a retained classical builtin.
		let mut builtins = HashSet::new();
		let mut caller_functions = HashSet::new();
		if count != 0 {
			for item in table.blocks.iter().flat_map(|block| &block.instructions) {
				if let ssa::InstructionKind::Builtin { name, .. } = &item.kind {
					builtins.try_reserve(1).map_err(super::allocation)?;
					builtins.insert(name.as_str());
				}
			}
			for statement in &source.syntax().statements {
				if let S::GateDeclaration { name, .. } | S::Subroutine { name, .. } =
					&statement.kind
				{
					caller_functions.try_reserve(1).map_err(super::allocation)?;
					caller_functions.insert(name.as_str());
				}
			}
		}
		for ((name, span, effectful), &id) in imports(source) {
			let kind = table.routine(id).ok_or_else(missing)?.kind;
			if effectful || kind != RoutineKind::Unitary {
				let kind = if effectful || kind == RoutineKind::Effectful {
					"effectful"
				} else {
					"numerical"
				};
				return Err(locate(
					source,
					span,
					unsupported(&format!("routine {name} is {kind}")),
				));
			}
			aliases.insert(name, id);
			// "adjoint" is legal as a variable, but the operation parser
			// always reads it as a modifier. "routine" and "oracle" remain
			// ordinary operation names unless a capture declaration follows.
			if !builtins.contains(name)
				&& name != "adjoint"
				&& Writer::identifier(name)
				&& crate::GateKind::lookup(name).is_none()
			{
				names.entry(id).or_insert(Cow::Borrowed(name));
			}
		}
		Ok(Self {
			source,
			aliases,
			caller_functions,
			names,
			namespace,
		})
	}
	pub fn call_name(&self, name: &str) -> Option<&str> {
		self.names.get(self.aliases.get(name)?).map(AsRef::as_ref)
	}
	pub(super) fn name(&self, id: RoutineId) -> Result<&str> {
		self.names.get(&id).map(AsRef::as_ref).ok_or_else(missing)
	}
	// The verified graph is acyclic. Stack frames borrow child iterators
	// and never store expanded call paths or repeat counts.
	pub fn write(&mut self, w: &mut Writer<'_>) -> Result<()> {
		let mut seen = HashSet::new();
		let mut stack = Vec::new();
		let table = self.source.verified().program();
		for ((alias, span, _), &root) in imports(self.source) {
			let mut next = Some(root);
			loop {
				if let Some(id) = next.take() {
					seen.try_reserve(1).map_err(super::allocation)?;
					if seen.insert(id) {
						self.names.try_reserve(1).map_err(super::allocation)?;
						self.names.entry(id).or_insert_with(|| {
							Cow::Owned(format!("quest_{}_g{}", self.namespace, id.index()))
						});
						let row = table.routine(id).ok_or_else(missing)?;
						let RoutineBody::Coherent(body) = &row.body else {
							return Err(missing());
						};
						let calls = body.instructions.iter().flat_map(|item| {
							item.operation.bindings().map(|binding| binding.routine)
						});
						let checks = body
							.bindings
							.and_then(|id| table.source.get(id.index()))
							.and_then(Option::as_ref)
							.into_iter()
							.flat_map(|source| &source.path)
							.flat_map(|block| &block.steps)
							.filter_map(|step| match step.action {
								Action::Quantum {
									target: Target::Call(child),
									site: Site::Collision(_),
									..
								} => Some(child),
								_ => None,
							});
						stack.try_reserve(1).map_err(super::allocation)?;
						stack.push((row, body, calls.chain(checks)));
					}
				}
				let Some((row, body, children)) = stack.last_mut() else {
					break;
				};
				next = children.next();
				if next.is_none() {
					self.definition(w, row, body, self.name(row.id)?)
						.map_err(|mut error| {
							if matches!(
								error.cause,
								crate::DiagnosticCause::UnsupportedCapability { .. }
							) {
								if row.id != root || self.call_name(alias) != Some(alias) {
									error = unsupported(&format!(
										"routine {alias} ({}): {}",
										row.name, error.message
									));
								}
								return locate(self.source, span, error);
							}
							error
						})?;
					stack.pop();
				}
			}
		}
		Ok(())
	}
	fn definition(
		&self,
		w: &mut Writer<'_>,
		row: &ssa::Routine,
		body: &CoherentBody,
		name: &str,
	) -> Result<()> {
		let (wires, mut operands) = self
			.source
			.verified()
			.coherent_slots(row.id)
			.and_then(|slots| slots.split_at_checked(body.linear_arguments.len().saturating_sub(1)))
			.ok_or_else(missing)?;
		let mut bindings = bindings::Bindings::new(self, name, body)?;
		if let Some(source) = body
			.bindings
			.and_then(|id| self.source.verified().program().source.get(id.index()))
			.and_then(Option::as_ref)
		{
			self.header(w, row, wires, name)?;
			bindings.write(w, body, source, operands)?;
			w.leave();
			return w.push("}\n");
		}
		// One helper lets pow cover the complete compound operation without
		// unrolling it or changing the order of its checked branches.
		let helper = |index| format!("quest_{}_part{}_{index}", self.namespace, row.id.index());
		let mut rest = operands;
		for (index, item) in body.instructions.iter().enumerate() {
			let (actual, tail) = rest
				.split_at_checked(item.linear_operands.len())
				.ok_or_else(missing)?;
			rest = tail;
			if repeated_compound(item) {
				bindings.finish()?;
				self.header(w, row, wires, &helper(index))?;
				self.operation(w, item, actual, &mut bindings)?;
				w.leave();
				w.push("}\n")?;
			}
		}
		self.header(w, row, wires, name)?;
		for (index, item) in body.instructions.iter().enumerate() {
			self.phases(w, body, index, &mut bindings)?;
			let (actual, tail) = operands
				.split_at_checked(item.linear_operands.len())
				.ok_or_else(missing)?;
			operands = tail;
			if repeated_compound(item) {
				Modifiers {
					repeat: item.modifiers.repeat.get(),
					..Modifiers::plain()
				}
				.start(w)?;
				w.push(&helper(index))?;
				self.signature(w, row, wires)?;
				w.push(";\n")?;
				w.leave();
			} else {
				self.operation(w, item, actual, &mut bindings)?;
			}
		}
		self.phases(w, body, body.instructions.len(), &mut bindings)?;
		bindings.finish()?;
		w.leave();
		w.push("}\n")
	}

	fn header(
		&self,
		w: &mut Writer<'_>,
		row: &ssa::Routine,
		wires: &[usize],
		name: &str,
	) -> Result<()> {
		w.enter()?;
		w.push("gate ")?;
		w.name(name)?;
		self.signature(w, row, wires)?;
		w.push(" {\n")
	}
	fn signature(&self, w: &mut Writer<'_>, row: &ssa::Routine, wires: &[usize]) -> Result<()> {
		let mut first = true;
		for id in &row.parameters {
			let slot = self
				.source
				.verified()
				.program()
				.slots
				.get(id.index())
				.ok_or_else(missing)?;
			if matches!(slot.ty, ssa::Type::Scalar(_)) {
				w.push(if first { "(" } else { ", " })?;
				first = false;
				w.push(&format!("quest_{}_a{}", self.namespace, id.index()))?;
			}
		}
		if !first {
			w.push(")")?;
		}
		w.push(" ")?;
		self.wires(w, wires.iter().copied().map(Ok))?;
		Ok(())
	}
	fn operation(
		&self,
		w: &mut Writer<'_>,
		item: &ssa::CoherentInstruction,
		actual: &[usize],
		bindings: &mut bindings::Bindings<'_>,
	) -> Result<()> {
		let name = bindings.name;
		let m = &item.modifiers;
		let (prefix, controls) = actual
			.split_at_checked(
				actual
					.len()
					.checked_sub(m.controls.len())
					.ok_or_else(missing)?,
			)
			.ok_or_else(missing)?;
		let full = Modifiers {
			controls,
			signs: &m.controls,
			adjoint: m.adjoint,
			repeat: if repeated_compound(item) {
				1
			} else {
				m.repeat.get()
			},
			selector: None,
		};
		match &item.operation {
			Op::Gate { gate, angles } => {
				full.start(w)?;
				w.push(gate.definition().name)?;
				self.angles(w, angles, bindings)?;
				self.end(w, full, prefix.iter().copied().map(Ok))
			}
			Op::Call(child) => self.call(w, child, prefix, full, bindings),
			Op::Fence => Err(unsupported(&format!(
				"routine {name} contains a finite scheduling fence"
			))),
			Op::Matrix { .. } => Err(unsupported(&format!(
				"routine {name} contains a numerical matrix"
			))),
			Op::Conjugation { outside, middle } => {
				let outer = Modifiers::plain();
				self.call(w, outside, prefix, outer, bindings)?;
				self.call(w, middle, prefix, full, bindings)?;
				self.call(
					w,
					outside,
					prefix,
					Modifiers {
						adjoint: true,
						..outer
					},
					bindings,
				)
			}
			Op::Select {
				selector,
				zero,
				one,
			} => {
				let slot = *prefix.get(*selector).ok_or_else(missing)?;
				for (positive, arm) in [(false, zero), (true, one)] {
					self.call(
						w,
						arm,
						prefix,
						Modifiers {
							selector: Some((slot, positive)),
							..full
						},
						bindings,
					)?;
				}
				Ok(())
			}
		}
	}
	fn call(
		&self,
		w: &mut Writer<'_>,
		child: &RoutineBinding,
		prefix: &[usize],
		mods: Modifiers<'_>,
		bindings: &mut bindings::Bindings<'_>,
	) -> Result<()> {
		mods.start(w)?;
		w.name(self.name(child.routine)?)?;
		self.angles(w, &child.angles, bindings)?;
		// Constructed definitions run their scalar prologue before
		// entering any child, even when an enclosing repetition is zero.
		bindings.finish()?;
		let targets = child
			.wires
			.iter()
			.map(|&i| prefix.get(i).copied().ok_or_else(missing));
		self.end(w, mods, targets)
	}
	fn end(
		&self,
		w: &mut Writer<'_>,
		mods: Modifiers<'_>,
		targets: impl Iterator<Item = Result<usize>>,
	) -> Result<()> {
		w.push(" ")?;
		self.wires(
			w,
			mods.controls
				.iter()
				.copied()
				.chain(mods.selector.map(|(slot, _)| slot))
				.map(Ok)
				.chain(targets),
		)?;
		w.push(";\n")?;
		w.leave();
		Ok(())
	}
	fn wires(&self, w: &mut Writer<'_>, wires: impl Iterator<Item = Result<usize>>) -> Result<()> {
		for (i, id) in wires.enumerate() {
			let id = id?;
			if i != 0 {
				w.push(", ")?;
			}
			w.push(&format!("quest_{}_q{id}", self.namespace))?;
		}
		Ok(())
	}
	fn phases(
		&self,
		w: &mut Writer<'_>,
		body: &CoherentBody,
		index: usize,
		bindings: &mut bindings::Bindings<'_>,
	) -> Result<()> {
		for term in body.phase_before(index) {
			Modifiers {
				adjoint: term.adjoint,
				repeat: term.repeat.get(),
				..Modifiers::plain()
			}
			.start(w)?;
			w.push("gphase")?;
			self.angles(w, std::slice::from_ref(&term.angle), bindings)?;
			w.push(";\n")?;
			w.leave();
		}
		Ok(())
	}
	fn angles(
		&self,
		w: &mut Writer<'_>,
		angles: &[RoutineAngle],
		bindings: &mut bindings::Bindings<'_>,
	) -> Result<()> {
		let name = bindings.name;
		w.push("(")?;
		for (i, angle) in angles.iter().enumerate() {
			if i != 0 {
				w.push(", ")?;
			}
			w.enter()?;
			match angle {
				RoutineAngle::Bound { radians, .. } => w.radians(*radians)?,
				RoutineAngle::Expression(expression) => {
					if let AngleExpr::Symbolic(expr) = expression.expression()
						&& let Some((symbol, negated)) = expr.signed_parameter_leaf()
					{
						if negated {
							w.push("-")?;
						}
						w.push(&format!("quest_{}_a{}", self.namespace, symbol.index()))?;
					} else {
						// The verifier admitted every closed expression against the source
						// obligations. Never substitute a rounded value for an open expression.
						if matches!(expression.expression(),AngleExpr::Symbolic(expr) if expr.has_source_parameters())
						{
							return Err(unsupported(&format!(
								"routine {name} requires exact angle arithmetic and source checks"
							)));
						}
						let value = expression.recompute(&|_| None).map_err(|_| {
							unsupported(&format!("routine {name} requires exact angle arithmetic"))
						})?;
						w.radians(value)?;
					}
				}
				RoutineAngle::Value(id) => bindings.argument(w, *id)?,
			}
			w.leave();
		}
		w.push(")")
	}
}
fn repeated_compound(item: &ssa::CoherentInstruction) -> bool {
	item.modifiers.repeat != ssa::RepeatCount::ONE
		&& matches!(item.operation, Op::Conjugation { .. } | Op::Select { .. })
}
fn missing() -> Box<crate::Diagnostic> {
	unsupported("missing checked routine binding")
}

#[derive(Clone, Copy)]
struct Modifiers<'a> {
	controls: &'a [usize],
	signs: &'a [ControlState],
	adjoint: bool,
	repeat: usize,
	selector: Option<(usize, bool)>,
}
impl Modifiers<'_> {
	const fn plain() -> Self {
		Self {
			controls: &[],
			signs: &[],
			adjoint: false,
			repeat: 1,
			selector: None,
		}
	}
	fn start(self, w: &mut Writer<'_>) -> Result<()> {
		w.enter()?;
		w.push("    ")?;
		w.power(self.repeat, self.adjoint)?;
		for sign in self
			.signs
			.iter()
			.map(|s| *s == ControlState::One)
			.chain(self.selector.map(|(_, sign)| sign))
		{
			w.push(if sign { "ctrl @ " } else { "negctrl @ " })?;
		}
		Ok(())
	}
}
impl Writer<'_> {
	pub(super) fn power(&mut self, repeat: usize, adjoint: bool) -> Result<()> {
		if repeat != 1 {
			self.enter()?;
			if i64::try_from(repeat).is_ok() {
				self.push(&format!("pow({repeat}) @ "))?;
			} else {
				self.push(&format!("pow(uint[64](\"{repeat:064b}\")) @ "))?;
			}
			self.leave();
		}
		if adjoint {
			self.push("inv @ ")?;
		}
		Ok(())
	}
}

// Keep generated formals and private children separate from the source
// names even when a user deliberately chose our usual prefix.
fn namespace(source: &Invocation) -> Result<usize> {
	let table = source.verified().program();
	let mut taken = HashSet::new();
	let names =
		table
			.routines
			.iter()
			.map(|row| row.name.as_str())
			.chain(table.slots.iter().map(|slot| slot.name.as_str()))
			.chain(source.syntax().statements.iter().filter_map(
				|statement| match &statement.kind {
					S::Routine { name, .. }
					| S::Alias { name, .. }
					| S::GateDeclaration { name, .. }
					| S::Subroutine { name, .. }
					| S::Qubit { name, .. }
					| S::Declare { name, .. } => Some(name.as_str()),
					_ => None,
				},
			));
	for name in names {
		if let Some(tag) = name
			.strip_prefix("quest_")
			.and_then(|rest| rest.split_once('_'))
			.and_then(|(tag, _)| tag.parse::<usize>().ok())
		{
			taken.try_reserve(1).map_err(super::allocation)?;
			taken.insert(tag);
		}
	}
	(0..=taken.len())
		.find(|value| !taken.contains(value))
		.ok_or_else(missing)
}

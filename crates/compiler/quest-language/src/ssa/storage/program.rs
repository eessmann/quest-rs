//! A definition's table position is its identity. Local references, even
//! forward references and sparse SSA IDs, acquire only the new table's owner.
use super::{
	Error, Reader, Result, Writer,
	io::{Output, bytes},
};
use crate::{
	semantic::retained::sum,
	ssa::{
		Block, CallModifiers, Captures, Repetition, Routine, RoutineBody, RoutineId,
		RoutineProgram, Slot, VerifiedRoutineProgram,
	},
};

pub(super) type ControlBlock = Block<RoutineId, CallModifiers<Repetition>>;

/// No snapshot or prepared authority is recoverable from the stream.
pub struct Candidate {
	table: RoutineProgram,
	captures: Captures,
}
impl Candidate {
	/// Run after releasing the reader indices and reserving any other
	/// owners that survive the transition to independent verification.
	#[cfg(test)]
	pub fn verify(self, limits: crate::semantic::CompileLimits) -> Result<VerifiedRoutineProgram> {
		self.table.verify_with_captures(self.captures, limits)
	}
}

impl<'p, W: Output> Writer<'p, W> {
	pub fn program(&mut self, verified: &'p VerifiedRoutineProgram) -> Result<()> {
		if let Some(comparison) = &mut self.agreement {
			let (index, fresh) = self
				.budget
				.ordinal(&mut comparison.publications, verified.snapshot())?;
			self.index(index)?;
			if !fresh {
				return Ok(());
			}
		}
		// A table owns its formal symbols even if it was originally
		// edited by cloning an existing definition and all its angles.
		self.formal_scope = self
			.formal_scope
			.checked_add(1)
			.ok_or_else(|| Error::budget("stored program count"))?;
		self.captures(verified)?;
		self.table(verified.program(), verified.program())
	}

	// Compare the independently verified caller's local records, including
	// exact bits and checkpoints. The source projection has no captures,
	// imported bodies or execution privilege.
	fn table(&mut self, p: &'p RoutineProgram, shape: &RoutineProgram) -> Result<()> {
		let wrong = || Error::invalid("missing caller records");
		let slots = p.slots.get(..shape.slots.len()).ok_or_else(wrong)?;
		let rows = p.routines.get(..shape.routines.len()).ok_or_else(wrong)?;
		let blocks = p.blocks.get(..shape.blocks.len()).ok_or_else(wrong)?;
		let sources = p.source.get(..shape.source.len()).ok_or_else(wrong)?;
		self.index(p.entry.index())?;
		self.count(slots.len())?;
		self.count(rows.len())?;
		self.count(blocks.len())?;
		for slot in slots {
			self.index(slot.region.index())?;
			self.string(&slot.name)?;
			self.ty(&slot.ty)?;
			self.flag(slot.mutable)?;
			self.interface(slot.interface)?;
			self.flag(slot.reference)?;
		}
		for row in rows {
			self.string(&row.name)?;
			self.list(&row.parameters, |w, id| w.index(id.index()))?;
			self.ty(&row.result)?;
			self.kind(row.kind)?;
			match &row.body {
				RoutineBody::ControlFlow { entry } => {
					self.tag(0)?;
					self.index(entry.index())?;
				}
				RoutineBody::Coherent(body) => {
					self.tag(1)?;
					self.coherent(p, body)?;
				}
			}
		}
		for block in blocks {
			self.block(block)?;
		}
		self.list(sources, |w, record| {
			w.optional(record.as_ref(), Self::source_block)
		})
	}
}

impl Reader<'_> {
	pub fn program(&mut self) -> Result<Candidate> {
		let captures = self.captures()?;
		let entry = self.index()?;
		let limits = self.budget.0;
		// Minimum encoded sizes include empty names and operand lists.
		let slots = self.count(20)?;
		let routines = self.count(27)?;
		let blocks = self.count(50)?;
		self.require(sum([
			bytes::<[u8; 20]>(slots)?,
			bytes::<[u8; 27]>(routines)?,
			bytes::<[u8; 50]>(blocks)?,
			8,
		])?)?;
		self.budget.reserve(sum([
			size_of::<Candidate>(),
			bytes::<Slot<RoutineId>>(slots)?,
			bytes::<Routine>(routines)?,
			bytes::<ControlBlock>(blocks)?,
		])?)?;
		let mut table = RoutineProgram::with_capacity(routines, blocks, slots, limits)?;
		table.entry = table.routine_id(entry);
		// Formal angle references need the full slot namespace, including
		// the parameters of routines that are never called.
		for i in 0..slots {
			table.slots.push(Slot {
				id: table.slot_id(i),
				region: table.routine_id(self.index()?),
				name: self.string()?,
				ty: self.ty()?,
				mutable: self.flag()?,
				interface: self.interface()?,
				reference: self.flag()?,
			});
		}
		for i in 0..routines {
			let row = Routine {
				id: table.routine_id(i),
				name: self.string()?,
				parameters: self.list(8, |r| Ok(table.slot_id(r.index()?)))?,
				result: self.ty()?,
				kind: self.kind()?,
				body: match self.tag()? {
					0 => RoutineBody::ControlFlow {
						entry: table.block_id(self.index()?),
					},
					1 => RoutineBody::Coherent(self.coherent(&table, &captures)?),
					_ => return Err(Error::invalid("unknown stored routine body")),
				},
			};
			table.routines.push(row);
		}
		for i in 0..blocks {
			let block = self.block(&table, i)?;
			table.blocks.push(block);
		}
		table.source = self.list(1, |r| r.optional(|r| r.source_block(&table)))?;
		Ok(Candidate { table, captures })
	}
}

/// Each distinct edition receives a fresh verification. The only shareable
/// executable is a clone of the very same immutable publication.
pub struct Editions {
	original: Candidate,
	edited: Option<Candidate>,
	pending: usize,
}
fn shared(a: &Captures, b: &Captures) -> Result<()> {
	use std::sync::Arc;
	if !Arc::ptr_eq(&a.scalars, &b.scalars)
		|| !Arc::ptr_eq(&a.exact, &b.exact)
		|| !Arc::ptr_eq(&a.quantum, &b.quantum)
	{
		return Err(Error::invalid(
			"different capture bank for edited execution",
		));
	}
	Ok(())
}
impl<'p, W: Output> Writer<'p, W> {
	pub(crate) fn editions(
		&mut self,
		original: &'p VerifiedRoutineProgram,
		execution: &'p VerifiedRoutineProgram,
	) -> Result<()> {
		shared(original.captures(), execution.captures())?;
		if original.snapshot() != execution.snapshot() {
			compatible(original, execution, &mut self.budget)?;
		}
		self.program(original)?;
		self.optional(
			(original.snapshot() != execution.snapshot()).then_some(execution),
			Self::program,
		)
	}
}
impl Reader<'_> {
	pub(crate) fn editions(&mut self) -> Result<Editions> {
		let original = self.program()?;
		let before = self.budget.0.storage_bytes;
		let edited = self.optional(Self::program)?;
		if let Some(other) = &edited {
			shared(&original.captures, &other.captures)?;
		}
		// The second table has only a backward reference to the first bank.
		// Retain all its decoding charges until we can transfer ownership.
		let pending = before.saturating_sub(self.budget.0.storage_bytes);
		Ok(Editions {
			original,
			edited,
			pending,
		})
	}
}

impl Editions {
	pub(crate) fn original_row(
		&self,
		index: usize,
	) -> Result<(RoutineId, crate::ssa::RoutineKind)> {
		self.original
			.table
			.routines
			.get(index)
			.map(|r| (r.id, r.kind))
			.ok_or_else(|| Error::invalid("missing stored definition"))
	}
	pub(crate) fn verify(
		self,
		budget: &mut super::Budget,
	) -> Result<(VerifiedRoutineProgram, VerifiedRoutineProgram)> {
		budget.reserve(self.pending)?;
		let (original, nodes) = self
			.original
			.table
			.publish(Some(self.original.captures), budget.0)?;
		budget.0.nodes = nodes;
		if original.runnable().is_none() {
			return Err(Error::invalid("missing original program entry"));
		}
		budget.release(self.pending);
		let current = if let Some(edited) = self.edited {
			// The second verification will charge its own candidate and
			// the shared bank. Keep only the first table and its proofs extra.
			budget.reserve(
				original
					.retained_bytes()
					.checked_sub(original.capture_bytes())
					.ok_or_else(|| Error::budget("original storage"))?,
			)?;
			let (current, nodes) = edited.table.publish(Some(edited.captures), budget.0)?;
			budget.0.nodes = nodes;
			budget.reserve(current.retained_bytes())?;
			compatible(&original, &current, budget)?;
			current
		} else {
			budget.reserve(original.retained_bytes())?;
			original.clone()
		};
		Ok((original, current))
	}
}

// Partial specialisation may remove inputs. The compiler checks each
// recorded binding against the missing inputs before publishing its stage.
fn compatible(
	original: &VerifiedRoutineProgram,
	current: &VerifiedRoutineProgram,
	budget: &mut super::Budget,
) -> Result<()> {
	use crate::ssa::{Interface, Type};
	fn exposed(table: &RoutineProgram) -> impl Iterator<Item = (Interface, &str, &Type)> {
		table
			.slots
			.iter()
			.filter(|s| {
				s.region == table.entry
					&& (matches!(s.interface, Interface::Input | Interface::Output)
						|| matches!(s.ty, Type::Qubit(_)))
			})
			.map(|s| (s.interface, s.name.as_str(), &s.ty))
	}
	budget.work(sum([
		original.program().slots.len(),
		current.program().slots.len(),
	])?)?;
	let mut actual = exposed(current.program()).peekable();
	for expected in exposed(original.program()) {
		if actual.next_if_eq(&expected).is_none() && expected.0 != Interface::Input {
			return Err(Error::invalid("edited result or qubit interface"));
		}
	}
	if actual.next().is_some() || current.runnable().is_none() {
		return Err(Error::invalid("edited program interface"));
	}
	Ok(())
}

impl RoutineProgram {
	pub(crate) fn check_caller(&self, original: &Self, budget: &mut super::Budget) -> Result<()> {
		let mut expected = Writer::buffer(budget.0, 0)?;
		expected.table(self, self)?;
		let mut actual = Writer::buffer(expected.budget.0, 0)?;
		actual.table(original, self)?;
		budget.0.nodes = actual.budget.0.nodes;
		if expected.finish() != actual.finish() {
			return Err(Error::invalid("checked caller differs from source"));
		}
		Ok(())
	}
}

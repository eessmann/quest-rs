//! A definition's table position is its identity. Local references, even
//! forward references and sparse SSA IDs, acquire only the new table's owner.
use super::{
	Error, Reader, Result, Writer,
	io::{Output, bytes},
};
use crate::{
	semantic::{CompileLimits, retained::sum},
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
	pub fn verify(self, limits: CompileLimits) -> Result<VerifiedRoutineProgram> {
		self.table.verify_with_captures(self.captures, limits)
	}
}

impl<'p, W: Output> Writer<'p, W> {
	pub fn program(&mut self, verified: &'p VerifiedRoutineProgram) -> Result<()> {
		// A table owns its formal symbols even if it was originally
		// edited by cloning an existing definition and all its angles.
		self.formal_scope = self
			.formal_scope
			.checked_add(1)
			.ok_or_else(|| Error::budget("stored program count"))?;
		self.captures(verified)?;
		let p = verified.program();
		self.index(p.entry.index())?;
		self.count(p.slots.len())?;
		self.count(p.routines.len())?;
		self.count(p.blocks.len())?;
		for slot in &p.slots {
			self.index(slot.region.index())?;
			self.string(&slot.name)?;
			self.ty(&slot.ty)?;
			self.flag(slot.mutable)?;
			self.interface(slot.interface)?;
			self.flag(slot.reference)?;
		}
		for row in &p.routines {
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
		for block in &p.blocks {
			self.block(block)?;
		}
		self.list(&p.source, |w, record| {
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

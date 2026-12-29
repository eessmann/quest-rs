//! Borrow the candidate as supplied. During migration, only the table rows,
//! their IDs and the call modifier representation differ between forms.
use crate::semantic::SemanticError;
use crate::ssa::{
	self, BlockId, CallModifiers, CoherentBody, GateModifier, ProgramId, Region, RegionId,
	Repetition, Routine, RoutineBody, RoutineId, RoutineKind, Slot, SlotId, Type, ValueId,
};

pub(super) type Block<R> = ssa::Block<R, <R as Owner>::Modifiers>;
pub(super) type Instruction<R> = ssa::Instruction<R, <R as Owner>::Modifiers>;

pub(super) struct Tables<'a, R: Owner> {
	pub candidate: &'a R::Candidate,
	pub id: ProgramId,
	pub entry: R,
	pub rows: &'a [R::Row],
	pub blocks: &'a [Block<R>],
	pub slots: &'a [Slot<R>],
}

impl<'a, R: Owner> Tables<'a, R> {
	pub fn signatures(&self) -> impl Iterator<Item = Signature<'a, R>> {
		self.rows.iter().map(R::signature)
	}
	pub fn get(&self, id: R) -> Option<Signature<'a, R>> {
		self.rows
			.get(id.index())
			.map(R::signature)
			.filter(|row| row.id == id)
	}
}

pub(super) struct Signature<'a, R> {
	pub id: R,
	pub parameters: &'a [SlotId],
	pub result: &'a Type,
	pub body: Body<'a>,
}

pub(super) enum Body<'a> {
	Region(&'a Region),
	ControlFlow(BlockId, RoutineKind),
	Coherent(&'a CoherentBody, RoutineKind),
}

impl Body<'_> {
	pub const fn allows_controls(&self) -> bool {
		match self {
			Self::Region(region) => region.gate,
			Self::ControlFlow(_, kind) | Self::Coherent(_, kind) => {
				!matches!(kind, RoutineKind::Effectful)
			}
		}
	}

	pub const fn entry(&self) -> Option<BlockId> {
		match self {
			Self::Region(region) => Some(region.entry),
			Self::ControlFlow(entry, _) => Some(*entry),
			Self::Coherent(body, _) => body.bindings,
		}
	}
}

pub(super) enum Modifiers<'a> {
	Gate(&'a [GateModifier]),
	Call(&'a CallModifiers<Repetition>),
}

pub(super) trait Owner: Copy + Eq + 'static {
	type Candidate;
	type Row;
	type Modifiers;
	fn tables(program: &Self::Candidate) -> Tables<'_, Self>;
	fn retained(program: &Self::Candidate) -> Result<usize, SemanticError>;
	fn index(self) -> usize;
	fn owner(self) -> ProgramId;
	fn signature(row: &Self::Row) -> Signature<'_, Self>;
	fn operands(kind: &ssa::InstructionKind<Self, Self::Modifiers>) -> Vec<ValueId>;
	fn modifiers(modifiers: &Self::Modifiers) -> Modifiers<'_>;
}

impl Owner for RegionId {
	type Candidate = ssa::Program;
	type Row = Region;
	type Modifiers = Vec<GateModifier>;

	fn tables(program: &Self::Candidate) -> Tables<'_, Self> {
		Tables {
			candidate: program,
			id: program.id,
			entry: program.entry,
			rows: &program.regions,
			blocks: &program.blocks,
			slots: &program.slots,
		}
	}
	fn retained(program: &Self::Candidate) -> Result<usize, SemanticError> {
		use crate::semantic::retained::{Heap as _, sum};
		sum([size_of::<ssa::VerifiedProgram>(), program.heap()?])
	}

	fn index(self) -> usize {
		self.index()
	}
	fn owner(self) -> ProgramId {
		self.owner()
	}
	fn signature(row: &Region) -> Signature<'_, Self> {
		Signature {
			id: row.id,
			parameters: &row.parameters,
			result: &row.result,
			body: Body::Region(row),
		}
	}
	fn operands(kind: &ssa::InstructionKind) -> Vec<ValueId> {
		kind.operands()
	}
	fn modifiers(modifiers: &Self::Modifiers) -> Modifiers<'_> {
		Modifiers::Gate(modifiers)
	}
}

impl Owner for RoutineId {
	type Candidate = ssa::RoutineProgram;
	type Row = Routine;
	type Modifiers = CallModifiers<Repetition>;

	fn tables(program: &Self::Candidate) -> Tables<'_, Self> {
		Tables {
			candidate: program,
			id: program.id,
			entry: program.entry,
			rows: &program.routines,
			blocks: &program.blocks,
			slots: &program.slots,
		}
	}
	fn retained(program: &Self::Candidate) -> Result<usize, SemanticError> {
		program.retained_bytes()
	}

	fn index(self) -> usize {
		self.index()
	}
	fn owner(self) -> ProgramId {
		self.owner()
	}
	fn signature(row: &Routine) -> Signature<'_, Self> {
		Signature {
			id: row.id,
			parameters: &row.parameters,
			result: &row.result,
			body: match &row.body {
				RoutineBody::ControlFlow { entry } => Body::ControlFlow(*entry, row.kind),
				RoutineBody::Coherent(body) => Body::Coherent(body, row.kind),
			},
		}
	}
	fn operands(kind: &ssa::InstructionKind<Self, Self::Modifiers>) -> Vec<ValueId> {
		kind.classical_operands()
	}
	fn modifiers(modifiers: &Self::Modifiers) -> Modifiers<'_> {
		Modifiers::Call(modifiers)
	}
}

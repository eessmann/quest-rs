//! Original diagnostic coordinates and emission projections are positions,
//! independent of the current table's local SSA references.
use super::{Error, Reader, Result, Writer, io::Output};
use crate::ssa::{
	RoutineProgram,
	bindings::{Action, BindingBlock, BlockSource, EditedSite, Emission, Site, Step, Target},
};

impl<W: Output> Writer<'_, W> {
	pub(super) fn source_block(&mut self, source: &BlockSource) -> Result<()> {
		self.index(source.routine.index())?;
		self.index(source.index)?;
		self.list(&source.path, |w, block| {
			w.index(block.index)?;
			w.index(block.terminator)?;
			w.list(&block.steps, Self::step)?;
			w.optional(block.next, Self::index)
		})
	}
	fn step(&mut self, step: &Step) -> Result<()> {
		self.index(step.instruction)?;
		self.span(step.span)?;
		self.index(step.scalars.start)?;
		self.index(step.scalars.end)?;
		match &step.action {
			Action::Scalar(id) => {
				self.tag(0)?;
				self.index(id.index())
			}
			Action::Barrier(operands) => {
				self.tag(1)?;
				self.list(operands, Self::place)
			}
			Action::Quantum {
				target,
				arguments,
				operands,
				site,
			} => {
				self.tag(2)?;
				match target {
					Target::Gate(gate) => {
						self.tag(0)?;
						self.gate(*gate)?;
					}
					Target::Call(id) => {
						self.tag(1)?;
						self.index(id.index())?;
					}
				}
				self.ids(arguments)?;
				self.list(operands, Self::place)?;
				self.site(site)
			}
		}
	}
	fn projections(&mut self, items: &[(usize, usize)]) -> Result<()> {
		self.list(items, |w, &(step, ordinal)| {
			w.index(step)?;
			w.index(ordinal)
		})
	}
	fn site(&mut self, site: &Site) -> Result<()> {
		match site {
			Site::Phase(index) => {
				self.tag(0)?;
				self.index(*index)
			}
			Site::Operation(index) => {
				self.tag(1)?;
				self.index(*index)
			}
			Site::Collision(m) => {
				self.tag(2)?;
				self.fixed(m)
			}
			Site::Edited(edit) => {
				self.tag(3)?;
				self.index(edit.start)?;
				self.fixed(&edit.original)?;
				self.ids(&edit.radians)?;
				self.list(&edit.emissions, |w, e| {
					w.index(e.origin)?;
					w.projections(&e.arguments)?;
					w.projections(&e.operands)?;
					w.fixed(&e.modifiers)
				})
			}
		}
	}
}
impl Reader<'_> {
	pub(super) fn source_block(&mut self, p: &RoutineProgram) -> Result<BlockSource> {
		Ok(BlockSource {
			routine: p.routine_id(self.index()?),
			index: self.index()?,
			path: self.list(25, |r| {
				Ok(BindingBlock {
					index: r.index()?,
					terminator: r.index()?,
					steps: r.list(34, |r| r.step(p))?,
					next: r.optional(Self::index)?,
				})
			})?,
		})
	}
	fn step(&mut self, p: &RoutineProgram) -> Result<Step> {
		Ok(Step {
			instruction: self.index()?,
			span: self.span()?,
			scalars: self.index()?..self.index()?,
			action: match self.tag()? {
				0 => Action::Scalar(self.id(p)?),
				1 => Action::Barrier(self.list(16, |r| r.place(p))?),
				2 => Action::Quantum {
					target: match self.tag()? {
						0 => Target::Gate(self.gate()?),
						1 => Target::Call(p.routine_id(self.index()?)),
						_ => return Err(Error::invalid("unknown source target")),
					},
					arguments: self.ids(p)?,
					operands: self.list(16, |r| r.place(p))?,
					site: self.site(p)?,
				},
				_ => return Err(Error::invalid("unknown caller action")),
			},
		})
	}
	fn projections(&mut self) -> Result<Vec<(usize, usize)>> {
		self.list(16, |r| Ok((r.index()?, r.index()?)))
	}
	fn site(&mut self, p: &RoutineProgram) -> Result<Site> {
		Ok(match self.tag()? {
			0 => Site::Phase(self.index()?),
			1 => Site::Operation(self.index()?),
			2 => Site::Collision(self.fixed()?),
			3 => {
				self.budget.reserve(size_of::<EditedSite>())?;
				Site::Edited(Box::new(EditedSite {
					start: self.index()?,
					original: self.fixed()?,
					radians: self.ids(p)?,
					emissions: self.list(41, |r| {
						Ok(Emission {
							origin: r.index()?,
							arguments: r.projections()?,
							operands: r.projections()?,
							modifiers: r.fixed()?,
						})
					})?,
				}))
			}
			_ => return Err(Error::invalid("unknown caller site")),
		})
	}
}

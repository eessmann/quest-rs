//! Finite syntax retains declaration positions and mappings only. The
//! actual bank, imported histories and their evidence belong to the artifact.
use super::{Error, Output, Reader, Result};
use crate::semantic::finite::FiniteOperation as F;

fn depth(remaining: usize) -> Result<usize> {
	remaining
		.checked_sub(1)
		.ok_or_else(|| Error::budget("stored finite nesting"))
}

fn controls(w: &mut Output<'_>, signs: &[(usize, bool)]) -> Result<()> {
	w.list(signs, |w, &(wire, positive)| {
		w.index(wire)?;
		w.flag(positive)
	})
}

pub(super) fn write(w: &mut Output<'_>, item: &F) -> Result<()> {
	let mut remaining = w.budget.0.call_depth.min(256);
	let mut op = item;
	loop {
		remaining = depth(remaining)?;
		w.budget.work(1)?;
		match op {
			F::Gate {
				gate,
				arguments,
				targets,
				controls: signs,
			} => {
				w.tag(0)?;
				w.gate(*gate)?;
				w.indices(arguments)?;
				w.indices(targets)?;
				return controls(w, signs);
			}
			F::Call {
				declaration,
				arguments,
				targets,
				controls: signs,
				adjoint,
				repeat,
			} => {
				w.tag(1)?;
				w.index(*declaration)?;
				w.indices(arguments)?;
				w.indices(targets)?;
				controls(w, signs)?;
				w.flag(*adjoint)?;
				return w.index(repeat.get());
			}
			F::Payload { capture, operands } => {
				w.tag(2)?;
				w.index(*capture)?;
				return w.indices(operands);
			}
			F::Measure { qubit, bit } => {
				w.tag(3)?;
				w.index(*qubit)?;
				return w.index(*bit);
			}
			F::Reset(q) => {
				w.tag(4)?;
				return w.index(*q);
			}
			F::Barrier(q) => {
				w.tag(5)?;
				return w.indices(q);
			}
			F::Conditional {
				bit,
				expected,
				operation,
			} => {
				w.tag(6)?;
				w.index(*bit)?;
				w.flag(*expected)?;
				op = operation;
			}
			F::Oracle { .. } => return Err(Error::invalid("retired finite oracle")),
		}
	}
}

pub(super) fn read(r: &mut Reader<'_>) -> Result<F> {
	let mut remaining = r.budget.0.call_depth.min(256);
	let mut conditions = Vec::new();
	let mut op = loop {
		remaining = depth(remaining)?;
		r.budget.work(1)?;
		break match r.tag()? {
			0 => F::Gate {
				gate: r.gate()?,
				arguments: r.indices()?,
				targets: r.indices()?,
				controls: r.list(9, |r| Ok((r.index()?, r.flag()?)))?,
			},
			1 => F::Call {
				declaration: r.index()?,
				arguments: r.indices()?,
				targets: r.indices()?,
				controls: r.list(9, |r| Ok((r.index()?, r.flag()?)))?,
				adjoint: r.flag()?,
				repeat: r.repeat()?,
			},
			2 => F::Payload {
				capture: r.index()?,
				operands: r.indices()?,
			},
			3 => F::Measure {
				qubit: r.index()?,
				bit: r.index()?,
			},
			4 => F::Reset(r.index()?),
			5 => F::Barrier(r.indices()?),
			6 => {
				r.budget.grow(&mut conditions, 1)?;
				r.budget.reserve(size_of::<F>())?;
				conditions.push((r.index()?, r.flag()?));
				continue;
			}
			_ => return Err(Error::invalid("unknown stored finite operation")),
		};
	};
	let scratch = conditions
		.capacity()
		.checked_mul(size_of::<(usize, bool)>())
		.ok_or_else(|| Error::budget("finite condition storage"))?;
	for (bit, expected) in conditions.into_iter().rev() {
		op = F::Conditional {
			bit,
			expected,
			operation: Box::new(op),
		};
	}
	r.budget.release(scratch);
	Ok(op)
}

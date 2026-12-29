//! Exact proof inputs. Replay belongs to the compiler after it admits
//! the whole artifact under its own proof and storage limits.
use super::{Error, Output, Reader, Result, Writer, invalid};
use quest_math::{AngleTarget, Axis, Control, Gate, Limits, Operation, Sequence, Target};

pub(super) fn write_target(w: &mut Writer<'_, impl Output>, target: &Target) -> Result<()> {
	w.tag(match target.axis {
		Axis::X => 0,
		Axis::Y => 1,
		Axis::Z => 2,
	})?;
	match &target.angle {
		AngleTarget::DyadicRadians { bits } => {
			w.tag(0)?;
			w.word(*bits)
		}
		AngleTarget::RationalPi {
			numerator,
			denominator,
		} => {
			w.tag(1)?;
			w.integer(numerator)?;
			w.integer(denominator)
		}
		AngleTarget::AffinePi {
			radians_numerator,
			radians_denominator,
			pi_numerator,
			pi_denominator,
		} => {
			w.tag(2)?;
			w.integer(radians_numerator)?;
			w.integer(radians_denominator)?;
			w.integer(pi_numerator)?;
			w.integer(pi_denominator)
		}
	}
}

pub(super) fn read_target(r: &mut Reader<'_>) -> Result<Target> {
	let axis = match r.tag()? {
		0 => Axis::X,
		1 => Axis::Y,
		2 => Axis::Z,
		_ => return Err(invalid()),
	};
	let angle = match r.tag()? {
		0 => AngleTarget::DyadicRadians { bits: r.word()? },
		1 => AngleTarget::RationalPi {
			numerator: r.integer()?,
			denominator: r.integer()?,
		},
		2 => AngleTarget::AffinePi {
			radians_numerator: r.integer()?,
			radians_denominator: r.integer()?,
			pi_numerator: r.integer()?,
			pi_denominator: r.integer()?,
		},
		_ => return Err(invalid()),
	};
	Ok(Target { axis, angle })
}

pub(super) fn write_sequence(w: &mut Writer<'_, impl Output>, sequence: &Sequence) -> Result<()> {
	w.index(sequence.qubits)?;
	w.list(&sequence.operations, |w, op| {
		w.tag(match op.gate {
			Gate::H => 0,
			Gate::X => 1,
			Gate::Y => 2,
			Gate::Z => 3,
			Gate::S => 4,
			Gate::Sdg => 5,
			Gate::T => 6,
			Gate::Tdg => 7,
			Gate::Cx => 8,
			Gate::Cz => 9,
			Gate::Swap => 10,
			Gate::W => 11,
		})?;
		w.indices(&op.targets)?;
		w.list(&op.controls, |w, c| {
			w.index(c.qubit)?;
			w.flag(c.positive)
		})
	})
}

pub(super) fn read_sequence(r: &mut Reader<'_>) -> Result<Sequence> {
	const GATES: [Gate; 12] = [
		Gate::H,
		Gate::X,
		Gate::Y,
		Gate::Z,
		Gate::S,
		Gate::Sdg,
		Gate::T,
		Gate::Tdg,
		Gate::Cx,
		Gate::Cz,
		Gate::Swap,
		Gate::W,
	];
	Ok(Sequence {
		qubits: r.index()?,
		operations: r.list(17, |r| {
			Ok(Operation {
				gate: *GATES
					.get(usize::from(r.tag()?))
					.ok_or_else(|| Error::invalid("unknown proof gate"))?,
				targets: r.indices()?,
				controls: r.list(9, |r| {
					Ok(Control {
						qubit: r.index()?,
						positive: r.flag()?,
					})
				})?,
			})
		})?,
	})
}

pub(super) fn write_limits(w: &mut Writer<'_, impl Output>, limits: Limits) -> Result<()> {
	w.index(limits.qubits)?;
	w.index(limits.gates)?;
	w.word(limits.coefficient_bits)?;
	w.index(limits.bytes)?;
	w.index(limits.precision_bits)?;
	w.index(limits.taylor_terms)
}

pub(super) fn read_limits(r: &mut Reader<'_>) -> Result<Limits> {
	Ok(Limits {
		qubits: r.index()?,
		gates: r.index()?,
		coefficient_bits: r.word()?,
		bytes: r.index()?,
		precision_bits: r.index()?,
		taylor_terms: r.index()?,
	})
}

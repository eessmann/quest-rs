//! Finite certificate locations are resolved only against their own graph.
use super::{Decoded, Output, Reader, Result, Writer, invalid, proof, root};
use crate::quantum::{
	ControlState, QubitId, RegionSnapshotId,
	evidence::{CompilationEvidence, EvidenceLocation, EvidenceScope, RecordedControl, RecordedId},
};

fn recorded<T>(w: &mut Writer<'_, impl Output>, id: &RecordedId<T>) -> Result<()> {
	w.identity(super::Identity::Owner(id.owner))?;
	w.index(id.index)
}

pub(super) fn write(w: &mut Writer<'_, impl Output>, record: &CompilationEvidence) -> Result<()> {
	let EvidenceScope::HistoricalLocalCertificate = record.scope;
	let EvidenceLocation::Finite {
		occurrence,
		targets,
		controls,
		outputs,
		input,
		output,
	} = &record.location
	else {
		return Err(invalid());
	};
	recorded(w, occurrence)?;
	w.list(targets, recorded)?;
	w.list(controls, |w, c| {
		recorded(w, &c.qubit)?;
		w.flag(c.state == ControlState::One)
	})?;
	w.list(outputs, recorded)?;
	w.identity(super::Identity::Input {
		owner: occurrence.owner,
		label: input.value(),
	})?;
	root(w, *output)?;
	w.string(&record.algorithm)?;
	w.word(record.seed)?;
	proof::write_target(w, &record.target)?;
	proof::write_sequence(w, &record.candidate)?;
	w.word(record.epsilon_bits)?;
	proof::write_limits(w, record.limits)
}

impl Decoded {
	fn wire(&self, r: &mut Reader<'_>) -> Result<RecordedId<QubitId>> {
		let owner = r.word()?;
		let index = r.index()?;
		if owner != self.owner || index >= self.graph.num_qubits {
			return Err(invalid());
		}
		Ok(QubitId {
			owner: self.graph.owner,
			index,
		}
		.into())
	}
	pub(super) fn certificate(&self, r: &mut Reader<'_>) -> Result<CompilationEvidence> {
		Ok(CompilationEvidence {
			scope: EvidenceScope::HistoricalLocalCertificate,
			location: EvidenceLocation::Finite {
				occurrence: self.occurrence(r)?.into(),
				targets: r.list(16, |r| self.wire(r))?,
				controls: r.list(17, |r| {
					Ok(RecordedControl {
						qubit: self.wire(r)?,
						state: if r.flag()? {
							ControlState::One
						} else {
							ControlState::Zero
						},
					})
				})?,
				outputs: r.list(16, |r| Ok(self.occurrence(r)?.into()))?,
				input: RegionSnapshotId::historical(r.word()?).ok_or_else(invalid)?,
				output: self.root(r)?,
			},
			algorithm: r.string()?,
			seed: r.word()?,
			target: proof::read_target(r)?,
			candidate: proof::read_sequence(r)?,
			epsilon_bits: r.word()?,
			limits: proof::read_limits(r)?,
		})
	}
}

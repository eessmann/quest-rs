//! End-to-end terminal searches. Check decisions and amplitudes outside timing.
use super::{bench_stage, reference};
use criterion::Criterion;
use quest_compile::{
	BoundGate, BoundRegion, CostProfile, DeploymentKind, DeploymentSnapshot, FusionStatus, Gate,
	MatrixPolicy, OptimizationTarget, PassClaim, QuantumRegionBuilder, RBig, TargetOptimize,
	TargetOptions, TerminalOptions, TerminalStatus,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn matrices(alias: bool) -> Result<BoundRegion> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	let shared = BoundGate::S.matrix(MatrixPolicy::default())?;
	for _ in 0..31 {
		let matrix = if alias {
			shared.clone()
		} else {
			BoundGate::S.matrix(MatrixPolicy::default())?
		};
		builder.numerical(matrix, &[q], &[])?;
	}
	Ok(builder.finish()?.bind(&[])?)
}

fn pair() -> Result<BoundRegion> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	Ok(builder.finish()?.bind(&[])?)
}

fn competing_orders() -> Result<BoundRegion> {
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	for _ in 0..15 {
		for (wire, gate) in [(0, Gate::S), (0, Gate::X), (1, Gate::X), (1, Gate::S)] {
			builder.gate(gate, &[builder.qubit(wire)?], &[])?;
		}
	}
	Ok(builder.finish()?.bind(&[])?)
}

struct Case {
	name: &'static str,
	input: BoundRegion,
	input_bytes: usize,
	fusions: usize,
	reordered: bool,
}

impl Case {
	fn verify(&self, target: &OptimizationTarget, options: TerminalOptions) -> Result<()> {
		let opts = TargetOptions::default_for(target.clone()).with_terminal(options);
		let outcome = self.input.clone().optimize_for_with(opts)?;
		let report = outcome.report();
		let ledger = outcome.ledger().clone();
		let kind = if self.fusions == 0 {
			PassClaim::Unchanged
		} else {
			PassClaim::NumericalRounding
		};
		if self.input.matrix_bytes() != self.input_bytes
			|| report.status() != TerminalStatus::Complete
			|| report.fusion_status() != Some(FusionStatus::Complete)
			|| report.claim().kind() != kind
			|| report.reordered() != self.reordered
			|| outcome.instructions().len().checked_add(self.fusions)
				!= Some(self.input.instructions().len())
		{
			return Err(format!(
				"{} unexpected search with {} input bytes, {:?}, expected {} fusions, got {} ops and {:?}/{:?}",
				self.name,
				self.input.matrix_bytes(),
				report.claim().kind(),
				self.fusions,
				outcome.instructions().len(),
				report.status(),
				report.fusion_status(),
			)
			.into());
		}
		let (error, column) = reference::worst_column_instructions(
			self.input.num_qubits(),
			self.input.instructions(),
			outcome.instructions(),
		)?;
		if error > 1e-12 {
			return Err(format!("{} column {column} error {error}", self.name).into());
		}
		eprintln!(
			"{} input_bytes={} max_error={error:e} {:?}",
			self.name,
			self.input_bytes,
			ledger.usage()
		);
		drop(outcome);
		if ledger.usage().retained_bytes != 0 {
			return Err(format!("{} leaked a publication allowance", self.name).into());
		}
		Ok(())
	}

	fn measure(
		&self,
		criterion: &mut Criterion,
		target: &OptimizationTarget,
		options: TerminalOptions,
	) -> Result<()> {
		self.verify(target, options)?;
		let opts = TargetOptions::default_for(target.clone()).with_terminal(options);
		bench_stage(criterion, self.name, &self.input, |region| {
			region
				.optimize_for_with(opts.clone())
				.map_err(|_| quest_compile::Error::InvalidId)
		})?;
		Ok(())
	}
}

pub fn benchmarks(criterion: &mut Criterion) -> Result<()> {
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
	let once = OptimizationTarget::once(deployment, CostProfile::default())?;
	let options = TerminalOptions::default();
	for (name, alias, input_bytes) in [
		("compiler/terminal_aliased_31", true, 128),
		("compiler/terminal_separate_31", false, 31 * 128),
	] {
		Case {
			name,
			input: matrices(alias)?,
			input_bytes,
			fusions: 30,
			reordered: false,
		}
		.measure(criterion, &once, options)?;
	}
	let rare = OptimizationTarget::new(
		deployment,
		RBig::from_parts_signed(1.into(), 100_000.into()),
		CostProfile::default(),
	)?;
	for (name, target, fusions) in [
		("compiler/terminal_accepted_pair", &once, 1),
		("compiler/terminal_rejected_pair", &rare, 0),
	] {
		Case {
			name,
			input: pair()?,
			input_bytes: 0,
			fusions,
			reordered: false,
		}
		.measure(criterion, target, options)?;
	}
	let two_wires =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 2, false, false, false, 0, 1, 4)?;
	let target = OptimizationTarget::once(two_wires, CostProfile::default())?;
	let one_wire = TerminalOptions::new(64, 1, 32, 1024 * 1024, 64 * 1024 * 1024)?;
	Case {
		name: "compiler/terminal_competing_60",
		input: competing_orders()?,
		input_bytes: 0,
		fusions: 58,
		reordered: true,
	}
	.measure(criterion, &target, one_wire)
}

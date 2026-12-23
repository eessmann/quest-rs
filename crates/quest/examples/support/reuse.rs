//! Identical three-qubit inputs and analytic plus-state references for both measurement drivers.
use quest::{
	Angle, Complex64, Control, ControlState, Executable, Gate, MatrixPolicy, NumericalOperator,
	OracleFragment, PreparationReport, Program, QuantumRegionBuilder,
	dispatch_recipe::{GateRecipeLibrary, RecipeLimits},
};
use std::ops::Sub;

type Plan = Program<Executable>;
const PLUS: f64 = std::f64::consts::FRAC_1_SQRT_2 / 2.;

pub struct Case {
	pub name: String,
	plan: Plan,
	seed: Option<Plan>,
	limits: Option<RecipeLimits>,
	expected: [Complex64; 8],
	gates: usize,
	actions: usize,
	pairs: usize,
	entries: usize,
}

impl Case {
	// Rebuild the seed for every preparation so a changed binding always has its first miss.
	pub fn setup<T>(
		&self,
		prepare: impl FnOnce(Plan, &mut GateRecipeLibrary) -> quest::Result<T>,
	) -> quest::Result<(Plan, Option<GateRecipeLibrary>)> {
		let mut library = self.limits.map(GateRecipeLibrary::new);
		if let (Some(seed), Some(store)) = (&self.seed, &mut library) {
			drop(prepare(seed.clone(), store)?);
		}
		Ok((self.plan.clone(), library))
	}

	pub fn check_amplitudes(&self, offset: usize, actual: &[Complex64]) -> quest::Result<()> {
		if !matches!((offset, actual.len()), (0, 8) | (0 | 4, 4)) {
			return Err(quest::Error::Value("incomplete amplitude read"));
		}
		let end = offset
			.checked_add(actual.len())
			.ok_or(quest::Error::Overflow)?;
		let expected = self
			.expected
			.get(offset..end)
			.ok_or(quest::Error::Value("amplitude range"))?;
		for (received, wanted) in actual.iter().zip(expected) {
			let error = received.sub(wanted).norm();
			if !error.is_finite() || error > 1e-12 {
				eprintln!("{} expected {wanted}, got {received}", self.name);
				return Err(quest::Error::Value("amplitude mismatch"));
			}
		}
		Ok(())
	}

	pub fn check_storage(
		&self,
		report: PreparationReport,
		library: Option<&GateRecipeLibrary>,
		delta: Option<usize>,
	) -> quest::Result<()> {
		let shared = self.actions.min(self.entries);
		if report.static_gates != self.gates
			|| report.private_decompositions != self.actions.saturating_sub(shared)
			|| report.shared_decompositions != shared
			|| report.matrix_variants != if self.pairs == 0 { 0 } else { 2 }
			|| report.matrix_pairs != self.pairs
			|| Some(report.retained_bytes) != delta
			|| library.map_or(0, GateRecipeLibrary::len) != self.entries
		{
			eprintln!(
				"{} unexpected {report:?}, ledger change {delta:?}",
				self.name
			);
			return Err(quest::Error::Value("preparation counts"));
		}
		Ok(())
	}
}

fn rotations(distinct: bool) -> quest::Result<Plan> {
	let mut builder = QuantumRegionBuilder::new(3, 0)?;
	for i in 1..=64 {
		let angle = if distinct {
			f64::from(i) / 1024.
		} else {
			0.03125
		};
		builder.gate(Gate::Ry(Angle::radians(angle)?), &[builder.qubit(2)?], &[])?;
	}
	Ok(Program::from_region(builder.finish()?, &[])?
		.verify()?
		.lower()?
		.plan()?)
}

// The product of y rotations has the sum of their angles.
fn rotated(total: f64) -> [Complex64; 8] {
	let (s, c) = (total / 2.).sin_cos();
	std::array::from_fn(|i| Complex64::new(PLUS * if i < 4 { c - s } else { c + s }, 0.))
}

fn bindings() -> quest::Result<(Plan, Plan)> {
	let mut builder = QuantumRegionBuilder::new(3, 0)?;
	let theta = builder.parameter("theta")?;
	for _ in 0..32 {
		let target = [builder.qubit(2)?];
		builder.gate(Gate::Ry(Angle::radians(0.03125)?), &target, &[])?;
		builder.gate(Gate::Ry(Angle::parameter(theta)?), &target, &[])?;
	}
	let template = builder.finish()?;
	let bind = |value| -> quest::Result<_> {
		Ok(Program::from_region(template.clone(), &[(theta, value)])?
			.verify()?
			.lower()?
			.plan()?)
	};
	Ok((bind(0.0625)?, bind(-0.0625)?))
}

fn matrices(shared: bool) -> quest::Result<Plan> {
	let operator = || -> quest::Result<_> {
		let matrix = faer::Mat::from_fn(2, 2, |r, c| match (r, c) {
			(0, 1) => Complex64::i(),
			(1, 0) => Complex64::ONE,
			_ => Complex64::ZERO,
		});
		Ok(
			NumericalOperator::from_view(&matrix, MatrixPolicy::default())?.admit_unitary(
				1e-12,
				MatrixPolicy::default(),
				64,
			)?,
		)
	};
	let first = operator()?;
	let second = if shared { first.clone() } else { operator()? };
	let mut builder = QuantumRegionBuilder::new(3, 0)?;
	let control = builder.qubit(0)?;
	builder.numerical(
		first,
		&[builder.qubit(2)?],
		&[Control::new(control, ControlState::Zero)],
	)?;
	builder.numerical(
		second,
		&[builder.qubit(1)?],
		&[Control::new(control, ControlState::One)],
	)?;
	Ok(Program::from_region(builder.finish()?, &[])?
		.verify()?
		.lower()?
		.plan()?)
}

fn nested() -> quest::Result<Plan> {
	let mut leaf = QuantumRegionBuilder::new(1, 0)?;
	leaf.gate(Gate::Rz(Angle::radians(0.375)?), &[leaf.qubit(0)?], &[])?;
	leaf.global_phase(Angle::radians(0.125)?, &[])?;
	let leaf = OracleFragment::builder(leaf.finish()?.bind(&[])?)
		.matrix_tolerance(1e-12)?
		.build()?;
	let mut middle = QuantumRegionBuilder::new(2, 0)?;
	middle.oracle(
		&leaf,
		&[middle.qubit(0)?],
		&[Control::new(middle.qubit(1)?, ControlState::One)],
	)?;
	let middle = OracleFragment::builder(middle.finish()?.bind(&[])?)
		.matrix_tolerance(1e-12)?
		.build()?;
	let mut builder = QuantumRegionBuilder::new(3, 0)?;
	let targets = [builder.qubit(2)?, builder.qubit(1)?];
	let control = builder.qubit(0)?;
	builder.oracle(
		&middle,
		&targets,
		&[Control::new(control, ControlState::Zero)],
	)?;
	builder.oracle(
		&middle.adjoint(),
		&targets,
		&[Control::new(control, ControlState::One)],
	)?;
	Ok(Program::from_region(builder.finish()?, &[])?
		.verify()?
		.lower()?
		.plan()?)
}

pub fn cases() -> quest::Result<Vec<Case>> {
	let mut cases = Vec::new();
	let limits = RecipeLimits::new(10_000, 64, 16_384)?;
	for (name, plan, actions, total) in [
		("repeated", rotations(false)?, 1, 2.),
		("distinct", rotations(true)?, 64, 2.03125),
	] {
		for (mode, library, seed, entries) in [
			("private", None, None, 0),
			("cold", Some(limits), None, actions),
			("warm", Some(limits), Some(plan.clone()), actions),
		] {
			cases.push(Case {
				name: format!("{name}_{mode}"),
				plan: plan.clone(),
				seed,
				limits: library,
				expected: rotated(total),
				gates: 64,
				actions,
				pairs: 0,
				entries,
			});
		}
	}
	let (a, b) = bindings()?;
	for (name, library, seed, entries) in [
		("binding_private", None, None, 0),
		("binding_changed", Some(limits), Some(a.clone()), 3),
		(
			"binding_full",
			Some(RecipeLimits::new(10_000, 1, 16_384)?),
			Some(a),
			1,
		),
	] {
		cases.push(Case {
			name: name.into(),
			plan: b.clone(),
			seed,
			limits: library,
			expected: rotated(-1.),
			gates: 64,
			actions: 2,
			pairs: 0,
			entries,
		});
	}
	for (name, pairs) in [("matrix_cloned", 1), ("matrix_separate", 2)] {
		cases.push(Case {
			name: name.into(),
			plan: matrices(pairs == 1)?,
			seed: None,
			limits: None,
			expected: std::array::from_fn(|i| {
				let target = if i & 1 == 0 { 4 } else { 2 };
				if i & target == 0 {
					Complex64::new(0., PLUS)
				} else {
					Complex64::new(PLUS, 0.)
				}
			}),
			gates: 0,
			actions: 0,
			pairs,
			entries: 0,
		});
	}
	let nested = nested()?;
	for (name, entries) in [("nested_private", 0), ("nested_warm", 4)] {
		cases.push(Case {
			name: name.into(),
			plan: nested.clone(),
			seed: (entries > 0).then(|| nested.clone()),
			limits: (entries > 0).then_some(limits),
			expected: std::array::from_fn(|i| {
				let phase = match i {
					2 => -0.0625,
					3 => 0.0625,
					6 => 0.3125,
					7 => -0.3125,
					_ => 0.,
				};
				Complex64::from_polar(PLUS, phase)
			}),
			gates: 2,
			actions: 4,
			pairs: 0,
			entries,
		});
	}
	Ok(cases)
}

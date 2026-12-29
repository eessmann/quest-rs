use super::routines::{self, Action, Case, Routine};
use googletest::prelude::*;
use num_complex::Complex64 as C;
use quest_compile::language::{
	classical::{ScalarValue, Width},
	vm::{ClassicalValue, RunOutput},
};

/// Count binding work per written path and quantum work per executed leaf.
/// A power of zero still checks its child. Conjugation checks its outside once.
#[expect(
	clippy::indexing_slicing,
	clippy::arithmetic_side_effects,
	reason = "Small definitions in dependency order"
)]
pub fn expected_output(definitions: &[Routine], spectators: usize) -> Result<RunOutput> {
	let mut work = vec![];
	for def in definitions {
		let phase = usize::from(def.phase_quarters != 0);
		let mut checks = 1 + phase + def.body.len();
		let mut leaves = phase;
		for op in &def.body {
			let (bindings, actions) = match op.action {
				Action::Call {
					routine, repeats, ..
				} => {
					let (child, gates) = work[routine];
					(child, gates * usize::from(repeats))
				}
				Action::Conjugation { outside, middle } => {
					let (v, vg) = work[outside];
					let (a, ag) = work[middle];
					(v + a, 2 * vg + ag)
				}
				Action::Select { zero, one } => {
					let (a, ag) = work[zero];
					let (b, bg) = work[one];
					(a + b, ag + bg)
				}
				_ => (0, 1),
			};
			checks += bindings;
			leaves += actions;
		}
		work.push((checks, leaves));
	}
	let (checks, leaves) = work.pop().or_fail()?;
	let width = definitions.last().or_fail()?.width;
	let answer = ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, 42)?);
	Ok(RunOutput {
		outputs: [("answer".into(), answer)].into(),
		allocated_qubits: width + spectators,
		completed_measurements: 0,
		completed_resets: 0,
		// The source caller charges one index per argument on top of its fixed work.
		steps: 9 + width + checks + leaves,
	})
}

// Same error budget as the original binary64 reference at dimension <= 16.
// Low idle wires only replicate columns. Each row has at most one spectator factor.
pub const TOLERANCE: f64 = 1e-13;

pub struct Example {
	pub input: Vec<C>,
	pub expected: Vec<C>,
}

#[expect(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "At most 64 amplitudes and four spectator states"
)]
pub fn examples(case: &Case, spectators: usize) -> Result<Vec<Example>> {
	let columns = routines::columns(&case.routines);
	let output = routines::apply(&columns, &case.input);
	let stride = 1 << spectators;
	let size = stride * columns.len();
	let mut examples = vec![];
	// Physical matrix U ⊗ I. Spectator bits must agree on input and output.
	for c in 0..size {
		let mut input = vec![C::ZERO; size];
		input[c] = C::ONE;
		let expected = (0..size)
			.map(|r| {
				if r % stride == c % stride {
					columns[c / stride][r / stride]
				} else {
					C::ZERO
				}
			})
			.collect();
		examples.push(Example { input, expected });
	}
	let product = |weights: &[C]| {
		let lift = |active: &[C]| {
			active
				.iter()
				.flat_map(|x| weights.iter().map(move |y| x * y))
				.collect()
		};
		Example {
			input: lift(&case.input),
			expected: lift(&output),
		}
	};
	let mut weights = vec![C::ZERO; stride];
	weights[0] = C::ONE;
	examples.push(product(&weights));
	if spectators > 0 {
		let scale = f64::from(u32::try_from(stride)?).sqrt();
		for (w, phase) in weights.iter_mut().zip([C::ONE, C::I, -C::ONE, -C::I]) {
			*w = phase / scale;
		}
		examples.push(product(&weights));
	}
	Ok(examples)
}

/// Count the distinct signed uses requested by the definitions. A fixed
/// positive repeat reuses one profile. Only the middle of a conjugation
/// inherits controls. These fixtures give each matrix its own allocation.
pub fn expected_profiles(defs: &[Routine]) -> Result<(usize, usize)> {
	let mut pending = vec![(defs.len().checked_sub(1).or_fail()?, Vec::<bool>::new())];
	let mut seen = std::collections::BTreeSet::new();
	let mut pairs = 0usize;
	while let Some((id, outer)) = pending.pop() {
		if !seen.insert((id, outer.clone())) {
			continue;
		}
		for op in &defs.get(id).or_fail()?.body {
			let mut signs = outer.clone();
			signs.extend(op.controls.iter().map(|&(_, bit)| bit));
			match op.action {
				Action::Call {
					routine, repeats, ..
				} if repeats > 0 => pending.push((routine, signs)),
				Action::Conjugation { outside, middle } => {
					pending.push((outside, vec![]));
					pending.push((middle, signs));
				}
				Action::Select { zero, one } => {
					for (child, sign) in [(zero, false), (one, true)] {
						let mut selected = signs.clone();
						selected.push(sign);
						pending.push((child, selected));
					}
				}
				Action::Numerical(_) => pairs = pairs.checked_add(1).or_fail()?,
				_ => {}
			}
		}
	}
	Ok((seen.len(), pairs))
}

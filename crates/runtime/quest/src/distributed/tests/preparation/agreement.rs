//! Valid local plans must still agree before any native materialization.
use super::{
	Invocation, Limits, Placement, PreparedDispatch, assert_rank_count, invoke, publication, run,
	supervise,
};
use crate::{
	Complex64, Error, LanguageError, MatrixPolicy, Numerical, NumericalOperator,
	QuantumRegionBuilder, Routine,
	collective::{Operation, RejectionCause},
};
use googletest::prelude::*;
use quest_compile::language::semantic::CompileLimits;

fn flip(phase: Complex64) -> crate::Result<NumericalOperator> {
	Ok(NumericalOperator::from_fn(
		2,
		MatrixPolicy::default(),
		|row, col| match (row, col) {
			(0, 1) => phase,
			(1, 0) => Complex64::ONE,
			_ => Complex64::ZERO,
		},
	)?)
}

fn numerical(matrix: NumericalOperator) -> crate::Result<Routine<Numerical>> {
	let width = matrix.num_qubits();
	let mut region = QuantumRegionBuilder::new(width, 0)?;
	let wires = (0..width)
		.map(|q| region.qubit(q))
		.collect::<std::result::Result<Vec<_>, _>>()?;
	region.numerical(matrix, &wires, &[])?;
	Ok(Routine::<Numerical>::from_region(
		&region.finish()?,
		0.,
		MatrixPolicy::default(),
		CompileLimits::default(),
	)
	.map_err(LanguageError::from)?)
}

pub(in crate::distributed::tests) fn matrices(
	phase: Complex64,
	shared: bool,
) -> crate::Result<Invocation> {
	let matrix = flip(phase)?;
	let inactive = numerical(if shared {
		matrix.clone()
	} else {
		flip(Complex64::I)?
	})?;
	let active = numerical(matrix)?;
	Ok(invoke! {
		routine pulse[1] = ${active};
		routine unused[1] = ${inactive};
		qubit[4] q;
		adjoint @ negctrl @ pulse q[0],q[2];
	}?)
}

#[derive(Debug, Clone, Copy)]
enum Change {
	NestedAngle,
	Binding,
	Phase,
	Signs,
	Unused,
	Inactive,
	ZeroCount,
	Selection,
	Sharing,
	Matrix,
	Output,
	Steps,
	Register,
}

impl Change {
	fn build(self, changed: bool) -> crate::Result<(Invocation, PreparedDispatch)> {
		let angle = if changed { 0.25_f64.next_up() } else { 0.25 };
		let source = match self {
			Self::NestedAngle => invoke! {
				gate leaf(t) a { rz(tan(t)) a; }
				gate outer(t) a { leaf(t) a; }
				qubit[4] q; outer(${angle}) q[1];
			}?,
			Self::Binding if changed => invoke! {
				gate pair(u,v) a { rx(u) a; ry(v) a; }
				float alpha=0.25; float omega=0.5;
				qubit[4] q; pair(omega,alpha) q[0];
			}?,
			Self::Binding => invoke! {
				gate pair(u,v) a { rx(u) a; ry(v) a; }
				float alpha=0.25; float omega=0.5;
				qubit[4] q; pair(alpha,omega) q[0];
			}?,
			Self::Phase => invoke! {
				gate phased(t) a { gphase(t); h a; }
				qubit[4] q; ctrl @ phased(${angle}) q[2], q[1];
			}?,
			Self::Signs if changed => invoke! { qubit[4] q; ctrl @ negctrl @ x q[0],q[1],q[2]; }?,
			Self::Signs => invoke! { qubit[4] q; negctrl @ ctrl @ x q[0],q[1],q[2]; }?,
			Self::Unused if changed => invoke! { gate spare a { z a; } qubit[4] q; }?,
			Self::Unused => invoke! { gate spare a { x a; } qubit[4] q; }?,
			Self::Inactive => invoke! {
				gate silent(t) a { ry(t) a; }
				qubit[4] q; uint[64] zero = 0; pow(zero) @ silent(${angle}) q[0];
			}?,
			Self::ZeroCount if changed => invoke! { qubit[4] q; pow(0) @ h q[1]; }?,
			Self::ZeroCount => invoke! { qubit[4] q; pow(0) @ h q[0]; }?,
			Self::Selection if changed => invoke! {
				gate one a { h a; } gate two a { h a; } qubit[4] q; two q[0];
			}?,
			Self::Selection => invoke! {
				gate one a { h a; } gate two a { h a; } qubit[4] q; one q[0];
			}?,
			Self::Sharing => matrices(Complex64::I, !changed)?,
			Self::Matrix => matrices(if changed { -Complex64::I } else { Complex64::I }, false)?,
			Self::Output if changed => invoke! { qubit[4] q; output int value=41; }?,
			Self::Steps if changed => invoke! { qubit[4] q; output int value=6*7; }?,
			Self::Output | Self::Steps | Self::Register => {
				invoke! { qubit[4] q; output int value=42; }?
			}
		};
		publication(source)
	}
}

#[gtest]
fn unequal_valid_inputs_reject_in_one_step_and_leave_the_group_usable() -> Result<()> {
	if !supervise(
		"preparation::agreement::unequal_valid_inputs_reject_in_one_step_and_leave_the_group_usable",
		&[2],
	)? {
		return Ok(());
	}
	let (ranks, cases, remaining) = run(Placement::World, Limits::default(), |job| {
		let mut first = job.state_vector(4)?;
		first.init_plus()?;
		let other = job.state_vector(4)?;
		let prior = job.prepare_coherent(&first, || Change::Matrix.build(false))?;
		let before = job.view().allocated_bytes();
		let mut cases = Vec::new();
		for case in [
			Change::NestedAngle,
			Change::Binding,
			Change::Phase,
			Change::Signs,
			Change::Unused,
			Change::Inactive,
			Change::ZeroCount,
			Change::Selection,
			Change::Sharing,
			Change::Matrix,
			Change::Output,
			Change::Steps,
			Change::Register,
		] {
			let changed = job.rank() == 1;
			let selected = if matches!(case, Change::Register) && changed {
				&other
			} else {
				&first
			};
			let refused = job.prepare_coherent(selected, || case.build(changed)).err();
			let after = job.view().allocated_bytes();
			let retry = job.prepare_coherent(&first, || case.build(true))?;
			let pairs = retry.preparation_report().matrix_pairs;
			let second = job.prepare_coherent(selected, || case.build(changed)).err();
			retry.release()?;
			let mut column = [Complex64::ZERO; 16];
			for (index, entry) in column.iter_mut().enumerate() {
				*entry = first.amplitude(index)?;
			}
			let released = job.view().allocated_bytes();
			cases.push((
				case, refused, second, before, after, released, pairs, column,
			));
		}
		prior.release()?;
		first.release()?;
		other.release()?;
		Ok((job.ranks(), cases, job.view().allocated_bytes()))
	})?
	.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	for (case, refused, second, before, after, released, pairs, column) in cases {
		let (Some(Error::Rejected(a)), Some(Error::Rejected(b))) = (refused, second) else {
			return fail!("expected collective rejection for {case:?}");
		};
		for error in [a, b] {
			verify_eq!(error.operation(), Operation::Prepare)?;
			verify_eq!(error.cause(), RejectionCause::CommonInputsDiffer)?;
		}
		// Only the successful preparation occurred between the two refusals.
		verify_eq!(b.sequence().get().checked_sub(a.sequence().get()), Some(2))?;
		verify_eq!([after, released], [before; 2])?;
		verify_eq!(
			pairs,
			usize::from(matches!(case, Change::Matrix | Change::Sharing))
		)?;
		// Four-qubit plus has exactly representable, equal real entries.
		verify_eq!(column, [Complex64::new(0.25, 0.); 16])?;
	}
	verify_eq!(remaining, 0)
}

// A five-wire dense handle and its upload outgrow the temporary source
// walk. At two ranks all 32 local amplitudes are required by the gate.
fn dense() -> crate::Result<(Invocation, PreparedDispatch)> {
	let matrix = NumericalOperator::from_fn(32, MatrixPolicy::default(), |row, col| {
		if row == col ^ 1 {
			Complex64::I
		} else {
			Complex64::ZERO
		}
	})?;
	let pulse = numerical(matrix)?;
	publication(invoke! {
		routine dense[5] = ${pulse};
		qubit[6] q; dense q[0],q[1],q[2],q[3],q[4];
	}?)
}

// Locate the actual peak by applying unrelated pressure on one rank. This
// never inspects the owner layout. The exact and short jobs below start
// with real node/rank limits and have no injected pressure.
pub(in crate::distributed::tests) fn calibrate<'job>(
	job: &crate::distributed::Job<'job>,
	state: &crate::distributed::StateVector<'_, 'job>,
	build: impl Fn() -> crate::Result<(Invocation, PreparedDispatch)>,
) -> crate::Result<usize> {
	let view = job.view();
	let mut low = view.allocated_bytes();
	let mut high = 1 << 20;
	while low < high {
		let mid = low.midpoint(high);
		let pressure = if job.rank() == 0 {
			view.memory_budget()
				.bytes()
				.checked_sub(mid)
				.ok_or(Error::Overflow)?
		} else {
			0
		};
		let _other = view.resources.reserve(pressure)?;
		if let Ok(plan) = job.prepare_coherent(state, &build) {
			plan.release()?;
			high = mid;
		} else {
			low = mid.checked_add(1).ok_or(Error::Overflow)?;
		}
	}
	Ok(high)
}

#[gtest]
fn the_live_register_uploads_and_other_plans_share_the_preparation_limit() -> Result<()> {
	use super::super::{CHILD, is_world_root, launch};
	use crate::MemoryBudget;
	const NAME: &str = "preparation::agreement::the_live_register_uploads_and_other_plans_share_the_preparation_limit";
	const LIMIT: &str = "QUEST_TEST_PLAN_BYTES";
	const FITS: &str = "QUEST_TEST_PLAN_EXACT";
	const SCOPE: &str = "QUEST_TEST_PLAN_SCOPE";
	if std::env::var(CHILD).as_deref() != Ok(NAME) {
		for (ranks, scope) in [(1, "node"), (2, "rank")] {
			let output = launch(NAME, ranks, &[])?;
			let exact = output
				.split_once("peak=")
				.or_fail()?
				.1
				.split_whitespace()
				.next()
				.or_fail()?
				.parse::<usize>()?;
			for (bytes, expected) in [(exact, "yes"), (exact.checked_sub(1).or_fail()?, "no")] {
				launch(
					NAME,
					ranks,
					&[
						(LIMIT, &bytes.to_string()),
						(FITS, expected),
						(SCOPE, scope),
					],
				)?;
			}
		}
		return Ok(());
	}
	let root = is_world_root()?;
	let limit = std::env::var(LIMIT)
		.ok()
		.map(|s| s.parse::<usize>())
		.transpose()?;
	let mut limits = Limits::default();
	if let Some(bytes) = limit {
		if std::env::var(SCOPE)? == "node" {
			limits.node = MemoryBudget::new(bytes);
		} else if root {
			limits.rank = MemoryBudget::new(bytes);
		}
	}
	let (ranks, peak, before, during, after, result, amplitude, report, empty) =
		run(Placement::World, limits, |job| {
			let mut state = job.state_vector(6)?;
			state.init_zero()?;
			let earlier = job.prepare_coherent(&state, dense)?;
			let before = job.view().allocated_bytes();
			let peak = if let Some(bytes) = limit {
				bytes
			} else {
				calibrate(job, &state, dense)?
			};
			let next = job.prepare_coherent(&state, dense);
			let during = job.view().allocated_bytes();
			let result = match next {
				Ok(plan) => {
					let report = plan.preparation_report();
					plan.release()?;
					Ok(report)
				}
				Err(e) => Err(e),
			};
			let after = job.view().allocated_bytes();
			let amplitude = state.amplitude(0)?;
			earlier.release()?;
			let retry = job.prepare_coherent(&state, dense)?;
			let report = retry.preparation_report();
			state.release()?;
			retry.release()?;
			Ok((
				job.ranks(),
				peak,
				before,
				during,
				after,
				result,
				amplitude,
				report,
				job.view().allocated_bytes(),
			))
		})?
		.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	if limit.is_none() && root {
		println!("peak={peak} ");
	}
	verify_eq!(after, before)?;
	verify_eq!(amplitude, Complex64::ONE)?;
	verify_eq!(empty, 0)?;
	verify_gt!(before, report.retained_bytes)?;
	verify_eq!(report.matrix_pairs, 1)?;
	if std::env::var(FITS).as_deref() == Ok("no") {
		verify_eq!(during, before)?;
		if root {
			let Err(Error::Budget {
				requested,
				available,
			}) = result
			else {
				return fail!("expected a storage refusal, got {result:?}");
			};
			verify_eq!(available.checked_add(1), Some(requested))?;
		} else {
			verify_true!(
				matches!(result, Err(Error::Rejected(e)) if e.cause() == RejectionCause::AnotherRank)
			)?;
		}
	} else {
		verify_eq!(result?, report)?;
		verify_eq!(during.checked_sub(before), Some(report.retained_bytes))?;
		// At least one complete binary64 matrix upload was temporary.
		verify_ge!(peak.checked_sub(during).or_fail()?, 32 * 32 * 16)?;
	}
	Ok(())
}

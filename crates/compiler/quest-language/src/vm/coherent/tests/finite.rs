//! Selected finite entries are independent of their publication's main.
use super::{Trace, linked};
use crate::{
	Angle, GateKind, KrausChannel, MatrixPolicy, Numerical, NumericalOperator, QuantumPayload,
	Routine, Unitary,
	quantum::{Control, ControlState, Gate, QuantumRegionBuilder},
	routine::{
		BoundInvocation, Coherent, inspect,
		link::{Import, link},
	},
	semantic::{CompileLimits, builder::Builder, linked_with_captures},
	ssa::Captures,
	vm::{
		DispatchId, FiniteReplay, GateRequest, InterpreterLimits, QuantumBackend, QuantumControl,
		RuntimeCause,
		direct::prepared::{FiniteDispatch, FiniteSite, PreparedInvocations, Progress},
	},
};
use googletest::prelude::*;
use std::io;

fn detached<K: Coherent>(handle: &Routine<K>, channel: bool) -> Result<Routine<K>> {
	let limits = CompileLimits::default();
	let mut builder = Builder::new()?;
	let q = builder.qubit("q", 1)?;
	let mut bank = Captures::default();
	if channel {
		let policy = MatrixPolicy::default();
		let identity = NumericalOperator::from_fn(2, policy, |r, c| f64::from(r == c).into())?;
		let value = KrausChannel::new(vec![identity], 0.0, policy)?;
		bank.quantum =
			std::collections::BTreeMap::from([(0, QuantumPayload::Channel(value))]).into();
		builder.payload(0, &[q])?;
	}
	let input = linked_with_captures(builder.finish(limits)?.syntax(), &bank, limits)?;
	let table = input.program();
	let import = Import::new(table.routine_id(table.routines.len()), handle);
	let owner = link(table, input.captures(), &[import], limits)?;
	verify_eq!(owner.verified().requirements().channel(), channel)?;
	verify_false!(owner.verified().requirements().matrix())?;
	Ok(owner.routine(*owner.declarations().first().or_fail()?)?)
}

fn single<K: Coherent>(handle: Routine<K>) -> Result<BoundInvocation> {
	let region = QuantumRegionBuilder::new(1, 0)?.finish()?;
	Ok(inspect::bind(
		&region,
		handle,
		&[region.qubit(0)?],
		&[],
		&[],
		&[],
	)?)
}

#[gtest]
fn finite_requirements_follow_only_the_selected_active_entry() -> Result<()> {
	let limits = CompileLimits::default();
	let mut h = QuantumRegionBuilder::new(1, 0)?;
	h.gate(Gate::H, &[h.qubit(0)?], &[])?;
	let gate = Routine::<Unitary>::from_region(&h.finish()?, limits)?;
	let h = single(detached(&gate, true)?)?;
	let mut trace = Trace::default();
	let run = |call: &BoundInvocation, trace: &mut Trace| -> Result<usize> {
		Ok(FiniteReplay::new(call, usize::MAX)?
			.run(usize::MAX, usize::MAX, trace, None, |_| Ok(()))?)
	};
	run(&h, &mut trace)?;
	verify_eq!(trace.0, vec![(GateKind::H, vec![], vec![0], vec![], false)])?;

	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let policy = MatrixPolicy::default();
	let matrix = NumericalOperator::from_fn(2, policy, |r, c| f64::from(r != c).into())?;
	b.gate(Gate::H, &[b.qubit(0)?], &[])?;
	b.numerical(matrix, &[b.qubit(0)?], &[])?;
	let numerical = Routine::<Numerical>::from_region(&b.finish()?, 0.0, policy, limits)?;
	let skipped = linked(&numerical.repeat(0)?, &[0], &[])?;
	let skipped = single(Routine::<Numerical>::from_verified(
		&skipped,
		skipped.program().entry,
	)?)?;
	let mut inactive = Trace::default();
	run(&skipped, &mut inactive)?;
	verify_true!(inactive.0.is_empty())?;
	let nested = linked(&numerical, &[0], &[])?;
	let root = detached(
		&Routine::<Numerical>::from_verified(&nested, nested.program().entry)?,
		false,
	)?;
	let mut trace = Trace::default();
	run(&single(root.repeat(0)?)?, &mut trace)?;
	let call = single(root)?;
	let error = FiniteReplay::new(&call, usize::MAX)?
		.run(usize::MAX, usize::MAX, &mut trace, None, |_| Ok(()))
		.err()
		.or_fail()?;
	verify_true!(matches!(error.cause, RuntimeCause::Unsupported("matrix")))?;
	verify_true!(trace.0.is_empty())?;
	let mut plan = PreparedInvocations::new([&h, &call].into_iter(), usize::MAX)?;
	let first = plan.sites().next().or_fail()?;
	let err = plan
		.run(first, progress(), InterpreterLimits::default(), &mut trace)
		.err()
		.or_fail()?;
	verify_true!(matches!(err.cause, RuntimeCause::Unsupported("matrix")))?;
	verify_true!(trace.0.is_empty())?;
	let empty =
		single(Routine::<Numerical>::from_verified(&nested, nested.program().entry)?.repeat(0)?)?;
	let mut plan = PreparedInvocations::new([&h, &empty].into_iter(), usize::MAX)?;
	let first = plan.sites().next().or_fail()?;
	plan.run(first, progress(), InterpreterLimits::default(), &mut trace)?;
	verify_eq!(trace.0, vec![(GateKind::H, vec![], vec![0], vec![], false)])
}

fn rotations() -> Result<Vec<BoundInvocation>> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(b.parameter("theta")?)?;
	b.gate(Gate::Rz(theta.negated()?), &[b.qubit(0)?], &[])?;
	let source = b.finish()?;
	let leaf = || Routine::<Unitary>::from_region(&source, CompileLimits::default());
	let root = leaf()?;
	let caller = QuantumRegionBuilder::new(3, 0)?.finish()?;
	let [a, b, c] = [caller.qubit(0)?, caller.qubit(1)?, caller.qubit(2)?];
	let signs = [
		Control::new(b, ControlState::One),
		Control::new(c, ControlState::Zero),
	];
	let reverse = [
		Control::new(a, ControlState::Zero),
		Control::new(c, ControlState::One),
	];
	let bind = |handle, target, controls: &[Control], theta| -> Result<_> {
		Ok(inspect::bind(
			&caller,
			handle,
			&[target],
			controls,
			&[Angle::radians(theta)?],
			&[],
		)?)
	};
	Ok(vec![
		bind(root.repeat(2)?, a, &signs, 0.25)?,
		bind(leaf()?, b, &reverse, 0.5)?,
		bind(
			root.adjoint(),
			c,
			&[
				Control::new(a, ControlState::One),
				Control::new(b, ControlState::Zero),
			],
			-0.0,
		)?,
		bind(root, b, &reverse, -0.125)?,
		bind(leaf()?.repeat(0)?, a, &[], 0.0)?,
	])
}

#[gtest]
fn finite_lanes_share_only_the_same_snapshot_and_ordered_signs() -> Result<()> {
	let calls = rotations()?;
	let prepare = || PreparedInvocations::new(calls.iter(), usize::MAX);
	let plan = prepare()?;
	let fresh = prepare()?;
	verify_eq!(plan.prepared_routine_profiles(), 3)?;
	let mut groups = plan.dispatches();
	let first = groups.next().or_fail()?;
	verify_eq!(first.gates().count(), 2)?;
	verify_eq!(groups.next().or_fail()?.gates().count(), 1)?;
	verify_eq!(groups.next().or_fail()?.gates().count(), 0)?;
	verify_eq!(
		plan.sites()
			.map(FiniteSite::publication)
			.collect::<Vec<_>>(),
		[0, 1, 0, 0, 2]
	)?;
	for id in first.gates() {
		verify_true!(first.clone().binding(id).is_some())?;
		verify_true!(fresh.dispatches().all(|d| d.binding(id).is_none()))?;
	}
	Ok(())
}

#[derive(Default)]
struct Recorded {
	trace: Trace,
	ids: Vec<DispatchId>,
	fail_at: Option<usize>,
}

impl QuantumBackend for Recorded {
	type Error = io::Error;
	fn apply_prepared_gate(&mut self, id: DispatchId, request: GateRequest<'_>) -> io::Result<()> {
		if self.fail_at == Some(self.ids.len()) {
			return Err(io::Error::other("injected gate failure"));
		}
		self.ids.push(id);
		self.trace.apply_gate(request)
	}
	fn apply_gate(&mut self, _: GateRequest<'_>) -> io::Result<()> {
		Err(io::Error::other("missing lane"))
	}
	fn measure(&mut self, q: usize) -> io::Result<bool> {
		self.trace.measure(q)
	}
	fn reset(&mut self, q: usize) -> io::Result<()> {
		self.trace.reset(q)
	}
	fn barrier(&mut self, q: &[usize]) -> io::Result<()> {
		self.trace.barrier(q)
	}
}

fn progress() -> Progress<'static> {
	Progress {
		steps: 9,
		context: &[],
		instruction: 7,
		span: None,
		completed_measurements: 2,
		completed_resets: 3,
	}
}

#[gtest]
fn replay_uses_the_original_actuals_and_rejects_a_foreign_site_before_effects() -> Result<()> {
	let calls = rotations()?;
	let mut plan = PreparedInvocations::new(calls.iter(), usize::MAX)?;
	let mut trace = Recorded::default();
	let foreign = PreparedInvocations::new(calls.iter(), usize::MAX)?
		.sites()
		.next()
		.or_fail()?;
	let limits = InterpreterLimits::default();
	verify_true!(plan.run(foreign, progress(), limits, &mut trace).is_err())?;
	verify_true!(trace.ids.is_empty())?;
	let sites = plan.sites().collect::<Vec<_>>();
	for (site, steps) in sites.into_iter().zip([13, 12, 12, 12, 11]) {
		verify_eq!(plan.run(site, progress(), limits, &mut trace)?, steps)?;
	}
	let [a, b, c] = <[DispatchId; 3]>::try_from(
		plan.dispatches()
			.flat_map(FiniteDispatch::gates)
			.collect::<Vec<_>>(),
	)
	.ok()
	.or_fail()?;
	verify_eq!(trace.ids, [a, a, c, a, b])?;
	let controls = |x, y| {
		vec![
			QuantumControl {
				qubit: x,
				positive: true,
			},
			QuantumControl {
				qubit: y,
				positive: false,
			},
		]
	};
	let first = (GateKind::Rz, vec![-0.25], vec![0], controls(1, 2), false);
	let mut reversed = controls(2, 0);
	reversed.reverse();
	verify_eq!(
		trace.trace.0,
		[
			first.clone(),
			first,
			(GateKind::Rz, vec![-0.5], vec![1], reversed.clone(), false),
			(GateKind::Rz, vec![0.0], vec![2], controls(0, 1), true),
			(GateKind::Rz, vec![0.125], vec![1], reversed, false)
		]
	)?;
	verify_eq!(
		trace
			.trace
			.0
			.get(3)
			.or_fail()?
			.1
			.first()
			.or_fail()?
			.to_bits(),
		0.0_f64.to_bits()
	)
}

fn source_calls() -> Result<Vec<BoundInvocation>> {
	let source = crate::SourceSnapshot::new(
		crate::SourceId::new(21),
		"selected",
		include_str!("../../reference/corpus/runner/shared.qasm"),
	);
	let owner = crate::semantic::linked(
		&crate::syntax::parse_source(&source)?,
		CompileLimits::default(),
	)?;
	let entry = |name: &str| -> Result<_> {
		let id = owner
			.program()
			.routines
			.iter()
			.find(|r| r.name == name)
			.or_fail()?
			.id;
		Ok(Routine::<Unitary>::from_verified(&owner, id)?)
	};
	let caller = QuantumRegionBuilder::new(1, 0)?.finish()?;
	let theta = Angle::radians;
	let bind = |handle, angle| -> Result<_> {
		Ok(inspect::bind(
			&caller,
			handle,
			&[caller.qubit(0)?],
			&[],
			&[theta(angle)?],
			&[],
		)?)
	};
	let root = entry("level1")?.adjoint();
	Ok(vec![
		bind(root.clone(), 2.0)?,
		bind(entry("leaf")?, 4.0)?,
		bind(root.clone(), 1.0)?,
		bind(root.repeat(0)?, 1.0)?,
	])
}

#[gtest]
fn checked_sites_restore_their_scalar_prologue_after_other_sites_and_a_late_failure() -> Result<()>
{
	let calls = source_calls()?;
	let mut plan = PreparedInvocations::new(calls.iter(), usize::MAX)?;
	// level1 and its shared leaf. A direct leaf site uses the same row.
	verify_eq!(plan.prepared_routine_profiles(), 2)?;
	let mut sites = plan.sites().collect::<Vec<_>>().into_iter();
	let root = sites.next().or_fail()?;
	let leaf = sites.next().or_fail()?;
	let failing = sites.next().or_fail()?;
	let zero = sites.next().or_fail()?;
	// Two ten-step leaves, nine splitter steps, four replay steps
	// in the splitter and four more at the root, after nine prior steps.
	let limits = InterpreterLimits {
		steps: 46,
		call_frames: 2,
		storage_bytes: plan.scratch_bytes(),
	};
	let checked = plan.check(root, progress(), limits)?;
	verify_eq!(checked.steps(), 46)?;
	let mut trace = Recorded::default();
	let mut fresh = PreparedInvocations::new(calls.iter(), usize::MAX)?;
	verify_true!(fresh.run_checked(&checked, &mut trace).is_err())?;
	for bad in [failing, zero] {
		let err = plan
			.run(bad, progress(), limits, &mut trace)
			.err()
			.or_fail()?;
		verify_true!(matches!(
			err.cause,
			RuntimeCause::Value(crate::classical::ValueError::DivisionByZero)
		))?;
		verify_eq!(err.context.len(), 2)?;
		verify_eq!(err.completed_measurements, 2)?;
		verify_eq!(err.completed_resets, 3)?;
		verify_eq!(
			err.span.or_fail()?.range().start,
			include_str!("../../reference/corpus/runner/shared.qasm")
				.find("1.0 /")
				.or_fail()?
		)?;
	}
	verify_true!(trace.ids.is_empty())?;
	let other = plan.check(leaf, progress(), limits)?;
	plan.run_checked(&other, &mut trace)?;
	plan.run_checked(&checked, &mut trace)?;
	plan.run_checked(&other, &mut trace)?;
	let x = |inverse| (GateKind::X, vec![], vec![0], vec![], inverse);
	let rz = |value, inverse| (GateKind::Rz, vec![value], vec![0], vec![], inverse);
	verify_eq!(
		trace.trace.0,
		[
			x(false),
			rz(0.25, false),
			rz(1.0, true),
			x(true),
			rz(0.5, true),
			x(true),
			x(false),
			rz(0.25, false)
		]
	)
}

#[gtest]
fn caller_limits_and_backend_failure_keep_the_original_progress_and_recover() -> Result<()> {
	let calls = source_calls()?;
	let mut plan = PreparedInvocations::new(calls.iter(), usize::MAX)?;
	let root = plan.sites().next().or_fail()?;
	let bytes = plan.scratch_bytes();
	let limits = InterpreterLimits {
		steps: 46,
		call_frames: 2,
		storage_bytes: bytes,
	};
	let mut backend = Recorded::default();
	let span = crate::SourceSpan::location(crate::SourceId::new(3), 5..8)?;
	let progress = || Progress {
		span: Some(span),
		..progress()
	};
	for (i, short) in [
		InterpreterLimits {
			steps: 45,
			..limits
		},
		InterpreterLimits {
			call_frames: 1,
			..limits
		},
		InterpreterLimits {
			storage_bytes: bytes.checked_sub(1).or_fail()?,
			..limits
		},
	]
	.into_iter()
	.enumerate()
	{
		let error = plan
			.run(root, progress(), short, &mut backend)
			.err()
			.or_fail()?;
		verify_true!(matches!(
			(i, error.cause),
			(0, RuntimeCause::StepLimit)
				| (1, RuntimeCause::FrameLimit)
				| (2, RuntimeCause::StorageLimit)
		))?;
		verify_eq!(error.completed_measurements, 2)?;
		verify_eq!(error.completed_resets, 3)?;
		verify_true!(backend.ids.is_empty())?;
	}
	backend.fail_at = Some(2);
	let error = plan
		.run(root, progress(), limits, &mut backend)
		.err()
		.or_fail()?;
	verify_true!(matches!(error.cause, RuntimeCause::Backend(_)))?;
	verify_eq!(error.completed_measurements, 2)?;
	verify_eq!(error.completed_resets, 3)?;
	verify_eq!(error.instruction, Some(7))?;
	verify_eq!(error.block, None)?;
	verify_eq!(error.span.as_deref(), Some(&span))?;
	verify_true!(error.context.is_empty())?;
	verify_eq!(backend.ids.len(), 2)?;
	backend.fail_at = None;
	verify_eq!(plan.run(root, progress(), limits, &mut backend)?, 46)?;
	verify_eq!(backend.ids.len(), 6)
}

#[gtest]
fn one_and_a_million_repeats_admit_the_same_storage_and_allocate_nothing_on_replay() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::X, &[builder.qubit(0)?], &[])?;
	let gate = Routine::<Unitary>::from_region(&builder.finish()?, CompileLimits::default())?;
	let caller = QuantumRegionBuilder::new(5, 0)?.finish()?;
	let controls = [Control::new(caller.qubit(0)?, ControlState::Zero)];
	let measure = |count| -> Result<_> {
		let call = inspect::bind(
			&caller,
			gate.repeat(count)?,
			&[caller.qubit(4)?],
			&controls,
			&[],
			&[],
		)?;
		let build = |bytes| PreparedInvocations::new(std::iter::once(&call), bytes);
		let mut result = None;
		let allocation = allocation_counter::measure(|| result = Some(build(usize::MAX)));
		let first = result.or_fail()??;
		let peak = first.peak_bytes();
		verify_le!(usize::try_from(allocation.bytes_max)?, peak)?;
		let error = build(peak.checked_sub(1).or_fail()?).err().or_fail()?;
		verify_true!(matches!(error.cause, RuntimeCause::StorageLimit))?;
		let mut plan = build(peak)?;
		verify_eq!(plan.retained_bytes(), first.retained_bytes())?;
		verify_eq!(plan.dispatches().next().or_fail()?.gates().count(), 1)?;
		let site = plan.sites().next().or_fail()?;
		let limits = InterpreterLimits {
			steps: count.checked_add(11).or_fail()?,
			call_frames: 1,
			storage_bytes: plan.scratch_bytes(),
		};
		let mut backend = super::Counter::default();
		let mut run = None;
		let open = allocation_counter::measure(|| {
			run = Some(plan.run(site, progress(), limits, &mut backend));
		});
		verify_eq!(run.take().or_fail()??, limits.steps)?;
		verify_eq!(backend.0, count)?;
		verify_eq!(open.count_total, 0)?;
		let checked = plan.check(site, progress(), limits)?;
		let warm =
			allocation_counter::measure(|| run = Some(plan.run_checked(&checked, &mut backend)));
		verify_eq!(run.or_fail()??, limits.steps)?;
		verify_eq!(backend.0, count.checked_mul(2).or_fail()?)?;
		verify_eq!(warm.count_total, 0)?;
		Ok((
			plan.retained_bytes(),
			peak,
			plan.scratch_bytes(),
			allocation.count_total,
			allocation.bytes_total,
			allocation.bytes_max,
		))
	};
	verify_eq!(measure(1)?, measure(1_000_000)?)
}

struct Alternating {
	lane: DispatchId,
	angle: f64,
	adjoint: bool,
	position: usize,
}

impl Alternating {
	fn matches(&self, targets: &[usize], controls: &[QuantumControl], adjoint: bool) -> bool {
		adjoint == self.adjoint
			&& targets == [usize::from(adjoint)]
			&& controls
				== [QuantumControl {
					qubit: usize::from(!adjoint),
					positive: false,
				}]
	}
}

impl QuantumBackend for Alternating {
	type Error = io::Error;
	const MATRIX: Option<crate::vm::MatrixHandler<Self>> = Some(|obs, request| {
		if !obs.matches(request.targets, request.controls, request.adjoint)
			|| request.capture != 0
			|| obs.position != usize::from(obs.adjoint)
		{
			return Err(io::Error::other("wrong matrix request"));
		}
		obs.position = obs.position.saturating_add(1);
		Ok(())
	});
	fn apply_prepared_gate(&mut self, id: DispatchId, request: GateRequest<'_>) -> io::Result<()> {
		if self.lane != id
			|| !self.matches(request.targets, request.controls, request.inverse)
			|| request.gate != GateKind::Rz
			|| request.parameters.len() != 1
			|| self.position != usize::from(!self.adjoint)
		{
			return Err(io::Error::other("wrong prepared rotation"));
		}
		self.angle = *request
			.parameters
			.first()
			.ok_or_else(|| io::Error::other("missing angle"))?;
		self.position = self.position.saturating_add(1);
		Ok(())
	}
	fn apply_gate(&mut self, _: GateRequest<'_>) -> io::Result<()> {
		Err(io::Error::other("missing lane"))
	}
	fn reset(&mut self, _: usize) -> io::Result<()> {
		Err(io::Error::other("unexpected reset"))
	}
	fn measure(&mut self, _: usize) -> io::Result<bool> {
		Err(io::Error::other("unexpected measurement"))
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Err(io::Error::other("unexpected fence"))
	}
}

#[gtest]
fn matrix_and_angle_sites_bind_the_actual_operands_without_new_replay_buffers() -> Result<()> {
	for affine in [false, true] {
		let limits = CompileLimits::default();
		let policy = MatrixPolicy::default();
		let mut b = QuantumRegionBuilder::new(1, 0)?;
		let theta = Angle::parameter(b.parameter("theta")?)?;
		let angle = if affine {
			theta
				.scaled_ratio(2.into(), 3.into())?
				.added(&Angle::pi(1, 7)?)?
		} else {
			theta.negated()?
		};
		let matrix = NumericalOperator::from_fn(2, policy, |r, c| f64::from(r != c).into())?;
		b.numerical(matrix, &[b.qubit(0)?], &[])?;
		b.gate(Gate::Rz(angle), &[b.qubit(0)?], &[])?;
		let gate = Routine::<Numerical>::from_region(&b.finish()?, 0.0, policy, limits)?;
		let mut caller = QuantumRegionBuilder::new(2, 0)?;
		let parameter = caller.parameter("actual")?;
		let caller = caller.finish()?;
		let bind = |gate, a, b, theta| -> Result<_> {
			Ok(inspect::bind(
				&caller,
				gate,
				&[caller.qubit(a)?],
				&[Control::new(caller.qubit(b)?, ControlState::Zero)],
				&[Angle::parameter(parameter)?],
				&[(parameter, theta)],
			)?)
		};
		let calls = [
			bind(gate.clone(), 0, 1, -0.0)?,
			bind(gate.adjoint(), 1, 0, 3.0)?,
		];
		let mut plan = PreparedInvocations::new(calls.iter(), usize::MAX)?;
		let exact = plan.peak_bytes();
		let tight = PreparedInvocations::new(calls.iter(), exact)?;
		verify_eq!(tight.retained_bytes(), plan.retained_bytes())?;
		verify_true!(
			PreparedInvocations::new(calls.iter(), exact.checked_sub(1).or_fail()?).is_err()
		)?;
		let dispatch = plan.dispatches().next().or_fail()?.clone();
		let lane = dispatch.gates().next().or_fail()?;
		verify_eq!(dispatch.gates().count(), 1)?;
		verify_eq!(
			dispatch
				.matrices()
				.map(|(id, _, signs)| (id, signs))
				.collect::<Vec<_>>(),
			[(0, [false].as_slice())]
		)?;
		let sites = plan.sites().collect::<Vec<_>>();
		let limits = InterpreterLimits::default();
		let mut backend = Alternating {
			lane,
			angle: 0.,
			adjoint: false,
			position: 0,
		};
		for &site in sites.iter().chain(&sites) {
			let mut run = None;
			backend.position = 0;
			let first = allocation_counter::measure(|| {
				run = Some(plan.run(site, progress(), limits, &mut backend));
			});
			run.take().or_fail()??;
			verify_eq!(backend.position, 2)?;
			let checked = plan.check(site, progress(), limits)?;
			backend.position = 0;
			let repeat = allocation_counter::measure(|| {
				run = Some(plan.run_checked(&checked, &mut backend));
			});
			run.or_fail()??;
			verify_eq!(backend.position, 2)?;
			if affine {
				// At most one binary64 rounding of pi/7 and a final addition.
				let expected = std::f64::consts::PI / 7.0 + if backend.adjoint { 2.0 } else { 0.0 };
				verify_le!((backend.angle - expected).abs(), 1e-15)?;
				verify_le!(usize::try_from(repeat.bytes_max)?, plan.scratch_bytes())?;
				eprintln!(
					"Rz(2 theta / 3 + pi / 7), adjoint = {}. First {first:?}, checked {repeat:?}",
					backend.adjoint
				);
			} else {
				let expected = if backend.adjoint { -3.0_f64 } else { 0.0 };
				verify_eq!(backend.angle.to_bits(), expected.to_bits())?;
				verify_eq!(first.count_total, 0)?;
				verify_eq!(repeat.count_total, 0)?;
			}
			backend.adjoint = !backend.adjoint;
		}
	}
	Ok(())
}

#[gtest]
fn observed_gate_uses_combine_shared_roots_and_preserve_ordered_controls() -> Result<()> {
	use crate::vm::direct::prepared::ProfileOperation;
	let calls = rotations()?;
	let mut gates = Vec::new();
	let plan = PreparedInvocations::observe(calls.iter(), usize::MAX, |operation, visits| {
		if let ProfileOperation::Gate(kind, signs) = operation {
			gates.push((kind, signs.values().collect::<Vec<_>>(), visits));
		}
	})?;
	verify_eq!(plan.dispatches().flat_map(FiniteDispatch::gates).count(), 3)?;
	verify_eq!(gates.len(), 3)?;
	verify_eq!(
		gates
			.iter()
			.filter(|(kind, signs, count)| *kind == GateKind::Rz
				&& signs == &[false, true]
				&& *count == Some(1))
			.count(),
		2
	)?;
	verify_true!(gates.contains(&(GateKind::Rz, vec![true, false], Some(3))))?;

	let mut observed = Vec::new();
	// Each level1 caller has two calls to leaf, which also has a direct site.
	let calls = source_calls()?;
	let plan = PreparedInvocations::observe(calls.iter(), usize::MAX, |operation, visits| {
		if let ProfileOperation::Gate(kind, _) = operation {
			observed.push((kind, visits));
		}
	})?;
	verify_eq!(plan.prepared_routine_profiles(), 2)?;
	verify_eq!(observed, [(GateKind::X, Some(5)), (GateKind::Rz, Some(5))])?;

	// A closed caller may need to reject overflow, while an open caller
	// can still select just the short site with its own step limit.
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	body.gate(Gate::X, &[body.qubit(0)?], &[])?;
	let x = Routine::<Unitary>::from_region(&body.finish()?, CompileLimits::default())?;
	let calls = [single(x.clone())?, single(x.repeat(usize::MAX)?)?];
	observed.clear();
	let mut plan = PreparedInvocations::observe(calls.iter(), usize::MAX, |operation, visits| {
		if let ProfileOperation::Gate(kind, _) = operation {
			observed.push((kind, visits));
		}
	})?;
	verify_eq!(observed, [(GateKind::X, None)])?;
	let first = plan.sites().next().or_fail()?;
	let mut trace = Trace::default();
	plan.run(first, progress(), InterpreterLimits::default(), &mut trace)?;
	verify_eq!(trace.0, vec![(GateKind::X, vec![], vec![0], vec![], false)])
}

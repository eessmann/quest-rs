//! PROTOTYPE: does running both QSVT response branches at once save time?
//! `halved_schedule_probe <cpu|mpi|replay> <system qubits> <degree> <samples> <top|low> <terms>`
#![allow(clippy::all, clippy::pedantic, clippy::restriction, clippy::nursery)]
#[cfg(quest_native_mpi)]
#[path = "support/mpi.rs"]
mod coordination;
use quest::qsvt::matching_lcu::MatchingLcuLimits;
use quest::qsvt::replay_native::ReplayGateExecutor;
use quest::qsvt::source_transform::*;
use quest::{Complex64 as C, Environment, QubitCount};
use quest_numerics::{SparseFormat, SparseLimits, SparseMatrix};
use quest_qsvt::NumericalPolicy;
use quest_qsvt::matching::{CyclicPartition, MatchingEncoding, MatchingShard};
use quest_qsvt::portfolio::{PortfolioLimits, WeightedLcu};
use quest_qsvt::replay::{ReplayEncoding, ReplayTransform, TransformSchedule};
use std::time::Instant;
type R<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Case {
	mode: String,
	system: usize,
	degree: usize,
	samples: usize,
	top: bool,
	terms: usize,
}
fn policy() -> NumericalPolicy {
	NumericalPolicy { max_bytes: 1 << 33 }
}
/// A complex five-point stencil: up to five entries in a row, as in the CFD operators.
fn encoding(system: usize, term: usize) -> R<MatchingEncoding> {
	let n = 1usize << system;
	let side = 1usize << (system / 2);
	let mut entries = Vec::with_capacity(5 * n);
	for i in 0..n {
		let t = term as f64;
		entries.push((i, i, C::new(4.0 + 0.1 * t, 0.3)));
		for (j, v) in [
			(i.wrapping_sub(1), C::new(-1.0, 0.2)),
			(i + 1, C::new(-0.9, -0.1 * t)),
			(i.wrapping_sub(side), C::new(-1.1, 0.0)),
			(i + side, C::new(-1.0, 0.05)),
		] {
			if j < n {
				entries.push((i, j, v));
			}
		}
	}
	let limits = SparseLimits::default();
	let matrix = SparseMatrix::from_triplets(n, n, SparseFormat::Csr, entries, limits)?;
	Ok(MatchingEncoding::from_sparse(&matrix, policy())?)
}
fn phases(degree: usize) -> Vec<f64> {
	(0..=degree).map(|k| 0.7 * ((k * k) as f64 * 0.37 + 0.2).sin()).collect()
}
fn state(width: usize) -> Vec<C> {
	let mut x = 0x9E37_79B9_7F4A_7C15u64;
	let mut next = || {
		x ^= x << 13;
		x ^= x >> 7;
		x ^= x << 17;
		(x >> 11) as f64 / (1u64 << 53) as f64 - 0.5
	};
	let mut v: Vec<C> = (0..1usize << width).map(|_| C::new(next(), next())).collect();
	let n = v.iter().map(C::norm_sqr).sum::<f64>().sqrt();
	v.iter_mut().for_each(|z| *z /= n);
	v
}
fn worst(a: &[C], b: &[C]) -> f64 {
	a.iter().zip(b).map(|(a, b)| (a - b).norm()).fold(0.0, |m, d| if d <= m { m } else { d })
}
fn schedules(d: &quest_qsvt::replay::EncodingDescriptor, degree: usize) -> R<[TransformSchedule; 2]> {
	let s = TransformSchedule::from_parts(d.clone(), phases(degree), 0.9, policy())?;
	Ok([s.clone(), s.interleaved()])
}
fn report(c: &Case, ranks: usize, width: usize, t: &mut [Vec<f64>; 2], error: f64, queries: [usize; 2], check: &str) {
	let mut ratios: Vec<f64> = t[0].iter().zip(&t[1]).map(|(a, b)| a / b).collect();
	ratios.sort_by(f64::total_cmp);
	for v in t.iter_mut() {
		v.sort_by(f64::total_cmp);
	}
	let m = c.samples / 2;
	println!(
		"{} ranks={ranks} width={width} degree={} terms={} response={} queries={}->{} ms={:.2}->{:.2} speedup={:.2} range={:.2}..{:.2} old_new_error={error:.1e} {check}",
		c.mode, c.degree, c.terms, if c.top { "top" } else { "low" }, queries[0], queries[1],
		t[0][m] * 1e3, t[1][m] * 1e3, ratios[m], ratios[0], ratios[c.samples - 1],
	);
}
/// Physical targets with the response either above the source or on qubit 0.
fn layout(c: &Case, source: usize) -> (Vec<usize>, usize) {
	if c.top { ((0..source).collect(), source) } else { ((1..=source).collect(), 0) }
}
fn place(logical: &[C], targets: &[usize], response: usize) -> Vec<C> {
	let mut out = vec![C::new(0.0, 0.0); logical.len()];
	for (i, z) in logical.iter().enumerate() {
		let mut p = (i >> targets.len()) << response;
		for (l, &t) in targets.iter().enumerate() {
			p |= (i >> l & 1) << t;
		}
		out[p] = *z;
	}
	out
}
macro_rules! measure {
	($c:expr, $ranks:expr, $prepared:expr, $register:expr, $load:expr, $read:expr, $expected:expr, $sync:expr, $slowest:expr, $width:expr, $speak:expr) => {{
		let c = $c;
		let (mut times, mut outputs, mut queries) = ([vec![], vec![]], [vec![], vec![]], [0; 2]);
		for sample in 0..=c.samples {
			// Alternate which goes first, so drift does not favour either one.
			for k in if sample % 2 == 0 { [0, 1] } else { [1, 0] } {
				$load(&mut $register)?;
				$sync()?;
				let start = Instant::now();
				let applied = $prepared[k].apply(&mut $register, false, Controls::NONE)?;
				let seconds = $slowest(start.elapsed().as_secs_f64())?;
				queries[k] = applied.telemetry.source_queries;
				if sample > 0 {
					times[k].push(seconds);
				} else {
					outputs[k] = $read(&$register)?;
				}
			}
		}
		let error = $slowest(worst(&outputs[0], &outputs[1]))?;
		let check = match &$expected {
			Some(e) => format!("reference_error={:.1e}", $slowest(worst(&outputs[1], e))?),
			None => String::new(),
		};
		if $speak {
			report(c, $ranks, $width, &mut times, error, queries, &check);
		}
	}};
}
fn cpu(c: &Case) -> R {
	let environment = Environment::builder().build()?;
	let encodings = (0..c.terms).map(|t| encoding(c.system, t)).collect::<R<Vec<_>>>()?;
	let base = encodings[0].num_qubits();
	let selectors = c.terms.next_power_of_two().trailing_zeros() as usize;
	let source = base + selectors;
	let width = source + 1;
	let (targets, response) = layout(c, source);
	let count = QubitCount::new(width)?;
	let initial = state(width);
	let start = place(&initial, &targets, response);
	let mut register = environment.state_vector(count)?;
	let load = |r: &mut quest::Register<'_, quest::StateVector>| -> R { Ok(r.init_pure(&start)?) };
	let read = |r: &quest::Register<'_, quest::StateVector>| -> R<Vec<C>> { Ok(r.amplitudes(0, start.len())?) };
	let sync = || -> R { Ok(()) };
	let own = |s: f64| -> R<f64> { Ok(s) };
	let child = |e: &MatchingEncoding| -> R<_> {
		let shard = MatchingShard::from_encoding(e, CyclicPartition::new(0, 1)?, policy())?;
		Ok(environment.prepare_matching(shard, count, targets[..base].to_vec(), ExecutionLimits::default())?)
	};
	let small = width <= 15;
	if c.terms == 1 {
		let descriptor = encodings[0].descriptor()?;
		let both = schedules(&descriptor, c.degree)?;
		let expected = if small {
			let mut s = initial.clone();
			ReplayTransform::from_schedule(encodings[0].clone(), both[0].clone(), policy())?.apply_reference(&mut s, false, policy())?;
			Some(place(&s, &targets, response))
		} else { None };
		let mut prepared = vec![];
		for s in both {
			prepared.push(PreparedSourceTransform::prepare(child(&encodings[0])?, response, s, TransformLimits::default())?);
		}
		measure!(c, 1, prepared, register, load, read, expected, sync, own, width, true);
	} else {
		let weights: Vec<C> = (0..c.terms).map(|t| C::new(0.5 / (t + 1) as f64, 0.2 * t as f64)).collect();
		let lcu = WeightedLcu::new(weights.iter().copied().zip(encodings.iter().cloned()).collect(), PortfolioLimits::default())?;
		let both = schedules(&lcu.descriptor()?, c.degree)?;
		let expected = if small {
			let mut s = initial.clone();
			ReplayTransform::from_schedule(lcu, both[0].clone(), policy())?.apply_reference(&mut s, false, policy())?;
			Some(place(&s, &targets, response))
		} else { None };
		let mut prepared = vec![];
		for s in both {
			let children = weights.iter().zip(&encodings).map(|(w, e)| Ok((*w, child(e)?))).collect::<R<Vec<_>>>()?;
			let source = environment.prepare_matching_lcu(children, targets[base..].to_vec(), MatchingLcuLimits::default())?;
			prepared.push(PreparedSourceTransform::prepare(source, response, s, TransformLimits::default())?);
		}
		measure!(c, 1, prepared, register, load, read, expected, sync, own, width, true);
	}
	Ok(())
}
/// The gate stream the replay executor runs, gate by gate.
fn replay(c: &Case) -> R {
	let environment = Environment::builder().build()?;
	let e = encoding(c.system, 0)?;
	let width = e.num_qubits() + 1;
	let count = QubitCount::new(width)?;
	let initial = state(width);
	let mut register = environment.state_vector(count)?;
	let mut executor = ReplayGateExecutor::new(&environment, count)?;
	let transforms = schedules(&e.descriptor()?, c.degree)?.map(|s| ReplayTransform::from_schedule(e.clone(), s, policy()));
	let [old, new] = transforms;
	let transforms = [old?, new?];
	let mut expected = initial.clone();
	transforms[0].apply_reference(&mut expected, false, policy())?;
	let mut half = initial.clone();
	transforms[1].apply_reference(&mut half, false, policy())?;
	let mut gates = [0usize; 2];
	for k in 0..2 {
		transforms[k].visit_gates(false, |_| { gates[k] += 1; Ok(()) })?;
	}
	let (mut times, mut outputs) = ([vec![], vec![]], [vec![], vec![]]);
	for sample in 0..=c.samples {
		for k in if sample % 2 == 0 { [0, 1] } else { [1, 0] } {
			register.init_pure(&initial)?;
			let start = Instant::now();
			executor.replay(&mut register, |v| transforms[k].visit_gates(false, v))?;
			if sample > 0 { times[k].push(start.elapsed().as_secs_f64()) } else { outputs[k] = register.amplitudes(0, initial.len())? }
		}
	}
	let check = format!("gates={}->{} reference_error={:.1e} new_reference_error={:.1e}", gates[0], gates[1], worst(&outputs[1], &expected), worst(&half, &expected));
	report(c, 1, width, &mut times, worst(&outputs[0], &outputs[1]), [2 * c.degree, c.degree], &check);
	Ok(())
}
#[cfg(quest_native_mpi)]
fn mpi(c: &Case) -> R {
	use quest::collective::{CollectiveEnvironment, CollectiveRegister, MpiRuntime};
	let runtime = MpiRuntime::initialize()?;
	let comm = runtime.world()?;
	let environment = CollectiveEnvironment::builder(&comm).build()?;
	let (rank, ranks) = (comm.rank() as usize, comm.size() as usize);
	let e = encoding(c.system, 0)?;
	let source = e.num_qubits();
	let width = source + 1;
	let (targets, response) = layout(c, source);
	let count = QubitCount::new(width)?;
	let initial = state(width);
	let both = schedules(&e.descriptor()?, c.degree)?;
	let mut register = environment.state_vector_local(count)?;
	let local = register.deployment().local_amplitudes();
	let mine = |all: Vec<C>| all[rank * local..(rank + 1) * local].to_vec();
	let expected = if width <= 15 {
		let mut s = initial.clone();
		ReplayTransform::from_schedule(e.clone(), both[0].clone(), policy())?.apply_reference(&mut s, false, policy())?;
		Some(mine(place(&s, &targets, response)))
	} else { None };
	let start = mine(place(&initial, &targets, response));
	let load = |r: &mut CollectiveRegister<'_, '_, '_>| -> R { Ok(r.write_local_amplitudes(0, &start)?) };
	let read = |r: &CollectiveRegister<'_, '_, '_>| -> R<Vec<C>> { Ok(r.read_local_amplitudes(0, local)?) };
	let sync = || -> R { Ok(coordination::barrier(&comm)?) };
	let slowest = |s: f64| -> R<f64> {
		Ok(coordination::gather(&comm, s.to_bits())?.into_iter().map(f64::from_bits).fold(0.0, |m, d| if d <= m { m } else { d }))
	};
	let mut prepared = vec![];
	for s in both {
		let shard = MatchingShard::from_encoding(&e, CyclicPartition::new(rank, ranks)?, policy())?;
		let source = environment.prepare_matching(shard, count, targets.clone(), ExecutionLimits::default())?;
		prepared.push(PreparedSourceTransform::prepare(source, response, s, TransformLimits::default())?);
	}
	measure!(c, ranks, prepared, register, load, read, expected, sync, slowest, width, rank == 0);
	Ok(())
}
fn main() -> R {
	let a: Vec<String> = std::env::args().skip(1).collect();
	let c = Case { mode: a[0].clone(), system: a[1].parse()?, degree: a[2].parse()?, samples: a[3].parse()?, top: a[4] == "top", terms: a[5].parse()? };
	match c.mode.as_str() {
		"cpu" => cpu(&c),
		"replay" => replay(&c),
		#[cfg(quest_native_mpi)]
		"mpi" => mpi(&c),
		_ => Err("mode".into()),
	}
}

//! PROTOTYPE for issue 118: what can admission establish by streaming a body, and at what cost?
#![allow(clippy::all, clippy::pedantic, clippy::restriction, clippy::nursery, dead_code)]
use quest_numerics::{SparseFormat, SparseLimits, SparseMatrix};
use quest_qsp::{PhaseSequence, WxSymmetric};
use quest_qsvt::matching::MatchingEncoding;
use quest_qsvt::portfolio::*;
use quest_qsvt::replay::*;
use quest_qsvt::structured::{ShiftRegister, TensorShiftEncoding};
use quest_qsvt::{Complex64 as C, Error, NumericalPolicy, Result};
use sha2::{Digest, Sha256};
use std::sync::{Arc, atomic::{AtomicUsize, Ordering::Relaxed}};
use std::time::Instant;
const P: u64 = (1 << 61) - 1;
const X: [u64; 2] = [0x1234_5678_9ABC_DEF1 % P, 0x0FED_CBA9_8765_4321 % P];
fn mul(a: u64, b: u64) -> u64 {
	let t = u128::from(a) * u128::from(b);
	let s = (t as u64 & P) + (t >> 61) as u64;
	if s >= P { s - P } else { s }
}
fn add(a: u64, b: u64) -> u64 { let s = a + b; if s >= P { s - P } else { s } }
fn words(g: ReplayGate) -> [u64; 5] {
	let (k, a) = match g.kind { ReplayKind::H => (1, 0.0), ReplayKind::X => (2, 0.0), ReplayKind::Ry(a) => (3, a), ReplayKind::Phase(a) => (4, a) };
	[k, if a == 0.0 { 0 } else { a.to_bits() }, g.target.map_or(0, |t| t as u64 + 1), g.control_mask as u64, g.control_value as u64]
}
fn inverse(mut g: ReplayGate) -> ReplayGate {
	g.kind = match g.kind { ReplayKind::Ry(a) => ReplayKind::Ry(-a), ReplayKind::Phase(a) => ReplayKind::Phase(-a), k => k };
	g
}
/// A fingerprint of an ordered list that can also be computed from the reversed list.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Print { n: u64, h: [u64; 2], power: [u64; 2] }
impl Print {
	fn new() -> Self { Self { n: 0, h: [0; 2], power: [1; 2] } }
	fn element(g: ReplayGate, i: usize) -> u64 {
		let mut e = 0;
		for w in words(g) { for half in [w & 0xFFFF_FFFF, w >> 32] { e = add(mul(e, 0x0BAD_C0DE_1357_9BDF ^ (i as u64 * 77)), half + 1); } }
		e
	}
	fn forward(&mut self, g: ReplayGate) { self.n += 1; for i in 0..2 { self.h[i] = add(mul(self.h[i], X[i]), Self::element(g, i)); self.power[i] = mul(self.power[i], X[i]); } }
	fn backward(&mut self, g: ReplayGate) { let g = inverse(g); self.n += 1; for i in 0..2 { self.h[i] = add(self.h[i], mul(Self::element(g, i), self.power[i])); self.power[i] = mul(self.power[i], X[i]); } }
}
/// Depth and T-depth path tables, plain and under an outer control, plus counts by signed controls.
struct Cost { w: usize, tables: [Vec<u32>; 4], counts: Vec<u64> }
impl Cost {
	fn new(w: usize) -> Self {
		let t = |w: usize| { let mut v = vec![0; w * w]; for i in 0..w { v[i * w + i] = 1 } v };
		Self { w, tables: [t(w), t(w), t(w + 1), t(w + 1)], counts: vec![0; 4 * 65 * 65] }
	}
	fn gate(&mut self, g: ReplayGate) {
		let wires = g.control_mask | g.target.map_or(0, |t| 1 << t);
		let rotation = matches!(g.kind, ReplayKind::Ry(_) | ReplayKind::Phase(_));
		let kind = words(g)[0] as usize - 1;
		let positive = g.control_value.count_ones() as usize;
		self.counts[(kind * 65 + positive) * 65 + g.control_mask.count_ones() as usize - positive] += 1;
		for (i, table) in self.tables.iter_mut().enumerate() {
			let (w, wires) = if i < 2 { (self.w, wires) } else { (self.w + 1, wires | 1 << self.w) };
			let step = if i % 2 == 0 { 1 } else { u32::from(rotation) };
			for row in table.chunks_exact_mut(w) {
				let (mut m, mut k) = (0, wires);
				while k != 0 { m = m.max(row[k.trailing_zeros() as usize]); k &= k - 1; }
				if m == 0 { continue; }
				k = wires;
				while k != 0 { row[k.trailing_zeros() as usize] = m + step; k &= k - 1; }
			}
		}
	}
	fn depth(&self) -> u32 { self.tables[0].iter().max().unwrap() - 1 }
}
fn valid(g: ReplayGate, w: usize) -> Result<()> {
	let ok = g.control_mask >> w == 0 && g.control_value & !g.control_mask == 0
		&& match g.kind { ReplayKind::Phase(a) => a.is_finite() && g.target.is_none(), ReplayKind::Ry(a) => a.is_finite() && g.target.is_some(), _ => g.target.is_some() }
		&& g.target.is_none_or(|t| t < w && g.control_mask >> t & 1 == 0);
	if ok { Ok(()) } else { Err(Error::Encoding("invalid streamed gate")) }
}
/// Admission: one pass each way, constant memory.
fn admit<E: ReplayEncoding>(e: &E, w: usize) -> Result<(Print, String, u32)> {
	let (mut f, mut b, mut sha, mut cost) = (Print::new(), Print::new(), Sha256::new(), Cost::new(w));
	e.visit_replay(false, &mut |g| {
		valid(g, w)?; f.forward(g); cost.gate(g);
		let mut bytes = [0u8; 40];
		for (o, i) in bytes.chunks_exact_mut(8).zip(words(g)) { o.copy_from_slice(&i.to_le_bytes()); }
		sha.update(bytes); Ok(())
	})?;
	e.visit_replay(true, &mut |g| { valid(g, w)?; b.backward(g); Ok(()) })?;
	if f != b { return Err(Error::Encoding("the backward stream is not the inverse of the forward one")); }
	Ok((f, sha.finalize().iter().take(6).map(|b| format!("{b:02x}")).collect(), cost.depth()))
}
/// The same source with one deliberate fault in what it streams.
#[derive(Clone, Debug)]
struct Faulty<E> { inner: E, fault: u8, at: usize, calls: Arc<AtomicUsize> }
impl<E: ReplayEncoding> Faulty<E> { fn new(inner: &E, fault: u8, at: usize) -> Self { Self { inner: inner.clone(), fault, at, calls: Arc::default() } } }
impl<E: ReplayEncoding> ReplayEncoding for Faulty<E> {
	fn descriptor(&self) -> Result<EncodingDescriptor> { self.inner.descriptor() }
	fn retained_bytes(&self) -> Result<usize> { self.inner.retained_bytes() }
	fn apply_reference(&self, b: &mut [C], a: bool, p: NumericalPolicy) -> Result<()> { replay_reference(self, b, a, p) }
	fn visit_replay(&self, adjoint: bool, v: &mut dyn FnMut(ReplayGate) -> Result<()>) -> Result<()> {
		let mut all = vec![];
		self.inner.visit_replay(adjoint, &mut |g| { all.push(g); Ok(()) })?;
		let (i, last) = (self.at, all.len() - 1);
		let call = self.calls.fetch_add(1, Relaxed);
		match self.fault {
			0 if adjoint => { all.remove(i); }
			1 if adjoint => all[i] = inverse(all[i]),
			2 if adjoint && i < last => all.swap(i, i + 1),
			3 if adjoint => { all.clear(); self.inner.visit_replay(false, &mut |g| { all.push(g); Ok(()) })?; }
			4 if adjoint => if let ReplayKind::Ry(a) | ReplayKind::Phase(a) = &mut all[i].kind { *a = f64::from_bits(a.to_bits() ^ 1) },
			5 => all[i].control_mask |= 1 << 50,
			6 => if let ReplayKind::Ry(a) | ReplayKind::Phase(a) = &mut all[i].kind { *a = f64::NAN },
			7 if call >= 2 => { all.remove(i); }
			_ => {}
		}
		all.into_iter().try_for_each(v)
	}
}
fn collect<E: ReplayEncoding>(e: &E, adjoint: bool) -> Result<Vec<[u64; 5]>> {
	let mut v = vec![];
	e.visit_replay(adjoint, &mut |g| { v.push(words(if adjoint { inverse(g) } else { g })); Ok(()) })?;
	if adjoint { v.reverse(); }
	Ok(v)
}
fn check<E: ReplayEncoding>(name: &str, e: &E, tally: &mut [[usize; 3]; 8]) -> Result<()> {
	let d = e.descriptor()?;
	let w = d.layout.num_qubits;
	let truth = collect(e, false)?;
	let exact = truth == collect(e, true)?;
	let got = admit(e, w);
	println!("{name}: qubits={w} gates={} backward is the exact inverse: {exact} | admission {}", truth.len(), match &got { Ok((_, s, depth)) => format!("ok digest={s}.. depth={depth}"), Err(e) => e.to_string() });
	if !exact { return Ok(()); }
	let n = truth.len();
	for fault in 0..8u8 { for at in (0..n).step_by((n / 60).max(1)) {
		let f = Faulty::new(e, fault, at);
		let bad = Faulty::new(e, fault, at);
		if fault == 7 {
			let admitted = admit(&f, w)?; // the first two calls are honest
			let mut later = Print::new(); // so a later replay is the only place to catch it
			f.visit_replay(false, &mut |g| { later.forward(g); Ok(()) })?;
			tally[7][usize::from(later == admitted.0)] += 1;
			continue;
		}
		let harmless = collect(&bad, false)? == truth && collect(&bad, true)? == truth;
		let caught = admit(&f, w).is_err();
		tally[usize::from(fault)][if harmless { 2 } else { usize::from(!caught) }] += 1;
		if harmless && caught { println!("  FALSE ALARM fault={fault} at={at}"); }
	}}
	Ok(())
}
fn stencil(system: usize) -> Result<SparseMatrix> {
	let (n, side) = (1usize << system, 1usize << (system / 2));
	let mut t = vec![];
	for i in 0..n { for (j, v) in [(i, C::new(4., 0.3)), (i.wrapping_sub(1), C::new(-1., 0.2)), (i + 1, C::new(-0.9, 0.)), (i.wrapping_sub(side), C::new(-1.1, 0.)), (i + side, C::new(-1., 0.05))] { if j < n { t.push((i, j, v)); } } }
	Ok(SparseMatrix::from_triplets(n, n, SparseFormat::Csr, t, SparseLimits::default())?)
}
fn shift(width: usize, registers: &[(usize, usize, usize)]) -> Result<TensorShiftEncoding> {
	let r = registers.iter().map(|&(s, w, o)| ShiftRegister::new(s, w, o)).collect::<Result<Vec<_>>>()?;
	TensorShiftEncoding::new(width, r, NumericalPolicy::default())
}
fn apply(state: &mut [C], g: ReplayGate) {
	for i in 0..state.len() {
		if i & g.control_mask != g.control_value { continue; }
		if let ReplayKind::Phase(a) = g.kind { state[i] *= C::from_polar(1., a); continue; }
		let t = 1 << g.target.unwrap();
		if i & t != 0 { continue; }
		let (a, b) = (state[i], state[i | t]);
		let r = std::f64::consts::FRAC_1_SQRT_2;
		(state[i], state[i | t]) = match g.kind { ReplayKind::X => (b, a), ReplayKind::H => ((a + b) * r, (a - b) * r), ReplayKind::Ry(x) => { let (s, c) = (x / 2.).sin_cos(); (a * c - b * s, a * s + b * c) } _ => unreachable!() };
	}
}
fn main() -> Result<()> {
	let (l, p) = (PortfolioLimits::default(), NumericalPolicy::default());
	let mut tally = [[0usize; 3]; 8];
	let small = stencil(4)?;
	let matching = MatchingEncoding::from_sparse(&small, p)?;
	check("matching", &matching, &mut tally)?;
	check("per-matching bounds", &PerMatchingBounds::new(&matching, l)?, &mut tally)?;
	check("tensor shift", &shift(4, &[(0, 4, 5)])?, &mut tally)?;
	for (s, n) in [(StructuredScheme::Base, "arithmetic stencil, base"), (StructuredScheme::Prep, "arithmetic stencil, prep")] {
		let term = |w: C, o: i64| ArithmeticStencilTerm { weight: w, offsets: vec![o] };
		check(n, &ArithmeticStencil::new(vec![3], vec![term(0.5.into(), 0), term(C::new(0., 0.125), 2), term(C::new(0.1, 0.2), 7)], Boundary::Periodic, s, l)?, &mut tally)?;
	}
	check("sparse access", &SparseAccessEncoding::new(&small, 8, l)?, &mut tally)?;
	let lcu = WeightedLcu::new(vec![(0.5.into(), shift(3, &[(0, 3, 0)])?), (C::new(0., 0.125), shift(3, &[(0, 3, 2)])?), (C::new(-0.2, 0.1), shift(3, &[(0, 3, 5)])?)], l)?;
	check("weighted sum", &lcu, &mut tally)?;
	check("tensor product", &TensorProduct::new(shift(1, &[(0, 1, 1)])?, lcu.clone(), l)?, &mut tally)?;
	let one = |w: C| WeightedLcu::new(vec![(w, shift(1, &[(0, 1, 1)])?)], l);
	check("kronecker sum", &KroneckerSum::new(one(0.5.into())?, one(C::new(0., 0.125))?, l)?, &mut tally)?;
	let phase = |w: f64, v: f64, o: usize| -> Result<_> { Ok((C::new(w, v), shift(3, &[(0, 3, o)])?)) };
	check("structured stencil", &quest_qsvt::structured::StructuredStencilEncoding::new(3, vec![phase(0.3, 0.4, 1)?, phase(-0.8, 0.1, 0)?, phase(0.2, 0., 6)?], p)?, &mut tally)?;
	// These two stream gates without being encodings, so only the reversal is compared.
	let reversal = |name: &str, visit: &dyn Fn(bool, &mut dyn FnMut(ReplayGate) -> Result<()>) -> Result<()>| -> Result<()> {
		let (mut f, mut b, mut print) = (vec![], vec![], [Print::new(); 2]);
		visit(false, &mut |g| { f.push(words(g)); print[0].forward(g); Ok(()) })?;
		visit(true, &mut |g| { b.push(words(inverse(g))); print[1].backward(g); Ok(()) })?;
		b.reverse();
		println!("{name}: gates={} backward is the exact inverse: {} | fingerprints agree {}", f.len(), f == b, print[0] == print[1]);
		Ok(())
	};
	let amplitudes: Vec<C> = (0..16).map(|i| C::new((i as f64 + 0.3).sin(), (i as f64).cos())).collect();
	let prep = quest_qsvt::state_preparation::AmplitudePreparation::new(&amplitudes, Default::default())?;
	reversal("state preparation", &|a, v| prep.visit_gates(a, v))?;
	for degree in [3usize, 4] {
		let mut half: Vec<f64> = (0..=degree).map(|k| 0.1 + 0.2 * (k.min(degree - k) as f64)).collect();
		half[0] = half[degree];
		let t = ReplayTransform::new(matching.clone(), PhaseSequence::<WxSymmetric>::builder(half).build()?, p)?;
		reversal(&format!("whole QSVT transform, degree {degree}"), &|a, v| t.visit_gates(a, v))?;
	}
	println!("\nfaults: [caught, missed, harmless]");
	for (n, t) in ["backward drops a gate", "backward has one wrong sign", "backward swaps two neighbours", "backward is the forward stream", "backward angle off in the last bit", "control outside the register", "angle is NaN", "a later replay drops a gate"].iter().zip(tally) { println!("  {n}: {t:?}"); }

	let (a, b) = (shift(4, &[(0, 2, 1)])?, shift(4, &[(0, 2, 1), (2, 2, 0)])?);
	println!("\nsame gates, two recipes: gates equal {} | today's identity equal {} | digest equal {}", collect(&a, false)? == collect(&b, false)?, a.descriptor()?.construction_identity == b.descriptor()?.construction_identity, admit(&a, 4)?.1 == admit(&b, 4)?.1);
	let bad = Faulty::new(&matching, 0, 40);
	let sequence = PhaseSequence::<WxSymmetric>::builder(vec![0.12, -0.3, -0.3, 0.12]).build()?;
	let good = ReplayTransform::new(matching.clone(), sequence.clone(), p)?;
	let transform = ReplayTransform::new(bad.clone(), sequence, p);
	let width = matching.num_qubits() + 1;
	let worst = |t: &dyn Fn(bool, &mut dyn FnMut(ReplayGate) -> Result<()>) -> Result<()>| -> Result<f64> {
		let start: Vec<C> = (0..1usize << width).map(|i| C::new((i as f64).sin(), (i as f64 * 0.7).cos())).collect();
		let mut s = start.clone();
		t(false, &mut |g| { apply(&mut s, g); Ok(()) })?;
		t(true, &mut |g| { apply(&mut s, g); Ok(()) })?;
		Ok(s.iter().zip(&start).map(|(a, b)| (a - b).norm()).fold(0., f64::max))
	};
	println!("today, a source whose backward stream drops one gate: accepted {} | transform then adjoint is off by {:.1e} (honest source {:.0e}) | with this admission: {}", transform.is_ok(), worst(&|a, v| transform.as_ref().unwrap().visit_gates(a, v))?, worst(&|a, v| good.visit_gates(a, v))?, admit(&bad, matching.num_qubits()).unwrap_err());

	println!("\ncost per gate, nanoseconds");
	for system in [8, 10, 12] {
		let start = Instant::now();
		let e = MatchingEncoding::from_sparse(&stencil(system)?, NumericalPolicy { max_bytes: 1 << 32 })?;
		let build = start.elapsed().as_secs_f64();
		let w = e.num_qubits();
		let mut n = 0u64;
		let time = |f: &mut dyn FnMut() -> Result<()>| -> Result<f64> { let mut best = f64::MAX; for _ in 0..3 { let s = Instant::now(); f()?; best = best.min(s.elapsed().as_secs_f64()); } Ok(best) };
		e.visit_replay(false, &mut |_| { n += 1; Ok(()) })?;
		let ns = |s: f64| s * 1e9 / n as f64;
		let mut sink = 0u64;
		let raw = time(&mut || e.visit_replay(false, &mut |g| { sink ^= words(g)[3]; Ok(()) }))?;
		let mut f = Print::new();
		let print = time(&mut || e.visit_replay(false, &mut |g| { f.forward(g); Ok(()) }))?;
		let mut c = Cost::new(w);
		let cost = time(&mut || e.visit_replay(false, &mut |g| { c.gate(g); Ok(()) }))?;
		let mut sha = Sha256::new();
		let hash = time(&mut || e.visit_replay(false, &mut |g| { for i in words(g) { sha.update(i.to_le_bytes()); } Ok(()) }))?;
		let whole = time(&mut || admit(&e, w).map(drop))?;
		println!("  qubits={w} gates={n} stream={:.0} +fingerprint={:.0} +digest={:.0} +cost={:.0} | whole admission {:.0} ms, building the source {:.0} ms ({sink:x} {:?})", ns(raw), ns(print - raw), ns(hash - raw), ns(cost - raw), whole * 1e3, build * 1e3, f.n);
	}
	Ok(())
}

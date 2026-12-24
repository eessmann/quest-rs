//! The one matching gate stream generator, and the admission that dry-runs it.
use super::{MatchingDirectory, OrderedRecord, ReplayLimits, ReplayStatistics};
use crate::matching::bit;
use crate::matching::{FrozenMatchingRecord, MatchingHeader, RecordCoverage};
use crate::replay::{ReplayGate, ReplayKind};
use crate::{Error, Result};
use std::f64::consts::PI;
use std::ops::{Neg, Sub};

/// Check every claim the gate stream relies on and count what it costs.
///
/// Each record is first held to the header. Both orientations are then dry-run
/// without a visitor, checking the lookups and the cycle leaders on the way.
/// # Errors
/// Rejects a directory that contradicts its header or itself, and each limit.
pub fn admit<D: MatchingDirectory>(
	directory: &D,
	header: MatchingHeader,
	retained_bytes: usize,
	limits: ReplayLimits,
) -> Result<ReplayStatistics> {
	header.validate()?;
	// Every colour emits a default rotation, so a padded header can be rejected
	// before its colours are scanned.
	let minimum = header
		.color_qubits
		.checked_mul(2)
		.and_then(|n| n.checked_add(header.num_colors))
		.ok_or(Error::Budget("matching replay gates"))?;
	let mut total = ReplayStatistics {
		gates: minimum,
		retained_bytes,
		..ReplayStatistics::default()
	};
	total.check(limits)?;
	total = total.then(scan(directory, header, limits)?)?;
	let mut replay = ReplayStatistics::default();
	for adjoint in [false, true] {
		let mut ignore = |_| Ok(());
		let mut pass = Stream::new(directory, header, adjoint, limits, &mut ignore)?;
		pass.admitting = true;
		pass.run()?;
		total = total.then(pass.statistics)?.then(pass.checks)?;
		replay = pass.statistics;
	}
	// The adjoint reverses the forward stream, so one replay in either
	// orientation costs the same.
	total = total.then(replay)?;
	total.check(limits)?;
	Ok(total)
}
/// Emit the gate stream of an admitted directory.
/// # Errors
/// Propagates directory and visitor failures.
pub fn visit<D: MatchingDirectory>(
	directory: &D,
	header: MatchingHeader,
	adjoint: bool,
	limits: ReplayLimits,
	visitor: &mut dyn FnMut(ReplayGate) -> Result<()>,
) -> Result<()> {
	Stream::new(directory, header, adjoint, limits, visitor)?.run()
}
/// Hold every record to the header's domain, count and digest.
fn scan<D: MatchingDirectory>(
	directory: &D,
	header: MatchingHeader,
	limits: ReplayLimits,
) -> Result<ReplayStatistics> {
	let mut statistics = ReplayStatistics::default();
	let hashing = crate::matching::record_fingerprint_work(7)?;
	let mut coverage = RecordCoverage::default();
	for color in 0..header.num_colors {
		let mut bound = None;
		loop {
			statistics.query(directory, limits)?;
			let Some(ordered) = next_record(directory, color, bound, false)? else {
				break;
			};
			// Charge the fixed SHA payload before computing it.
			statistics.work(hashing, limits)?;
			ordered.record.check_domain(header)?;
			coverage.add(&ordered.record)?;
			if coverage.count > header.record_count {
				return Err(Error::Encoding("matching directory has excess records"));
			}
			bound = Some(ordered.record.column().source);
		}
	}
	coverage.check(header)?;
	Ok(statistics)
}
/// One ordered lookup, which must stay in its colour and move past the bound.
fn next_record<D: MatchingDirectory>(
	directory: &D,
	color: usize,
	bound: Option<usize>,
	reverse: bool,
) -> Result<Option<OrderedRecord>> {
	let next = directory.next_record(color, bound, reverse)?;
	if let Some(ordered) = next {
		let column = ordered.record.column();
		let advances = bound.is_none_or(|bound| {
			if reverse {
				column.source < bound
			} else {
				column.source > bound
			}
		});
		if column.color != color || !advances {
			return Err(Error::Encoding("matching directory traversal order"));
		}
	}
	Ok(next)
}

/// Signed computational controls shared by a run of gates.
#[derive(Clone, Copy)]
struct Controls {
	mask: usize,
	value: usize,
}
/// One pass over the directory in one orientation. Its workspace is constant:
/// no records, cycles or gates are stored.
struct Stream<'a, D> {
	directory: &'a D,
	header: MatchingHeader,
	adjoint: bool,
	limits: ReplayLimits,
	visitor: &'a mut dyn FnMut(ReplayGate) -> Result<()>,
	/// Position of the lowest colour bit, above the flag and system bits.
	color_start: usize,
	system_mask: usize,
	color_mask: usize,
	/// Whether to check the directory's lookups and leaders as well.
	admitting: bool,
	/// What the stream itself costs.
	statistics: ReplayStatistics,
	/// What admission's checks cost on top.
	checks: ReplayStatistics,
}
impl<'a, D: MatchingDirectory> Stream<'a, D> {
	fn new(
		directory: &'a D,
		header: MatchingHeader,
		adjoint: bool,
		limits: ReplayLimits,
		visitor: &'a mut dyn FnMut(ReplayGate) -> Result<()>,
	) -> Result<Self> {
		let color_start = header
			.system_qubits
			.checked_add(1)
			.ok_or(Error::Budget("matching color width"))?;
		let below = |width: usize| -> Result<usize> {
			bit(width)?
				.checked_sub(1)
				.ok_or(Error::Budget("matching control mask"))
		};
		let uncolored = below(color_start)?;
		Ok(Self {
			directory,
			header,
			adjoint,
			limits,
			visitor,
			color_start,
			system_mask: uncolored & !1,
			color_mask: below(header.num_qubits()?)? & !uncolored,
			admitting: false,
			statistics: ReplayStatistics::default(),
			checks: ReplayStatistics::default(),
		})
	}
	/// The `ordinal`-th of `count` in this orientation's order.
	fn ordered(&self, ordinal: usize, count: usize) -> Result<usize> {
		if !self.adjoint {
			return Ok(ordinal);
		}
		count
			.checked_sub(ordinal)
			.and_then(|n| n.checked_sub(1))
			.ok_or(Error::Budget("matching replay order"))
	}
	fn run(&mut self) -> Result<()> {
		self.hadamards()?;
		for ordinal in 0..self.header.num_colors {
			self.color(self.ordered(ordinal, self.header.num_colors)?)?;
		}
		self.hadamards()
	}
	fn hadamards(&mut self) -> Result<()> {
		for ordinal in 0..self.header.color_qubits {
			let target = self
				.ordered(ordinal, self.header.color_qubits)?
				.checked_add(self.color_start)
				.ok_or(Error::Budget("matching color bit"))?;
			self.emit(ReplayKind::H, Some(target), Controls { mask: 0, value: 0 })?;
		}
		Ok(())
	}
	/// Rotate every column of the colour into the failure flag, correct the
	/// columns that carry an entry, then route the completed permutation.
	fn color(&mut self, color: usize) -> Result<()> {
		let shift =
			u32::try_from(self.color_start).map_err(|_| Error::Budget("matching color width"))?;
		let controls = Controls {
			mask: self.color_mask,
			value: color
				.checked_shl(shift)
				.ok_or(Error::Budget("matching color value"))?,
		};
		if self.adjoint {
			self.permutation(color, controls)?;
			self.corrections(color, controls)?;
			self.emit(ReplayKind::Ry(PI.neg()), Some(0), controls)
		} else {
			self.emit(ReplayKind::Ry(PI), Some(0), controls)?;
			self.corrections(color, controls)?;
			self.permutation(color, controls)
		}
	}
	fn corrections(&mut self, color: usize, controls: Controls) -> Result<()> {
		let mut bound = None;
		while let Some(OrderedRecord { record, .. }) = self.next(color, bound)? {
			let source = record.column().source;
			bound = Some(source);
			if !record.is_edge() {
				continue;
			}
			let rotated = self.at_system(controls, source, 0)?;
			let phased = Controls {
				mask: rotated.mask | 1,
				..rotated
			};
			let (theta, phase) = (record.theta(), record.phase_angle());
			if self.adjoint {
				self.emit(ReplayKind::Phase(phase.neg()), None, phased)?;
				self.emit(ReplayKind::Ry(PI.sub(theta)), Some(0), rotated)?;
			} else {
				self.emit(ReplayKind::Ry(theta.sub(PI)), Some(0), rotated)?;
				self.emit(ReplayKind::Phase(phase), None, phased)?;
			}
		}
		Ok(())
	}
	/// Walk each cycle once, from its leader, swapping the leader with every
	/// further member.
	fn permutation(&mut self, color: usize, controls: Controls) -> Result<()> {
		let mut bound = None;
		let (mut records, mut walked) = (0_usize, 0_usize);
		while let Some(ordered) = self.next(color, bound)? {
			let leader = ordered.record.column().source;
			bound = Some(leader);
			records = increment(records)?;
			if self.admitting {
				self.check_lookup(color, &ordered.record)?;
			}
			if !ordered.leads_cycle {
				continue;
			}
			let mut current = leader;
			loop {
				let next = self.step(color, current)?;
				walked = increment(walked)?;
				if self.admitting {
					self.check_member(color, leader, current, next)?;
					if walked > self.header.record_count {
						return Err(Error::Encoding("matching directory cycle does not close"));
					}
				}
				if next == leader {
					break;
				}
				self.transposition(leader, next, controls)?;
				current = next;
			}
		}
		if self.admitting && walked != records {
			return Err(Error::Encoding(
				"matching directory cycles differ from its records",
			));
		}
		Ok(())
	}
	/// Swap two system basis states along a Gray-code ladder: up through their
	/// differing bits, then back down without the highest.
	fn transposition(&mut self, a: usize, b: usize, controls: Controls) -> Result<()> {
		let difference = a ^ b;
		let highest = difference
			.checked_ilog2()
			.and_then(|bit| usize::try_from(bit).ok())
			.ok_or(Error::Encoding("matching transposition of equal states"))?;
		let mut current = a;
		for local in (0..=highest).chain((0..highest).rev()) {
			let changed = bit(local)?;
			if difference & changed == 0 {
				continue;
			}
			let target = increment(local)?;
			let controls = self.at_system(controls, current, bit(target)?)?;
			self.emit(ReplayKind::X, Some(target), controls)?;
			if local != highest {
				current ^= changed;
			}
		}
		Ok(())
	}
	/// Also require this system state, except on the excluded target bit.
	fn at_system(&self, controls: Controls, system: usize, target: usize) -> Result<Controls> {
		let value = system
			.checked_mul(2)
			.ok_or(Error::Budget("matching system predicate"))?;
		Ok(Controls {
			mask: controls.mask | (self.system_mask & !target),
			value: controls.value | (value & !target),
		})
	}
	fn emit(&mut self, kind: ReplayKind, target: Option<usize>, controls: Controls) -> Result<()> {
		self.statistics.gate(self.limits)?;
		(self.visitor)(ReplayGate {
			kind,
			target,
			control_mask: controls.mask,
			control_value: controls.value,
		})
	}
	fn next(&mut self, color: usize, bound: Option<usize>) -> Result<Option<OrderedRecord>> {
		self.statistics.query(self.directory, self.limits)?;
		next_record(self.directory, color, bound, self.adjoint)
	}
	/// The next member of the cycle in this orientation.
	fn step(&mut self, color: usize, member: usize) -> Result<usize> {
		self.statistics.query(self.directory, self.limits)?;
		if self.adjoint {
			source_of(self.directory, color, member)
		} else {
			destination_of(self.directory, color, member)
		}
	}
	/// The traversal and the lookup by source must agree on every record.
	fn check_lookup(&mut self, color: usize, record: &FrozenMatchingRecord) -> Result<()> {
		self.checks.query(self.directory, self.limits)?;
		if self.directory.forward(color, record.column().source)? != Some(*record) {
			return Err(Error::Encoding("matching directory forward lookup"));
		}
		Ok(())
	}
	/// The opposite lookup must return to the member the walk came from, and
	/// no member may precede its leader.
	fn check_member(
		&mut self,
		color: usize,
		leader: usize,
		current: usize,
		next: usize,
	) -> Result<()> {
		self.checks.query(self.directory, self.limits)?;
		let previous = if self.adjoint {
			destination_of(self.directory, color, next)?
		} else {
			source_of(self.directory, color, next)?
		};
		if previous != current {
			return Err(Error::Encoding(
				"matching directory forward and reverse disagree",
			));
		}
		if next < leader {
			return Err(Error::Encoding(
				"matching directory leader exceeds a member of its cycle",
			));
		}
		Ok(())
	}
}
fn destination_of<D: MatchingDirectory>(
	directory: &D,
	color: usize,
	source: usize,
) -> Result<usize> {
	Ok(directory
		.forward(color, source)?
		.ok_or(Error::Encoding(
			"matching directory cycle leaves its records",
		))?
		.column()
		.destination)
}
fn source_of<D: MatchingDirectory>(
	directory: &D,
	color: usize,
	destination: usize,
) -> Result<usize> {
	directory
		.reverse(color, destination)?
		.ok_or(Error::Encoding(
			"matching directory cycle leaves its records",
		))
}
fn increment(count: usize) -> Result<usize> {
	count
		.checked_add(1)
		.ok_or(Error::Budget("matching directory count"))
}

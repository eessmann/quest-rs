//! PROTOTYPE: an in-process stand-in for MPI. One thread per rank.
//!
//! Every pre-commit collective of a step is one fixed-size agreement frame, so the
//! only collectives the sketch needs are "agreement" (a rendezvous that hands every
//! rank every frame) and "native" (QuEST's own collectives inside a native effect).
//! If ranks arrive at different kinds of collective, real MPI would deadlock or
//! corrupt data; the simulator stalls and reports it after a timeout.
use std::cell::Cell;
use std::fmt::Display;
use std::panic::resume_unwind;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const STALL_TIMEOUT: Duration = Duration::from_millis(400);

/// ADR-0004: one compiler-checked enum names every collective operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
	StateVector,
	Prepare,
	PrepareMatchingLcu,
	Project,
	Teardown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
	/// Ends a phase that is not the last.
	Intermediate,
	/// The last agreement: the commit point follows it.
	Final,
	/// Cast by the step itself when a rank's admission returned early.
	Leave,
}

/// The fixed-size contribution of one rank to one agreement. Under MPI this is one
/// `MPI_MIN` allreduce over `[vote, h, !h, digest, !digest, !max]` words.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
	pub kind: Kind,
	pub operation: Operation,
	pub sequence: u64,
	pub resources: u64,
	pub phase: u32,
	pub vote: bool,
	pub common: Option<u64>,
	pub max: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Channel {
	Agreement,
	Native,
}

struct Rendezvous {
	generation: u64,
	arrived: Vec<Option<(Channel, Option<Frame>)>>,
	last: Vec<Option<Frame>>,
	aborted: bool,
}

/// Unwind payload: this rank was ended by `MPI_Abort` (its own or a peer's).
pub struct Aborted;
/// Unwind payload: this rank waited in a collective that its peers never joined.
pub struct Hung(pub String);

pub struct World {
	pub size: usize,
	state: Mutex<Rendezvous>,
	cv: Condvar,
	pub log: Mutex<Vec<String>>,
}

impl World {
	#[must_use]
	pub fn new(size: usize) -> Arc<Self> {
		Arc::new(Self {
			size,
			state: Mutex::new(Rendezvous {
				generation: 0,
				arrived: vec![None; size],
				last: vec![None; size],
				aborted: false,
			}),
			cv: Condvar::new(),
			log: Mutex::new(Vec::new()),
		})
	}

	fn rendezvous(
		&self,
		rank: usize,
		channel: Channel,
		frame: Option<Frame>,
		what: &str,
	) -> Vec<Option<Frame>> {
		let mut s = self.state.lock().unwrap();
		if s.aborted {
			drop(s);
			resume_unwind(Box::new(Aborted));
		}
		s.arrived[rank] = Some((channel, frame));
		let generation = s.generation;
		if s.arrived.iter().all(Option::is_some)
			&& s.arrived
				.iter()
				.all(|a| a.is_some_and(|(c, _)| c == channel))
		{
			s.last = s.arrived.iter().map(|a| a.and_then(|(_, f)| f)).collect();
			s.arrived.iter_mut().for_each(|a| *a = None);
			s.generation += 1;
			self.cv.notify_all();
			return s.last.clone();
		}
		let deadline = Instant::now() + STALL_TIMEOUT;
		loop {
			if s.aborted {
				drop(s);
				resume_unwind(Box::new(Aborted));
			}
			if s.generation != generation {
				return s.last.clone();
			}
			let now = Instant::now();
			if now >= deadline {
				drop(s);
				resume_unwind(Box::new(Hung(format!(
					"rank {rank} waits forever in {what}"
				))));
			}
			s = self.cv.wait_timeout(s, deadline - now).unwrap().0;
		}
	}

	pub fn abort(&self, line: String) -> ! {
		self.log.lock().unwrap().push(line);
		self.state.lock().unwrap().aborted = true;
		self.cv.notify_all();
		resume_unwind(Box::new(Aborted))
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
	Idle,
	Admission,
	Effect,
}

/// One rank's handle on a communicator. Owns the per-communicator sequence counter.
pub struct Comm {
	pub rank: usize,
	pub world: Arc<World>,
	pub(crate) next_sequence: Cell<u64>,
	pub(crate) mode: Cell<Mode>,
	/// Agreements this rank has taken part in (each is one fixed-size reduction).
	pub rounds: Cell<usize>,
}

impl Comm {
	#[must_use]
	pub fn new(rank: usize, world: Arc<World>) -> Self {
		Self {
			rank,
			world,
			next_sequence: Cell::new(0),
			mode: Cell::new(Mode::Idle),
			rounds: Cell::new(0),
		}
	}
	#[must_use]
	pub fn ranks(&self) -> usize {
		self.world.size
	}
	/// ADR-0003: log one line (rank, operation, cause), then `MPI_Abort(MPI_COMM_WORLD)`.
	pub fn abort(&self, operation: Operation, sequence: u64, cause: impl Display) -> ! {
		self.world.abort(format!(
			"rank {}: job abort in {operation:?} #{sequence}: {cause}",
			self.rank
		))
	}
	pub(crate) fn agreement(&self, frame: Frame) -> Vec<Frame> {
		self.world
			.rendezvous(self.rank, Channel::Agreement, Some(frame), "an agreement")
			.into_iter()
			.map(|f| f.expect("agreement frames are always present"))
			.collect()
	}
	/// A QuEST collective inside a native effect (allocation, gate, projector).
	pub fn native_collective(&self, what: &str) {
		self.world
			.rendezvous(self.rank, Channel::Native, None, what);
	}
}

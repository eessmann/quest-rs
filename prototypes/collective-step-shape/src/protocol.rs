//! PROTOTYPE: the protocol engine every shape shares. Shapes differ only in how a
//! call site reaches it, which is the question of ticket #11.
use crate::sim::{Comm, Frame, Kind, Mode, Operation};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
	/// Some rank's local admission failed (this rank's own failure keeps its own error).
	PeerAdmission,
	/// Bytes declared common (arguments, payloads) differ between ranks.
	CommonDiffers,
}

/// What a peer of a failing rank returns: only the fact of rejection is common.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rejection {
	pub operation: Operation,
	pub sequence: u64,
	pub reason: Reason,
}
impl fmt::Display for Rejection {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self.reason {
			Reason::PeerAdmission => write!(
				f,
				"{:?} #{} rejected by another rank",
				self.operation, self.sequence
			),
			Reason::CommonDiffers => write!(
				f,
				"{:?} #{} rejected: common inputs differ between ranks",
				self.operation, self.sequence
			),
		}
	}
}

/// A step's position in its communicator's order. A resource's identity is the
/// sequence number of the step that created it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sequence(pub u64);

/// FNV-1a, standing in for the SHA-256 digest the real step compares.
#[derive(Clone, Copy)]
pub(crate) struct Digest(u64);
impl Digest {
	const fn new() -> Self {
		Self(0xcbf2_9ce4_8422_2325)
	}
	fn write(&mut self, bytes: &[u8]) {
		for &b in bytes {
			self.0 ^= u64::from(b);
			self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
		}
	}
}

#[derive(Clone, Copy)]
pub(crate) enum State {
	Open,
	Rejected(Rejection),
	Committed,
}

enum Verdict {
	Proceed { max: u64 },
	Rejected(Reason),
}

pub(crate) struct Engine<'c> {
	pub comm: &'c Comm,
	pub op: Operation,
	pub seq: u64,
	resources: u64,
	phase: u32,
	pub state: State,
	common: Option<Digest>,
	pending_max: u64,
	pub reduced_max: u64,
	parent: Mode,
}

impl<'c> Engine<'c> {
	/// Consumes a sequence number. Does not communicate: the handshake rides on
	/// the first agreement, after local admission has run.
	pub fn open(comm: &'c Comm, op: Operation, touches: &[Sequence]) -> Self {
		let seq = comm.next_sequence.get();
		let parent = comm.mode.get();
		if parent == Mode::Admission {
			comm.abort(
				op,
				seq,
				"a step was opened while another step's admission is still open",
			);
		}
		comm.next_sequence.set(seq + 1);
		comm.mode.set(Mode::Admission);
		let mut resources = Digest::new();
		for t in touches {
			resources.write(&t.0.to_le_bytes());
		}
		Self {
			comm,
			op,
			seq,
			resources: resources.0,
			phase: 0,
			state: State::Open,
			common: None,
			pending_max: 0,
			reduced_max: 0,
			parent,
		}
	}

	pub fn require_equal(&mut self, bytes: &[u8]) {
		self.common.get_or_insert_with(Digest::new).write(bytes);
	}
	pub fn contribute_max(&mut self, value: u64) {
		self.pending_max = self.pending_max.max(value);
	}

	fn round(&mut self, kind: Kind, vote: bool) -> Verdict {
		let frame = Frame {
			kind,
			operation: self.op,
			sequence: self.seq,
			resources: self.resources,
			phase: self.phase,
			vote,
			common: self.common.take().map(|d| d.0),
			max: std::mem::take(&mut self.pending_max),
		};
		self.comm.rounds.set(self.comm.rounds.get() + 1);
		let frames = self.comm.agreement(frame);
		let id = |f: &Frame| (f.operation, f.sequence, f.resources, f.phase);
		if let Some(other) = frames.iter().find(|f| id(f) != id(&frame)) {
			self.comm.abort(
				self.op,
				self.seq,
				format!(
					"handshake mismatch: this rank is in {:?} #{} phase {}, another in {:?} #{} phase {}",
					frame.operation,
					frame.sequence,
					frame.phase,
					other.operation,
					other.sequence,
					other.phase
				),
			);
		}
		let leaving = frames.iter().any(|f| f.kind == Kind::Leave);
		if !leaving && frames.iter().any(|f| f.kind != frame.kind) {
			self.comm
				.abort(self.op, self.seq, "phase structure differs between ranks");
		}
		if frames.iter().any(|f| !f.vote) {
			return Verdict::Rejected(Reason::PeerAdmission);
		}
		if frames.iter().any(|f| f.common != frame.common) {
			return Verdict::Rejected(Reason::CommonDiffers);
		}
		Verdict::Proceed {
			max: frames.iter().map(|f| f.max).max().unwrap_or(0),
		}
	}

	fn reject(&mut self, reason: Reason) -> Rejection {
		let r = Rejection {
			operation: self.op,
			sequence: self.seq,
			reason,
		};
		self.state = State::Rejected(r);
		if self.parent == Mode::Effect {
			self.comm.abort(
				self.op,
				self.seq,
				format!("nested step rejected inside a native effect: {r}"),
			);
		}
		self.comm.mode.set(self.parent);
		r
	}

	/// One agreement. A local `Err` votes "no" and comes back unchanged (the failing
	/// rank keeps its cause); peers get a `Rejection`. Rejection is sticky: later
	/// agreements in the same step return it without communicating.
	pub fn agree<T, E: From<Rejection>>(
		&mut self,
		local: Result<T, E>,
		kind: Kind,
	) -> Result<T, E> {
		match self.state {
			State::Rejected(r) => return Err(r.into()),
			State::Committed => {
				self.comm
					.abort(self.op, self.seq, "an agreement after the commit point")
			}
			State::Open => {}
		}
		match self.round(kind, local.is_ok()) {
			Verdict::Proceed { max } => {
				self.reduced_max = max;
				self.phase += 1;
				local
			}
			Verdict::Rejected(reason) => {
				let r = self.reject(reason);
				local.and(Err(r.into()))
			}
		}
	}

	/// The step's own epilogue vote when admission returned early: issue #2's
	/// missing agreement, cast by the step instead of the caller.
	pub fn leave(&mut self) {
		if matches!(self.state, State::Open) {
			let _ = self.round(Kind::Leave, false);
			self.reject(Reason::PeerAdmission);
		}
	}

	/// The final agreement. `Ok` means every rank is past the commit point.
	pub fn commit_point<E: From<Rejection>>(&mut self) -> Result<(), E> {
		self.agree(Ok(()), Kind::Final)?;
		self.state = State::Committed;
		self.comm.mode.set(Mode::Effect);
		Ok(())
	}

	/// Runs the native effect. Any `Err` aborts the job.
	pub fn effect<A, U, E: fmt::Display>(
		&mut self,
		admitted: A,
		f: impl FnOnce(A, Sequence) -> Result<U, E>,
	) -> U {
		let out = f(admitted, Sequence(self.seq));
		self.comm.mode.set(self.parent);
		out.unwrap_or_else(|e| {
			self.comm.abort(
				self.op,
				self.seq,
				format!("failure after the commit point: {e}"),
			)
		})
	}
}

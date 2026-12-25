//! Fixed-width `MPI_MIN` agreement frame encoding for collective steps.
pub const FRAME_WORDS: usize = 20;

pub(super) struct Frame {
	pub(super) vote: bool,
	pub(super) operation: u64,
	pub(super) sequence: u64,
	pub(super) resources: u64,
	pub(super) phase: u64,
	pub(super) kind: Option<u64>,
	pub(super) digest: Option<[u8; 32]>,
	pub(super) maximum: u64,
}
impl Frame {
	#[expect(
		clippy::too_many_arguments,
		reason = "All fields populate one fixed-size MPI_MIN agreement frame"
	)]
	pub(super) const fn new(
		vote: bool,
		operation: u64,
		sequence: u64,
		resources: u64,
		phase: u64,
		kind: Option<u64>,
		digest: Option<[u8; 32]>,
		maximum: u64,
	) -> Self {
		Self {
			vote,
			operation,
			sequence,
			resources,
			phase,
			kind,
			digest,
			maximum,
		}
	}
	/// `[vote, op, !op, seq, !seq, res, !res, phase, !phase, kind, !kind,
	/// d0, !d0, d1, !d1, d2, !d2, d3, !d3, !max]`. A word a rank does not
	/// contribute is `u64::MAX`, the identity of `MPI_MIN`.
	pub(super) fn words(&self) -> [u64; FRAME_WORDS] {
		let mut words = [u64::MAX; FRAME_WORDS];
		let mut slots = words.iter_mut();
		let mut put = |value: u64| {
			if let Some(slot) = slots.next() {
				*slot = value;
			}
		};
		put(u64::from(self.vote));
		for value in [self.operation, self.sequence, self.resources, self.phase] {
			put(value);
			put(!value);
		}
		let kind = self.kind.map_or([u64::MAX; 2], |kind| [kind, !kind]);
		kind.into_iter().for_each(&mut put);
		match self.digest {
			Some(digest) => {
				for chunk in digest.as_chunks::<8>().0 {
					let value = u64::from_le_bytes(*chunk);
					put(value);
					put(!value);
				}
			}
			None => {
				for _ in 0..8 {
					put(u64::MAX);
				}
			}
		}
		put(!self.maximum);
		words
	}
}

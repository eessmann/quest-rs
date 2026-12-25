#![allow(
	clippy::panic_in_result_fn,
	reason = "Bounded regression tests use assertions for semantic failures and Result only for fixture construction"
)]
#[test]
fn digest_work_counts_padded_blocks_and_rejects_overflow() -> quest_qsvt::Result<()> {
	assert_eq!(quest_qsvt::matching::record_fingerprint_work(4)?, 8192);
	assert_eq!(quest_qsvt::matching::record_fingerprint_work(7)?, 16_384);
	assert!(quest_qsvt::matching::record_fingerprint_work(usize::MAX).is_err());
	// The hash state/output plus a 64-word u32 compression schedule fit the fixed allowance.
	let modeled_scratch = size_of::<sha2::Sha256>()
		.checked_add(352)
		.ok_or(quest_qsvt::Error::Budget("test scratch"))?;
	assert!(modeled_scratch <= quest_qsvt::matching::RECORD_FINGERPRINT_SCRATCH_BYTES);
	let same_words = [0_u64, 1, 2, 3];
	// Independently computed with Python hashlib.sha256 on explicit LE bytes.
	assert_eq!(
		quest_qsvt::matching::record_fingerprint(1, same_words),
		7_852_582_459_109_447_654
	);
	assert_ne!(
		quest_qsvt::matching::record_fingerprint(1, same_words),
		quest_qsvt::matching::record_fingerprint(2, same_words)
	);
	Ok(())
}

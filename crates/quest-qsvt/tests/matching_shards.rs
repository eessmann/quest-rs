use googletest::prelude::*;
use quest_numerics::{SparseFormat, SparseLimits, SparseMatrix};
use quest_qsvt::matching::{CyclicPartition, MatchingEncoding, MatchingShard};
use quest_qsvt::{Complex64, NumericalPolicy};

#[gtest]
fn matching_shards_own_coefficients_and_completion_without_parent_storage() -> quest_qsvt::Result<()>
{
	let policy = NumericalPolicy::default();
	let matrix = SparseMatrix::from_triplets(
		5,
		5,
		SparseFormat::Csr,
		vec![
			(1, 0, Complex64::new(1.0, 1.0)),
			(2, 1, Complex64::new(0.0, 2.0)),
			(4, 3, Complex64::new(1.0, 0.0)),
		],
		SparseLimits::default(),
	)
	.unwrap();
	let encoding = MatchingEncoding::from_sparse(&matrix, policy)?;
	let left = MatchingShard::from_encoding(&encoding, CyclicPartition::new(0, 2)?, policy)?;
	let right = MatchingShard::from_encoding(&encoding, CyclicPartition::new(1, 2)?, policy)?;
	drop(encoding);
	expect_eq!(
		left.records()
			.len()
			.checked_add(right.records().len())
			.ok_or(quest_qsvt::Error::Budget("record count overflow"))?,
		5
	);
	expect_eq!(left.record(0, 0)?.column().destination, 1);
	expect_eq!(right.record(0, 1)?.column().destination, 2);
	expect_eq!(left.record(0, 2)?.column().destination, 0);
	expect_eq!(right.record(0, 3)?.column().destination, 4);
	expect_eq!(left.record(0, 4)?.column().destination, 3);
	expect_eq!(left.record(0, 6)?.column().destination, 6);
	expect_eq!(left.record(0, 2)?.column().cosine, 0.0);
	expect_true!(left.record(0, 1).is_err());
	Ok(())
}

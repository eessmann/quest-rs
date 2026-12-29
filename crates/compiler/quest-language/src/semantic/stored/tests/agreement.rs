use super::{gate, template};
use crate::{
	MatrixPolicy, Unitary,
	quantum::QuantumRegionBuilder,
	routine::inspect::{Checked, Digest, bind},
	semantic::{
		CompileLimits,
		template::{Argument, Invocation},
	},
	ssa::Captures,
};
use googletest::prelude::*;

fn digest<'a>(roots: impl IntoIterator<Item = Checked<'a>>) -> Result<[u8; 32]> {
	let mut hash = Digest::default();
	hash.checked(roots, CompileLimits::default())?;
	Ok(hash.finalize())
}

fn reload(input: &Invocation) -> Result<std::sync::Arc<Invocation>> {
	let limits = CompileLimits::default();
	let (bytes, _) = input.save_program(input.verified(), [], limits)?;
	Ok(Invocation::load_program(&bytes, [], limits, MatrixPolicy::default())?.0)
}

fn detached(source: &Invocation, repeat: usize) -> Result<[[u8; 32]; 2]> {
	let id = *source.declarations().first().or_fail()?;
	let handle = source.routine::<Unitary>(id)?.repeat(repeat)?;
	let caller = QuantumRegionBuilder::new(1, 0)?.finish()?;
	let call = bind(&caller, handle.clone(), &[caller.qubit(0)?], &[], &[], &[])?;
	Ok([
		digest([Checked::routine(&handle)])?,
		digest([Checked::bound(&call)])?,
	])
}

#[gtest]
fn agreement_preserves_aliases_even_when_the_verified_tables_match() -> Result<()> {
	let (source, files) = super::alias_template()?;
	let build = |same: bool, width| -> Result<_> {
		let first = gate(1)?;
		let second = gate(width)?;
		let alias = if same { first.clone() } else { second.clone() };
		let input = source.invoke(
			&Captures::default(),
			&[
				Argument::routine(0, first),
				Argument::routine(1, second),
				Argument::routine(2, alias),
			],
			&files,
		)?;

		let loaded = reload(&input)?;
		let compare = |source: &Invocation| -> Result<_> {
			Ok((
				digest([Checked::program(source.verified())])?,
				digest([
					Checked::original(source),
					Checked::program(source.verified()),
				])?,
				[detached(source, 0)?, detached(source, 1)?],
			))
		};
		let result = compare(&input)?;
		verify_eq!(result, compare(&loaded)?)?;
		Ok(result)
	};
	let left = build(true, 1)?;
	verify_true!(build(true, 2).is_err())?;
	verify_eq!(left, build(true, 1)?)?;
	let right = build(false, 1)?;
	verify_eq!(left.0, right.0)?;
	verify_ne!(left.1, right.1)?;
	for ([handle, bound], [other_handle, other_bound]) in left.2.into_iter().zip(right.2) {
		expect_ne!(handle, other_handle);
		expect_ne!(bound, other_bound);
	}
	Ok(())
}

// Neither imported gate has instructions or source positions that could
// distinguish the two origins. Only the unimported sibling has a phase.
const PROVIDER: &str = "gate a q { } gate b q { } gate sibling q { gphase(0.125); }";
const CHANGED: &str = "gate a q { } gate b q { } gate sibling q { gphase(0.25); }";

fn provider(text: &str) -> Result<Invocation> {
	let (source, files) = template(text)?;
	Ok(source.invoke(&Captures::default(), &[], &files)?)
}

fn linked(left: &Invocation, right: &Invocation) -> Result<Invocation> {
	let (source, files) = super::alias_template()?;
	let select = |owner: &Invocation, index| {
		owner.routine::<Unitary>(owner.verified().program().routine_id(index))
	};
	let first = select(left, 1)?;
	Ok(source.invoke(
		&Captures::default(),
		&[
			Argument::routine(0, first.clone()),
			Argument::routine(1, select(right, 2)?),
			Argument::routine(2, first),
		],
		&files,
	)?)
}

#[gtest]
fn agreement_tracks_original_owners_and_still_visits_their_complete_publications() -> Result<()> {
	let build = |shared: bool, text| -> Result<_> {
		let left = provider(text)?;
		let right = provider(text)?;
		let input = linked(&left, if shared { &left } else { &right })?;
		let loaded = reload(&input)?;
		let alone = |source: &Invocation| -> Result<_> {
			let [routine, bound] = detached(source, 0)?;
			Ok([digest([Checked::original(source)])?, routine, bound])
		};
		verify_eq!(alone(&input)?, alone(&loaded)?)?;
		let paired = |source: &Invocation, owner: &Invocation| -> Result<_> {
			Ok([
				digest([
					Checked::original(source),
					Checked::program(owner.verified()),
				])?,
				digest([
					Checked::program(owner.verified()),
					Checked::original(source),
				])?,
			])
		};
		let live = paired(&input, &left)?;
		let restored = paired(&loaded, &left)?;
		// A reload preserves sharing inside this record but creates fresh
		// origins. Neither restored gate can refer to a live provider.
		verify_eq!(restored, paired(&loaded, &right)?)?;
		let again = reload(&input)?;
		verify_eq!(restored, paired(&again, &left)?)?;
		for (prior, fresh) in live.into_iter().zip(restored) {
			verify_ne!(prior, fresh)?;
		}
		Ok((
			digest([Checked::program(input.verified())])?,
			alone(&input)?,
			live,
		))
	};
	let shared = build(true, PROVIDER)?;
	let separate = build(false, PROVIDER)?;
	verify_eq!(shared, build(true, PROVIDER)?)?;
	verify_eq!(separate, build(false, PROVIDER)?)?;
	verify_eq!(shared.0, separate.0)?;
	for (one_owner, two_owners) in shared.1.into_iter().zip(separate.1) {
		verify_ne!(one_owner, two_owners)?;
	}
	let changed = build(true, CHANGED)?;
	verify_eq!(shared.1, changed.1)?;
	for (prior, sibling) in shared.2.into_iter().zip(changed.2) {
		verify_ne!(prior, sibling)?;
	}
	Ok(())
}

fn reload_storage(input: &Invocation) -> Result<usize> {
	let limits = CompileLimits::default();
	let (bytes, _) = input.save_program(input.verified(), [], limits)?;
	let required = super::minimum(limits.storage_bytes, |storage_bytes| {
		Invocation::load_program(
			&bytes,
			[],
			CompileLimits {
				storage_bytes,
				..limits
			},
			MatrixPolicy::default(),
		)
	})?;
	required.checked_sub(bytes.len()).or_fail()
}

#[gtest]
fn reload_releases_the_temporary_owner_index_before_verification() -> Result<()> {
	let first = provider(PROVIDER)?;
	let second = provider(PROVIDER)?;
	// Both records have the same checked rows, declaration list and source
	// positions. Their different owner numbers only affect the input bytes.
	verify_eq!(
		reload_storage(&linked(&first, &first)?)?,
		reload_storage(&linked(&first, &second)?)?
	)
}

#[gtest]
fn reload_releases_the_file_index_when_more_owners_keep_distinct_source_text() -> Result<()> {
	let (source, common) = template(PROVIDER)?;
	let measure = |independent| -> Result<_> {
		let mut gates = Vec::new();
		for i in 0..4 {
			let files = if i < independent {
				template(PROVIDER)?.1
			} else {
				common.clone()
			};
			let owner = source.invoke(&Captures::default(), &[], &files)?;
			gates.push(owner.routine::<Unitary>(owner.verified().program().routine_id(3))?);
		}
		let input = super::limits::imported_gates(gates, CompileLimits::default())?;
		let loaded = reload(&input)?;
		Ok((
			reload_storage(&input)?,
			loaded.retained_bytes(CompileLimits::default())?,
		))
	};
	// Each step replaces a shared file with one more equal allocation.
	// The caller also has a file, so the last case has five distinct files.
	let one = measure(0)?;
	let two = measure(1)?;
	let three = measure(2)?;
	let four = measure(3)?;
	let added = |(a, b): (usize, usize), (c, d)| -> Result<_> {
		Ok((a.checked_sub(c).or_fail()?, b.checked_sub(d).or_fail()?))
	};
	let delta = added(two, one)?;
	verify_gt!(delta.1, 0)?;
	verify_eq!(delta, added(three, two)?)?;
	verify_eq!(delta, added(four, three)?)
}

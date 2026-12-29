use super::*;

#[gtest]
fn an_inadmissible_numerical_policy_is_rejected_before_any_request() {
	let mut flushing = inputs(usize::MAX);
	flushing.fingerprint.flush_to_zero = true;
	expect_true!(matches!(
		Requests::new(&flushing, 2),
		Err(Error::Unsupported(_))
	));
}

#[gtest]
fn a_request_past_the_available_budget_is_rejected_inside_the_walk() -> googletest::Result<()> {
	let mut requests = Requests::new(&inputs(1000), 6)?;
	requests.fixed(600)?;
	expect_that!(
		requests.scratch(401),
		err(pat!(Error::Budget {
			requested: eq(&1001),
			available: eq(&1000),
		}))
	);
	expect_true!(matches!(
		requests.matrix(&swap()?, &[true, false]),
		Err(Error::Budget { .. })
	));
	expect_eq!(requests.admit()?.bytes()?, 600);
	Ok(())
}

#[gtest]
fn byte_count_overflow_is_rejected() -> googletest::Result<()> {
	let mut requests = Requests::new(&inputs(usize::MAX), 2)?;
	requests.scratch(usize::MAX)?;
	expect_that!(requests.fixed(1), err(pat!(Error::Overflow)));
	Ok(())
}

#[gtest]
fn oracle_discovery_and_retained_profiles_share_one_budget() -> googletest::Result<()> {
	let body = oracle_body()?;
	let mut requests = Requests::new(&inputs(700), 2)?;
	requests.oracle(&body, &[])?;
	let charged = requests.budget.estimate.total()?;
	expect_true!(matches!(
		requests.oracle(&body, &[true]),
		Err(Error::Budget { .. })
	));
	// The rejected profile is neither retained nor charged.
	expect_eq!(requests.budget.estimate.total()?, charged);
	Ok(())
}

#[gtest]
fn profile_discovery_obeys_the_preparation_budget() -> googletest::Result<()> {
	// Discovery runs under the remaining budget as its storage cap.
	let mut requests = Requests::new(&inputs(1), 1)?;
	expect_true!(requests.oracle(&oracle_body()?, &[]).is_err());
	expect_eq!(requests.admit()?.bytes()?, 0);
	Ok(())
}

#[gtest]
fn a_channel_is_one_map_and_the_reset_map_is_one_per_owner() -> googletest::Result<()> {
	let matrix = swap()?;
	let channel = KrausChannel::new(vec![matrix.clone()], 0.0, MatrixPolicy::default())?;
	let mut requests = Requests::new(&inputs(usize::MAX), 2)?;
	let first = requests.channel(&channel)?;
	expect_eq!(requests.channel(&channel.clone())?, first);
	let other = KrausChannel::new(vec![matrix], 0.0, MatrixPolicy::default())?;
	expect_ne!(requests.channel(&other)?, first);
	requests.reset()?;
	requests.reset()?;
	let admitted = requests.admit()?;
	expect_true!(admitted.requires_density());
	expect_eq!(admitted.estimate().kind(Kind::KrausChannel).count, 2);
	expect_eq!(admitted.estimate().kind(Kind::ResetMap).count, 1);
	Ok(())
}

#[gtest]
fn channel_materialization_only_allocates_native_handles() -> googletest::Result<()> {
	let environment = Environment::builder().build()?;
	let mut requests = Requests::new(&environment.resources.preparation_inputs()?, 2)?;
	let channel = KrausChannel::new(vec![swap()?], 0.0, MatrixPolicy::default())?;
	let id = requests.channel(&channel)?;
	let reset = requests.reset()?;
	let admitted = requests.admit()?;
	let before = environment.allocated_bytes();
	let (held, uploads) = admitted.reserve(&environment.resources)?;
	let mut result = None;
	let allocated = allocation_counter::measure(|| result = Some(admitted.materialize()));
	let pools = result.or_fail()??;
	drop(uploads);
	pools.channel(id)?;
	pools.reset(reset)?;
	expect_eq!(allocated.count_total, 0);
	drop(pools);
	drop(held);
	verify_eq!(environment.allocated_bytes(), before)
}

#[gtest]
fn a_zero_allowance_rejects_before_allocating_any_metadata() -> googletest::Result<()> {
	let mut requests = Requests::new(&inputs(0), 1)?;
	let mut result = None;
	let allocated = allocation_counter::measure(|| {
		result = Some(requests.fixed(0).and_then(|()| requests.scratch(1)));
	});
	verify_true!(matches!(
		result,
		Some(Err(Error::Budget {
			requested: 1,
			available: 0
		}))
	))?;
	verify_eq!(allocated.count_total, 0)
}

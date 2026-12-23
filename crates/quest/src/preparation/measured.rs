//! Measured entries: Rust capacities charged at an upper bound before allocation,
//! then reduced to what they hold.
use crate::{
	Error, Result,
	environment::{Reservation, RuntimeResources},
};
use std::ops::Deref;

/// A value whose retained Rust capacity is known only once it is allocated.
pub trait Retained {
	/// # Errors
	/// Byte-count overflow.
	fn retained_bytes(&self) -> Result<usize>;
}
impl<T> Retained for Vec<T> {
	fn retained_bytes(&self) -> Result<usize> {
		self.capacity()
			.checked_mul(size_of::<T>())
			.ok_or(Error::Overflow)
	}
}

/// A value and its charge, together: dropping the value releases the charge.
pub struct Measured<'env, T> {
	value: T,
	reservation: Reservation<'env>,
}
impl<'env, T: Retained> Measured<'env, T> {
	/// Reserve `upper`, allocate, then shrink to what the value reports. Growth past
	/// `upper` is an error: the value is dropped and the environment is back where
	/// it was.
	///
	/// # Errors
	/// The budget cannot hold `upper`, the allocation fails, or the value outgrew it.
	pub(crate) fn new<E: From<Error>>(
		resources: &'env RuntimeResources,
		upper: usize,
		allocate: impl FnOnce() -> std::result::Result<T, E>,
	) -> std::result::Result<Self, E> {
		let mut reservation = resources.reserve(upper)?;
		let value = allocate()?;
		reservation.shrink_to(value.retained_bytes()?)?;
		Ok(Self { value, reservation })
	}
	/// Charge a value the caller already holds and hands over.
	///
	/// # Errors
	/// The budget cannot hold it; the value is dropped.
	#[cfg(feature = "qsvt")]
	pub(crate) fn owned(resources: &'env RuntimeResources, value: T) -> Result<Self> {
		Self::new(resources, value.retained_bytes()?, || Ok(value))
	}
	/// The charge for a value that a collective admission may not drop if it is
	/// rejected: reserve in admission, then join the two with [`Self::holding`] in
	/// the effect, where nothing can fail.
	///
	/// # Errors
	/// The budget cannot hold it; the value is untouched.
	#[cfg(feature = "qsvt")]
	pub(crate) fn charge(
		resources: &'env RuntimeResources,
		value: &T,
	) -> Result<Reservation<'env>> {
		resources.reserve(value.retained_bytes()?)
	}
}
impl<'env, T> Measured<'env, T> {
	/// A value with the reservation [`Self::charge`] made for it.
	#[cfg(feature = "qsvt")]
	pub(crate) const fn holding(value: T, reservation: Reservation<'env>) -> Self {
		Self { value, reservation }
	}
	/// The charge this entry holds.
	pub(crate) const fn bytes(&self) -> usize {
		self.reservation.bytes()
	}
	/// Scratch to reuse in place. It was allocated at its full size, so it never
	/// grows past its charge.
	#[cfg(feature = "qsvt")]
	pub(crate) const fn scratch(&mut self) -> &mut T {
		&mut self.value
	}
}
impl<T> Deref for Measured<'_, T> {
	type Target = T;
	fn deref(&self) -> &T {
		&self.value
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::preparation::stamp::tests::resources;
	use googletest::prelude::*;

	#[gtest]
	fn a_measured_entry_keeps_only_what_its_value_holds() -> googletest::Result<()> {
		let environment = resources(4096);
		let entry = Measured::new(&environment, 1024, || crate::values::reserve_vec::<u64>(16))?;
		expect_eq!(entry.bytes(), 128);
		expect_eq!(environment.allocated_bytes(), 128);
		expect_eq!(entry.capacity(), 16);
		drop(entry);
		expect_eq!(environment.allocated_bytes(), 0);
		Ok(())
	}

	#[gtest]
	fn growth_past_the_upper_bound_leaves_the_environment_unchanged() -> googletest::Result<()> {
		let environment = resources(4096);
		let held = environment.reserve(100)?;
		expect_true!(matches!(
			Measured::new(&environment, 8, || crate::values::reserve_vec::<u64>(4)),
			Err(Error::Value(_))
		));
		expect_eq!(environment.allocated_bytes(), 100);
		drop(held);
		Ok(())
	}

	#[gtest]
	#[cfg(feature = "qsvt")]
	fn a_value_charged_before_its_owner_exists_is_released_with_it() -> googletest::Result<()> {
		let environment = resources(256);
		let value = crate::values::reserve_vec::<u64>(16)?;
		let charge = Measured::charge(&environment, &value)?;
		expect_eq!(environment.allocated_bytes(), 128);
		let entry = Measured::holding(value, charge);
		expect_eq!(entry.bytes(), 128);
		expect_true!(matches!(
			Measured::owned(&environment, crate::values::reserve_vec::<u64>(17)?),
			Err(Error::Budget { .. })
		));
		drop(entry);
		expect_eq!(environment.allocated_bytes(), 0);
		Ok(())
	}

	#[gtest]
	fn an_upper_bound_past_the_budget_allocates_nothing() {
		let environment = resources(64);
		let mut allocated = false;
		expect_true!(matches!(
			Measured::new(&environment, 65, || {
				allocated = true;
				crate::values::reserve_vec::<u8>(1)
			}),
			Err(Error::Budget { .. })
		));
		expect_false!(allocated);
		expect_eq!(environment.allocated_bytes(), 0);
	}
}

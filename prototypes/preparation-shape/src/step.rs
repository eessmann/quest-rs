//! PROTOTYPE: the collective step's identity adapter (ADR-0006, ADR-0008), cut to what
//! the call sites need: admission closure, `commit(admitted, effect)`, `Effect` token.
use crate::domain::{Error, Result, native};
use std::marker::PhantomData;

/// Invariant brand: only `commit` makes these.
pub struct Step<'s> {
	_brand: PhantomData<fn(&'s ()) -> &'s ()>,
}
pub struct Effect<'s> {
	_brand: PhantomData<fn(&'s ()) -> &'s ()>,
}
pub struct Committed<'s, T> {
	value: T,
	_brand: PhantomData<fn(&'s ()) -> &'s ()>,
}
impl<'s> Step<'s> {
	pub fn require_equal(&mut self, _common_input: &[u8]) {}
	/// The commit point, then the native effect. On MPI an `Err` from the effect aborts the job.
	pub fn commit<A, T>(
		&mut self,
		admitted: A,
		effect: impl FnOnce(A, &mut Effect<'s>) -> Result<T>,
	) -> Result<Committed<'s, T>> {
		native("-- commit point --");
		let value = effect(
			admitted,
			&mut Effect {
				_brand: PhantomData,
			},
		)?;
		Ok(Committed {
			value,
			_brand: PhantomData,
		})
	}
}
pub fn step<T>(
	operation: &str,
	admission: impl for<'s> FnOnce(&mut Step<'s>) -> Result<Committed<'s, T>>,
) -> Result<T> {
	native(format!("-- step {operation} --"));
	let mut step = Step {
		_brand: PhantomData,
	};
	match admission(&mut step) {
		Ok(committed) => Ok(committed.value),
		Err(error) => {
			native(format!("-- rejection: {error:?} --"));
			Err(Error::Rejected)
		}
	}
}

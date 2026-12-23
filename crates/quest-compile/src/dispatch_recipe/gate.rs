//! Bounded decomposition for the `QuEST` target.
use super::GateRecipeStorage;
use crate::{BoundGate, Error, GateAction, Result};
use std::sync::Arc;

/// A primitive gate with a single native dispatch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PrimitiveGate {
	H,
	X,
	Y,
	Z,
	Swap,
	Rx(f64),
	Ry(f64),
	Rz(f64),
}

/// Each phase step applies X to negative controls before and after the native call.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DispatchStep {
	Native(PrimitiveGate),
	PhaseGate(f64),
	ScalarPhase(f64),
}

impl DispatchStep {
	// QuEST primitives accept a signed control mask directly. Only phase
	// operations need a change of basis on negative controls.
	const fn toggles(self, zeros: usize) -> usize {
		match self {
			Self::Native(_) => 0,
			Self::PhaseGate(_) | Self::ScalarPhase(_) => zeros,
		}
	}
}

/// One native call. A toggle identifies a position in the ordered list of
/// negative controls, independent of register placement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NativeDispatch {
	ToggleZero(usize),
	Apply(DispatchStep),
}

/// Exactly the sequences the target can emit. Fixed arities keep preparation
/// allocation-free and prevent a longer decomposition from being truncated.
#[derive(Debug, Clone, Copy)]
enum Sequence {
	Empty,
	One(DispatchStep),
	Two([DispatchStep; 2]),
	Four([DispatchStep; 4]),
}

impl Sequence {
	const fn steps(&self) -> &[DispatchStep] {
		match self {
			Self::Empty => &[],
			Self::One(step) => std::slice::from_ref(step),
			Self::Two(steps) => steps,
			Self::Four(steps) => steps,
		}
	}

	fn decompose(action: GateAction) -> Self {
		use BoundGate as G;
		use DispatchStep::{Native, PhaseGate as Phase, ScalarPhase as Scalar};
		use PrimitiveGate as P;
		use std::f64::consts::{FRAC_PI_2, FRAC_PI_4};

		let gate = match action {
			GateAction::GlobalPhase(angle) => return Self::One(Scalar(angle)),
			GateAction::Gate(gate) => gate,
		};
		match gate {
			G::Id => Self::Empty,
			G::H => Self::One(Native(P::H)),
			G::X => Self::One(Native(P::X)),
			G::Y => Self::One(Native(P::Y)),
			G::Z => Self::One(Native(P::Z)),
			G::Swap => Self::One(Native(P::Swap)),
			G::Rx(x) => Self::One(Native(P::Rx(x))),
			G::Ry(x) => Self::One(Native(P::Ry(x))),
			G::Rz(x) => Self::One(Native(P::Rz(x))),
			G::S => Self::One(Phase(FRAC_PI_2)),
			G::Sdg => Self::One(Phase(-FRAC_PI_2)),
			G::T => Self::One(Phase(FRAC_PI_4)),
			G::Tdg => Self::One(Phase(-FRAC_PI_4)),
			G::Phase(x) => Self::One(Phase(x)),
			G::Sx => Self::Two([Native(P::Rx(FRAC_PI_2)), Scalar(FRAC_PI_4)]),
			G::Sxdg => Self::Two([Native(P::Rx(-FRAC_PI_2)), Scalar(-FRAC_PI_4)]),
			G::U { theta, phi, lambda } => Self::Four([
				Phase(lambda),
				Native(P::Ry(theta)),
				Phase(phi),
				Scalar(theta / 2.0),
			]),
		}
	}
}

/// Ordered target operations and their exact native call count.
#[derive(Debug, Clone, Copy)]
pub struct GateRecipe {
	sequence: Sequence,
	zero_controls: usize,
	native_calls: usize,
}

impl GateRecipe {
	/// Lower an already resolved action in execution order.
	/// # Errors
	/// Rejects non-finite parameters and unrepresentable dispatch counts.
	pub fn lower(action: GateAction, zero_controls: usize) -> Result<Self> {
		Self::validate(&action)?;
		Self::bind(Sequence::decompose(action), zero_controls)
	}

	pub(super) fn validate(action: &GateAction) -> Result<()> {
		match action {
			GateAction::Gate(gate) if gate.parameters().any(|x| !x.is_finite()) => {
				Err(Error::NonFinite)
			}
			GateAction::GlobalPhase(x) if !x.is_finite() => Err(Error::NonFinite),
			_ => Ok(()),
		}
	}

	/// Reuse the decomposition of a shared oracle body under inherited controls.
	/// # Errors
	/// Rejects a profile whose expanded native call count overflows.
	pub fn with_zero_controls(&self, zero_controls: usize) -> Result<Self> {
		Self::bind(self.sequence, zero_controls)
	}

	fn bind(sequence: Sequence, zero_controls: usize) -> Result<Self> {
		let native_calls = sequence.steps().iter().try_fold(0usize, |sum, step| {
			step.toggles(zero_controls)
				.checked_mul(2)
				.and_then(|n| n.checked_add(1))
				.and_then(|n| sum.checked_add(n))
				.ok_or(Error::Budget("dispatch count overflow"))
		})?;
		Ok(Self {
			sequence,
			zero_controls,
			native_calls,
		})
	}

	/// Logical steps before expanding negative-control toggles.
	pub fn steps(&self) -> impl ExactSizeIterator<Item = DispatchStep> {
		self.sequence.steps().iter().copied()
	}

	/// Expand the basis changes lazily. The order of the closing toggles
	/// reverses the opening order, including for controlled scalar phases.
	pub fn dispatches(&self) -> impl Iterator<Item = NativeDispatch> {
		self.steps().flat_map(|step| {
			let indices = 0..step.toggles(self.zero_controls);
			indices
				.clone()
				.map(NativeDispatch::ToggleZero)
				.chain([NativeDispatch::Apply(step)])
				.chain(indices.rev().map(NativeDispatch::ToggleZero))
		})
	}

	#[must_use]
	pub const fn zero_controls(&self) -> usize {
		self.zero_controls
	}

	#[must_use]
	pub const fn native_calls(&self) -> usize {
		self.native_calls
	}

	/// Count one side of the action. Toggled controls cost the same as X,
	/// without visiting the full expanded sequence for each inherited profile.
	pub(super) fn arithmetic(&self, density: bool, has_controls: bool) -> Result<u64> {
		use PrimitiveGate as P;
		let toggles = self
			.native_calls
			.checked_sub(self.steps().len())
			.and_then(|count| u64::try_from(count).ok())
			.and_then(|count| count.checked_mul(2))
			.ok_or(Error::Budget("control arithmetic"))?;
		self.steps().try_fold(toggles, |sum, step| {
			let units = match step {
				DispatchStep::Native(P::Swap) => 4,
				DispatchStep::Native(P::H | P::X | P::Y | P::Rx(_) | P::Ry(_)) => 2,
				DispatchStep::Native(P::Z | P::Rz(_)) | DispatchStep::PhaseGate(_) => 1,
				DispatchStep::ScalarPhase(_) => u64::from(!density || has_controls),
			};
			sum.checked_add(units)
				.ok_or(Error::Budget("gate arithmetic"))
		})
	}

	/// An unconditional scalar phase has no state pass for a density matrix.
	#[must_use]
	pub fn logical_state_passes(&self, density: bool, has_controls: bool) -> usize {
		if density && !has_controls {
			self.native_calls.saturating_sub(
				self.steps()
					.filter(|step| matches!(step, DispatchStep::ScalarPhase(_)))
					.count(),
			)
		} else {
			self.native_calls
		}
	}
}

#[derive(Debug)]
struct Allocation {
	sequence: Sequence,
	storage: Option<GateRecipeStorage>,
}

impl Drop for Allocation {
	fn drop(&mut self) {
		if let Some(storage) = &self.storage {
			storage.release(GateDecomposition::ALLOCATION_BYTES);
		}
	}
}

/// A shared sequence for one resolved action. Its operands and control
/// profile belong to the caller. Cloning retains the same allocation.
#[derive(Debug, Clone)]
pub struct GateDecomposition(Arc<Allocation>);

impl GateDecomposition {
	/// Modeled heap bytes for the sequence, optional accounting handle and
	/// both reference counts. Charge once until the last handle drops.
	/// Handle slots are accounted separately.
	pub const ALLOCATION_BYTES: usize = size_of::<([usize; 2], Allocation)>();

	pub(super) fn lower(action: GateAction, storage: Option<GateRecipeStorage>) -> Result<Self> {
		let allocation = Allocation {
			sequence: Sequence::decompose(action),
			storage,
		};
		if let Some(storage) = &allocation.storage {
			// Dropping the allocation rolls this back even on allocation failure.
			storage.charge(Self::ALLOCATION_BYTES);
		}
		Arc::try_new(allocation)
			.map(Self)
			.map_err(|_| Error::Budget("gate decomposition allocation"))
	}

	/// Whether two handles retain the same allocation.
	#[must_use]
	pub fn shares_storage_with(&self, other: &Self) -> bool {
		Arc::ptr_eq(&self.0, &other.0)
	}

	/// Bind the control profile for this use without allocating.
	/// # Errors
	/// Rejects an unrepresentable expanded dispatch count.
	pub fn with_zero_controls(&self, zero_controls: usize) -> Result<GateRecipe> {
		GateRecipe::bind(self.0.sequence, zero_controls)
	}
}

//! Verify angle ownership against the original leaves, including cancelled terms.
use super::{Caller, RADIANS, Result, SemanticError as Error, Verifier, resources};
use crate::{
	Angle, BoundAngleTarget as Target,
	diagnostic::ResourceKind,
	rational::{self, RBig},
	semantic::retained::sum,
	ssa::{Interface, RoutineAngle},
};
use dashu_base::BitTest;
use dashu_int::IBig;

impl Verifier<'_> {
	pub(super) fn angle(&mut self, caller: Caller, angle: &RoutineAngle) -> Result<()> {
		match angle {
			RoutineAngle::Value(id) => {
				if !self.cfg.context.values.get(id).is_some_and(|value| {
					Some(value.block) == caller.bindings && *value.ty == RADIANS
				}) {
					return Err(Error::invalid(
						"expected radians from this routine's binding block",
					));
				}
				Ok(())
			}
			RoutineAngle::Expression(angle) => self.expression(caller, angle),
			RoutineAngle::Bound { radians, target } => self.bound(*radians, target.as_ref()),
		}
	}

	// Only one angle is examined at a time. Charge the increase in peak
	// temporary storage before inspecting any of its source leaves.
	fn scratch(&mut self, bytes: usize) -> Result<()> {
		let remaining = &mut self.cfg.remaining;
		remaining.storage_bytes = resources::charge(
			ResourceKind::StorageBytes,
			bytes.saturating_sub(self.angle_scratch),
			remaining.storage_bytes,
		)?;
		self.angle_scratch = self.angle_scratch.max(bytes);
		Ok(())
	}

	fn expression(&mut self, caller: Caller, angle: &Angle) -> Result<()> {
		let nodes = resources::angle_nodes(angle)?;
		resources::work(nodes, &mut self.cfg.remaining)?;
		// Allow for the source stack, ordered symbol set and collected IDs.
		self.scratch(
			nodes
				.max(2)
				.checked_mul(256)
				.ok_or_else(|| Error::budget("coherent angle scratch overflow"))?,
		)?;
		let program = self.cfg.context.program.candidate;
		let parameters = angle
			.parameters()
			.map_err(|_| Error::invalid("invalid coherent angle source"))?;
		// Binding is caller work. Even cancelled leaves contribute source
		// obligations, which must precede any effect of the invocation.
		if parameters.is_empty() {
			let heap = angle
				.retained_bytes()
				.map_err(|_| Error::budget("closed angle storage"))?;
			self.scratch(crate::ssa::routine::captures::replay_bytes(angle, heap)?)?;
			angle
				.evaluate(&std::collections::BTreeMap::new())
				.map_err(|_| Error::invalid("unrepresentable closed angle source"))?;
			return Ok(());
		}
		self.binding_order.insert(caller.id);
		for id in parameters {
			// Control flow already proved that each parameter slot appears
			// exactly once in the owning routine's formal list.
			if id.owner() != program.angle_owner
				|| !program.slots.get(id.index()).is_some_and(|slot| {
					slot.region == caller.id
						&& slot.interface == Interface::Parameter
						&& slot.ty == RADIANS
				}) {
				return Err(Error::invalid("foreign or non-angle coherent parameter"));
			}
		}
		Ok(())
	}

	fn bound(&mut self, radians: f64, target: Option<&Target>) -> Result<()> {
		if !radians.is_finite() {
			return Err(Error::invalid("nonfinite bound radians"));
		}
		let (expected, exact_zero) = match target {
			None => return Ok(()),
			Some(Target::DyadicRadians { bits }) => (*bits, false),
			Some(Target::RationalPi {
				numerator,
				denominator,
			}) => {
				self.coefficients(&[numerator, denominator])?;
				let value = rational::to_pi_f64(&ratio(numerator, denominator)?)
					.map_err(|_| Error::invalid("unrepresentable multiple of pi"))?
					.to_bits();
				(value, numerator.is_zero())
			}
			Some(Target::AffinePi {
				radians_numerator,
				radians_denominator,
				pi_numerator,
				pi_denominator,
			}) => {
				self.coefficients(&[
					radians_numerator,
					radians_denominator,
					pi_numerator,
					pi_denominator,
				])?;
				let value = rational::to_affine_f64(
					&ratio(radians_numerator, radians_denominator)?,
					&ratio(pi_numerator, pi_denominator)?,
				)
				.map_err(|_| Error::invalid("unrepresentable affine angle"))?
				.to_bits();
				(value, radians_numerator.is_zero() && pi_numerator.is_zero())
			}
		};
		// An adjoint can negate an already rounded zero. Only mathematical
		// zero lacks a sign. Dyadic and underflowed targets retain theirs.
		if radians.to_bits() != expected && !(exact_zero && radians == 0.0) {
			return Err(Error::invalid("bound radians disagree with angle evidence"));
		}
		Ok(())
	}

	fn coefficients(&mut self, values: &[&IBig]) -> Result<()> {
		let max_bits = quest_mathcore::exact::Limits::default().max_coefficient_bits;
		let mut bytes = 0;
		for value in values {
			let bits = value.bit_len();
			if u64::try_from(bits).unwrap_or(u64::MAX) > max_bits {
				return Err(Error::budget("bound angle coefficient size"));
			}
			let limbs = bits.div_ceil(64).max(1);
			resources::work(
				limbs
					.checked_mul(limbs)
					.ok_or_else(|| Error::budget("bound angle work"))?,
				&mut self.cfg.remaining,
			)?;
			bytes = sum([bytes, bits.div_ceil(8)])?;
		}
		// Account for simultaneous exact operands, products, intervals
		// and division scratch. Allow another KiB per integer for the
		// 4096-bit pi bounds, binary64 scaling and allocation overhead.
		self.scratch(
			sum([bytes, 1024])?
				.checked_mul(64)
				.ok_or_else(|| Error::budget("bound angle scratch"))?,
		)
	}
}

fn ratio(numerator: &IBig, denominator: &IBig) -> Result<RBig> {
	if denominator <= &IBig::ZERO {
		return Err(Error::invalid("bound angle denominator must be positive"));
	}
	Ok(RBig::from_parts_signed(
		numerator.clone(),
		denominator.clone(),
	))
}

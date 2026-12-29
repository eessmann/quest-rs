//! Semantic and bound quantum operations, operand views, and operand remapping.
use super::{BitId, BoundGate, Control, Gate, QubitId};
use crate::{
	angle::{Angle, BoundAngleTarget},
	matrix::{KrausChannel, NumericalOperator},
	quantum::{Error, OracleFragment, Result},
};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub enum SemanticOperation {
	Gate {
		gate: Gate,
		targets: Arc<[QubitId]>,
		controls: Arc<[Control]>,
	},
	GlobalPhase {
		angle: Angle,
		controls: Arc<[Control]>,
	},
	Numerical {
		matrix: NumericalOperator,
		targets: Arc<[QubitId]>,
		controls: Arc<[Control]>,
	},
	Oracle {
		fragment: OracleFragment,
		targets: Arc<[QubitId]>,
		controls: Arc<[Control]>,
	},
	Measure {
		qubit: QubitId,
		bit: BitId,
	},
	Reset {
		qubit: QubitId,
	},
	Barrier {
		qubits: Arc<[QubitId]>,
	},
	Channel {
		channel: KrausChannel,
		targets: Arc<[QubitId]>,
	},
	Conditional {
		bit: BitId,
		expected: bool,
		operation: Box<Self>,
	},
}

#[derive(Debug, Clone)]
pub enum Operation {
	Gate {
		gate: BoundGate,
		targets: Arc<[QubitId]>,
		controls: Arc<[Control]>,
	},
	GlobalPhase {
		radians: f64,
		controls: Arc<[Control]>,
	},
	Numerical {
		matrix: NumericalOperator,
		targets: Arc<[QubitId]>,
		controls: Arc<[Control]>,
	},
	Oracle {
		fragment: OracleFragment,
		targets: Arc<[QubitId]>,
		controls: Arc<[Control]>,
	},
	Measure {
		qubit: QubitId,
		bit: BitId,
	},
	Reset {
		qubit: QubitId,
	},
	Barrier {
		qubits: Arc<[QubitId]>,
	},
	Channel {
		channel: KrausChannel,
		targets: Arc<[QubitId]>,
	},
	Conditional {
		bit: BitId,
		expected: bool,
		operation: Box<Self>,
	},
}

/// Ordered borrowed operands. A conditional exposes its quantum body's operands.
/// Classical read/write dependencies remain separate from this view.
#[derive(Debug, Clone, Copy)]
pub struct Operands<'a> {
	targets: &'a [QubitId],
	controls: &'a [Control],
}
impl<'a> Operands<'a> {
	#[must_use]
	pub const fn targets(self) -> &'a [QubitId] {
		self.targets
	}
	#[must_use]
	pub const fn controls(self) -> &'a [Control] {
		self.controls
	}
	pub fn qubits(self) -> impl Iterator<Item = QubitId> + Clone + 'a {
		self.targets
			.iter()
			.copied()
			.chain(self.controls.iter().map(|control| control.qubit()))
	}
}
macro_rules! operand_view {
	($operation:expr) => {
		match $operation {
			Self::Gate {
				targets, controls, ..
			}
			| Self::Numerical {
				targets, controls, ..
			}
			| Self::Oracle {
				targets, controls, ..
			} => Operands { targets, controls },
			Self::GlobalPhase { controls, .. } => Operands {
				targets: &[],
				controls,
			},
			Self::Measure { qubit, .. } | Self::Reset { qubit } => Operands {
				targets: std::slice::from_ref(qubit),
				controls: &[],
			},
			Self::Barrier { qubits } => Operands {
				targets: qubits,
				controls: &[],
			},
			Self::Channel { targets, .. } => Operands {
				targets,
				controls: &[],
			},
			Self::Conditional { operation, .. } => operation.operands(),
		}
	};
}
/// Access kind for classical bit dependencies inside nested `Conditional` bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitAccess {
	Read,
	Write,
}

const MAX_CONDITIONAL_DEPTH: usize = 64;

impl Operation {
	/// Visit this operation and every body nested inside `Conditional` wrappers.
	pub fn visit_nested(&self, visitor: &mut impl FnMut(&Self)) {
		fn walk(op: &Operation, depth: usize, visitor: &mut impl FnMut(&Operation)) {
			visitor(op);
			if depth < MAX_CONDITIONAL_DEPTH
				&& let Operation::Conditional { operation, .. } = op
			{
				walk(operation, depth.saturating_add(1), visitor);
			}
		}
		walk(self, 0, visitor);
	}

	/// Return true if this operation or any nested `Conditional` body satisfies `predicate`.
	#[must_use]
	pub fn any_nested(&self, predicate: impl Fn(&Self) -> bool) -> bool {
		let mut found = false;
		self.visit_nested(&mut |op| {
			if !found && predicate(op) {
				found = true;
			}
		});
		found
	}

	#[must_use]
	pub fn contains_channel(&self) -> bool {
		self.any_nested(|op| matches!(op, Self::Channel { .. }))
	}

	#[must_use]
	pub fn contains_stochastic(&self) -> bool {
		self.any_nested(|op| {
			matches!(
				op,
				Self::Measure { .. } | Self::Reset { .. } | Self::Channel { .. }
			)
		})
	}

	#[must_use]
	pub fn contains_non_unitary_or_opaque(&self) -> bool {
		self.any_nested(|op| {
			matches!(
				op,
				Self::Numerical { .. }
					| Self::Oracle { .. }
					| Self::Conditional { .. }
					| Self::Measure { .. }
					| Self::Reset { .. }
					| Self::Channel { .. }
			)
		})
	}

	/// Count oracle queries inside this operation, recursing through `Conditional`
	/// up to `MAX_CONDITIONAL_DEPTH`.
	/// # Errors
	/// Rejects excessive conditional nesting or query-count overflow.
	pub fn nested_oracle_query_count(&self) -> Result<usize> {
		fn count(op: &Operation, depth: usize) -> Result<usize> {
			if depth > MAX_CONDITIONAL_DEPTH {
				return Err(Error::Budget("conditional nesting depth"));
			}
			match op {
				Operation::Oracle { fragment, .. } => Ok(fragment.query_count()),
				Operation::Conditional { operation, .. } => {
					count(operation, depth.saturating_add(1))
				}
				_ => Ok(0),
			}
		}
		count(self, 0)
	}

	/// Retained operand payloads and Arc headers, counted per occurrence even when shared.
	/// Allocator bookkeeping is excluded. Conditional body inline storage is included.
	/// # Errors
	/// Rejects storage arithmetic overflow.
	pub fn operand_storage_bytes(&self) -> Result<usize> {
		fn bank<T>(values: &[T]) -> Result<usize> {
			values
				.len()
				.checked_mul(size_of::<T>())
				.and_then(|bytes| bytes.checked_add(const { 2 * size_of::<usize>() }))
				.and_then(|bytes| bytes.checked_add(align_of::<T>()))
				.ok_or(Error::Budget("operand storage"))
		}
		let bytes = match self {
			Self::Gate {
				targets, controls, ..
			}
			| Self::Numerical {
				targets, controls, ..
			}
			| Self::Oracle {
				targets, controls, ..
			} => bank(targets.as_ref())?.checked_add(bank(controls.as_ref())?),
			Self::GlobalPhase { controls, .. } => Some(bank(controls.as_ref())?),
			Self::Barrier { qubits } => Some(bank(qubits.as_ref())?),
			Self::Channel { targets, channel } => {
				bank(targets.as_ref())?.checked_add(bank(channel.operators())?)
			}
			Self::Conditional { operation, .. } => operation
				.operand_storage_bytes()?
				.checked_add(size_of::<Self>()),
			Self::Measure { .. } | Self::Reset { .. } => Some(0),
		};
		bytes.ok_or(Error::Budget("operand storage"))
	}
	#[must_use]
	pub fn operands(&self) -> Operands<'_> {
		operand_view!(self)
	}
	pub fn qubits(&self) -> impl Iterator<Item = QubitId> + Clone + '_ {
		self.operands().qubits()
	}
}
pub struct MappedOperands {
	pub targets: Arc<[QubitId]>,
	pub controls: Arc<[Control]>,
}
impl MappedOperands {
	#[must_use]
	pub fn scope(self) -> Arc<[QubitId]> {
		self.targets
			.iter()
			.copied()
			.chain(self.controls.iter().map(|c| c.qubit()))
			.collect()
	}
}
/// # Errors
/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
pub fn remap_operands(
	local: Operands<'_>,
	mapping: &[QubitId],
	outer: &[Control],
) -> Result<MappedOperands> {
	let map = |qubit: QubitId| mapping.get(qubit.index()).copied().ok_or(Error::InvalidId);
	Ok(MappedOperands {
		targets: local
			.targets
			.iter()
			.copied()
			.map(map)
			.collect::<Result<_>>()?,
		controls: local
			.controls
			.iter()
			.map(|c| Ok(Control::new(map(c.qubit())?, c.state())))
			.chain(outer.iter().copied().map(Ok))
			.collect::<Result<_>>()?,
	})
}

impl SemanticOperation {
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	pub fn equivalence_work_estimate(&self) -> Result<u64> {
		match self {
			Self::Gate { gate, .. } => gate.angles().try_fold(1u64, |total, angle| {
				total
					.checked_add(angle.equivalence_work_estimate()?)
					.ok_or(Error::Budget("operation equivalence work"))
			}),
			Self::GlobalPhase { angle, .. } => Ok(angle.equivalence_work_estimate()?),
			_ => Ok(1),
		}
	}
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	pub fn binding_work_estimate(&self) -> Result<u64> {
		let work = match self {
			Self::Gate { gate, .. } => gate.angles().try_fold(1u64, |total, angle| {
				total
					.checked_add(angle.binding_work_estimate()?)
					.ok_or(Error::Budget("angle binding work"))
			})?,
			Self::GlobalPhase { angle, .. } => angle.binding_work_estimate()?,
			Self::Conditional { operation, .. } => operation.binding_work_estimate()?,
			Self::Numerical { .. }
			| Self::Oracle { .. }
			| Self::Measure { .. }
			| Self::Reset { .. }
			| Self::Barrier { .. }
			| Self::Channel { .. } => 1,
		};
		Ok(work)
	}
	#[must_use]
	pub fn operands(&self) -> Operands<'_> {
		operand_view!(self)
	}
	pub fn qubits(&self) -> impl Iterator<Item = QubitId> + Clone + '_ {
		self.operands().qubits()
	}
	/// Visit this operation and every body nested inside `Conditional` wrappers.
	pub fn visit_nested(&self, visitor: &mut impl FnMut(&Self)) {
		fn walk(
			op: &SemanticOperation,
			depth: usize,
			visitor: &mut impl FnMut(&SemanticOperation),
		) {
			visitor(op);
			if depth < MAX_CONDITIONAL_DEPTH
				&& let SemanticOperation::Conditional { operation, .. } = op
			{
				walk(operation, depth.saturating_add(1), visitor);
			}
		}
		walk(self, 0, visitor);
	}

	/// Return true if this operation or any nested `Conditional` body satisfies `predicate`.
	#[must_use]
	pub fn any_nested(&self, predicate: impl Fn(&Self) -> bool) -> bool {
		let mut found = false;
		self.visit_nested(&mut |op| {
			if !found && predicate(op) {
				found = true;
			}
		});
		found
	}

	#[must_use]
	pub fn contains_channel(&self) -> bool {
		self.any_nested(|op| matches!(op, Self::Channel { .. }))
	}

	#[must_use]
	pub fn contains_stochastic(&self) -> bool {
		self.any_nested(|op| {
			matches!(
				op,
				Self::Measure { .. } | Self::Reset { .. } | Self::Channel { .. }
			)
		})
	}

	/// Visit every classical bit read or write, including inside nested `Conditional`s.
	pub fn visit_classical_bits(&self, visitor: &mut impl FnMut(BitId, BitAccess)) {
		self.visit_nested(&mut |op| match op {
			Self::Measure { bit, .. } => visitor(*bit, BitAccess::Write),
			Self::Conditional { bit, .. } => visitor(*bit, BitAccess::Read),
			_ => {}
		});
	}

	#[must_use]
	pub fn stochastic(&self) -> bool {
		self.contains_stochastic()
	}
	#[must_use]
	pub const fn exact_unitary(&self) -> bool {
		matches!(
			self,
			Self::Gate { .. } | Self::GlobalPhase { .. } | Self::Barrier { .. }
		)
	}
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	pub(in crate::quantum) fn bind(
		&self,
		b: &mut crate::quantum::program::Bindings,
	) -> Result<(Operation, Vec<Option<BoundAngleTarget>>)> {
		Ok(match self {
			Self::Gate {
				gate,
				targets,
				controls,
			} => {
				let (gate, identities) = gate.bind(b.values())?;
				(
					Operation::Gate {
						gate,
						targets: targets.clone(),
						controls: controls.clone(),
					},
					identities,
				)
			}
			Self::GlobalPhase { angle, controls } => {
				let (radians, target) = angle.evaluate_target(b.values())?;
				(
					Operation::GlobalPhase {
						radians,
						controls: controls.clone(),
					},
					vec![Some(target)],
				)
			}
			Self::Numerical {
				matrix,
				targets,
				controls,
			} => (
				Operation::Numerical {
					matrix: matrix.clone(),
					targets: targets.clone(),
					controls: controls.clone(),
				},
				vec![],
			),
			Self::Oracle {
				fragment,
				targets,
				controls,
			} => (
				Operation::Oracle {
					fragment: fragment.clone(),
					targets: targets.clone(),
					controls: controls.clone(),
				},
				vec![],
			),
			Self::Measure { qubit, bit } => (
				Operation::Measure {
					qubit: *qubit,
					bit: *bit,
				},
				vec![],
			),
			Self::Reset { qubit } => (Operation::Reset { qubit: *qubit }, vec![]),
			Self::Barrier { qubits } => (
				Operation::Barrier {
					qubits: qubits.clone(),
				},
				vec![],
			),
			Self::Channel { channel, targets } => (
				Operation::Channel {
					channel: channel.clone(),
					targets: targets.clone(),
				},
				vec![],
			),
			Self::Conditional {
				bit,
				expected,
				operation,
			} => {
				let (body, identities) = operation.bind(b)?;
				(
					Operation::Conditional {
						bit: *bit,
						expected: *expected,
						operation: Box::new(body),
					},
					identities,
				)
			}
		})
	}
}

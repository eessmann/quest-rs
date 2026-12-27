//! Check the typed source, including arms about to be pruned.
use super::{Context, calls::CallGraph};
use crate::{
	SourceSpan,
	classical::ScalarType,
	semantic::{ErrorKind, SemanticError, draft::InstructionKind as K},
	ssa::{BlockId, GateModifier, Terminator, Type, ValueId},
};
use std::collections::BTreeMap;

/// Decisions keyed by the defining expression. Unlike block numbers or
/// instruction positions, these gate values survive CFG pruning unchanged.
#[derive(Default)]
pub(in crate::semantic) struct GateDecisions {
	pub branches: BTreeMap<ValueId, bool>,
	pub powers: BTreeMap<ValueId, i128>,
	pub exact_captures: BTreeMap<usize, RequiresUnitary>,
}

/// Preserve the raw operation that demanded exactness before combining
/// repeated powers, cancelling two inverses or deleting a zero repeat.
#[derive(Clone, Copy)]
pub(in crate::semantic) enum RequiresUnitary {
	Inverse(Option<SourceSpan>),
	NegativePower(Option<SourceSpan>),
	SignedPower(Option<SourceSpan>),
}

impl RequiresUnitary {
	pub(in crate::semantic) const fn span(self) -> Option<SourceSpan> {
		match self {
			Self::Inverse(span) | Self::NegativePower(span) | Self::SignedPower(span) => span,
		}
	}

	pub(in crate::semantic) fn numerical_error(self) -> SemanticError {
		self.error_for("oracle")
	}

	pub(in crate::semantic) fn error_for(self, name: &str) -> SemanticError {
		let (span, message) = match self {
			Self::Inverse(span) | Self::NegativePower(span) => (
				span,
				format!(
					"numerical {name} requires adjoint; inverse and negative powers require exact semantics"
				),
			),
			Self::SignedPower(span) => (
				span,
				format!(
					"numerical {name} power requires an unsigned or statically nonnegative count"
				),
			),
		};
		SemanticError::new(ErrorKind::Capability, message).at(span)
	}
}

pub(super) fn resolve(
	context: &Context<'_>,
	conditions: &BTreeMap<BlockId, SourceSpan>,
	calls: CallGraph,
	imports: &[crate::semantic::compile::Import],
) -> Result<GateDecisions, SemanticError> {
	let program = context.program;
	let mut decisions = GateDecisions::default();
	let mut requirements = BTreeMap::new();
	for block in &program.blocks {
		let in_gate = program
			.regions
			.get(block.region.index())
			.ok_or_else(|| SemanticError::invalid("missing caller"))?
			.gate;
		for item in &block.instructions {
			let (callee, modifiers) = match &item.kind {
				K::Gate { modifiers, .. } => (None, modifiers),
				K::Call {
					region, modifiers, ..
				} => (Some(region.index()), modifiers),
				_ => continue,
			};
			for modifier in modifiers {
				if let Some(requirement) =
					decisions.modifier(context, modifier, item.span, in_gate)?
					&& let Some(callee) = callee
				{
					requirements.entry(callee).or_insert(requirement);
				}
			}
		}
	}
	decisions.exact_captures = calls.exact_captures(program, requirements, imports);
	decisions.resolve_branches(context, conditions)?;
	Ok(decisions)
}

impl GateDecisions {
	fn modifier(
		&mut self,
		context: &Context<'_>,
		modifier: &GateModifier,
		span: Option<SourceSpan>,
		gate: bool,
	) -> Result<Option<RequiresUnitary>, SemanticError> {
		match modifier {
			GateModifier::Inverse => Ok(Some(RequiresUnitary::Inverse(span))),
			GateModifier::Adjoint | GateModifier::Control { .. } => Ok(None),
			GateModifier::Power(id) => {
				let span = context
					.values
					.get(id)
					.and_then(|definition| definition.instruction(context.program))
					.and_then(|item| item.span)
					.or(span);
				if let Some(value) = context.constants.get(id).and_then(|v| v.to_i128().ok()) {
					self.powers.insert(*id, value);
					return Ok((value < 0).then_some(RequiresUnitary::NegativePower(span)));
				}
				if gate {
					return Err(SemanticError::new(
						ErrorKind::ControlFlow,
						"gate power must be known at compile time",
					)
					.at(span));
				}
				let signed = matches!(context.ty(*id)?, Type::Scalar(ScalarType::Int(_)));
				Ok(signed.then_some(RequiresUnitary::SignedPower(span)))
			}
		}
	}

	fn resolve_branches(
		&mut self,
		context: &Context<'_>,
		conditions: &BTreeMap<BlockId, SourceSpan>,
	) -> Result<(), SemanticError> {
		let program = context.program;
		// A gate cannot change classical storage. Its selected edges have at
		// most one successor per block, and visiting the same block twice on
		// one path means that path never terminates. Each block is scanned once.
		let mut visited = vec![None; program.blocks.len()];
		for start in &program.blocks {
			let region = program
				.regions
				.get(start.region.index())
				.ok_or_else(|| SemanticError::invalid("missing gate region"))?;
			if !region.gate {
				continue;
			}
			let mut block = start;
			loop {
				let path = visited
					.get_mut(block.id.index())
					.ok_or_else(|| SemanticError::invalid("missing gate block"))?;
				if *path == Some(start.id) {
					return Err(SemanticError::new(
						ErrorKind::ControlFlow,
						"gate loop must terminate at compile time",
					)
					.at(conditions.get(&block.id).copied()));
				}
				if path.is_some() {
					break;
				}
				*path = Some(start.id);
				let edge = match &block.terminator {
					Some(Terminator::Jump(edge)) => edge,
					Some(Terminator::Branch {
						condition,
						then_edge,
						else_edge,
					}) => {
						let choice = context
							.constants
							.get(condition)
							.and_then(|v| v.to_bool().ok())
							.ok_or_else(|| {
								SemanticError::new(
									ErrorKind::ControlFlow,
									"gate condition must be known at compile time",
								)
								.at(conditions.get(&block.id).copied())
							})?;
						self.branches.insert(*condition, choice);
						if choice { then_edge } else { else_edge }
					}
					_ => break,
				};
				block = program
					.blocks
					.get(edge.target.index())
					.ok_or_else(|| SemanticError::invalid("missing gate successor"))?;
			}
		}
		Ok(())
	}
}

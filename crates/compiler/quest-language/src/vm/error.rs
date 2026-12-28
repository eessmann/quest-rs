//! Runtime errors, execution call-stack context, and owned-diagnostic conversion.
use crate::{
	Diagnostic, DiagnosticCause, SourceMap, SourceSpan, Stage,
	classical::ValueError,
	diagnostic::{
		Entity, ExecutionContext, InstructionOccurrence, IrOccurrence, Label, LabelStyle,
		LanguageFailureKind,
	},
	ssa::{BlockId, RegionId},
};
use std::{error::Error as StdError, fmt};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeContext {
	pub region: RegionId,
	pub block: BlockId,
}

#[derive(Debug)]
pub enum RuntimeCause<E> {
	Backend(E),
	Value(ValueError),
	/// Exact angle arithmetic failed while binding a coherent call.
	/// Nonfinite binary64 conversions retain their scalar value error.
	Angle(crate::angle::Error),
	MissingInput(String),
	UnexpectedInput(String),
	InputType(String),
	MissingCapture(usize),
	CaptureType(usize),
	Uninitialized,
	Alias,
	Assertion(String),
	StepLimit,
	FrameLimit,
	StorageLimit,
	DispatchIdExhausted,
	Allocation,
	InvalidVerifiedProgram(&'static str),
	Unsupported(&'static str),
}
impl<E: fmt::Display> fmt::Display for RuntimeCause<E> {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Unsupported(capability) => {
				write!(formatter, "unsupported capability: {capability}")
			}
			Self::Backend(error) => write!(formatter, "quantum backend failed: {error}"),
			Self::Value(error) => error.fmt(formatter),
			Self::Angle(error) => error.fmt(formatter),
			Self::MissingInput(name) => write!(formatter, "missing runtime input {name}"),
			Self::UnexpectedInput(name) => write!(formatter, "unexpected runtime input {name}"),
			Self::InputType(name) => write!(formatter, "runtime input {name} has the wrong type"),
			Self::MissingCapture(index) => write!(formatter, "missing runtime capture {index}"),
			Self::CaptureType(index) => {
				write!(formatter, "runtime capture {index} has the wrong type")
			}
			Self::Uninitialized => formatter.write_str("runtime storage is not initialized"),
			Self::Alias => formatter.write_str("runtime mutable references alias"),
			Self::Assertion(message) => write!(formatter, "runtime assertion failed: {message}"),
			Self::StepLimit => formatter.write_str("interpreter step limit exceeded"),
			Self::FrameLimit => formatter.write_str("interpreter call-frame limit exceeded"),
			Self::StorageLimit => formatter.write_str("interpreter storage limit exceeded"),
			Self::DispatchIdExhausted => formatter.write_str("dispatch publication IDs exhausted"),
			Self::Allocation => formatter.write_str("interpreter allocation failed"),
			Self::InvalidVerifiedProgram(message) => {
				write!(
					formatter,
					"verified SSA runtime invariant failed: {message}"
				)
			}
		}
	}
}
impl<E> RuntimeCause<E> {
	fn diagnostic_cause(&self, reason: &str) -> DiagnosticCause {
		use crate::{
			angle::Error as Angle,
			symbolic::{Error as Symbolic, ExactError},
		};
		match self {
			Self::MissingInput(name) | Self::UnexpectedInput(name) => {
				DiagnosticCause::UnknownSymbol { name: name.clone() }
			}
			Self::Assertion(message) => DiagnosticCause::InvalidControlFlow {
				reason: message.clone(),
			},
			Self::Angle(
				Angle::Budget(_)
				| Angle::Symbolic(
					Symbolic::SourceLimit
					| Symbolic::Exact(
						ExactError::CoefficientLimit
						| ExactError::TermLimit
						| ExactError::StorageLimit
						| ExactError::WorkLimit,
					),
				),
			)
			| Self::StepLimit
			| Self::FrameLimit
			| Self::StorageLimit
			| Self::DispatchIdExhausted
			| Self::Allocation => DiagnosticCause::ResourceFailure {
				reason: reason.to_owned(),
			},
			Self::Unsupported(capability) => DiagnosticCause::UnsupportedCapability {
				capability: (*capability).into(),
			},
			Self::Backend(_) => DiagnosticCause::Lifecycle {
				reason: reason.to_owned(),
			},
			Self::Angle(_) | Self::Value(_) | Self::InputType(_) => {
				DiagnosticCause::LanguageFailure {
					kind: if matches!(self, Self::InputType(_)) {
						LanguageFailureKind::RuntimeInput
					} else {
						LanguageFailureKind::RuntimeValue
					},
					reason: reason.to_owned(),
				}
			}
			Self::MissingCapture(_) | Self::CaptureType(_) => DiagnosticCause::LanguageFailure {
				kind: LanguageFailureKind::RuntimeCapture,
				reason: reason.to_owned(),
			},
			Self::Uninitialized | Self::Alias => DiagnosticCause::LanguageFailure {
				kind: if matches!(self, Self::Alias) {
					LanguageFailureKind::Alias
				} else {
					LanguageFailureKind::DefiniteAssignment
				},
				reason: reason.to_owned(),
			},
			Self::InvalidVerifiedProgram(_) => DiagnosticCause::LanguageFailure {
				kind: LanguageFailureKind::InvalidIr,
				reason: reason.to_owned(),
			},
		}
	}
}

/// Failure location and progress. A failed run leaves backend state unspecified
/// and returns no classical outputs or measurement results.
#[derive(Debug)]
pub struct RuntimeError<E> {
	pub cause: RuntimeCause<E>,
	pub block: Option<BlockId>,
	pub instruction: Option<usize>,
	pub span: Option<Box<SourceSpan>>,
	/// Successful measurements before failure, excluding any internal to a reset.
	pub completed_measurements: usize,
	/// Successful resets before failure, one per qubit regardless of implementation.
	pub completed_resets: usize,
	pub context: Box<[RuntimeContext]>,
}
impl<E> RuntimeError<E> {
	// Admission failures have no active frame or source location. In
	// particular a zero-byte refusal must not allocate a temporary fault.
	pub(super) fn bare(cause: RuntimeCause<E>) -> Self {
		Self {
			cause,
			block: None,
			instruction: None,
			span: None,
			completed_measurements: 0,
			completed_resets: 0,
			context: Box::default(),
		}
	}
}
impl<E: fmt::Display> fmt::Display for RuntimeError<E> {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		self.cause.fmt(formatter)
	}
}
impl<E: StdError + 'static> StdError for RuntimeError<E> {
	fn source(&self) -> Option<&(dyn StdError + 'static)> {
		match &self.cause {
			RuntimeCause::Backend(error) => Some(error),
			RuntimeCause::Value(error) => Some(error),
			RuntimeCause::Angle(error) => Some(error),
			_ => None,
		}
	}
}
impl<E: fmt::Display> RuntimeError<E> {
	/// Build a self-contained execution diagnostic from retained source snapshots.
	///
	/// A missing source snapshot is not treated as renderable source text. Rust
	/// macro frontends can attach their retained compiler location separately.
	#[must_use]
	pub fn diagnostic(&self, sources: &SourceMap) -> Diagnostic {
		let reason = self.cause.to_string();
		let cause = self.cause.diagnostic_cause(&reason);
		let mut diagnostic = Diagnostic::new(Stage::Execution, cause, &reason);
		diagnostic.occurrence = self.span.as_deref().copied();
		diagnostic.sources = sources.clone();
		if let Some(span) = self
			.span
			.as_deref()
			.copied()
			.filter(|span| diagnostic.sources.slice(*span).is_ok())
		{
			diagnostic.labels.push(Label {
				span,
				style: LabelStyle::Primary,
				message: reason,
			});
		}
		if let Some(block) = self.block {
			let program = block.owner().value();
			diagnostic.provenance.entity = self.instruction.map_or_else(
				|| {
					Some(Entity::Block(IrOccurrence {
						program,
						index: block.index(),
					}))
				},
				|instruction| {
					Some(Entity::Operation(InstructionOccurrence {
						program,
						block: block.index(),
						instruction,
					}))
				},
			);
		}
		diagnostic.provenance.execution = self
			.context
			.iter()
			.map(|context| ExecutionContext {
				region: IrOccurrence {
					program: context.region.owner().value(),
					index: context.region.index(),
				},
				block: IrOccurrence {
					program: context.block.owner().value(),
					index: context.block.index(),
				},
			})
			.collect();
		let plural = |count| if count == 1 { "" } else { "s" };
		diagnostic.notes.push(format!(
			"{} measurement{} and {} reset{} completed before failure",
			self.completed_measurements,
			plural(self.completed_measurements),
			self.completed_resets,
			plural(self.completed_resets)
		));
		diagnostic
	}
}

pub(super) struct Fault<E> {
	pub cause: RuntimeCause<E>,
	pub block: Option<BlockId>,
	pub instruction: Option<usize>,
	pub span: Option<SourceSpan>,
	pub completed_measurements: usize,
	pub completed_resets: usize,
	pub context: Vec<RuntimeContext>,
}
impl<E> Fault<E> {
	pub(super) fn bare(cause: RuntimeCause<E>) -> Box<Self> {
		Box::new(Self {
			cause,
			block: None,
			instruction: None,
			span: None,
			completed_measurements: 0,
			completed_resets: 0,
			context: Vec::new(),
		})
	}
	pub(super) fn finish(self) -> RuntimeError<E> {
		RuntimeError {
			cause: self.cause,
			block: self.block,
			instruction: self.instruction,
			span: self.span.map(Box::new),
			completed_measurements: self.completed_measurements,
			completed_resets: self.completed_resets,
			context: self.context.into_boxed_slice(),
		}
	}
}

pub(super) type VmResult<T, E> = Result<T, Box<Fault<E>>>;

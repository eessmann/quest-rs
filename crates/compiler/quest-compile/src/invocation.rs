//! One immutable template per macro site, one linked owner per evaluation.
pub use crate::structured::source::{Invocation, Template};
use crate::{Angle, AngleCapture, LanguageError, capture_angle};
use quest_language::{
	Routine, Unitary, classical::ScalarValue, routine::Coherent, semantic::template::Argument,
	ssa::Captures,
};
use std::collections::BTreeMap;

/// Accumulate scalar and handle captures in separate namespaces while
/// executing each Rust expression once, in lexical order.
pub struct Arguments {
	scalars: Vec<ScalarValue>,
	exact: BTreeMap<usize, Angle>,
	handles: Vec<Argument>,
}

impl Arguments {
	/// # Errors
	/// Rejects unrepresentable or exhausted capture storage.
	pub fn new(scalars: usize, handles: usize) -> Result<Self, LanguageError> {
		let mut values = Vec::new();
		let mut routines = Vec::new();
		values
			.try_reserve_exact(scalars)
			.map_err(|_| LanguageError::Budget("scalar captures"))?;
		routines
			.try_reserve_exact(handles)
			.map_err(|_| LanguageError::Budget("routine captures"))?;
		Ok(Self {
			scalars: values,
			exact: BTreeMap::new(),
			handles: routines,
		})
	}

	/// # Errors
	/// Rejects nonfinite or unbound angles.
	pub fn angle(&mut self, angle: impl AngleCapture) -> Result<(), LanguageError> {
		let value = capture_angle(angle)?;
		if let Some(exact) = value.exact() {
			self.exact.insert(self.scalars.len(), exact.clone());
		}
		self.scalars.push(value.scalar());
		Ok(())
	}

	pub fn coherent<K: Coherent>(&mut self, position: usize, handle: Routine<K>) {
		self.handles.push(Argument::routine(position, handle));
	}

	pub fn unitary(&mut self, position: usize, handle: Routine<Unitary>) {
		self.handles.push(Argument::unitary(position, handle));
	}
}

impl Template {
	/// # Errors
	/// Rejects mismatched actuals and failed verification of this invocation.
	pub fn invoke(&self, arguments: Arguments) -> Result<Invocation, LanguageError> {
		let captures = Captures {
			scalars: arguments.scalars.into(),
			exact: arguments.exact.into(),
			..Captures::default()
		};
		self.bind(&captures, &arguments.handles)
	}
}

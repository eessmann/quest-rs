//! Ownership and comparison of classical inputs and outputs.
use super::classical_matches;
use crate::{classical::ScalarValue, ssa};
use std::{fmt, mem, slice};

/// Owned classical input or output, including nested fixed arrays.
///
/// Borrow an array with [`Self::as_array`] or take its elements with
/// [`Self::into_array`]. A by-value pattern cannot move the vector out of
/// [`Self::Array`] because this type implements [`Drop`] for stack-safe cleanup.
/// Deep values use compact debug output even with `{:#?}` to bound indentation.
///
/// ```
/// use quest_language::{classical::ScalarValue, vm::ClassicalValue};
///
/// let flag = ScalarValue::boolean(true);
/// let array = ClassicalValue::Array(vec![ClassicalValue::Scalar(flag)]);
/// let mut values = array.into_array().unwrap();
/// let scalar = values.pop().unwrap().into_array().unwrap_err();
/// assert_eq!(scalar.as_scalar(), Some(&flag));
/// ```
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ClassicalValue {
	Scalar(ScalarValue),
	Array(Vec<Self>),
}

impl ClassicalValue {
	/// Take ownership of an array's elements without copying them.
	///
	/// # Errors
	/// Returns the original value unchanged if it is a scalar.
	pub fn into_array(mut self) -> Result<Vec<Self>, Self> {
		match &mut self {
			Self::Array(values) => Ok(mem::take(values)),
			Self::Scalar(_) => Err(self),
		}
	}

	/// Check the complete scalar type or nested fixed array shape without allocation.
	#[must_use]
	pub fn matches_type(&self, ty: &ssa::Type) -> bool {
		classical_matches(self, ty)
	}

	#[must_use]
	pub const fn as_scalar(&self) -> Option<&ScalarValue> {
		if let Self::Scalar(value) = self {
			Some(value)
		} else {
			None
		}
	}

	#[must_use]
	pub fn as_array(&self) -> Option<&[Self]> {
		if let Self::Array(values) = self {
			Some(values)
		} else {
			None
		}
	}
}

impl Drop for ClassicalValue {
	fn drop(&mut self) {
		let Self::Array(items) = self else { return };
		// Each suspended row stores its parent in the slot just vacated
		// by pop. Even cleanup on a rejected run needs no heap scratch.
		let mut parents = Vec::new();
		loop {
			while let Some(mut value) = items.pop() {
				if let Self::Array(children) = &mut value {
					if !items.is_empty() {
						items.push(Self::Array(parents));
						parents = mem::take(items);
					}
					*items = mem::take(children);
				}
			}
			let Some(Ok(link)) = parents.pop().map(Self::into_array) else {
				return;
			};
			*items = parents;
			parents = link;
		}
	}
}

impl Clone for ClassicalValue {
	fn clone(&self) -> Self {
		if let Self::Scalar(scalar) = self {
			return Self::Scalar(*scalar);
		}
		let mut copy = Self::Array(Vec::new());
		let mut rows = Rows::new(slice::from_ref(self).iter().zip(slice::from_mut(&mut copy)));
		while let Some((source, target)) = rows.next() {
			if let (Self::Array(items), Self::Array(copies)) = (source, target) {
				// Only the storage charged for these elements is available.
				copies.reserve_exact(items.len());
				copies.extend(items.iter().map(|item| match item {
					Self::Scalar(scalar) => Self::Scalar(*scalar),
					Self::Array(_) => Self::Array(Vec::new()),
				}));
				rows.descend(items.iter().zip(copies));
			}
		}
		copy
	}
}

impl PartialEq for ClassicalValue {
	fn eq(&self, other: &Self) -> bool {
		if let (Self::Scalar(a), Self::Scalar(b)) = (self, other) {
			return a == b;
		}
		let mut rows = Rows::new(slice::from_ref(self).iter().zip(slice::from_ref(other)));
		while let Some(pair) = rows.next() {
			match pair {
				(Self::Scalar(a), Self::Scalar(b)) if a == b => {}
				(Self::Array(a), Self::Array(b)) if a.len() == b.len() => {
					rows.descend(a.iter().zip(b));
				}
				_ => return false,
			}
		}
		true
	}
}

impl fmt::Debug for ClassicalValue {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		// Indenting one line per level would produce quadratic output.
		// Keep the usual pretty formatter only for shallow values.
		fn shallow(value: &ClassicalValue, levels: usize) -> bool {
			match value {
				ClassicalValue::Scalar(_) => true,
				ClassicalValue::Array(items) => levels
					.checked_sub(1)
					.is_some_and(|n| items.iter().all(|item| shallow(item, n))),
			}
		}

		fn row(
			items: &[ClassicalValue],
			depth: usize,
		) -> impl ExactSizeIterator<Item = (usize, usize, &ClassicalValue)> {
			items
				.iter()
				.enumerate()
				.map(move |(i, item)| (depth, i, item))
		}

		if matches!(self, Self::Scalar(_)) || f.alternate() && shallow(self, 16) {
			return match self {
				Self::Scalar(s) => f.debug_tuple("Scalar").field(s).finish(),
				Self::Array(items) => f.debug_tuple("Array").field(items).finish(),
			};
		}
		let mut rows = Rows::new(row(slice::from_ref(self), 0));
		let mut open = 0;
		while let Some((depth, index, item)) = rows.next() {
			for _ in depth..open {
				f.write_str("])")?;
			}
			open = depth;
			if index != 0 {
				f.write_str(", ")?;
			}
			match item {
				Self::Scalar(s) => write!(f, "Scalar({s:?})")?,
				Self::Array(items) => {
					f.write_str("Array([")?;
					open = depth.saturating_add(1);
					rows.descend(row(items, open));
				}
			}
		}
		for _ in 0..open {
			f.write_str("])")?;
		}
		Ok(())
	}
}

// Only axes with remaining siblings need to be resumed. Each such axis
// at least doubles the element count of a rectangular array, so all VM
// values fit inline. A caller can also construct ragged input by hand.
struct Rows<I> {
	current: I,
	parents: [Option<I>; 64],
	len: usize,
	ragged: Vec<I>,
}

impl<I: ExactSizeIterator> Rows<I> {
	const fn new(current: I) -> Self {
		Self {
			current,
			parents: [const { None }; 64],
			len: 0,
			ragged: Vec::new(),
		}
	}

	fn descend(&mut self, row: I) {
		let siblings = mem::replace(&mut self.current, row);
		if siblings.len() == 0 {
			return;
		}
		if let Some(slot) = self.parents.get_mut(self.len) {
			*slot = Some(siblings);
			self.len = self.len.saturating_add(1);
		} else {
			self.ragged.push(siblings);
		}
	}

	fn next(&mut self) -> Option<I::Item> {
		if let Some(item) = self.current.next() {
			return Some(item);
		}
		self.current = if let Some(row) = self.ragged.pop() {
			row
		} else {
			self.len = self.len.checked_sub(1)?;
			self.parents.get_mut(self.len)?.take()?
		};
		self.current.next()
	}
}

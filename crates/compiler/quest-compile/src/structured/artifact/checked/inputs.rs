//! A fixed-rank array can have more dimensions than the JSON parser's
//! recursion bound. Store one flat postorder entry per value or array.
//! An external length can only consume children already present.
use crate::structured::{InputBinding, InputSpecialization};
use quest_language::{classical::ScalarValue, ssa, vm::ClassicalValue};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
	input: ssa::SnapshotId,
	output: ssa::SnapshotId,
	bindings: Vec<Binding>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
	name: String,
	ty: ssa::Type,
	value: Vec<Cell>,
}
#[derive(Serialize, Deserialize)]
enum Cell {
	Scalar(ScalarValue),
	Array(usize),
}

fn cells(root: &ClassicalValue) -> Vec<Cell> {
	let mut pending = vec![(root, false)];
	let mut result = Vec::new();
	while let Some((node, visited)) = pending.pop() {
		match node {
			ClassicalValue::Scalar(value) => result.push(Cell::Scalar(*value)),
			ClassicalValue::Array(children) if visited => result.push(Cell::Array(children.len())),
			ClassicalValue::Array(children) => {
				pending.push((node, true));
				pending.extend(children.iter().rev().map(|item| (item, false)));
			}
		}
	}
	result
}

pub(super) fn serialize<S: Serializer>(
	values: &[InputSpecialization],
	serializer: S,
) -> Result<S::Ok, S::Error> {
	serializer.collect_seq(values.iter().map(|record| {
		Record {
			input: record.input,
			output: record.output,
			bindings: record
				.bindings
				.iter()
				.map(|item| Binding {
					name: item.name.clone(),
					ty: item.ty.clone(),
					value: cells(&item.value),
				})
				.collect(),
		}
	}))
}

impl Binding {
	fn restore(self) -> Option<InputBinding> {
		let mut stack: Vec<(usize, ClassicalValue)> = Vec::new();
		for cell in self.value {
			match cell {
				Cell::Scalar(value) => stack.push((0, ClassicalValue::Scalar(value))),
				Cell::Array(count) => {
					let start = stack.len().checked_sub(count)?;
					// The language accepts at most 256 dimensions. Cap
					// nesting before constructing even an invalid value.
					let depth = stack
						.get(start..)?
						.iter()
						.map(|item| item.0)
						.max()?
						.checked_add(1)?;
					if depth > 256 {
						return None;
					}
					let children = stack.drain(start..).map(|item| item.1).collect();
					stack.push((depth, ClassicalValue::Array(children)));
				}
			}
		}
		let (_, value) = stack.pop()?;
		if !stack.is_empty() {
			return None;
		}
		Some(InputBinding {
			name: self.name,
			ty: self.ty,
			value,
		})
	}
}

pub(super) fn deserialize<'de, D: Deserializer<'de>>(
	deserializer: D,
) -> Result<Vec<InputSpecialization>, D::Error> {
	Vec::<Record>::deserialize(deserializer)?
		.into_iter()
		.map(|record| {
			let bindings = record
				.bindings
				.into_iter()
				.map(Binding::restore)
				.collect::<Option<Vec<_>>>()
				.ok_or_else(|| D::Error::custom("invalid specialized input"))?;
			Ok(InputSpecialization {
				input: record.input,
				output: record.output,
				bindings,
			})
		})
		.collect()
}

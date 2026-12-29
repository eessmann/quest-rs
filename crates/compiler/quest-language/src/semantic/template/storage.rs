//! Original caller and its current execution in one bounded stream.
#[cfg(test)]
mod tests;
use super::{Arc, CompileLimits, Invocation, ScalarSlots, SemanticError as Error, sum};
use crate::{
	MatrixPolicy,
	quantum::RetainedStorage,
	semantic::stored::{FileOrdinals, FilePool, Form, read_syntax, write_syntax},
	ssa::{
		VerifiedRoutineProgram,
		storage::{Budget, Reader, Writer},
	},
};
type Result<T> = std::result::Result<T, Error>;

/// Only a completely admitted pair may cross into the compiler.
#[expect(
	clippy::redundant_pub_crate,
	reason = "keep the stored authority crate-private even if the enclosing module is exported"
)]
pub(crate) struct Restored {
	original: Arc<Invocation>,
	execution: VerifiedRoutineProgram,
	remaining: CompileLimits,
}

impl Restored {
	pub(crate) fn into_parts(self) -> (Arc<Invocation>, VerifiedRoutineProgram, CompileLimits) {
		(self.original, self.execution, self.remaining)
	}
}

/// The compiler has reserved the live publication, including both tables.
#[expect(
	clippy::redundant_pub_crate,
	reason = "keep the stored authority crate-private even if the enclosing module is exported"
)]
pub(crate) fn encode(
	original: &Invocation,
	execution: &VerifiedRoutineProgram,
	limits: CompileLimits,
) -> Result<(Vec<u8>, CompileLimits)> {
	let mut writer = Writer::buffer(limits, 0)?;
	let mut files = FileOrdinals::default();
	files.write(&mut writer, &original.files)?;
	match original.scalars {
		ScalarSlots::Structured(len) => {
			writer.tag(1)?;
			writer.index(len)?;
		}
		ScalarSlots::Template(_) => writer.tag(0)?,
	}
	write_syntax(&mut writer, original.syntax())?;
	writer.editions(original.verified(), execution)?;
	original.linked.write_origins(&mut writer, &mut files)?;
	let nodes = writer.budget.0.nodes;
	let bytes = writer.finish();
	let mut left = Budget(CompileLimits { nodes, ..limits });
	left.reserve(bytes.capacity())?;
	Ok((bytes, left.0))
}

#[expect(
	clippy::redundant_pub_crate,
	reason = "keep the stored authority crate-private even if the enclosing module is exported"
)]
pub(crate) fn load(
	bytes: &[u8],
	limits: CompileLimits,
	matrices: MatrixPolicy,
	work: usize,
) -> Result<Restored> {
	let mut reader = Reader::with_matrices(bytes, limits, matrices, work)?;
	let mut pool = FilePool::default();
	let files = pool.read(&mut reader)?;
	let width = reader.optional(Reader::index)?;
	let form = if width.is_some() {
		Form::Structured
	} else {
		Form::Template
	};
	let (syntax, charge) = read_syntax(&mut reader, &files, form)?;
	let candidate = reader.editions()?;
	let pending = crate::routine::link::storage::Pending::read(&mut reader, &mut pool, |i| {
		candidate.original_row(i)
	})?;
	let live = sum([pool.charge(), pending.charge()?])?;
	drop(pool);
	let mut budget = Budget(reader.finish()?);
	let storage = budget.0.storage_bytes;
	budget.reserve(sum([live, charge])?)?;
	let (verified, execution) = candidate.verify(&mut budget)?;
	let linked = pending
		.bind(verified, &mut budget)?
		.with_files(files.clone());
	let reserved = crate::semantic::declarations::source_ids(&syntax, files.reserved());
	linked.check_sources(&files, reserved, &execution, &mut budget)?;
	budget.release(charge);
	let source =
		crate::semantic::declarations::stored::check(&syntax, &linked, width, &mut budget)?;
	let original = Arc::new(Invocation {
		syntax_bytes: source.syntax_bytes,
		syntax: Arc::new(syntax),
		scalars: source.scalars,
		walk: linked.storage_walk(),
		linked,
		files,
	});

	let (visits, scratch) = original.storage_walk();
	let (other, extra) = if original.verified().snapshot() == execution.snapshot() {
		(0, 0)
	} else {
		RetainedStorage::execution_walk(&execution)
	};
	// Both verified owners, all evidence and caller storage stay live while
	// the shared identity walk measures their exact retained allocations.
	let temporary = sum([scratch, extra])?;
	budget.check(temporary)?;
	let work = sum([visits, other])?;
	let mut retained = RetainedStorage::for_publication();
	// The retained walk accounts for its own owners internally. The
	// external reservation above already covers the simultaneous scratch.
	let remaining = CompileLimits {
		storage_bytes: storage,
		..budget.0
	};
	budget.work(work)?;
	let total = sum([
		original.retained_bytes_with(&mut retained, remaining)?,
		retained
			.execution(&execution)
			.map_err(|_| Error::budget("execution storage"))?,
	])?;
	drop(retained);
	budget.0.storage_bytes = storage;
	budget.reserve(total)?;
	budget.check(temporary)?;
	Ok(Restored {
		original,
		execution,
		remaining: budget.0,
	})
}

impl Invocation {
	/// Save a verified execution with this original caller. The compiler
	/// reserves both live editions before handing over the remaining limits.
	/// The returned balance includes the retained output capacity.
	///
	/// # Errors
	/// Refuses a different capture bank, an incompatible interface, incorrect
	/// input bindings or an exhausted allowance. No edit proves equivalence.
	pub fn save_program<'a>(
		&self,
		execution: &VerifiedRoutineProgram,
		bindings: impl IntoIterator<
			Item = (
				&'a str,
				&'a crate::ssa::Type,
				&'a [crate::classical::ScalarValue],
			),
		>,
		limits: CompileLimits,
	) -> std::result::Result<(Vec<u8>, CompileLimits), Error> {
		let mut limits = self.check_bindings(execution, bindings, limits)?;
		// The compiler has already reserved both owners. Admission counts
		// the owner under inspection, while its extra scratch must still fit.
		let edited = (execution.snapshot() != self.verified().snapshot()).then_some(execution);
		for owner in std::iter::once(self.verified()).chain(edited) {
			limits.nodes = owner.remaining_after_admission(CompileLimits {
				storage_bytes: limits.storage_bytes.saturating_add(owner.retained_bytes()),
				..limits
			})?;
		}
		encode(self, execution, limits)
	}

	/// Restore both checked editions together. The balance accounts for
	/// input bytes, retained owners and work spent verifying the program.
	///
	/// # Errors
	/// Refuses malformed records, incompatible bindings and exhausted limits.
	pub fn load_program<'a>(
		bytes: &[u8],
		bindings: impl IntoIterator<
			Item = (
				&'a str,
				&'a crate::ssa::Type,
				&'a [crate::classical::ScalarValue],
			),
		>,
		limits: CompileLimits,
		matrices: MatrixPolicy,
	) -> std::result::Result<(Arc<Self>, VerifiedRoutineProgram, CompileLimits), Error> {
		let (original, execution, left) =
			load(bytes, limits, matrices, Reader::product_work(limits))?.into_parts();
		let left = original.check_bindings(&execution, bindings, left)?;
		Ok((original, execution, left))
	}

	fn check_bindings<'a>(
		&self,
		execution: &VerifiedRoutineProgram,
		bindings: impl IntoIterator<
			Item = (
				&'a str,
				&'a crate::ssa::Type,
				&'a [crate::classical::ScalarValue],
			),
		>,
		limits: CompileLimits,
	) -> Result<CompileLimits> {
		use crate::ssa::{Interface, RoutineProgram, Type};
		fn inputs(table: &RoutineProgram) -> impl Iterator<Item = (&str, &Type)> {
			table
				.slots
				.iter()
				.filter(|slot| slot.region == table.entry && slot.interface == Interface::Input)
				.map(|slot| (slot.name.as_str(), &slot.ty))
		}
		let mut scratch = Budget(limits);
		let mut fixed = std::collections::BTreeMap::new();
		for (name, ty, values) in bindings {
			scratch.work(1)?;
			scratch.work(values.len())?;
			let (element, count) = match ty {
				Type::Scalar(leaf) => (*leaf, 1),
				Type::Array {
					element,
					dimensions,
				} if !dimensions.is_empty() => {
					scratch.work(dimensions.len())?;
					// Count only. Never allocate from an untrusted shape.
					let count = dimensions
						.iter()
						.try_fold(1usize, |n, &length| n.checked_mul(length))
						.filter(|&n| n != 0)
						.ok_or_else(|| Error::invalid("invalid input shape"))?;
					(*element, count)
				}
				_ => return Err(Error::invalid("invalid specialized input type")),
			};
			scratch.tree_entry::<&str, &Type>(fixed.len())?;
			if count != values.len()
				|| values.iter().any(|v| v.ty() != element)
				|| fixed.insert(name, ty).is_some()
			{
				return Err(Error::invalid("invalid input binding"));
			}
		}
		let before = self.verified().program();
		let after = execution.program();
		scratch.work(sum([before.slots.len(), after.slots.len()])?)?;
		let mut remaining = inputs(after);
		for (name, ty) in inputs(before) {
			if let Some(bound) = fixed.remove(name) {
				if bound != ty {
					return Err(Error::invalid("specialized input type"));
				}
			} else if remaining.next() != Some((name, ty)) {
				return Err(Error::invalid("missing input binding"));
			}
		}
		if remaining.next().is_some() || !fixed.is_empty() {
			return Err(Error::invalid("unmatched input binding"));
		}
		Ok(CompileLimits {
			nodes: scratch.0.nodes,
			..limits
		})
	}

	/// Historical data for independent compiler checks, including deleted
	/// replacements. No proof or executable handle is returned.
	pub fn finite_certificates(
		&self,
	) -> impl Iterator<
		Item = (
			crate::ssa::RoutineId,
			&[Arc<crate::quantum::evidence::CompilationEvidence>],
		),
	> {
		self.linked.finite_certificates()
	}
}

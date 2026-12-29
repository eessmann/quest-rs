//! Restore candidates by value. Only independent verification binds this bank
//! to a particular table and can grant a new execution snapshot.
use super::{
	Error, Reader, Result, Writer,
	io::{Output, bytes},
};
use crate::{
	classical::ScalarValue,
	semantic::retained::sum,
	ssa::{Captures, VerifiedRoutineProgram},
};
use std::{collections::BTreeMap, sync::Arc};

// A portable edit can share the complete source bank. Scope these lookup
// keys to the writer, which holds all three source allocations borrowed.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Key {
	scalars: *const ScalarValue,
	exact: *const BTreeMap<usize, crate::Angle>,
	quantum: *const BTreeMap<usize, crate::QuantumPayload>,
}

impl<'p, W: Output> Writer<'p, W> {
	pub fn captures(&mut self, program: &'p VerifiedRoutineProgram) -> Result<()> {
		self.budget.work(1)?;
		let bank = program.captures();
		// Persistence shares a bank as a unit. Admission accounts for
		// all three allocations independently, even between fresh banks.
		if !self.comparing() {
			let key = Key {
				scalars: bank.scalars.as_ptr(),
				exact: Arc::as_ptr(&bank.exact),
				quantum: Arc::as_ptr(&bank.quantum),
			};
			if let Some(&ordinal) = self.banks.get(&key) {
				return self.index(ordinal);
			}
			let ordinal = self.banks.len();
			self.budget.tree_entry::<Key, usize>(ordinal)?;
			self.banks.insert(key, ordinal);
			self.index(ordinal)?;
		}
		if self.first_allocation(bank.scalars.as_ref())? {
			self.count(bank.scalars.len())?;
			for &value in bank.scalars.iter() {
				self.scalar(value)?;
			}
		}
		if self.first_allocation(bank.exact.as_ref())? {
			self.count(bank.exact.len())?;
			for (&index, value) in bank.exact.iter() {
				self.index(index)?;
				self.closed(value)?;
			}
		}
		if self.first_allocation(bank.quantum.as_ref())? {
			self.count(bank.quantum.len())?;
			for (&index, value) in bank.quantum.iter() {
				self.index(index)?;
				self.payload(value)?;
			}
		}
		Ok(())
	}
}

impl Reader<'_> {
	pub fn captures(&mut self) -> Result<Captures> {
		self.budget.work(1)?;
		let ordinal = self.index()?;
		if ordinal != self.banks.len() {
			return self
				.banks
				.get(ordinal)
				.cloned()
				.ok_or_else(|| Error::invalid("unknown capture bank"));
		}
		self.budget.grow(&mut self.banks, 1)?;
		let count = self.count(9)?;
		let scratch = bytes::<ScalarValue>(count)?;
		self.budget
			.reserve(sum([size_of::<[usize; 2]>(), scratch, scratch])?)?;
		let mut values = Vec::new();
		values
			.try_reserve_exact(count)
			.map_err(|_| Error::budget("stored scalars"))?;
		for _ in 0..count {
			values.push(self.scalar()?);
		}
		let scalars = values.into();
		self.budget.release(scratch);
		let exact = self.map(Self::closed)?;
		let quantum = self.map(Self::payload)?;
		let bank = Captures {
			scalars,
			exact,
			quantum,
		};
		self.banks.push(bank.clone());
		Ok(bank)
	}

	fn map<T>(&mut self, read: fn(&mut Self) -> Result<T>) -> Result<Arc<BTreeMap<usize, T>>> {
		let count = self.count(9)?;
		self.budget.reserve(sum([
			size_of::<[usize; 2]>(),
			size_of::<BTreeMap<usize, T>>(),
		])?)?;
		let mut entries = BTreeMap::new();
		for _ in 0..count {
			let index = self.index()?;
			if entries
				.last_key_value()
				.is_some_and(|(&previous, _)| index <= previous)
			{
				return Err(Error::invalid("duplicate or unordered capture key"));
			}
			self.budget.tree_entry::<usize, T>(entries.len())?;
			entries.insert(index, read(self)?);
		}
		Ok(Arc::new(entries))
	}
}

//! The job retains each native owner independently of the driver's handle.
//! Each link is an exact-capacity, one-entry buffer. Provisional allocation
//! never grows the live list. Pop the newest owners iteratively at shutdown.

use crate::{
	Error, Result,
	collective::Sequence,
	environment::{Reservation, RuntimeResources},
	values::matrix_buffer,
};
use std::cell::{RefCell, RefMut};

pub(super) struct Owners<'job, T> {
	head: RefCell<Vec<Entry<'job, T>>>,
}

struct Entry<'job, T> {
	sequence: Sequence,
	value: T,
	older: Vec<Self>,
	_storage: Reservation<'job>,
}

pub(super) struct Slot<'a, 'job, T> {
	owners: &'a Owners<'job, T>,
	buffer: Vec<Entry<'job, T>>,
	storage: Reservation<'job>,
}

fn link_mut<'a, 'job, T>(
	mut link: &'a mut Vec<Entry<'job, T>>,
	sequence: Sequence,
) -> Option<&'a mut Vec<Entry<'job, T>>> {
	while link.first()?.sequence != sequence {
		link = &mut link.first_mut()?.older;
	}
	Some(link)
}

impl<'job, T> Owners<'job, T> {
	pub(super) const fn new() -> Self {
		Self {
			head: RefCell::new(Vec::new()),
		}
	}

	pub(super) fn reserve(&self, resources: &'job RuntimeResources) -> Result<Slot<'_, 'job, T>> {
		let storage = resources.reserve(size_of::<Entry<'job, T>>())?;
		Ok(Slot {
			owners: self,
			buffer: matrix_buffer(1)?,
			storage,
		})
	}

	pub(super) fn newest(&self) -> Option<Sequence> {
		self.head.borrow().first().map(|entry| entry.sequence)
	}

	pub(super) fn borrow_mut(&self, sequence: Sequence) -> Result<RefMut<'_, T>> {
		RefMut::filter_map(self.head.borrow_mut(), |head| {
			Some(&mut link_mut(head, sequence)?.first_mut()?.value)
		})
		.map_err(|_| Error::Value("unknown job resource"))
	}

	pub(super) fn remove(&self, sequence: Sequence) -> Result<()> {
		let mut head = self.head.borrow_mut();
		let link = link_mut(&mut head, sequence).ok_or(Error::Value("unknown job resource"))?;
		let entry = link.pop().ok_or(Error::Value("missing job resource"))?;
		*link = entry.older;
		Ok(())
	}
}

impl<'job, T> AsRef<Reservation<'job>> for Slot<'_, 'job, T> {
	fn as_ref(&self) -> &Reservation<'job> {
		&self.storage
	}
}

impl<T> Slot<'_, '_, T> {
	/// Publish only from the creation step's native effect. The buffer was
	/// allocated and charged before commitment.
	pub(super) fn publish(mut self, sequence: Sequence, value: T) {
		let mut head = self.owners.head.borrow_mut();
		self.buffer.push(Entry {
			sequence,
			value,
			older: std::mem::take(&mut *head),
			_storage: self.storage,
		});
		*head = self.buffer;
	}
}

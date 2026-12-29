//! Shared byte and work admission for the structural stream. Words are
//! little-endian u64s on every host. Lengths count elements, never offsets.
use super::{Error, Result};
use crate::{diagnostic::ResourceKind, semantic::CompileLimits};

pub struct Budget(pub CompileLimits);

pub fn bytes<T>(count: usize) -> Result<usize> {
	count
		.checked_mul(size_of::<T>())
		.ok_or_else(|| Error::budget("stored table size overflow"))
}

impl Budget {
	// A root and at most one additional node per five entries. Allow
	// eleven key-value pairs, twelve edges and the node header.
	pub fn tree_entry<K, V>(&mut self, current: usize) -> Result<()> {
		if current.is_multiple_of(5) {
			self.reserve(crate::semantic::retained::sum([
				bytes::<(K, V)>(11)?,
				bytes::<usize>(16)?,
			])?)?;
		}
		Ok(())
	}

	pub fn work(&mut self, count: usize) -> Result<()> {
		let left = &mut self.0.nodes;
		*left = left.checked_sub(count).ok_or_else(|| {
			Error::limit(
				ResourceKind::CompileNodes,
				count,
				*left,
				"stored program work",
			)
		})?;
		Ok(())
	}
	pub fn check(&self, bytes: usize) -> Result<()> {
		let left = self.0.storage_bytes;
		if bytes > left {
			return Err(Error::limit(
				ResourceKind::StorageBytes,
				bytes,
				left,
				"stored program memory",
			));
		}
		Ok(())
	}
	pub fn reserve(&mut self, bytes: usize) -> Result<()> {
		self.check(bytes)?;
		self.0.storage_bytes = self.0.storage_bytes.saturating_sub(bytes);
		Ok(())
	}
	pub const fn release(&mut self, bytes: usize) {
		self.0.storage_bytes = self.0.storage_bytes.saturating_add(bytes);
	}
	// Keep the old allocation live while reserving its replacement.
	pub fn grow<T>(&mut self, table: &mut Vec<T>, additional: usize) -> Result<()> {
		let end = table
			.len()
			.checked_add(additional)
			.ok_or_else(|| Error::budget("stored table length"))?;
		let old = table.capacity();
		if end > old {
			let next = old.saturating_mul(2).max(end).max(4);
			self.reserve(bytes::<T>(next)?)?;
			table
				.try_reserve_exact(next.saturating_sub(table.len()))
				.map_err(|_| Error::budget("stored table allocation"))?;
			self.release(bytes::<T>(old)?);
		}
		Ok(())
	}
}

pub trait Output {
	fn append(&mut self, data: &[u8], budget: &mut Budget) -> Result<()>;
}
impl Output for Vec<u8> {
	fn append(&mut self, data: &[u8], budget: &mut Budget) -> Result<()> {
		budget.grow(self, data.len())?;
		self.extend_from_slice(data);
		Ok(())
	}
}

// A borrowed sink, such as a common-input digest, owns its own resources.
// Use Writer::buffer for output retained under this storage allowance.
impl<W: std::io::Write + ?Sized> Output for &mut W {
	fn append(&mut self, data: &[u8], _: &mut Budget) -> Result<()> {
		self.write_all(data)
			.map_err(|_| Error::invalid("stored program write failed"))
	}
}
pub struct Writer<'p, W> {
	pub(super) formal_scope: usize,
	pub(super) banks: std::collections::BTreeMap<super::captures::Key, usize>,
	pub(super) payloads: super::payloads::Ordinals,
	pub(super) ordinals: std::collections::BTreeMap<super::angle::Key<'p>, usize>,
	pub budget: Budget,
	sink: W,
}
impl Writer<'_, Vec<u8>> {
	pub fn buffer(limits: CompileLimits, live: usize) -> Result<Self> {
		Self::new(Vec::new(), limits, live)
	}
}
impl<'a, W: std::io::Write + ?Sized> Writer<'_, &'a mut W> {
	pub fn stream(sink: &'a mut W, limits: CompileLimits, live: usize) -> Result<Self> {
		Self::new(sink, limits, live)
	}
}
impl<W: Output> Writer<'_, W> {
	fn new(sink: W, limits: CompileLimits, live: usize) -> Result<Self> {
		let mut budget = Budget(limits);
		budget.reserve(live)?;
		Ok(Self {
			formal_scope: 0,
			budget,
			sink,
			ordinals: std::collections::BTreeMap::new(),
			banks: std::collections::BTreeMap::new(),
			payloads: super::payloads::Ordinals::default(),
		})
	}
	pub fn finish(self) -> W {
		self.sink
	}
	pub fn bytes(&mut self, data: &[u8]) -> Result<()> {
		self.sink.append(data, &mut self.budget)
	}
	pub fn tag(&mut self, value: u8) -> Result<()> {
		self.bytes(&[value])
	}
	pub fn word(&mut self, value: u64) -> Result<()> {
		self.bytes(&value.to_le_bytes())
	}
	pub fn count(&mut self, count: usize) -> Result<()> {
		self.budget.work(count)?;
		self.index(count)
	}
	pub fn index(&mut self, index: usize) -> Result<()> {
		self.word(u64::try_from(index).map_err(|_| Error::budget("stored index"))?)
	}
}

pub struct Reader<'a> {
	verification_bytes: usize,
	pub(super) banks: Vec<crate::ssa::Captures>,
	pub(super) payloads: super::payloads::Pool,
	pub(super) nodes: Vec<super::angle::Node>,
	pub budget: Budget,
	input: &'a [u8],
}
impl<'a> Reader<'a> {
	pub const fn product_work(limits: CompileLimits) -> usize {
		// As in routine verification, one product needs an input and
		// its padded Gram buffer, and each use costs at least one node.
		(limits.storage_bytes / 32)
			.isqrt()
			.saturating_pow(3)
			.saturating_mul(16)
			.saturating_mul(limits.nodes)
	}
	pub fn new(input: &'a [u8], limits: CompileLimits) -> Result<Self> {
		let work = Self::product_work(limits);
		Self::with_matrices(
			input,
			limits,
			crate::MatrixPolicy {
				max_bytes: limits.storage_bytes,
			},
			work,
		)
	}
	pub fn with_matrices(
		input: &'a [u8],
		limits: CompileLimits,
		matrices: crate::MatrixPolicy,
		work: usize,
	) -> Result<Self> {
		let mut budget = Budget(limits);
		budget.reserve(input.len())?;
		Ok(Self {
			verification_bytes: budget.0.storage_bytes,
			budget,
			input,
			nodes: Vec::new(),
			banks: Vec::new(),
			payloads: super::payloads::Pool::new(matrices, work),
		})
	}
	pub fn bytes(&mut self, len: usize) -> Result<&'a [u8]> {
		let (part, tail) = self
			.input
			.split_at_checked(len)
			.ok_or_else(|| Error::invalid("truncated record"))?;
		self.input = tail;
		Ok(part)
	}
	pub fn tag(&mut self) -> Result<u8> {
		self.bytes(1)?
			.first()
			.copied()
			.ok_or_else(|| Error::invalid("missing record tag"))
	}
	pub fn word(&mut self) -> Result<u64> {
		Ok(u64::from_le_bytes(
			self.bytes(8)?
				.try_into()
				.map_err(|_| Error::invalid("truncated word"))?,
		))
	}
	// Reject a truncated length prefix before reserving a result table.
	pub(super) fn require(&self, bytes: usize) -> Result<()> {
		if bytes > self.input.len() {
			return Err(Error::invalid("truncated stored table"));
		}
		Ok(())
	}
	pub fn count(&mut self, item_minimum: usize) -> Result<usize> {
		let count = self.index()?;
		self.budget.work(count)?;
		self.require(
			count
				.checked_mul(item_minimum)
				.ok_or_else(|| Error::budget("stored table length"))?,
		)?;
		Ok(count)
	}
	pub fn index(&mut self) -> Result<usize> {
		usize::try_from(self.word()?).map_err(|_| Error::budget("stored index"))
	}
	// Release the decode tables and scratch. Verification takes ownership of
	// the candidate and accounts for its live storage itself. Keep the input
	// bytes and cumulative decoding work charged across that boundary.
	pub fn finish(self) -> Result<CompileLimits> {
		if !self.input.is_empty() {
			return Err(Error::invalid("trailing program data"));
		}
		Ok(CompileLimits {
			storage_bytes: self.verification_bytes,
			..self.budget.0
		})
	}
}

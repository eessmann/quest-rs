//! Local backward references preserve sharing without equating independent files.
use super::{Arc, Error, Files, Output, Reader, Result, sum};
use crate::{SourceId, SourceMap, SourceSnapshot, SourceSpan, semantic::template::MacroLocation};
use std::collections::BTreeMap;

// Keeping the Arc pins the key even across disjoint portions of an artifact.
#[derive(Default)]
pub struct FileOrdinals(BTreeMap<usize, (usize, Arc<Files>)>);

impl FileOrdinals {
	pub fn write(&mut self, w: &mut Output<'_>, files: &Arc<Files>) -> Result<()> {
		let key = Arc::as_ptr(files).addr();
		w.budget.work(1)?;
		if let Some((ordinal, _)) = self.0.get(&key) {
			w.tag(0)?;
			return w.index(*ordinal);
		}
		let ordinal = self.0.len();
		w.budget.tree_entry::<usize, (usize, Arc<Files>)>(ordinal)?;
		self.0.insert(key, (ordinal, Arc::clone(files)));
		w.tag(1)?;
		w.count(files.sources().iter().count())?;
		for source in files.sources().iter() {
			w.word(source.id().value())?;
			w.string(source.name())?;
			w.string(source.text())?;
		}
		w.list(files.locations(), |w, loc| {
			w.span(Some(loc.span))?;
			w.string(&loc.file)?;
			w.index(loc.line)?;
			w.index(loc.column)
		})
	}
}

#[derive(Default)]
pub struct FilePool {
	files: Vec<Arc<Files>>,
	charge: usize,
}

impl FilePool {
	/// Storage to keep charged across `Reader::finish`, including linkage overhead.
	pub const fn charge(&self) -> usize {
		self.charge
	}

	/// While reading, the temporary index lives alongside the retained files.
	pub fn live_bytes(&self) -> Result<usize> {
		sum([
			self.charge,
			crate::ssa::storage::bytes::<Arc<Files>>(self.files.capacity())?,
		])
	}

	pub fn read(&mut self, r: &mut Reader<'_>) -> Result<Arc<Files>> {
		r.budget.work(1)?;
		match r.tag()? {
			0 => {
				return self
					.files
					.get(r.index()?)
					.cloned()
					.ok_or_else(|| Error::invalid("unknown source reference"));
			}
			1 => {}
			_ => return Err(Error::invalid("invalid source tag")),
		}
		r.budget.grow(&mut self.files, 1)?;
		let before = r.budget.0.storage_bytes;
		let mut sources = SourceMap::default();
		for _ in 0..r.count(24)? {
			let id = SourceId::new(r.word()?);
			let name = r.string()?;
			let text = r.string()?;
			// Allow both copies during String to Arc conversion and a full
			// map node with Arc headers, as in Files::new.
			let copies = sum([name.capacity(), text.capacity()])?;
			r.budget.reserve(sum([1024, copies])?)?;
			sources
				.insert(SourceSnapshot::new(id, name, text))
				.map_err(|_| Error::invalid("duplicate source identity"))?;
			r.budget.release(copies);
		}
		let locations = r.list(49, |r| {
			let span =
				span(r, &sources)?.ok_or_else(|| Error::invalid("missing Rust source span"))?;
			Ok(MacroLocation {
				span,
				file: r.string()?,
				line: r.index()?,
				column: r.index()?,
			})
		})?;
		// Exchange construction charges for Files' own retained charge.
		// Files::new admits its index and the shared owner before allocating.
		let (files, remaining) = Files::new(
			sources,
			locations,
			crate::semantic::CompileLimits {
				storage_bytes: before,
				..r.budget.0
			},
		)?;
		self.charge = sum([self.charge, before.saturating_sub(remaining.storage_bytes)])?;
		r.budget.0 = remaining;
		self.files.push(Arc::clone(&files));
		Ok(files)
	}
}

pub(super) fn span(r: &mut Reader<'_>, sources: &SourceMap) -> Result<Option<SourceSpan>> {
	let span = r.span()?;
	if let Some(location) = span
		&& let Some(source) = sources.get(location.source())
	{
		source
			.slice(location)
			.map_err(|_| Error::invalid("source span outside text or UTF-8 boundary"))?;
	}
	Ok(span)
}

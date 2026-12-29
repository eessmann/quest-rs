//! Boundary checks feed independently valid caller inputs and introduce one
//! error at a time. No accepted input grants publication by itself.
use super::{NoEffects, template};
use crate::{
	SourceId, SourceMap, SourceSnapshot, SourceSpan,
	classical::{ScalarValue, Width},
	semantic::{
		CompileLimits, ErrorKind, SemanticError,
		stored::{FileOrdinals, FilePool, encode, load},
		template::{Files, MacroLocation},
	},
	ssa::{
		Captures,
		storage::{Reader, Writer},
	},
	vm::{ClassicalValue, InterpreterLimits, RunInputs, direct},
};
use googletest::prelude::*;
use std::sync::Arc;

pub(in crate::semantic) fn minimum<T>(
	high: usize,
	mut attempt: impl FnMut(usize) -> std::result::Result<T, SemanticError>,
) -> Result<usize> {
	attempt(high)?;
	let (mut low, mut high) = (0, high);
	while low < high {
		let mid = low.midpoint(high);
		match attempt(mid) {
			Ok(_) => high = mid,
			Err(e) if e.kind == ErrorKind::Resource => low = mid.checked_add(1).or_fail()?,
			Err(e) => return Err(e.into()),
		}
	}
	attempt(high)?;
	let error = attempt(high.checked_sub(1).or_fail()?).err().or_fail()?;
	verify_eq!(error.kind, ErrorKind::Resource)?;
	Ok(high)
}

fn parameters(value: u16, depth: usize, fault: usize) -> Result<()> {
	let text = format!("output int answer = {}{value};", "+ ".repeat(depth));
	let (source, files) = template(&text)?;
	let max = CompileLimits::default();
	let encode_at = |limits| encode(&source, &files, limits);
	let bytes = encode_at(max)?;
	let load_at = |limits| load(&bytes, limits);
	let storage = minimum(max.storage_bytes, |storage_bytes| {
		encode_at(CompileLimits {
			storage_bytes,
			..max
		})
	})?;
	verify_gt!(storage, files.retained_bytes().saturating_add(bytes.len()))?;
	let work = minimum(max.nodes, |nodes| encode_at(CompileLimits { nodes, ..max }))?;
	verify_eq!(
		encode_at(CompileLimits {
			storage_bytes: storage,
			nodes: work,
			..max
		})?,
		bytes
	)?;
	let storage = minimum(max.storage_bytes, |storage_bytes| {
		load_at(CompileLimits {
			storage_bytes,
			..max
		})
	})?;
	verify_gt!(storage, files.retained_bytes().saturating_add(bytes.len()))?;
	let work = minimum(max.nodes, |nodes| load_at(CompileLimits { nodes, ..max }))?;
	load_at(CompileLimits {
		storage_bytes: storage,
		nodes: work,
		..max
	})?;
	// Loading has no executable publication. Promotion during actual
	// binding needs its own additional work and peak allowance.
	let invoke_at = |limits| {
		let (loaded, files) = load_at(limits)?;
		loaded.invoke(&Captures::default(), &[], &files)
	};
	let storage = minimum(max.storage_bytes, |storage_bytes| {
		invoke_at(CompileLimits {
			storage_bytes,
			..max
		})
	})?;
	let work = minimum(max.nodes, |nodes| invoke_at(CompileLimits { nodes, ..max }))?;
	let linked = invoke_at(CompileLimits {
		storage_bytes: storage,
		nodes: work,
		..max
	})?;
	let cut = fault.checked_rem(bytes.len()).or_fail()?;
	verify_true!(load(bytes.get(..cut).or_fail()?, max).is_err())?;
	let mut extra = bytes;
	extra.push(0);
	verify_eq!(
		load(&extra, max).err().or_fail()?.kind,
		ErrorKind::InvalidIr
	)?;
	let out = direct::run(
		linked.verified().runnable().or_fail()?,
		&mut NoEffects,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	let expected = ScalarValue::signed(Width::new(64)?, i128::from(value))?;
	verify_eq!(
		out.outputs.get("answer"),
		Some(&ClassicalValue::Scalar(expected))
	)
}

#[gtest]
fn generated_callers_respect_exact_work_and_storage_limits_before_publication() -> Result<()> {
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 16,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(
		&(any::<u16>(), 0usize..15, any::<usize>()),
		|(value, depth, fault)| {
			parameters(value, depth, fault).map_err(|e| TestCaseError::fail(e.to_string()))
		},
	)?;
	Ok(())
}

fn files(text: &str) -> Result<Arc<Files>> {
	let mut map = SourceMap::default();
	map.insert(SourceSnapshot::new(SourceId::new(u64::MAX), "δ", text))?;
	Ok(Files::new(map, vec![], CompileLimits::default())?.0)
}

fn write_pair(first: &Arc<Files>, second: &Arc<Files>) -> Result<Vec<u8>> {
	let mut ordinals = FileOrdinals::default();
	let mut writer = Writer::buffer(CompileLimits::default(), 0)?;
	ordinals.write(&mut writer, first)?;
	ordinals.write(&mut writer, second)?;
	Ok(writer.finish())
}

fn read_pair(
	bytes: &[u8],
	storage_bytes: usize,
) -> std::result::Result<(Arc<Files>, Arc<Files>), SemanticError> {
	let mut reader = Reader::new(
		bytes,
		CompileLimits {
			storage_bytes,
			..CompileLimits::default()
		},
	)?;
	let mut pool = FilePool::default();
	let pair = (pool.read(&mut reader)?, pool.read(&mut reader)?);
	reader.finish()?;
	Ok(pair)
}

#[gtest]
fn shared_and_distinct_file_owners_retain_their_identity_and_live_storage() -> Result<()> {
	let first = files("é")?;
	let shared = write_pair(&first, &first)?;
	let separate = write_pair(&first, &files("é")?)?;
	let high = CompileLimits::default().storage_bytes;
	let one = minimum(high, |bytes| read_pair(&shared, bytes))?;
	let two = minimum(high, |bytes| read_pair(&separate, bytes))?;
	verify_ge!(two, one.checked_add(first.retained_bytes()).or_fail()?)?;
	let (a, b) = read_pair(&shared, one)?;
	verify_true!(Arc::ptr_eq(&a, &b))?;
	let (a, b) = read_pair(&separate, two)?;
	verify_false!(Arc::ptr_eq(&a, &b))?;
	let (a, b) = read_pair(&write_pair(&first, &files("")?)?, high)?;
	let id = SourceId::new(u64::MAX);
	let location = SourceSpan::location(id, 0..2)?;
	verify_eq!(a.sources().slice(location)?, "é")?;
	verify_eq!(b.sources().get(id).or_fail()?.text(), "")?;
	verify_true!(b.sources().slice(location).is_err())?;
	Ok(())
}

#[gtest]
fn invalid_spans_and_unfounded_file_references_cannot_attach_a_diagnostic() -> Result<()> {
	let limits = CompileLimits::default();
	let text = files("é")?;
	let span = |start, end| SourceSpan::location(SourceId::new(u64::MAX), start..end);
	for range in [span(1, 2)?, span(0, 3)?] {
		let locations = vec![MacroLocation {
			span: range,
			file: "module.rs".into(),
			line: 1,
			column: 1,
		}];
		let (bad, _) = Files::new(text.sources().clone(), locations, limits)?;
		let bytes = write_pair(&bad, &text)?;
		verify_eq!(
			read_pair(&bytes, limits.storage_bytes)
				.err()
				.or_fail()?
				.kind,
			ErrorKind::InvalidIr
		)?;
	}
	let mut writer = Writer::buffer(limits, 0)?;
	let mut pool = FileOrdinals::default();
	pool.write(&mut writer, &text)?;
	pool.write(&mut writer, &text)?;
	let mut reference = writer.finish();
	reference
		.last_chunk_mut::<8>()
		.or_fail()?
		.copy_from_slice(&1_u64.to_le_bytes());
	verify_eq!(
		read_pair(&reference, limits.storage_bytes)
			.err()
			.or_fail()?
			.kind,
		ErrorKind::InvalidIr
	)?;
	let mut invalid = write_pair(&text, &text)?;
	*invalid.first_mut().or_fail()? = u8::MAX;
	verify_eq!(
		read_pair(&invalid, limits.storage_bytes)
			.err()
			.or_fail()?
			.kind,
		ErrorKind::InvalidIr
	)?;
	let mut writer = Writer::buffer(limits, 0)?;
	FileOrdinals::default().write(&mut writer, &text)?;
	writer.word(u64::MAX)?;
	verify_eq!(
		load(&writer.finish(), limits).err().or_fail()?.kind,
		ErrorKind::Resource
	)
}
#[gtest]
fn invalid_body_tags_and_duplicate_sources_fail_before_publication() -> Result<()> {
	let limits = CompileLimits::default();
	let mut sources = SourceMap::default();
	let repeated = 0x97c5_1444_fac1_8ef0_u64;
	for id in [0, repeated] {
		sources.insert(SourceSnapshot::new(SourceId::new(id), "caller", ""))?;
	}
	let (files, _) = Files::new(sources, Vec::new(), limits)?;
	let mut writer = Writer::buffer(limits, 0)?;
	FileOrdinals::default().write(&mut writer, &files)?;
	crate::semantic::stored::write_syntax(
		&mut writer,
		&crate::syntax::Module {
			statements: Vec::new(),
		},
	)?;
	let mut bytes = writer.finish();
	load(&bytes, limits)?;
	let position = bytes
		.windows(8)
		.position(|word| word == repeated.to_le_bytes())
		.or_fail()?;
	bytes
		.get_mut(position..)
		.and_then(|s| s.first_chunk_mut::<8>())
		.or_fail()?
		.fill(0);
	verify_eq!(
		load(&bytes, limits).err().or_fail()?.kind,
		ErrorKind::InvalidIr
	)?;
	let mut writer = Writer::buffer(limits, 0)?;
	FileOrdinals::default().write(&mut writer, &files)?;
	writer.count(1)?;
	writer.span(None)?;
	writer.tag(u8::MAX)?;
	verify_eq!(
		load(&writer.finish(), limits).err().or_fail()?.kind,
		ErrorKind::InvalidIr
	)
}

pub(super) fn imported_gates(
	gates: impl IntoIterator<Item = crate::Routine<crate::Unitary>>,
	limits: CompileLimits,
) -> std::result::Result<crate::semantic::template::Invocation, SemanticError> {
	use crate::semantic::{
		builder::{Builder, imports::GateImports as _},
		template::Invocation,
	};
	let mut caller = Builder::new()?;
	for (i, gate) in gates.into_iter().enumerate() {
		caller.import_gate(&format!("alias_{i}"), gate)?;
	}
	let (files, limits) = Files::new(SourceMap::default(), vec![], limits)?;
	Invocation::structured(caller, &Captures::default(), &files, limits)
}

fn aliases(
	gate: &crate::Routine<crate::Unitary>,
	count: usize,
	limits: CompileLimits,
) -> std::result::Result<crate::semantic::template::Invocation, SemanticError> {
	imported_gates(std::iter::repeat_n(gate.clone(), count), limits)
}

#[gtest]
fn detached_calls_retain_each_declaration_once_even_after_the_caller_drops() -> Result<()> {
	use crate::{
		MatrixPolicy, Unitary,
		quantum::{Error, QuantumRegionBuilder, RetainedStorage},
		routine::inspect::{bind, retain_handle},
		semantic::template::Invocation,
	};
	let limits = CompileLimits::default();
	let caller = QuantumRegionBuilder::new(1, 0)?.finish()?;
	let measure = |source: &Invocation| -> Result<_> {
		let id = *source.declarations().first().or_fail()?;
		let handle = source.routine::<Unitary>(id)?.repeat(0)?;
		let bound = bind(&caller, handle.clone(), &[caller.qubit(0)?], &[], &[], &[])?;
		let mut first = RetainedStorage::for_publication();
		let (bytes, left) = bound.retain(&mut first, limits)?;
		let exact = CompileLimits {
			nodes: limits.nodes.checked_sub(left.nodes).or_fail()?,
			storage_bytes: limits
				.storage_bytes
				.checked_sub(left.storage_bytes)
				.or_fail()?,
			..limits
		};
		verify_eq!(
			exact.storage_bytes,
			bytes.checked_add(first.index_bytes()).or_fail()?
		)?;
		let extra = source.retained_bytes_with(&mut first, limits)?;
		let mut second = RetainedStorage::for_publication();
		let original = source.retained_bytes_with(&mut second, limits)?;
		let site = bound.retain(&mut second, limits)?.0;
		verify_eq!(bytes.checked_add(extra), original.checked_add(site))?;
		verify_eq!(
			first.definitions().map(|key| key.bytes()).sum::<usize>(),
			bytes.checked_add(extra).or_fail()?
		)?;
		verify_eq!(
			retain_handle(&handle, &mut second, limits)?.storage_bytes,
			limits.storage_bytes
		)?;
		verify_eq!(source.retained_bytes_with(&mut second, limits)?, 0)?;
		Ok((bound, bytes, exact))
	};
	let gate = super::gate(1)?;
	let (_, minimum, _) = measure(&aliases(&gate, 1, limits)?)?;
	for count in [2, 3, 8] {
		let input = aliases(&gate, count, limits)?;
		let (bytes, _) = input.save_program(input.verified(), [], limits)?;
		let (loaded, _, _) = Invocation::load_program(&bytes, [], limits, MatrixPolicy::default())?;
		let additional = size_of_val(input.declarations().get(1..).or_fail()?);
		for source in [Arc::new(input), loaded] {
			let (call, retained, exact) = measure(&source)?;
			drop(source);
			expect_eq!(retained, minimum.checked_add(additional).or_fail()?);
			let mut fresh = RetainedStorage::for_publication();
			let short = CompileLimits {
				storage_bytes: exact.storage_bytes.checked_sub(1).or_fail()?,
				..exact
			};
			verify_true!(matches!(
				call.retain(&mut fresh, short),
				Err(Error::StorageLimit)
			))?;
			verify_eq!(fresh.index_bytes(), 0)?;
			verify_eq!(call.retain(&mut fresh, exact)?.0, retained)?;
			verify_eq!(call.retain(&mut fresh, limits)?.0, 0)?;
		}
	}
	Ok(())
}

#[gtest]
fn linking_two_views_admits_the_live_input_declarations_once() -> Result<()> {
	let limits = CompileLimits::default();
	let gate = super::gate(1)?;
	let link = |count| -> Result<_> {
		let input = aliases(&gate, count, limits)?;
		let id = *input.declarations().first().or_fail()?;
		let view = input.routine::<crate::Unitary>(id)?;
		let submit = |storage_bytes| {
			aliases(
				&view,
				2,
				CompileLimits {
					storage_bytes,
					..limits
				},
			)
		};
		let required = minimum(limits.storage_bytes, submit)?;
		let retry = submit(required)?;
		let [first, second]: [_; 2] = retry.declarations().try_into()?;
		verify_eq!(first, second)?;
		Ok((required, size_of_val(input.declarations())))
	};
	let (baseline, one) = link(1)?;
	for count in [2, 3, 8] {
		let (required, storage) = link(count)?;
		expect_eq!(required.checked_sub(baseline), storage.checked_sub(one));
	}
	Ok(())
}

#[gtest]
fn agreement_on_shared_declarations_releases_scratch_and_charges_the_list_once() -> Result<()> {
	use crate::routine::inspect::{Checked, Digest};
	let limits = CompileLimits::default();
	let gate = super::gate(1)?;
	let lengths = |count| -> Result<_> {
		let input = aliases(&gate, count, limits)?;
		let id = *input.declarations().first().or_fail()?;
		let view = input.routine::<crate::Unitary>(id)?.repeat(0)?;
		let single = Digest::default()
			.checked([Checked::routine(&view)], limits)?
			.0;
		let compare = |limits| {
			let mut digest = Digest::default();
			let (bytes, left) = digest.checked(
				[
					Checked::routine(&view),
					Checked::original(&input),
					Checked::original(&input),
				],
				limits,
			)?;
			Ok((digest.finalize(), bytes, left))
		};
		let (expected, len, _) = compare(limits)?;
		let nodes = minimum(limits.nodes, |nodes| {
			compare(CompileLimits { nodes, ..limits })
		})?;
		let storage_bytes = minimum(limits.storage_bytes, |storage_bytes| {
			compare(CompileLimits {
				nodes,
				storage_bytes,
				..limits
			})
		})?;
		let (actual, bytes, left) = compare(CompileLimits {
			nodes,
			storage_bytes,
			..limits
		})?;
		verify_eq!((actual, bytes), (expected, len))?;
		verify_eq!((left.nodes, left.storage_bytes), (0, storage_bytes))?;
		Ok((single, bytes))
	};
	let (one, group) = lengths(1)?;
	let (more, larger_group) = lengths(8)?;
	verify_gt!(more, one)?;
	verify_eq!(more.checked_sub(one), larger_group.checked_sub(group))
}

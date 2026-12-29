use super::{Export, load};
use crate::{
	ArtifactLimits, OptimizerSnapshot, PortableProvenance, ProgramBuilder,
	structured::source::Invocation,
};
use googletest::prelude::*;
use quest_language::{
	GateKind,
	vm::{
		GateRequest, QuantumBackend, RunInputs,
		direct::{
			self,
			prepared::{PreparedDispatch, prepare_dispatch},
		},
	},
};
use std::io;

#[derive(Default)]
struct Actions(Vec<GateKind>);
impl QuantumBackend for Actions {
	type Error = io::Error;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		self.0.push(request.gate);
		Ok(())
	}
	fn measure(&mut self, _: usize) -> io::Result<bool> {
		Err(io::Error::other("unexpected measurement"))
	}
	fn reset(&mut self, _: usize) -> io::Result<()> {
		Err(io::Error::other("unexpected reset"))
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Err(io::Error::other("unexpected barrier"))
	}
}

fn prepare(source: &Invocation) -> Result<(PortableProvenance, PreparedDispatch)> {
	let path =
		PortableProvenance::unchanged(OptimizerSnapshot::Structured(source.verified().snapshot()));
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		quest_language::vm::InterpreterLimits::default(),
	)?;
	Ok((path, dispatch))
}

fn hadamard() -> Result<Invocation> {
	let mut b = ProgramBuilder::new()?;
	let q = [b.qubit("q", 1)?];
	b.gate(GateKind::H, &[], &q)?;
	let (source, _) = b.into_invocation(crate::CompileLimits::default())?;
	Ok(source)
}

#[gtest]
fn load_admits_new_dispatch_and_keeps_original_source() -> Result<()> {
	let source = hadamard()?;
	let (path, dispatch) = prepare(&source)?;
	let limits = ArtifactLimits::default();
	let encoded = Export::new(&source, &path, &dispatch).save(limits, 8)?;
	let first = load(&encoded, limits, 8)?;
	let second = load(&encoded, limits, 8)?;
	let entry = first.source.verified().runnable().or_fail()?;
	let mut plain = Actions::default();
	let mut replay = Actions::default();
	let inputs = RunInputs::default();
	for stale in [&dispatch, &second.dispatch] {
		verify_true!(
			direct::run_prepared(
				entry,
				stale,
				&mut replay,
				&inputs,
				quest_language::vm::InterpreterLimits::default()
			)
			.is_err()
		)?;
		verify_true!(replay.0.is_empty())?;
	}
	let output = direct::run(
		entry,
		&mut plain,
		&inputs,
		quest_language::vm::InterpreterLimits::default(),
	)?;
	verify_eq!(
		direct::run_prepared(
			entry,
			&first.dispatch,
			&mut replay,
			&inputs,
			quest_language::vm::InterpreterLimits::default()
		)?,
		output
	)?;
	verify_eq!(plain.0, [GateKind::H])?;
	verify_eq!(replay.0, plain.0)?;
	verify_eq!(first.publishers, [source.verified().snapshot()])?;
	verify_eq!(
		source
			.original()
			.export_source(quest_language::qasm::ExportLimits::default())?,
		first
			.source
			.original()
			.export_source(quest_language::qasm::ExportLimits::default())?
	)
}

fn mutate(
	encoded: &str,
	edit: impl FnOnce(&mut serde_json::Value) -> Result<()>,
) -> Result<String> {
	let mut envelope: serde_json::Value = serde_json::from_str(encoded)?;
	let mut payload: serde_json::Value =
		serde_json::from_str(envelope["payload"].as_str().or_fail()?)?;
	edit(&mut payload)?;
	let text = serde_json::to_string(&payload)?;
	envelope["digest"] = super::super::digest(&text).into();
	envelope["payload"] = text.into();
	Ok(serde_json::to_string(&envelope)?)
}

#[cfg(feature = "synthesis")]
mod imported;

#[gtest]
fn specialized_floats_roundtrip_every_bit_in_the_record_and_execution() -> Result<()> {
	use quest_language::{
		classical::{FloatWidth, ScalarValue},
		semantic::builder::Float,
		vm::ClassicalValue,
	};
	let limits = ArtifactLimits::default();
	let mut b = ProgramBuilder::new()?;
	let input = b.input::<Float<64>>("x")?;
	let value = b.read(&input)?;
	b.output("y", &value)?;
	let (source, _) = b.into_invocation(limits.compile)?;
	for bits in [
		0x3ff0_0000_0000_0003,
		(-0.0f64).to_bits(),
		1,
		f64::MAX.to_bits(),
	] {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"x",
			ClassicalValue::Scalar(ScalarValue::floating(
				FloatWidth::F64,
				f64::from_bits(bits),
			)?),
		)?;
		let (bound, record) = source.specialize(&inputs, true, limits.compile)?;
		let (path, dispatch) = prepare(&bound)?;
		let mut export = Export::new(&bound, &path, &dispatch);
		export.specializations = std::slice::from_ref(&record);
		let encoded = export.save(limits, 8)?;
		let loaded = load(&encoded, limits, 8)?;
		let binding = loaded
			.specializations
			.first()
			.or_fail()?
			.bindings
			.first()
			.or_fail()?;
		verify_eq!(
			binding.values().first().or_fail()?.to_f64()?.to_bits(),
			bits
		)?;
		let out = direct::run_prepared(
			loaded.source.verified().runnable().or_fail()?,
			&loaded.dispatch,
			&mut Actions::default(),
			&RunInputs::default(),
			quest_language::vm::InterpreterLimits::default(),
		)?;
		verify_eq!(
			out.outputs
				.get("y")
				.or_fail()?
				.as_scalar()
				.or_fail()?
				.to_f64()?
				.to_bits(),
			bits
		)?;
	}
	Ok(())
}

fn minimum<T>(
	upper: usize,
	operation: impl Fn(usize) -> std::result::Result<T, crate::ArtifactError>,
) -> Result<usize> {
	let (mut low, mut high) = (0, upper);
	while low < high {
		let middle = low.midpoint(high);
		match operation(middle) {
			Ok(_) => high = middle,
			Err(crate::ArtifactError::Budget) => low = middle.saturating_add(1),
			Err(error) => return Err(error.into()),
		}
	}
	operation(high)?;
	verify_true!(matches!(
		operation(high.checked_sub(1).or_fail()?),
		Err(crate::ArtifactError::Budget)
	))?;
	Ok(high)
}

#[gtest]
fn artifact_limits_cover_live_storage_and_both_checked_editions() -> Result<()> {
	use crate::{ArtifactError, CompileLimits};
	let limits = ArtifactLimits::default();
	let mut builder = ProgramBuilder::new()?;
	let q = [builder.qubit("q", 1)?];
	builder.gate(GateKind::H, &[], &q)?;
	let (original, _) = builder.into_invocation(limits.compile)?;
	let (source, ()) = original.transform(|owner| {
		let mut edited = owner.program().clone();
		for instruction in edited
			.blocks
			.iter_mut()
			.flat_map(|block| &mut block.instructions)
		{
			if let quest_language::ssa::InstructionKind::Gate { gate, .. } = &mut instruction.kind {
				*gate = GateKind::X;
			}
		}
		edited
			.verify_with_captures(owner.captures().clone(), limits.compile)
			.map(|v| (v, ()))
	})?;
	verify_ne!(source.verified().snapshot(), original.verified().snapshot())?;
	let (path, dispatch) = prepare(&source)?;
	let export = Export::new(&source, &path, &dispatch);
	let encoded = export.save(limits, 8)?;
	let short = ArtifactLimits {
		bytes: encoded.len(),
		..limits
	};
	expect_true!(matches!(export.save(short, 8), Err(ArtifactError::Budget)));
	expect_true!(matches!(
		load(&encoded, short, 8),
		Err(ArtifactError::Budget)
	));
	for compile in [
		CompileLimits {
			blocks: 0,
			..limits.compile
		},
		CompileLimits {
			slots: 0,
			..limits.compile
		},
		CompileLimits {
			qubits: 0,
			..limits.compile
		},
	] {
		let cap = ArtifactLimits { compile, ..limits };
		expect_true!(matches!(export.save(cap, 8), Err(ArtifactError::Budget)));
		expect_true!(matches!(load(&encoded, cap, 8), Err(ArtifactError::Budget)));
	}
	for writing in [false, true] {
		let apply = |cap| {
			if writing {
				export.save(cap, 8).map(drop)
			} else {
				load(&encoded, cap, 8).map(drop)
			}
		};
		let size = minimum(limits.bytes, |bytes| {
			apply(ArtifactLimits { bytes, ..limits })
		})?;
		verify_gt!(size, encoded.len())?;
		let storage = minimum(limits.compile.storage_bytes, |storage_bytes| {
			apply(ArtifactLimits {
				compile: CompileLimits {
					storage_bytes,
					..limits.compile
				},
				..limits
			})
		})?;
		if writing {
			// Only the persisted ceiling must also accommodate reconstruction.
			verify_ge!(storage, size)?;
		} else {
			verify_eq!(size, storage)?;
		}
		minimum(limits.compile.nodes, |nodes| {
			apply(ArtifactLimits {
				compile: CompileLimits {
					nodes,
					..limits.compile
				},
				..limits
			})
		})?;
	}
	let restored = load(&encoded, limits, 8)?;
	verify_eq!(
		restored.path.claim().kind(),
		crate::PortableClaimKind::Unchanged
	)?;
	verify_true!(restored.path.operator_error_bound().is_none())?;
	let mut trace = Actions::default();
	for owner in [
		restored.source.original().verified(),
		restored.source.verified(),
	] {
		direct::run(
			owner.runnable().or_fail()?,
			&mut trace,
			&RunInputs::default(),
			quest_language::vm::InterpreterLimits::default(),
		)?;
	}
	verify_eq!(trace.0, [GateKind::H, GateKind::X])?;
	verify_eq!(export.save(limits, 8)?, encoded)
}

#[gtest]
fn a_rank_eighty_input_retains_its_singleton_dimensions() -> Result<()> {
	use quest_language::{
		classical::{ScalarValue, Width},
		semantic::builder::Int,
		vm::ClassicalValue,
	};
	const RANK: usize = 80;
	let limits = ArtifactLimits::default();
	let mut b = ProgramBuilder::new()?;
	let array = b.input_array::<Int<64>, RANK>("a", [1; RANK])?;
	let zero = b.integer::<64>(0)?;
	let indices = std::array::from_fn(|_| zero.clone());
	let output = b.ranked_read(&array, &indices)?;
	b.output("answer", &output)?;
	let (source, _) = b.into_invocation(limits.compile)?;
	let mut inputs = RunInputs::default();
	let scalar = ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, 1)?);
	let mut value = scalar.clone();
	for _ in 0..RANK {
		value = ClassicalValue::Array(vec![value]);
	}
	inputs.insert("a", value.clone())?;
	let (bound, record) = source.specialize(&inputs, true, limits.compile)?;
	let (path, dispatch) = prepare(&bound)?;
	let mut export = Export::new(&bound, &path, &dispatch);
	export.specializations = std::slice::from_ref(&record);
	let encoded = export.save(limits, 8)?;
	let loaded = load(&encoded, limits, 8)?;
	let second = load(&resave(&loaded)?, limits, 8)?;
	let restored = second
		.specializations
		.first()
		.or_fail()?
		.bindings
		.first()
		.or_fail()?;
	verify_eq!(restored.values(), &[*scalar.as_scalar().or_fail()?])?;
	verify_true!(
		matches!(&restored.ty,quest_language::ssa::Type::Array {dimensions,..} if dimensions == &[1;RANK])
	)?;
	let result = direct::run(
		loaded.source.verified().runnable().or_fail()?,
		&mut Actions::default(),
		&RunInputs::default(),
		quest_language::vm::InterpreterLimits::default(),
	)?;
	verify_eq!(result.outputs.get("answer"), Some(&scalar))
}

mod matrices;

fn resave(loaded: &super::Loaded) -> Result<String> {
	let mut export = Export::new(&loaded.source, &loaded.path, &loaded.dispatch);
	export.publishers = &loaded.publishers;
	export.specializations = &loaded.specializations;
	export.finite_sources = &loaded.finite_sources;
	export.evidence = &loaded.evidence;
	Ok(export.save(
		ArtifactLimits {
			compile: loaded.limits,
			..ArtifactLimits::default()
		},
		8,
	)?)
}
mod compact;

#[gtest]
fn a_foreign_bank_or_replaced_output_cannot_be_saved_as_an_edit() -> Result<()> {
	use quest_language::semantic::builder::Bool;
	let limits = ArtifactLimits::default();
	let mut builder = ProgramBuilder::new()?;
	let flag = builder.input::<Bool>("flag")?;
	let v = builder.read(&flag)?;
	builder.output("out", &v)?;
	let (source, _) = builder.into_invocation(limits.compile)?;
	let original = source.original();
	let active = original.verified();
	let mut replaced = active.captures().clone();
	replaced.quantum = std::sync::Arc::new((*replaced.quantum).clone());
	let foreign = active
		.program()
		.clone()
		.verify_with_captures(replaced, limits.compile)?;
	verify_true!(original.save_program(&foreign, [], limits.compile).is_err())?;
	let mut altered = active.program().clone();
	let out = altered
		.slots
		.iter_mut()
		.find(|slot| slot.name == "out")
		.or_fail()?;
	out.name = "elsewhere".into();
	let different = altered.verify_with_captures(active.captures().clone(), limits.compile)?;
	verify_true!(
		original
			.save_program(&different, [], limits.compile)
			.is_err()
	)?;
	original.save_program(active, [], limits.compile)?;
	Ok(())
}

mod arrays;

#[gtest]
fn transfer_budget_does_not_replace_the_compilation_limits() -> Result<()> {
	let source = hadamard()?;
	let (_, dispatch) = prepare(&source)?;
	let snapshot = OptimizerSnapshot::Structured(source.verified().snapshot());
	let item = crate::PortableClaimEntry {
		input: snapshot.try_into()?,
		output: snapshot.try_into()?,
		kind: crate::PortableClaimKind::Unchanged,
	};
	let entries = vec![item; 1000];
	let path = PortableProvenance::with_history(snapshot, entries.clone());
	let export = Export::new(&source, &path, &dispatch);
	let tight = ArtifactLimits {
		bytes: 1024 * 1024,
		..ArtifactLimits::default()
	};
	let encoded = export.save(tight, 8)?;
	verify_true!(matches!(
		load(&encoded, tight, 8),
		Err(crate::ArtifactError::Budget)
	))?;
	// A different transfer ceiling on a later load is temporary as well.
	let later = load(
		&encoded,
		ArtifactLimits {
			bytes: 32 * 1024 * 1024,
			..tight
		},
		8,
	)?;
	verify_eq!(later.limits.storage_bytes, tight.compile.storage_bytes)?;
	// But this smaller compiler ceiling would forbid any possible reader.
	let restricted = ArtifactLimits {
		compile: crate::CompileLimits {
			storage_bytes: tight.bytes,
			..tight.compile
		},
		..ArtifactLimits::default()
	};
	verify_true!(matches!(
		export.save(restricted, 8),
		Err(crate::ArtifactError::Budget)
	))?;
	let forged = mutate(&encoded, |payload| {
		payload["limits"]["storage_bytes"] = tight.bytes.into();
		Ok(())
	})?;
	verify_true!(matches!(
		load(&forged, ArtifactLimits::default(), 8),
		Err(crate::ArtifactError::Budget)
	))?;
	let loaded = load(&encoded, ArtifactLimits::default(), 8)?;
	verify_eq!(loaded.path.historical_claims(), entries.as_slice())?;
	verify_eq!(loaded.limits.storage_bytes, tight.compile.storage_bytes)
}

use super::*;

#[gtest]
fn source_array_above_the_builder_rank_remains_specialized() -> Result<()> {
	source_array(257, false)
}

#[gtest]
fn very_deep_source_array_remains_specialized() -> Result<()> {
	source_array(1024, false)
}

#[gtest]
fn very_deep_array_after_a_later_edit_remains_historical() -> Result<()> {
	source_array(1024, true)
}

fn parse(text: &str) -> Result<Invocation> {
	use quest_language::{SourceId, SourceMap, SourceSnapshot, ssa::Captures, syntax};
	let source = SourceSnapshot::new(SourceId::new(1), "input.qasm", text);
	let tokens = syntax::lex(&source, syntax::ParseLimits::default())?;
	let template = crate::structured::source::Template::load(
		&tokens,
		SourceMap::try_from(vec![source])?,
		vec![],
	)?;
	Ok(template.bind(&Captures::default(), &[])?)
}

fn original_array(rank: usize) -> Result<Invocation> {
	parse(&format!("input array[int{}] a;", ",1".repeat(rank)))
}

fn remove_unused_input(specialized: &Invocation) -> Result<Invocation> {
	let limits = ArtifactLimits::default();
	let clean = parse("")?;
	let (edited, ()) = specialized.transform(|owner| {
		clean
			.verified()
			.program()
			.clone()
			.verify_with_captures(owner.captures().clone(), limits.compile)
			.map(|v| (v, ()))
	})?;
	Ok(edited)
}

fn source_array(rank: usize, historical: bool) -> Result<()> {
	use quest_language::vm::ClassicalValue;
	let limits = ArtifactLimits::default();
	let original = original_array(rank)?;
	let mut inputs = RunInputs::default();
	let mut value = crate::classical::fixtures::integer(5)?;
	for _ in 0..rank {
		value = ClassicalValue::Array(vec![value]);
	}
	inputs.insert("a", value)?;
	let (specialized, record) = original.specialize(&inputs, true, limits.compile)?;
	let bound = if historical {
		remove_unused_input(&specialized)?
	} else {
		specialized
	};
	let (path, dispatch) = prepare(&bound)?;
	let mut export = Export::new(&bound, &path, &dispatch);
	export.specializations = std::slice::from_ref(&record);
	// Every nested array retained in SSA has its own result type. The
	// historical input survives a legal edit that eliminates all of them.
	let limits = if rank == 1024 && !historical {
		verify_true!(matches!(
			export.save(limits, 8),
			Err(crate::ArtifactError::Budget)
		))?;
		ArtifactLimits {
			compile: crate::CompileLimits {
				nodes: 8_000_000,
				..limits.compile
			},
			..limits
		}
	} else {
		limits
	};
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
	verify_true!(
		matches!(&restored.ty,quest_language::ssa::Type::Array {dimensions,..} if *dimensions == vec![1;rank])
	)?;
	verify_eq!(
		restored.values(),
		&[*crate::classical::fixtures::integer(5)?
			.as_scalar()
			.or_fail()?]
	)
}

#[gtest]
fn the_binding_check_charges_each_array_entry_before_examining_it() -> Result<()> {
	use quest_language::{
		semantic::{CompileLimits, ErrorKind},
		ssa::Type,
	};
	let source = hadamard()?;
	let element = *crate::classical::fixtures::integer(5)?
		.as_scalar()
		.or_fail()?;
	let ty = Type::Array {
		element: element.ty(),
		dimensions: vec![2048],
	};
	let mut values = vec![element; 2048];
	*values.last_mut().or_fail()? = quest_language::classical::ScalarValue::boolean(true);

	let save = |limits| {
		source
			.original()
			.save_program(source.verified(), [("a", &ty, values.as_slice())], limits)
	};
	let limits = CompileLimits::default();
	let tight = CompileLimits { nodes: 2, ..limits };
	verify_eq!(save(tight).err().or_fail()?.kind, ErrorKind::Resource)?;
	verify_eq!(save(limits).err().or_fail()?.kind, ErrorKind::InvalidIr)
}

#[gtest]
fn historical_arrays_keep_row_major_floats_and_whole_bit_registers() -> Result<()> {
	use quest_language::{
		classical::{FloatWidth, ScalarValue},
		vm::ClassicalValue,
	};
	let source = parse("input array[float,2,1,3] a; input bit[5] bits; output bit[5] mask=bits;")?;
	let expected = [1.25f64, -0., 5., -3., 0., 2.];
	let mut rows = Vec::new();
	for row in expected.as_chunks::<3>().0 {
		let leaves = row
			.iter()
			.map(|&x| ScalarValue::floating(FloatWidth::F64, x).map(ClassicalValue::Scalar))
			.collect::<std::result::Result<Vec<_>, _>>()?;
		rows.push(ClassicalValue::Array(vec![ClassicalValue::Array(leaves)]));
	}
	let mask = ScalarValue::bitstring("01001")?;
	let mut inputs = RunInputs::default();
	inputs.insert("a", ClassicalValue::Array(rows))?;
	inputs.insert("bits", ClassicalValue::Scalar(mask))?;
	let limits = ArtifactLimits::default();
	let (bound, record) = source.specialize(&inputs, true, limits.compile)?;
	let (path, dispatch) = prepare(&bound)?;
	let mut export = Export::new(&bound, &path, &dispatch);
	export.specializations = std::slice::from_ref(&record);
	let encoded = export.save(limits, 8)?;
	for defect in 0..6 {
		let bad = mutate(&encoded, |payload| {
			let binding = &mut payload["records"]["specializations"][0]["bindings"][0];
			let shape = &mut binding["ty"]["Array"]["dimensions"];
			verify_true!(shape.is_array())?;
			match defect {
				0 => *shape = serde_json::json!([3, 1, 2]),
				1 => *shape = serde_json::json!([2, 0, 3]),
				2 => *shape = serde_json::json!([usize::MAX, 2]),
				_ => {
					let cells = binding["values"].as_array_mut().or_fail()?;
					if defect == 3 {
						cells.pop().or_fail()?;
					} else if defect == 4 {
						cells.push(serde_json::to_value(mask)?);
					} else {
						*cells.last_mut().or_fail()? = serde_json::to_value(mask)?;
					}
				}
			}
			Ok(())
		})?;
		verify_true!(matches!(
			load(&bad, limits, 8),
			Err(crate::ArtifactError::Invalid(_))
		))?;
	}
	let loaded = load(&encoded, limits, 8)?;
	let next = load(&resave(&loaded)?, limits, 8)?;
	let [a, b] = next.specializations.first().or_fail()?.bindings.as_slice() else {
		return fail!("expected two immutable inputs");
	};
	verify_eq!(a.name.as_str(), "a")?;
	verify_eq!(b.values(), &[mask])?;
	verify_eq!(a.values().len(), expected.len())?;
	for (cell, value) in a.values().iter().zip(expected) {
		verify_eq!(cell.to_f64()?.to_bits(), value.to_bits())?;
	}
	let result = direct::run_prepared(
		next.source.verified().runnable().or_fail()?,
		&next.dispatch,
		&mut Actions::default(),
		&RunInputs::default(),
		quest_language::vm::InterpreterLimits::default(),
	)?;
	verify_eq!(
		result.outputs.get("mask"),
		Some(&ClassicalValue::Scalar(mask))
	)
}

fn deep_history(encoded: &str, rank: usize) -> Result<()> {
	let limits = ArtifactLimits::default();
	let bad = mutate(encoded, |payload| {
		payload["records"]["specializations"]
			.as_array_mut()
			.or_fail()?
			.push(serde_json::json!({"bindings":[]}));
		Ok(())
	})?;
	let small = ArtifactLimits {
		bytes: bad.len(),
		..limits
	};
	verify_true!(matches!(
		load(&bad, small, 8),
		Err(crate::ArtifactError::Budget)
	))?;
	verify_true!(matches!(
		load(&bad, limits, 8),
		Err(crate::ArtifactError::Invalid(_))
	))?;
	let loaded = load(encoded, limits, 8)?;
	let copy = loaded.specializations.clone();
	let binding = copy.first().or_fail()?.bindings.first().or_fail()?;
	verify_true!(
		matches!(&binding.ty,quest_language::ssa::Type::Array{dimensions,..} if dimensions.len()==rank)
	)?;
	verify_eq!(binding.values().len(), 1)?;
	let next = load(&resave(&loaded)?, limits, 8)?;
	verify_eq!(
		next.specializations
			.first()
			.or_fail()?
			.bindings
			.first()
			.or_fail()?
			.values(),
		binding.values()
	)
}

#[gtest]
fn deep_history_load_clone_and_drop_use_a_small_stack() -> Result<()> {
	use crate::structured::specialize::flat::InputSpecialization;
	const RANK: usize = 16_384;
	// No recursive value even in the fixture. The independently verified
	// edit has eliminated all initialization instructions.
	let source = original_array(RANK)?;
	let active = remove_unused_input(&source)?;
	let ty = &source.verified().program().slots.first().or_fail()?.ty;
	let scalar = crate::classical::fixtures::integer(7)?;
	let record: InputSpecialization = serde_json::from_value(serde_json::json!({
		"input":source.verified().snapshot(),
		"output":active.verified().snapshot(),
		"bindings":[{"name":"a","ty":ty,"values":[scalar.as_scalar().or_fail()?]}]
	}))?;
	let (path, dispatch) = prepare(&active)?;
	let mut export = Export::new(&active, &path, &dispatch);
	export.specializations = std::slice::from_ref(&record);
	let encoded = export.save(ArtifactLimits::default(), 8)?;
	std::thread::Builder::new()
		.stack_size(512 * 1024)
		.spawn(move || deep_history(&encoded, RANK).map_err(|e| e.to_string()))?
		.join()
		.map_err(|_| io::Error::other("array check failed"))?
		.map_err(io::Error::other)?;
	Ok(())
}

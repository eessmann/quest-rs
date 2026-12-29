use super::*;
use crate::{
	SourceMap,
	classical::Width,
	semantic::{
		builder::{
			ArrayRef, Builder, Int, ValueParameter,
			imports::{GateImports as _, ProcedureImports as _},
		},
		stored::tests::NoEffects,
		template::Files,
	},
};

fn structured(program: Builder, bank: &Captures) -> Result<Invocation> {
	let (files, limits) = Files::new(SourceMap::default(), vec![], CompileLimits::default())?;
	Ok(Invocation::structured(program, bank, &files, limits)?)
}

#[gtest]
fn repeated_procedure_returns_the_last_result_and_reuses_a_sparse_scalar() -> Result<()> {
	let shape = (
		ArrayRef::<Int<64>, 2>::mutable(),
		ValueParameter::<Int<64>>::new(),
	);
	let mut definitions = Builder::new()?;
	definitions.define_subroutine("add", shape.clone(), |body, (row, delta)| {
		let zero = body.integer::<64>(0)?;
		let value = body.array_read(&row, &zero)?.add(&delta)?;
		body.array_write(&row, &zero, &value)?;
		body.array_read(&row, &zero)
	})?;
	let limits = CompileLimits::default();
	let library = structured(definitions, &Captures::default())?;
	let handle = library
		.routine::<crate::Effectful>(library.verified().program().routine_id(1))?
		.repeat(3)?;
	let mut builder = Builder::new()?;
	let import = builder.import_subroutine::<_, Int<64>>("increment", shape, handle)?;
	let row = builder.array("row", &[builder.integer::<64>(1)?, builder.integer(9)?])?;
	let result = builder.call_subroutine(&import, (row.clone(), builder.integer(2)?))?;
	builder.output("last", &result)?;
	builder.output(
		"after",
		&builder.array_read(&row, &builder.integer::<64>(0)?)?,
	)?;
	builder.output("sum", &builder.capture(1)?.add(&builder.capture(1)?)?)?;
	let bank = Captures {
		scalars: [
			ScalarValue::boolean(false),
			ScalarValue::floating(FloatWidth::F64, -0.125)?,
		]
		.into(),
		..Captures::default()
	};
	let input = structured(builder, &bank)?;
	let (data, _) = encode(&input, input.verified(), limits)?;
	let (source, current, _) = load(&data, limits, MatrixPolicy::default(), 0)?.into_parts();
	verify_eq!(source.scalar_index(1), Some(1))?;
	verify_eq!(source.scalar_index(2), None)?;
	let entry = current.runnable().or_fail()?;
	let run = InterpreterLimits::default();
	let inputs = RunInputs::default();
	let output = direct::run(entry, &mut NoEffects, &inputs, run)?;
	verify_eq!(
		direct::run_prepared(
			entry,
			&direct::prepared::prepare_dispatch(entry, run)?,
			&mut NoEffects,
			&inputs,
			run
		)?,
		output
	)?;
	for name in ["last", "after"] {
		verify_eq!(
			output.outputs.get(name),
			Some(&ClassicalValue::Scalar(ScalarValue::signed(
				Width::new(64)?,
				7
			)?))
		)?;
	}
	verify_eq!(
		output.outputs.get("sum"),
		Some(&ClassicalValue::Scalar(ScalarValue::floating(
			FloatWidth::F64,
			-0.25
		)?))
	)
}

use crate::{KrausChannel, NumericalOperator, QuantumPayload, semantic::ErrorKind};
use num_complex::Complex64 as C;

// Distinct channels are checked exactly once per bank, even when the
// current table is a separately verified edition with no payload uses.
#[gtest]
fn the_shared_bank_keeps_unused_channels_and_the_full_caller_extent() -> Result<()> {
	let limits = CompileLimits::default();
	let matrix = || NumericalOperator::from_fn(1, MatrixPolicy::default(), |_, _| C::ONE);
	let channel = |matrix, tolerance| {
		KrausChannel::new(vec![matrix], tolerance, MatrixPolicy::default())
			.map(QuantumPayload::Channel)
	};
	for (shared, needed) in [(true, 128usize), (false, 192usize)] {
		let a = matrix()?;
		let b = if shared { a.clone() } else { matrix()? };
		let quantum = std::sync::Arc::new(
			[(7, channel(a, -0.0)?), (usize::MAX, channel(b, 0.125)?)]
				.into_iter()
				.collect::<std::collections::BTreeMap<_, _>>(),
		);
		let saved = |len| -> Result<_> {
			let bank = Captures {
				scalars: vec![ScalarValue::boolean(false); len].into(),
				quantum: quantum.clone(),
				..Captures::default()
			};
			let input = structured(Builder::new()?, &bank)?;
			let edited = input
				.verified()
				.program()
				.clone()
				.verify_with_captures(bank, limits)?;
			Ok(encode(&input, &edited, limits)?.0)
		};
		let data = saved(2)?;
		let read =
			|bytes: &[u8], max_bytes, work| load(bytes, limits, MatrixPolicy { max_bytes }, work);
		// Two products at 16 × 1³. Each allocation and Gram needs 64 bytes.
		for (cap, work) in [(needed.saturating_sub(1), 32), (needed, 31)] {
			verify_eq!(
				read(&data, cap, work).err().or_fail()?.kind,
				ErrorKind::Resource
			)?;
		}
		let (source, current, _) = read(&data, needed, 32)?.into_parts();
		verify_eq!(source.scalar_index(1), Some(1))?;
		let bank = &current.captures().quantum;
		let (Some(QuantumPayload::Channel(a)), Some(QuantumPayload::Channel(b))) =
			(bank.get(&7), bank.get(&usize::MAX))
		else {
			return fail!("lost channel");
		};
		verify_eq!(a.tolerance().to_bits(), (-0.0f64).to_bits())?;
		verify_eq!(b.tolerance().to_bits(), 0.125f64.to_bits())?;
		verify_eq!(
			a.operators().first().or_fail()?.storage()
				== b.operators().first().or_fail()?.storage(),
			shared
		)?;
		let shorter = saved(1)?;
		read(&shorter, needed, 32)?;
		let wrong = single_change(&data, &shorter)?;
		verify_eq!(
			read(&wrong, needed, 32).err().or_fail()?.kind,
			ErrorKind::InvalidIr
		)?;
	}
	Ok(())
}

#[gtest]
fn each_import_gets_its_own_scalar_even_when_both_are_called_read() -> Result<()> {
	use crate::semantic::builder::Float;
	let limits = CompileLimits::default();
	let build = |local: usize| -> Result<_> {
		let mut b = Builder::new()?;
		for (name, value) in [("first", -0.0), ("second", 0.125)] {
			let mut library = Builder::new()?;
			// Corrupt just one use. The later one still covers the original
			// index, so first-use ordering alone won't detect the error.
			library.define_subroutine("read", (), |body, ()| {
				body.capture(0)?.add(&body.capture(0)?)
			})?;
			let bank = Captures {
				scalars: vec![ScalarValue::floating(FloatWidth::F64, value)?].into(),
				..Captures::default()
			};
			let lib = structured(library, &bank)?;
			let h = lib.routine::<crate::Effectful>(lib.verified().program().routine_id(1))?;
			let read = b.import_subroutine::<_, Float<64>>("read", (), h)?;
			b.output(name, &b.call_subroutine(&read, ())?)?;
		}
		let bank = Captures {
			scalars: vec![ScalarValue::boolean(false); local].into(),
			..Captures::default()
		};
		structured(b, &bank)
	};
	let input = build(0)?;
	let saved = |i: &Invocation| -> Result<_> { Ok(encode(i, i.verified(), limits)?.0) };
	let data = saved(&input)?;
	let read = |bytes: &[u8]| load(bytes, limits, MatrixPolicy::default(), 0);
	let (origin, current, _) = read(&data)?.into_parts();
	verify_eq!(origin.scalar_index(0), None)?;
	let out = direct::run(
		current.runnable().or_fail()?,
		&mut NoEffects,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	for (name, expected) in [("first", -0.0_f64), ("second", 0.25)] {
		verify_eq!(
			out.outputs
				.get(name)
				.and_then(ClassicalValue::as_scalar)
				.or_fail()?
				.to_f64()?
				.to_bits(),
			expected.to_bits()
		)?;
	}
	let aliased = changed_original(&input, |p| {
		let slot = p
			.blocks
			.iter_mut()
			.flat_map(|block| &mut block.instructions)
			.find_map(|item| {
				if let crate::ssa::InstructionKind::Capture { index, .. } = &mut item.kind
					&& *index == 1
				{
					Some(index)
				} else {
					None
				}
			})
			.or_fail()?;
		*slot = 0;
		Ok(())
	})?;
	let wider = saved(&build(1)?)?;
	read(&wider)?;
	for invalid in [aliased, single_change(&data, &wider)?] {
		verify_eq!(read(&invalid).err().or_fail()?.kind, ErrorKind::InvalidIr)?;
	}
	Ok(())
}

#[gtest]
fn unused_views_cannot_gain_strength_or_swap_angle_and_wire_parameters() -> Result<()> {
	use crate::{Numerical, semantic::builder::QubitParameter, ssa::RoutineKind};
	let limits = CompileLimits::default();
	let mut lib = Builder::new()?;
	lib.define_gate("turn", 1, 1, |body, angles, wires| {
		body.gate(crate::GateKind::Rz, angles, wires)
	})?;
	let shape = ArrayRef::<Int<64>, 2>::mutable();
	lib.define_procedure("row", shape.clone(), |_, _| Ok(()))?;
	let source = structured(lib, &Captures::default())?;
	let mut b = Builder::new()?;
	let handle = extract(&source, 1)?;
	b.import_gate("gate", handle.clone())?;
	let weakened: Routine<Numerical> = handle.into();
	b.import_gate("numerical", weakened)?;
	let plain =
		Routine::<Unitary>::from_region(&QuantumRegionBuilder::new(1, 0)?.finish()?, limits)?;
	b.import_procedure("weakened", QubitParameter, plain.into())?;
	b.import_procedure(
		"row",
		shape,
		source.routine(source.verified().program().routine_id(2))?,
	)?;
	let input = structured(b, &Captures::default())?;
	let [gate, numerical, procedure, array] = input.declarations() else {
		return fail!("missing declarations");
	};
	let read = |data: &[u8]| load(data, limits, MatrixPolicy::default(), 0);
	read(&encode(&input, input.verified(), limits)?.0)?;
	for resize in [true, false] {
		let changed = changed_original(&input, |table| {
			let id = *table
				.routine(*array)
				.or_fail()?
				.parameters
				.first()
				.or_fail()?;
			let slot = table.slots.get_mut(id.index()).or_fail()?;
			if resize {
				let crate::ssa::Type::Array { dimensions, .. } = &mut slot.ty else {
					return fail!("lost array");
				};
				*dimensions.first_mut().or_fail()? = 3;
			} else {
				slot.mutable = false;
			}
			Ok(())
		})?;
		verify_true!(read(&changed).is_err())?;
	}
	for target in [gate, numerical, procedure] {
		let changed = changed_original(&input, |table| {
			let row = table.routines.get_mut(target.index()).or_fail()?;
			if target == gate {
				row.parameters.reverse();
			} else {
				row.kind = RoutineKind::Unitary;
			}
			Ok(())
		})?;
		verify_true!(read(&changed).is_err())
			.with_failure_message(|| format!("accepted {target:?}"))?;
	}
	Ok(())
}

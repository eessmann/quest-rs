use super::*;
use quest_language::{
	SourceId, SourceSnapshot,
	qasm::{self, ExportLimits},
	ssa::Captures,
	syntax,
};

#[gtest]
fn checked_quarter_turn_has_a_lossless_literal() -> Result<()> {
	let mut b = ProgramBuilder::new()?;
	let q = b.qubit("q", 1)?;
	let angle = b.angle(Angle::pi(1, 4)?)?;
	b.gate(GateKind::Rz, &[angle], &[q])?;
	let (built, _) = b.into_invocation(CompileLimits::default())?;
	#[cfg(feature = "macros")]
	let emitted = crate::__macro_support::invoke! {qubit q;rz(${Angle::pi(1,4)?}) q;}?;
	for caller in [
		built,
		#[cfg(feature = "macros")]
		emitted,
	] {
		let original = caller.original();
		let limits = ExportLimits::default();
		verify_true!(qasm::export_syntax(original.syntax(), limits).is_err())?;
		let text = original.export_source(limits)?;
		let source = SourceSnapshot::new(SourceId::new(1), "rotation.qasm", text);
		let tokens = syntax::lex(&source, syntax::ParseLimits::default())?;
		let template = crate::structured::source::Template::load(
			&tokens,
			quest_language::SourceMap::try_from(vec![source])?,
			vec![],
		)?;
		let imported = template.bind(&Captures::default(), &[])?;
		let entry = imported.verified().runnable().or_fail()?;
		let limits = InterpreterLimits::default();
		let dispatch = direct::prepared::prepare_dispatch(entry, limits)?;
		let (_, events) = compare_runs(entry, &dispatch, &RunInputs::default(), limits)?;
		verify_eq!(
			events,
			[Event::Gate(
				GateKind::Rz,
				vec![std::f64::consts::FRAC_PI_4.to_bits()],
				vec![0],
				vec![],
				false
			)]
		)?;
	}
	Ok(())
}

#[cfg(feature = "macros")]
#[gtest]
fn pruning_the_executable_keeps_the_original_imports_for_interchange() -> Result<()> {
	use crate::{__macro_support::invoke, classical::OptimizationLimits};
	let leaf = invoke! {gate pulse(t) a { rz(t) a; }}?;
	let row = leaf
		.verified()
		.program()
		.routines
		.iter()
		.find(|row| row.name == "pulse")
		.or_fail()?;
	let import = leaf.original().routine::<Unitary>(row.id)?;
	let caller = invoke! {
	routine unused(t)[1] = ${import.clone()};
	gate forgotten a { h a; }
	qubit q;
	if(false){ unused(${Angle::pi(1,4)?}) q; }
	}?;
	let text = caller.original().export_source(ExportLimits::default())?;
	verify_true!(text.contains("gate unused") && text.contains("forgotten"))?;
	let (pruned, report) = caller.optimize_classical(OptimizationLimits::default())?;
	verify_gt!(report.unreachable_blocks_removed, 0)?;
	verify_eq!(
		pruned.original().export_source(ExportLimits::default())?,
		text
	)?;
	let weak: Routine<Numerical> = import.into();
	let forbidden =
		invoke! { routine removed(t)[1] = ${weak}; gate unused a { h a; } qubit q; x q; }?;
	let (pruned, report) = forbidden.optimize_classical(OptimizationLimits::default())?;
	verify_gt!(report.unreachable_blocks_removed, 0)?;
	let error = pruned
		.original()
		.export_source(ExportLimits::default())
		.err()
		.or_fail()?;
	verify_true!(error.message.contains("removed") && error.message.contains("numerical"))
}

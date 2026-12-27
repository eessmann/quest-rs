use googletest::{Result, prelude::*};
use quest_language::qasm::{ExportLimits, ImportLimits, StandardLibrary, export, import};
use quest_language::{SourceId, SourceSnapshot, semantic::CompileLimits};
use std::collections::BTreeMap;
#[path = "qasm_support/mod.rs"]
mod support;

#[gtest]
fn admitted_import_export_import_preserves_definitions_and_control() -> Result<()> {
	let source = SourceSnapshot::new(
		SourceId::new(1),
		"root.qasm",
		r#"
OPENQASM 3.1;
include "stdgates.inc";
qubit[2] q;
output bit result;
gate local(a) t { gphase(a/2); ry(a) t; }
int[8] value = 0;
for int[8] i in [0:2] { value += 1; }
while (value > 0) { value -= 1; }
if (value == 0) { local(pi/3) q[0]; } else { reset q[0]; }
switch (value) { case 0 { CX q[0], q[1]; } default { barrier q; } }
result = measure q[1];
"#,
	);
	let first = import(
		source,
		&mut StandardLibrary::new(SourceId::new(10)),
		ImportLimits::default(),
		CompileLimits::default(),
	)?;
	let text = export(&first, ExportLimits::default())?;
	expect_true!(text.contains("include \"stdgates.inc\";"));
	expect_true!(text.contains("gate local"));
	let second = import(
		SourceSnapshot::new(SourceId::new(2), "again.qasm", text.clone()),
		&mut StandardLibrary::new(SourceId::new(20)),
		ImportLimits::default(),
		CompileLimits::default(),
	)?;
	expect_eq!(
		support::normalize(first.typed().syntax().clone()),
		support::normalize(second.typed().syntax().clone())
	);
	expect_eq!(export(&second, ExportLimits::default())?, text);
	first.into_typed().into_ssa()?;
	second.into_typed().into_ssa()?;
	Ok(())
}

#[gtest]
fn semantic_errors_own_their_source_after_resolver_drops() -> Result<()> {
	let error = import(
		SourceSnapshot::new(SourceId::new(1), "bad.qasm", "qubit q; unknown q;"),
		&mut quest_language::qasm::NoIncludes,
		ImportLimits::default(),
		CompileLimits::default(),
	)
	.err()
	.ok_or_else(|| std::io::Error::other("unknown gate must fail admission"))?;
	expect_eq!(error.stage, quest_language::Stage::Admission);
	expect_true!(matches!(
		error.cause,
		quest_language::DiagnosticCause::LanguageFailure {
			kind: quest_language::diagnostic::LanguageFailureKind::UnknownSymbol,
			..
		}
	));
	expect_eq!(error.sources.iter().count(), 1);
	error.validate_sources()?;
	Ok(())
}

#[gtest]
fn semantic_resource_diagnostics_preserve_exact_usage() -> Result<()> {
	let error = import(
		SourceSnapshot::new(SourceId::new(1), "budget.qasm", "qubit[2] q;"),
		&mut quest_language::qasm::NoIncludes,
		ImportLimits::default(),
		CompileLimits {
			qubits: 1,
			..CompileLimits::default()
		},
	)
	.err()
	.ok_or_else(|| std::io::Error::other("qubit budget must fail"))?;
	expect_eq!(
		error.cause,
		quest_language::DiagnosticCause::ResourceLimit(quest_language::diagnostic::ResourceUsage {
			resource: quest_language::diagnostic::ResourceKind::Qubits,
			requested: 2,
			limit: 1
		})
	);
	error.validate_sources()?;
	Ok(())
}

struct Resolver(BTreeMap<String, SourceSnapshot>);
impl quest_language::qasm::IncludeResolver for Resolver {
	fn resolve(
		&mut self,
		_: &SourceSnapshot,
		path: &str,
	) -> std::result::Result<SourceSnapshot, quest_language::qasm::ResolveError> {
		self.0
			.get(path)
			.cloned()
			.ok_or_else(|| quest_language::qasm::ResolveError::new("not supplied"))
	}
}

#[gtest]
fn semantic_include_failure_owns_label_and_expansion_trace() -> Result<()> {
	let root = SourceSnapshot::new(SourceId::new(1), "root.qasm", "include \"bad.inc\";");
	let included = SourceSnapshot::new(SourceId::new(2), "bad.inc", "qubit q; missing q;");
	let mut resolver = Resolver(BTreeMap::from([("bad.inc".into(), included)]));
	let error = import(
		root,
		&mut resolver,
		ImportLimits::default(),
		CompileLimits::default(),
	)
	.unwrap_err();
	drop(resolver);
	expect_eq!(error.sources.iter().count(), 2);
	expect_eq!(error.labels.len(), 1);
	expect_eq!(error.provenance.trace.len(), 1);
	expect_eq!(
		error.provenance.trace[0].kind,
		quest_language::diagnostic::TraceKind::Include
	);
	error.validate_sources()?;
	#[cfg(feature = "codespan-reporting")]
	{
		let rendered = quest_language::diagnostic::render_plain(&error)?;
		expect_true!(rendered.contains("root.qasm"));
		expect_true!(rendered.contains("bad.inc"));
	}
	Ok(())
}

fn rejected_gate(source: &str, expression: &str) -> Result<()> {
	let diagnostic = import(
		SourceSnapshot::new(SourceId::new(1), "gate.qasm", source),
		&mut quest_language::qasm::NoIncludes,
		ImportLimits::default(),
		CompileLimits::default(),
	)
	.err()
	.or_fail()?;
	verify_eq!(diagnostic.stage, quest_language::Stage::Admission)?;
	verify_true!(matches!(
		diagnostic.cause,
		quest_language::DiagnosticCause::InvalidControlFlow { .. }
	))?;
	let span = diagnostic.occurrence.or_fail()?;
	verify_eq!(span.range().start, source.find(expression).or_fail()?)?;
	verify_true!(expression.starts_with(diagnostic.sources.slice(span)?))
}

#[gtest]
fn gate_branches_require_known_conditions_even_in_unused_definitions_and_dead_arms() -> Result<()> {
	rejected_gate("gate unused(a) q { if (a > 0.0) { x q; } }", "a > 0.0")?;
	rejected_gate(
		"gate outer(a) q { if (true) { h q; } else { if (a < 1.0) { x q; } } }",
		"a < 1.0",
	)
}

#[gtest]
fn gate_control_flow_must_resolve_to_a_finite_path() -> Result<()> {
	rejected_gate(
		"gate delay_gate(a) q { while (a > 0.0) { x q; break; } }",
		"a > 0.0",
	)?;
	rejected_gate(
		"gate choose(a) q { switch (int(a)) { case 1 { x q; } } }",
		"int",
	)?;
	rejected_gate("gate forever q { while (true) { x q; } }", "true")?;
	rejected_gate("gate spin q { while (1 < 2) { continue; } }", "1")?;
	import(
		SourceSnapshot::new(
			SourceId::new(1),
			"gate.qasm",
			"gate once q { while (2 < 1) { x q; } while (true) { switch (1 + 1) { case 2 { h q; break; } default { continue; } } } } qubit q; once q;",
		),
		&mut quest_language::qasm::NoIncludes,
		ImportLimits::default(),
		CompileLimits::default(),
	)?;
	Ok(())
}

#[gtest]
fn every_gate_power_factor_must_be_known_before_repetition_or_cancellation() -> Result<()> {
	rejected_gate("gate turn(a) q { pow(0) @ pow(int(a)) @ x q; }", "int(a)")?;
	rejected_gate(
		"gate inner q { h q; } gate outer(a) q { if (false) { pow(uint(a)) @ inner q; } }",
		"uint(a)",
	)
}

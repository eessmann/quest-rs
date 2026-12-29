# Documentation

Start with the [user guide](book/src/index.md) for the supported language,
runtime, optimization and QSP/QSVT interfaces. Runnable examples and integration
tests supply the guide's code snippets.

| Topic | Entry point |
| --- | --- |
| Installation and native dependencies | [Build instructions](../README.md#build) |
| Grace Hopper with manual/Spack dependencies | [Grace Hopper setup](grace-hopper.md) |
| Public interfaces and examples | [Interface matrix](book/src/interfaces.md) |
| Compiler design and migration | [Checked programs and effects](adr/0039-carry-checked-facts-to-their-consumers.md) and [the SSA migration plan](adr/0033-passes-work-on-sections-and-region-types-retire-last.md#order) |
| Backend ownership, initial states and portable gates | [Who owns the state](adr/0041-prepare-gate-circuits-for-the-actual-deployment.md#the-backend-owns-the-quantum-state), [initialisation tests](testing-plan.md#test-state-ownership) and [migration checks](adr/0033-passes-work-on-sections-and-region-types-retire-last.md#carry-the-checks-through-the-migration) |
| Domain import migration guide | [Domain import migration](domain-import-migration.md) |
| Beam scheduling and crate domains | [ADR 0023](adr/0023-schedule-bounded-beam-search-and-organize-crate-domains.md) |
| Workspace crate layout and thin-wrapper folds | [ADR 0024](adr/0024-group-workspace-crates-and-fold-thin-wrappers.md) |
| Bounded library substitutions and `quest-mathcore` graduation | [ADR 0025](adr/0025-adopt-bounded-workspace-libraries-and-graduate-quest-mathcore.md) |
| Register ownership and execution | [Runtime guide](book/src/runtime.md) |
| Distributed jobs | [Decision](adr/0042-scope-each-distributed-job-to-one-rank-group.md), [caller migration](distributed-job-migration.md) and [checks](testing-plan.md#test-distributed-jobs) |
| Structured OpenQASM programs | [Language guide](book/src/language.md) |
| Circuit transformations and certificates | [Optimization guide](book/src/optimization.md) |
| Polynomial preparation, QSP and QSVT | [Numerical guide](book/src/numerical-polynomials.md) |
| Phase conventions | [Phase semantics](phase-semantics.md) |
| OpenQASM sources and licensing | [OpenQASM provenance](openqasm-provenance.md) |
| Development and validation commands | [Contributing](../CONTRIBUTING.md) |
| Property tests and bounded Kani proofs | [Testing decision](adr/0040-prefer-property-tests-and-bounded-kani-proofs.md) and [workspace plan](testing-plan.md) |
| Platform checks, migrations and measurements | [Verification index](verification/README.md) |
| Independent C++ numerical comparisons | [Reference benchmarks](../benchmarks/reference/README.md) |

The crate READMEs provide API-specific examples. Build the HTML guide with
`mdbook build docs/book` and Rust API documentation with `cargo doc`; see
[documentation validation](book/src/validation.md) for requirements.

# Verify reachable requirements and prepare target recipes

Keep the consuming compiler stages portable. Finite regions and structured
programs check Rust sizes, operand shapes and ordering. QuEST preparation
owns native index limits, resource admission, numerical stamps and native
gate recipes. A different target may lower the same action differently.

## Considered options

- A separate public target-lowering stage would allow a caller to inspect a
  target plan before preparation. Existing preparation already needs the
  environment, control profiles and admission ledger to choose usable
  resources. A second public stage would split ownership of those checks.
- Optional methods returning `None` at dispatch allow an earlier effect to
  execute before the interpreter discovers missing support. Separate flags
  can disagree with the methods. Typed handler registration gives the
  interpreter one source of evidence about support.
- Rejecting every program containing an unsupported definition would also
  reject unused library definitions. Checking only the branch taken would
  require running the program to discover its requirements.

## Consequences

The verifier folds requirements over reachable edges of the call graph
once per snapshot. Both outcomes of a conditional count. All calls still
participate in recursion and frame checks. The interpreter checks handlers
before effects. [ADR 0027](0027-a-failed-run-leaves-the-register-indeterminate.md)
supersedes the completed prefix guarantee for runtime operand and backend
failures. The associated constants make `QuantumBackend` a static dispatch
interface. All adapters migrate together.

The portable action resolves the adjoint before QuEST selects primitives.
Finite operations and static SSA lanes retain recipes in admitted slots.
Shared oracle bodies retain both directions and bind the inherited negative
control count at each call. The same recipe expands the calls for execution
and supplies the count for costing. Independent complex-amplitude tests
remain the check on the phase convention.

Prepared IDs are local to a verified snapshot and its typed capture values.
Native runs also check the environment, register and numerical stamp. This
decision leaves sharing across publications and optimizer scoring policy open.

Decided in [Which guarantees belong to the portable circuit and backend interfaces?](https://github.com/eessmann/quest-rs/issues/67).

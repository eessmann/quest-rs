# Keep logical work separate from target forecasts

A logical U counts once. QuEST emits four calls, or ten under one
negative control. An identity also counts once and emits no calls.
An optimizer that equates those units can choose a slower circuit.

## Decision

Keep portable numerical fusion and its before/after logical estimates.
For a named deployment, the target builds a forecast from a plan and
owns comparison. Its profile selects exactly one objective. QuEST
recipes provide the native counts. The dependency DAG supplies the
Clifford+T tuple. Both objectives retain the ordered communication
trace when MPI traffic is opaque. A changed trace blocks publication
even if the known component improves.

Native V2 charges preparation once and weights per-run work by an exact
positive expected execution count. Its integer weights are explicit so
experiments can reproduce a policy. Clifford+T V2 prefers lower T-depth
after T count and before multi-qubit gate count. See the
[objective definitions](../book/src/optimization.md#choosing-what-to-count)
for units, defaults and comparison rules.

## Considered options

- Renaming the portable estimate alone leaves two independent sources of
  native counts and allows inactive all-zero objectives in comparisons.
- A public scoring trait would add another admission and comparison
  boundary. With one native backend, the target can validate concrete
  forecasts and reject mismatched deployment facts and weights directly.
- Calibrating a universal policy from one benchmark would hide hardware
  dependence. The [QFT experiment](../verification/2026-09-28-optimization-roadmap-results.md)
  found opposite CPU and GPU timing effects from one fusion decision.

## Consequences

The public estimate, fusion report, profiles and expected execution
accessor change together. Existing callers migrate in the same change.
Historical measurements retain their original policy. Replay of the
old objective requires the corresponding revision.

Numerical rounding, exact equivalence and resource admission remain
independent checks. Structural scoring charges only explicit operations.
The native score predicts relative work. Timing claims require measured
runs on the intended deployment.

Decided in [What does the optimizer count for a backend?](https://github.com/eessmann/quest-rs/issues/68).

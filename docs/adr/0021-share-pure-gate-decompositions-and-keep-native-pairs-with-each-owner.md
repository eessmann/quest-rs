# Share pure gate decompositions and keep native pairs with each owner

A sweep can change one angle while keeping many gates and matrices.
Reusing a prepared request by lane alone could apply an earlier angle.
Reusing a native handle across owners would also tie their environments,
numerical policy, reservations and collective teardown together.

## Decision

Give each dispatch publication its own identity. Clones preserve it.
Keep occurrence order, wires and control signs with each request.
A caller may lend a bounded library of immutable QuEST decompositions
keyed by the resolved action and its exact parameter bits. Each owner
deduplicates private misses. A global cache would obscure who pays
for growth and when storage can be released.

Keep the [admission walk](0014-prepared-owners-walk-their-plan-once-into-ledger-requests.md)
and [run stamp](0005-prepared-owners-share-retained-memory-and-run-identity-not-execution-cost.md)
per owner. Signed matrix descriptors share a forward and adjoint pair
only for the same retained storage and evidence when QuEST receives
controls separately. Embedding different controls changes the matrix.

## Consequences

A full library still serves hits. Its index costs memory even with one
user. A failed preparation can publish useful pure entries. Owners can
outlive the library and run without a lookup. Each rank can populate its
own library because the [collective step](0006-the-collective-step-is-closure-scoped.md)
agrees on address-independent semantics and the physical allocation
schedule before commit.

This extends [target recipes](0019-verify-reachable-requirements-and-prepare-target-recipes.md).
[Native V2](0020-keep-logical-work-separate-from-target-forecasts.md)
charges matrix payload once per physical pair and execution at every use.
[Independent amplitude checks](0002-independent-verifiers-are-deliberate-duplication.md)
remain necessary even when forecasts agree with the preparation report.

Decided in [How far can prepared resource reuse safely extend?](https://github.com/eessmann/quest-rs/issues/69).

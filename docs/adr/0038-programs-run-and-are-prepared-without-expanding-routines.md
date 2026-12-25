# Programs run and are prepared without expanding routines

A call to a `gate` today copies every gate of its body, with modifiers applied, before running any of them. MPI preparation goes further: it flattens the whole program into one list and charges 4,096 bytes plus 256 per qubit for each gate. A long repeated **routine**, such as a Trotter formula, would fill memory either way. We run and prepare routines as they are written.

## Decision

- **The interpreter walks the program.** At a call it goes into the routine with the call's adjoint flag, repeat count and controls. An adjoint walks the body backwards. A **conjugation** passes controls only to its middle ([ADR 0030](0030-reusable-circuits-are-routines-of-three-kinds.md)). Memory depends on how deeply calls are nested, not on how many gates run.
- **No copy is needed first.** The copy lets a classical failure stop a call before its first gate. Unitary and numerical routines have no run-time branches, and any arithmetic that can fail runs in the caller. So nothing inside them can fail for a classical reason.
- **One walk for every backend,** including programs optimised for a target. Native kernels are taken at the calls they are registered for ([ADR 0037](0037-qsvt-is-built-from-ordinary-routines.md)).
- **Each routine is prepared once per control profile.** The profile is the ordered list of control signs, which can change what QuEST stores. Every call with that profile shares the result. Preparation still walks the plan once and allocates nothing until it is admitted ([ADR 0014](0014-prepared-owners-walk-their-plan-once-into-ledger-requests.md)).
- **MPI runs the same way.** Every rank walks the same program, and the flattened copy goes.
- **Ranks compare one digest of the program,** when it is prepared. It covers every routine by content, a **streamed body** by its admitted digest and a **native-only body** by its record digest, which all ranks share. Later runs compare only which prepared program and register are used, as today.

## Considered Options

- **Lower every program to a flat list for the target.** It is the simplest thing to run, but its size is the length of the run.
- **Flatten short routines and walk long ones.** There would be two ways to run a program, and one would be used less and tested less.
- **Prepare at each call.** A routine called a million times would be looked up a million times.
- **Let each rank compare only its own part.** Two ranks could then run different programs without noticing.

## Consequences

- In a throwaway model, 400 random nested programs were walked directly. All matched their definitions to 6e-15, holding at most four levels of calls. One visit per routine and control profile found exactly the native resources each run used, in all 400.
- Two gates repeated a million times need three routine visits to prepare.
- Programs that measure still cannot run under MPI. This decision does not change that.

Decided in [How do programs run and get prepared without expanding routines?](https://github.com/eessmann/quest-rs/issues/134).

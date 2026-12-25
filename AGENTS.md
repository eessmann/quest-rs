# quest-rs Agent Guidelines

## Return Values and Ownership

Return everything a function produces by value: use a tuple or named struct for multiple values, and carry any partial results a caller needs after failure inside the error type. Do not use out-parameters. A `&mut` parameter is strictly for state the caller already owns and the function updates (such as a work budget, register, collective step, or writer); it must not exist solely to carry a result back. The sole exception is a signature fixed by a foreign interface or an external trait.

## Context Pointers

- Coding standards, workspace checks, build environments, and commit/PR conventions: read `CONTRIBUTING.md` before changing code or running validation.
- Canonical domain terminology: read `GLOSSARY.md` whenever naming types, modules, docs, or specs, and follow its `_Avoid_` lists.
- Architecture decisions and invariants (including ADR 0001 no compatibility shims and ADR 0002 independent verifiers): consult `docs/adr/` before changing crate boundaries, verification, preparation, or optimization contracts.

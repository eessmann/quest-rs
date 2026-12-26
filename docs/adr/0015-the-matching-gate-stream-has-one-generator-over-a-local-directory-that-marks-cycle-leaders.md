# The matching gate stream has one generator over a local directory that marks cycle leaders

A matching encoding's gate stream is generated in exactly one place, from a **matching directory**: an open trait whose adapters answer record lookups by source, by destination and in source order. Each record the directory yields in order says whether it **leads its cycle**, so the generator walks every cycle once, from its leader, and costs O(ΣL) lookups. The trait stays open, because admission checks every claim the stream relies on before any gate is emitted:
- each walk from a claimed leader closes, and every member exceeds its leader;
- `reverse(forward(x)) == x` along each walk;
- each colour's walks visit exactly its records;
- every record lies in the header's domain, and the records' count and digest match the header.

The stream is verified against the direct matching kernel, never against a second copy of itself (ADR-0002). [ADR 0037](0037-qsvt-is-built-from-ordinary-routines.md) replaces that kernel with a comparison against the source matrix and the native kernel.

## Considered Options

- **Two generators**, an in-memory one over the matching plan and one over the directory, tested against each other. That is the duplication ADR-0002 rules out: they were bit-for-bit identical, so the test proved nothing about either.
- **A directory that hides leader status**, so the generator walks the whole cycle from every member to find its minimum: O(ΣL²) lookups. A shift-like colour is one cycle as long as the system, so N = 65,536 costs about 8.6·10⁹ lookups per pass. At the time, a degree-d QSVT transform replayed its source 2d times. The standard schedule now shares d queries across both response states.
- **Stopping each walk at the first smaller member.** It is still quadratic for ascending cycles, which is exactly the shift-like case.
- **A visited set inside the generator.** It breaks the generator's constant workspace, and on MPI each rank would need state the size of the whole encoding.
- **An MPI directory for loaded matchings**, so a persisted matching could be replayed gate by gate across ranks. Every lookup was a broadcast, and only tests used it. Fused native preparation is the production path.

## Consequences

- Every directory is local. Nothing in the stream accounts communication, and a loaded matching reaches native execution only through fused preparation.
- A directory that computes its records on demand marks its leaders the same way. For one whose cycles are all fixed points or transpositions, a record leads iff its source is at most its destination.
- Leader status belongs to the traversal, not to the frozen matching record, so the record's ten-word encoding is unchanged (ADR-0007).

Decided in [Matching gate stream: one generator behind MatchingResource](https://github.com/eessmann/quest-rs/issues/13).

# Stored and streamed histories share one temporal layout

A stored history and a streamed history are built from one admitted temporal grid (horizon, slab count, order) and share one temporal layout. The same code gives both histories, and every consumer, their node block ranges, node times, sides, quadrature weights, final node and interpolation weights. One temporal order table also gives both their Lobatto nodes, weights and slab stiffness. The layout is the "same data" that ADR-0002 lets several stages share: before this decision it existed in four copies (the stored history's DG element, the streamed history's arrays, and two observation modules that decoded it back out of agreement words), and consumers sliced history vectors by hand at nine sites. The stored history still checks the streamed one, but only where the two genuinely differ: global triplet assembly of the whole operator versus row-by-row generation with ordinals, over separate dynamics interfaces.

The layout's own independent check is analytic rather than a second copy. Tests check its nodes and weights against the known Lobatto values and against quadrature exactness, and check the final node against the classical reference.

## Considered Options

- **A layout trait with the stored and streamed histories as adapters**, each computing node times and weights itself, plus an agreement test. The index, final-node, interpolation and agreement-word queries would still be shared provided methods, so only times and weights would stay separate. The seam's two adapters must never differ, so nothing varies across it.
- **One layout value for consumers, with the stored history keeping its own arithmetic** and being tested against that value. This keeps two copies of the temporal Lobatto data and the slab stiffness that are only tested against each other, which ADR-0002 says is not verification. It also leaves the stored history's per-node time and weight arrays in place.

## Consequences

- A bug in the layout or the temporal order table appears in both histories, so the stored-versus-streamed comparison cannot catch it. Only the analytic layout tests and the classical-reference comparison of the final node can.
- Agreement words are derived from the layout and are never decoded. Code compares layouts by value; words cross ranks only as common input.

Decided in [Temporal layout for stored and streamed histories](https://github.com/eessmann/quest-rs/issues/10).

# Lift readouts keep their own provenance

The KvN lift and the Carleman lift read out different things:
- **KvN** gives an **ensemble expectation**: a physical quantity's expectation over the transported sampled ensemble, conditional on the temporal node. Its error is resolution, regularization and the ensemble-to-trajectory bias.
- **Carleman** gives **moment recovery**: the physical coordinates and second moments, recovered from the lift's low-degree coordinates. Its error is truncation, so every Carleman readout carries its truncation status, and it is marked certified only when a truncation certificate exists.

So a lift readout is one of two variants, each with its own fields and provenance. No struct ever puts a KvN number and a Carleman number into the same field. Before this decision, the paired comparison did exactly that: one `coordinate_mean` and one `energy` field, filled by either lift. Callers that compare the two lifts compare the variants explicitly, against the classical reference of the same initial ensemble.

The same applies to coordinate observables read against a quantum state. A coordinate observable's meaning depends on the consumer that reads it:
- a **linear reduction** (Σ wᵢzᵢ) of the Carleman degree-one coordinates is moment recovery;
- a **Born-rule reduction** (Σ wᵢ|zᵢ|²) of the same coordinates is a conditional population, xₖ²/‖x‖², not recovery;
- KvN observables are meaningful only under the Born rule.

The observables stay consumer-neutral, and each constructor states which consumer gives it its physical meaning.

## Considered Options

- **One shared physical-readout struct** (time, coordinate means, energy, optional probability) filled by both lifts. It made the two lifts look interchangeable. A reader could compare a KvN ensemble mean with a Carleman trajectory recovery without seeing that one carries an ensemble bias and the other a truncation error.
- **Observables tied to one consumer** (separate linear and Born-rule observable traits). It would split the open coordinate-observable trait (ADR-0012) into two. Yet the same Carleman degree-one selection is legitimately read both ways: linearly for recovery, and by the Born rule as a resource-counting population.

## Consequences

- Reports and the paired-history schema carry a tagged readout variant, so a change to either lift's readout changes only its own variant.
- Nothing in the type system stops a caller from passing a KvN observable to a linear reduction. Only the constructors' documentation and the readout variants guard that pairing.

Decided in [Lift: KvN and Carleman as two adapters](https://github.com/eessmann/quest-rs/issues/14).

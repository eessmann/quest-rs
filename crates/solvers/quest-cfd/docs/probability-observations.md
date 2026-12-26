# Probability-weighted KvN observations and sampling costs

`PreparedHistoryInverse::reduce_probability_observable` reads the rank-owned
native register in admitted chunks. It retains every failure, color, response,
control and padding amplitude. Only successful logical history amplitudes reach
the coordinate observable. `reduce_observable` reads a linear functional of the
same amplitudes instead.

For returned native amplitudes `z`, selected logical coordinates `S`, diagonal
values `g_i`, and inverse physical scale `s=||b||/(c alpha)`, the new report records

```
P_total = sum all |z_i|²
P_inverse_raw = sum successful logical |z_i|²
P_selected_raw = sum selected successful logical |z_i|²
M1 = sum selected g_i |z_i|²
M2 = sum selected g_i² |z_i|²
conditional expectation = M1/P_selected_raw
conditional variance = sum selected (g_i-expectation)² |z_i|² / P_selected_raw
physical quadratic functional = s² M1
physical selected squared norm = s² P_selected_raw
```

The two reported success probabilities divide their raw mass by `P_total`;
`selected_probability_given_inverse` instead divides by `P_inverse_raw`.
`total_probability_mass` exposes register normalization drift. An empty selected
sector has no conditional expectation or variance. The variance uses a second
centered pass. All moments, norms and final physical scalings must be finite.
These are binary64 simulator reductions, not certified numerical error bounds.
Physical scaling assumes the supplied register is the relevant inverse output;
the reducer does not establish that provenance for arbitrary caller-written states.

The observable is any
[`CoordinateObservable`](../src/readout/coordinate_values.rs): a real value, or `None` for an
unselected coordinate, at each coordinate of one temporal node block. The reducer maps
each history index through the temporal layout, so an observable never sees one. It
declares its range, its query costs and the part of its query work that decides
selection, and derives an identity from its data. Each call admits those declarations,
and every rank must pass the same ones. The report echoes the identity.

An observable must be deterministic and must never call MPI. Both passes query it in
the same order, including zero-amplitude successful coordinates. An allocation-free
replay digest detects changes, but does not prove what the values mean. Every selected
value must lie in the declared range. One rank's error agrees at the next common chunk
boundary before any rank advances; a panic aborts the MPI job.

## Physical time and full-coordinate kinetic energy

`HistoryProjection::CoefficientProjection` is explicitly an algebraic history
projection with no physical-time claim. `HistoryProjection::TemporalNode` instead
holds a `TemporalNode` of the history's temporal layout. Current DG1 and DG2
histories store nodal coefficients, so selecting one complete node block recovers
its configuration amplitude directly. At a slab interface, the preceding right
trace and following left trace remain distinct temporal nodes at the same time.
A temporal node describes a nodal trace. The separate
[temporal interpolation encoding](temporal-observations.md) implements the
coherent linear combination, including interference between temporal coefficients.
The [composed CPU/MPI observation](distributed-temporal-observation.md) performs
inverse-workspace selection, coherent interpolation and this reducer in the
required order, with joint probabilities relative to the original register.

The node reports its quadrature weight, but an instantaneous
conditional expectation does not multiply by it. Likewise, a coefficient projection
is not a time-integrated observable average. Prepared owners retain and charge
their history's temporal layout, and reject a node of any other layout.

`KvnKineticEnergy::new` requires one configuration axis for every independent
coordinate of the supplied physical model. It rejects a model whose energy is not
half the sum of its squared coordinates, such as one with an affine velocity lift.
It returns the diagonal `g(a)=0.5*sum_i a_i²`, with fixed scalar scratch and no
configuration-wide table. This is integrated kinetic energy, not volume-normalized
mean energy. The resulting readout is the **conditional KvN ensemble expectation**
of kinetic energy, not the kinetic energy of the ensemble mean or a deterministic
trajectory. The constructor inherits numerical chart whitening. All actual axis nodes are inspected to bound
rounded scalar evaluations. Construction work is admitted by the constructor, and
retained grid bytes and per-query work are declared as `QueryCosts`.

A typical consumer constructs the energy before discarding its bounded physical
reference, selects an exact temporal node, and supplies:

```rust,ignore
let energy = KvnKineticEnergy::new(&grid, &flow, recipe_limits)?;
let request = ProbabilityReadoutRequest {
    projection: HistoryProjection::TemporalNode(history.layout().final_node()),
    limits: ProbabilityReadoutLimits::default(),
};
let observed = prepared.reduce_probability_observable(&state, request, &energy)?;
```

The complete nonlinear five-coordinate `kvn_recipe_collective` test uses this
consumer on the existing 243-configuration/486-history smoke. It is a circuit
and observable-semantics test, not resolved PDE or distribution convergence.

## Conditional sampling estimate

`plan_sampling(&request, range)` requires a finite observable range `[A,B]`, which a
caller with an observable takes from `observable.range()`, statistical absolute
error `epsilon>0`, failure probability `0<delta<1`, and a strictly positive
caller-supported lower bound `p_min` on the **joint** inverse and selected-projector
success probability. Nonempty evidence provenance is mandatory. The planner never
uses a simulator probability as a certificate and does not verify the caller's
range or probability premise. Fresh complete circuit repetitions must be i.i.d.

For the first `N` selected outcomes, Hoeffding's bounded-variable inequality gives
`P(|mean-E[g|]>=epsilon) <= 2 exp(-2 N epsilon²/(B-A)²)`. We assign half of `delta`
to this event and choose

```
N >= (B-A)² ln(4/delta)/(2 epsilon²), at least one selected shot.
```

This is the two-sided specialization of the bounded-independent-variable result
in [Hoeffding (1963), Probability Inequalities for Sums of Bounded Random Variables](https://www.cs.rpi.edu/academics/courses/spring06/random/hoefding.pdf),
[original publication](https://doi.org/10.1080/01621459.1963.10500830).

For `M` attempted shots and actual success probability `p>=p_min`, the success
count `X` is binomial with mean `mu=M*p`. An elementary exponential-moment bound
gives `P(X<=mu/2)<=exp(-mu/8)`: choose `t=ln 2` in Markov's inequality for
`exp(-t X)` and use `1+x<=exp(x)` and `ln 2<=3/4`. Therefore it suffices to require

```
M*p_min >= max(2N, 8 ln(2/delta)).
```

Then the probability of collecting fewer than `N` successes is at most `delta/2`.
The union bound gives total failure at most `delta`. This is our conservative
finite-sample Bernoulli specialization of the exponential-moment method associated
with [Chernoff's original report](https://statistics.stanford.edu/technical-reports/measure-asymptotic-efficiency-tests-hypothesis-based-sum-observations).
The first `N` success values have the conditional distribution independently of
how many unsuccessful trials precede them; failed attempts are not usable samples.

Arithmetic, logarithms and upper ceilings use outward intervals. Counts above
`2^53` reject, including a ceiling crossing that boundary; allowed binary64-to-integer
conversions are exact. Explicit selected and attempted shot limits also apply.
A constant observable conservatively asks for one selected shot. The estimate
executes no quantum measurement and establishes no stationarity, physical
convergence or deterministic-limit accuracy.

Statistical `epsilon` excludes fixed preparation, polynomial, physical,
configuration, temporal and floating-point biases. `systematic_bias_bound=None`
keeps their total unknown. A caller may separately supply a nonnegative bound,
which is added outward to statistical epsilon and remains a caller premise. It
must bound this **conditional normalized observable**, including postselection
amplification and the initial-ensemble to physical-target discrepancy. A raw
amplitude-error bound alone cannot serve as that bias bound.

`sampling_cost` charges one fresh coherent preparation and one complete inverse
per attempt. It counts the matching queries in the prepared schedule (d at
degree d) and multiplies them, the preparation gate count and the measured
register width by the number of attempts. It charges decoding plus the
observable’s `selection_work` on **every attempt** and the whole `query_work`
on the first N selected outcomes. These are estimates of repeated
circuits, not actual measurement records or free oracle calls. Matching-oracle
execution/compilation has its own resource receipt; it is not an elementary gate.
Thus the returned counters do not establish complete elementary-gate or end-to-end
CFD sampling costs. The pure planner alone counts shots, not gates.

## Admission and limits of this substage

Local admission of a readout covers both full amplitude passes, conservative observable queries and
all fixed/control reductions. It charges the observable's retained and query bytes, two
chunk buffers and fixed scalar scratch before native reads; the existing complete
native-cap plus external-owner rank/node admission remains in force. A temporary
external reservation protects this payload during both passes. Transport bounds
cover logical control packets, not MPI internal protocol or allocator metadata.
No global state, diagonal table or sampled-outcome array is allocated.

Focused tests cover known finite distributions with nonzero failure/padding/control
branches, rescaled unnormalized registers, changing observables, rejected range/identity/
time semantics and one-less work/transport/byte budgets at MPI 1/2/4 and split
communicators. Independent full-chart energy evaluations cover both the five-coordinate
periodic fixture and a full BDM2 box. This closes a diagonal KvN observation and
conditional sampling-cost substage. Prepared bounded physical observables and the
composed inverse/time simulation have their own linked contracts. This reducer
does not execute an experimental measurement campaign or construct general coherent
pressure/traction value oracles.

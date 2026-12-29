# quest-rs

A Rust workspace that drives the QuEST quantum simulator, single-process or across MPI ranks. It also builds QSP/QSVT matching and CFD on top of it.

## Distributed jobs

These terms describe the [distributed job design](docs/adr/0042-scope-each-distributed-job-to-one-rank-group.md).
The [migration plan](docs/distributed-job-migration.md) lists the interfaces being replaced.

**Rank group**:
The ranks assigned to one simulation, either the whole MPI world or a subgroup chosen before QuEST starts. Each group has its own order of **collective steps**.

**Distributed job**:
One scoped invocation of the same **driver** on every rank of a **rank group**. The runtime owns the group's environment, collective resources and teardown for the duration of the invocation.
_Avoid_: session, worker pool

**Driver**:
The caller's function that requests the group's work. Each rank runs its own copy and chooses the next call from outcomes shared by the group.

**Local readout**:
A requested, bounded copy of this rank's part of a backend result, with its global offset. The backend supplies the mapping. Other ranks need no copy.

## Collective steps

**Collective step**:
One operation the runtime coordinates for all participating ranks. It ends in a **rejection** on every rank or crosses its **commit point** on every rank. Divergence causes a **job abort**.
_Avoid_: collective operation (clashes with MPI's own collectives), protocol

**Handshake**:
The check at the start of a **collective step** that every rank presents the same **operation identity**. A mismatch means the ranks' program order has diverged, so it ends in a **job abort**.
_Avoid_: begin, preflight

**Operation identity**:
What a **handshake** compares, including the operation, its **sequence number** and any resources that fix its place in the schedule. A run's prepared owner and register selections are **common inputs**.
_Avoid_: tag

**Sequence number**:
A **collective step**'s position in its communicator's order of steps, the same on every rank. A collective resource is identified by the sequence number of the step that created it.
_Avoid_: operation id

**Local admission**:
One rank's decision whether it can take part in a **collective step**, made without communication or changes to shared state.
_Avoid_: preflight, check

**Agreement**:
Combining every rank's **local admission** into one verdict that every rank receives.
_Avoid_: consensus

**Phase**:
A stretch of a **collective step** before its **commit point** that ends in an **agreement**. A step may have any number of phases.

**Common input**:
A value every rank must pass equal to a **collective step**, such as an argument or an encoded payload. If it differs between ranks, the step ends in a **rejection**.
_Avoid_: common argument, payload equality

**Exchange**:
Communication the runtime performs for a step besides its **agreements**, such as routing classical records between ranks. A failure inside an exchange is a **job abort**.
_Avoid_: transfer, communicating phase

**Rejection**:
The recoverable outcome when **local admission** fails or **common inputs** differ. Every rank returns an error and the group may continue. A local cause stays with the rank that failed. All ranks learn of an input mismatch when local admission succeeded everywhere.

**Commit point**:
The instant after a **collective step**'s last **agreement**. From here the step can no longer end in a **rejection**.
_Avoid_: irreversible-effect boundary, point of no return

**Native effect**:
Everything a **collective step** does after its **commit point**, typically changing QuEST state.
_Avoid_: native entry

**Job abort**:
Ending the entire MPI world, including other **rank groups**, on divergence, failure during an exchange or after commitment, or panic on any thread while MPI is live.
_Avoid_: fatal

## QSVT transforms

**Prepared source**:
A **prepared owner** that applies one block encoding's oracle, or its adjoint, under outer controls, for a QSVT transform to query. A source may itself combine other sources, as a weighted sum does.
_Avoid_: oracle owner, child, inner unitary

**Standard layout**:
The register layout in which a transform's source qubits sit at positions `0..w` in descriptor order and its response qubit sits at `w`, on a register of width `w+1`. Other layouts are explicit remappings of it.
_Avoid_: identity targets, default layout

**Success sector**:
The basis states of a QSVT transform's register where the response bit and every workspace bit are clean and the system index lies in the output projector's logical range. The transform's useful result is read only from here; everything else is failure amplitude.
_Avoid_: successful subspace, logical subspace

**Gate stream**:
The gates that apply an encoding or its adjoint, emitted one at a time on demand and never stored. A matching encoding's gate stream is generated from its **matching directory**.
_Avoid_: recipe, circuit, gate list

## Matching records

**Frozen matching record**:
One completed column of a matching encoding, together with the gate angles frozen for it. Its angles are its source of truth: its column is derived from them once, when the record is made, and never recomputed.
_Avoid_: resource record, persisted record, column recipe

**Completion column**:
A column added only to complete a colour's permutation. It carries no matrix entry, so its success coefficient is zero.
_Avoid_: dummy column, non-edge

**Matching header**:
The scalar facts every rank holds about one matching encoding: its shape, its normalisation, its source identity, and the count and digest of its **frozen matching records**.
_Avoid_: manifest, scalar manifest

**Cyclic partition**:
A split of a matching encoding's columns by source index modulo a power-of-two count. Each part owns the columns whose source index is congruent to the part's index.
_Avoid_: layout, ownership

**Shard**:
The **frozen matching records** that one rank owns under a **cyclic partition**, together with their **matching header**.

**Bucket**:
One immutable file holding the **frozen matching records** of one part of a **cyclic partition**. A rank's part may cover several buckets.
_Avoid_: shard file

**Manifest**:
The published index of a persisted matching encoding: its **matching header** and a receipt for each **bucket**.
_Avoid_: header

**Cycle leader**:
The smallest source in one cycle of a colour's completed permutation. The **gate stream** walks each cycle once, starting from its leader.
_Avoid_: pivot

**Matching directory**:
The **frozen matching records** of one matching encoding, answering lookups by source, by destination and in source order, with each **cycle leader** marked. A whole **shard** with its inverse index is one; a directory may also compute its records on demand.
_Avoid_: resource, matching resource

## CFD cases

**Case**:
A named physical problem that the **case catalogue** can admit and assemble into a **physical model** and its initial state.
_Avoid_: workflow, problem

**Benchmark family**:
A **case** with a **benchmark contract**. Only the Navier–Stokes cases are benchmark families.
_Avoid_: case (for the contract alone)

**Benchmark contract**:
What a **benchmark family** freezes in advance: its Reynolds numbers, geometry, time window and observables.
_Avoid_: manifest, case manifest

**Case catalogue**:
The one place that admits a requested **case**, checking every parameter before anything is assembled, and then assembles it.
_Avoid_: registry, factory

**Physical model**:
A **case**'s complete spatially discretized DG system: an ODE over every independent coordinate, none truncated.
_Avoid_: physical (as a noun), model (alone)

**Drift**:
The right-hand side of a **physical model**'s ODE, assembled from its DG discretization.
_Avoid_: residual (clashes with solver and continuity residuals), direct drift

**Polynomial ODE**:
A **physical model**'s **drift** written exactly as a polynomial in its coordinates, with recorded or extracted coefficients. Lifts consume it, and it is checked against the drift.
_Avoid_: polynomial model, snapshot

**Classical reference**:
A **physical model**'s **drift** integrated by classical RK4, together with the **case**'s observables. For a **sampled ensemble** it is the probability-weighted expectation over the ensemble's samples. It is never evidence of quantum execution.
_Avoid_: reference run, baseline

## Lifts

**Lift**:
A linear system over more coordinates that carries a **physical model**'s nonlinear ODE, so that a **history** can be built over it. There are exactly two: the **KvN lift** and the **Carleman lift**. Each transports an **initial ensemble**, and each reads its result out in its own way.
_Avoid_: embedding, linearization

**KvN lift**:
The **lift** that transports a **sampled ensemble**'s density as a wavefunction on the ensemble's configuration grid (Koopman–von Neumann). It truncates nothing; its errors are the grid's resolution and the ensemble's regularization.
_Avoid_: Koopman lift, configuration lift

**Carleman lift**:
The **lift** whose coordinates are the normalized monomials of the scaled physical state, up to a truncation order. The truncation makes it approximate. Its degree-one coordinates are the scaled physical coordinates.
_Avoid_: Carleman embedding, hierarchy (for the lift itself)

**Initial ensemble**:
The probability distribution of initial physical states that a **lift** transports: a single point, or a **sampled ensemble**. A **case**'s initial state is its default centre.
_Avoid_: initial condition, initial state (that is the case's point, or the lift's amplitude recipe)

**Sampled ensemble**:
An **initial ensemble** given by a compact bump around a centre, sampled with quadrature weights at the nodes of a configuration grid.
_Avoid_: regularized state, bump (the bump is only its shape)

**Ensemble expectation**:
What a **KvN lift** reads out at a **temporal node**: a physical quantity's expectation over the transported ensemble, conditional on that node. It is not a trajectory value; the gap is the ensemble-to-trajectory bias.
_Avoid_: physical observable (alone), mean (alone)

**Moment recovery**:
What a **Carleman lift** reads out at a **temporal node**: the physical coordinates from the degree-one coordinates and the second moments from the degree-two diagonal, with the scale undone. It always carries the truncation status. For a point it recovers the trajectory; for a **sampled ensemble**, the truncated ensemble moments.
_Avoid_: reconstruction, recovery (alone)

**Lifted reference**:
A **lift**'s own linear system integrated classically by RK4 from its lifted initial state, read out at the horizon, and compared with the **classical reference** of the same **initial ensemble**. It measures the lift's error apart from any quantum solve. It is never evidence of quantum execution.
_Avoid_: Carleman reference, transport comparison

**Exact-zero trajectory**:
An **initial ensemble** that is a point at zero under a **polynomial ODE** with no forcing. It stays at zero, so no normalized **history** exists and nothing is lifted.
_Avoid_: zero RHS (that is the consequence, not the cause)

## Histories

**History**:
The all-at-once causal temporal DG system of a lifted ODE over a horizon: one linear system whose unknowns are the lifted state at every **temporal node**.
_Avoid_: history system, global system

**Stored history**:
A **history** assembled whole, as one sparse operator and right-hand side.

**Streamed history**:
A **history** generated row by row on demand and never held whole.
_Avoid_: recipe, temporal recipe, history recipe

**Slab**:
One of the equal time intervals into which a **history** divides its horizon.
_Avoid_: cell, time cell (clash with spatial cells)

**Temporal node**:
One Lobatto quadrature node of a **slab**. Neighbouring slabs each have a node at their shared time.
_Avoid_: time point, time step

**Node block**:
The **history** coordinates at one **temporal node**: one lifted state.
_Avoid_: final slab, block, slice

**Side**:
A **temporal node**'s position in its **slab**: left end, interior or right end. The two nodes at a shared time are distinct one-sided traces.

**Final node**:
The right-end **temporal node** of the last **slab**. Its **node block** is the history's state at the horizon.
_Avoid_: final slab, last block, endpoint

**Quadrature weight**:
A **temporal node**'s Lobatto weight times half its **slab**'s width.
_Avoid_: temporal mass, mass (clashes with configuration mass scaling)

**Temporal layout**:
How a **history**'s coordinates map to **slabs**, **temporal nodes**, their times and **quadrature weights**. A **stored history** and a **streamed history** with the same horizon, slab count, order and lifted dimension share one temporal layout.
_Avoid_: semantics, semantic words, metadata

## Amplitudes and observables

**Amplitude recipe**:
A vector of amplitudes over its own coordinates, read one entry at a time, that declares what one read costs and carries an identity derived from its data. A lift's initial state is one.
_Avoid_: initial callback, scalar source, amplitude source

**Coordinate observable**:
A real value for each coordinate of a state, within a known range, that may select only some coordinates. It is read against the state's amplitudes, and it declares what one read costs and carries an identity derived from its data.
_Avoid_: select callback, diagonal callback, query

## Pauli operators

**Pauli string**:
A tensor product of the letters I, X, Y and Z, one per qubit, with no sign or phase of its own. Its width is part of its identity, so X on one qubit and IX on two are different strings. Written out, the highest qubit comes first.
_Avoid_: Pauli word, Pauli axis, signed Pauli

**Pauli sum**:
A Hermitian operator written as distinct **Pauli strings** of one width, each with an exact real weight. Its terms have no order: listing them differently gives the same sum.
_Avoid_: Hamiltonian (a role a sum can play), Hermitian Pauli sum, Pauli list

**Pauli gate**

Applies a **Pauli string** P to its ordered operands. A single non-identity letter gives X, Y or Z. Applying an all-identity string leaves the state unchanged.

**Pauli rotation**:
The operation exp(−iθP/2) for a **Pauli string** P with two or more letters, acting only on those qubits. With one letter it is the ordinary `rx`, `ry` or `rz`, and with none it is a global phase.
_Avoid_: Pauli gadget (QuEST's name for its own call), Pauli exponential

**Pauli ladder**:
A **Pauli rotation** written as basis changes and CNOTs around one `rz`. It is a **conjugation**, so only the `rz` needs the controls.
_Avoid_: CNOT staircase, decomposition (alone)

**Trotter formula**:
A **routine** that approximates evolution under a **Pauli sum** by repeating a short step of **Pauli rotations** in a stated term order. A different term order is a different formula.
_Avoid_: Trotter circuit, product formula (alone)

## Linear qubits

**Linear qubit**:
A qubit as a value that is used exactly once on every path. Each operation consumes it and returns its next version, so the order of operations on it follows from the values.
_Avoid_: qubit reference, qubit place

**Linear register**:
A whole register as one value, used exactly once like a **linear qubit**. It records which of its elements are out.
_Avoid_: qubit array, register reference

**Take**:
Moving elements out of a **linear register** so that an operation can use them. A **checked take** has run-time indices: it tests that they are in range and name different qubits, and is a **classical failure** if not.
_Avoid_: extract, borrow

**Put**:
Returning taken elements to the slots they came from. It cannot fail.
_Avoid_: insert, return

**Order token**:
A value that passes through every measurement, reset and possible **classical failure**, fixing their order. It never counts towards depth.
_Avoid_: memory token, sampling token, effect token

## Routines

**Routine**:
A reusable piece of circuit with an interface, a body and a kind. A call can invert, control or repeat it as far as its kind allows, without expanding it. Two routines are the same only if they are one entry in the program.
_Avoid_: block (an SSA basic block), region, fragment, subcircuit

**Unitary routine**:
A **routine** built only from exact gates and other unitary routines. Running it and then its adjoint does exactly nothing.

**Numerical routine**:
A **routine** whose matrices need only pass a unitarity check within a tolerance. It supports the adjoint, controls and nonnegative repetitions. The check gives no exact inverse or cancellation law.
_Avoid_: approximate routine (that says how far it is from an intended operator)

**Effectful routine**:
A **routine** that may measure, reset, fail or choose its operations at run time. It can be repeated, but not inverted or controlled.
_Avoid_: mixed subroutine

**Streamed body**:
A **routine**'s body whose gates are generated on demand and never stored. It is admitted by streaming it once in each direction, and passes do not open it.
_Avoid_: replay encoding, lazy circuit

**Conjugation**:
A **unitary routine**, then another routine, then the first one's adjoint. Controlling the whole needs control only on the middle.
_Avoid_: compute–uncompute, sandwich

**Select**:
Running one **routine** when a qubit is 0 and another when it is 1. The selector can be dropped when both arms call the same entry with equivalent bindings and modifiers.
_Avoid_: multiplexer, branch (that is run-time control flow)

**Projection**

An effectful operation that retains the component selected by an orthogonal projector Π, with its original weight. It maps ψ to Πψ and ρ to ΠρΠ without sampling or renormalising.

**Projector rotation**:
A coherent rotation of a response qubit with opposite angles inside and outside the selected subspace. Both components survive. Each phase of a QSVT transform gives one.
_Avoid_: phase gadget, projector-controlled phase

**Intended operator**:
The exact operator that an approximating **routine** stands for, such as the evolution of a **Pauli sum** for a given time.
_Avoid_: target (that is a deployment), ideal circuit

**Approximation evidence**:
A bound on how far a **routine** is from its **intended operator**, global phase included. It is proven if the project's own checkers established it, and assumed otherwise. It says nothing about whether a rewrite preserved the program.
_Avoid_: error claim, tolerance, certificate (alone)

**Section**:
A stretch of unitary work cut from one block of a **routine** so that a compiler pass can rewrite it and put it back. Measuring or resetting a qubit ends a section only for that qubit.
_Avoid_: region, fragment, window (that is the small part of a circuit sent to an external worker)

## Optimization

A **scoped claim** identifies the input and output snapshots of one compiler pass or selected optimizer path, together with the guarantee established between them. An **executable snapshot** names the actual bound circuit or verified structured program. A retained ideal source can supply several bindings.

**Portable program**:
A verified, backend-independent executable program with no target-specific fusion, deployment facts, or native handles. Any backend can consume or persist it without depending on QuEST resources.
_Avoid_: compiled artifact (its serialized form), target program

**Target publication**:
A terminal, deployment-bound program produced by target optimization for one **target forecast** policy and register deployment. It carries its **scoped claim** and cannot re-enter portable rewrites or portable persistence.
_Avoid_: compiled program, prepared program (which owns native handles)

**Portable claim**:
A **scoped claim** whose guarantee excludes **numerical rounding** and holds independently of any target deployment.

A **checked algebraic rewrite** preserves the ideal action under the preconditions of a rule. **Replayed equivalence** comes from an independent verification of that ideal action.

A **local certificate** checks a named replacement against its target. A **whole-program bound** also requires a proof that all relevant effects permit composition and that execution counts are bounded. **Numerical rounding** identifies a change through floating-point composition with no certified error bound.

A **fusion order** lists each input occurrence exactly once in application order. Each product covers consecutive factors in that order. An internal explicit dependency can collapse only when the verified order preserves it. Each external dependency keeps its reason, including when several reasons connect the same pair.

**Matrix work** charges 16 × d³ units before each attempted dense product of dimension d. A rejected product consumes work too.

The **optimizer budget ledger** admits cumulative work and simultaneous live storage for one request. **Peak bytes** record the largest simultaneous reservation. **Retained bytes** count the allowances still live at observation. Each distinct matrix allocation contributes its padded payload once while shared. Equal entries in separate allocations count separately.

**Logical operation**:
One top-level circuit instruction other than a barrier. An identity, an oracle call and a controlled rotation each count once, regardless of their decomposition.

**Logical estimate**:
A portable estimate of work and matrix storage in a bound region. Each **logical operation** contributes once, including each use of a shared matrix.

**Target forecast**:
The quantities used to compare two programs under one objective and register deployment. A native forecast describes prepared payloads and dispatch recipes. A structural forecast describes the circuit's dependency graph. Both carry communication evidence.

**T-depth**:
The largest number of explicit T or T† gates along any path of wire, classical or explicit dependencies. Sampling order alone does not form a dependency path. Gates on independent wires can share a layer. An intervening operation can connect two layers without adding a T gate.

**Cost summary**:
What one **routine** costs: its gate counts, its distinct matrices and its **path tables**. It is built from the summaries of the routines it calls, without expanding them, and feeds every estimate and forecast.
_Avoid_: inventory, resource count

**Path table**:
The longest dependency path from each qubit entering a **routine** to each qubit leaving it. Combining the tables of two routines gives the exact depth of running one after the other.
_Avoid_: depth estimate

**Cost label**:
Whether a figure is exact, an upper bound or unknown. A total takes the weakest label of its parts.

**Expected executions**:
The positive, possibly fractional number of runs expected to share one preparation. Setup is charged once and per-run work is weighted by this number.
_Avoid_: benchmark repetitions, shots

**Opaque communication**:
Distributed work whose traffic volume is unknown. Two candidates on the same deployment can cancel this unknown contribution only when they have the same ordered communication trace.

**Candidate proposal**:
A proposed replacement for a parent circuit produced by one local generator or optional external worker, carrying its own resource reservations and proof kind before admission and comparison against the incumbent.
_Avoid_: raw candidate, mutation

**Worker sweep**:
One round-robin pass across the eligible external worker families for one ranked parent circuit. Each eligible family receives at most one turn in fixed order: ZX simplification (ordinary windows before expanded windows, sharing one turn), exact meet-in-the-middle, rotation synthesis, and approximate meet-in-the-middle. Each turn either advances to the next window or retires its mode.
_Avoid_: worker batch, generator loop

**Worker turn**:
One eligible family's opportunity within a worker sweep to find its next window on a parent circuit and dispatch at most one request for it.
_Avoid_: step, attempt

**Empty turn**:
A worker turn in which no mode of the family finds a window. It costs local probe work only: it consumes no candidate, worker slot or seed, and every mode that found nothing is retired.
_Avoid_: missed turn, failed dispatch

**Worker request cap**:
One shared hard limit on the total number of external worker requests actually dispatched during a beam search across all families, modes, and parents. An empty turn consumes no slot and no seed; dispatched requests consume both even when declined, timed out or lost to a worker failure. Local generators remain available after the cap is reached.
_Avoid_: fractional quota, per-family budget

**Request trace**:
The bounded, ordered record of external worker requests actually dispatched during a search, reserved before dispatch and capturing each request's round, parent ordinal, family and mode, seed, window, and disposition. It stays separate from the certificates attached to the winning path.
_Avoid_: winner history, debug log

**Request disposition**:
The typed outcome of one dispatched worker request, distinguishing an admitted improvement, an admitted non-improvement, a local admission rejection, a non-candidate meet-in-the-middle status, a worker decline, a timeout, and a worker failure.

## Preparation

**Initial state loading**:
Establishing the requested state before a run, through a backend initialiser or a circuit from a known starting state.

**Coherent state preparation**:
A circuit operation whose action is defined on every input. Its controls and adjoint must preserve that action, including phase. Agreement on the initial state alone is insufficient.

**Backend requirements**:
The optional operations that a run may reach from the entry region. Both sides of a branch count, even when an input selects only one.

**Gate action**:
The operation on the selected subspace after resolving parameters and any adjoint. It is a bound gate on ordered targets or a scalar phase. Signed controls select the subspace.

A **gate decomposition** holds the immutable primitive steps for a resolved **gate action**. QuEST can reuse them across wires and signed controls. The kind and ordered parameter bits identify the action.

**Patch circuit**

A circuit of supported gates that the executor prepares for an operation it cannot apply directly on this deployment. Every gate and the full plan must fit. The portable program keeps the original operation.

**Gate recipe**:
The sequence of native operations a backend uses to realize one **gate action** under a particular control profile. QuEST binds the number of negative controls to a **gate decomposition** to determine any extra X operations.

A **gate recipe library** is a caller's bounded collection of **gate decompositions** available to separate preparations. Each **prepared owner** can keep a private copy of an action that does not fit.

A **dispatch publication** is one preparation of static lane requests for a verified snapshot and typed captures. Clones preserve its IDs. A fresh preparation creates new IDs even for identical captures.

**Prepared dispatch**:
The static gate requests resolved for one verified program and one set of captured values. Each request belongs to a gate occurrence and a lane within that occurrence. Running the program again can reuse the requests while still applying each gate every time it is reached.

An **oracle profile** pairs a retained oracle body with the ordered control states it inherits through a call path. One canonical body may have several profiles.

A **signed matrix descriptor** is a request for particular retained matrix storage and numerical evidence under an ordered sequence of control states. Each occurrence supplies its target and control wires separately.

A **native matrix pair** holds the physical forward and adjoint handles for one matrix within one **prepared owner**. Multiple **signed matrix descriptors** can refer to the same pair when QuEST accepts their controls separately.

**Prepared owner**:
Something that holds resources bound to one environment, ready for repeated runs.
_Avoid_: prepared object, cache

**Preparation admission**:
The decision, made before any native resource is allocated, whether a **prepared owner**'s resources fit its environment's memory budget and numerical policy. Anything allocated while deciding is charged to the budget first. Inside a **collective step** it is part of that rank's **local admission**.
_Avoid_: preflight, estimate

**Retained memory**:
What a **prepared owner** holds for as long as it lives, charged to its environment's memory budget.

**Ledger**:
A **prepared owner**'s **retained memory**, listed by resource kind. Both what the owner is charged and what it allocates are derived from it.
_Avoid_: inventory, frame, preparation frame

**Modeled entry**:
A **ledger** entry whose size is computed before allocation.

**Measured entry**:
A **ledger** entry charged at an upper bound before allocation, then reduced to its measured size.

**Stamp**:
What a **prepared owner** records at preparation to recognise its environment, its register shape and deployment, and, when its resources depend on it, the numerical fingerprint.
_Avoid_: fingerprint (only one part of it), binding

**Run admission**:
Checking a register and environment against a **prepared owner**'s **stamp** before a run changes any state.
_Avoid_: preflight

**Run token**:
Proof that **run admission** passed for registers of one shape and deployment in one environment. Shape-only admission and numerical admission mint distinct, non-interchangeable tokens; numerical admission also proves the frozen numerical fingerprint still holds. A **prepared owner** made of parts admits once and passes its run token to them.
_Avoid_: permit, admission result

**Failed run**:
A run that stops after **run admission** has passed. Every measurement and reset before the failure has happened. The state it leaves is that of an **indeterminate register**.
_Avoid_: partial run, rejected run (a rejected run never starts)

**Indeterminate register**:
A register whose state is unspecified because of a **failed run**. It must be reinitialised, or its state explicitly accepted, before it is used again.
_Avoid_: poisoned register, partial state

**Classical failure**:
A failure of a program's own classical work, such as a division by zero, an index out of range, two operands naming the same qubit, or a failed assertion. The first one in program order is the one reported. Exhausted limits and native failures are not classical failures.
_Avoid_: trap, runtime error (alone)

**Execution envelope**:
The checked upper bounds on what one apply of a matching owner may use: work, native dispatches, MPI traffic and live peak memory. Admission computes it before any state changes. A composite's envelope is the sum of its parts' envelopes.
_Avoid_: cost receipt, execution cost, execution resources

## Native build

**Native context**:
The captured target, profile, work directory and environment that one discovery of installed QuEST runs in. Changing any of them makes a new request, never a changed context.
_Avoid_: environment, native config

**Native package**:
The read-only result of discovering an installed QuEST in one **native context**: its version, capabilities, compiler, headers and link requirements.
_Avoid_: native config, discovery result

**Consumer product**:
Something quest-build hands a consumer ready to use, built from a **native package** or **native context**, so the consumer never re-interprets discovered data.
_Avoid_: helper, raw metadata

**Selector**:
An environment variable a discovery reads to choose an installation or a toolchain.
_Avoid_: override (that names only a rejected selector), knob

**Capability relay**:
Passing the capabilities and runtime link arguments that quest-sys discovered on to dependent crates' build scripts, so that no dependent discovers again.
_Avoid_: propagation, re-export

**Rediscovery command**:
A child command that starts from a **native context** and pins the **selectors** that chose its **native package**, so a discovery inside the child finds the same package.
_Avoid_: child environment, apply environment

# Preparation ledger and stamp: scenario run

PROTOTYPE output. Native handles are fakes that report QuEST's layout bytes.

## A1. One walk: per-kind estimate against QuEST's layout

| kind | requested (deduplicated) | estimate B | materialized | layout B | estimate ≥ layout |
|---|---|---|---|---|---|
| MatrixVariant | 6 | 16675 | 6 | 15104 | true |
| KrausChannel | 1 | 640 | 1 | 384 | true |
| ResetMap | 1 | 1024 | 1 | 384 | true |
| OracleBodies | 2 | 1796 | – | – | – |
| Scratch | 0 | 3082 | – | – | – |
| Fixed | 0 | 1518 | – | – | – |

reserved: 24735 B (allocated in env: 24735 B)

Matrix variants: `u` (one profile, three uses), `u` with a zero control, `d`, plus the oracle bodies' variants (the body's `u` under two outer profiles, the nested 1-qubit matrix under two nested profiles); repeats share one id. One Kraus channel serves both channel instructions, and one reset map serves both resets. Today `PreparedRegion` allocates one channel per instruction and one map per reset.

## A2. Budget exceeded: rejected inside the walk, before any native call

result: `Err(Budget { requested: 4477, available: 4000 })`; allocated after: 0 B
native calls: *(none)*

## A3. Fingerprint policy rejected before the walk

result: `Err(Unsupported("round-to-nearest with gradual underflow is required"))`
native calls: *(none)*

## A4. Run admission rejects before any mutation (both register types)

| case | result |
|---|---|
| other environment | `Err(RegisterMismatch)` |
| wrong width | `Err(RegisterMismatch)` |
| state vector, density required (channel requested) | `Err(RegisterMismatch)` |
| fingerprint changed | `Err(ConfigurationChanged)` |

native calls across all four: `createDensityQureg(6)` → `createDensityQureg(5)` → `createQureg(6)` → `createDensityQureg(6)` (register creation only, no mutation)

admitted run on a 6-qubit density matrix: `Ok(())`
native calls: `gate` → `applyCompMatr(512 B)` → `applyCompMatr(512 B)` → `applyCompMatr(2048 B)` → `applyCompMatr(256 B)` → `mixKrausMap(384 B)` → `mixKrausMap(384 B)` → `mixKrausMap(reset, 384 B)` → `mixKrausMap(reset, 384 B)` → `measure` → `applyCompMatr(512 B)` → `oracle body OracleId(0)` → `oracle body OracleId(0)`

## A5. One run admission per owner tree

run: `Ok(())`
fingerprint reads during the run: 1 (today: one per `admit_run`, so two)
native calls: `applyCompMatr(128 B)` → `applyCompMatr(128 B)`

A continuation of another width is rejected at preparation, not at run: `Err(RegisterMismatch)`
native calls: *(none)*

## A6. Collective caller: admission in the step, materialize after the commit point

native calls: `-- step prepare --` → `-- commit point --` → `createCompMatr x2 (4 elements)`

run: `Ok(())`
native calls: `-- step run --` → `-- commit point --` → `applyCompMatr(128 B)`

run on a 4-qubit register: `Err(Rejected)`
native calls: `-- step run --` → `-- rejection: RegisterMismatch --`

## A7. `Environment::prepare` → `run_with_limits`

retained: 7861 B; materialized: MatrixVariant×1, KrausChannel×1, ResetMap×1

state vector, program holds a channel payload: `Err(RegisterMismatch)`
density matrix: `Ok(5)`
native calls: `static gate [0]` → `payload matrix w=2 (512 B)` → `payload matrix w=2 (512 B)` → `payload channel w=1 (320 B)` → `oracle OracleId(0) adjoint=false` → `reset (384 B)`

## A8. `sample_zeroed`: environment-only run admission before storage, seeding and registers

fingerprint changed: `Err(ConfigurationChanged)`
native calls: *(none)*

three shots: `Ok(3)`
fingerprint reads: 1 (today: 1 + one per shot = 4)

## A9. Measured entries: `ReplayGateExecutor::with_resources` and a growth site

reserved upper bound 124 B, shrunk to measured 48 B; env grew by 48 B

`prepare_matching_lcu` targets as their own entry: [0, 1, 2, 3, 4], 40 B

upper bound too small (8 B for 32 B): `Err(Value("measured entry grew past its reserved upper bound"))`; env back to 0 B (was 0 B)

## B1. Design B: the walk runs twice; the second run is past the commit point

walks: 2
native calls: `-- step prepare --` → `-- commit point --` → `createCompMatr x2 (16 elements)` → `createCompMatr x2 (64 elements)` → `createCompMatr x2 (8 elements)` → `createKrausMap(2 ops)` → `createKrausMap(reset)`

retained (B): 8199 B
run: `Ok(())`
collective run on a state vector (channel needs density): `Err(Rejected)`
native calls: `-- step run --` → `-- rejection: RegisterMismatch --`

`Environment::prepare` (B): retained 5429 B; `sample_zeroed`: `Ok([3, 3])`
`run_with_limits`: `Ok(3)`
measured (explicit `shrink_to`): 48 B

## C1. Design C: the shell

native calls: `-- step prepare --` → `-- commit point --` → `createCompMatr x2 (16 elements)` → `createCompMatr x2 (64 elements)` → `createCompMatr x2 (8 elements)` → `createCompMatr x2 (64 elements)` → `createCompMatr x2 (64 elements)` → `createCompMatr x2 (256 elements)` → `createKrausMap(2 ops)` → `createKrausMap(reset)`

retained (C): 24619 B; run: `Ok(())`
`Environment::prepare` (C): retained 7729 B; run: `Ok(3)`; sample: `Ok([3, 3])`

env allocated at exit: 0 B (stub registers are not charged)

# quest-qsp

Real-parity Wx and complex unit-circle quantum signal processing (QSP) in pure Rust.
The production and offline default is the divide-and-conquer inverse nonlinear
Fourier transform (NLFT), `SynthesisAlgorithm::InverseNlftDivideConquer`.
Structured RHW Half-Cholesky remains an explicit `RhwHalfCholesky` selection. It produces immutable phases or
two-dimensional controls without requiring an installed native `QuEST` library.

## `RealParityWx` quickstart

Supply a real Chebyshev polynomial with exactly one parity. This example
synthesizes the odd target `p(x) = 0.6*x`:

```rust
use quest_polynomial::{Chebyshev, Limits, Polynomial};
use quest_qsp::{Complex64, SynthesisBuilder};

let target = Polynomial::new(
    Chebyshev,
    vec![Complex64::new(0.0, 0.0), Complex64::new(0.6, 0.0)],
    Limits::default(),
)?;
let admitted = SynthesisBuilder::new().real_parity_wx(&target)?.admit()?;
let completed = admitted.complete()?;
let candidate = completed.synthesize()?;

assert!((candidate.response(0.3)? - 0.18).abs() < 1e-11);
let phases = candidate.phase_sequence();
assert_eq!(phases.convention(), "pyqsp-wx-symmetric");
assert_eq!(phases.degree(), 1);
# Ok::<(), Box<dyn std::error::Error>>(())
```

The real-parity Wx convention is
`U(x) = exp(i*phi_0*Z) Wx(x) ... Wx(x) exp(i*phi_d*Z)`, where
`Wx(x) = [[x, i*sqrt(1-x*x)], [i*sqrt(1-x*x), x]]` for `x` in `[-1, 1]`.
The target is **the imaginary part of `U00`**. `response(x)` evaluates this
sequence, while `phases()` and `phase_sequence()` expose the frozen angles.

`RealParityWx` admission rejects mixed parity and imaginary coefficients, including
small nonzero values. It does not project parity, chop coefficients, rescale the
target, or silently discard subnormal coefficients during basis conversion.

## `UnitCircleResponse` quickstart

The unit-circle builder accepts complex Laurent coefficients with nonnegative
support. A positive first exponent is padded explicitly with zero coefficients;
negative exponents require a separate mathematical transformation by the caller.

```rust
use quest_polynomial::{Laurent, Limits, Polynomial};
use quest_qsp::{Complex64, SynthesisBuilder};

// b(z) = (0.1 + 0.2i) + (-0.3 + 0.1i)*z.
let target = Polynomial::new(
    Laurent::new(0),
    vec![Complex64::new(0.1, 0.2), Complex64::new(-0.3, 0.1)],
    Limits::default(),
)?;
let candidate = SynthesisBuilder::new()
    .unit_circle_response(&target)?
    .admit()?
    .complete()?
    .synthesize()?;

let [[response, _], _] = candidate.evaluate(Complex64::new(1.0, 0.0))?;
assert!((response - Complex64::new(-0.2, 0.3)).norm() < 1e-11);
assert_eq!(candidate.control_sequence().degree(), 1);
# Ok::<(), Box<dyn std::error::Error>>(())
```

Here the exported product is `C0 D(z) C1 ... D(z) Cd`, with
`D(z) = diag(z, 1)` and target `b(z)` in its upper-left entry. The last control
already contains the right factor `K = [[0, -1], [1, 0]]`; do not append `K`
again. Unitarity concerns `|z| = 1`; `evaluate(z)` also accepts other finite
complex values for polynomial evaluation. For a real-parity Wx candidate,
`evaluate(z)` uses this transformed Laurent representation; use `response(x)`
for the real Wx response.

## Consuming stages and numerical meaning

| Stage | API | Result and contract |
| --- | --- | --- |
| Configure | `SynthesisBuilder::new().real_parity_wx(...)` or `.unit_circle_response(...)` | Owns copied target data in a mode-specific ready state. |
| Admit | `.admit()` | `AdmittedTarget` with an outward unit-circle contractivity bound and positive margin. |
| Complete | `.complete()` | `CompletedPolynomial` with a complement, completion grid and binary64 residual. |
| Freeze | `.synthesize()` | `FrozenCandidate<RealParityWx>` or `FrozenCandidate<UnitCircleResponse>` with immutable binary64 exports. |
| Certify, optionally | `CertificationBuilder::new().candidate(...).policy(...)?.certify()` | `Certified` with independently established bounds on the frozen export. |

Each transition consumes its input. Methods needed by later stages are absent
until earlier states have been obtained. In particular, a frozen candidate is
not an independent certificate. Completion and reconstruction residuals from
production synthesis are numerical diagnostics.

Set `Policy` with `SynthesisBuilder::policy` to configure response tolerance,
strict contractivity margin, algorithm, FFT backend, maximum grid and numerical `Limits`.
`SynthesisAlgorithm::RhwHalfCholesky` is independent of precision, convention and
execution policy. Both algorithms are available in `OfflinePolicy` too.
`FrozenCandidate::algorithm()` and `synthesis_precision()` retain these separate
identities, including the successful offline working precision.
`CompletedPolynomial::algorithm()` identifies the selected completion payload.
`CompletedPolynomial::weiss_ratio()` returns `Some(&WeissRatio)` for RHW, retaining
coefficients of `b/a`, the exact admitted target, positive-real-constant outer
gauge, grid and contractivity bound. It returns `None` for inverse NLFT; completion
skips ratio sampling, exponentiation and its fifth FFT for that algorithm.
Half-Cholesky uses the complex rank-two displacement recurrence in quadratic
work and linear storage; the bounded dense block solver is test-only.
Defaults use tolerance `1e-11`, margin `1e-12` and `FftBackend::Scalar`.
Contractivity is established using outward coefficient bounds or bounded
unit-circle subdivision, and must be strictly below `1 - contractivity_margin`.
An exactly unit-modulus target does not meet this requirement.

Target selection checks storage using the current policy. Setting a tighter
policy afterward rechecks retained storage at admission; set a larger policy
before target selection if the input exceeds the default allocation limits.
Work accounting covers each consuming stage, including completion retries and
inverse/reconstruction work. Memory estimates include retained data and
concurrent scratch. Opaque FFT planner storage is modeled; the byte limit is
not a process-wide allocator quota.

## Feature and precision boundaries

No optional features are enabled by default.

| Feature | Effect |
| --- | --- |
| `certification` | Adds independent directed native Dashu verification of a frozen binary64 export. |
| `offline-synthesis` | Enables `certification` and explicit arbitrary-precision synthesis builders. |
| `rayon` | Enables caller-owned pools for `complete_with` and `synthesize_with`. |
| `simd` | Compiles SIMD FFT backends; select `Policy::backend = FftBackend::Simd` explicitly. |

Production synthesis and evaluation stay in binary64 with every feature
combination. No production error invokes an offline solver or changes precision
or FFT backend. SIMD selection fails if a compiled supported backend is
unavailable. Sequential execution is the default; `rayon` stages borrow the
caller's pool and the returned candidate owns its payload without retaining that
borrow. Parallel branches require separate admitted scratch and may exhaust a
budget that fits sequential execution.

With `certification`, freeze once and verify those same values:

```rust
# #[cfg(feature = "certification")]
# fn main() -> Result<(), Box<dyn std::error::Error>> {
use quest_polynomial::{Laurent, Limits, Polynomial};
use quest_qsp::{Complex64, SynthesisBuilder};
use quest_qsp::certification::{CertificationBuilder, CertificationPolicy};

let target = Polynomial::new(
    Laurent::new(0), vec![Complex64::new(0.3, 0.4)], Limits::default(),
)?;
let frozen = SynthesisBuilder::new()
    .unit_circle_response(&target)?.admit()?.complete()?.synthesize()?;
let certified = CertificationBuilder::new()
    .candidate(frozen)
    .policy(CertificationPolicy::default())?
    .certify()?;
assert!(certified.report().response().upper_f64() <= 1e-11);
let _unchanged_candidate = certified.candidate();
# Ok(())
# }
# #[cfg(not(feature = "certification"))]
# fn main() {}
```

The verifier bounds source conversion, completion, response, all four
reconstructed matrix entries and unitarity. `UnitCircleResponse` matrices are imported
as exact binary64 dyadics. `RealParityWx` verification reconstructs rotations from
the exact exported phase values using directed arbitrary-precision trigonometry.
Reports retain native `dashu_float::FBig<HalfEven, 2>` endpoints; binary64 upper summaries round
upward. Default verification starts at 256 bits and can retry up to 1024 bits.
More verifier precision can tighten an enclosure but cannot repair export error.

With `offline-synthesis`, use
`OfflineBuilder::new().real_parity_wx(&original)?` or `.unit_circle_response(&original)?`,
then `.policy(OfflinePolicy::default())?.solve()?`. These builders start from
original binary64 coefficients, compute separate arbitrary-precision candidates,
export binary64 controls or phases, and independently certify each export.
Retries rebuild numerical state from the original source. Defaults begin at
128 bits and allow up to 4096 bits. Precision limits accept individual bits,
including 65 bits. Storage admission includes a retained arithmetic guard bit
and the actual words in each attempt's owned constant cache. Adaptive
transcendental scratch and allocator overhead are outside these modeled limits.
Reports separate computation and certification time. The offline candidate's
production `reconstruction_residual()` is unavailable (`None`); use
`solved.certified().report().reconstruction()` for the independent bound.

Function approximation uses `quest_polynomial::RemezRequest` for both binary64
and arbitrary-precision arithmetic. Select `Accuracy::UniformError` for a total
error bound or `Accuracy::MinimaxGap` for the gap to the minimax lower bound;
the result retains these as separate certificates. Choose `.export_binary64()`
before `.run()`, then obtain the certified coefficients with
`.binary64_polynomial()`. Admit parity and contractivity explicitly before
using that polynomial for QSP.

## Certified projector conversion

`Certified<RealParityWx>::certify_projector_phases(policy)` constructs the actual
rounded projector angles and readout, then independently reconstructs their
reflection-signal product with directed arbitrary precision. It certifies
`Re(exp(-i*readout/2) U00)` against the original real Chebyshev target on `[-1,1]`,
and separately bounds the full matrix unitarity defect. The result retains the
immutable actual angles, readout bits, original candidate, domain, norm and
convention. It does not inherit the source sequence's response certificate.
Consumers must emit `values()` and `readout_phase()` from this same result.
`retained_bytes()` counts what the result keeps; each attempt's
`modeled_peak_bytes()` also covers verifier memory that is freed before it returns.

The recurrence follows [Laneve, section 5](https://arxiv.org/html/2503.03026v2#S5)
and [Ni and Ying, section 2.4](https://arxiv.org/html/2410.06409v2#S2.SS4).
Their theoretical stability statements do not substitute for certification of
an actual floating-point export.

## Imported sequences and errors

Use `PhaseSequence::<WxSymmetric>::builder(values).build()` for tagged symmetric
Wx phases, `PhaseSequence::<WxLaurent>` for the Laurent tag, or
`PhaseSequence::<WxImaginaryU00>` for Wx imaginary-`U00` phases. Imports
validate nonempty finite values and, for the symmetric tag, compare mirrored
rotations with a `1e-12` tolerance. Convention conversion is explicit through
`real_parity_wx()` and `projector_phases_with_diagnostics()`. Its roundoff estimate
is a numerical diagnostic, not an outward bound or a transferable certificate.

`ControlSequence::builder().matrices(values).build()` checks actual unit-circle
matrices at a fixed `1e-10` unitarity tolerance. The caller supplies the complete
product convention including terminal `K`. The `angles(psi, phi)` alternative
constructs paper-native rotations and incorporates `K` for the caller. Matrix
admission neither normalizes imports nor grants exact inverse semantics.

`Error` distinguishes unsupported targets, invalid policies, resource budgets,
nonfinite arithmetic, insufficient contractivity, unestablished residuals and
singular inverse-NLFT pivots. Handle it as a non-exhaustive enum. Certification
has a separate `CertificationError`: `NotEstablished` retains an insufficient
bound, while `Violation` retains a proved lower witness against a tolerance.
Offline exhaustion and certification failures carry their own reports. A failed
sufficient bound alone does not prove the requested approximation impossible.

Run the documentation and executable tutorial from the workspace root:

```sh
cargo test -p quest-qsp --doc --locked --offline --all-features
cargo run -p quest-qsp --example qsp_tutorials --locked --offline --all-features
```

The workspace mdBook chapters on [QSP synthesis](https://github.com/eessmann/quest-rs/blob/main/docs/book/src/qsp-synthesis.md)
and [certification](https://github.com/eessmann/quest-rs/blob/main/docs/book/src/qsp-certification.md) explain the shared
polynomial prelude, caller-owned workers and stage observation. Use
[`quest-qsvt`](https://github.com/eessmann/quest-rs/blob/main/crates/qsvt/quest-qsvt/README.md) to build transformations from these sequences.

This Rust port draws on `quest-qsvt` revision `7fe7f740579b03c52a8cf48be6a31268b029c19f`. Its MIT notice is retained in `LICENSE-quest-qsvt`.

## Compiled artifacts

The `artifact` feature exports versioned JSON with exact IEEE-754 bits for the
original source, transformed target, conjugate complement and every phase/control
(including terminal K). Original source storage offsets and lengths survive
Laurent padding. The payload records the solver and algorithm version, explicit
binary64/arbitrary precision, production policy, FFT backend and diagnostics.
A SHA256 digest binds the canonical payload; it detects changes but does not
authenticate the claimed producer or algorithm.

`artifact::export_compiled` saves the immutable candidate;
`artifact::export_certified` additionally saves a historical receipt with verifier
policy, outward binary64 bound summaries and attempt accounting. The receipt is
explicitly untrusted on import. `load_compiled` admits input size before JSON
parsing, validates finite payloads/shapes/versions, and re-establishes target
contractivity with caller-owned resources. It returns `LoadedCompiled`, without
an accuracy certificate. `load_certified` independently reconstructs the actual
saved payload with the caller's verification policy and returns `LoadedCertified`.
No load path resynthesizes or repairs values. A loaded Wx certificate still needs
`certify_projector_phases` to obtain independently certified projector angles and
readout. Raw imported phase/control sequences remain weaker artifacts.

`ArtifactLimits` separates encoded bytes, conservative decoded storage and array
length limits. `LoadPolicy::admission` independently bounds contractivity work.
Historical verification policy never overrides the loader's resource choices.

## Resource migration and reusable NLFT workspaces

`Policy::accuracy` contains `AccuracyPolicy { response_tolerance,
contractivity_margin }`. `Policy::limits` is the common `OperationLimits`, with
independent coefficient, padded FFT, and completion-grid shape gates and shared
peak-byte/cumulative-work limits. Increasing these limits does not change any
numerical acceptance threshold or make a quadratic algorithm scalable.

`InverseNlftWorkspace::new(backend, resources, execution)` and
`ForwardNlftWorkspace::new(backend, resources, execution)` accept the same
cloneable `OperationResources`. Their plans and scratch persist between calls.
`cached_plan_count()` and `cached_buffer_bytes()` expose reuse evidence without
measuring a global allocator. `inverse(a_star, b)` accepts the canonical reversed
conjugate complement. `inverse_physical(a, b)` accepts the physical ascending
arrays and includes the charged reverse/conjugate preparation. `forward(gamma)`
returns canonical `ScatteringPair` arrays. Results are `Accounted<T>`: their owned
buffers remain charged after workspaces drop and are released when results drop.
A repeated call spends additional cumulative work while reusing retained plans.

The ordinary synthesis builder begins an operation for its owned target/source
copies; its borrowed input polynomial belongs to the caller's operation. Admission,
completion retries, inverse synthesis, and reconstruction use one ledger.
`SynthesisBuilder::new().resources(polynomial.operation_resources())` explicitly
shares an earlier operation; the provided ledger's limits take precedence over
`Policy::limits`. Supply this before target selection to include copied buffers
and preparation. `resource_report()` on admitted, completed, or frozen stages
reports that same ledger. Shared exported phase/control sequences keep their own
buffer reservation after the candidate drops. Offline retries share cumulative
work and a conservative arbitrary-precision working-storage model, while frozen
binary64 exports retain individual buffer reservations.

Artifact loading uses caller-owned admission limits for live loaded buffers and
fresh target admission. New artifacts persist the independent FFT gate. Older
version-one artifacts without that field explicitly inherit their recorded
coefficient limit as their FFT gate; omitted-field serialization is retained for
the original payload digest. Producer policy remains provenance rather than
permission to raise the loader's limits.

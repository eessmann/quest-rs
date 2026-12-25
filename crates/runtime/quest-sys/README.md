# quest-sys

CXX bindings to **QuEST 4.3.x**, with double precision and deprecated APIs disabled.
Native discovery lives in the shared `quest-build` crate. The tested installed
build recipe is Linux GNU with CMake and a C++20 compiler.

Set `QUEST_ROOT` to the installation prefix, or select its package with
`QUEST_ROOT` (the exact installation prefix) or `CMAKE_PREFIX_PATH`. CXX generates bridge sources; CMake compiles
the static bridge against `QuEST::QuEST`, consuming its public usage requirements.
The installed library must resolve its own dependencies, including private GPU
libraries. Local native installs can opt into CMake's
`CMAKE_INSTALL_RPATH_USE_LINK_PATH` setting.

See `quest-build` for the final-executable helper, which emits required linker
options and direct-library RUNPATH entries. Cargo does not propagate those
arguments through arbitrary Rust library dependencies. The old native JSON
record and runtime-directory override workflow are removed. This crate does
not modify or bundle native installation files.

```rust,no_run
fn main() -> quest_sys::QuestResult<()> {
    quest_sys::init_custom_quest_env(false, false, false)?;
    let mut register = quest_sys::create_qureg(2)?;
    quest_sys::apply_hadamard(register.pin_mut(), 0)?;
    quest_sys::apply_controlled_pauli_x(register.pin_mut(), 0, 1)?;
    let amplitude = quest_sys::get_qureg_amp(&register, 3)?;
    println!("{} + {}i", amplitude.re, amplitude.im);
    drop(register);
    quest_sys::finalize_quest_env()
}
```

Initialization may be attempted only once per process. Every native wrapper
uses serialized owner-thread admission; resources must be destroyed on that
thread before finalization. Opaque owned handles use RAII. Leaking a handle does
not bypass live-resource checks. Destructors cannot throw across FFI and fail
closed when native destruction cannot safely proceed. Native initialization
failures can still invoke QuEST's default error handler before the replacement
handler can be installed.

Safe bindings keep validation enabled; the validation-disable API is absent.
The tolerance setter admits positive finite values only. Native input errors
become structured `QuestError` values after initialization.

Matrices are copied through checked buffers, with no faer dependency:

- `set_comp_matr_flat`: row-major square matrix values.
- `set_density_qureg_amps` / `get_density_qureg_amps`: independent rectangular
  row/column dimensions with row-major interchange buffers.
- `set_density_qureg_flat_amps`: QuEST's column-major flattened density storage.
- `set_kraus_map_flat`: operator-major, then row-major values.

The facade handles faer view conversion and stronger environment lifetimes.
Manual adapters additionally expose explicit seeds, global phase and a numerical
configuration fingerprint. The generated API inventory and unsupported reasons
are in `generated/api_coverage.json`; generated counts are not a promise that
every native feature is supported by the facade.

The common inventory stays identical across MPI and non-MPI packages. The
reviewed header-conditional `initCustomMpiCommQuESTEnv` declaration is inventoried
in `generated/api_coverage_mpi.json`, emitted and checked only when the selected
native package enables both MPI and subcommunicators. That check also detects a
removed or renamed declaration. Its `MPI_Comm` canonical type and overload key
use the logical public typedef so integer and opaque-pointer MPI handles produce
the same coverage receipt; native ABI compatibility is checked separately by the
build probes. New declarations remain in the common inventory until their
conditional requirements have been reviewed.

Edit the adapter registry and generator templates together, then regenerate with
`cargo run -p xtask -- generate-quest-bindings`. `--check` verifies freshness.
Generation requires libclang and the checked-in reviewed `generated_adapters.json`
registry; missing registry data fails instead of recreating adapters from a
coverage receipt. Consuming this crate does not require libclang.

With the optional `mpi` feature, `quest_sys::mpi` exports only native FFI as
safe functions: the job abort, the QuEST-on-communicator initialization and
drop, the native lifecycle queries, the fatal error handler and the rsmpi ABI
check, plus `ThreadShared`, which shares one rsmpi communicator between threads
under `MPI_THREAD_MULTIPLE`. The MPI runtime, communicators, collective lane and
every collective agreement live in `quest::collective`, which owns the
collective step protocol.
The module and CXX handoff additionally require the selected
native package to enable MPI and subcommunicators: build scripts emit checked
`quest_native_mpi`, and Rust uses `all(feature = "mpi", quest_native_mpi)`.
A non-MPI native package hides the API and skips MPI compatibility witnesses.
Cargo still resolves an explicitly enabled optional dependency before build
scripts run, so leave `mpi` disabled for a fully MPI-free dependency graph.
The default feature set does not add rsmpi, mpi-sys, bindgen or libclang.
Pure circuit/language compilation stays independent of the native runtime.

Set an explicit absolute `MPICC` path before building with `--features mpi`.
The wrapper must select the MPI implementation used by the installed
`QuEST::QuEST` target, and the package must enable MPI and subcommunicators.
The build compiles separate MPI ABI witnesses with that target and with MPICC,
then compares their actual loaded MPI library paths, versions, handle/status
sizes and constants. Runtime validation checks the loaded library and generated
rsmpi layout again before MPI initialization. Unset `MPI_PKG_CONFIG` and
`CRAY_MPICH_DIR` for this supported recipe. Rebuild mpi-sys when changing MPICC
or its compiler environment; upstream MPI discovery does not track every such
change. rsmpi's mpi-sys feature build requires libclang.

The minimal C++ handoff converts a borrowed MPI Fortran handle and retains
QuEST's one-attempt lifecycle guard. QuEST duplicates that context and frees its
duplicate on drop, leaving the rsmpi-owned universe active. A native failure
inside the bridge logs one line and aborts the job; the plain job abort is
silent, because the collective step logs its own line first. Either way the
abort waits up to two seconds for the launcher to read a line still in the
stderr pipe, because MPICH's launcher can drop it otherwise.

rsmpi generally ignores MPI return codes and its destructors can panic.
Consequently all exposed contexts retain MPI's fatal handler.

The MPI integration tests and the `mpi_large_count` example moved to `quest`
with the owners. They launch isolated one-, two- and four-process cases with
`mpiexec -n` and `timeout` on PATH. The launcher must match the selected MPI
implementation, with local sockets enabled. On the current MPICH installation,
`MPICH_CC=/usr/bin/gcc` selects the available C compiler because its saved
`gcc-13` command is absent; the ABI witnesses still verify the same MPI library.

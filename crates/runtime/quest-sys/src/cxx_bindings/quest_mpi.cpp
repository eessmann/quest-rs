#include "quest_mpi.hpp"

#include <dlfcn.h>
#include <poll.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>
#include <array>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <stdexcept>
#include <string>

namespace quest_sys {
#if QUEST_SYS_MPI_ENABLED
namespace {
// The abort request and stderr reach the launcher on separate channels. MPICH's
// launcher reads the request first and can exit on it before it forwards a log
// line still in the stderr pipe. What it has already read it forwards before
// the request, so wait until the pipe is empty. The wait depends on the reader
// alone, never on a peer. The bound keeps a reader that has stopped from
// holding up the abort; its line may then be lost.
void await_log_delivery() noexcept {
  struct stat log{};
  if (fstat(STDERR_FILENO, &log) != 0 || !S_ISFIFO(log.st_mode))
    return;
  const auto deadline =
      std::chrono::steady_clock::now() + std::chrono::seconds(2);
  pollfd reader{STDERR_FILENO, 0, 0};
  int unread = 0;
  while (ioctl(STDERR_FILENO, FIONREAD, &unread) == 0 && unread > 0 &&
         std::chrono::steady_clock::now() < deadline)
    // With no events requested this sleeps 1 ms, unless the reader has gone.
    if (poll(&reader, 1, 1) > 0)
      return;
}
}  // namespace
#endif

[[noreturn]] void mpi_abort_job() noexcept {
  // Callers log their own single abort line first (ADR-0003).
#if QUEST_SYS_MPI_ENABLED
  int initialized = 0;
  int finalized = 0;
  MPI_Initialized(&initialized);
  MPI_Finalized(&finalized);
  if (initialized && !finalized) {
    await_log_delivery();
    MPI_Abort(MPI_COMM_WORLD, EXIT_FAILURE);
  }
#endif
  std::abort();
}

[[noreturn]] void mpi_abort_native_failure() noexcept {
  std::fputs(
      "quest: job abort: unrecoverable native QuEST operation or cleanup "
      "failure in an MPI job\n",
      stderr);
  mpi_abort_job();
}

#if QUEST_SYS_RSMPI_ENABLED
bool mpi_available() noexcept {
  return QUEST_SYS_MPI_ENABLED;
}

void mpi_validate_rsmpi_abi(rust::Slice<const std::size_t> layout,
                            std::uint32_t version,
                            std::uint32_t subversion,
                            std::int32_t multiple,
                            rust::Str library) {
#if QUEST_SYS_MPI_ENABLED
  Dl_info resolved;
  void* init = dlsym(RTLD_DEFAULT, "MPI_Init_thread");
  if (!init || !dladdr(init, &resolved) || !resolved.dli_fname ||
      std::filesystem::canonical(resolved.dli_fname) !=
          std::string(library.data(), library.size()))
    throw std::runtime_error(
        "loaded MPI library differs from the verified QuEST/MPICC library");
  const std::array<std::size_t, 11> expected = {
      sizeof(MPI_Comm), alignof(MPI_Comm), sizeof(MPI_Fint), alignof(MPI_Fint),
      sizeof(MPI_Status), alignof(MPI_Status), offsetof(MPI_Status, MPI_SOURCE),
      offsetof(MPI_Status, MPI_TAG), offsetof(MPI_Status, MPI_ERROR),
      sizeof(MPI_Request), alignof(MPI_Request)};
  bool same = layout.size() == expected.size();
  if (same)
    for (std::size_t i = 0; i < expected.size(); ++i)
      same = same && layout[i] == expected[i];
  if (!same || version != MPI_VERSION || subversion != MPI_SUBVERSION ||
      multiple != MPI_THREAD_MULTIPLE)
    throw std::runtime_error(
        "rsmpi generated MPI ABI differs from QuEST; rebuild mpi-sys with the "
        "verified MPI header, compiler and parser selection");
#else
  throw std::runtime_error("installed QuEST lacks MPI subcommunicator support");
#endif
}

void mpi_drop_quest() {
  // A rejected finalization (for example, a live native resource) is returned to
  // the collective teardown step, whose native effect then aborts with its log line.
  extern void finalize_quest_env();
  finalize_quest_env();
}
#endif
}  // namespace quest_sys

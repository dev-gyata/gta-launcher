# Runtime core implementation

Source of truth: ../docs/superpowers/specs/2026-10-10-native-runtime-design.md.
All behavior is ported from this repository's site scripts. No game data belongs here.

1. Inventory imports and exports; test I/O request completion, hints, EOF and errors,
   Emscripten errno conversion, growth candidates, and asm-const dispatch.
2. Implement checked shared-memory access, disk/HTTP data sources and read-table workers.
3. Configure Wasmtime, private serialized cache and import validation. Port syscalls,
   runtime hooks, invoke exception handling, pthread startup and mailbox routing.
4. Add GPU/audio/input stubs, userdata, C API, status and pg-run.
5. Run the real mirror, record compile/cache/GPU timing, investigate any traps using
   original glue. Run unit tests and three target builds. Record remaining limitations.

Commit only native source and documentation in small verified steps. Preserve the
user's .gitignore and brief. No pushes, PRs or changes to the mirror or Flutter code.

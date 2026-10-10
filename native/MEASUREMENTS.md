# Runtime core verification — 2026-10-10

Host: Apple Silicon Mac, stable Rust, Wasmtime/Cranelift 49.0.2, release profile.
Module: the unchanged mirror's `b/8b0b5899ed/game.wasm`.
SHA-256: `11ca8d2c04c5e843d18ff4aea4899d72c86973c6b031df334e67c446b2ae83e0`.
Timings start inside `Runtime::prepare`; Cargo compilation and HTTP module
download are excluded. These are individual observations, not benchmark medians.

## What runs

The plain-folder run links the module's 85 imports, mounts its audio/data
archives and 11 DLC packs, loads shader/keyboard and other startup data, and
reaches the loading-screen choice. GPU commands are acknowledged by the drain
stub. There are no native traps, unknown imports, or backend completion errors
in the final disk or HTTP runs. The engine remains alive at the choice screen.

Final disk run, using the requested command with `PG_RUN_SECONDS=10`:

```text
[runtime] cache hit: 0.212s; start elapsed 0.367s
[runtime] instance ready at 0.388s; heap 3072 MB
[io] read table 0x7e6a40, 8 demand workers
[gpu] FIRST COMMAND: head 64 -> 21504, 1561 ms from start
Mounted 11 DLC packs:
[wasm] start mode: waiting for the choice on the loading screen
[runtime] stopped and joined all workers in 3.699s
```

HTTP was checked against a temporary read-only Range server exposing the same
mirror at `http://127.0.0.1:18080`, including the CLI's automatic module download.
Downloaded module SHA-256 matches the original. Final HTTP run:

```text
[runtime] cache hit: 0.220s; start elapsed 0.356s
[runtime] instance ready at 0.374s; heap 3072 MB
[io] read table 0x7e6a40, 4 demand workers
[gpu] FIRST COMMAND: head 64 -> 21504, 1529 ms from start
Mounted 11 DLC packs:
[runtime] stopped and joined all workers in 3.596s
```

The HTTP run overlapped a target build, so use its timing as a functional
observation. The final disk run ran without concurrent builds. An earlier
isolated cached disk run reached its first command in 1502 ms.

## Measurements requested by the design

| Measurement | Observed result |
| --- | --- |
| Cold Cranelift compilation | 7.280 s |
| Cold instance ready | 7.477 s from runtime start |
| Cold first GPU command | 8.644 s from runtime start |
| Final cached module deserialization | 0.212 s |
| Final cached instance ready | 0.388 s from runtime start |
| Final cached first GPU command | 1.561 s from runtime start |
| HTTP first GPU command | 1.529 s from runtime start |
| Chrome on the same mirror | Not measured |
| Pulley boot | Rejected before boot; no timing available |

Pulley (`PG_JIT=off`) with the threads feature enabled fails at configuration:

```text
Error: the wasm_threads feature is not supported on this compiler configuration
```

The same restriction was observed with Wasmtime 38.0.4 before upgrading to
49.0.2. Threads were not disabled to obtain an invalid comparison. This leaves
the interpreter path, and therefore JIT-free iOS execution, unresolved.

## Checks

- `cargo test`: 16 tests pass; no game files required. Includes fake-memory
  read-table/hints/EOF/errors, errno, growth, asm constants, invoke/longjmp,
  pthread/TLS startup, retained mailbox stores, indefinite atomic-wait shutdown,
  shutdown registration, deferred callbacks, HTTP path encoding and EOF bounds.
- `cargo build --target aarch64-apple-darwin --target aarch64-apple-ios --target
  aarch64-linux-android`: passes with NDK 28.2.13676358 for Android.
- Real C ABI smoke: asynchronous `pg_start`, status polling, first GPU command,
  `pg_stop`, callback unregistration and zero pending messages pass. It delivered
  and freed 300 log messages. The first GPU command was at 1291 ms in this run.
- Read-only code review: callback ownership/unregistration, control-call races,
  and shutdown worker-registration issues were corrected; final review reported
  no remaining blockers in those fixes.
- Only `native/` and the permitted target ignore entry were added. The user's
  `game-data` ignore entry and untracked brief were preserved. No mirror files,
  Flutter code, platform code, or site scripts were modified.

## Limits and remaining work

GPU, audio and input are stubs as specified; fps is zero. There is no surface
attachment, displayed frame, sound, loading-screen selection, or gameplay test.
Mobile builds were compiled, not run on devices. Browser parity after this
startup checkpoint, especially asynchronous proxy scheduling and less-used
syscalls, needs later validation. Chrome comparison and Pulley feasibility
remain open.

The engine reports an unresolved audio asset:

```text
[Audio] Error loading Wave Bank update:/x64/audio/sfx/RESIDENT\LOW_LATENCY.awc
```

It does not prevent the first GPU command or loading-screen checkpoint. This
warning has not been compared with Chrome, so its cause remains unconfirmed.

Desktop shutdown currently takes roughly 3–4 s. Wasmtime epochs cannot interrupt
an indefinite atomic wait alone, so shutdown also notifies heap word addresses
until workers finish. It does not modify guest memory. This deserves refinement
if stop latency matters during integration.

## Commits

None could be created. Both staging and committing were attempted, but the
session's filesystem policy makes `.git` read-only:

```text
fatal: Unable to create '.../launcher/.git/index.lock': Operation not permitted
```

The source, lockfile, tests and documentation remain uncommitted on
`feat/native-runtime`. No push or PR was made. The `.gitignore` change must remain
uncommitted as requested. Intended small commit topics, when Git is writable,
are the protocol/host core, Wasmtime/pthread/C ABI integration, and verified boot
fixes plus measurements; each must include the requested Codex co-author footer.


## Piece 2 (GPU renderer) — 2026-10-10

Apple M4 Pro, 1280x720, Sandbox Mode on the GTA V map (a random spot each run, so scenes differ), full settings.

| | Native (`pg-run`, wgpu 30 on Metal) | Chrome (browser path, same mirror) |
| --- | --- | --- |
| In the world, 60 fps cap | 26-35 fps (about 2,000-2,800 draws a frame) | 62 fps (at the cap) |
| In the world, uncapped | not measured (below the cap anyway) | 87-123 fps, about 95 on average |
| Validation errors | 750, all during start-up | not measured in this run |
| Memory footprint in the world | 3.2 GB | not measured |

Native is about 3 times slower than Chrome here. The renderer is a first, loose port: what was fixed so far (a render
pass per draw, a submit per upload, a queue write per draw) took it from 1.4 to about 30 fps; the rest has not been
compared line by line with `site/wgpu_worker.js` yet (texture views and bind groups are rebuilt per draw, query results
are resolved and submitted per query, shader pipelines pending).

Window: works on macOS (`PG_WINDOW=1`); keyboard checked (holding W walks the player). Mouse, resize, forced BC decoding
(`PG_BCDECODE=1`) and the iOS/Android builds are not checked. The minimap does not draw.

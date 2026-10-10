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

Apple M4 Pro, 1280x720, Sandbox Mode on the GTA V map, full settings. The spawn point is random, so scenes differ
between runs (the native figures below are from several runs); frame limiter off (`-frameLimit=0` / `?fps=0`).

| | Native (`pg-run`, wgpu 30 on Metal) | Chrome (browser path, same mirror) |
| --- | --- | --- |
| In the world, uncapped | 43-61 fps at 2,200-2,800 draws a frame | 87-123 fps, about 95 on average |
| In the world, 60 fps cap | 50-57 fps | 62 fps (at the cap) |
| Render passes / submits a frame | about 55 / about 5 | not measured |
| Validation errors | 750, all during start-up | not measured in this run |
| Memory footprint in the world | 3.2-3.6 GB | not measured |

Native is at roughly half of Chrome's uncapped rate. How it got here from the first port (each step measured):

| Change | Result |
| --- | --- |
| First port (wgpu 27) | black picture, ~569,000 validation errors a minute |
| HDR target feature, query set size | picture, wrong exposure, 10 fps |
| wgpu 30 (clip distances on Metal) | all shaders valid; 1.4 fps (a render pass per draw, encoded at finish) |
| One render pass across draws | 8 fps |
| Submit on upload only when the object is in use; uniforms written once per chunk | 26-32 fps capped |
| Occlusion queries resolved in one batch per submit | about 47 fps uncapped |
| Programs shared, compute variants parsed once | about 60 fps uncapped |
| Fast hash for the per-draw caches | about +10 % draws a second |

The GPU thread is still the bottleneck and its profile is now flat: about 30 % in wgpu's command encoding and
validation at `finish`, the rest in per-draw work this port still does and `site/wgpu_worker.js` avoids (texture views
and attachment lists rebuilt per draw, key vectors allocated per draw, the command payload copied out of the ring).

Checked: the window on macOS (`PG_WINDOW=1`) and keyboard input (holding W walks the player); `cargo test` (30 tests);
`cargo check` for `aarch64-apple-ios` and `aarch64-linux-android` (Android needs the NDK's clang in
`CC_aarch64_linux_android`). Not checked: mouse, resize, anything on a phone.
Known wrong: 750 start-up validation errors (a depth-stencil view format, one render-target
format). The minimap does not draw, in the browser build either.

### Memory by profile, and BC decoding (same Mac, 1280x720, Sandbox Mode, 60 fps cap)

| Settings | BC textures | Frame rate | Draws a frame | Footprint in the world |
| --- | --- | --- | --- | --- |
| Full | GPU BC formats | 50-57 fps | 2,200-2,800 | 3.2-3.7 GB |
| Full | decoded on upload (`PG_BCDECODE=1`) | 50-62 fps | 2,300-2,800 | 7.5 GB |
| Low-memory profile (`PG_LOW=1`) | GPU BC formats | 63 fps (cap) | about 1,200 | 2.7 GB |
| Low-memory profile | decoded on upload | 59 fps | 1,550-1,750 | 3.4 GB |

The footprint is the process figure iOS enforces its limit on (it includes the touched part of the 3 GB wasm heap).
The picture with decoded textures was checked by eye and is correct.

Known problem: one run of six with `PG_BCDECODE=1` stopped while loading with `wasm trap: out of bounds memory access`
inside the game's `malloc` (called from `CreateTexture2D` on the resource placement thread): heap metadata was
overwritten. It did not happen again in five more runs (four with decoding, one of them in the low-memory profile) or in
any run without decoding; the cause is not found. Two ways the host could write into freed or too-small game memory are
now closed and logged if they occur (a query result arriving after the game destroyed the query; a readback whose rows
do not fit the row and slice pitch of the game's staging memory); neither fired in four further runs, so neither is
confirmed as the cause. Readbacks of decoded textures are now refused (their rows would not
fit the game's block-sized staging memory), but that path was not what ran before the crash.

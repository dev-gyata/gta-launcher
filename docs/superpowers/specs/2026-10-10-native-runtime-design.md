# Native runtime — design

Date: 2026-10-10. Status: approved design, piece 1 ready to implement.

## Why

The game runs in the browser today: `game.wasm` in the JS engine, graphics through `site/wgpu_worker.js` and WebGPU. On iPhone that hits two walls:

- **Memory.** `game.wasm` imports a shared 64-bit memory with a **3 GB minimum** (limits flags 7, min 49152 pages, max 262144 pages), and `game.js` creates it with `INITIAL_MEMORY=3221225472`. Safari caps a tab well below what the game needs. A native app can ask for the `increased-memory-limit` entitlement.
- **WebKit.** No memory64 (we lower `game.wasm` to 32-bit with binaryen in `loader.js`) and no BC textures on A-series GPUs (we decode them on the CPU since 1.4.3).

A native runtime runs the same `game.wasm` outside the browser: wasmtime for the code, wgpu (Metal / Vulkan) for the graphics. It is **added next to** the browser path, never replacing it.

## Decisions (agreed)

| Topic | Decision |
| --- | --- |
| Code | Our own Rust runtime. [muguet](https://github.com/wakeupbrk/muguet) (GPL-3.0) is a reference for ideas only: **no code copied or translated from it**. We port our own `game.js`, `io_worker.js`, `wgpu_worker.js`. |
| Language | Rust: wasmtime and wgpu are Rust-native. |
| Platforms | macOS, iOS, Android. Windows and Linux stay browser-only for now. Bring-up happens on macOS. |
| iOS distribution | Unchanged: CI builds the unsigned `.ipa`, users sideload it. Never ship game code. The `.ipa` gets an ad-hoc signature carrying `increased-memory-limit` and `extended-virtual-addressing` (`codesign --sign - --entitlements … --generate-entitlement-der`), so sideloading tools can carry them over. |
| iOS code execution | Cranelift (full speed) when runtime code generation is available (StikDebug-style JIT enablement), otherwise the Pulley interpreter, or the launcher offers the browser path. |
| Where the game shows | Inside the launcher app: a full-screen native view (status bar and home indicator hidden on iOS, immersive on Android, native full screen on macOS). |
| Game files | Plain folder sources: read from disk. Every other source (zip, HTTP, torrent): range requests to the launcher's local server. |
| Launcher ↔ Rust | Plain C ABI through `dart:ffi` (no flutter_rust_bridge). |
| Default | The browser path stays the default; native is an extra "Play natively" mode where it works. |

## Pieces

Each piece gets its own plan and PR. This spec details piece 1; pieces 2–4 are outlined.

1. **Runtime core** — boots `game.wasm` on macOS until it emits GPU commands.
2. **GPU renderer** — port of `site/wgpu_worker.js` to wgpu, including `site/bc_decode.js`. Done when the title screen and world render on macOS.
3. **Launcher integration** — native view, "Play natively" mode, CI builds of the library for all three platforms, `.ipa` entitlements.
4. **Audio, input, phone tuning** — audio ring → cpal, input block, native touch controls and GameController, iOS/Android memory tuning.

## Crate layout (`native/` at the repo root)

```text
native/
  Cargo.toml            # crate-type = ["staticlib", "cdylib", "rlib"]; bin pg-run
  src/lib.rs
  src/engine.rs         # wasmtime config, compile / cache, Cranelift vs Pulley
  src/host/mod.rs       # linker: registers every import
  src/host/emscripten.rs# env.* runtime imports (time, heap, exit, asm consts, …)
  src/host/syscalls.rs  # __syscall_* and wasi_snapshot_preview1.* (file system)
  src/host/eh.rs        # invoke_*, _emscripten_throw_longjmp
  src/threads.rs        # pthreads, mailbox, thread priorities
  src/io/mod.rs         # the httpfs read table (io_worker.js protocol)
  src/io/disk.rs        # pread back end
  src/io/http.rs        # range-request back end (launcher's server)
  src/userdata.rs       # saves
  src/gpu.rs            # piece 1: stub that drains the ring; piece 2: renderer
  src/audio.rs          # piece 1: stub
  src/input.rs          # piece 1: stub
  src/ffi.rs            # C ABI for Dart
  src/bin/pg-run.rs     # CLI: run a mirror without the launcher
  include/pg.h          # C header for ffigen
```

Dependencies: `wasmtime` (features: runtime, threads, cranelift, pulley, cache as needed), `wgpu` (piece 2), `ureq` for HTTP (blocking, small), `serde_json`, `anyhow`, `log`. All permissive licences (Apache-2.0 / MIT); their notices go into the app's licence page.

## Engine (`engine.rs`)

- `Config`: `wasm_memory64(true)`, `wasm_threads(true)`, `shared_memory(true)`, `wasm_bulk_memory(true)`. No wasm exception handling: the build uses JS-style EH (`invoke_*`).
- Memory: create the imported `env.memory` as a `SharedMemory` with the module's own minimum (3 GB) and a cap: 16 GB on macOS/Android, a build-time constant (6–8 GB) on iOS. `memory_may_move(false)`; reserve the whole cap up front (`memory_reservation`) so the heap never moves. Guard size: large on desktop, 64 KB on iOS (address space).
- Spectre mitigations for heap/table access off (they cost speed and buy nothing in a single-tenant game).
- Compiler: Cranelift on macOS/Android. iOS: probe whether an executable page can be mapped (JIT available) → Cranelift; otherwise Pulley (`target("pulley64")`).
- Cache: serialized module in the app support folder, key = SHA-256 of `game.wasm` + wasmtime version + target. First launch compiles, later launches deserialize.
- Stop: epoch interruption **on desktop only** (lets `pg_stop` end every thread and return to the launcher; costs a few %). On phones it is off: leaving the game restarts the app.

## Imports (`host/`)

`game.wasm` (build `8b0b5899ed`) imports 85 functions plus `env.memory`. Group and source of truth for each — port the behaviour from `site/game.js` (Emscripten glue; minified, search for `function _<name>` / `function ___<name>`):

- **Time:** `wasm_now_ms` (`performance.timeOrigin + performance.now()` → wall-clock ms as f64), `emscripten_get_now`, `emscripten_date_now`, `wasi.clock_time_get`, `_tzset_js`, `_mktime_js`, `_localtime_js`, `_gmtime_js`.
- **Logging:** `wasm_print_line_js`, `wasm_hang_line_js` (UTF-8 C string → log callback), `wasi.fd_write` for fd 1/2.
- **Heap:** `emscripten_resize_heap` (same growth rule as `_emscripten_resize_heap` in game.js: grow by up to 20 %, capped at request + 96 MB, retry smaller), `emscripten_get_heap_max`.
- **Process:** `exit`, `wasi.proc_exit`, `_abort_js`, `emscripten_exit_with_live_runtime`, `emscripten_check_blocking_allowed` (no-op), `emscripten_num_logical_cores` (2 in the low-memory profile, else core count), `_emscripten_system` (return -1), `wasi.environ_*`.
- **Asm consts** (`emscripten_asm_const_int`, `…_sync_on_main_thread`), by code address in `ASM_CONSTS`: `7980558` write the locale (`en-US` fallback) into `$0` (max `$1` bytes); `7980673` open a URL → return 0 (or hand to the launcher); `7980768` reload → ignore.
- **Module ints:** `wasm_module_int_js(name, default)`: page-provided ints (`Module[key]`) → a map passed in `pg_start` config; else default.
- **Page flags:** `wasm_has_page_js` → 1 (the engine talks to a "page": input, start mode); `wasm_userdata_page_js` → 1.
- **Stack traces:** `emscripten_stack_snapshot`, `emscripten_stack_unwind_buffer` → 0 (optional: use wasmtime backtraces in the crash log).
- **Exceptions:** `invoke_*` (11 signatures): save stack (`emscripten_stack_get_current`), call the table entry; on our `EmscriptenEH` host error restore the stack (`_emscripten_stack_restore`) and call `setThrew(1, 0)`; any other trap propagates. `_emscripten_throw_longjmp` returns that host error. Look at what `game.js`' `invoke_*` and `_emscripten_throw_longjmp` do and mirror exactly.
- **Threads:** see below.
- **File system:** `__syscall_*` and `wasi.fd_*` (openat, fstat/stat/lstat/newfstatat, getdents64, fcntl, ioctl, ftruncate, mkdirat, unlinkat, rmdir, renameat, getcwd, statfs, poll, fd_read/write/pread/pwrite/seek/close). The game reads its data through httpfs (below); these serve the small writable tree game.js' MEMFS/IDBFS provides (config, saves under userdata). Implement on a per-app folder, errno values as Emscripten's (negative returns).
- **Sockets:** `__syscall_socket/connect/accept4/…` → `-ENOSYS` (the game runs with `-nonetwork`).
- **Game hooks:**
  - `wasm_httpfs_manifest_js(buf, cap)`: bytes of `/data/manifest.json` (from disk or the server), NUL-terminated if it fits; returns the length or -1.
  - `wasm_httpfs_io_start_js(table)`: start the I/O service on that table (once).
  - `wasm_userdata_put_js(path, data, size, mtimeMs)`, `wasm_userdata_delete_js(path)`: persist saves.
  - `wgpu_start_worker(ring, size, dbg)`: start the GPU thread (piece 1: stub).
  - `wasm_audio_publish_js(ring, capacity)`: audio ring (piece 1: ignore).
  - `wasm_input_publish_js(block)`: input block (piece 1: record the address; write focus = 1 and the window size).

Unknown import names fail at link time with the list printed — never silently stubbed.

## Threads (`threads.rs`)

- The game's "main thread" is a dedicated OS thread (8 MB+ stack) that runs `_emscripten_init_main_thread_js` setup and then `__main_argc_argv(argc, argv)`, the role `loader.js`' worker has today.
- `__pthread_create_js(pthread_ptr, attr, start, arg)`: spawn an OS thread with **its own wasmtime `Store` and `Instance`** on the shared memory and module, run Emscripten's thread init (`_emscripten_thread_init`, TLS init, stack limits — mirror `game.js`' worker start for pthreads), then call `start(arg)` through the table, then `_emscripten_thread_exit`.
- Mailbox: `_emscripten_notify_mailbox_postmessage(target, …)` → mark the target thread and wake it with `memory.atomic.notify` on its mailbox word; `_emscripten_thread_mailbox_await` / `_emscripten_check_mailbox` run on the target. `_emscripten_receive_on_main_thread_js` executes proxied calls on the main thread.
- `_emscripten_thread_set_strongref`, `_emscripten_thread_cleanup`: bookkeeping / join.
- Priorities (Apple): threads whose name contains `RenderThread` or an audio mixer → `QOS_CLASS_USER_INTERACTIVE`; other engine threads `QOS_CLASS_USER_INITIATED`. Android: `setpriority` / nice equivalents. Names come from the pthread's name in memory once set.

## Game files (`io/`)

The engine's threads read data through a table in shared memory; `site/io_worker.js` documents it at the top. Port that protocol exactly:

- Header (int32 words at `table`): `[0]` doorbell (incremented by every request or hint), `[1]` slot counter, `[2]` word offset of the hint ring, `[3]` its entries, `[4]` hints claimed by the engine, `[5]` hints consumed by us.
- Slot *i* (16 words at word `16 + 16*i`): `[0]` state 0 idle / 1 requested / 3 taken / 2 done, `[1]` file id (index into `manifest.json` files), `[2..3]` offset, `[4..5]` destination address, `[6]` length, `[7]` result (bytes or -1). Notify the slot's state word after setting 2.
- Hint ring (4 words each): file id, offset lo, offset hi, length (written last; 0 = free): reads the engine will do later — prefetch them.
- Service: one thread waits on the doorbell (`memory.atomic.wait32`), claims requested slots (CAS 1→3) and hands each to a worker pool (4–8 threads) that fills the destination and completes it.
- **Disk back end:** file id → path from the manifest under `<mirror>/data/`; `pread` directly into the wasm memory. Keep an fd cache (LRU, ≤ 1024 open); raise `RLIMIT_NOFILE` to `min(hard, 10240)` at start (the engine mounts ~1,200 archives). Short read at EOF = the bytes there (same as io_worker.js after a size mismatch).
- **HTTP back end:** `GET <server>/data/<path>` with `Range`, several in flight (the launcher's server is local, so 8 is plenty), reads written straight into memory. Prefetch the boot read set (`bootset.json` / `bootset_low.json`) at start, as io_worker.js does. Retries: same rule as io_worker.js (up to 8, growing jittered waits) for 5xx/429/no answer.
- Saves (`userdata`): files under the app support folder, mirroring what io_worker.js does with `userdata` / `userdataDelete` messages.

## GPU, audio, input in piece 1

- `wgpu_start_worker(ring, size, dbg)`: a thread that sets ring header `[2]` state = 2 (failed: commands are drained and dropped, as `wgpu_worker.js` does when the device fails) and keeps `tail = head`, notifying waiters on the tail word. Check `wgpu_backend.h`'s producer behaviour in state 2 (fences, readbacks) from the C++ side if the engine blocks. This lets the engine boot without graphics.
- Audio: ignore the publish. Input: write focus = 1 and back-buffer size (input block layout is in `site/homepage.html`'s `installInput`: words at `block + 256`: MX, MY, DX, DY, DZ, BTN, FOCUS, LOCKED, HEAD, TAIL; key bytes (256) at `block`; a UTF-16 text queue (64 × u16) at `block + 296`; ext words at `block + 424`: dbgDrawLimit, dbgFrameDraws, winW, winH; start mode at `block + 440`).
- Background: on app suspend (piece 3), set a flag the GPU thread checks to stop presenting, and set focus = 0.

## Engine arguments

Same as the page builds today in `site/homepage.html` (search `args: ['-rootdir=/game/'`): `-rootdir=/game/ -wgpu -nodisplaycalibration -noSocialClub -pc:nosocialclub -nonetwork -output -width=W -height=H -forceResolution -fastscriptcore -frameLimit=N` plus the low-memory list (`LOW_ARGS`) and log filters. `pg_start` takes them from the launcher, which already computes the options.

## C ABI (`ffi.rs`, `include/pg.h`)

```c
typedef void (*pg_log_fn)(const char *line, void *user);
int32_t pg_set_log_callback(pg_log_fn fn, void *user);
// config_json: { "build_dir", "data": {"dir"} | {"url"}, "cache_dir", "support_dir", "args": [..], "module_ints": {..}, "heap_cap_gb", "jit": "auto|on|off" }
int32_t pg_start(const char *config_json);  // 0 = started, <0 = error (see log)
int32_t pg_stop(void);                       // desktop: epoch-stop and join; phones: not supported (-1)
// JSON: { "state": "compiling|running|stopped|crashed", "fps", "footprint_mb", "heap_mb", "crash": "…" }
const char *pg_status(void);                 // valid until the next call
// piece 2/3:
int32_t pg_attach_surface(void *native_handle, uint32_t w, uint32_t h);
```

Log lines come from any thread; the Dart side must post them to its isolate (`NativeCallable.listener`).

Status includes the process memory footprint (Apple: `proc_pid_rusage` `ri_phys_footprint`, which is what jetsam uses; Android: `/proc/self/status` VmRSS), logged every 5 s next to fps and heap size.

## Testing and measurements (piece 1)

- **Unit tests** (Rust, no game needed): the I/O table protocol against a fake memory (request → done, hints, EOF short reads, error -1), syscall errno mapping, heap growth rule, asm-const dispatch.
- **`pg-run <mirror> [-- engine args]`** on macOS: boots the game from a plain folder and from `http://localhost:8000` (launcher server or `tool/serve.dart`).
- **Done when:** the log shows the archives mounting and data loading the same way the browser log does (`?log=1`), and the engine reaches its first GPU commands (GPU ring head moves). No traps, no unknown imports.
- **Measure and record in the PR:** time from start to first GPU command vs Chrome on the same mirror; Cranelift compile time and cache-hit start time; the same boot under Pulley (to decide whether Pulley is viable on iOS).
- **CI:** `cargo test` and `cargo build` for `aarch64-apple-darwin`, `aarch64-apple-ios`, `aarch64-linux-android` (no game data).

## Risks

- Emscripten thread start and mailbox details are easy to get subtly wrong: port them from `game.js` line by line, not from memory.
- iOS JIT availability changes between iOS versions; Pulley may be too slow to play. Measure before relying on it.
- 2.8 GB Android devices may still fail natively: the module minimum is 3 GB of *virtual* memory, which native can reserve, but the resident footprint still has to fit.
- The heap cap on iOS must stay under the entitlement's limit or the app is killed at start.

## Ideas taken from muguet (concepts only)

1. Thread priorities by role (above).
2. Pause the GPU thread when the app is backgrounded (iOS kills apps using the GPU in the background).
3. Raise the open-file limit for the disk back end.
4. Log the real memory footprint next to fps.
5. Piece 2: compare its renderer with ours feature by feature (ours already has clear folding, occlusion queries, uniform ring, bind-group cache, async pipelines, mips).
6. Piece 4: native touch overlay with vehicle-aware buttons; GameController framework.
7. Optional later: skip `env_test` and `verityradio` on phones to save storage.

Out of scope: multiplayer (it patches hooks into game functions).

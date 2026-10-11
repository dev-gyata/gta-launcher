# Native runtime core

This crate hosts the unmodified memory64, shared-memory Emscripten module with
Wasmtime 49.0.2 and Cranelift. Native game views render on macOS, Android and iOS 18+.
CPAL 0.16 plays the shared stereo audio ring through CoreAudio or AAudio, with
device conversion, underrun silence and lifecycle suspension. Keyboard, mouse,
physical controllers and mobile touch controls feed the engine's input paths.
Direct analog overrides require the recognized module hash and validated layout.
See [sound and controls verification](../docs/native-sound-controls.md).
See [iOS verification and signing requirements](../docs/native-ios-verification.md)
for Apple Silicon Simulator support and physical-device acceptance results.

## Run on Apple Silicon

```sh
export PATH=/opt/homebrew/opt/rustup/bin:$PATH
cd native
cargo run --release --bin pg-run -- <GAME_MIRROR_PATH>
```

The mirror is read-only. Default arguments match `site/homepage.html`. Append
`--` and engine options to add overrides. `PG_LOW=1` adds the page's low-memory
options. `PG_RUN_SECONDS=10` stops and joins desktop workers after ten seconds.
Without it, the loading-screen runtime stays alive. `PG_RUNTIME_DIR` overrides
the default cache and writable files directory, `native/target/pg-runtime`.

For the HTTP backend, pass the mirror server's base URL instead of its folder:

```sh
PG_RUN_SECONDS=10 cargo run --release --bin pg-run -- http://localhost:8000
```

The server must expose `/data/manifest.json`, `/data/<manifest path>` with Range
responses, and `/b/8b0b5899ed/game.wasm`. Optional bootsets are prefetched. The CLI
downloads the original module into its ignored runtime directory; `PG_BUILD_DIR`
can instead point at a local directory containing `game.wasm`. HTTP demand reads
stream directly into claimed shared-memory slots; prefetch uses a bounded 48 MB
cache and separate workers. Disk reads use `pread` and a bounded open-file cache.

`PG_JIT=off` selects Pulley. Wasmtime currently rejects this module's threads
configuration under Pulley, so it does not boot; see [measurements](MEASUREMENTS.md).

## C ABI

`include/pg.h` declares the ABI. Cargo emits a static library and a dynamic library.
`pg_start` accepts the JSON configuration from the design and prepares the runtime
on a background thread. Its return value reports whether startup was accepted;
poll `pg_status` for compilation, running state, or startup errors. The status
pointer must be copied before the next status call. Surface detach waits for the
render worker to release its surface before the platform releases the window.
Desktop stop uses epochs, wakes atomic waiters, and joins workers. Phone stop
returns -1, as required by the design.

Log callbacks can originate on any thread. Each delivered line remains allocated
after the callback returns so a Dart `NativeCallable.listener` can consume it.
Copy its contents, then call `pg_free_log_line` exactly once. To close a listener,
unregister it, drain and free queued messages until `pg_pending_log_lines()` is
zero, then close it. Native callbacks must enqueue work rather than synchronously
calling stop or changing the callback. Start/stop control calls are serialized.

Serialized module files are trusted executable cache artifacts. Keep `cache_dir`
private to the application; do not accept serialized modules supplied with game
data. Cache keys include module SHA-256, Wasmtime version, architecture, OS, and
the memory-cap configuration.

## Verification

```sh
cargo test
cargo build --target aarch64-apple-darwin
cargo build --target aarch64-apple-ios
```

Android builds require the NDK compiler/linker, for example:

```sh
export ANDROID_NDK_HOME="<ANDROID_NDK_PATH>"
export CC_aarch64_linux_android=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android26-clang
export AR_aarch64_linux_android=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/darwin-x86_64/bin/llvm-ar
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$CC_aarch64_linux_android
cargo build --target aarch64-linux-android
```

Tests need no game files. They cover fake-memory I/O completion, errors, EOF,
hints, errno translation, heap-growth candidates, asm constants, import rejection,
invoke/longjmp stack restoration, pthread startup ordering, mailbox persistence,
stop during an indefinite atomic wait, and deferred log-message ownership.
Mobile compilation is verified; device execution is not.

## Port provenance and scope

The host behavior comes from this repository's scripts:

- `site/game.js`: import glue, syscall layouts, asm constants, proxy dispatch,
  `invoke_*`, longjmp, pthread stack/TLS startup, and mailbox/cleanup handlers.
- `site/io_worker.js`: manifest, read-table completion, hint publication and
  lapping, URL encoding, EOF bounds, bootset ranges, and retry rules.
- `site/homepage.html`: engine options and input-block offsets.
- `site/wgpu_worker.js`: GPU ring header and ready/drain notifications.

No GPL implementation was fetched or copied. No game assets belong in this
crate. The syscall filesystem writes only into `support_dir`; data backends are
read-only. Unknown imports and asm constants produce explicit errors.

Startup exception and pthread fixtures verify the risky ordering. Longer-running
engine behavior, asynchronous main-thread proxy scheduling, device memory limits,
and phone JIT availability still need validation in later integration work.
Render/audio QoS promotion currently uses engine log role prefixes. Dependency
notices are bundled with the Flutter launcher. Audio dependency notices are in
[THIRD_PARTY_NOTICES_AUDIO.md](THIRD_PARTY_NOTICES_AUDIO.md).

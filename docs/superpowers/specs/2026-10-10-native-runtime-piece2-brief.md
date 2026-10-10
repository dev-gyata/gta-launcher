# Piece 2 brief: GPU renderer

You are implementing **piece 2 (GPU renderer)** of the native runtime. Read first:

- `docs/superpowers/specs/2026-10-10-native-runtime-design.md` (the design; piece 2 is outlined there),
- `native/README.md`, `native/MEASUREMENTS.md` (piece 1, done: the game boots and emits GPU commands into a ring that
  `native/src/gpu.rs` only drains).

Work on the current branch `feat/native-runtime`, in `native/`.

## Goal

Replace the GPU stub with a real renderer: a Rust port of **our** `site/wgpu_worker.js` on the `wgpu` crate (Metal on this
Mac), so the game's loading screen and then the world render natively.

Done when, on this Mac (Apple Silicon):

1. `PG_MODE=sandbox PG_SHOT_DIR=<dir> PG_RUN_SECONDS=<n> cargo run --release --bin pg-run -- /Users/airdev/Downloads/playgta5-offline/mirror/playgta5.com`
   reaches the world (Sandbox Mode on the GTA V map) and writes PNG screenshots of presented frames that show the world
   rendered correctly (sky, terrain, buildings, the player; correct colours, no missing or garbage textures).
2. `pg-run --window …` (or `PG_WINDOW=1`) shows the game in a window at the same time.
3. wgpu validation errors are 0 (count and log them once per distinct message, like the worker does), and the frame rate and
   draws per frame are logged every few seconds and reported through `pg_status` (`fps`).

## What to port

`site/wgpu_worker.js` is the source of truth: the ring protocol and every opcode (the `OP` table at its top), DXGI format
mapping, the D3D11-state-to-WebGPU translation (shaders, input layouts, blend/depth/raster states, render targets, clears
folded into passes, viewports/scissors), the uniform ring and constant-buffer packing, bind-group caching, pipeline
creation and caching (async in the browser: compile on background threads here and skip draws while a pipeline is pending,
as the worker does), copies/resolves/readbacks/fences, compute (`DISPATCH`), mip generation, occlusion queries, the
screenshot op and the fps reporting. Port its behaviour and its comments' reasoning; keep the same structure where
practical so the two can be compared, and split it into modules under `native/src/gpu/` (no 3,000-line file).

- **Shaders:** WGSL files and their index come from the mirror: `<mirror>/b/8b0b5899ed/shaders/` (`index.json` + files);
  the launcher overrides the index with `site/shader-index.json` (served at `/b/8b0b5899ed/shaders/index.json`): use the
  launcher's index. Read them from disk for folder sources and over HTTP otherwise, like the data back ends. Port the
  worker's WGSL rewriting (uniform packing, inter-stage location remapping, variants) exactly.
- **BC textures:** use the GPU's BC formats when the adapter has `TEXTURE_COMPRESSION_BC`; otherwise decode on upload: port
  `site/bc_decode.js` (bcdec, MIT: keep its licence header) to `native/src/gpu/bc_decode.rs` with the same API shape, and port
  the worker's decode paths (`mapFormat`'s `decode`, `uploadTexture`, `copyRegion`, `copyBlocksDecoded`). `PG_BCDECODE=1`
  forces decoding for testing on this Mac. Unit-test the decoder (the JS version was verified byte-exact against bcdec;
  include a few known-answer blocks per format, generated with the JS decoder via `node`).
- **Surface:** an offscreen colour target is always the swap chain stand-in; `PRESENT` copies it to the window surface when
  there is one (winit window in `pg-run`; later `pg_attach_surface` from the launcher: implement that C function now for
  a `CAMetalLayer*` / `ANativeWindow*`, untested on phones is fine). PNG screenshots come from the offscreen target.
- **Start mode and input:** `PG_MODE=story|sandbox|sandbox_env_test` writes the start-mode word (`site/homepage.html`:
  `startModeWord` at input block + 440; 1 story, 2 sandbox, 3 sandbox on env_test). Keyboard/mouse from the winit window into
  the input block (port `installInput` in `site/homepage.html`: key bytes, mouse words, focus, pointer lock) so the window is
  playable. Audio stays a stub.
- **Background:** a `suspended` flag the GPU thread honours (stop presenting, keep draining) and `pg_set_suspended(bool)` in
  the C ABI.
- **Resize:** follow the window size through the input block's `winW`/`winH` words like the page does.

## Rules

- Port only from our files. Do **not** fetch or copy code from github.com/wakeupbrk/muguet or any other GPL project.
- Never modify the mirror or `game.wasm`; never commit game data, shaders from the mirror, or screenshots of the game.
- Do not touch the Flutter app (`lib/`, `site/`, platform folders). `.gitignore` has an uncommitted change by the user:
  leave it as it is.
- **Do not run git add/commit/push** (your sandbox cannot write `.git`): leave the work uncommitted; it will be reviewed
  and committed afterwards.
- Rust: `export PATH=/opt/homebrew/opt/rustup/bin:$PATH`. Keep `cargo test` and `cargo clippy` passing. For iOS and Android
  only run `cargo check --target aarch64-apple-ios` / `aarch64-linux-android` (no full cross builds: they take gigabytes).
  Do not keep copies of `game.wasm` or downloads inside the repository; use `$TMPDIR`.
- Keep the piece 1 behaviour: all existing tests pass; `Runtime::prepare` still refuses unknown modules.
- Look at the screenshots you produce (you can read PNGs) and fix what looks wrong before reporting; say plainly what
  still looks wrong.
- If something needs a decision from the user, stop and put it in the report instead of guessing.

## Final report (your last message), in plain English

1. How far rendering gets, with the paths of 3–5 representative screenshots (in `$TMPDIR`, not the repo) and what each shows.
2. Numbers: fps and draws per frame at the loading screen and in the world, validation error count, time to first
   presented frame, memory footprint in the world.
3. What does not work or was not ported, and open questions.
4. Files added or changed.

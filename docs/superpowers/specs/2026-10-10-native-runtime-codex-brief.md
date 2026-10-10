You are implementing **piece 1 (runtime core)** of the native runtime described in
`docs/superpowers/specs/2026-10-10-native-runtime-design.md`. Read that spec fully first; it is the source of truth.

Repository: this Flutter launcher. Work on the current branch `feat/native-runtime`. Create the Rust crate in `native/`.

Goal: `cargo run --release --bin pg-run -- /Users/airdev/Downloads/playgta5-offline/mirror/playgta5.com` boots
`b/8b0b5899ed/game.wasm` from that mirror (plain folder, disk back end) with wasmtime/Cranelift on this Mac (Apple Silicon),
mounts the game archives, loads data, and reaches the engine's first GPU commands (the GPU ring head moves), with no traps
and no unknown imports. GPU, audio and input are stubs in this piece, exactly as the spec says.

Rules:
- Port behaviour from OUR files: `site/game.js` (minified Emscripten glue: search `function _<name>` / `function ___<name>`,
  `ASM_CONSTS`, `invoke_*`, pthread worker start), `site/io_worker.js` (read-table protocol, documented at its top),
  `site/homepage.html` (engine args, input block), `site/wgpu_worker.js` (GPU ring header). Do not copy code from any GPL
  project (in particular github.com/wakeupbrk/muguet); do not fetch it.
- Never modify `game.wasm` or anything under the mirror folder. Never commit game data.
- Do not touch the Flutter app (`lib/`, `site/`, platform folders) in this piece, except adding `native/target/` to `.gitignore`
  if needed. Note: `.gitignore` has an uncommitted change by the user (adds `game-data`): keep it, do not commit it.
- Commit in small steps on this branch with clear messages, ending each message with
  `Co-Authored-By: Codex <noreply@openai.com>`. Do NOT push. Do not create PRs.
- Rust: `export PATH=/opt/homebrew/opt/rustup/bin:$PATH` (rustup, stable toolchain). Targets aarch64-apple-ios and
  aarch64-linux-android are installed; check they build (`cargo build --target …`, no game needed) at the end.
- Unit tests as listed in the spec's "Testing" section (I/O protocol against a fake memory, errno mapping, heap growth,
  asm-const dispatch). `cargo test` must pass.
- Port the pthread start, mailbox and exception (`invoke_*`, `_emscripten_throw_longjmp`, `setThrew`) logic line by line
  from game.js; these are the risky parts.
- If you get stuck on something that needs a decision from the user, stop and write it down in the final report instead of guessing.

Final report (your last message), in plain English:
1. What works: the furthest point the game reaches with `pg-run`, with the relevant log lines.
2. Measurements from the spec: Cranelift compile time, cached start time, time to first GPU command (and Chrome's, if you can't
   measure it say so), Pulley boot if you got to it.
3. What doesn't work yet / open questions.
4. The list of commits.

# GPU renderer implementation plan

Goal: execute the game's D3D11 command ring with wgpu on Metal, preserving the browser worker's resource, shader and state translation.
Spec: ../docs/superpowers/specs/2026-10-10-native-runtime-design.md and the piece 2 brief.

Constraints: port only repository sources; mirror is read-only; no game assets or screenshots in the repository; no Git mutations; preserve piece 1 tests and unknown-module rejection; changes confined to native/.

- [ ] Port BC1–7 decoder and known-answer fixtures from site/bc_decode.js; verify all modes against Node.
- [ ] Port DXGI mapping, resources, uploads (including forced BC decode), views, copies, resolves, mips, readbacks and queries into gpu/resources.rs and gpu/formats.rs.
- [ ] Port WGSL loading, uniform packing, reflection and variants into gpu/shaders.rs; launcher shader-index.json overrides the mirror index.
- [ ] Port D3D bindings and state to gpu/state.rs and asynchronous pipeline, bind group and uniform caches to gpu/pipeline.rs; handle draws and compute.
- [ ] Replace gpu.rs drain stub with validated ring consumption; retain 64-bit addresses and publish completion/ready counters.
- [ ] Implement offscreen presentation, PNG readback, winit/C surface attachment, suspension, timing and status reporting.
- [ ] Port homepage start mode and window input, resize and focus to input.rs and pg-run.rs.
- [ ] Run cargo test/clippy and mobile cargo check; run real sandbox and forced-decoding smoke tests, inspect PNGs, fix validation and visible issues, document measured outcomes and gaps.

Execution: subagent-driven-development skill, independent modules delegated with explicit interfaces; root integrates and tests the real game. User's branch/no-commit requirements override skill worktree and commit steps.

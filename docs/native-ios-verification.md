# Native iOS verification

## Latest acceptance status (2026-10-11)

Latest measurements and regressions are recorded in [the native mobile investigation report](verification/native-mobile-2026-10-11.md). Several ten-minute Simulator runs reached a visible GTA V world without the historical texture-release failure. Audio sample delivery and background/resume were verified; independently audible sound and physical-controller input remain unverified.

A subsequent resize investigation reproduced a Wasm trap during minimap rendering immediately after hiding startup chrome resized the live game view. The startup bar now overlays a full-size view and its removal preserves view bounds and engine resolution. Native surface updates also preserve the selected rendering scale. Final acceptance of that correction is recorded in the linked report; the underlying texture-release/allocator failure remains open.

The query destruction/completion ordering regression passes. Inspection of the shipped module found that its separate query-result slots are not freed by the inspected query destructors, so that test does not demonstrate a real freed-allocation overwrite. No speculative source-resource readback guards were added.

Android's earlier minimap out-of-bounds trap remains distinct from memory-pressure terminations. Further Redmi testing was stopped at the user's request. Android release compilation remains verified. iPhone 11 acceptance is still blocked by provisioning capabilities and JIT prerequisites.

Work remains uncommitted on `feat/native-runtime`, based on `dccc979`. The user's `.gitignore` change is preserved. Game assets remain outside the app.

## Implementation

- iOS 18 minimum across Runner, CocoaPods and App.framework metadata.
- UIKit `CAMetalLayer` surface, physical-pixel resize and rotation, acknowledged detach before releasing the layer, foreground reattach.
- iOS native launch from existing folder/server sources; shared touch overlay with safe areas, multitouch cancellation and physical-controller handover.
- `GCController.extendedGamepad` standard mapping, one retained controller, optional controller haptics, neutral input on lifecycle transitions.
- CPAL stereo playback coordinated with `AVAudioSession`, interruption/route notifications and app/scene activity. Runtime suspension discards stale queued audio.
- Actionable JIT failure before compiling or reserving game memory. The incompatible threaded interpreter is rejected on iOS.
- Apple Silicon Simulator runtime built with `aarch64-apple-ios-sim` and `iphonesimulator`; Intel Simulator support is excluded.
- Both memory capabilities requested in `Runner.entitlements`. `tool/package_ios.py` preserves them as `SigningEntitlements.plist` in the unsigned IPA. A re-signer must apply them using an authorizing profile; metadata alone grants no capability.

## Automated checks (2026-10-11)

| Check | Result |
| --- | --- |
| Rust library tests, no default features | 54 passed, including actual Metal validation, GPU-generated indirect argument readback and float32 sampling/gather |
| Clippy, library, no default features | Completed with 24 existing warnings; strict `-D warnings` fails |
| Flutter analysis | No issues |
| Flutter unit/widget tests | 117 passed |
| Native device target check | Passed, `aarch64-apple-ios`, SDK iPhoneOS, minimum 18.0 |
| Native Simulator target check | Passed, `aarch64-apple-ios-sim`, SDK iPhoneSimulator, minimum 18.0 |
| UIKit XCTest | Ten passed: pixel sizing/rotation, detach acknowledgement/lifetime, inactive creation, synthetic Simulator controller filtering and five audio deactivation retry cases |
| Simulator debug build | Passed; arm64 runtime framework bundled; minimum OS 18.0 |
| Unsigned device release build | Passed; arm64 runtime framework bundled; minimum OS 18.0 |
| IPA packaging | Passed; runtime and signing entitlement metadata included; approximately 17 MB compressed |

## Environment and acceptance

Host: Apple M4 Pro Mac, 24 GB RAM. Simulator: iPhone 17 Pro, iOS 26.4, device ID `<SIMULATOR_DEVICE>`. Game mirror served temporarily at `http://127.0.0.1:18080` with HTTP Range support.

Simulator launcher startup was installed, launched and visually checked. Native gameplay acceptance is recorded below after the integration run; frame counters and draw counts alone do not establish a visible or playable world. Audio callbacks establish sample delivery, not independently heard sound. No physical controller has been verified.

Physical device: iPhone 11, iOS 18.0.1, paired with this Mac. Contrary to the initial assumption, four valid development signing identities are accessible outside the sandbox. Existing profiles do not authorize either requested memory capability. Device acceptance still requires a valid app profile, signed installation and enabled JIT.

## Simulator issues reproduced and corrected

- JIT probing now matches Wasmtime's writable-to-executable mapping transition. The previous simultaneous writable/executable probe rejected a usable Simulator JIT.
- The Simulator reports a synthetic `Gamepad`/`MFi` controller despite no hardware being connected. This Simulator-only entry is excluded so it cannot hide touch controls. Generic MFi controllers remain enabled on physical devices; actual Xbox hardware is untested.
- HTTP asset reads must observe body EOF to return connections to ureq's pool. Stopping exactly at the requested byte count exhausted loopback ports during loading. A regression verifies reuse across buffered and direct shared-memory reads.
- Depth-only views of combined depth/stencil textures use aspect-compatible formats. Metal regression coverage reproduces the old validation failure.
- Native Metal format features enable packed HDR and SNORM render targets. Simulator indirect execution uses GPU argument readback and equivalent direct draws. This adds synchronization overhead. A negative base vertex whose binding offset cannot be represented is reported as unsupported instead of silently drawing incorrect geometry.
- Float32 texture bindings and their associated sampling/gather samplers are specialized when `FLOAT32_FILTERABLE` is unavailable. Unrelated samplers retain filtering. Requested linear float32 sampling uses a logged nearest approximation; capable devices keep the original filtering.
- Newly opened CPAL streams are explicitly paused before publication. Audio-session deactivation retries are bounded and cancelled on reactivation; iOS 18's documented inactive `isBusy` result is handled separately.

The live preview is a temporary Mac window displaying Simulator screenshots once per second; it does not receive touch input. An automation helper installed in the Simulator permits actual device input and lifecycle checks. Neither helper is bundled in the launcher.

## Simulator gameplay evidence

The six-minute `native_ios_game_test.dart` run passed after explicitly selecting **Sandbox → GTA V Map**. The game drew Franklin, buildings, vegetation, the driveway and HUD. [World screenshot](verification/native-ios/simulator-world.png) and [in-game menu screenshot](verification/native-ios/simulator-menu.png) show rendered content, rather than a black view with frame counters.

- World rendering measured approximately 19–32 FPS during the captured interval, with 1,747–1,857 MB footprint. The pause/menu screen measured approximately 63 FPS at 1,875–1,888 MB. These are Simulator measurements on the Mac, not iPhone performance.
- The test delivered simultaneous movement/look and A/RT actions, then cancelled/released them. Native pad mode remained active. Actual Simulator touch opened the in-game menu and operated face buttons. Visual movement/look and return-to-world checks continue in the normal launcher build.
- Stereo 48 kHz sample delivery passed, with more than 34,000 callbacks, 73,216 underrun source frames concentrated in startup, nonzero peak 0.238423 and zero audio-device errors. CoreAudio confirmed two output channels. The user initially reported silence, then “I think I can hear”; audible sound remains tentative. Mac output was External Headphones, 88%, unmuted.
- An earlier run verified actual Home/background and resume: rendering stopped, CPAL callbacks stopped advancing, then both resumed after launch. Stale-audio discard and detach/layer lifetime also have automated coverage.
- No physical controller was connected, so physical controller delivery/reconnect and rumble are not hardware-verified. Exit and iPhone acceptance remain pending.

The successful world run preceded the final gather-association regression fix; the normal launcher is rebuilt with that reviewed fix before final acceptance.

## Reproduce

```sh
flutter test
flutter analyze
cargo test --manifest-path native/Cargo.toml --lib --no-default-features
cargo clippy --manifest-path native/Cargo.toml --lib --no-default-features
FLUTTER_XCODE_ARCHS=arm64 flutter build ios --simulator --debug
FLUTTER_XCODE_ARCHS=arm64 flutter build ios --release --no-codesign
python3 tool/package_ios.py
FLUTTER_XCODE_ARCHS=arm64 flutter test integration_test/native_ios_game_test.dart \
  -d <SIMULATOR_DEVICE>
```

The integration test waits for input readiness and explicitly chooses Sandbox, then GTA V Map. It exercises simultaneous touch actions and cancellation, records FPS/memory/audio diagnostics and leaves time for independent screenshots and lifecycle inspection. Full physical-device world loading remains an acceptance test, not a guarantee.

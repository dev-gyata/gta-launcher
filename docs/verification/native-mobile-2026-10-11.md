# Native mobile investigation and optimization — 2026-10-11

Prepared for `v1.5.0-experimental.1` on `feat/native-runtime`, based on `dccc979`; publication was authorized after verification. Assets, the recognized module hash, source support, signing configuration and the user's `.gitignore` edit are preserved. Further Redmi testing was stopped at the user's request; Android compilation remains checked.

## Confirmed defects and corrections

- Normal launcher startup could create the mobile surface before asynchronous landscape rotation completed, forcing portrait engine dimensions and stretching the landscape output. The surface now waits for landscape on initial creation and remains stable afterward. A widget regression reproduces the race.

- Native input publication and surface attachment replaced the requested scaled rendering dimensions with physical surface dimensions. The regression reproduced 1640 × 640 instead of the requested 820 × 320. Both paths now respect the engine's forced resolution. Absolute pointer coordinates use the same scaled dimensions. Status and launcher diagnostics expose the actual presented back-buffer size.
- Startup chrome occupied space above the native view. Removing it resized live engine resources. An instrumented Simulator run trapped in `grcDevice::SetProgramResources`, during minimap rendering, immediately after resizing from 1312 × 544 to 1312 × 604. The trap was an uninitialized indirect-call element, with no reported GPU validation error. A Flutter regression reproduces the view-bounds change. Chrome now overlays a full-size, persistent native view; hiding it changes neither view bounds nor engine resolution. This corrects the observed resize trigger; it does not prove the underlying engine lifetime failure is resolved in every circumstance.
- Secondary worker failures could overwrite the first Wasm trap. A regression reproduced this and now passes. The first failure and diagnostic snapshot remain retained.
- A fatal runtime failure now suspends GPU/audio and clears held input and vibration. Later focus or lifecycle events cannot reactivate failed gameplay. Queued platform-control activation rechecks failure/activity after asynchronous calls.
- A destruction burst erased all readback evidence from the original 128-event diagnostic tail. Opt-in recording now separately retains up to 64 readback and 64 query-completion events, alongside the 128 general events, sorted and deduplicated. A failing regression demonstrates the original gap. Diagnostics remain disabled by default and contain numeric resource/range/order metadata rather than assets or device identifiers.

## Optimizations retained and verified

Module hashing streams from disk. Full module bytes are loaded only for compilation and released before instantiation; cache trust checks remain enforced. Optional HTTP prefetch is bounded to 48 MiB normally or 8 MiB with the explicit Low-end phone preset. Required reads remain available when hints exceed the cache budget, and validated cached reads avoid a response copy.

CPU-decoded texture uploads use block-aligned tiles and reusable conversion scratch, capped at 4 MiB. Dimensions, mip levels, slices and partial uploads remain covered. Lifecycle/memory-pressure trimming only removes expendable HTTP cache entries.

The Simulator's synchronous indirect-draw fallback now reuses a 20-byte GPU staging buffer instead of allocating a new GPU buffer per draw. Metal tests still read fresh GPU-generated arguments, including pending compute writes, indexed/non-indexed layouts, offsets and negative base vertices. Synchronization remains necessary; this does not establish a measured FPS gain.

The Low-end phone preset remains optional: low graphics, shadows off, 50% render scale, 30 FPS cap and 8 MiB HTTP cache. Saved options are preserved until explicitly applying it, and individual settings remain editable. Experimental labels, gameplay chrome removal, launcher options and failure/exit access remain available.

## Ownership findings and remaining crash investigation

The shipped module's query results are separately allocated 16-byte slots. The inspected query destructors do **not** free those result slots. The query destruction/submission ordering regression therefore establishes completion invalidation ordering, not a demonstrated overwrite of a freed allocation in this module.

Readback CPU storage has a different protocol: the module sets its completion flag before submitting, waits up to approximately 60 seconds, and its destructor can free destination storage before the GPU worker consumes the destruction command. CPU-only staging destinations can have no destruction command. Valid Wasm bounds do not establish allocation ownership. A Metal regression verifies that a valid submitted readback still completes after its **source** is destroyed; source-based cancellation would incorrectly discard that readback.

The historical Simulator texture-release/allocator failure and Android minimap out-of-bounds trap have not been traced to a specific asynchronous write. The new Simulator resize-triggered minimap trap provides a concrete reproduction, but does not establish that all three failures share a cause. No speculative readback guards, heap-cap reductions, asset changes, disabled validation or alternate-map substitutions were added. Raw traces remain outside repository documentation.

## Automated verification

| Check | Result |
| --- | --- |
| Native Rust tests, no default features | 92 passed: 75 library and 17 integration tests |
| Native Clippy, all targets | Completed with 24 pre-existing warnings |
| Flutter analysis | No issues |
| Flutter unit/widget tests | 134 passed |
| Documentation privacy tests | 3 passed; repository scan found 0 findings after report generation |
| Android arm64 release build | Passed; native runtime bundled; no further Redmi run |
| iOS arm64 unsigned release build | Passed; app and runtime binary target iOS 18 |
| Apple Silicon Simulator build | Passed; simulator runtime bundled |

Coverage includes ring bounds/wraparound/underruns/resampling, pad validation and releases, cache budgets/eviction/cached reads, tiled conversion, valid readbacks after source destruction, query completion invalidation, first-trap retention, fatal activity gating, scaled sizing, stable platform-view bounds/state, touch cancellation/handover and launcher options/error access. Synthetic bounds or ownership tests do not prove the real module's allocator cannot be corrupted.

## Runtime observations

Host: Apple M4 Pro Mac, 24 GB RAM. Simulator: iPhone 17 Pro, iOS 26.4. Tests explicitly selected **Sandbox → GTA V Map**, using the same recognized module and mirror assets. The prepared-source tests used the launcher's `MirrorServer` and `HttpMirrorSource`; assets remained outside the app bundle.

| Run | Result and observations |
| --- | --- |
| Simulator, standard graphics through direct HTTP | Ten-minute world interval passed. Visible downtown world, scripted movement/look and touch release; background/resume paused and restored callbacks. Approximately 6–10 FPS, sampled process peak 2154 MB; audio underruns 75264 frames, errors 0. |
| Simulator, Low-end preset through direct HTTP | Ten-minute interval passed. Approximately 8–14 FPS; sampled peak 2265 MB; audio underruns 74240 frames, errors 0. Independent screenshots were not captured during this run. |
| Simulator, Low-end preset through prepared HTTP source, before scale correction | Ten-minute interval passed. Visible world and in-game map menu; background/resume verified. Approximately 28–31 FPS in that scene, sampled peak 2578 MB; audio underruns 84992 frames including resume, errors 0. |
| Simulator, forced half resolution, before chrome layout correction | Ten-minute interval passed, actual back buffer 1312 × 544. Scene and host workload differed; this is not a controlled optimization comparison. |
| Simulator, dynamic resize investigation | Failed immediately after startup-bar removal changed resolution. Wasm minimap trap retained; no GPU validation error. Dynamic scaling was removed; fixed scaled resolution and stable view bounds are used. |
| Simulator, final overlay layout | Ten-minute world interval passed, including a short background/resume cycle. Visible GTA V world, touch movement/look and simultaneous A/RT release, Experimental/options/exit access and audio sample delivery verified. Actual back buffer stayed 1312 × 604, with zero resize messages and zero validation errors. Sampled process peak 2350 MB; final audio callbacks 59997, underruns 80896 frames (80384 during startup and 512 on resume), nonzero peak samples, errors 0. |
| Mac, final overlay layout and Low-end preset | Passed rendering, keyboard movement, non-silent audio sample delivery, options and clean runtime shutdown in 38 seconds. Approximately 31 FPS; process memory 2656 MB at world entry; 1972 audio callbacks, 75776 underrun frames, errors 0, validation errors 0. |

These are separate scene observations, not an isolated before/after performance benchmark. Sandbox spawn/scene contents varied, and builds or other runtime tests sometimes overlapped. Audio underruns include startup starvation and lifecycle transitions; nonzero callback/sample counters do not establish independently audible sound.

Screenshots were inspected for actual world content, rather than accepting frame counters or a black surface:

- [Simulator world and touch controls](native-mobile/simulator-world.png)
- [In-game map menu from the earlier prepared-source run](native-mobile/simulator-game-menu.png)
- [World after resume](native-mobile/simulator-resumed.png)
- [Game map menu from the final normal launcher](native-mobile/simulator-normal-game-menu.png)

The final run completed in 11 minutes 38 seconds including startup. Its non-suspended FPS observations were approximately 7–23 FPS in a Sandy Shores scene on the GTA V map, mostly 8–12 FPS; a brief suspension reported 0 FPS. Native Metal on the Simulator lacks capabilities available on physical hardware, requiring synchronous emulation. This is a stability result, not an iPhone FPS guarantee. Lifecycle audio callbacks held at 41294 while suspended, then advanced after resume. The ten-minute test interval included that short suspension; screenshots independently confirm world rendering before and after it. A separate normal-launcher check then started from portrait, selected Sandbox → GTA V, rendered at 1312 × 604 with correct landscape proportions, opened the real game map menu through touch, and used Launcher options → Exit to launcher. The phone process exited with status 0 after the cleanup path. That short run reached approximately 1842 MB process memory and 29–31 FPS near world entry/menu; it is not another ten-minute acceptance run. Audio delivery had nonzero peaks, no reported playback/validation errors, and 87552 underrun frames accumulated during startup.

## Controllers and physical iPhone

Android and iOS use the standard buttons, sticks and analog triggers; mode/map menus and compatible rumble are implemented. macOS detects a Bluetooth **DualSense Wireless Controller** with an extended gamepad profile. The running Simulator has not received it and still shows touch controls. The usual Simulator UI/controller-forwarding application is unavailable in this local Xcode installation. Physical input, rumble and reconnect acceptance are therefore **not verified**, despite successful host detection.

The iPhone 11 on iOS 18.0.1 still needs an authorizing provisioning profile, signed installation and enabled JIT. Available profiles do not authorize both requested memory capabilities. No physical-device gameplay or memory acceptance is claimed; Simulator success does not establish either.

## Artifacts and reproduction

- Unsigned device IPA: `build/ios/ipa/playgta5-launcher-ios-unsigned.ipa`, approximately 17.3 MiB. Runtime bundled; both memory entitlement keys preserved in `SigningEntitlements.plist`. Packaging normalizes Flutter-generated runtime framework metadata to the binary's actual iOS 18 floor. Metadata alone grants no signing capability.
- Android arm64 APK: `build/app/outputs/flutter-apk/app-release.apk`, approximately 40.3 MiB. Flutter application code and the game runtime target ARM64. Some ancillary plugin libraries also contain other ABIs; these do not provide a runnable launcher on those architectures.
- Packaged app version: `1.5.0+9`; release tag: `v1.5.0-experimental.1`.
- Normal Simulator launcher: `build/ios/iphonesimulator/Runner.app`, refreshed after integration testing.

```sh
cargo test --manifest-path native/Cargo.toml --no-default-features
cargo clippy --manifest-path native/Cargo.toml --all-targets --no-default-features
flutter analyze
flutter test
FLUTTER_XCODE_ARCHS=arm64 flutter test integration_test/native_ios_game_test.dart \
  -d <SIMULATOR_DEVICE> --dart-define=GPU_DIAGNOSTICS=true \
  --dart-define=LOW_END=true --dart-define=PREPARED_SERVER=true \
  --dart-define=DURATION_SECONDS=600
flutter test integration_test/native_game_page_test.dart -d macos \
  --dart-define=MIRROR=<GAME_MIRROR> --dart-define=LOW_END=true
flutter build ios --release --no-codesign
python3 tool/package_ios.py
flutter build apk --release --target-platform android-arm64
python3 tool/test_docs_privacy.py
python3 tool/scan_docs_privacy.py
```

Serve the game mirror through a temporary loopback HTTP server with Range support before the Simulator test. The harness defaults to `http://127.0.0.1:18080`; it then starts the same prepared-server path as the launcher. Keep raw dumps, private paths, identifiers and signing material outside documentation. The scan reports locations/categories without printing matched values. Documentation cleanup does not rewrite Git history.

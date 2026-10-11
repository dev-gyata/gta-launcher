# Native sound and controls

Implemented on `feat/native-runtime`, continuing from `dccc979`. Changes remain
uncommitted and unpushed. The pre-existing `.gitignore` edit is preserved.

## Behavior

- Runtime-owned CPAL 0.16.0 audio uses CoreAudio on Mac and AAudio on Android.
  The validated 64-byte-header ring supplies stereo float samples at 48 kHz.
  Device callbacks use fixed storage, emit silence on underrun, and retain shared
  memory until the output stream closes. Rate fallback uses sample-and-hold
  resampling; 48 kHz is preferred. Device formats and channel counts are converted.
- Audio focus, suspension and device changes pause or reopen playback. Resume
  discards stale queued samples. Native status exposes playback, errors,
  callbacks, peak and underrun-frame counters. Failures do not terminate the game.
- Android native input and Mac `GCController.extendedGamepad` retain one active
  controller until disconnect. Standard buttons, sticks and analog triggers feed
  one C ABI/Dart state. The verified engine hash/layout gates direct pad writes;
  unrecognized layouts use keyboard/mouse fallback with separate key ownership.
- A selects Story/GTA V, X selects Sandbox/GTA VI, and B returns. Selection
  buttons remain consumed until release. Optional platform rumble is forwarded.
- Android touch controls share that pad path: floating movement, drag look,
  face/shoulder/trigger/D-pad buttons, stick clicks, View and Menu. Multitouch
  ownership and cancellation are preserved. Physical connection hides and resets
  touch; disconnect restores it. Focus loss and lifecycle changes clear held input.
- **Play natively** prepares HTTP, ZIP and torrent sources without opening Chrome.
  Local mirrors can launch directly. Phone exit suspends audio, releases input and
  vibration, detaches the drawing surface, then closes the launcher. Mac stops and
  joins the runtime. Surface release is acknowledged by the render worker.
- iOS game-view work remains deferred. Android API 26 and macOS 12 targets remain.
  Audio notices and license texts are included in Flutter assets.

## Automated verification, 2026-10-10

| Check | Result |
| --- | --- |
| `cargo test` | 54 tests passed, including 12 audio tests, pad/input and surface-lifetime regressions |
| `cargo clippy --all-targets` | Passed; warnings remain, so this is not a warning-free result |
| `flutter test` | 112 tests passed |
| `flutter analyze` | No issues found |
| `cargo check --target aarch64-apple-ios --no-default-features` | Passed; no full iOS build or iOS view |
| Android API-26 NDK `cargo check --target aarch64-linux-android --no-default-features` | Passed |
| Android release APK, arm64 | Built and installed on the Redmi |
| Mac production launcher | Apple Silicon release build passed; opened for review |
| Mac native-page integration | Passed; world rendering, injected analog pad ABI, nonzero audio samples and stopped state verified |

Rust tests cover ring bounds/alignment/capacity, wraparound and counter rollover,
underrun silence, rate conversion, lifetime/suspension transitions, pad validation,
analog mapping, independent input ownership and release. Flutter tests cover menu
consumption, physical/touch handover, simultaneous touch actions, cancellation,
post-reset pointer movement and direct native HTTP source preparation.

## Hardware and acceptance limits

**Mac:** Apple Silicon Mac, built-in audio output. An automated foreground run
loaded the world at about 50–53 FPS and 3.99 GB resident footprint. Its audio stream
reported 1,168 callbacks, 78,848 underrun frames and a nonzero peak (149,272 in the
ring's millionths scale). No audio error was reported. A repeated run is recorded
below. The renderer reported 750 validation errors; these are separate from audio
and input validation and remain an existing renderer issue. The final integration
run passed in 27 seconds: 49.6 FPS at world entry, 3,649 MB footprint, 1,470 audio
callbacks, 77,824 underrun frames, peak 74,649, and clean stopped state. Its later
FPS sample was zero after keyboard input; sustained movement/rendering still
requires hands-on acceptance, rather than inferring it from the ABI assertion.
The installed Xcode 27 `lipo` rejected multi-architecture `-verify_arch`; the
production build used `FLUTTER_XCODE_ARCHS=arm64 flutter build macos --release`.

**Redmi:** model `25028RN03A`, approximately 2.8 GB RAM, USB connected. Direct native
HTTP launch did not open Chrome. This test used a temporary loopback mirror server
on the Mac and an ADB USB reverse; that server was stopped after verification.
The loading screen recovered at 50 FPS and 796 MB
native footprint after Home/foreground. One memory snapshot reported 883,527 KB
RSS, 1,058,583 KB PSS (including swap accounting), and 245,918 KB swap PSS.
Android AudioFlinger showed an active 48 kHz stereo track belonging to the game,
zero active game tracks in the background, and a reopened active track on resume.
The track was removed and the process exited after Launcher was pressed.
Native ring underrun/peak counters were not captured from this release-phone run;
Android mixer counters must not be treated as the native ring counters.

These are automated/runtime checks, not listening or hands-on gameplay approval.
No physical controller was connected on either device. Analog engine writes and
button mapping are tested, but actual Xbox movement/look/triggers, reconnect,
controller menu delivery and rumble still require hardware acceptance. Output-route
changes need a headset/controller hardware check. A 6–8 GB Android device is needed
for world-loading, touch gameplay and physical-controller acceptance. The Redmi
loading test does not establish playable world performance.

## Android emulator attempt, 2026-10-10

Tested the existing `Pixel_8_Pro_API_36` arm64 AVD with an 8 GB RAM override,
host graphics, and a cold boot without saving/loading snapshots. The host is an
Apple M4 Pro Mac with 24 GB RAM. The guest reported 8,129,336 KB total RAM and
Vulkan support; emulator logs selected the M4 Pro through the Metal-backed Vulkan
path. The existing release arm64 APK was installed. A loopback HTTP mirror was
connected through `adb -s emulator-5554 reverse tcp:8131 tcp:18080`.

The game compiled and drew the loading screen at 57–63 FPS. The first run entered
Story Mode's North Yankton title at approximately 1.8 GB footprint but did not
advance into visible gameplay. After restart, Sandbox and GTA V Map were selected
explicitly through the launcher menu. That run passed the legal loading screen,
then showed a black game view with the Flutter touch overlay still visible.
Reported FPS ranged from 14 to 27; native footprint reached roughly 2,088 MB.
One memory snapshot reported 2,128,192 KB RSS, 1,992,163 KB PSS and zero swap.
The guest still had 4,283,224 KB available RAM. No game crash or memory kill was
observed. AudioFlinger showed an active 48 kHz stereo game track; listening and
native ring underrun counters were not verified.

Touch Menu was tried with both a tap and a 500 ms hold; drag-to-look was also
tried. Neither produced a visible game-state change. This does not establish that
the engine received them. The unresolved black view prevents movement/look and
playability acceptance. Its cause has not been diagnosed: this observation must
not be attributed to insufficient RAM or automatically to an emulator driver.
More memory is necessary for the Redmi test, but is not sufficient evidence that
the current native build is playable. The emulator and loopback source remain
open for inspection. Existing AVD configuration was not edited.

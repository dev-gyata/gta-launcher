import 'dart:io' show Platform;

import '../server/site_files.dart';
import '../native/pg_runtime.dart';
import 'device.dart';
import 'game_options.dart';

/// Whether the low-memory profile applies to a native run: chosen, or left automatic on a phone or tablet.
bool nativeLowMemory(GameOptions options) =>
    options.graphics == GraphicsProfile.low ||
    (options.graphics == GraphicsProfile.auto && isMobile);

/// Fixed engine resolution; the native surface can resize independently.
({int width, int height}) nativeRenderSize(
  GameOptions options, {
  required int width,
  required int height,
}) {
  int even(double value) => (value / 2).round() * 2;
  return (
    width: even(width * options.renderScale).clamp(320, 3840),
    height: even(height * options.renderScale).clamp(240, 2160),
  );
}

/// The engine's command line for the native runtime: what site/homepage.html passes in the browser, built from the
/// same game options. [width] and [height]: the size of the game view in pixels.
List<String> nativeEngineArgs(
  GameOptions options, {
  required int width,
  required int height,
  int? cores,
}) {
  final low = nativeLowMemory(options);
  // every engine thread costs memory and the engine sizes its thread count from the core count
  final useCores = low ? 2 : (cores ?? Platform.numberOfProcessors);
  final size = nativeRenderSize(options, width: width, height: height);
  return [
    '-rootdir=/game/',
    '-wgpu',
    '-nodisplaycalibration',
    '-noSocialClub',
    '-pc:nosocialclub',
    if (options.newGame &&
        (options.startMode == StartMode.story ||
            options.startMode == StartMode.ask))
      '-noautoload',
    '-nonetwork',
    '-output',
    '-width=${size.width}',
    '-height=${size.height}',
    '-forceResolution',
    '-Script_all=warning',
    '-replay_all=warning',
    '-fastscriptcore',
    '-frameLimit=${switch (options.frameCap) {
      FrameCap.fps30 => 2,
      FrameCap.uncapped => 0,
      FrameCap.fps60 => 1,
    }}',
    if (useCores <= 2) '-numCores=$useCores',
    if (low) ...[
      '-textureQuality=0',
      '-pedVariety=0',
      '-vehicleVariety=0',
      '-shadowQuality=${options.lowMemoryShadows ? 0 : -1}',
      '-reflectionQuality=0',
      '-particleQuality=0',
      '-grassQuality=0',
      '-cityDensity=0',
      '-lodScale=0',
      '-pedLodBias=0',
      '-vehicleLodBias=0',
    ],
  ];
}

/// The start mode word of the game's input block (the page's ?mode= and ?map=).
int nativeStartMode(GameOptions options) => switch (options.startMode) {
  StartMode.ask => 0,
  StartMode.story => 1,
  StartMode.sandbox => 2,
  StartMode.sandboxTestMap => 3,
};

/// Where game.wasm is inside a mirror folder.
String nativeBuildDir(String mirror) => '$mirror$buildPath';

/// Readiness is latched so suspension and surface recreation do not restore chrome.
class NativeGameplayReadiness {
  bool ready = false;

  bool update({
    required int mode,
    required int presentedFrames,
    required bool inputReady,
    required bool worldReady,
  }) {
    ready =
        ready || (mode != 0 && presentedFrames > 0 && inputReady && worldReady);
    return ready;
  }
}

/// A fatal runtime failure remains latched across lifecycle changes.
class NativeGameFailure {
  bool failed = false;
  String message = '';

  void update(
    NativeStatus status, {
    required void Function() releaseInput,
    required void Function() stopVibration,
  }) {
    if (status.state != 'crashed') return;
    message = [
      status.crash.isEmpty
          ? 'The native game stopped unexpectedly.'
          : status.crash,
      if (status.gpuError.isNotEmpty) 'GPU: ${status.gpuError}',
      'Open Launcher options and choose Exit to launcher before trying again.',
    ].join('\n\n');
    if (failed) return;
    failed = true;
    releaseInput();
    stopVibration();
  }
}

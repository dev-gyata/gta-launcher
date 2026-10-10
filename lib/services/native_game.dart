import 'dart:io' show Platform;

import '../server/site_files.dart';
import 'device.dart';
import 'game_options.dart';

/// Whether the low-memory profile applies to a native run: chosen, or left automatic on a phone or tablet.
bool nativeLowMemory(GameOptions options) =>
    options.graphics == GraphicsProfile.low || (options.graphics == GraphicsProfile.auto && isMobile);

/// The engine's command line for the native runtime: what site/homepage.html passes in the browser, built from the
/// same game options. [width] and [height]: the size of the game view in pixels.
List<String> nativeEngineArgs(GameOptions options, {required int width, required int height, int? cores}) {
  final low = nativeLowMemory(options);
  // every engine thread costs memory and the engine sizes its thread count from the core count
  final useCores = low ? 2 : (cores ?? Platform.numberOfProcessors);
  final scale = options.renderScale;
  int even(double v) => (v / 2).round() * 2;
  return [
    '-rootdir=/game/',
    '-wgpu',
    '-nodisplaycalibration',
    '-noSocialClub',
    '-pc:nosocialclub',
    if (options.newGame && (options.startMode == StartMode.story || options.startMode == StartMode.ask)) '-noautoload',
    '-nonetwork',
    '-output',
    '-width=${even(width * scale).clamp(320, 3840)}',
    '-height=${even(height * scale).clamp(240, 2160)}',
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

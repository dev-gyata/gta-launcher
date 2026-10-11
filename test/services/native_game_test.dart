import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:playgta5_launcher/native/key_codes.dart';
import 'package:playgta5_launcher/native/pg_runtime.dart';
import 'package:playgta5_launcher/services/game_options.dart';
import 'package:playgta5_launcher/services/native_game.dart';

void main() {
  test('render and pointer dimensions follow the same scaled engine size', () {
    final size = nativeRenderSize(
      const GameOptions(renderScale: 0.5),
      width: 1640,
      height: 640,
    );
    expect(size, (width: 820, height: 320));
    expect(
      nativeEngineArgs(
        const GameOptions(renderScale: 0.5),
        width: 1640,
        height: 640,
      ),
      containsAll([
        '-width=${size.width}',
        '-height=${size.height}',
        '-forceResolution',
      ]),
    );
  });
  test('the engine command line follows the game options', () {
    final args = nativeEngineArgs(
      const GameOptions(),
      width: 2561,
      height: 1440,
      cores: 8,
    );
    expect(
      args,
      containsAll([
        '-wgpu',
        '-nonetwork',
        '-width=2562',
        '-height=1440',
        '-frameLimit=1',
      ]),
    );
    expect(args.any((a) => a.startsWith('-numCores')), isFalse);
    expect(args, isNot(contains('-textureQuality=0')));

    final low = nativeEngineArgs(
      const GameOptions(
        graphics: GraphicsProfile.low,
        lowMemoryShadows: true,
        renderScale: 0.5,
        frameCap: FrameCap.fps30,
        startMode: StartMode.story,
        newGame: true,
      ),
      width: 2560,
      height: 1440,
      cores: 8,
    );
    expect(
      low,
      containsAll([
        '-width=1280',
        '-height=720',
        '-frameLimit=2',
        '-numCores=2',
        '-textureQuality=0',
        '-shadowQuality=0',
        '-noautoload',
      ]),
    );
    expect(
      nativeEngineArgs(
        const GameOptions(frameCap: FrameCap.uncapped),
        width: 100,
        height: 100,
      ),
      contains('-width=320'),
    );
  });

  test('start modes map to the input block values', () {
    expect(nativeStartMode(const GameOptions()), 0);
    expect(nativeStartMode(const GameOptions(startMode: StartMode.story)), 1);
    expect(nativeStartMode(const GameOptions(startMode: StartMode.sandbox)), 2);
    expect(
      nativeStartMode(const GameOptions(startMode: StartMode.sandboxTestMap)),
      3,
    );
  });

  test('physical keys are named by their DOM code', () {
    expect(domKeyCode(PhysicalKeyboardKey.keyW), 'KeyW');
    expect(domKeyCode(PhysicalKeyboardKey.keyA), 'KeyA');
    expect(domKeyCode(PhysicalKeyboardKey.keyZ), 'KeyZ');
    expect(domKeyCode(PhysicalKeyboardKey.digit1), 'Digit1');
    expect(domKeyCode(PhysicalKeyboardKey.digit0), 'Digit0');
    expect(domKeyCode(PhysicalKeyboardKey.f1), 'F1');
    expect(domKeyCode(PhysicalKeyboardKey.f12), 'F12');
    expect(domKeyCode(PhysicalKeyboardKey.numpad8), 'Numpad8');
    expect(domKeyCode(PhysicalKeyboardKey.numpad0), 'Numpad0');
    expect(domKeyCode(PhysicalKeyboardKey.shiftLeft), 'ShiftLeft');
    expect(domKeyCode(PhysicalKeyboardKey.controlRight), 'ControlRight');
    expect(domKeyCode(PhysicalKeyboardKey.metaLeft), 'MetaLeft');
    expect(domKeyCode(PhysicalKeyboardKey.arrowUp), 'ArrowUp');
    expect(domKeyCode(PhysicalKeyboardKey.space), 'Space');
    expect(domKeyCode(PhysicalKeyboardKey.escape), 'Escape');
    expect(domKeyCode(PhysicalKeyboardKey.enter), 'Enter');
    expect(domKeyCode(PhysicalKeyboardKey.backquote), 'Backquote');
    expect(domKeyCode(PhysicalKeyboardKey.audioVolumeUp), isNull);
  });

  test('GPU diagnostics are opt-in for native acceptance builds', () {
    const config = NativeConfig(
      buildDir: '/build',
      dataDir: '/data',
      cacheDir: '/cache',
      supportDir: '/support',
      args: [],
      gpuDiagnostics: true,
    );
    expect(config.toJson(), contains('"gpu_diagnostics":true'));
  });

  test('the run configuration is the JSON the runtime reads', () {
    const config = NativeConfig(
      buildDir: '/m/b/8b0b5899ed',
      dataDir: '/m/data',
      cacheDir: '/c',
      supportDir: '/s',
      args: ['-wgpu'],
      startMode: 2,
    );
    expect(
      config.toJson(),
      '{"build_dir":"/m/b/8b0b5899ed","data":{"dir":"/m/data"},"cache_dir":"/c","support_dir":"/s","args":["-wgpu"],"start_mode":2,"http_cache_mb":48,"gpu_diagnostics":false}',
    );
    final status = NativeStatus.fromJson({
      'state': 'running',
      'fps': 59.5,
      'footprint_mb': 2700,
      'heap_mb': 3072,
    });
    expect(
      (status.state, status.fps, status.footprintMb, status.crash),
      ('running', 59.5, 2700, ''),
    );
  });
}

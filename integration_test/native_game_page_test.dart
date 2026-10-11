// On an Apple Silicon Mac: runs the game with the native runtime inside the launcher's game page, from a mirror folder,
// and checks that it reaches the world, takes keyboard input and stops. The first run compiles the game's code.
//   flutter test integration_test/native_game_page_test.dart -d macos --dart-define=MIRROR=/path/to/playgta5.com
// With --dart-define=SHOTS=/some/folder the runtime also saves screenshots there (its PG_SHOT_DIR).
import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:playgta5_launcher/native/pg_runtime.dart';
import 'package:playgta5_launcher/services/game_options.dart';
import 'package:playgta5_launcher/services/native_controls.dart';
import 'package:playgta5_launcher/ui/native_game_page.dart';

const mirror = String.fromEnvironment('MIRROR');
const shots = String.fromEnvironment('SHOTS');
const lowEnd = bool.fromEnvironment('LOW_END');

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('the native runtime plays in the game page', (tester) async {
    // `flutter test -d macos` can launch its window without activating the app.
    // This test exercises foreground audio, so bring that existing app forward.
    if (Platform.isMacOS) {
      final bundle = Platform.resolvedExecutable
          .split('/Contents/MacOS/')
          .first;
      final activated = await Process.run('/usr/bin/open', ['-a', bundle]);
      expect(activated.exitCode, 0, reason: activated.stderr.toString());
    }
    expect(
      mirror,
      isNotEmpty,
      reason: 'pass --dart-define=MIRROR=<mirror folder>',
    );
    expect(
      NativeRuntime.isBundled,
      isTrue,
      reason: 'this build has no native runtime',
    );
    if (shots.isNotEmpty) {
      final setenv = DynamicLibrary.process()
          .lookupFunction<
            Int32 Function(Pointer<Utf8>, Pointer<Utf8>, Int32),
            int Function(Pointer<Utf8>, Pointer<Utf8>, int)
          >('setenv');
      setenv('PG_SHOT_DIR'.toNativeUtf8(), shots.toNativeUtf8(), 1);
    }
    final temp = Directory.systemTemp.createTempSync('pg-launcher-test');
    final log = <String>[];
    await tester.pumpWidget(
      MaterialApp(
        home: NativeGamePage(
          mirror: mirror,
          // the compiled code is kept between test runs
          cacheDir: '${Directory.systemTemp.path}/pg-launcher-test-cache',
          supportDir: '${temp.path}/game',
          options: lowEnd
              ? const GameOptions(startMode: StartMode.sandbox).lowEndPhone()
              : const GameOptions(startMode: StartMode.sandbox),
          onLog: log.add,
        ),
      ),
    );
    final runtime = NativeRuntime.instance;
    NativeStatus? status;
    var inWorld = false;
    // up to 4 minutes: compiling takes a while the first time, then the world loads
    for (var i = 0; i < 480; i++) {
      await tester.pump(const Duration(milliseconds: 500));
      status = runtime.status();
      if (status.state == 'crashed') break;
      // in the world: hundreds of draws a frame (the loading screens have a handful)
      final last = log.lastWhere(
        (l) => l.contains('draws/frame'),
        orElse: () => '',
      );
      final draws =
          int.tryParse(
            RegExp(r', (\d+) draws/frame').firstMatch(last)?.group(1) ?? '',
          ) ??
          0;
      if (status.state == 'running' && draws > 500) {
        inWorld = true;
        break;
      }
    }
    final frames = log.where((l) => l.contains('draws/frame')).toList();
    debugPrint(
      'status: ${status?.state} ${status?.fps} fps, ${status?.footprintMb} MB; ${status?.crash}',
    );
    debugPrint('last frame line: ${frames.isEmpty ? 'none' : frames.last}');
    debugPrint(
      'surface lines: ${log.where((l) => l.contains('surface') || l.contains('Native runtime')).join(' | ')}',
    );
    expect(status?.state, 'running', reason: log.reversed.take(20).join('\n'));
    expect(frames, isNotEmpty, reason: 'the game never presented a frame');
    expect(
      inWorld,
      isTrue,
      reason: 'loading screen presented, but the world never loaded',
    );

    // hold W for two seconds: the game reads the key from its input block
    await tester.sendKeyDownEvent(
      LogicalKeyboardKey.keyW,
      physicalKey: PhysicalKeyboardKey.keyW,
    );
    for (var i = 0; i < 4; i++) {
      await tester.pump(const Duration(milliseconds: 500));
    }
    await tester.sendKeyUpEvent(
      LogicalKeyboardKey.keyW,
      physicalKey: PhysicalKeyboardKey.keyW,
    );
    for (var i = 0; i < 6; i++) {
      await tester.pump(const Duration(milliseconds: 500));
    }
    debugPrint('after input: ${runtime.status().fps} fps');

    // Exercise the game's analog pad path independently of physical hardware.
    runtime.padState(
      const NativePadState(axes: [.7, 0, .35, 0], triggers: [0, .25]),
    );
    for (var i = 0; i < 4; i++) {
      await tester.pump(const Duration(milliseconds: 500));
    }
    expect(
      runtime.status().padMode,
      'native',
      reason: 'known engine pad layout was not accepted',
    );
    runtime.releasePad();
    final audio = runtime.status();
    debugPrint(
      'audio: ${audio.audioState}, callbacks=${audio.audioCallbacks}, underrun_frames=${audio.audioUnderruns}, peak=${audio.audioPeak}, error=${audio.audioError}',
    );
    expect(audio.audioState, 'playing', reason: audio.audioError);
    expect(
      audio.audioCallbacks,
      greaterThan(0),
      reason: 'the output device never consumed game audio',
    );
    expect(
      audio.audioPeak,
      greaterThan(0),
      reason: 'the game produced only silence',
    );

    // Gameplay chrome has disappeared; exit remains available in launcher options.
    await tester.pump(const Duration(seconds: 1));
    expect(runtime.status().worldReady, isTrue);
    expect(find.byKey(const Key('native-startup-bar')), findsNothing);
    await tester.tap(find.byTooltip('Launcher options'));
    await tester.pump();
    expect(find.text('Experimental'), findsOneWidget);
    await tester.tap(find.text('Exit to launcher'));
    // Stop runs on a real isolate. Wait on its result rather than requesting
    // more rendered frames from the already suspended native game view.
    await tester.runAsync(() async {
      for (var i = 0; i < 200 && runtime.status().state != 'stopped'; i++) {
        await Future<void>.delayed(const Duration(milliseconds: 100));
      }
    });
    expect(runtime.status().state, 'stopped');
    debugPrint('native stop: stopped');
    temp.deleteSync(recursive: true);
  });
}

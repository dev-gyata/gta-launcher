// Simulator: flutter test integration_test/native_ios_game_test.dart -d <UUID>
// Serve the mirror over loopback with HTTP Range support; keep assets outside the app.
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:playgta5_launcher/native/pg_runtime.dart';
import 'package:playgta5_launcher/services/game_options.dart';
import 'package:playgta5_launcher/ui/native_game_page.dart';
import 'package:playgta5_launcher/ui/native_touch_controls.dart';
import 'package:path_provider/path_provider.dart';
import 'package:playgta5_launcher/server/mirror_server.dart';
import 'package:playgta5_launcher/sources/http_source.dart';

void main() {
  debugPrint = debugPrintSynchronously;
  final binding = IntegrationTestWidgetsFlutterBinding.ensureInitialized();
  // Permit independent Simulator gestures during the screenshot/acceptance window.
  binding.shouldPropagateDevicePointerEvents = true;
  testWidgets(
    'mobile Sandbox GTA V native delivery',
    (tester) async {
      expect(Platform.isIOS || Platform.isAndroid, isTrue);
      expect(NativeRuntime.isBundled, isTrue);
      await tester.pumpWidget(const MaterialApp(home: SizedBox.expand()));
      await SystemChrome.setPreferredOrientations([
        DeviceOrientation.landscapeLeft,
        DeviceOrientation.landscapeRight,
      ]);
      for (
        var i = 0;
        i < 30 &&
            tester.view.physicalSize.width < tester.view.physicalSize.height;
        i++
      ) {
        await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 100)),
        );
        await tester.pump();
      }
      final cacheDir = Platform.isAndroid
          ? '${(await getApplicationSupportDirectory()).path}/native/cache'
          : '${Directory.systemTemp.path}/pg-mobile-crash-test-cache';
      var serverUrl = const String.fromEnvironment(
        'SERVER',
        defaultValue: 'http://127.0.0.1:18080',
      );
      if (const bool.fromEnvironment('PREPARED_SERVER')) {
        final server = MirrorServer.fromSource(
          HttpMirrorSource(Uri.parse(serverUrl)),
        );
        serverUrl = (await server.start(
          port: 0,
        )).toString().replaceFirst(RegExp(r'/+$'), '');
        addTearDown(server.dispose);
        debugPrint('MOBILE_PREPARED_HTTP_SOURCE_ACTIVE');
      }
      final log = <String>[];
      await tester.pumpWidget(
        MaterialApp(
          home: NativeGamePage(
            serverUrl: serverUrl,
            cacheDir: cacheDir,
            supportDir:
                '${Directory.systemTemp.path}/pg-mobile-crash-test-game',
            options: const bool.fromEnvironment('LOW_END')
                ? const GameOptions(
                    startMode: StartMode.ask,
                    frameCap: FrameCap.fps30,
                    lowMemoryShadows: true,
                  ).lowEndPhone()
                : const GameOptions(
                    startMode: StartMode.ask,
                    frameCap: FrameCap.fps30,
                    lowMemoryShadows: true,
                  ),
            onLog: (line) {
              log.add(line);
              if ((line.startsWith('[') &&
                      !line.startsWith('[scrCommandHash')) ||
                  line.startsWith('Native') ||
                  line.startsWith('Controller')) {
                debugPrint(line);
              }
            },
          ),
        ),
      );
      final runtime = NativeRuntime.instance;
      for (var i = 0; i < 480; i++) {
        await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 500)),
        );
        await tester.pump();
        final status = runtime.status();
        if (status.state == 'crashed' || status.inputReady) break;
      }
      expect(
        runtime.status().state,
        'running',
        reason: log.reversed.take(30).join('\n'),
      );
      expect(runtime.status().inputReady, isTrue);
      await tester.tap(find.text('Sandbox Mode  [Space]'));
      await tester.pump();
      await tester.tap(find.text('GTA V Map  [5]'));
      await tester.pump();
      // The page updates input readiness on its real one-second status poll.
      // Wait for that poll before attributing a missing overlay to a controller.
      for (
        var i = 0;
        i < 10 && find.byType(NativeTouchControls).evaluate().isEmpty;
        i++
      ) {
        await tester.runAsync(
          () => Future<void>.delayed(const Duration(seconds: 1)),
        );
        await tester.pump();
      }
      final touchAvailable = find
          .byType(NativeTouchControls)
          .evaluate()
          .isNotEmpty;
      debugPrint(
        touchAvailable
            ? 'IOS_TOUCH_AVAILABLE'
            : 'IOS_TOUCH_HIDDEN: input is not ready or a physical controller owns input',
      );
      // Loading does not count toward the ten-minute world stability interval.
      final loadDeadline = DateTime.now().add(const Duration(minutes: 8));
      while (!runtime.status().worldReady &&
          DateTime.now().isBefore(loadDeadline)) {
        await tester.runAsync(
          () => Future<void>.delayed(const Duration(seconds: 1)),
        );
        await tester.pump();
        final status = runtime.status();
        if (status.state == 'crashed') {
          fail(
            'GPU: ${status.gpuError}\n${status.crash}\n${log.reversed.take(150).join('\n')}',
          );
        }
      }
      expect(
        runtime.status().worldReady,
        isTrue,
        reason: 'Loading timed out; inspect rendered content independently.',
      );
      if (const bool.fromEnvironment('LOW_END')) {
        expect(runtime.status().renderWidth, greaterThan(0));
        expect(
          runtime.status().renderWidth,
          lessThan(tester.view.physicalSize.width * .6),
          reason:
              'Surface resizing must not replace the 50% engine resolution.',
        );
      }
      debugPrint(
        'MOBILE_WORLD_INTERVAL_START low_end=${const bool.fromEnvironment('LOW_END')}',
      );
      await tester.pump(const Duration(seconds: 1));
      expect(find.byKey(const Key('native-startup-bar')), findsNothing);
      await tester.tap(find.byTooltip('Launcher options'));
      await tester.pump();
      expect(find.text('Experimental'), findsOneWidget);
      expect(find.text('Exit to launcher'), findsOneWidget);
      await tester.tap(find.text('Resume'));
      await tester.pump();
      debugPrint(
        'IOS_LAUNCHER_OPTIONS_VERIFIED: Experimental, diagnostics, exit access, resume',
      );
      // Draw counts do not establish visual correctness; capture screenshots separately.
      for (
        var i = 0;
        i < const int.fromEnvironment('DURATION_SECONDS', defaultValue: 600);
        i++
      ) {
        await tester.runAsync(
          () => Future<void>.delayed(const Duration(seconds: 1)),
        );
        await tester.pump();
        if (i == 90 && find.byType(NativeTouchControls).evaluate().isNotEmpty) {
          final rect = tester.getRect(find.byType(NativeTouchControls));
          final move = await tester.startGesture(
            Offset(rect.left + rect.width * .15, rect.top + rect.height * .6),
            pointer: 1,
          );
          final look = await tester.startGesture(
            Offset(rect.left + rect.width * .6, rect.top + rect.height * .4),
            pointer: 2,
          );
          await move.moveBy(const Offset(40, -30));
          for (var step = 0; step < 20; step++) {
            await look.moveBy(const Offset(6, 0));
            await tester.pump(const Duration(milliseconds: 100));
          }
          await move.cancel();
          await look.up();
          final a = await tester.startGesture(
            tester.getCenter(find.text('A')),
            pointer: 3,
          );
          final rt = await tester.startGesture(
            tester.getCenter(find.text('RT')),
            pointer: 4,
          );
          await tester.pump(const Duration(milliseconds: 500));
          await a.cancel();
          await rt.up();
          expect(runtime.status().padMode, 'native');
          debugPrint(
            'IOS_TOUCH_DELIVERED: simultaneous movement/look and A/RT, cancelled and released',
          );
        }
        final status = runtime.status();
        if (i % 10 == 0) {
          debugPrint(
            'IOS_METRICS state=${status.state} fps=${status.fps} render=${status.renderWidth}x${status.renderHeight} memory_mb=${status.footprintMb} audio=${status.audioState} callbacks=${status.audioCallbacks} underruns=${status.audioUnderruns} peak=${status.audioPeak} error=${status.audioError} gpu_error=${status.gpuError} crash=${status.crash}',
          );
        }
        if (status.state == 'crashed') {
          fail(
            'GPU: ${status.gpuError}\n${status.crash}\n${log.reversed.take(150).join('\n')}',
          );
        }
      }
      final status = runtime.status();
      expect(status.audioState, 'playing', reason: status.audioError);
      expect(status.audioCallbacks, greaterThan(0));
      expect(status.audioPeak, greaterThan(0));
      debugPrint(
        'IOS_DELIVERY_CHECKS_COMPLETE: inspect screenshots separately for playable gameplay',
      );
    },
    timeout: const Timeout(Duration(minutes: 24)),
  );
}

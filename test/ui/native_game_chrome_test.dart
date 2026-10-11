import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:playgta5_launcher/services/native_game.dart';
import 'package:playgta5_launcher/native/pg_runtime.dart';
import 'package:playgta5_launcher/ui/native_game_chrome.dart';

void main() {
  test(
    'gameplay needs world, selection, presentation and input; resume keeps chrome hidden',
    () {
      final readiness = NativeGameplayReadiness();
      expect(
        readiness.update(
          mode: 0,
          presentedFrames: 50,
          inputReady: true,
          worldReady: true,
        ),
        isFalse,
      );
      expect(
        readiness.update(
          mode: 2,
          presentedFrames: 0,
          inputReady: true,
          worldReady: true,
        ),
        isFalse,
      );
      expect(
        readiness.update(
          mode: 2,
          presentedFrames: 50,
          inputReady: false,
          worldReady: true,
        ),
        isFalse,
      );
      // Loading screens can present and accept input without showing the world.
      expect(
        readiness.update(
          mode: 2,
          presentedFrames: 51,
          inputReady: true,
          worldReady: false,
        ),
        isFalse,
      );
      expect(
        readiness.update(
          mode: 2,
          presentedFrames: 51,
          inputReady: true,
          worldReady: true,
        ),
        isTrue,
      );
      expect(
        readiness.update(
          mode: 2,
          presentedFrames: 51,
          inputReady: false,
          worldReady: true,
        ),
        isTrue,
      );
    },
  );

  testWidgets(
    'startup is experimental; gameplay removes bar and keeps options and errors visible',
    (tester) async {
      var opens = 0;
      var exits = 0;
      Widget page(bool ready, {String error = ''}) => MaterialApp(
        home: Scaffold(
          body: NativeGameChrome(
            ready: ready,
            label: 'Loading',
            onOptions: () => opens++,
            onExit: () => exits++,
            audioError: error,
            child: const Text('world'),
          ),
        ),
      );
      await tester.pumpWidget(page(false));
      expect(find.text('Experimental'), findsOneWidget);
      expect(find.byKey(const Key('native-startup-bar')), findsOneWidget);
      await tester.tap(find.text('Launcher'));
      expect(exits, 1);
      await tester.pumpWidget(page(true, error: 'Output unavailable'));
      expect(find.byKey(const Key('native-startup-bar')), findsNothing);
      expect(find.text('Sound: Output unavailable'), findsOneWidget);
      expect(find.text('world'), findsOneWidget);
      await tester.tap(find.byKey(const Key('native-launcher-options')));
      expect(opens, 1);
    },
  );

  testWidgets(
    'options sit at safe-area bottom center and leave surrounding touches available',
    (tester) async {
      var worldTouches = 0;
      await tester.pumpWidget(
        MaterialApp(
          home: MediaQuery(
            data: const MediaQueryData(
              size: Size(800, 600),
              padding: EdgeInsets.only(bottom: 20),
            ),
            child: Scaffold(
              body: NativeGameChrome(
                ready: true,
                label: '',
                onOptions: () {},
                onExit: () {},
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onTap: () => worldTouches++,
                  child: const SizedBox.expand(),
                ),
              ),
            ),
          ),
        ),
      );
      final options = tester.getRect(
        find.byKey(const Key('native-launcher-options')),
      );
      expect(options.center.dx, 400);
      expect(options.center.dy, greaterThan(300));
      expect(options.bottom, lessThanOrEqualTo(580));
      await tester.tapAt(const Offset(40, 40)); // shoulder button area
      await tester.tapAt(Offset(options.left - 20, options.center.dy));
      await tester.tapAt(Offset(options.right + 20, options.center.dy));
      expect(worldTouches, 3);
    },
  );

  testWidgets(
    'hiding startup chrome preserves the platform-view subtree state',
    (tester) async {
      var disposals = 0;
      Widget page(bool ready) => MaterialApp(
        home: Scaffold(
          body: NativeGameChrome(
            ready: ready,
            label: 'Loading',
            onOptions: () {},
            onExit: () {},
            child: _ViewLifetimeProbe(onDispose: () => disposals++),
          ),
        ),
      );
      await tester.pumpWidget(page(false));
      final initialState = tester.state(find.byType(_ViewLifetimeProbe));
      final initialBounds = tester.getRect(find.byType(_ViewLifetimeProbe));
      await tester.pumpWidget(page(true));
      expect(
        tester.getRect(find.byType(_ViewLifetimeProbe)),
        initialBounds,
        reason: 'Hiding launcher chrome must not resize live engine resources.',
      );
      expect(tester.state(find.byType(_ViewLifetimeProbe)), same(initialState));
      expect(disposals, 0);
      // A subsequent resume/status rebuild must also keep the existing view.
      await tester.pumpWidget(page(true));
      expect(tester.state(find.byType(_ViewLifetimeProbe)), same(initialState));
      expect(disposals, 0);
      await tester.pumpWidget(const SizedBox());
      expect(disposals, 1);
    },
  );

  testWidgets(
    'launcher options show retained GPU crash cause and exit action',
    (tester) async {
      final failure = NativeGameFailure();
      failure.update(
        NativeStatus.fromJson({
          'state': 'crashed',
          'crash': 'Engine trapped',
          'gpu_error': 'Texture upload failed',
        }),
        releaseInput: () {},
        stopVibration: () {},
      );
      await tester.pumpWidget(
        MaterialApp(
          home: NativeLauncherOptionsDialog(
            diagnostics: failure.message,
            onExit: () {},
          ),
        ),
      );
      expect(find.textContaining('GPU: Texture upload failed'), findsOneWidget);
      expect(find.textContaining('Engine trapped'), findsOneWidget);
      expect(find.textContaining('before trying again'), findsOneWidget);
      expect(find.text('Exit to launcher'), findsOneWidget);
    },
  );

  testWidgets(
    'launcher options expose experimental status, diagnostics, resume and exit',
    (tester) async {
      var exits = 0;
      await tester.pumpWidget(
        MaterialApp(
          home: NativeLauncherOptionsDialog(
            diagnostics: 'Process memory: 512 MB',
            onExit: () => exits++,
          ),
        ),
      );
      expect(find.text('Experimental'), findsOneWidget);
      expect(find.text('Process memory: 512 MB'), findsOneWidget);
      expect(find.text('Resume'), findsOneWidget);
      await tester.tap(find.text('Exit to launcher'));
      expect(exits, 1);
    },
  );
}

class _ViewLifetimeProbe extends StatefulWidget {
  const _ViewLifetimeProbe({required this.onDispose});
  final VoidCallback onDispose;
  @override
  State<_ViewLifetimeProbe> createState() => _ViewLifetimeProbeState();
}

class _ViewLifetimeProbeState extends State<_ViewLifetimeProbe> {
  @override
  void dispose() {
    widget.onDispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => const SizedBox.expand();
}

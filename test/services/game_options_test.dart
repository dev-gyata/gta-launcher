import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:playgta5_launcher/services/game_options.dart';
import 'package:playgta5_launcher/ui/game_options_dialog.dart';

void main() {
  test('defaults add nothing to the game URL', () {
    final url = Uri.parse('http://localhost:8000/');
    expect(GameOptions.defaults.query, isEmpty);
    expect(GameOptions.defaults.apply(url), url);
  });

  test('each option maps to the URL option the game page reads', () {
    const o = GameOptions(
      startMode: StartMode.sandboxTestMap,
      graphics: GraphicsProfile.low,
      lowMemoryShadows: true,
      renderScale: 0.75,
      frameCap: FrameCap.fps30,
      showFps: true,
      controller: ControllerMode.keyboard,
      lookSensitivity: 1.5,
      touch: TouchControls.on,
      skipDeviceCheck: true,
    );
    expect(o.query, {
      'mode': 'sandbox',
      'map': 'env_test',
      'low': '1',
      'shadows': '1',
      'scale': '0.75',
      'fps': '30',
      'showfps': '1',
      'pad': 'keys',
      'padsens': '1.5',
      'touch': '1',
      'nocheck': '1',
    });
    expect(
      o.apply(Uri.parse('http://localhost:8000/')).toString(),
      startsWith('http://localhost:8000/?mode=sandbox&map=env_test'),
    );
  });

  test('options that do not apply are left out', () {
    expect(
      const GameOptions(startMode: StartMode.sandbox, newGame: true).query,
      {'mode': 'sandbox'},
    );
    expect(const GameOptions(startMode: StartMode.story, newGame: true).query, {
      'mode': 'story',
      'newgame': '1',
    });
    expect(
      const GameOptions(
        graphics: GraphicsProfile.full,
        lowMemoryShadows: true,
      ).query,
      {'low': '0'},
    );
    expect(
      const GameOptions(
        controller: ControllerMode.off,
        frameCap: FrameCap.uncapped,
      ).query,
      {'pad': '0', 'fps': '0'},
    );
    expect(const GameOptions(engineBuild: EngineBuild.mem32).query, {
      'mem32': '1',
    });
    expect(const GameOptions(engineBuild: EngineBuild.mem64).query, {
      'mem32': '0',
    });
    expect(
      GameOptions.fromJson(
        const GameOptions(engineBuild: EngineBuild.mem32).toJson(),
      ).engineBuild,
      EngineBuild.mem32,
    );
  });

  test(
    'the engine build defaults to this platform (desktop test host: automatic) and counts only changes',
    () {
      expect(GameOptions.platformDefaults.engineBuild, EngineBuild.auto);
      expect(GameOptions.fromJson(null).engineBuild, EngineBuild.auto);
      expect(
        GameOptions.fromJson('{"engineBuild":"bogus"}').engineBuild,
        EngineBuild.auto,
      );
      for (final b in EngineBuild.values) {
        expect(
          GameOptions.fromJson(
            GameOptions(engineBuild: b).toJson(),
          ).engineBuild,
          b,
        );
      }
      expect(GameOptions.platformDefaults.changedCount, 0);
      expect(
        const GameOptions(
          engineBuild: EngineBuild.mem32,
          showFps: true,
        ).changedCount,
        2,
      );
    },
  );

  test('saves and loads, and survives bad or foreign data', () {
    const o = GameOptions(
      startMode: StartMode.story,
      renderScale: 0.6,
      touch: TouchControls.off,
    );
    expect(GameOptions.fromJson(o.toJson()).query, o.query);
    expect(GameOptions.fromJson(null).query, isEmpty);
    expect(GameOptions.fromJson('not json').query, isEmpty);
    expect(
      GameOptions.fromJson(
        '{"startMode":"bogus","renderScale":9,"touch":"on"}',
      ).query,
      {'touch': '1'},
    );
  });

  test(
    'low-end preset persists without changing startup and allows overrides',
    () {
      const original = GameOptions(
        startMode: StartMode.sandbox,
        touch: TouchControls.off,
      );
      final preset = original.lowEndPhone();
      expect(preset.graphics, GraphicsProfile.low);
      expect(preset.lowMemoryShadows, isFalse);
      expect(preset.renderScale, 0.5);
      expect(preset.frameCap, FrameCap.fps30);
      expect(preset.httpCacheMb, 8);
      expect(preset.startMode, StartMode.sandbox);
      expect(preset.touch, TouchControls.off);
      final saved = GameOptions.fromJson(preset.toJson());
      expect(saved.httpCacheMb, 8);
      expect(saved.copyWith(renderScale: 0.8).renderScale, 0.8);
      expect(saved.copyWith(renderScale: 0.8).httpCacheMb, 8);
      expect(original.httpCacheMb, 48);
      expect(GameOptions.fromJson('{}').httpCacheMb, 48);
      expect(GameOptions.fromJson('{"httpCacheMb":-1}').httpCacheMb, 48);
    },
  );

  testWidgets('mobile preset requires explicit application and save', (
    tester,
  ) async {
    GameOptions? result;
    await tester.pumpWidget(
      MaterialApp(
        home: Builder(
          builder: (context) => TextButton(
            onPressed: () async => result = await showDialog<GameOptions>(
              context: context,
              builder: (_) => const GameOptionsDialog(
                initial: GameOptions.defaults,
                mobile: true,
              ),
            ),
            child: const Text('open'),
          ),
        ),
      ),
    );
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.byKey(const Key('low-end-phone-preset')));
    await tester.tap(find.byKey(const Key('low-end-phone-preset')));
    await tester.pumpAndSettle();
    expect(find.text('Render scale: 50 %'), findsOneWidget);
    expect(find.text('30 FPS'), findsOneWidget);
    await tester.tap(find.text('Save'));
    await tester.pumpAndSettle();
    expect(result?.httpCacheMb, 8);
    expect(result?.renderScale, 0.5);
    expect(result?.graphics, GraphicsProfile.low);
  });

  testWidgets('the dialog edits and returns the options', (tester) async {
    GameOptions? result;
    await tester.pumpWidget(
      MaterialApp(
        home: Builder(
          builder: (context) => TextButton(
            onPressed: () async => result = await showDialog<GameOptions>(
              context: context,
              builder: (_) =>
                  const GameOptionsDialog(initial: GameOptions.defaults),
            ),
            child: const Text('open'),
          ),
        ),
      ),
    );
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Ask on the start screen'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Story Mode').last);
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.text('Show FPS counter'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Show FPS counter'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Save'));
    await tester.pumpAndSettle();
    expect(result?.query, {'mode': 'story', 'showfps': '1'});
  });
}

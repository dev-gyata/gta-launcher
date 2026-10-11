import 'package:flutter_test/flutter_test.dart';
import 'package:playgta5_launcher/services/native_controls.dart';
import 'package:playgta5_launcher/native/pg_runtime.dart';

void main() {
  test(
    'physical handover clears touch and disconnect cannot restore held touch',
    () {
      final sources = NativePadSources();
      sources.touch = const NativePadState(buttons: 1);
      expect(sources.state.buttons, 1);
      sources.updatePhysical(
        const NativePadState(buttons: 4),
        connected: true,
        id: 'xbox',
      );
      expect(sources.state.buttons, 4);
      sources.touch = const NativePadState(buttons: 128);
      sources.updatePhysical(const NativePadState(), connected: false, id: '');
      expect(sources.state.buttons, 0);
      sources.touch = const NativePadState(buttons: 2);
      expect(sources.state.buttons, 2);
      sources.reset();
      expect(sources.state.buttons, 0);
    },
  );
  test(
    'audio device errors and underrun diagnostics survive native status parsing',
    () {
      final status = NativeStatus.fromJson({
        'audio': {
          'published': true,
          'running': false,
          'last_error': 'No output device',
          'underrun_frames': 12,
        },
      });
      expect(status.audioState, 'error');
      expect(status.audioError, 'No output device');
      expect(status.audioUnderruns, 12);
    },
  );
  test(
    'menu consumes held selection until release, including map selection',
    () {
      final menu = NativePadMenu();
      expect(
        menu
            .apply(const NativePadState(buttons: 4), mode: 0, pickingMap: false)
            .action,
        PadMenuAction.sandbox,
      );
      expect(
        menu
            .apply(const NativePadState(buttons: 4), mode: 0, pickingMap: true)
            .action,
        PadMenuAction.none,
      );
      menu.apply(const NativePadState(), mode: 0, pickingMap: true);
      final chosen = menu.apply(
        const NativePadState(buttons: 4),
        mode: 0,
        pickingMap: true,
      );
      expect(chosen.action, PadMenuAction.gtaVI);
      expect(chosen.state.buttons, 0);
      expect(
        menu
            .apply(const NativePadState(buttons: 4), mode: 3, pickingMap: false)
            .state
            .buttons,
        0,
      );
      menu.apply(const NativePadState(), mode: 3, pickingMap: false);
      expect(
        menu
            .apply(const NativePadState(buttons: 4), mode: 3, pickingMap: false)
            .state
            .buttons,
        4,
      );
    },
  );

  test('controller data clamps axes and rejects non-finite input', () {
    final pad = NativePadState.fromPlatform({
      'axes': [2, -2, double.nan, .25],
      'triggers': [-1, 2],
      'buttons': 0x10001,
    });
    expect(pad.axes, [1, -1, 0, .25]);
    expect(pad.triggers, [0, 1]);
    expect(pad.buttons, 1);
  });

  test('story and back actions do not reach game buttons', () {
    final menu = NativePadMenu();
    final story = menu.apply(
      const NativePadState(buttons: 1),
      mode: 0,
      pickingMap: false,
    );
    expect(story.action, PadMenuAction.story);
    expect(story.state.buttons, 0);
    menu.reset();
    expect(
      menu
          .apply(const NativePadState(buttons: 2), mode: 0, pickingMap: true)
          .action,
      PadMenuAction.back,
    );
  });
}

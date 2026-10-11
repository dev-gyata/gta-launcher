import 'package:flutter_test/flutter_test.dart';
import 'package:playgta5_launcher/native/pg_runtime.dart';
import 'package:playgta5_launcher/services/native_game.dart';
import 'package:playgta5_launcher/services/native_controls.dart';

void main() {
  test('render dimensions retain backward-compatible defaults', () {
    final old = NativeStatus.fromJson({});
    expect((old.renderWidth, old.renderHeight), (0, 0));
    final current = NativeStatus.fromJson({
      'render_width': 1312,
      'render_height': 604,
    });
    expect((current.renderWidth, current.renderHeight), (1312, 604));
  });
  test('GPU error defaults empty and preserves the first native error', () {
    expect(NativeStatus.fromJson({}).gpuError, '');
    expect(
      NativeStatus.fromJson({'gpu_error': 'Texture upload failed'}).gpuError,
      'Texture upload failed',
    );
  });

  test(
    'crash display retains engine and GPU causes and provides an exit action',
    () {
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
      expect(failure.message, contains('Engine trapped'));
      expect(failure.message, contains('GPU: Texture upload failed'));
      expect(failure.message, contains('Exit to launcher'));
    },
  );

  test(
    'crash clears both input sources and vibration once and stays blocked on resume',
    () {
      final sources = NativePadSources();
      final touchSources = NativePadSources()
        ..touch = const NativePadState(buttons: 1);
      sources.updatePhysical(
        const NativePadState(buttons: 2),
        connected: true,
        id: 'test-controller',
      );
      final failure = NativeGameFailure();
      var releases = 0, stopped = 0;
      final crashed = NativeStatus.fromJson({'state': 'crashed'});
      void release() {
        releases++;
        sources.reset();
        touchSources.reset();
      }

      failure.update(
        NativeStatus.fromJson({'state': 'running'}),
        releaseInput: release,
        stopVibration: () => stopped++,
      );
      expect(failure.failed, isFalse);
      expect(releases, 0);
      failure.update(
        crashed,
        releaseInput: release,
        stopVibration: () => stopped++,
      );
      expect(sources.state.buttons, 0);
      expect(touchSources.state.buttons, 0);
      expect(
        sources.connected,
        isTrue,
      ); // ownership retained, all held values released
      failure.update(
        crashed,
        releaseInput: release,
        stopVibration: () => stopped++,
      );
      failure.update(
        NativeStatus.fromJson({'state': 'running'}),
        releaseInput: release,
        stopVibration: () => stopped++,
      );
      expect(failure.failed, isTrue);
      expect((releases, stopped), (1, 1));
    },
  );

  test('older runtime status does not infer world readiness from frames', () {
    final status = NativeStatus.fromJson({
      'state': 'running',
      'input_ready': true,
      'presented_frames': 100,
    });
    expect(status.worldReady, isFalse);
  });

  test('world readiness parses the explicit recognized-engine signal', () {
    expect(NativeStatus.fromJson({'world_ready': true}).worldReady, isTrue);
    expect(NativeStatus.fromJson({'world_ready': false}).worldReady, isFalse);
  });
}

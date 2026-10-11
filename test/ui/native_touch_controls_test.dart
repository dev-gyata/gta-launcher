import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:playgta5_launcher/services/native_controls.dart';
import 'package:playgta5_launcher/ui/native_touch_controls.dart';

void main() {
  testWidgets(
    'reset releases an ongoing touch and ignores its later movement',
    (tester) async {
      NativePadState state = const NativePadState();
      Widget overlay(int reset) => MaterialApp(
        home: Scaffold(
          body: NativeTouchControls(
            resetToken: reset,
            onChanged: (s) => state = s,
          ),
        ),
      );
      await tester.pumpWidget(overlay(0));
      final gesture = await tester.startGesture(const Offset(80, 450));
      await gesture.moveBy(const Offset(42, 0));
      expect(state.axes[0], greaterThan(0));
      await tester.pumpWidget(overlay(1));
      expect(state.axes, [0, 0, 0, 0]);
      expect(state.buttons, 0);
      await gesture.moveBy(const Offset(42, 0));
      expect(state.axes, [0, 0, 0, 0]);
      await gesture.up();
      expect(tester.takeException(), isNull);
    },
  );
  testWidgets(
    'touch buttons remain held together and cancellation releases only its owner',
    (tester) async {
      NativePadState state = const NativePadState();
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: NativeTouchControls(onChanged: (s) => state = s),
          ),
        ),
      );
      final a = await tester.startGesture(
        tester.getCenter(find.text('A')),
        pointer: 1,
      );
      final rt = await tester.startGesture(
        tester.getCenter(find.text('RT')),
        pointer: 2,
      );
      expect(state.buttons & 1, 1);
      expect(state.triggers[1], 1);
      await a.cancel();
      expect(state.buttons & 1, 0);
      expect(state.triggers[1], 1);
      await rt.up();
      expect(state.triggers[1], 0);
    },
  );

  testWidgets('movement stick is analog and releases to neutral', (
    tester,
  ) async {
    NativePadState state = const NativePadState();
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(body: NativeTouchControls(onChanged: (s) => state = s)),
      ),
    );
    final gesture = await tester.startGesture(const Offset(80, 450));
    await gesture.moveBy(const Offset(42, 0));
    expect(state.axes[0], greaterThan(0));
    expect(state.axes[0], lessThanOrEqualTo(1));
    await gesture.up();
    expect(state.axes.take(2), [0, 0]);
  });
}

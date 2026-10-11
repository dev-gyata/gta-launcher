import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:playgta5_launcher/ui/native_game_surface.dart';

void main() {
  testWidgets(
    'mobile surface waits for landscape and survives later rotation',
    (tester) async {
      debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
      addTearDown(() => debugDefaultTargetPlatformOverride = null);
      final calls = <MethodCall>[];
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform_views,
        (call) async {
          calls.add(call);
          return null;
        },
      );
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          SystemChannels.platform_views,
          null,
        ),
      );
      Widget page(Size size) => MaterialApp(
        home: MediaQuery(
          data: MediaQueryData(size: size),
          child: NativeGameSurface(onViewCreated: (_) {}),
        ),
      );
      await tester.pumpWidget(page(const Size(402, 874)));
      await tester.pumpAndSettle();
      expect(find.byType(UiKitView), findsNothing);
      expect(calls.where((call) => call.method == 'create'), isEmpty);
      await tester.pumpWidget(page(const Size(874, 402)));
      await tester.pumpAndSettle();
      expect(find.byType(UiKitView), findsOneWidget);
      expect(calls.where((call) => call.method == 'create'), hasLength(1));
      await tester.pumpWidget(page(const Size(402, 874)));
      await tester.pumpAndSettle();
      expect(find.byType(UiKitView), findsOneWidget);
      expect(calls.where((call) => call.method == 'create'), hasLength(1));
      debugDefaultTargetPlatformOverride = null;
    },
  );
  testWidgets('iOS creates the UIKit game surface and reports its view ID', (
    tester,
  ) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    addTearDown(() => debugDefaultTargetPlatformOverride = null);
    final calls = <MethodCall>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform_views,
      (call) async {
        calls.add(call);
        return null;
      },
    );
    addTearDown(
      () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform_views,
        null,
      ),
    );
    int? created;
    await tester.pumpWidget(
      MaterialApp(home: NativeGameSurface(onViewCreated: (id) => created = id)),
    );
    await tester.pumpAndSettle();
    expect(find.byType(UiKitView), findsOneWidget);
    expect(find.byType(AppKitView), findsNothing);
    final create = calls.singleWhere((call) => call.method == 'create');
    expect((create.arguments as Map)['viewType'], 'playgta5/native_game_view');
    expect(created, (create.arguments as Map)['id']);
    debugDefaultTargetPlatformOverride = null;
  });
}

import 'package:code_assets/code_assets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hooks/hooks.dart';

import '../../hook/build.dart' as hook;

void main() {
  test(
    'iOS deployment floor is 18 even when Flutter supplies its older default',
    () {
      expect(hook.iosDeploymentTarget(13), '18.0');
      expect(hook.iosDeploymentTarget(18), '18.0');
      expect(hook.iosDeploymentTarget(26), '26.0');
    },
  );
  for (final entry in [
    (Architecture.arm64, IOSSdk.iPhoneOS, 'aarch64-apple-ios', 'iphoneos'),
    (
      Architecture.arm64,
      IOSSdk.iPhoneSimulator,
      'aarch64-apple-ios-sim',
      'iphonesimulator',
    ),
    (Architecture.x64, IOSSdk.iPhoneSimulator, null, 'iphonesimulator'),
  ]) {
    test('resolves iOS Rust target for ${entry.$1} ${entry.$2}', () async {
      await testCodeBuildHook(
        mainMethod: (args) => build(args, (_, _) async {}),
        targetOS: OS.iOS,
        targetArchitecture: entry.$1,
        targetIOSSdk: entry.$2,
        targetIOSVersion: 18,
        check: (input, _) {
          expect(hook.rustTarget(input.config.code), entry.$3);
          expect(hook.appleSdk(input.config.code), entry.$4);
        },
      );
    });
  }
}

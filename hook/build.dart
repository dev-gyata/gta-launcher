// Builds the native game runtime (native/, Rust) and bundles it with the app, on the systems it supports.
//
// The runtime runs the unmodified game.wasm with Wasmtime and draws with wgpu (docs/superpowers/specs/
// 2026-10-10-native-runtime-design.md). Windows, Linux, Intel iOS Simulators and 32-bit or x86 Android get no library:
// lib/native/pg_runtime.dart reports the runtime as unavailable there and the launcher keeps to the browser path.
import 'dart:io';

import 'package:code_assets/code_assets.dart';
import 'package:hooks/hooks.dart';

/// Native assets must honor the application's iOS 18 floor too.
String iosDeploymentTarget(int requested) =>
    '${requested < 18 ? 18 : requested}.0';

/// The Rust target of this build, or null where the runtime is not built.
String? rustTarget(CodeConfig code) {
  final arm64 = code.targetArchitecture == Architecture.arm64;
  return switch (code.targetOS) {
    OS.macOS => arm64 ? 'aarch64-apple-darwin' : null,
    OS.iOS =>
      arm64
          ? (code.iOS.targetSdk == IOSSdk.iPhoneSimulator
                ? 'aarch64-apple-ios-sim'
                : 'aarch64-apple-ios')
          : null,
    OS.android => arm64 ? 'aarch64-linux-android' : null,
    _ => null,
  };
}

/// Apple SDK used by xcrun and the Rust build's C dependencies.
String appleSdk(CodeConfig code) => code.targetOS == OS.iOS
    ? (code.iOS.targetSdk == IOSSdk.iPhoneSimulator
          ? 'iphonesimulator'
          : 'iphoneos')
    : 'macosx';

/// cargo, from PATH or from where rustup puts it (Flutter runs hooks with a reduced environment).
String? findCargo() {
  final home = Platform.environment['HOME'] ?? '';
  final dirs = [
    ...(Platform.environment['PATH'] ?? '').split(':'),
    '$home/.cargo/bin',
    '/opt/homebrew/opt/rustup/bin',
    '/opt/homebrew/bin',
    '/usr/local/bin',
  ];
  for (final dir in dirs) {
    if (dir.isNotEmpty && File('$dir/cargo').existsSync()) return dir;
  }
  return null;
}

void main(List<String> args) async {
  await build(args, (input, output) async {
    if (!input.config.buildCodeAssets) return;
    final code = input.config.code;
    final target = rustTarget(code);
    if (target == null) return;
    final crate = input.packageRoot.resolve('native/');
    final cargoDir = findCargo();
    if (cargoDir == null) {
      // The launcher still builds, without the runtime: the release workflow installs Rust and checks that the
      // library is in the app.
      stderr.writeln(
        'hook/build.dart: cargo not found, building without the native game runtime ($target).',
      );
      return;
    }
    final environment = <String, String>{
      'PATH': '$cargoDir:${Platform.environment['PATH'] ?? '/usr/bin:/bin'}',
    };
    if (code.targetOS == OS.android) {
      // the NDK's clang for this ABI, as Flutter resolved it
      final compiler = code.cCompiler;
      if (compiler == null) {
        throw StateError(
          'No Android NDK compiler was given to the build hook.',
        );
      }
      final triple = target.replaceAll('-', '_');
      environment['CC_$triple'] = compiler.compiler.toFilePath();
      environment['AR_$triple'] = compiler.archiver.toFilePath();
      environment['CARGO_TARGET_${triple.toUpperCase()}_LINKER'] = compiler
          .compiler
          .toFilePath();
      // clang needs the API level in its target; the NDK wrappers carry it, the plain binary does not
      environment['CFLAGS_$triple'] =
          '--target=aarch64-linux-android${code.android.targetNdkApi}';
      environment['CARGO_TARGET_${triple.toUpperCase()}_RUSTFLAGS'] =
          '-C link-arg=--target=aarch64-linux-android${code.android.targetNdkApi}';
    } else {
      // C code among the dependencies needs the SDK's headers, and the hook's reduced environment does not say
      // where the SDK is.
      final iOS = code.targetOS == OS.iOS;
      final sdkName = appleSdk(code);
      final sdk = await Process.run('/usr/bin/xcrun', [
        '--sdk',
        sdkName,
        '--show-sdk-path',
      ]);
      if (sdk.exitCode != 0) {
        throw StateError('xcrun did not find the $sdkName SDK: ${sdk.stderr}');
      }
      environment['SDKROOT'] = (sdk.stdout as String).trim();
      if (iOS) {
        environment['IPHONEOS_DEPLOYMENT_TARGET'] = iosDeploymentTarget(
          code.iOS.targetVersion,
        );
      } else {
        environment['MACOSX_DEPLOYMENT_TARGET'] =
            '${code.macOS.targetVersion}.0';
      }
    }
    // Without the window feature: only the pg-run tool opens a window of its own.
    final result = await Process.run(
      '$cargoDir/cargo',
      [
        'build',
        '--release',
        '--lib',
        '--no-default-features',
        '--target',
        target,
      ],
      workingDirectory: crate.toFilePath(),
      environment: environment,
    );
    if (result.exitCode != 0) {
      throw StateError(
        'cargo build for $target failed:\n${result.stdout}\n${result.stderr}',
      );
    }
    final name = code.targetOS == OS.android
        ? 'libpg_runtime.so'
        : 'libpg_runtime.dylib';
    final built = File.fromUri(crate.resolve('target/$target/release/$name'));
    // A copy per build configuration: the app bundle step may rewrite the file (install name, signature).
    final bundled = File.fromUri(input.outputDirectory.resolve(name));
    await built.copy(bundled.path);
    output.assets.code.add(
      CodeAsset(
        package: input.packageName,
        name: 'native/pg_runtime.dart',
        linkMode: DynamicLoadingBundled(),
        file: bundled.uri,
      ),
    );
    output.dependencies.addAll([
      crate.resolve('Cargo.toml'),
      crate.resolve('Cargo.lock'),
      for (final entity in Directory.fromUri(
        crate.resolve('src/'),
      ).listSync(recursive: true))
        if (entity is File) entity.uri,
    ]);
  });
}

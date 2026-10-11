/// The native game runtime (native/, bundled by hook/build.dart): runs game.wasm outside a browser.
///
/// The C interface is native/include/pg.h. The symbols below resolve when one of them is first called, so this
/// file is safe to import where the runtime is not bundled: check [NativeRuntime.isBundled] before using it.
@DefaultAsset('package:playgta5_launcher/native/pg_runtime.dart')
library;

import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';

import '../services/native_controls.dart';

typedef _LogCallback = Void Function(Pointer<Utf8> line, Pointer<Void> user);

@Native<Int32 Function(Pointer<NativeFunction<_LogCallback>>, Pointer<Void>)>(
  symbol: 'pg_set_log_callback',
)
external int _setLogCallback(
  Pointer<NativeFunction<_LogCallback>> callback,
  Pointer<Void> user,
);

@Native<Void Function(Pointer<Utf8>)>(symbol: 'pg_free_log_line')
external void _freeLogLine(Pointer<Utf8> line);

@Native<Uint64 Function()>(symbol: 'pg_pending_log_lines')
external int _pendingLogLines();

@Native<Int32 Function(Pointer<Utf8>)>(symbol: 'pg_start')
external int _start(Pointer<Utf8> configJson);

@Native<Int32 Function()>(symbol: 'pg_stop')
external int _stop();

@Native<Pointer<Utf8> Function()>(symbol: 'pg_status')
external Pointer<Utf8> _status();

@Native<Int32 Function(Pointer<Void>, Uint32, Uint32)>(
  symbol: 'pg_attach_surface',
)
external int _attachSurface(Pointer<Void> handle, int width, int height);

@Native<Void Function()>(symbol: 'pg_detach_surface')
external void _detachSurface();

@Native<Void Function(Bool)>(symbol: 'pg_set_suspended')
external void _setSuspended(bool suspended);

@Native<Int32 Function(Pointer<Utf8>, Bool, Uint32)>(symbol: 'pg_key')
external int _key(Pointer<Utf8> code, bool pressed, int text);

@Native<Int32 Function(Uint32, Bool)>(symbol: 'pg_mouse_button')
external int _mouseButton(int button, bool pressed);

@Native<Int32 Function(Double, Double, Bool)>(symbol: 'pg_mouse_move')
external int _mouseMove(double x, double y, bool relative);

@Native<Int32 Function(Double)>(symbol: 'pg_mouse_wheel')
external int _mouseWheel(double notches);

@Native<Int32 Function(Bool)>(symbol: 'pg_set_pointer_locked')
external int _setPointerLocked(bool locked);

@Native<Int32 Function(Uint32)>(symbol: 'pg_set_start_mode')
external int _setStartMode(int mode);

@Native<Int32 Function(Bool)>(symbol: 'pg_set_focus')
external int _setFocus(bool focused);

@Native<Int32 Function(Float, Float, Float, Float, Float, Float, Uint32)>(
  symbol: 'pg_pad_state',
)
external int _padState(
  double lx,
  double ly,
  double rx,
  double ry,
  double lt,
  double rt,
  int buttons,
);

@Native<Void Function()>(symbol: 'pg_pad_release')
external void _padRelease();

@Native<Void Function(Bool)>(symbol: 'pg_audio_set_suspended')
external void _audioSetSuspended(bool suspended);

@Native<Void Function()>(symbol: 'pg_audio_reopen')
external void _audioReopen();

@Native<Void Function()>(symbol: 'pg_trim_memory')
external void _trimMemory();

/// What the runtime reports about itself (pg_status).
class NativeStatus {
  const NativeStatus({
    required this.state,
    required this.fps,
    required this.footprintMb,
    required this.heapMb,
    required this.crash,
    this.gpuError = '',
    this.inputReady = false,
    this.peakFootprintMb = 0,
    this.httpCacheBytes = 0,
    this.estimatedGpuTextureBytes = 0,
    this.estimatedGpuBufferBytes = 0,
    this.peakTextureConversionScratchBytes = 0,
    this.presentedFrames = 0,
    this.renderWidth = 0,
    this.renderHeight = 0,
    this.worldReady = false,
    this.audioState = 'waiting',
    this.audioError = '',
    this.audioUnderruns = 0,
    this.audioCallbacks = 0,
    this.audioPeak = 0,
    this.padMode = 'waiting',
    this.rumbleStrong = 0,
    this.rumbleWeak = 0,
  });

  factory NativeStatus.fromJson(Map<String, Object?> json) => NativeStatus(
    state: json['state'] as String? ?? 'stopped',
    fps: (json['fps'] as num? ?? 0).toDouble(),
    footprintMb: (json['footprint_mb'] as num? ?? 0).toInt(),
    heapMb: (json['heap_mb'] as num? ?? 0).toInt(),
    crash: json['crash'] as String? ?? '',
    gpuError: json['gpu_error'] as String? ?? '',
    peakFootprintMb: (json['peak_footprint_mb'] as num? ?? 0).toInt(),
    httpCacheBytes: (json['http_cache_bytes'] as num? ?? 0).toInt(),
    estimatedGpuTextureBytes: (json['estimated_gpu_texture_bytes'] as num? ?? 0)
        .toInt(),
    estimatedGpuBufferBytes: (json['estimated_gpu_buffer_bytes'] as num? ?? 0)
        .toInt(),
    peakTextureConversionScratchBytes:
        (json['peak_texture_conversion_scratch_bytes'] as num? ?? 0).toInt(),
    presentedFrames: (json['presented_frames'] as num? ?? 0).toInt(),
    renderWidth: (json['render_width'] as num? ?? 0).toInt(),
    renderHeight: (json['render_height'] as num? ?? 0).toInt(),
    worldReady: json['world_ready'] as bool? ?? false,
    inputReady: json['input_ready'] as bool? ?? false,
    audioState: switch (json['audio']) {
      {'last_error': String _} => 'error',
      {'stopped': true} => 'stopped',
      {'suspended': true} => 'suspended',
      {'running': true} => 'playing',
      _ => 'waiting',
    },
    audioError: (json['audio'] as Map?)?['last_error'] as String? ?? '',
    audioUnderruns:
        ((json['audio'] as Map?)?['underrun_frames'] as num?)?.toInt() ?? 0,
    audioCallbacks:
        ((json['audio'] as Map?)?['callbacks'] as num?)?.toInt() ?? 0,
    audioPeak: ((json['audio'] as Map?)?['peak'] as num?)?.toInt() ?? 0,
    padMode: (json['pad'] as Map?)?['mode'] as String? ?? 'waiting',
    rumbleStrong: ((json['pad'] as Map?)?['strong'] as num?)?.toDouble() ?? 0,
    rumbleWeak: ((json['pad'] as Map?)?['weak'] as num?)?.toDouble() ?? 0,
  );

  /// compiling (the first start compiles the game's code), running, stopped or crashed.
  final String state;
  final double fps;

  /// Memory the system counts against the app, in MB (the figure iOS enforces its limit on).
  final int footprintMb;
  final int heapMb;
  final int peakFootprintMb;
  final int httpCacheBytes;

  /// Allocation estimates; do not add these to process footprint.
  final int estimatedGpuTextureBytes;
  final int estimatedGpuBufferBytes;
  final int peakTextureConversionScratchBytes;
  final int presentedFrames;
  final int renderWidth;
  final int renderHeight;

  /// Recognized engine has presented a world frame rather than its loading screen.
  final bool worldReady;
  final String crash;

  /// First retained native GPU error; empty for older runtime status.
  final String gpuError;
  final bool inputReady;
  final String audioState;
  final String audioError;
  final int audioUnderruns;
  final int audioCallbacks;
  final int audioPeak;
  final String padMode;
  final double rumbleStrong;
  final double rumbleWeak;
}

/// How the runtime is started: where the game is and how it should run.
class NativeConfig {
  const NativeConfig({
    required this.buildDir,
    this.dataDir,
    this.dataUrl,
    required this.cacheDir,
    required this.supportDir,
    required this.args,
    this.startMode = 0,
    this.httpCacheMb = 48,
    this.gpuDiagnostics = false,
  }) : assert(
         (dataDir == null) != (dataUrl == null),
         'the game data is a folder or a server, not both',
       );

  /// The folder with game.wasm (`b/<build>` of the mirror).
  final String buildDir;

  /// The mirror's data folder, read from disk.
  final String? dataDir;

  /// Or the launcher's own server (`http://127.0.0.1:<port>`), for sources that are not a plain folder.
  final String? dataUrl;

  /// Compiled game code is kept here between runs.
  final String cacheDir;

  /// The game's own writable files (settings, saves).
  final String supportDir;

  /// Engine command line, as site/homepage.html builds it.
  final List<String> args;

  /// 0 the start menu asks, 1 Story Mode, 2 Sandbox Mode, 3 Sandbox Mode on the env_test level.
  final int startMode;

  /// Maximum optional prefetch cache size in MiB; required reads bypass this limit.
  final int httpCacheMb;

  /// Bounded GPU diagnostics for development acceptance runs.
  final bool gpuDiagnostics;

  String toJson() => jsonEncode({
    'build_dir': buildDir,
    'data': {
      if (dataDir != null) 'dir': dataDir,
      if (dataUrl != null) 'url': dataUrl,
    },
    'cache_dir': cacheDir,
    'support_dir': supportDir,
    'args': args,
    'start_mode': startMode,
    'http_cache_mb': httpCacheMb,
    'gpu_diagnostics': gpuDiagnostics,
  });
}

/// One game at a time: the runtime keeps its state in the process.
class NativeRuntime {
  NativeRuntime._();

  static final instance = NativeRuntime._();

  /// Whether this build of the launcher carries the runtime (hook/build.dart builds it for Apple Silicon Macs,
  /// iPhones and iPads, Apple Silicon iOS Simulator, and 64-bit ARM Android).
  static bool get isBundled {
    if (!(Platform.isMacOS || Platform.isIOS || Platform.isAndroid)) {
      return false;
    }
    return _bundled ??= () {
      try {
        _pendingLogLines();
        return true;
      } on Object {
        return false; // no such asset or symbol: an unsupported build/CPU
      }
    }();
  }

  static bool? _bundled;

  final _logs = StreamController<String>.broadcast();
  NativeCallable<_LogCallback>? _logCallable;

  /// Every line the runtime and the game print.
  Stream<String> get logs => _logs.stream;

  void _listenToLogs() {
    if (_logCallable != null) return;
    // The runtime calls from its own threads: a listener callable posts each line to this isolate.
    final callable = NativeCallable<_LogCallback>.listener((
      Pointer<Utf8> line,
      Pointer<Void> _,
    ) {
      final text = line.toDartString();
      _freeLogLine(line);
      if (!_logs.isClosed) _logs.add(text);
    });
    _logCallable = callable;
    _setLogCallback(callable.nativeFunction, nullptr);
  }

  /// Starts the game. Returns at once: the first start compiles the game's code, see [status].
  bool start(NativeConfig config) {
    _listenToLogs();
    final json = config.toJson().toNativeUtf8();
    try {
      return _start(json) == 0;
    } finally {
      calloc.free(json);
    }
  }

  /// Stops the game and waits for its threads. Not available on phones and tablets (false): there the app is
  /// restarted to leave the game.
  bool stop() => _stop() == 0;

  NativeStatus status() => NativeStatus.fromJson(
    (jsonDecode(_status().toDartString()) as Map).cast<String, Object?>(),
  );

  /// Gives the game its drawing surface: a `CAMetalLayer*` on Apple systems, an `ANativeWindow*` on Android, with
  /// its size in pixels. Call again when the size changes.
  bool attachSurface(int handle, int width, int height) =>
      _attachSurface(Pointer.fromAddress(handle), width, height) == 0;

  /// The surface is going away: returns once the game no longer presents to it.
  void detachSurface() => _detachSurface();

  /// The app went to the background (true) or came back: the game stops presenting and loses focus.
  void setSuspended(bool suspended) => _setSuspended(suspended);

  /// Requests cache cleanup outside the UI and audio callback threads.
  void trimMemory() => _trimMemory();

  /// [code]: the key's DOM `KeyboardEvent.code` ("KeyW"); [text]: the UTF-16 unit the press typed, or 0.
  void key(String code, {required bool pressed, int text = 0}) {
    final c = code.toNativeUtf8();
    _key(c, pressed, text);
    calloc.free(c);
  }

  /// [button]: 0 left, 1 right, 2 middle, 3 back, 4 forward.
  void mouseButton(int button, {required bool pressed}) =>
      _mouseButton(button, pressed);

  /// A position in back-buffer pixels, or a movement when [relative] (the game holds the pointer).
  void mouseMove(double x, double y, {bool relative = false}) =>
      _mouseMove(x, y, relative);

  void mouseWheel(double notches) => _mouseWheel(notches);

  void setPointerLocked(bool locked) => _setPointerLocked(locked);

  void setFocus(bool focused) => _setFocus(focused);

  void padState(NativePadState state) => _padState(
    state.axes[0],
    state.axes[1],
    state.axes[2],
    state.axes[3],
    state.triggers[0],
    state.triggers[1],
    state.buttons,
  );
  void releasePad() => _padRelease();
  void setAudioSuspended(bool suspended) => _audioSetSuspended(suspended);
  void reopenAudio() => _audioReopen();

  /// The start-mode choice after the start: 1 Story Mode, 2 Sandbox Mode, 3 Sandbox Mode on the env_test level.
  /// The game waits for it part-way through loading when it was started with mode 0.
  void setStartMode(int mode) => _setStartMode(mode);
}

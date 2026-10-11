import 'dart:async';
import 'dart:io';
import 'dart:isolate';

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../native/key_codes.dart';
import '../native/pg_runtime.dart';
import '../services/game_options.dart';
import '../services/native_game.dart';
import '../services/native_controls.dart';
import 'native_touch_controls.dart';
import 'native_game_surface.dart';
import 'native_game_chrome.dart';

/// Runs the game with the native runtime, in a Metal view inside the launcher (experimental).
///
/// The native view (macos/Runner/MainFlutterWindow.swift) only draws. Keys and pointer positions come from Flutter's
/// own events on a transparent layer above it; the native side adds the held pointer (hidden, raw movement).
class NativeGamePage extends StatefulWidget {
  const NativeGamePage({
    super.key,
    this.mirror,
    this.serverUrl,
    required this.cacheDir,
    required this.supportDir,
    required this.options,
    required this.onLog,
  });

  /// The mirror folder (with `data/` and `b/<build>/game.wasm`), read from disk.
  final String? mirror;

  /// Or the launcher's running server (any source): the engine is fetched from it once, the data as it is read.
  final String? serverUrl;
  final String cacheDir;
  final String supportDir;
  final GameOptions options;
  final void Function(String line) onLog;

  @override
  State<NativeGamePage> createState() => _NativeGamePageState();
}

class _NativeGamePageState extends State<NativeGamePage>
    with WidgetsBindingObserver {
  static const _channel = MethodChannel('playgta5/native_game_view');
  static const _controls = MethodChannel('playgta5/native_game_controls');
  final _runtime = NativeRuntime.instance;
  final _focus = FocusNode(debugLabel: 'native game');
  StreamSubscription<String>? _logs;
  Timer? _poll;
  Timer? _padPoll;
  Timer? _rumblePoll;
  final _padMenu = NativePadMenu();
  final _padSources = NativePadSources();
  int _touchReset = 0;
  bool get _physicalConnected => _padSources.connected;
  String get _controllerId => _padSources.id;
  Future<Object?> _surfaceQueue = Future.value();
  bool _appActive = true;
  bool _audioFocus = false;
  String _platformAudioError = '';
  bool _controlsActive = false;
  Future<void> _controlQueue = Future.value();
  double _lastStrong = 0, _lastWeak = 0;
  NativeStatus? _status;
  String? _error;
  int _layer = 0;

  /// Size of the game view in pixels: pointer positions are scaled to it.
  Size _renderPixels = Size.zero;

  /// Size of the game view in Flutter's logical pixels.
  Size _view = Size.zero;
  bool _started = false;
  bool _stopping = false;
  bool _locked = false;
  int _buttons = 0;

  /// The start-mode choice (site/homepage.html's Story Mode / Sandbox Mode buttons): 0 until it is made. The game
  /// waits for it part-way through loading; nothing in the game's own picture asks for it.
  late int _startMode = nativeStartMode(widget.options);
  bool _pickingMap = false;
  final _gameplayReadiness = NativeGameplayReadiness();
  bool _optionsOpen = false;
  final _failure = NativeGameFailure();

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _logs = _runtime.logs.listen(widget.onLog);
    _channel.setMethodCallHandler(_onNative);
    _controls.setMethodCallHandler(_onControls);
    _padPoll = Timer.periodic(
      const Duration(milliseconds: 16),
      (_) => _sendPad(),
    );
    _rumblePoll = Timer.periodic(const Duration(milliseconds: 80), (_) {
      if (!_started ||
          _stopping ||
          _failure.failed ||
          !_appActive ||
          !_physicalConnected) {
        return;
      }
      final status = _runtime.status();
      final strong = _focus.hasFocus ? status.rumbleStrong : 0.0;
      final weak = _focus.hasFocus ? status.rumbleWeak : 0.0;
      if (strong != 0 ||
          weak != 0 ||
          strong != _lastStrong ||
          weak != _lastWeak) {
        _rumble(strong, weak);
      }
    });
    if (Platform.isAndroid || Platform.isIOS) {
      // as the in-app browser page does: the whole screen, in landscape
      SystemChrome.setEnabledSystemUIMode(SystemUiMode.immersiveSticky);
      SystemChrome.setPreferredOrientations([
        DeviceOrientation.landscapeLeft,
        DeviceOrientation.landscapeRight,
      ]);
    }
    _poll = Timer.periodic(const Duration(seconds: 1), (_) {
      if (!_started || _stopping || !mounted) return;
      final status = _runtime.status();
      setState(() {
        _status = status;
        _gameplayReadiness.update(
          mode: _startMode,
          presentedFrames: status.presentedFrames,
          inputReady: status.inputReady,
          worldReady: status.worldReady,
        );
      });
      _failure.update(
        status,
        releaseInput: () {
          // Publish suspension before focus: native focus changes also update audio.
          _runtime.setSuspended(true);
          _runtime.setAudioSuspended(true);
          _resetPad();
          _setLocked(false);
          _runtime.setFocus(false);
          _queueControls(false);
        },
        stopVibration: () => _rumble(0, 0),
      );
      if (_failure.failed) setState(() => _error = _failure.message);
    });
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _poll?.cancel();
    _padPoll?.cancel();
    _rumblePoll?.cancel();
    _controls.setMethodCallHandler(null);
    _queueControls(false);
    _channel.setMethodCallHandler(null);
    _setLocked(false);
    _logs?.cancel();
    _focus.dispose();
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    _appActive = state == AppLifecycleState.resumed;
    if (!_appActive) {
      if (_started) _runtime.trimMemory();
      _resetPad();
      _setLocked(false);
    }
    _syncActivity();
    if (mounted) setState(() {});
  }

  void _rumble(double strong, double weak) {
    _lastStrong = strong;
    _lastWeak = weak;
    _controls
        .invokeMethod<void>('rumble', {'strong': strong, 'weak': weak})
        .catchError((Object e) {
          widget.onLog('Controller vibration unavailable: $e');
        });
  }

  void _resetPad() {
    _padMenu.reset();
    _padSources.reset();
    if (mounted) setState(() => _touchReset++);
    if (_started) _runtime.releasePad();
    if (_lastStrong != 0 || _lastWeak != 0) _rumble(0, 0);
  }

  void _queueControls(bool active) {
    _controlQueue = _controlQueue.then((_) async {
      bool canActivate() =>
          active &&
          mounted &&
          !_stopping &&
          !_failure.failed &&
          _appActive &&
          _layer != 0;
      final activate = canActivate();
      if (activate == _controlsActive) return;
      _controlsActive = activate;
      try {
        await _controls.invokeMethod<void>(activate ? 'start' : 'stop');
        if (activate && !canActivate()) {
          await _controls.invokeMethod<void>('stop');
          _controlsActive = false;
          return;
        }
        final focused = activate
            ? await _controls.invokeMethod<bool>('audioActive', true) ?? false
            : false;
        if (activate && !canActivate()) {
          await _controls.invokeMethod<void>('stop');
          _controlsActive = false;
          return;
        }
        if (mounted && !_stopping && !_failure.failed) {
          _audioFocus = focused;
          _runtime.setAudioSuspended(!_appActive || _layer == 0 || !focused);
        }
      } on Object catch (e) {
        _controlsActive = false;
        widget.onLog('Native controls unavailable: $e');
      }
    });
  }

  void _syncActivity() {
    if (!_started) return;
    final active = _appActive && _layer != 0 && !_stopping && !_failure.failed;
    _runtime.setSuspended(!active);
    _runtime.setAudioSuspended(!active || !_audioFocus);
    _runtime.setFocus(active && _focus.hasFocus);
    _queueControls(active);
  }

  Future<Object?> _onControls(MethodCall call) async {
    if (!mounted || _stopping) return null;
    final data = (call.arguments as Map?) ?? const {};
    switch (call.method) {
      case 'controller':
        final connected = data['connected'] == true;
        final id = data['id'] as String? ?? '';
        if (connected != _physicalConnected || id != _controllerId) {
          _resetPad();
          widget.onLog(
            connected
                ? 'Controller connected: ${data['name'] ?? id} ($id)'
                : 'Controller disconnected',
          );
          setState(
            () => _padSources.updatePhysical(
              const NativePadState(),
              connected: connected,
              id: id,
            ),
          );
        }
        if (_appActive && !_failure.failed) {
          _padSources.updatePhysical(
            NativePadState.fromPlatform(data),
            connected: connected,
            id: id,
          );
          _sendPad();
        }
      case 'audioFocus':
        _audioFocus = data['focused'] == true;
        widget.onLog(
          'Native audio focus: ${_audioFocus ? 'active' : 'suspended'}',
        );
        if (_started) {
          _runtime.setAudioSuspended(
            !_audioFocus || !_appActive || _layer == 0 || _failure.failed,
          );
        }
      case 'memoryPressure':
        if (_started) _runtime.trimMemory();
      case 'audioDeviceChanged':
        if (_started && !_failure.failed) _runtime.reopenAudio();
      case 'audioError':
        final message = data['message'] as String? ?? '';
        if (message.isNotEmpty) widget.onLog('Native audio session: $message');
        setState(() => _platformAudioError = message);
    }
    return null;
  }

  void _sendPad() {
    if (!_started ||
        _stopping ||
        _failure.failed ||
        !_appActive ||
        _layer == 0 ||
        !_focus.hasFocus ||
        _optionsOpen) {
      return;
    }
    if (!_physicalConnected &&
        (!(Platform.isAndroid || Platform.isIOS) ||
            _startMode == 0 ||
            _status?.inputReady != true)) {
      return;
    }
    final state = _padSources.state;
    final result = _padMenu.apply(
      state,
      mode: _startMode,
      pickingMap: _pickingMap,
    );
    switch (result.action) {
      case PadMenuAction.story:
        _chooseStart(1);
      case PadMenuAction.sandbox:
        setState(() => _pickingMap = true);
      case PadMenuAction.back:
        setState(() => _pickingMap = false);
      case PadMenuAction.gtaV:
        _chooseStart(2);
      case PadMenuAction.gtaVI:
        _chooseStart(3);
      case PadMenuAction.none:
        break;
    }
    // No controller input may leak through the launcher menu before its choice.
    if (_startMode != 0) _runtime.padState(result.state);
  }

  Future<Object?> _onNative(MethodCall call) {
    if (call.method == 'surface' || call.method == 'surfaceLost') {
      // A replacement surface must wait until the old asynchronous detach has completed.
      final next = _surfaceQueue.then((_) => _handleNative(call));
      _surfaceQueue = next.catchError((Object e) {
        widget.onLog('Native surface: $e');
        return null;
      });
      return next;
    }
    return _handleNative(call);
  }

  Future<Object?> _handleNative(MethodCall call) async {
    // Android may destroy its surface while exit is already awaiting detach.
    // Its release acknowledgement must still wait for the GPU in that case.
    if ((!mounted || _stopping) && call.method != 'surfaceLost') return null;
    if (!mounted && call.method == 'surfaceLost') {
      // A callback queued before disposal must still acknowledge real GPU detach.
      // Do not access the disposed FocusNode or send any new platform controls.
      _layer = 0;
      if (_started) {
        _runtime.releasePad();
        _runtime.setSuspended(true);
        _runtime.setAudioSuspended(true);
        await Isolate.run(() => NativeRuntime.instance.detachSurface());
      }
      return null;
    }
    final args = (call.arguments as Map?)?.cast<String, Object?>() ?? const {};
    switch (call.method) {
      case 'resized':
        final width = args['width'] as int, height = args['height'] as int;
        if (width < 16 || height < 16) break; // not laid out yet
        if (_started && _layer != 0) {
          _runtime.attachSurface(_layer, width, height);
        }
      case 'surface':
        // Android: the surface exists (again) or changed size
        _layer = args['handle'] as int;
        final width = args['width'] as int, height = args['height'] as int;
        if (_started) {
          _runtime.attachSurface(_layer, width, height);
          _syncActivity();
        } else {
          _start(width, height);
        }
      case 'surfaceLost':
        // Android is about to release the window: the runtime must be off it first
        _layer = 0;
        if (_started) {
          _resetPad();
          _syncActivity();
          await Isolate.run(() => NativeRuntime.instance.detachSurface());
        }
      case 'motion':
        if (_locked) {
          _runtime.mouseMove(
            (args['dx'] as num).toDouble(),
            (args['dy'] as num).toDouble(),
            relative: true,
          );
        }
    }
    return null;
  }

  /// The view exists: its layer becomes the game's surface and the game starts at the view's size.
  Future<void> _onViewCreated(int id) async {
    final next = _surfaceQueue.then((_) => _readCreatedSurface());
    _surfaceQueue = next.catchError((Object e) {
      widget.onLog('Native surface: $e');
    });
    await next;
  }

  Future<void> _readCreatedSurface() async {
    final surface = (await _channel.invokeMethod<Map<Object?, Object?>>(
      'surface',
    ))?.cast<String, Object?>();
    if (!mounted || _stopping) return;
    if (surface?['pending'] == 1) return;
    if (surface == null) {
      setState(() => _error = 'The game view has no drawing layer.');
      return;
    }
    _layer = surface['layer'] as int;
    // The native view may not be laid out yet (it reports 1x1 then): Flutter already knows the size it will get.
    final ratio = MediaQuery.devicePixelRatioOf(context);
    var width = surface['width'] as int, height = surface['height'] as int;
    if (width < 16 || height < 16) {
      width = (_view.width * ratio).round();
      height = (_view.height * ratio).round();
    }
    if (_started) {
      _runtime.attachSurface(_layer, width, height);
      _syncActivity();
    } else {
      _start(width, height);
    }
  }

  void _setRenderPixels(int width, int height) {
    final render = nativeRenderSize(
      widget.options,
      width: width,
      height: height,
    );
    _renderPixels = Size(render.width.toDouble(), render.height.toDouble());
  }

  void _start(int width, int height) {
    _setRenderPixels(width, height);
    final mirror = widget.mirror;
    final config = NativeConfig(
      buildDir: mirror != null
          ? nativeBuildDir(mirror)
          : '${widget.cacheDir}/build',
      dataDir: mirror != null ? '$mirror/data' : null,
      dataUrl: mirror != null ? null : widget.serverUrl,
      cacheDir: widget.cacheDir,
      supportDir: widget.supportDir,
      args: nativeEngineArgs(widget.options, width: width, height: height),
      startMode: nativeStartMode(widget.options),
      httpCacheMb: widget.options.httpCacheMb,
      gpuDiagnostics: const bool.fromEnvironment('GPU_DIAGNOSTICS'),
    );
    widget.onLog('Native runtime: starting at ${width}x$height');
    if (!_runtime.start(config)) {
      setState(
        () => _error = 'The native runtime did not start (see the log).',
      );
      return;
    }
    if (_layer != 0) _runtime.attachSurface(_layer, width, height);
    setState(() => _started = true);
    _focus.requestFocus();
    _syncActivity();
  }

  void _setLocked(bool value) {
    if (_locked == value) return;
    _locked = value;
    _channel.invokeMethod<void>('setPointerLocked', value);
    if (_started) _runtime.setPointerLocked(value);
  }

  KeyEventResult _onKey(FocusNode node, KeyEvent event) {
    if (!_started) return KeyEventResult.ignored;
    final code = domKeyCode(event.physicalKey);
    if (code == null) return KeyEventResult.ignored;
    if (code == 'Escape' &&
        (Platform.isMacOS || Platform.isWindows || Platform.isLinux)) {
      if (event is KeyDownEvent) _openOptions();
      return KeyEventResult.handled;
    }
    if (_optionsOpen || _failure.failed) return KeyEventResult.handled;
    if (_startMode == 0) {
      // the start menu's keys, as on the game page: Enter, Space then 5 or 6, Backspace
      if (event is KeyDownEvent) {
        switch (code) {
          case 'Enter' || 'NumpadEnter' when !_pickingMap:
            _chooseStart(1);
          case 'Space' when !_pickingMap:
            setState(() => _pickingMap = true);
          case 'Digit5' || 'Numpad5' when _pickingMap:
            _chooseStart(2);
          case 'Digit6' || 'Numpad6' when _pickingMap:
            _chooseStart(3);
          case 'Backspace' when _pickingMap:
            setState(() => _pickingMap = false);
        }
      }
      return KeyEventResult.handled;
    }
    if (event is KeyDownEvent) {
      final typed = event.character;
      _runtime.key(
        code,
        pressed: true,
        text: typed != null && typed.length == 1 ? typed.codeUnitAt(0) : 0,
      );
    } else if (event is KeyUpEvent) {
      _runtime.key(code, pressed: false);
    }
    return KeyEventResult
        .handled; // repeats too: the game reads held keys itself
  }

  void _chooseStart(int mode) {
    _runtime.setStartMode(mode);
    widget.onLog(
      'Native runtime: start mode ${const {1: 'story', 2: 'sandbox', 3: 'sandbox on env_test'}[mode]}',
    );
    setState(() {
      _startMode = mode;
      _pickingMap = false;
    });
    _focus.requestFocus();
  }

  Widget _startMenu() {
    Widget button(String text, String key, VoidCallback onPressed) => Padding(
      padding: const EdgeInsets.only(left: 8),
      child: FilledButton.tonal(
        onPressed: onPressed,
        child: Text('$text  [$key]'),
      ),
    );
    return Positioned(
      right: 24,
      bottom: 24,
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: _pickingMap
            ? [
                button(
                  'Back',
                  'Backspace',
                  () => setState(() => _pickingMap = false),
                ),
                button('GTA V Map', '5', () => _chooseStart(2)),
                button('GTA VI Map', '6', () => _chooseStart(3)),
              ]
            : [
                button(
                  'Sandbox Mode',
                  'Space',
                  () => setState(() => _pickingMap = true),
                ),
                button('Story Mode', 'Enter', () => _chooseStart(1)),
              ],
      ),
    );
  }

  void _onButtons(PointerEvent event) {
    if (!_started || _failure.failed || event.kind != PointerDeviceKind.mouse) {
      return;
    }
    const bits = {
      kPrimaryMouseButton: 0,
      kSecondaryMouseButton: 1,
      kMiddleMouseButton: 2,
      kBackMouseButton: 3,
      kForwardMouseButton: 4,
    };
    for (final entry in bits.entries) {
      final was = _buttons & entry.key != 0,
          now = event.buttons & entry.key != 0;
      if (was != now) _runtime.mouseButton(entry.value, pressed: now);
    }
    _buttons = event.buttons;
  }

  void _onPosition(PointerEvent event, Size view) {
    if (!_started || _failure.failed || _locked || view.isEmpty) return;
    _runtime.mouseMove(
      event.localPosition.dx * _renderPixels.width / view.width,
      event.localPosition.dy * _renderPixels.height / view.height,
    );
  }

  Future<void> _openOptions() async {
    if (_optionsOpen || _stopping || !mounted) return;
    _optionsOpen = true;
    _setLocked(false);
    _resetPad();
    final status = _status;
    String mib(int bytes) =>
        '${(bytes / (1024 * 1024)).toStringAsFixed(1)} MiB';
    final diagnostics = status == null
        ? 'Starting…'
        : [
            '${status.state} · ${status.fps.round()} FPS',
            'Rendered frame: ${status.renderWidth} × ${status.renderHeight}',
            'Process memory: ${status.footprintMb} MB · peak ${status.peakFootprintMb} MB',
            'Estimated GPU textures: ${mib(status.estimatedGpuTextureBytes)}',
            'Estimated GPU buffers: ${mib(status.estimatedGpuBufferBytes)}',
            'HTTP cache: ${mib(status.httpCacheBytes)} / ${widget.options.httpCacheMb} MiB',
            'Peak texture conversion scratch: ${mib(status.peakTextureConversionScratchBytes)}',
            'GPU estimates are not added to process memory.',
            'Sound: ${status.audioState} · underrun frames ${status.audioUnderruns}',
            if (status.gpuError.isNotEmpty) 'GPU: ${status.gpuError}',
            if (status.audioError.isNotEmpty) status.audioError,
            if (_platformAudioError.isNotEmpty) _platformAudioError,
            ?_error,
          ].join('\n');
    await showDialog<void>(
      context: context,
      builder: (dialogContext) => NativeLauncherOptionsDialog(
        diagnostics: diagnostics,
        onExit: () {
          Navigator.of(dialogContext).pop();
          _leave();
        },
      ),
    );
    _optionsOpen = false;
    if (mounted && !_stopping) _focus.requestFocus();
  }

  Future<void> _leave() async {
    if (_stopping) return;
    setState(() => _stopping = true);
    _resetPad();
    if (_started) {
      _runtime.setSuspended(true);
      _runtime.setAudioSuspended(true);
    }
    await _surfaceQueue;
    if (_started) {
      await Isolate.run(() => NativeRuntime.instance.detachSurface());
    }
    _queueControls(false);
    await _controlQueue;
    _setLocked(false);
    if (_started) {
      if (Platform.isAndroid || Platform.isIOS) {
        // The game's threads cannot be stopped on phones and tablets: leaving the game closes the launcher.
        exit(0);
      }
      // joining the game's threads takes a few seconds: not on the UI thread
      await Isolate.run(() => NativeRuntime.instance.stop());
    }
    if (mounted) Navigator.of(context).pop();
  }

  @override
  Widget build(BuildContext context) {
    final status = _status;
    final baseLabel = _stopping
        ? 'Stopping…'
        : _error != null
        ? 'Stopped: $_error'
        : !_started || status == null
        ? 'Starting…'
        : status.state == 'compiling'
        ? 'Compiling the game code (first start only)…'
        : _startMode == 0
        ? 'Choose Story Mode or Sandbox Mode to continue (bottom right)'
        : '${status.fps.round()} FPS · ${status.footprintMb} MB${status.audioError.isNotEmpty ? ' · Sound: ${status.audioError}' : ''}';
    final label = _platformAudioError.isEmpty
        ? baseLabel
        : '$baseLabel · Sound: $_platformAudioError';
    return PopScope(
      canPop: false,
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop) _leave();
      },
      child: Scaffold(
        backgroundColor: Colors.black,
        body: NativeGameChrome(
          ready: _gameplayReadiness.ready,
          label: label,
          stopping: _stopping,
          audioError: _platformAudioError.isNotEmpty
              ? _platformAudioError
              : status?.audioError ?? '',
          onOptions: _openOptions,
          onExit: _leave,
          child: LayoutBuilder(
            builder: (context, constraints) {
              final view = _view = constraints.biggest;
              return Stack(
                fit: StackFit.expand,
                children: [
                  NativeGameSurface(onViewCreated: _onViewCreated),
                  Focus(
                    focusNode: _focus,
                    autofocus: true,
                    onKeyEvent: _onKey,
                    onFocusChange: (focused) {
                      if (!focused) _setLocked(false);
                      if (!focused) _resetPad();
                      if (_started) {
                        _runtime.setFocus(
                          focused &&
                              _appActive &&
                              _layer != 0 &&
                              !_failure.failed,
                        );
                      }
                      if (mounted) setState(() {});
                    },
                    child: Listener(
                      behavior: HitTestBehavior.opaque,
                      onPointerDown: (e) {
                        _focus.requestFocus();
                        if (_startMode != 0 &&
                            !_failure.failed &&
                            e.kind == PointerDeviceKind.mouse &&
                            Platform.isMacOS) {
                          _setLocked(true);
                        }
                        _onButtons(e);
                      },
                      onPointerUp: _onButtons,
                      onPointerCancel: _onButtons,
                      onPointerMove: (e) {
                        _onButtons(e);
                        _onPosition(e, view);
                      },
                      onPointerHover: (e) => _onPosition(e, view),
                      onPointerSignal: (e) {
                        // one notch per ~100 px, up is positive (site/homepage.html)
                        if (e is PointerScrollEvent &&
                            _started &&
                            !_failure.failed) {
                          _runtime.mouseWheel(-e.scrollDelta.dy / 100);
                        }
                      },
                      child: const SizedBox.expand(),
                    ),
                  ),
                  if ((Platform.isAndroid || Platform.isIOS) &&
                      _appActive &&
                      _focus.hasFocus &&
                      _layer != 0 &&
                      !_stopping &&
                      !_optionsOpen &&
                      !_physicalConnected &&
                      _started &&
                      _startMode != 0 &&
                      _status?.inputReady == true &&
                      _error == null)
                    NativeTouchControls(
                      resetToken: _touchReset,
                      onChanged: (state) {
                        _padSources.touch = state;
                        _sendPad();
                      },
                    ),
                  if (_started && _startMode == 0 && _error == null)
                    _startMenu(),
                  if (_error != null)
                    Center(
                      child: ConstrainedBox(
                        constraints: const BoxConstraints(maxWidth: 560),
                        child: Container(
                          margin: const EdgeInsets.all(24),
                          padding: const EdgeInsets.all(24),
                          color: Colors.black87,
                          child: SingleChildScrollView(
                            child: Text(
                              _error!,
                              style: const TextStyle(color: Colors.white),
                            ),
                          ),
                        ),
                      ),
                    ),
                ],
              );
            },
          ),
        ),
      ),
    );
  }
}

import 'dart:async';
import 'dart:isolate';

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../native/key_codes.dart';
import '../native/pg_runtime.dart';
import '../services/game_options.dart';
import '../services/native_game.dart';

/// Runs the game with the native runtime, in a Metal view inside the launcher (experimental).
///
/// The native view (macos/Runner/MainFlutterWindow.swift) only draws. Keys and pointer positions come from Flutter's
/// own events on a transparent layer above it; the native side adds the held pointer (hidden, raw movement).
class NativeGamePage extends StatefulWidget {
  const NativeGamePage({
    super.key,
    required this.mirror,
    required this.cacheDir,
    required this.supportDir,
    required this.options,
    required this.onLog,
  });

  /// The mirror folder (with `data/` and `b/<build>/game.wasm`).
  final String mirror;
  final String cacheDir;
  final String supportDir;
  final GameOptions options;
  final void Function(String line) onLog;

  @override
  State<NativeGamePage> createState() => _NativeGamePageState();
}

class _NativeGamePageState extends State<NativeGamePage> {
  static const _channel = MethodChannel('playgta5/native_game_view');
  final _runtime = NativeRuntime.instance;
  final _focus = FocusNode(debugLabel: 'native game');
  StreamSubscription<String>? _logs;
  Timer? _poll;
  NativeStatus? _status;
  String? _error;
  int _layer = 0;

  /// Size of the game view in pixels: pointer positions are scaled to it.
  Size _pixels = Size.zero;

  /// Size of the game view in Flutter's logical pixels.
  Size _view = Size.zero;
  bool _started = false;
  bool _stopping = false;
  bool _locked = false;
  int _buttons = 0;

  @override
  void initState() {
    super.initState();
    _logs = _runtime.logs.listen(widget.onLog);
    _channel.setMethodCallHandler(_onNative);
    _poll = Timer.periodic(const Duration(seconds: 1), (_) {
      if (!_started || _stopping || !mounted) return;
      final status = _runtime.status();
      setState(() => _status = status);
      if (status.state == 'crashed' && _error == null) setState(() => _error = status.crash);
    });
  }

  @override
  void dispose() {
    _poll?.cancel();
    _channel.setMethodCallHandler(null);
    _setLocked(false);
    _logs?.cancel();
    _focus.dispose();
    super.dispose();
  }

  Future<Object?> _onNative(MethodCall call) async {
    final args = (call.arguments as Map?)?.cast<String, Object?>() ?? const {};
    switch (call.method) {
      case 'resized':
        final width = args['width'] as int, height = args['height'] as int;
        if (width < 16 || height < 16) break; // not laid out yet
        _pixels = Size(width.toDouble(), height.toDouble());
        if (_started && _layer != 0) _runtime.attachSurface(_layer, width, height);
      case 'motion':
        if (_locked) {
          _runtime.mouseMove((args['dx'] as num).toDouble(), (args['dy'] as num).toDouble(), relative: true);
        }
    }
    return null;
  }

  /// The view exists: its layer becomes the game's surface and the game starts at the view's size.
  Future<void> _onViewCreated(int id) async {
    final surface = (await _channel.invokeMethod<Map<Object?, Object?>>('surface'))?.cast<String, Object?>();
    if (!mounted) return;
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
    _pixels = Size(width.toDouble(), height.toDouble());
    final config = NativeConfig(
      buildDir: nativeBuildDir(widget.mirror),
      dataDir: '${widget.mirror}/data',
      cacheDir: widget.cacheDir,
      supportDir: widget.supportDir,
      args: nativeEngineArgs(widget.options, width: width, height: height),
      startMode: nativeStartMode(widget.options),
    );
    widget.onLog('Native runtime: starting at ${width}x$height');
    if (!_runtime.start(config)) {
      setState(() => _error = 'The native runtime did not start (see the log).');
      return;
    }
    _runtime.attachSurface(_layer, width, height);
    setState(() => _started = true);
    _focus.requestFocus();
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
    if (event is KeyDownEvent) {
      if (code == 'Escape') _setLocked(false); // as in the browser: Esc gives the pointer back
      final typed = event.character;
      _runtime.key(code, pressed: true, text: typed != null && typed.length == 1 ? typed.codeUnitAt(0) : 0);
    } else if (event is KeyUpEvent) {
      _runtime.key(code, pressed: false);
    }
    return KeyEventResult.handled; // repeats too: the game reads held keys itself
  }

  void _onButtons(PointerEvent event) {
    if (!_started) return;
    const bits = {
      kPrimaryMouseButton: 0,
      kSecondaryMouseButton: 1,
      kMiddleMouseButton: 2,
      kBackMouseButton: 3,
      kForwardMouseButton: 4,
    };
    for (final entry in bits.entries) {
      final was = _buttons & entry.key != 0, now = event.buttons & entry.key != 0;
      if (was != now) _runtime.mouseButton(entry.value, pressed: now);
    }
    _buttons = event.buttons;
  }

  void _onPosition(PointerEvent event, Size view) {
    if (!_started || _locked || view.isEmpty) return;
    _runtime.mouseMove(
      event.localPosition.dx * _pixels.width / view.width,
      event.localPosition.dy * _pixels.height / view.height,
    );
  }

  Future<void> _leave() async {
    if (_stopping) return;
    setState(() => _stopping = true);
    _setLocked(false);
    if (_started) {
      // joining the game's threads takes a few seconds: not on the UI thread
      await Isolate.run(() => NativeRuntime.instance.stop());
    }
    if (mounted) Navigator.of(context).pop();
  }

  @override
  Widget build(BuildContext context) {
    final status = _status;
    final label = _stopping
        ? 'Stopping…'
        : _error != null
        ? 'Stopped: $_error'
        : !_started || status == null
        ? 'Starting…'
        : status.state == 'compiling'
        ? 'Compiling the game code (first start only)…'
        : '${status.fps.round()} FPS · ${status.footprintMb} MB';
    return PopScope(
      canPop: false,
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop) _leave();
      },
      child: Scaffold(
        backgroundColor: Colors.black,
        body: Column(
          children: [
            Material(
              color: Theme.of(context).colorScheme.surfaceContainer,
              child: SizedBox(
                height: 40,
                child: Row(
                  children: [
                    TextButton.icon(
                      onPressed: _stopping ? null : _leave,
                      icon: const Icon(Icons.arrow_back),
                      label: const Text('Launcher'),
                    ),
                    const SizedBox(width: 8),
                    Expanded(child: Text(label, maxLines: 1, overflow: TextOverflow.ellipsis)),
                    const Text('Native (experimental) · click the game to capture the mouse, Esc releases it'),
                    const SizedBox(width: 12),
                  ],
                ),
              ),
            ),
            Expanded(
              child: LayoutBuilder(
                builder: (context, constraints) {
                  final view = _view = constraints.biggest;
                  return Stack(
                    fit: StackFit.expand,
                    children: [
                      AppKitView(viewType: 'playgta5/native_game_view', onPlatformViewCreated: _onViewCreated),
                      Focus(
                        focusNode: _focus,
                        autofocus: true,
                        onKeyEvent: _onKey,
                        onFocusChange: (focused) {
                          if (!focused) _setLocked(false);
                          if (_started) _runtime.setFocus(focused);
                        },
                        child: Listener(
                          behavior: HitTestBehavior.opaque,
                          onPointerDown: (e) {
                            _focus.requestFocus();
                            _setLocked(true);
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
                            if (e is PointerScrollEvent && _started) _runtime.mouseWheel(-e.scrollDelta.dy / 100);
                          },
                          child: const SizedBox.expand(),
                        ),
                      ),
                    ],
                  );
                },
              ),
            ),
          ],
        ),
      ),
    );
  }
}

import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter/scheduler.dart';

import '../services/native_controls.dart';

/// The browser's standard gamepad overlay, expressed in logical Flutter pixels.
class NativeTouchControls extends StatefulWidget {
  const NativeTouchControls({
    super.key,
    required this.onChanged,
    this.resetToken = 0,
  });
  final ValueChanged<NativePadState> onChanged;
  final int resetToken;

  @override
  State<NativeTouchControls> createState() => _NativeTouchControlsState();
}

class _NativeTouchControlsState extends State<NativeTouchControls>
    with SingleTickerProviderStateMixin {
  final _buttons = <int, int>{}; // pointer -> standard button
  final _look = <int, Offset>{};
  final _axes = <double>[0, 0, 0, 0];
  int? _movePointer;
  Offset? _origin;
  Offset _lookDelta = Offset.zero;
  Size _size = Size.zero;
  Duration? _previous;
  late final Ticker _ticker;

  @override
  void initState() {
    super.initState();
    _ticker = createTicker(_tick)..start();
  }

  @override
  void didUpdateWidget(NativeTouchControls oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.resetToken != widget.resetToken) {
      _buttons.clear();
      _look.clear();
      _axes.fillRange(0, 4, 0);
      _movePointer = null;
      _origin = null;
      _lookDelta = Offset.zero;
      _previous = null;
      _emit();
    }
  }

  @override
  void dispose() {
    _ticker.dispose();
    super.dispose();
  }

  void _emit() {
    var bits = 0;
    for (final index in _buttons.values) {
      bits |= 1 << index;
    }
    widget.onChanged(
      NativePadState(
        axes: List.of(_axes),
        triggers: [bits & 64 != 0 ? 1 : 0, bits & 128 != 0 ? 1 : 0],
        buttons: bits,
      ),
    );
  }

  void _tick(Duration elapsed) {
    final dt = _previous == null
        ? .016
        : ((elapsed - _previous!).inMicroseconds / 1e6).clamp(.001, .1);
    _previous = elapsed;
    if (_size.isEmpty) return;
    final full = _size.width * .5;
    final k = 1 - math.exp(-dt / .04);
    final tx = (_lookDelta.dx / dt / full).clamp(-1.0, 1.0);
    final ty = (_lookDelta.dy / dt / full).clamp(-1.0, 1.0);
    _lookDelta = Offset.zero;
    final oldX = _axes[2], oldY = _axes[3];
    _axes[2] += (tx - _axes[2]) * k;
    _axes[3] += (ty - _axes[3]) * k;
    if (_axes[2].abs() < .02) _axes[2] = 0;
    if (_axes[3].abs() < .02) _axes[3] = 0;
    if (oldX != _axes[2] || oldY != _axes[3]) _emit();
  }

  void _down(PointerDownEvent e) {
    if (!mounted) return;
    if (e.localPosition.dx < _size.width * .4 && _movePointer == null) {
      setState(() {
        _movePointer = e.pointer;
        _origin = e.localPosition;
      });
    } else {
      _look[e.pointer] = e.localPosition;
    }
  }

  void _move(PointerMoveEvent e) {
    if (!mounted) return;
    if (e.pointer == _movePointer) {
      final radius = math.min(_size.width, _size.height) * .14;
      final d = (e.localPosition - _origin!) / radius;
      final m = math.max(1.0, d.distance);
      setState(() {
        _axes[0] = d.dx / m;
        _axes[1] = d.dy / m;
      });
      _emit();
    } else if (_look.containsKey(e.pointer)) {
      _lookDelta += e.localPosition - _look[e.pointer]!;
      _look[e.pointer] = e.localPosition;
    }
  }

  void _up(PointerEvent e) {
    if (!mounted) return;
    if (e.pointer == _movePointer) {
      setState(() {
        _movePointer = null;
        _origin = null;
        _axes[0] = _axes[1] = 0;
      });
    }
    _look.remove(e.pointer);
    if (_look.isEmpty) {
      _lookDelta = Offset.zero;
      _axes[2] = _axes[3] = 0;
    }
    _emit();
  }

  @override
  Widget build(BuildContext context) => LayoutBuilder(
    builder: (context, constraints) {
      _size = constraints.biggest;
      final v = math.min(_size.width, _size.height) / 100;
      final safe = MediaQuery.paddingOf(context);
      Widget button(
        String label,
        int index, {
        double? left,
        double? right,
        double? top,
        double? bottom,
        double w = 12,
        double h = 12,
      }) {
        final held = _buttons.containsValue(index);
        return Positioned(
          left: left == null ? null : safe.left + left * v,
          right: right == null ? null : safe.right + right * v,
          top: top == null ? null : safe.top + top * v,
          bottom: bottom == null ? null : safe.bottom + bottom * v,
          width: math.max(40, w * v),
          height: math.max(40, h * v),
          child: Listener(
            behavior: HitTestBehavior.opaque,
            onPointerDown: (e) {
              if (!mounted) return;
              setState(() => _buttons[e.pointer] = index);
              _emit();
            },
            onPointerUp: (e) {
              if (!mounted) return;
              setState(() => _buttons.remove(e.pointer));
              _emit();
            },
            onPointerCancel: (e) {
              if (!mounted) return;
              setState(() => _buttons.remove(e.pointer));
              _emit();
            },
            child: Semantics(
              label: label,
              button: true,
              child: DecoratedBox(
                decoration: BoxDecoration(
                  color: held
                      ? Colors.white.withValues(alpha: .45)
                      : Colors.black.withValues(alpha: .28),
                  border: Border.all(
                    color: Colors.white.withValues(alpha: .55),
                  ),
                  borderRadius: BorderRadius.circular(w == h ? 100 : 12),
                ),
                child: Center(
                  child: Text(
                    label,
                    style: TextStyle(
                      color: held
                          ? Colors.black
                          : Colors.white.withValues(alpha: .85),
                      fontWeight: FontWeight.bold,
                      fontSize: math.max(12, 3 * v),
                    ),
                  ),
                ),
              ),
            ),
          ),
        );
      }

      return Stack(
        children: [
          Positioned.fill(
            child: Listener(
              behavior: HitTestBehavior.opaque,
              onPointerDown: _down,
              onPointerMove: _move,
              onPointerUp: _up,
              onPointerCancel: _up,
              child: const SizedBox.expand(),
            ),
          ),
          if (_origin case final origin?)
            Positioned(
              left: origin.dx - 14 * v,
              top: origin.dy - 14 * v,
              width: 28 * v,
              height: 28 * v,
              child: IgnorePointer(
                child: DecoratedBox(
                  decoration: BoxDecoration(
                    shape: BoxShape.circle,
                    color: Colors.black.withValues(alpha: .2),
                    border: Border.all(color: Colors.white54),
                  ),
                  child: Center(
                    child: Transform.translate(
                      offset: Offset(_axes[0] * 14 * v, _axes[1] * 14 * v),
                      child: Container(
                        width: 11 * v,
                        height: 11 * v,
                        decoration: const BoxDecoration(
                          shape: BoxShape.circle,
                          color: Colors.white54,
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            ),
          button('A', 0, right: 18, bottom: 5),
          button('B', 1, right: 5, bottom: 18),
          button('X', 2, right: 31, bottom: 18),
          button('Y', 3, right: 18, bottom: 31),
          button('RT', 7, right: 4, bottom: 47, w: 15, h: 10),
          button('LT', 6, right: 21, bottom: 47, w: 15, h: 10),
          button('RB', 5, right: 4, top: 4, w: 15, h: 9),
          button('LB', 4, left: 4, top: 4, w: 15, h: 9),
          button(
            'View',
            8,
            left: _size.width / v * .5 - 16,
            top: 3,
            w: 14,
            h: 7,
          ),
          button(
            'Menu',
            9,
            left: _size.width / v * .5 + 2,
            top: 3,
            w: 14,
            h: 7,
          ),
          button('L3', 10, left: 22, top: 4, w: 9, h: 9),
          button('R3', 11, right: 34, bottom: 4, w: 9, h: 9),
          button('▲', 12, left: 12, top: 21, w: 8, h: 8),
          button('▼', 13, left: 12, top: 39, w: 8, h: 8),
          button('◀', 14, left: 3, top: 30, w: 8, h: 8),
          button('▶', 15, left: 21, top: 30, w: 8, h: 8),
        ],
      );
    },
  );
}

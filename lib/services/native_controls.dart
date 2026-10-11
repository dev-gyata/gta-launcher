/// Standard gamepad state shared by physical controllers and the touch overlay.
class NativePadState {
  const NativePadState({
    this.axes = const [0, 0, 0, 0],
    this.triggers = const [0, 0],
    this.buttons = 0,
  });

  factory NativePadState.fromPlatform(Map<Object?, Object?> data) {
    double value(Object? v, double min) =>
        v is num && v.isFinite ? v.toDouble().clamp(min, 1) : 0;
    final axes = data['axes'] as List? ?? const [];
    final triggers = data['triggers'] as List? ?? const [];
    return NativePadState(
      axes: List.generate(
        4,
        (i) => value(i < axes.length ? axes[i] : null, -1),
      ),
      triggers: List.generate(
        2,
        (i) => value(i < triggers.length ? triggers[i] : null, 0),
      ),
      buttons: ((data['buttons'] as num?)?.toInt() ?? 0) & 0xffff,
    );
  }

  final List<double> axes;
  final List<double> triggers;
  final int buttons;
}

enum PadMenuAction { none, story, sandbox, back, gtaV, gtaVI }

/// A physical controller wins; handover never restores a touch held earlier.
class NativePadSources {
  NativePadState _physical = const NativePadState();
  NativePadState _touch = const NativePadState();
  bool connected = false;
  String id = '';
  NativePadState get state => connected ? _physical : _touch;
  set touch(NativePadState value) {
    if (!connected) {
      _touch = value;
    }
  }

  void updatePhysical(
    NativePadState value, {
    required bool connected,
    required String id,
  }) {
    if (this.connected != connected || this.id != id) {
      reset();
    }
    this.connected = connected;
    this.id = id;
    _physical = connected ? value : const NativePadState();
  }

  void reset() {
    _physical = _touch = const NativePadState();
  }
}

/// Selection presses belong to the start menu until their buttons are released.
class NativePadMenu {
  int _previous = 0;
  int _taken = 0;

  void reset() {
    _previous = 0;
    _taken = 0;
  }

  ({NativePadState state, PadMenuAction action}) apply(
    NativePadState state, {
    required int mode,
    required bool pickingMap,
  }) {
    final pressed = state.buttons & ~_previous;
    _taken &= state.buttons;
    var action = PadMenuAction.none;
    if (mode == 0) {
      if (pressed & 1 != 0) {
        action = pickingMap ? PadMenuAction.gtaV : PadMenuAction.story;
      } else if (pressed & 4 != 0) {
        action = pickingMap ? PadMenuAction.gtaVI : PadMenuAction.sandbox;
      } else if (pressed & 2 != 0 && pickingMap) {
        action = PadMenuAction.back;
      }
      _taken |= pressed & 7;
    }
    _previous = state.buttons;
    return (
      state: NativePadState(
        axes: state.axes,
        triggers: state.triggers,
        buttons: state.buttons & ~_taken,
      ),
      action: action,
    );
  }
}

import 'package:flutter/services.dart';

/// The DOM `KeyboardEvent.code` of a physical key, which is how the game's input names keys
/// (site/homepage.html, native/src/input.rs). Flutter identifies physical keys by USB HID usage (page 7).
String? domKeyCode(PhysicalKeyboardKey key) {
  final usage = key.usbHidUsage;
  if (usage >> 16 != 0x7) return null;
  final id = usage & 0xffff;
  if (id >= 0x04 && id <= 0x1d) return 'Key${String.fromCharCode(0x41 + id - 0x04)}';
  if (id >= 0x1e && id <= 0x26) return 'Digit${id - 0x1d}';
  if (id >= 0x3a && id <= 0x45) return 'F${id - 0x39}';
  if (id >= 0x59 && id <= 0x61) return 'Numpad${id - 0x58}';
  return _named[id];
}

const _named = <int, String>{
  0x27: 'Digit0',
  0x28: 'Enter',
  0x29: 'Escape',
  0x2a: 'Backspace',
  0x2b: 'Tab',
  0x2c: 'Space',
  0x2d: 'Minus',
  0x2e: 'Equal',
  0x2f: 'BracketLeft',
  0x30: 'BracketRight',
  0x31: 'Backslash',
  0x33: 'Semicolon',
  0x34: 'Quote',
  0x35: 'Backquote',
  0x36: 'Comma',
  0x37: 'Period',
  0x38: 'Slash',
  0x39: 'CapsLock',
  0x46: 'PrintScreen',
  0x47: 'ScrollLock',
  0x48: 'Pause',
  0x49: 'Insert',
  0x4a: 'Home',
  0x4b: 'PageUp',
  0x4c: 'Delete',
  0x4d: 'End',
  0x4e: 'PageDown',
  0x4f: 'ArrowRight',
  0x50: 'ArrowLeft',
  0x51: 'ArrowDown',
  0x52: 'ArrowUp',
  0x53: 'NumLock',
  0x54: 'NumpadDivide',
  0x55: 'NumpadMultiply',
  0x56: 'NumpadSubtract',
  0x57: 'NumpadAdd',
  0x58: 'NumpadEnter',
  0x62: 'Numpad0',
  0x63: 'NumpadDecimal',
  0x64: 'IntlBackslash',
  0x65: 'ContextMenu',
  0xe0: 'ControlLeft',
  0xe1: 'ShiftLeft',
  0xe2: 'AltLeft',
  0xe3: 'MetaLeft',
  0xe4: 'ControlRight',
  0xe5: 'ShiftRight',
  0xe6: 'AltRight',
  0xe7: 'MetaRight',
};

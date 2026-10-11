import 'dart:io' show Platform;

import 'package:flutter/material.dart';

import '../services/device.dart';
import '../services/game_options.dart';

/// Edits the game options (passed to the game page as URL options).
/// Pops with the new options, or null when cancelled.
class GameOptionsDialog extends StatefulWidget {
  const GameOptionsDialog({
    super.key,
    required this.initial,
    this.mobile = false,
  });

  final GameOptions initial;

  /// Allows mobile presentation to be tested without overriding dart:io.
  final bool mobile;

  @override
  State<GameOptionsDialog> createState() => _GameOptionsDialogState();
}

class _GameOptionsDialogState extends State<GameOptionsDialog> {
  late GameOptions _o = widget.initial;

  void _set(GameOptions o) => setState(() => _o = o);

  Widget _choice<T>(
    String label,
    T value,
    Map<T, String> options,
    ValueChanged<T> onChanged, {
    String? help,
    Set<T> disabled = const {},
  }) {
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 6),
      child: DropdownButtonFormField<T>(
        key: ValueKey((label, value)),
        initialValue: value,
        isExpanded: true,
        decoration: InputDecoration(
          labelText: label,
          helperText: help,
          helperMaxLines: 3,
          border: const OutlineInputBorder(),
          isDense: true,
        ),
        items: [
          for (final e in options.entries)
            DropdownMenuItem(
              value: e.key,
              enabled: !disabled.contains(e.key),
              child: Text(e.value),
            ),
        ],
        onChanged: (v) {
          if (v != null) onChanged(v);
        },
      ),
    );
  }

  Widget _slider(
    String label,
    double value,
    double min,
    double max,
    int divisions,
    String Function(double) text,
    ValueChanged<double> onChanged,
  ) {
    return Padding(
      padding: const EdgeInsets.only(top: 6),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(
            '$label: ${text(value)}',
            style: Theme.of(context).textTheme.bodyMedium,
          ),
          Slider(
            value: value,
            min: min,
            max: max,
            divisions: divisions,
            label: text(value),
            onChanged: onChanged,
          ),
        ],
      ),
    );
  }

  Widget _switch(
    String label,
    bool value,
    ValueChanged<bool> onChanged, {
    String? help,
    bool enabled = true,
  }) {
    return SwitchListTile(
      contentPadding: EdgeInsets.zero,
      title: Text(label),
      subtitle: help == null ? null : Text(help),
      value: value,
      onChanged: enabled ? onChanged : null,
    );
  }

  Widget _heading(String text) => Padding(
    padding: const EdgeInsets.only(top: 16, bottom: 4),
    child: Text(text, style: Theme.of(context).textTheme.titleSmall),
  );

  @override
  Widget build(BuildContext context) {
    final o = _o;
    final storyStart =
        o.startMode == StartMode.story || o.startMode == StartMode.ask;
    return AlertDialog(
      title: const Text('Game options'),
      scrollable: true,
      content: SizedBox(
        width: 460,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            _heading('Start'),
            _choice('Start mode', o.startMode, const {
              StartMode.ask: 'Ask on the start screen',
              StartMode.story: 'Story Mode',
              StartMode.sandbox: 'Sandbox Mode (GTA V map)',
              StartMode.sandboxTestMap: 'Sandbox Mode (GTA VI map)',
            }, (v) => _set(o.copyWith(startMode: v))),
            _switch(
              'New game',
              o.newGame && storyStart,
              (v) => _set(o.copyWith(newGame: v)),
              help:
                  'Story Mode starts a new game instead of loading the last save',
              enabled: storyStart,
            ),
            _heading('Graphics'),
            if (isMobile || widget.mobile) ...[
              OutlinedButton.icon(
                key: const Key('low-end-phone-preset'),
                onPressed: () => _set(_o.lowEndPhone()),
                icon: const Icon(Icons.battery_saver),
                label: const Text('Apply Low-end phone preset'),
              ),
              const Text(
                'Low memory, no shadows, 50% resolution, 30 FPS and a smaller native data cache.',
              ),
            ],
            _choice(
              'Quality profile',
              o.graphics,
              const {
                GraphicsProfile.auto: 'Automatic',
                GraphicsProfile.low: 'Low memory',
                GraphicsProfile.full: 'Full',
              },
              (v) => _set(o.copyWith(graphics: v)),
              help:
                  'Low memory: smaller textures, no shadows, fewer threads (automatic on devices with 4 GB or less)',
            ),
            _switch(
              'Shadows in low memory',
              o.lowMemoryShadows && o.graphics != GraphicsProfile.full,
              (v) => _set(o.copyWith(lowMemoryShadows: v)),
              help: 'Keep shadows at the lowest level',
              enabled: o.graphics != GraphicsProfile.full,
            ),
            _slider(
              'Render scale',
              o.renderScale,
              0.5,
              1.0,
              10,
              (v) => '${(v * 100).round()} %',
              (v) => _set(o.copyWith(renderScale: v)),
            ),
            _choice('Frame rate cap', o.frameCap, const {
              FrameCap.fps60: '60 FPS',
              FrameCap.fps30: '30 FPS',
              FrameCap.uncapped: 'Uncapped',
            }, (v) => _set(o.copyWith(frameCap: v))),
            _switch(
              'Show FPS counter',
              o.showFps,
              (v) => _set(o.copyWith(showFps: v)),
              help: 'The = key also toggles it',
            ),
            _heading('Controls'),
            _choice(
              'Controller',
              o.controller,
              const {
                ControllerMode.native: 'Gamepad',
                ControllerMode.keyboard: 'Keyboard and mouse mapping',
                ControllerMode.off: 'Off',
              },
              (v) => _set(o.copyWith(controller: v)),
              help: 'Gamepad: analog sticks, controller prompts and vibration',
            ),
            _choice('Touch controls', o.touch, const {
              TouchControls.auto: 'Phones and tablets',
              TouchControls.on: 'Always on',
              TouchControls.off: 'Off',
            }, (v) => _set(o.copyWith(touch: v))),
            _slider(
              'Camera sensitivity',
              o.lookSensitivity,
              0.25,
              3.0,
              11,
              (v) => '${v.toStringAsFixed(2)}×',
              (v) => _set(o.copyWith(lookSensitivity: v)),
            ),
            _heading('Advanced'),
            if (isMobile || widget.mobile)
              _choice(
                'Native data cache',
                o.httpCacheMb,
                {
                  8: '8 MiB (Low-end phone)',
                  48: '48 MiB (default)',
                  if (o.httpCacheMb != 8 && o.httpCacheMb != 48)
                    o.httpCacheMb: '${o.httpCacheMb} MiB',
                },
                (v) => _set(o.copyWith(httpCacheMb: v)),
                help:
                    'Prefetched game data retained by the native runtime. Applies on the next start.',
              ),
            // Phones and tablets: 32-bit is the selected default (no "Automatic"); iPhone/iPad cannot run 64-bit at all.
            if (isMobile)
              _choice(
                'Engine build',
                o.effectiveEngineBuild == EngineBuild.mem64
                    ? EngineBuild.mem64
                    : EngineBuild.mem32,
                {
                  EngineBuild.mem32: '32-bit (recommended)',
                  EngineBuild.mem64: Platform.isIOS
                      ? '64-bit (not supported on iPhone/iPad)'
                      : '64-bit',
                },
                (v) => _set(o.copyWith(engineBuild: v)),
                disabled: Platform.isIOS ? const {EngineBuild.mem64} : const {},
                help:
                    '32-bit is converted once on first start, then cached, and runs steadier. 64-bit needs Chrome with 64-bit WebAssembly.',
              )
            else
              _choice(
                'Engine build',
                o.engineBuild,
                const {
                  EngineBuild.auto: 'Automatic',
                  EngineBuild.mem64: '64-bit',
                  EngineBuild.mem32: '32-bit',
                },
                (v) => _set(o.copyWith(engineBuild: v)),
                help:
                    'Automatic: 64-bit in Chrome and Edge, 32-bit in Safari. 32-bit is converted once on first start, '
                    'then cached; it ran steadier in testing.',
              ),
            _switch(
              'Skip the device check',
              o.skipDeviceCheck,
              (v) => _set(o.copyWith(skipDeviceCheck: v)),
              help:
                  'Start even if the device seems to lack something the game needs',
            ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => _set(GameOptions.platformDefaults),
          child: const Text('Reset'),
        ),
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        FilledButton(
          onPressed: () => Navigator.of(context).pop(_o),
          child: const Text('Save'),
        ),
      ],
    );
  }
}

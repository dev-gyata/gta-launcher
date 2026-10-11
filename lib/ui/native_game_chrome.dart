import 'package:flutter/material.dart';

/// Launcher chrome disappears only when the runtime confirms gameplay readiness.
class NativeGameChrome extends StatelessWidget {
  const NativeGameChrome({
    super.key,
    required this.ready,
    required this.label,
    required this.onOptions,
    required this.onExit,
    required this.child,
    this.stopping = false,
    this.audioError = '',
  });

  final bool ready;
  final String label;
  final VoidCallback onOptions;
  final VoidCallback onExit;
  final Widget child;
  final bool stopping;
  final String audioError;

  @override
  Widget build(BuildContext context) => Stack(
    fit: StackFit.expand,
    children: [
      child,
      if (!ready)
        Positioned(
          top: 0,
          left: 0,
          right: 0,
          child: SafeArea(
            bottom: false,
            child: Material(
              key: const Key('native-startup-bar'),
              color: Theme.of(context).colorScheme.surfaceContainer,
              child: SizedBox(
                height: 40,
                child: Row(
                  children: [
                    TextButton.icon(
                      onPressed: stopping ? null : onExit,
                      icon: const Icon(Icons.arrow_back),
                      label: const Text('Launcher'),
                    ),
                    const Badge(label: Text('Experimental')),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        label,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                    IconButton(
                      tooltip: 'Launcher options',
                      onPressed: stopping ? null : onOptions,
                      icon: const Icon(Icons.more_horiz),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
      if (ready)
        Positioned(
          bottom: 0,
          left: 0,
          right: 0,
          child: SafeArea(
            top: false,
            minimum: const EdgeInsets.all(8),
            child: Align(
              alignment: Alignment.bottomCenter,
              child: Material(
                color: Colors.black54,
                borderRadius: BorderRadius.circular(24),
                child: IconButton(
                  key: const Key('native-launcher-options'),
                  tooltip: 'Launcher options',
                  onPressed: stopping ? null : onOptions,
                  color: Colors.white,
                  icon: const Icon(Icons.more_horiz),
                ),
              ),
            ),
          ),
        ),
      if (ready && audioError.isNotEmpty)
        Positioned(
          top: 0,
          left: 64,
          right: 64,
          child: SafeArea(
            bottom: false,
            child: Material(
              color: Colors.black87,
              child: InkWell(
                onTap: onOptions,
                child: Padding(
                  padding: const EdgeInsets.all(8),
                  child: Text(
                    'Sound: $audioError',
                    style: const TextStyle(color: Colors.white),
                  ),
                ),
              ),
            ),
          ),
        ),
    ],
  );
}

class NativeLauncherOptionsDialog extends StatelessWidget {
  const NativeLauncherOptionsDialog({
    super.key,
    required this.diagnostics,
    required this.onExit,
  });
  final String diagnostics;
  final VoidCallback onExit;

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: const Row(
      children: [
        Text('Launcher options'),
        SizedBox(width: 8),
        Badge(label: Text('Experimental')),
      ],
    ),
    scrollable: true,
    content: SelectableText(diagnostics),
    actions: [
      TextButton(onPressed: onExit, child: const Text('Exit to launcher')),
      FilledButton(
        onPressed: () => Navigator.of(context).pop(),
        child: const Text('Resume'),
      ),
    ],
  );
}

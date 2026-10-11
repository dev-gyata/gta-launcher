import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';

/// Platform drawing surface; the runtime receives its native handle separately.
class NativeGameSurface extends StatefulWidget {
  const NativeGameSurface({super.key, required this.onViewCreated});

  final ValueChanged<int> onViewCreated;

  @override
  State<NativeGameSurface> createState() => _NativeGameSurfaceState();
}

class _NativeGameSurfaceState extends State<NativeGameSurface> {
  bool _created = false;

  @override
  Widget build(BuildContext context) {
    final mobile =
        defaultTargetPlatform == TargetPlatform.android ||
        defaultTargetPlatform == TargetPlatform.iOS;
    // Orientation changes are asynchronous. Creating a surface in portrait
    // would permanently force the engine to the wrong aspect ratio.
    if (!_created &&
        mobile &&
        MediaQuery.orientationOf(context) != Orientation.landscape) {
      return const SizedBox.expand();
    }
    _created = true;
    // Once supplied, preserve the platform view through lifecycle rotations.
    return switch (defaultTargetPlatform) {
      TargetPlatform.android => const AndroidView(
        viewType: 'playgta5/native_game_view',
      ),
      TargetPlatform.iOS => UiKitView(
        viewType: 'playgta5/native_game_view',
        onPlatformViewCreated: widget.onViewCreated,
      ),
      TargetPlatform.macOS => AppKitView(
        viewType: 'playgta5/native_game_view',
        onPlatformViewCreated: widget.onViewCreated,
      ),
      _ => const SizedBox.expand(),
    };
  }
}

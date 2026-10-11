import Cocoa
import FlutterMacOS
import QuartzCore

class MainFlutterWindow: NSWindow {
  override func awakeFromNib() {
    let flutterViewController = FlutterViewController()
    let windowFrame = self.frame
    self.contentViewController = flutterViewController
    self.setFrame(windowFrame, display: true)

    RegisterGeneratedPlugins(registry: flutterViewController)
    NativeGameControls.register(with: flutterViewController.registrar(forPlugin: "NativeGameControls"))
    NativeGameViewFactory.register(with: flutterViewController.registrar(forPlugin: "NativeGameView"))

    super.awakeFromNib()
  }
}

/// The surface the native game runtime draws on (lib/ui/native_game_page.dart): a view backed by a CAMetalLayer,
/// whose address goes to the runtime (pg_attach_surface). Keyboard and pointer positions come from Flutter; this
/// side adds what Flutter has no API for: holding the pointer (hidden, not moving) and its raw movement.
class NativeGameViewFactory: NSObject, FlutterPlatformViewFactory {
  private let channel: FlutterMethodChannel
  private weak var view: MetalGameView?
  private var locked = false
  private var monitor: Any?

  static func register(with registrar: FlutterPluginRegistrar) {
    let channel = FlutterMethodChannel(name: "playgta5/native_game_view", binaryMessenger: registrar.messenger)
    let factory = NativeGameViewFactory(channel: channel)
    registrar.register(factory, withId: "playgta5/native_game_view")
    channel.setMethodCallHandler(factory.handle)
  }

  init(channel: FlutterMethodChannel) {
    self.channel = channel
  }

  func create(withViewIdentifier viewId: Int64, arguments args: Any?) -> NSView {
    let view = MetalGameView()
    view.onResize = { [weak self] width, height in
      self?.channel.invokeMethod("resized", arguments: ["width": width, "height": height])
    }
    self.view = view
    return view
  }

  private func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    switch call.method {
    case "surface":
      // The layer lives as long as the view; Dart detaches (stops the game) before it disposes the view.
      guard let view = view, let layer = view.layer else { return result(nil) }
      let size = view.pixelSize
      result([
        "layer": Int(bitPattern: Unmanaged.passUnretained(layer).toOpaque()),
        "width": size.0, "height": size.1,
      ])
    case "setPointerLocked":
      setPointerLocked(call.arguments as? Bool ?? false)
      result(nil)
    default:
      result(FlutterMethodNotImplemented)
    }
  }

  /// Like the browser's pointer lock: the cursor is hidden and stays where it is, movement arrives as deltas.
  private func setPointerLocked(_ value: Bool) {
    if value == locked { return }
    locked = value
    if value {
      CGAssociateMouseAndMouseCursorPosition(0)
      NSCursor.hide()
      monitor = NSEvent.addLocalMonitorForEvents(matching: [
        .mouseMoved, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged,
      ]) { [weak self] event in
        self?.channel.invokeMethod("motion", arguments: ["dx": event.deltaX, "dy": event.deltaY])
        return event
      }
    } else {
      CGAssociateMouseAndMouseCursorPosition(1)
      NSCursor.unhide()
      if let monitor = monitor { NSEvent.removeMonitor(monitor) }
      monitor = nil
    }
  }
}

class MetalGameView: NSView {
  var onResize: ((Int, Int) -> Void)?

  override init(frame: NSRect) {
    super.init(frame: frame)
    wantsLayer = true
  }

  required init?(coder: NSCoder) {
    fatalError("init(coder:) is not used")
  }

  override func makeBackingLayer() -> CALayer {
    let layer = CAMetalLayer()
    layer.isOpaque = true
    layer.backgroundColor = NSColor.black.cgColor
    return layer
  }

  /// Size in pixels (the back buffer), not points.
  var pixelSize: (Int, Int) {
    let size = convertToBacking(bounds.size)
    return (max(1, Int(size.width)), max(1, Int(size.height)))
  }

  override func setFrameSize(_ newSize: NSSize) {
    super.setFrameSize(newSize)
    let size = pixelSize
    onResize?(size.0, size.1)
  }

  override func viewDidChangeBackingProperties() {
    super.viewDidChangeBackingProperties()
    let size = pixelSize
    onResize?(size.0, size.1)
  }
}

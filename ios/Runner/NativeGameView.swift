import Flutter
import Metal
import QuartzCore
import UIKit

/// Flutter embeds this view; pg_attach_surface receives its CAMetalLayer address.
final class NativeGameViewFactory: NSObject, FlutterPlatformViewFactory {
  private let channel: FlutterMethodChannel
  private weak var platformView: NativeGamePlatformView?

  static func register(with registrar: FlutterPluginRegistrar) {
    let channel = FlutterMethodChannel(name: "playgta5/native_game_view", binaryMessenger: registrar.messenger())
    let factory = NativeGameViewFactory(channel: channel)
    registrar.register(factory, withId: "playgta5/native_game_view")
    channel.setMethodCallHandler(factory.handle)
  }

  init(channel: FlutterMethodChannel) {
    self.channel = channel
    super.init()
  }

  func create(withFrame frame: CGRect, viewIdentifier viewId: Int64, arguments args: Any?) -> FlutterPlatformView {
    let platformView = NativeGamePlatformView(frame: frame, channel: channel)
    self.platformView = platformView
    return platformView
  }

  private func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    switch call.method {
    case "surface": result(platformView?.surfaceDescriptor())
    case "setPointerLocked": result(nil) // UIKit has no desktop pointer lock.
    default: result(FlutterMethodNotImplemented)
    }
  }
}

final class NativeGamePlatformView: NSObject, FlutterPlatformView {
  private let metalView: MetalGameView
  private let channel: FlutterMethodChannel
  private var observers: [NSObjectProtocol] = []
  private var active = UIApplication.shared.applicationState != .background
  private var supplied = false
  private var attached = false
  private var detaching = false
  private var failedDetach = false

  init(frame: CGRect, channel: FlutterMethodChannel) {
    metalView = MetalGameView(frame: frame)
    self.channel = channel
    super.init()
    metalView.onResize = { [weak self] width, height in
      guard let self = self, self.attached, !self.detaching else { return }
      self.channel.invokeMethod("resized", arguments: ["width": width, "height": height])
    }
    metalView.onWindowChanged = { [weak self] in self?.updateAvailability() }
    observe(UIApplication.willResignActiveNotification) { [weak self] in
      self?.active = false
      self?.updateAvailability()
    }
    observe(UIApplication.didBecomeActiveNotification) { [weak self] in
      self?.active = true
      self?.updateAvailability()
    }
    // Scene notifications cover applications using UIKit's scene lifecycle.
    for name in [UIScene.willDeactivateNotification, UIScene.didActivateNotification] {
      observers.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] notification in
        guard let self = self, let scene = notification.object as? UIWindowScene,
              scene === self.metalView.window?.windowScene else { return }
        self.active = name == UIScene.didActivateNotification
        self.updateAvailability()
      })
    }
  }

  func view() -> UIView { metalView }

  /// Initial creation is queried by Dart; later restoration arrives as a callback.
  func surfaceDescriptor() -> [String: Int]? {
    guard !detaching, !failedDetach, metalView.metalLayer.device != nil else { return nil }
    supplied = true
    // Creation may race an interruption. Foreground then supplies the first
    // surface through updateAvailability instead of leaving Dart permanently stuck.
    guard active else { return ["pending": 1] }
    attached = true
    metalView.updateDrawableSize()
    let size = metalView.pixelSize
    return ["layer": layerAddress, "width": size.0, "height": size.1]
  }

  private var layerAddress: Int {
    Int(bitPattern: Unmanaged.passUnretained(metalView.metalLayer).toOpaque())
  }

  private func observe(_ name: Notification.Name, action: @escaping () -> Void) {
    observers.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { _ in action() })
  }

  private func updateAvailability() {
    let available = active && metalView.window != nil
    if !available {
      loseSurface()
    } else if supplied && !attached && !detaching && !failedDetach {
      metalView.updateDrawableSize()
      attached = true
      let size = metalView.pixelSize
      channel.invokeMethod("surface", arguments: ["handle": layerAddress, "width": size.0, "height": size.1])
    }
  }

  private func loseSurface() {
    guard attached else { return }
    attached = false
    detaching = true
    // This closure keeps the UIView and its layer alive until Dart's asynchronous
    // pg_detach_surface finishes waiting for the GPU. Foreground may arrive first.
    channel.invokeMethod("surfaceLost", arguments: nil) { [self] reply in
      detaching = false
      if reply is FlutterError || (reply as AnyObject?) === FlutterMethodNotImplemented {
        failedDetach = true
        // Missing acknowledgement must never release a layer still used by the GPU.
        _ = Unmanaged.passRetained(metalView.metalLayer)
        NSLog("Native game surface detach was not acknowledged; retaining its Metal layer")
        return
      }
      updateAvailability()
    }
  }

  deinit {
    for observer in observers { NotificationCenter.default.removeObserver(observer) }
    // Flutter may dispose its platform object before removing the UIView.
    // Retain the layer independently when there was no window-removal callback.
    if attached {
      let retainedLayer = Unmanaged.passRetained(metalView.metalLayer)
      channel.invokeMethod("surfaceLost", arguments: nil) { reply in
        if !(reply is FlutterError) && (reply as AnyObject?) !== FlutterMethodNotImplemented {
          retainedLayer.release()
        }
      }
    }
  }
}

final class MetalGameView: UIView {
  override class var layerClass: AnyClass { CAMetalLayer.self }
  var metalLayer: CAMetalLayer { layer as! CAMetalLayer }
  var onResize: ((Int, Int) -> Void)?
  var onWindowChanged: (() -> Void)?
  private var lastSize = CGSize.zero

  override init(frame: CGRect) {
    super.init(frame: frame)
    isOpaque = true
    backgroundColor = .black
    isUserInteractionEnabled = false // Flutter handles keys, mouse and touch.
    metalLayer.device = MTLCreateSystemDefaultDevice()
    metalLayer.pixelFormat = .bgra8Unorm
    metalLayer.framebufferOnly = true
    metalLayer.isOpaque = true
    updateDrawableSize()
  }

  required init?(coder: NSCoder) { fatalError("init(coder:) is not used") }

  var pixelSize: (Int, Int) {
    let scale = contentScaleFactor
    return (max(1, Int((bounds.width * scale).rounded())), max(1, Int((bounds.height * scale).rounded())))
  }

  override func layoutSubviews() {
    super.layoutSubviews()
    updateDrawableSize()
  }

  override func didMoveToWindow() {
    super.didMoveToWindow()
    updateDrawableSize()
    onWindowChanged?()
  }

  func updateDrawableSize() {
    let scale = window?.screen.scale ?? traitCollection.displayScale
    contentScaleFactor = scale > 0 ? scale : UIScreen.main.scale
    metalLayer.contentsScale = contentScaleFactor
    let size = pixelSize
    let drawable = CGSize(width: size.0, height: size.1)
    guard drawable != lastSize else { return }
    lastSize = drawable
    metalLayer.drawableSize = drawable
    onResize?(size.0, size.1)
  }
}

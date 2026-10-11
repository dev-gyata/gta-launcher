import Flutter
import UIKit
import XCTest
@testable import Runner

class RunnerTests: XCTestCase {

  func testAudioDeactivationRecoversAfterWorkerPauseCompletes() {
    let tasks = DeactivationTasks()
    let deactivator = NativeAudioSessionDeactivator(schedule: tasks.schedule)
    var attempts = 0, errors = 0, needed = true
    deactivator.deactivate(isNeeded: { needed }, attempt: {
      attempts += 1
      if attempts < 4 { throw NSError(domain: "test.audio", code: 1) }
      needed = false
    }, onFailure: { _ in errors += 1 })
    tasks.drain()
    XCTAssertEqual(attempts, 4)
    XCTAssertEqual(errors, 0)
    XCTAssertFalse(needed)
  }

  func testAudioReactivationCancelsQueuedDeactivation() {
    let tasks = DeactivationTasks()
    let deactivator = NativeAudioSessionDeactivator(schedule: tasks.schedule)
    var attempts = 0, errors = 0
    deactivator.deactivate(isNeeded: { true }, attempt: {
      attempts += 1
      throw NSError(domain: "test.audio", code: 1)
    }, onFailure: { _ in errors += 1 })
    deactivator.cancel()
    tasks.drain()
    XCTAssertEqual(attempts, 1)
    XCTAssertEqual(errors, 0)
  }

  func testPersistentAudioDeactivationFailureReportsOnceAndStopsRetrying() {
    let tasks = DeactivationTasks()
    let deactivator = NativeAudioSessionDeactivator(schedule: tasks.schedule)
    var attempts = 0, errors = 0
    deactivator.deactivate(isNeeded: { true }, attempt: {
      attempts += 1
      throw NSError(domain: "test.audio", code: 1)
    }, onFailure: { _ in errors += 1 })
    tasks.drain()
    XCTAssertEqual(attempts, 8)
    XCTAssertEqual(errors, 1)
  }

  func testAudioSessionStateChangePreventsQueuedRetry() {
    let tasks = DeactivationTasks()
    let deactivator = NativeAudioSessionDeactivator(schedule: tasks.schedule)
    var attempts = 0, errors = 0, needed = true
    deactivator.deactivate(isNeeded: { needed }, attempt: {
      attempts += 1
      throw NSError(domain: "test.audio", code: 1)
    }, onFailure: { _ in errors += 1 })
    needed = false
    tasks.drain()
    XCTAssertEqual(attempts, 1)
    XCTAssertEqual(errors, 0)
  }

  func testQueuedAudioRetryDoesNotRetainRemovedEngine() {
    let tasks = DeactivationTasks()
    var deactivator: NativeAudioSessionDeactivator? = NativeAudioSessionDeactivator(schedule: tasks.schedule)
    weak var retained = deactivator
    var attempts = 0, errors = 0
    deactivator!.deactivate(isNeeded: { true }, attempt: {
      attempts += 1
      throw NSError(domain: "test.audio", code: 1)
    }, onFailure: { _ in errors += 1 })
    deactivator = nil
    tasks.drain()
    XCTAssertNil(retained)
    XCTAssertEqual(attempts, 1)
    XCTAssertEqual(errors, 0)
  }

  func testSyntheticSimulatorPadDoesNotHideTouchControls() {
    XCTAssertFalse(NativeGameControls.shouldCaptureController(vendor: "Gamepad", category: "MFi", simulator: true))
    XCTAssertTrue(NativeGameControls.shouldCaptureController(vendor: "Gamepad", category: "MFi", simulator: false))
    XCTAssertTrue(NativeGameControls.shouldCaptureController(vendor: "Xbox Wireless Controller", category: "Xbox", simulator: true))
  }

  func testDrawableUpdatesToPhysicalPixelsAfterRotation() {
    let view = MetalGameView(frame: CGRect(x: 0, y: 0, width: 100, height: 50))
    view.layoutIfNeeded()
    XCTAssertNotNil(view.metalLayer.device)
    let scale = view.contentScaleFactor
    XCTAssertEqual(view.pixelSize.0, Int((100 * scale).rounded()))
    XCTAssertEqual(view.pixelSize.1, Int((50 * scale).rounded()))
    view.frame = CGRect(x: 0, y: 0, width: 50, height: 100)
    view.setNeedsLayout()
    view.layoutIfNeeded()
    XCTAssertEqual(view.pixelSize.0, Int((50 * scale).rounded()))
    XCTAssertEqual(view.pixelSize.1, Int((100 * scale).rounded()))
    XCTAssertEqual(view.metalLayer.drawableSize.width, CGFloat(view.pixelSize.0))
    XCTAssertEqual(view.metalLayer.drawableSize.height, CGFloat(view.pixelSize.1))
  }

  func testInitialInactiveSurfaceWaitsForForegroundInsteadOfFailing() {
    let messenger = SurfaceMessenger()
    let channel = FlutterMethodChannel(name: "test/surface", binaryMessenger: messenger)
    let platform = NativeGamePlatformView(frame: CGRect(x: 0, y: 0, width: 100, height: 50), channel: channel)
    let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 100, height: 50))
    window.addSubview(platform.view())
    NotificationCenter.default.post(name: UIApplication.willResignActiveNotification, object: nil)
    XCTAssertEqual(platform.surfaceDescriptor(), ["pending": 1])
    XCTAssertFalse(messenger.calls.contains { $0.method == "surface" })
    NotificationCenter.default.post(name: UIApplication.didBecomeActiveNotification, object: nil)
    XCTAssertEqual(messenger.calls.last?.method, "surface")
    let restored = messenger.calls.last?.arguments as? [String: Any]
    XCTAssertGreaterThan(restored?["handle"] as? Int ?? 0, 0)
    platform.view().removeFromSuperview()
    messenger.acknowledgeLoss()
  }

  func testForegroundWaitsForSurfaceLostAcknowledgement() {
    let messenger = SurfaceMessenger()
    let channel = FlutterMethodChannel(name: "test/surface", binaryMessenger: messenger)
    let platform = NativeGamePlatformView(frame: CGRect(x: 0, y: 0, width: 100, height: 50), channel: channel)
    let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 100, height: 50))
    window.addSubview(platform.view())
    let original = platform.surfaceDescriptor()
    XCTAssertNotNil(original)
    NotificationCenter.default.post(name: UIApplication.willResignActiveNotification, object: nil)
    XCTAssertEqual(messenger.calls.last?.method, "surfaceLost")
    NotificationCenter.default.post(name: UIApplication.didBecomeActiveNotification, object: nil)
    XCTAssertNil(platform.surfaceDescriptor())
    XCTAssertFalse(messenger.calls.contains { $0.method == "surface" })
    messenger.acknowledgeLoss()
    XCTAssertEqual(messenger.calls.last?.method, "surface")
    let restored = messenger.calls.last?.arguments as? [String: Any]
    XCTAssertEqual(restored?["handle"] as? Int, original?["layer"])
    platform.view().removeFromSuperview()
    messenger.acknowledgeLoss()
  }

  func testRemovedViewIsRetainedUntilDetachAcknowledgement() {
    let messenger = SurfaceMessenger()
    let channel = FlutterMethodChannel(name: "test/surface", binaryMessenger: messenger)
    var platform: NativeGamePlatformView? = NativeGamePlatformView(frame: .zero, channel: channel)
    weak var retained = platform
    let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 100, height: 50))
    window.addSubview(platform!.view())
    XCTAssertNotNil(platform!.surfaceDescriptor())
    platform!.view().removeFromSuperview()
    platform = nil
    XCTAssertNotNil(retained)
    messenger.acknowledgeLoss()
    XCTAssertNil(retained)
  }

}

private final class DeactivationTasks {
  private var tasks: [() -> Void] = []
  func schedule(_ task: @escaping () -> Void) { tasks.append(task) }
  func drain() {
    var count = 0
    while !tasks.isEmpty && count < 50 {
      count += 1
      tasks.removeFirst()()
    }
    XCTAssertTrue(tasks.isEmpty, "deactivation retries must be bounded")
  }
}

private final class SurfaceMessenger: NSObject, FlutterBinaryMessenger {
  private let codec = FlutterStandardMethodCodec.sharedInstance()
  var calls: [FlutterMethodCall] = []
  private var lossReply: FlutterBinaryReply?

  func send(onChannel channel: String, message: Data?) {
    send(onChannel: channel, message: message, binaryReply: nil)
  }

  func send(onChannel channel: String, message: Data?, binaryReply callback: FlutterBinaryReply?) {
    guard let message = message else { return }
    let call = codec.decodeMethodCall(message)
    calls.append(call)
    if call.method == "surfaceLost" {
      lossReply = callback
    } else {
      callback?(codec.encodeSuccessEnvelope(nil))
    }
  }

  func acknowledgeLoss() {
    let reply = lossReply
    lossReply = nil
    reply?(codec.encodeSuccessEnvelope(nil))
  }

  func setMessageHandlerOnChannel(_ channel: String, binaryMessageHandler handler: FlutterBinaryMessageHandler?) -> FlutterBinaryMessengerConnection { 1 }
  func cleanUpConnection(_ connection: FlutterBinaryMessengerConnection) {}
}

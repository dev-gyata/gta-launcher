import AVFAudio
import CoreHaptics
import Flutter
import GameController
import UIKit

/// Owns one gamepad and the game's audio session while the native game page is open.
final class NativeGameControls: NSObject, FlutterPlugin {
  private let channel: FlutterMethodChannel
  private let session = AVAudioSession.sharedInstance()
  private var enabled = false
  private var controller: GCController?
  private var controllerID = ""
  private var observers: [NSObjectProtocol] = []
  private var gestures: [(GCControllerButtonInput, GCControllerElement.SystemGestureState)] = []
  private var hapticEngines: [CHHapticEngine] = []
  private var hapticPlayers: [CHHapticPatternPlayer] = []
  private var appActive = false
  private var sceneActive = false
  private var wantsAudio = false
  private var sessionActive = false
  private var interrupted = false
  private var resumeBlocked = false
  private let audioDeactivator = NativeAudioSessionDeactivator()

  static func register(with registrar: FlutterPluginRegistrar) {
    let controls = NativeGameControls(channel: FlutterMethodChannel(
      name: "playgta5/native_game_controls", binaryMessenger: registrar.messenger()))
    // The registrar owns the plugin; the handler does not form a channel/self cycle.
    registrar.publish(controls)
    controls.channel.setMethodCallHandler { [weak controls] call, result in
      guard let controls = controls else { result(FlutterMethodNotImplemented); return }
      if Thread.isMainThread { controls.handle(call, result: result) }
      else { DispatchQueue.main.async { controls.handle(call, result: result) } }
    }
  }

  init(channel: FlutterMethodChannel) { self.channel = channel }

  func detachFromEngine(for registrar: FlutterPluginRegistrar) {
    stop()
    audioDeactivator.cancel()
    channel.setMethodCallHandler(nil)
    // There is no Dart receiver left to acknowledge focus loss during engine teardown.
    if sessionActive {
      try? session.setActive(false, options: .notifyOthersOnDeactivation)
      sessionActive = false
    }
  }

  func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    switch call.method {
    case "start": start(); result(nil)
    case "stop": stop(); result(nil)
    case "audioActive":
      wantsAudio = enabled && (call.arguments as? Bool ?? false)
      // A new explicit playback request may resume after an interruption without shouldResume.
      if wantsAudio && !interrupted { resumeBlocked = false }
      result(updateAudioFocus())
    case "rumble":
      let args = call.arguments as? [String: Any] ?? [:]
      rumble(strong: (args["strong"] as? NSNumber)?.floatValue ?? 0,
             weak: (args["weak"] as? NSNumber)?.floatValue ?? 0)
      result(nil)
    default: result(FlutterMethodNotImplemented)
    }
  }

  private var inputFocused: Bool { enabled && appActive && sceneActive && !interrupted }

  private func observe(_ name: Notification.Name, _ callback: @escaping (NativeGameControls, Notification) -> Void) {
    observers.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) {
      [weak self] note in
      guard let self = self, self.enabled else { return }
      callback(self, note)
    })
  }

  private func start() {
    guard !enabled else { emit(); return }
    enabled = true
    appActive = UIApplication.shared.applicationState == .active
    sceneActive = UIApplication.shared.connectedScenes.isEmpty ||
      UIApplication.shared.connectedScenes.contains { $0.activationState == .foregroundActive }
    observe(.GCControllerDidConnect) { controls, _ in controls.selectController() }
    observe(UIApplication.didReceiveMemoryWarningNotification) { controls, _ in
      // Dart requests worker-owned cache cleanup; live engine resources remain owned by the engine.
      controls.channel.invokeMethod("memoryPressure", arguments: nil)
    }
    observe(.GCControllerDidDisconnect) { controls, note in
      guard let removed = note.object as? GCController, removed === controls.controller else { return }
      controls.releaseController()
      controls.emit()
      controls.selectController()
    }
    observe(UIApplication.didBecomeActiveNotification) { controls, _ in
      controls.appActive = true
      controls.sceneActive = UIApplication.shared.connectedScenes.isEmpty ||
        UIApplication.shared.connectedScenes.contains { $0.activationState == .foregroundActive }
      controls.activityChanged()
    }
    for name in [UIApplication.willResignActiveNotification, UIApplication.didEnterBackgroundNotification] {
      observe(name) { controls, _ in controls.appActive = false; controls.activityChanged() }
    }
    observe(UIScene.didActivateNotification) { controls, _ in
      controls.sceneActive = true
      controls.activityChanged()
    }
    for name in [UIScene.willDeactivateNotification, UIScene.didEnterBackgroundNotification,
                 UIScene.didDisconnectNotification] {
      observe(name) { controls, _ in controls.sceneActive = false; controls.activityChanged() }
    }
    observe(AVAudioSession.interruptionNotification) { controls, note in controls.interruption(note) }
    observe(AVAudioSession.routeChangeNotification) { controls, _ in
      // The runtime queries the actual output format again; preferences are never requirements.
      controls.channel.invokeMethod("audioDeviceChanged", arguments: nil)
    }
    observe(AVAudioSession.mediaServicesWereLostNotification) { controls, _ in
      controls.sessionActive = false
      controls.interrupted = true
      controls.activityChanged()
    }
    observe(AVAudioSession.mediaServicesWereResetNotification) { controls, _ in
      controls.sessionActive = false
      controls.interrupted = false
      controls.stopHaptics()
      controls.hapticEngines.forEach { $0.stop(completionHandler: nil) }
      controls.hapticEngines.removeAll()
      controls.createHapticEngines()
      _ = controls.updateAudioFocus()
      controls.channel.invokeMethod("audioDeviceChanged", arguments: nil)
      controls.emit(neutral: true)
    }
    selectController()
  }

  private func activityChanged() {
    if !inputFocused { stopHaptics() }
    // Always clear held inputs across a lifecycle transition. The next pad event provides fresh state.
    emit(neutral: true)
    _ = updateAudioFocus()
  }

  private func interruption(_ note: Notification) {
    guard let raw = (note.userInfo?[AVAudioSessionInterruptionTypeKey] as? NSNumber)?.uintValue,
          let type = AVAudioSession.InterruptionType(rawValue: raw) else { return }
    switch type {
    case .began:
      interrupted = true
      sessionActive = false // iOS has already deactivated the session.
      activityChanged()
    case .ended:
      interrupted = false
      let rawOptions = (note.userInfo?[AVAudioSessionInterruptionOptionKey] as? NSNumber)?.uintValue ?? 0
      resumeBlocked = !AVAudioSession.InterruptionOptions(rawValue: rawOptions).contains(.shouldResume)
      activityChanged()
    @unknown default: break
    }
  }

  @discardableResult
  private func updateAudioFocus() -> Bool {
    audioDeactivator.cancel()
    let shouldActivate = inputFocused && wantsAudio && !resumeBlocked
    if shouldActivate && !sessionActive {
      do {
        try session.setCategory(.playback, mode: .default)
        // These are preferences: Bluetooth/HDMI/other routes can negotiate a different format.
        try? session.setPreferredSampleRate(48_000)
        try session.setActive(true)
        sessionActive = true
        channel.invokeMethod("audioError", arguments: ["message": ""])
        if session.maximumOutputNumberOfChannels >= 2 { try? session.setPreferredOutputNumberOfChannels(2) }
      } catch {
        sessionActive = false
        NSLog("Native game audio session activation failed: %@", error.localizedDescription)
        channel.invokeMethod("audioError", arguments: ["message": error.localizedDescription])
      }
    }
    let focused = shouldActivate && sessionActive
    // Dart requests suspension synchronously, but CPAL pauses on its worker later.
    // Retry deactivation briefly if the worker has not yet stopped its AudioUnit.
    channel.invokeMethod("audioFocus", arguments: ["focused": focused], result: { [weak self] _ in
      DispatchQueue.main.async {
        guard let self = self, self.sessionActive,
              !(self.inputFocused && self.wantsAudio && !self.resumeBlocked) else { return }
        self.audioDeactivator.deactivate(isNeeded: { [weak self] in
          guard let self = self else { return false }
          return self.sessionActive && !(self.inputFocused && self.wantsAudio && !self.resumeBlocked)
        }, attempt: { [weak self] in
          guard let self = self else { return }
          do { try self.session.setActive(false, options: .notifyOthersOnDeactivation) }
          catch let error as NSError where error.domain == NSOSStatusErrorDomain &&
              error.code == AVAudioSession.ErrorCode.isBusy.rawValue {
            // iOS 8–25 deactivates even when reporting running IO as isBusy.
            // Mark inactive so the next foreground request really reactivates.
          }
          self.sessionActive = false
          self.channel.invokeMethod("audioError", arguments: ["message": ""])
        }, onFailure: { [weak self] error in
          NSLog("Native game audio session deactivation failed: %@", error.localizedDescription)
          self?.channel.invokeMethod("audioError", arguments: ["message": error.localizedDescription])
        })
      }
    })
    return focused
  }

  private func stop() {
    guard enabled else { return }
    enabled = false
    wantsAudio = false
    observers.forEach { NotificationCenter.default.removeObserver($0) }
    observers.removeAll()
    releaseController()
    emit(neutral: true)
    _ = updateAudioFocus()
    interrupted = false
    resumeBlocked = false
  }

  private func selectController() {
    guard enabled, controller == nil else { return }
    #if targetEnvironment(simulator)
    let simulator = true
    #else
    let simulator = false
    #endif
    guard let selected = GCController.controllers().first(where: {
      $0.extendedGamepad != nil && Self.shouldCaptureController(vendor: $0.vendorName,
        category: $0.productCategory, simulator: simulator)
    }) else {
      emit(); return
    }
    controller = selected
    NSLog("Native controller: %@, category=%@, class=%@, snapshot=%@, attached=%@",
          selected.vendorName ?? "", selected.productCategory, NSStringFromClass(type(of: selected)),
          String(selected.isSnapshot), String(selected.isAttachedToDevice))
    controllerID = UUID().uuidString
    selected.handlerQueue = .main
    if let pad = selected.extendedGamepad {
      for button in [pad.buttonMenu, pad.buttonOptions].compactMap({ $0 }) {
        gestures.append((button, button.preferredSystemGestureState))
        button.preferredSystemGestureState = .disabled
      }
      pad.valueChangedHandler = { [weak self, weak selected] _, _ in
        guard let self = self, self.enabled, self.controller === selected else { return }
        self.emit()
      }
    }
    createHapticEngines()
    emit(neutral: true)
  }

  static func shouldCaptureController(vendor: String?, category: String, simulator: Bool) -> Bool {
    // CoreSimulator advertises this generic pad even with no host controller.
    // It must not claim touch ownership. Generic MFi pads on real devices remain supported.
    !(simulator && vendor == "Gamepad" && category == "MFi")
  }

  private func createHapticEngines() {
    guard let haptics = controller?.haptics else { return }
    let localities: [GCHapticsLocality]
    if haptics.supportedLocalities.contains(.leftHandle) && haptics.supportedLocalities.contains(.rightHandle) {
      localities = [.leftHandle, .rightHandle]
    } else if haptics.supportedLocalities.contains(.default) {
      localities = [.default]
    } else { localities = [] }
    hapticEngines = localities.compactMap { haptics.createEngine(withLocality: $0) }
  }

  private func releaseController() {
    controller?.extendedGamepad?.valueChangedHandler = nil
    for (button, state) in gestures { button.preferredSystemGestureState = state }
    gestures.removeAll()
    stopHaptics()
    hapticEngines.forEach { $0.stop(completionHandler: nil) }
    hapticEngines.removeAll()
    controller = nil
    controllerID = ""
  }

  private func emit(neutral: Bool = false) {
    var axes: [Float] = [0, 0, 0, 0]
    var triggers: [Float] = [0, 0]
    var buttons = 0
    if !neutral, inputFocused, let pad = controller?.extendedGamepad {
      axes = [pad.leftThumbstick.xAxis.value, -pad.leftThumbstick.yAxis.value,
              pad.rightThumbstick.xAxis.value, -pad.rightThumbstick.yAxis.value]
      triggers = [pad.leftTrigger.value, pad.rightTrigger.value]
      let inputs: [GCControllerButtonInput?] = [pad.buttonA, pad.buttonB, pad.buttonX, pad.buttonY,
        pad.leftShoulder, pad.rightShoulder, pad.leftTrigger, pad.rightTrigger, pad.buttonOptions,
        pad.buttonMenu, pad.leftThumbstickButton, pad.rightThumbstickButton,
        pad.dpad.up, pad.dpad.down, pad.dpad.left, pad.dpad.right]
      for (index, input) in inputs.enumerated() where input?.isPressed == true { buttons |= 1 << index }
    }
    channel.invokeMethod("controller", arguments: ["connected": controller != nil,
      "id": controllerID, "name": controller?.vendorName ?? "", "axes": axes, "triggers": triggers, "buttons": buttons])
  }

  private func stopHaptics() {
    hapticPlayers.forEach { try? $0.stop(atTime: CHHapticTimeImmediate) }
    hapticPlayers.removeAll()
  }

  private func rumble(strong: Float, weak: Float) {
    stopHaptics()
    guard inputFocused else { return }
    let values = hapticEngines.count == 2 ? [strong, weak] : [max(strong, weak)]
    for (engine, value) in zip(hapticEngines, values) {
      let strength = value.isFinite ? min(1, max(0, value)) : 0
      guard strength > 0 else { continue }
      do {
        try engine.start()
        let event = CHHapticEvent(eventType: .hapticContinuous, parameters: [
          CHHapticEventParameter(parameterID: .hapticIntensity, value: strength),
          CHHapticEventParameter(parameterID: .hapticSharpness, value: 0.5),
        ], relativeTime: 0, duration: 0.25)
        let player = try engine.makePlayer(with: CHHapticPattern(events: [event], parameters: []))
        try player.start(atTime: CHHapticTimeImmediate)
        hapticPlayers.append(player)
      } catch { /* Controller vibration is optional; never fall back to handset haptics. */ }
    }
  }

  deinit {
    audioDeactivator.cancel()
    observers.forEach { NotificationCenter.default.removeObserver($0) }
    releaseController()
  }
}

/// Retries worker/session coordination without blocking UIKit. Activation cancels stale work.
final class NativeAudioSessionDeactivator {
  typealias Scheduler = (@escaping () -> Void) -> Void
  private let schedule: Scheduler
  private var generation: UInt64 = 0

  init(schedule: @escaping Scheduler = { work in
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.05, execute: work)
  }) { self.schedule = schedule }

  func cancel() { generation &+= 1 }

  func deactivate(isNeeded: @escaping () -> Bool, attempt: @escaping () throws -> Void,
                  onFailure: @escaping (Error) -> Void) {
    cancel()
    run(generation: generation, remaining: 8, isNeeded: isNeeded, attempt: attempt, onFailure: onFailure)
  }

  private func run(generation token: UInt64, remaining: Int, isNeeded: @escaping () -> Bool,
                   attempt: @escaping () throws -> Void, onFailure: @escaping (Error) -> Void) {
    guard generation == token, isNeeded() else { return }
    do { try attempt() }
    catch {
      guard remaining > 1 else { onFailure(error); return }
      schedule { [weak self] in
        self?.run(generation: token, remaining: remaining - 1, isNeeded: isNeeded,
                  attempt: attempt, onFailure: onFailure)
      }
    }
  }
}

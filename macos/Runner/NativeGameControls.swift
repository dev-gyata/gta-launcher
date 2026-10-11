import Cocoa
import CoreAudio
import CoreHaptics
import FlutterMacOS
import GameController

/// Native controller discovery is scoped to the game page; one controller owns the slot until disconnected.
final class NativeGameControls: NSObject {
  private let channel: FlutterMethodChannel
  private var enabled = false
  private var controller: GCController?
  private var controllerID = ""
  private var observers: [NSObjectProtocol] = []
  private var wantsAudio = false
  private var routeListener: AudioObjectPropertyListenerBlock?
  private var hapticEngines: [CHHapticEngine] = []
  private var hapticPlayers: [CHHapticPatternPlayer] = []
  private var gestures: [(GCControllerButtonInput, GCControllerElement.SystemGestureState)] = []

  static func register(with registrar: FlutterPluginRegistrar) {
    let controls = NativeGameControls(channel: FlutterMethodChannel(
      name: "playgta5/native_game_controls", binaryMessenger: registrar.messenger))
    // The channel handler retains this instance for the lifetime of the Flutter engine.
    controls.channel.setMethodCallHandler(controls.handle)
  }

  init(channel: FlutterMethodChannel) { self.channel = channel }

  private func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    switch call.method {
    case "start": start(); result(nil)
    case "stop": stop(); result(nil)
    case "audioActive":
      wantsAudio = enabled && (call.arguments as? Bool ?? false)
      let focused = wantsAudio && NSApp.isActive
      channel.invokeMethod("audioFocus", arguments: ["focused": focused])
      result(focused)
    case "rumble":
      let args = call.arguments as? [String: Any] ?? [:]
      rumble(strong: (args["strong"] as? NSNumber)?.floatValue ?? 0,
             weak: (args["weak"] as? NSNumber)?.floatValue ?? 0)
      result(nil)
    default: result(FlutterMethodNotImplemented)
    }
  }

  private func start() {
    guard !enabled else { emit(); return }
    enabled = true
    let center = NotificationCenter.default
    observers.append(center.addObserver(forName: .GCControllerDidConnect, object: nil, queue: .main) {
      [weak self] _ in self?.selectController()
    })
    observers.append(center.addObserver(forName: .GCControllerDidDisconnect, object: nil, queue: .main) {
      [weak self] note in
      guard let self = self, let removed = note.object as? GCController, removed === self.controller else { return }
      self.releaseController()
      self.emit()
      self.selectController()
    })
    for name in [NSApplication.didBecomeActiveNotification, NSApplication.didResignActiveNotification] {
      observers.append(center.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
        guard let self = self, self.enabled else { return }
        if !NSApp.isActive { self.stopHaptics() }
        self.channel.invokeMethod("audioFocus", arguments: ["focused": self.wantsAudio && NSApp.isActive])
        self.emit()
      })
    }
    var address = Self.outputAddress
    let listener: AudioObjectPropertyListenerBlock = { [weak self] _, _ in
      guard let self = self, self.enabled else { return }
      self.channel.invokeMethod("audioDeviceChanged", arguments: nil)
    }
    if AudioObjectAddPropertyListenerBlock(AudioObjectID(kAudioObjectSystemObject), &address,
                                          DispatchQueue.main, listener) == noErr {
      routeListener = listener
    }
    selectController()
  }

  private static var outputAddress: AudioObjectPropertyAddress {
    AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDefaultOutputDevice,
                               mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
  }

  private func stop() {
    guard enabled else { return }
    enabled = false
    wantsAudio = false
    observers.forEach { NotificationCenter.default.removeObserver($0) }
    observers.removeAll()
    if let listener = routeListener {
      var address = Self.outputAddress
      AudioObjectRemovePropertyListenerBlock(AudioObjectID(kAudioObjectSystemObject), &address,
                                            DispatchQueue.main, listener)
      routeListener = nil
    }
    releaseController()
    emit()
    channel.invokeMethod("audioFocus", arguments: ["focused": false])
  }

  private func selectController() {
    guard enabled, controller == nil else { return }
    guard let selected = GCController.controllers().first(where: { $0.extendedGamepad != nil }) else {
      emit(); return
    }
    controller = selected
    controllerID = UUID().uuidString
    selected.handlerQueue = .main
    if let pad = selected.extendedGamepad {
      for button in [pad.buttonMenu, pad.buttonOptions].compactMap({ $0 }) {
        gestures.append((button, button.preferredSystemGestureState))
        button.preferredSystemGestureState = .disabled
      }
    }
    selected.extendedGamepad?.valueChangedHandler = { [weak self, weak selected] _, _ in
      guard let self = self, self.enabled, self.controller === selected else { return }
      self.emit()
    }
    if let haptics = selected.haptics {
      let localities: [GCHapticsLocality] = haptics.supportedLocalities.contains(.leftHandle) &&
        haptics.supportedLocalities.contains(.rightHandle) ? [.leftHandle, .rightHandle] : [.default]
      hapticEngines = localities.compactMap { haptics.createEngine(withLocality: $0) }
    }
    emit()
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

  private func emit() {
    var axes: [Float] = [0, 0, 0, 0]
    var triggers: [Float] = [0, 0]
    var buttons = 0
    if enabled, NSApp.isActive, let pad = controller?.extendedGamepad {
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
      "id": controllerID, "axes": axes, "triggers": triggers, "buttons": buttons])
  }

  private func stopHaptics() {
    hapticPlayers.forEach { try? $0.stop(atTime: CHHapticTimeImmediate) }
    hapticPlayers.removeAll()
  }

  private func rumble(strong: Float, weak: Float) {
    stopHaptics()
    guard enabled, NSApp.isActive else { return }
    let values = hapticEngines.count == 2 ? [strong, weak] : [max(strong, weak)]
    for (engine, value) in zip(hapticEngines, values) {
      let strength = min(1, max(0, value))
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
      } catch { /* Unsupported or temporarily unavailable controller haptics are optional. */ }
    }
  }

  deinit { stop() }
}

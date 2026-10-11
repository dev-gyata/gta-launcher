package com.playgta5.playgta5_launcher

import android.content.Context
import android.hardware.input.InputManager
import android.media.AudioAttributes
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Handler
import android.os.Looper
import android.os.VibrationEffect
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel
import kotlin.math.abs
import kotlin.math.max

/** One controller owns the runtime slot until it disconnects. Keyboard and pointer events pass through. */
class NativeGameControls(context: Context, messenger: BinaryMessenger) : InputManager.InputDeviceListener {
    private val input = context.getSystemService(Context.INPUT_SERVICE) as InputManager
    private val audio = context.getSystemService(Context.AUDIO_SERVICE) as AudioManager
    private val handler = Handler(Looper.getMainLooper())
    private val channel = MethodChannel(messenger, "playgta5/native_game_controls")
    private var enabled = false
    private var active: InputDevice? = null
    private var keys = 0
    private var hats = 0
    private var axes = List(4) { 0f }
    private var triggers = List(2) { 0f }
    private var wantsAudio = false
    private var focused = false
    private val focus = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
        .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_GAME)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build())
        .setWillPauseWhenDucked(true)
        .setOnAudioFocusChangeListener({ change ->
            if (enabled && wantsAudio) {
                focused = change == AudioManager.AUDIOFOCUS_GAIN
                channel.invokeMethod("audioFocus", mapOf("focused" to focused))
            }
        }, handler).build()
    private val devices = object : AudioDeviceCallback() {
        override fun onAudioDevicesAdded(added: Array<out AudioDeviceInfo>) = routeChanged()
        override fun onAudioDevicesRemoved(removed: Array<out AudioDeviceInfo>) = routeChanged()
    }

    init {
        channel.setMethodCallHandler { call, result ->
            when (call.method) {
                "start" -> { start(); result.success(null) }
                "stop" -> { stop(); result.success(null) }
                "audioActive" -> result.success(setAudioActive(call.arguments as? Boolean ?: false))
                "rumble" -> {
                    rumble((call.argument<Number>("strong")?.toFloat() ?: 0f),
                        (call.argument<Number>("weak")?.toFloat() ?: 0f))
                    result.success(null)
                }
                else -> result.notImplemented()
            }
        }
    }

    private fun gamepad(device: InputDevice): Boolean =
        device.supportsSource(InputDevice.SOURCE_GAMEPAD) || device.supportsSource(InputDevice.SOURCE_JOYSTICK)

    private fun start() {
        if (!enabled) {
            enabled = true
            input.registerInputDeviceListener(this, handler)
            audio.registerAudioDeviceCallback(devices, handler)
            selectController()
        } else emit()
    }

    fun stop() {
        if (!enabled) return
        setAudioActive(false)
        rumble(0f, 0f)
        input.unregisterInputDeviceListener(this)
        audio.unregisterAudioDeviceCallback(devices)
        active = null
        clear()
        emit()
        enabled = false
    }

    fun dispose() { stop(); channel.setMethodCallHandler(null) }

    fun memoryPressure() {
        if (enabled) channel.invokeMethod("memoryPressure", null)
    }

    private fun selectController() {
        if (active == null) {
            active = input.inputDeviceIds.asSequence().mapNotNull { input.getInputDevice(it) }.firstOrNull { gamepad(it) }
            clear()
        }
        emit()
    }

    private fun clear() { keys = 0; hats = 0; axes = List(4) { 0f }; triggers = List(2) { 0f } }
    private fun emit() {
        var buttons = keys or hats
        for (index in 0..1) if (triggers[index] > 0.5f) buttons = buttons or (1 shl (6 + index))
        channel.invokeMethod("controller", mapOf("connected" to (active != null),
            "id" to (active?.descriptor ?: ""), "axes" to axes,
            "triggers" to listOf(if (keys and (1 shl 6) != 0) 1f else triggers[0],
                if (keys and (1 shl 7) != 0) 1f else triggers[1]), "buttons" to buttons))
    }

    fun key(event: KeyEvent): Boolean {
        if (!enabled || event.device?.let { gamepad(it) } != true) return false
        val bit = when (event.keyCode) {
            KeyEvent.KEYCODE_BUTTON_A -> 0; KeyEvent.KEYCODE_BUTTON_B -> 1
            KeyEvent.KEYCODE_BUTTON_X -> 2; KeyEvent.KEYCODE_BUTTON_Y -> 3
            KeyEvent.KEYCODE_BUTTON_L1 -> 4; KeyEvent.KEYCODE_BUTTON_R1 -> 5
            KeyEvent.KEYCODE_BUTTON_L2 -> 6; KeyEvent.KEYCODE_BUTTON_R2 -> 7
            KeyEvent.KEYCODE_BUTTON_SELECT -> 8; KeyEvent.KEYCODE_BUTTON_START -> 9
            KeyEvent.KEYCODE_BUTTON_THUMBL -> 10; KeyEvent.KEYCODE_BUTTON_THUMBR -> 11
            KeyEvent.KEYCODE_DPAD_UP -> 12; KeyEvent.KEYCODE_DPAD_DOWN -> 13
            KeyEvent.KEYCODE_DPAD_LEFT -> 14; KeyEvent.KEYCODE_DPAD_RIGHT -> 15
            else -> return false
        }
        if (active == null) { active = event.device; clear() }
        if (event.deviceId == active?.id) {
            if (event.action == KeyEvent.ACTION_DOWN) keys = keys or (1 shl bit)
            else if (event.action == KeyEvent.ACTION_UP) keys = keys and (1 shl bit).inv()
            emit()
        }
        return true
    }

    fun motion(event: MotionEvent): Boolean {
        if (!enabled || !event.isFromSource(InputDevice.SOURCE_JOYSTICK) || event.actionMasked != MotionEvent.ACTION_MOVE) return false
        val device = event.device ?: return false
        if (active == null) { active = device; clear() }
        if (device.id != active?.id) return true
        fun axis(id: Int): Float {
            val value = event.getAxisValue(id)
            val flat = device.getMotionRange(id, event.source)?.flat ?: 0f
            return if (abs(value) <= flat) 0f else value.coerceIn(-1f, 1f)
        }
        val rightX = if (device.getMotionRange(MotionEvent.AXIS_Z, event.source) != null) MotionEvent.AXIS_Z else MotionEvent.AXIS_RX
        val rightY = if (device.getMotionRange(MotionEvent.AXIS_RZ, event.source) != null) MotionEvent.AXIS_RZ else MotionEvent.AXIS_RY
        axes = listOf(axis(MotionEvent.AXIS_X), axis(MotionEvent.AXIS_Y), axis(rightX), axis(rightY))
        triggers = listOf(max(axis(MotionEvent.AXIS_LTRIGGER), axis(MotionEvent.AXIS_BRAKE)).coerceIn(0f, 1f),
            max(axis(MotionEvent.AXIS_RTRIGGER), axis(MotionEvent.AXIS_GAS)).coerceIn(0f, 1f))
        hats = 0
        if (axis(MotionEvent.AXIS_HAT_Y) < -0.5f) hats = hats or (1 shl 12)
        if (axis(MotionEvent.AXIS_HAT_Y) > 0.5f) hats = hats or (1 shl 13)
        if (axis(MotionEvent.AXIS_HAT_X) < -0.5f) hats = hats or (1 shl 14)
        if (axis(MotionEvent.AXIS_HAT_X) > 0.5f) hats = hats or (1 shl 15)
        emit()
        return true
    }

    @Suppress("DEPRECATION")
    private fun rumble(strong: Float, weak: Float) {
        // Never vibrate the handset when a controller does not expose its own vibrator.
        val vibrator = active?.vibrator ?: return
        if (!vibrator.hasVibrator()) return
        try {
            val strength = max(strong, weak).coerceIn(0f, 1f)
            if (strength == 0f) vibrator.cancel()
            else vibrator.vibrate(VibrationEffect.createOneShot(250, max(1, (strength * 255).toInt())))
        } catch (_: SecurityException) { /* Controller vibration is optional. */ }
    }

    private fun setAudioActive(value: Boolean): Boolean {
        wantsAudio = value && enabled
        if (wantsAudio) {
            focused = audio.requestAudioFocus(focus) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
        } else {
            audio.abandonAudioFocusRequest(focus)
            focused = false
        }
        channel.invokeMethod("audioFocus", mapOf("focused" to focused))
        return focused
    }

    private fun routeChanged() { if (enabled) channel.invokeMethod("audioDeviceChanged", null) }
    override fun onInputDeviceAdded(deviceId: Int) { if (enabled && active == null) selectController() }
    override fun onInputDeviceChanged(deviceId: Int) {
        if (enabled && active?.id == deviceId) {
            val device = input.getInputDevice(deviceId)
            if (device == null || !gamepad(device)) onInputDeviceRemoved(deviceId)
            else { active = device; clear(); emit() }
        } else if (enabled && active == null) selectController()
    }
    override fun onInputDeviceRemoved(deviceId: Int) {
        if (enabled && active?.id == deviceId) {
            rumble(0f, 0f)
            active = null; clear(); emit(); selectController()
        }
    }
}

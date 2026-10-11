package com.playgta5.playgta5_launcher

import android.content.Context
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel
import io.flutter.plugin.common.StandardMessageCodec
import io.flutter.plugin.platform.PlatformView
import io.flutter.plugin.platform.PlatformViewFactory

/**
 * The surface the native game runtime draws on (lib/ui/native_game_page.dart): a SurfaceView whose ANativeWindow goes
 * to the runtime through Dart (pg_attach_surface). Android creates and destroys the surface as the app comes and goes:
 * Dart hears "surface" with the window and its size, and "surfaceLost" before the window is released.
 */
class NativeGameView(context: Context, private val channel: MethodChannel) : PlatformView, SurfaceHolder.Callback {
    private val view = SurfaceView(context)
    private var window = 0L

    init {
        check(initializeAudio(context.applicationContext)) { "Native audio context could not be initialized" }
        // Keys go to Flutter, which forwards them to the game: the surface itself must not take the key focus.
        view.isFocusable = false
        view.isFocusableInTouchMode = false
        view.holder.addCallback(this)
    }

    override fun getView(): View = view

    override fun dispose() {
        view.holder.removeCallback(this)
        release()
    }

    override fun surfaceCreated(holder: SurfaceHolder) {}

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        if (window == 0L) window = windowOf(holder.surface)
        channel.invokeMethod("surface", mapOf("handle" to window, "width" to width, "height" to height))
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        release()
    }

    /** Dart detaches the runtime from the window (pg_detach_surface) before it is released. */
    private fun release() {
        val old = window
        if (old == 0L) return
        window = 0L
        channel.invokeMethod("surfaceLost", null, object : MethodChannel.Result {
            override fun success(result: Any?) = releaseWindow(old)
            override fun error(code: String, message: String?, details: Any?) = releaseWindow(old)
            override fun notImplemented() = releaseWindow(old)
        })
    }

    class Factory(messenger: BinaryMessenger) : PlatformViewFactory(StandardMessageCodec.INSTANCE) {
        private val channel = MethodChannel(messenger, "playgta5/native_game_view")

        init {
            // pointer lock is a desktop notion
            channel.setMethodCallHandler { _, result -> result.success(null) }
        }

        override fun create(context: Context, viewId: Int, args: Any?): PlatformView = NativeGameView(context, channel)
    }

    companion object {
        init {
            // the runtime itself (bundled by hook/build.dart): it has the two JNI helpers below
            System.loadLibrary("pg_runtime")
        }

        @JvmStatic
        external fun windowOf(surface: Surface): Long

        @JvmStatic
        external fun releaseWindow(window: Long)

        @JvmStatic
        external fun initializeAudio(context: Context): Boolean
    }
}

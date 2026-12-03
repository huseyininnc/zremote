package com.zeynsoft.zremote

import android.app.Application
import android.content.Context
import android.graphics.BitmapFactory
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.lifecycle.AndroidViewModel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import uniffi.zremote_mobile.DesktopListener
import uniffi.zremote_mobile.DesktopState
import uniffi.zremote_mobile.DisconnectKind
import uniffi.zremote_mobile.RemoteInput
import uniffi.zremote_mobile.RemoteWindow
import uniffi.zremote_mobile.Session
import uniffi.zremote_mobile.ZremoteException
import uniffi.zremote_mobile.parsePairingCode

/** A window shown full screen. [width]/[height] are null until the first video stream. */
data class Viewing(
    val windowId: ULong,
    val title: String,
    val width: Int? = null,
    val height: Int? = null,
    val ended: String? = null,
    /** Switched to this window and its stream has not started; the old picture stays up. */
    val switching: Boolean = false,
)

sealed interface Screen {
    /** No stored pairing code. [message] explains why, after a refused connection. */
    data class Pairing(val message: String? = null) : Screen

    data class Desktop(
        val address: String,
        val state: DesktopState?,
        /** Set while the session is retrying after a network error. */
        val problem: String?,
    ) : Screen
}

class DesktopViewModel(app: Application) : AndroidViewModel(app) {
    private val prefs = app.getSharedPreferences("pairing", Context.MODE_PRIVATE)
    private val _screen = MutableStateFlow<Screen>(Screen.Pairing())
    val screen: StateFlow<Screen> = _screen.asStateFlow()

    private val _viewing = MutableStateFlow<Viewing?>(null)
    val viewing: StateFlow<Viewing?> = _viewing.asStateFlow()
    val decoder = VideoDecoder()

    /** Decoded window icons, keyed by window id. Read from Compose. */
    val icons = mutableStateMapOf<ULong, ImageBitmap>()

    private var session: Session? = null

    /** Window ids opened on the phone, newest first. */
    private val recent = mutableListOf<ULong>()
    private var viewSize = 0 to 0

    /** Rust calls the listener on its own threads; UI state changes happen on main. */
    private val main = Handler(Looper.getMainLooper())

    init {
        prefs.getString(KEY_URI, null)?.let { start(it) }
    }

    /** Returns an error message for a code that cannot be used, or null on success. */
    fun pair(uri: String): String? {
        try {
            parsePairingCode(uri.trim())
        } catch (e: ZremoteException) {
            return e.message
        }
        prefs.edit().putString(KEY_URI, uri.trim()).apply()
        start(uri.trim())
        return null
    }

    fun unpair(message: String? = null) {
        stop()
        prefs.edit().remove(KEY_URI).apply()
        _screen.value = Screen.Pairing(message)
    }

    private fun start(uri: String) {
        stop()
        val address = parsePairingCode(uri).address
        _screen.value = Screen.Desktop(address, state = null, problem = null)
        val listener = object : DesktopListener {
            override fun onState(state: DesktopState) = main.post {
                _screen.update { s ->
                    if (s is Screen.Desktop) s.copy(state = state, problem = null) else s
                }
                icons.keys.retainAll(state.windows.map { it.id }.toSet())
            }.let {}

            override fun onIcon(windowId: ULong, png: ByteArray) {
                val bitmap = BitmapFactory.decodeByteArray(png, 0, png.size)?.asImageBitmap() ?: return
                main.post { icons[windowId] = bitmap }
            }

            override fun onStreamStarted(windowId: ULong, width: UInt, height: UInt) {
                decoder.startStream(width.toInt(), height.toInt())
                main.post {
                    _viewing.update { v ->
                        if (v?.windowId == windowId) v.copy(width = width.toInt(), height = height.toInt(), ended = null, switching = false) else v
                    }
                }
            }

            override fun onVideoFrame(data: ByteArray, keyframe: Boolean, ptsUs: ULong) {
                decoder.frame(data, keyframe)
            }

            override fun onStreamEnded(windowId: ULong, reason: String) = main.post {
                _viewing.update { v -> if (v?.windowId == windowId) v.copy(ended = reason) else v }
            }.let {}

            override fun onDisconnected(kind: DisconnectKind, reason: String) = main.post {
                val res = getApplication<Application>().resources
                when (kind) {
                    DisconnectKind.RETRYING -> _screen.update { s ->
                        if (s is Screen.Desktop) s.copy(problem = reason) else s
                    }
                    DisconnectKind.NOT_PAIRED -> unpair(res.getString(R.string.not_paired))
                    DisconnectKind.VERSION_MISMATCH ->
                        unpair(res.getString(R.string.version_mismatch, reason))
                }
            }.let {}
        }
        session = try {
            Session.start(uri, getApplication<Application>().filesDir.path, deviceName(), listener)
        } catch (e: ZremoteException) {
            _screen.value = Screen.Pairing(e.message)
            null
        }
    }

    fun openWindow(window: RemoteWindow, viewWidth: Int, viewHeight: Int) {
        if (_viewing.value?.windowId != window.id) {
            _viewing.value = Viewing(window.id, window.title)
        }
        viewSize = viewWidth to viewHeight
        markRecent(window.id)
        session?.openWindow(window.id, viewWidth.toUInt(), viewHeight.toUInt())
    }

    /** Asks again for the open window, e.g. after rotation or a new surface. */
    fun refreshWindow(viewWidth: Int, viewHeight: Int) {
        val v = _viewing.value ?: return
        viewSize = viewWidth to viewHeight
        session?.openWindow(v.windowId, viewWidth.toUInt(), viewHeight.toUInt())
    }

    /**
     * Windows to switch to from the open one: those opened here most recently first,
     * like Alt+Tab, then the rest in the computer's order.
     */
    fun switchTargets(): List<RemoteWindow> {
        val windows = (screen.value as? Screen.Desktop)?.state?.windows ?: return emptyList()
        val current = _viewing.value?.windowId
        val byId = windows.associateBy { it.id }
        val recentFirst = recent.mapNotNull { byId[it] }
        return (recentFirst + windows).distinctBy { it.id }.filter { it.id != current }
    }

    /** Opens another window in place, keeping the last picture until the new one arrives. */
    fun switchTo(window: RemoteWindow) {
        val old = _viewing.value ?: return
        if (old.windowId == window.id) return
        _viewing.value = Viewing(window.id, window.title, old.width, old.height, switching = true)
        markRecent(window.id)
        val (w, h) = viewSize
        session?.openWindow(window.id, w.toUInt(), h.toUInt())
    }

    private fun markRecent(id: ULong) {
        recent.remove(id)
        recent.add(0, id)
    }

    fun closeWindow() {
        _viewing.value = null
        session?.closeWindow()
    }

    fun input(event: RemoteInput) {
        session?.sendInput(event)
    }

    private fun stop() {
        _viewing.value = null
        session?.stop()
        session?.destroy()
        session = null
        icons.clear()
    }

    private fun deviceName(): String =
        Settings.Global.getString(getApplication<Application>().contentResolver, Settings.Global.DEVICE_NAME)
            ?: Build.MODEL

    override fun onCleared() {
        stop()
        decoder.release()
    }

    private companion object {
        const val KEY_URI = "uri"
    }
}

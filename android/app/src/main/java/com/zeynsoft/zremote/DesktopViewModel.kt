package com.zeynsoft.zremote

import android.app.Application
import android.content.Context
import android.graphics.BitmapFactory
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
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
import uniffi.zremote_mobile.RemoteApp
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

/** An app started from the phone whose window has not shown up yet. */
private data class PendingLaunch(
    val app: RemoteApp,
    val knownWindows: Set<ULong>,
    val activeBefore: ULong?,
    val startedAt: Long,
    val viewWidth: Int,
    val viewHeight: Int,
)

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

    /** The computer's applications; null until the first answer arrives. */
    private val _apps = MutableStateFlow<List<RemoteApp>?>(null)
    val apps: StateFlow<List<RemoteApp>?> = _apps.asStateFlow()
    val appIcons = mutableStateMapOf<String, ImageBitmap>()

    private val _showApps = MutableStateFlow(false)
    val showApps: StateFlow<Boolean> = _showApps.asStateFlow()

    /** One-shot message for a snackbar; the screen clears it once shown. */
    private val _notice = MutableStateFlow<String?>(null)
    val notice: StateFlow<String?> = _notice.asStateFlow()

    private var pending: PendingLaunch? = null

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
                pending?.let { openLaunched(it, state) }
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

            override fun onApps(apps: List<RemoteApp>) = main.post { _apps.value = apps }.let {}

            override fun onAppIcon(appId: String, png: ByteArray) {
                val bitmap = BitmapFactory.decodeByteArray(png, 0, png.size)?.asImageBitmap() ?: return
                main.post { appIcons[appId] = bitmap }
            }

            override fun onLaunchFailed(appId: String, reason: String) = main.post {
                val p = pending ?: return@post
                if (p.app.id != appId) return@post
                pending = null
                _notice.value = getApplication<Application>().getString(R.string.launch_failed, p.app.name, reason)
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

    fun showApps(show: Boolean) {
        _showApps.value = show
        // Ask every time: apps get installed and removed.
        if (show) session?.listApps()
    }

    fun noticeShown() {
        _notice.value = null
    }

    /** Starts [app] on the computer and opens its window here once it appears. */
    fun launch(app: RemoteApp, viewWidth: Int, viewHeight: Int) {
        val state = (screen.value as? Screen.Desktop)?.state ?: return
        _showApps.value = false
        val launch = PendingLaunch(
            app,
            state.windows.map { it.id }.toSet(),
            state.activeWindow,
            SystemClock.elapsedRealtime(),
            viewWidth,
            viewHeight,
        )
        pending = launch
        _notice.value = getApplication<Application>().getString(R.string.launching, app.name)
        session?.launchApp(app.id)
        main.postDelayed({
            if (pending === launch) {
                pending = null
                _notice.value = getApplication<Application>().getString(R.string.launch_no_window, app.name)
            }
        }, LAUNCH_TIMEOUT_MS)
    }

    /**
     * A new window of the launched app opens; an app that was already running may only
     * raise its existing window, so a newly focused window of that app counts too. After a
     * few seconds any new window will do, for apps whose window class matches nothing.
     */
    private fun openLaunched(p: PendingLaunch, state: DesktopState) {
        val ofApp = { w: RemoteWindow -> matchesApp(w.appId, p.app.windowClasses) }
        val fresh = state.windows.filter { it.id !in p.knownWindows }
        val elapsed = SystemClock.elapsedRealtime() - p.startedAt
        val target = fresh.lastOrNull(ofApp)
            ?: state.windows.firstOrNull { it.id == state.activeWindow && it.id != p.activeBefore && ofApp(it) }
            ?: fresh.lastOrNull().takeIf { elapsed > ANY_WINDOW_AFTER_MS }
            ?: return
        pending = null
        _notice.value = null
        openWindow(target, p.viewWidth, p.viewHeight)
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
        _apps.value = null
        appIcons.clear()
        pending = null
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
        const val LAUNCH_TIMEOUT_MS = 20_000L
        const val ANY_WINDOW_AFTER_MS = 4_000L
    }
}

/** WM_CLASS values such as "Google-chrome" against the launcher's lowercase guesses. */
internal fun matchesApp(appId: String, classes: List<String>): Boolean {
    val id = appId.lowercase()
    return id.isNotEmpty() && classes.any { c -> c == id || c.startsWith(id) || id.startsWith(c) }
}

package com.zeynsoft.zremote

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.runtime.getValue
import androidx.lifecycle.compose.collectAsStateWithLifecycle

class MainActivity : ComponentActivity() {
    private val model: DesktopViewModel by viewModels()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        setContent {
            ZremoteTheme {
                val screen by model.screen.collectAsStateWithLifecycle()
                val viewing by model.viewing.collectAsStateWithLifecycle()
                viewing?.let { v ->
                    WindowScreen(
                        viewing = v,
                        decoder = model.decoder,
                        onInput = model::input,
                        onViewSize = { w, h -> model.refreshWindow(w, h) },
                        onClose = model::closeWindow,
                        switchTargets = model::switchTargets,
                        icons = model.icons,
                        onSwitch = model::switchTo,
                    )
                    return@ZremoteTheme
                }
                val showApps by model.showApps.collectAsStateWithLifecycle()
                val apps by model.apps.collectAsStateWithLifecycle()
                val notice by model.notice.collectAsStateWithLifecycle()
                when (val s = screen) {
                    is Screen.Pairing -> PairingScreen(message = s.message, onPair = model::pair)
                    is Screen.Desktop -> if (showApps) AppsScreen(
                        hostName = s.state?.hostName ?: s.address,
                        apps = apps,
                        icons = model.appIcons,
                        onLaunch = { app -> model.launch(app, displayWidth(), displayHeight()) },
                        onBack = { model.showApps(false) },
                    ) else DesktopScreen(
                        screen = s,
                        icons = model.icons,
                        onUnpair = { model.unpair() },
                        onOpen = { w -> model.openWindow(w, displayWidth(), displayHeight()) },
                        onApps = { model.showApps(true) },
                        notice = notice,
                        onNoticeShown = model::noticeShown,
                    )
                }
            }
        }
    }

    private fun displayWidth() = resources.displayMetrics.widthPixels
    private fun displayHeight() = resources.displayMetrics.heightPixels
}

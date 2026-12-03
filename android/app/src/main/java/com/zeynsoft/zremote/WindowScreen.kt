package com.zeynsoft.zremote

import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.outlined.SwapHoriz
import androidx.compose.material3.Surface
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import uniffi.zremote_mobile.RemoteWindow
import kotlin.math.abs
import android.app.Activity
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.ArrowBack
import androidx.compose.material.icons.outlined.Keyboard
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledTonalIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.input.pointer.AwaitPointerEventScope
import androidx.compose.ui.input.pointer.PointerId
import androidx.compose.ui.input.pointer.PointerInputChange
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.LocalViewConfiguration
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.zremote_mobile.PointerButton
import uniffi.zremote_mobile.RemoteInput
import uniffi.zremote_mobile.SpecialKey

/** Phone pixels of finger travel per mouse-wheel click. */
private const val SCROLL_STEP_PX = 70f

/** Sideways travel of a two-finger swipe that switches windows. */
private const val SWIPE_MIN_DP = 80

// A drag that starts this close to the right edge holds the left button instead of
// scrolling, so scrollbars (kitty's, a browser's) can be grabbed with a finger.
private const val SCROLLBAR_EDGE_DP = 28

@Composable
fun WindowScreen(
    viewing: Viewing,
    decoder: VideoDecoder,
    onInput: (RemoteInput) -> Unit,
    onViewSize: (Int, Int) -> Unit,
    onClose: () -> Unit,
    switchTargets: () -> List<RemoteWindow>,
    icons: Map<ULong, ImageBitmap>,
    onSwitch: (RemoteWindow) -> Unit,
) {
    ImmersiveMode()
    BackHandler(onBack = onClose)
    var keyboard by remember { mutableStateOf(false) }
    var switcher by remember { mutableStateOf<List<RemoteWindow>?>(null) }
    val haptics = LocalHapticFeedback.current
    // Two fingers to the right go back to the previous window, like Alt+Tab;
    // to the left they bring up the full list.
    val onSwipe: (Int) -> Unit = { direction ->
        val targets = switchTargets()
        if (direction > 0) {
            targets.firstOrNull()?.let {
                haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                onSwitch(it)
            }
        } else {
            switcher = targets
        }
    }

    BoxWithConstraints(
        Modifier
            .fillMaxSize()
            .background(Color.Black),
        contentAlignment = Alignment.Center,
    ) {
        val density = LocalDensity.current
        val viewPx = with(density) { IntSize(maxWidth.roundToPx(), maxHeight.roundToPx()) }
        // Rotation or a new layout: the computer refits the window to the new shape.
        LaunchedEffect(viewPx) { onViewSize(viewPx.width, viewPx.height) }

        val w = viewing.width
        val h = viewing.height
        if (w != null && h != null) {
            AndroidView(
                factory = { context ->
                    SurfaceView(context).apply {
                        holder.addCallback(object : SurfaceHolder.Callback {
                            override fun surfaceCreated(holder: SurfaceHolder) {
                                decoder.attach(holder.surface)
                                // A new surface needs a keyframe; asking again restarts the encoder.
                                onViewSize(viewPx.width, viewPx.height)
                            }

                            override fun surfaceChanged(holder: SurfaceHolder, f: Int, w: Int, h: Int) {}

                            override fun surfaceDestroyed(holder: SurfaceHolder) {
                                decoder.attach(null)
                            }
                        })
                    }
                },
                modifier = Modifier
                    .aspectRatio(w.toFloat() / h)
                    .touchInput(onInput, onSwipe),
            )
        } else if (viewing.ended == null) {
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                CircularProgressIndicator(color = Color.White)
                Text(
                    viewing.title,
                    color = Color.White.copy(alpha = 0.8f),
                    style = MaterialTheme.typography.bodyMedium,
                    modifier = Modifier.padding(top = 16.dp, start = 32.dp, end = 32.dp),
                    maxLines = 2,
                )
            }
        }

        viewing.ended?.let {
            Text(
                stringResource(R.string.window_ended, it),
                color = Color.White,
                style = MaterialTheme.typography.bodyLarge,
                modifier = Modifier.padding(32.dp),
            )
        }

        if (viewing.switching) SwitchingBadge(viewing.title, Modifier.align(Alignment.TopCenter))

        Controls(
            onClose = onClose,
            onKeyboard = { keyboard = !keyboard },
            onSwitcher = { switcher = switchTargets() },
            modifier = Modifier.align(Alignment.BottomEnd),
        )
        if (keyboard) KeyboardBridge(onInput, onDismiss = { keyboard = false })
        switcher?.let { targets ->
            WindowSwitcher(
                targets = targets,
                icons = icons,
                onPick = {
                    switcher = null
                    onSwitch(it)
                },
                onDismiss = { switcher = null },
            )
        }
    }
}

@Composable
private fun SwitchingBadge(title: String, modifier: Modifier) {
    Row(
        modifier
            .safeDrawingPadding()
            .padding(top = 16.dp)
            .background(Color.Black.copy(alpha = 0.7f), RoundedCornerShape(50))
            .padding(horizontal = 16.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        CircularProgressIndicator(color = Color.White, strokeWidth = 2.dp, modifier = Modifier.size(16.dp))
        Text(
            title,
            color = Color.White,
            style = MaterialTheme.typography.labelLarge,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.widthIn(max = 240.dp),
        )
    }
}

/** Alt+Tab for the phone: recent windows first, one tap to jump. */
@Composable
private fun WindowSwitcher(
    targets: List<RemoteWindow>,
    icons: Map<ULong, ImageBitmap>,
    onPick: (RemoteWindow) -> Unit,
    onDismiss: () -> Unit,
) {
    BackHandler(onBack = onDismiss)
    Box(
        Modifier
            .fillMaxSize()
            .background(Color.Black.copy(alpha = 0.45f))
            .pointerInput(Unit) { detectTapGestures { onDismiss() } },
        contentAlignment = Alignment.BottomCenter,
    ) {
        Surface(
            shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
            color = MaterialTheme.colorScheme.surfaceContainerHigh,
            modifier = Modifier
                .fillMaxWidth()
                .pointerInput(Unit) { detectTapGestures { } },
        ) {
            Column(Modifier.navigationBarsPadding().padding(vertical = 20.dp)) {
                Text(
                    stringResource(R.string.switch_window),
                    style = MaterialTheme.typography.titleMedium,
                    modifier = Modifier.padding(horizontal = 24.dp),
                )
                Spacer(Modifier.height(16.dp))
                if (targets.isEmpty()) {
                    Text(
                        stringResource(R.string.no_other_windows),
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.padding(horizontal = 24.dp, vertical = 12.dp),
                    )
                }
                LazyRow(
                    contentPadding = PaddingValues(horizontal = 16.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    itemsIndexed(targets, key = { _, w -> w.id.toLong() }) { index, window ->
                        SwitcherItem(window, icons[window.id], highlighted = index == 0) { onPick(window) }
                    }
                }
            }
        }
    }
}

@Composable
private fun SwitcherItem(window: RemoteWindow, icon: ImageBitmap?, highlighted: Boolean, onClick: () -> Unit) {
    val shape = RoundedCornerShape(20.dp)
    Column(
        Modifier
            .width(112.dp)
            .clip(shape)
            .then(
                if (highlighted) Modifier.background(MaterialTheme.colorScheme.secondaryContainer, shape)
                else Modifier,
            )
            .clickable(onClick = onClick)
            .padding(horizontal = 8.dp, vertical = 12.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        AppIcon(icon)
        Spacer(Modifier.height(10.dp))
        Text(
            window.title,
            style = MaterialTheme.typography.bodySmall,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
            textAlign = TextAlign.Center,
            minLines = 2,
        )
        Text(
            appName(window.appId),
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
private fun Controls(onClose: () -> Unit, onKeyboard: () -> Unit, onSwitcher: () -> Unit, modifier: Modifier) {
    val colors = IconButtonDefaults.filledTonalIconButtonColors(
        containerColor = Color.Black.copy(alpha = 0.55f),
        contentColor = Color.White,
    )
    Row(
        modifier
            .safeDrawingPadding()
            .padding(12.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        FilledTonalIconButton(onClick = onSwitcher, colors = colors, modifier = Modifier.size(44.dp)) {
            Icon(Icons.Outlined.SwapHoriz, contentDescription = stringResource(R.string.switch_window))
        }
        FilledTonalIconButton(onClick = onKeyboard, colors = colors, modifier = Modifier.size(44.dp)) {
            Icon(Icons.Outlined.Keyboard, contentDescription = stringResource(R.string.keyboard))
        }
        FilledTonalIconButton(onClick = onClose, colors = colors, modifier = Modifier.size(44.dp)) {
            Icon(Icons.AutoMirrored.Outlined.ArrowBack, contentDescription = stringResource(R.string.close_window))
        }
    }
}

/**
 * Touch works like a phone app: tap clicks where the finger is, dragging scrolls,
 * a long press right-clicks. Dragging from the right edge, or after a long press,
 * holds the left button down instead: that moves scrollbars and selects text.
 */
@Composable
private fun Modifier.touchInput(onInput: (RemoteInput) -> Unit, onSwipe: (Int) -> Unit): Modifier {
    val haptics = LocalHapticFeedback.current
    val slop = LocalViewConfiguration.current.touchSlop
    val longPress = LocalViewConfiguration.current.longPressTimeoutMillis
    return pointerInput(Unit) {
        fun frac(c: PointerInputChange) =
            (c.position.x / size.width).coerceIn(0f, 1f) to (c.position.y / size.height).coerceIn(0f, 1f)

        suspend fun AwaitPointerEventScope.leftDrag(downId: PointerId, x: Float, y: Float) {
            onInput(RemoteInput.Button(PointerButton.LEFT, true, x, y))
            var last = x to y
            while (true) {
                val change = awaitPointerEvent().changes.firstOrNull { it.id == downId } ?: break
                change.consume()
                if (!change.pressed) break
                last = frac(change)
                onInput(RemoteInput.Move(last.first, last.second))
            }
            onInput(RemoteInput.Button(PointerButton.LEFT, false, last.first, last.second))
        }

        awaitEachGesture {
            val down = awaitFirstDown()
            val (x, y) = frac(down)
            val atEdge = down.position.x > size.width - SCROLLBAR_EDGE_DP.dp.toPx()
            onInput(RemoteInput.Move(x, y))
            var moved = false
            var released = false
            var pending = 0f to 0f
            var travel = 0f
            var twoFingers = false

            val beforeTimeout = withTimeoutOrNull(longPress) {
                while (true) {
                    val event = awaitPointerEvent()
                    if (event.changes.count { it.pressed } >= 2) {
                        twoFingers = true
                        return@withTimeoutOrNull
                    }
                    val change = event.changes.firstOrNull { it.id == down.id } ?: return@withTimeoutOrNull
                    if (!change.pressed) {
                        released = true
                        return@withTimeoutOrNull
                    }
                    travel += change.positionChange().getDistance()
                    if (travel > slop) {
                        moved = true
                        return@withTimeoutOrNull
                    }
                }
            }

            when {
                twoFingers -> {
                    var dx = 0f
                    var dy = 0f
                    while (true) {
                        val event = awaitPointerEvent()
                        val pressed = event.changes.filter { it.pressed }
                        if (pressed.isEmpty()) break
                        // Average of the fingers still down, so lifting one does not jump.
                        dx += pressed.sumOf { it.positionChange().x.toDouble() }.toFloat() / pressed.size
                        dy += pressed.sumOf { it.positionChange().y.toDouble() }.toFloat() / pressed.size
                        event.changes.forEach { it.consume() }
                    }
                    if (abs(dx) > SWIPE_MIN_DP.dp.toPx() && abs(dx) > 2 * abs(dy)) onSwipe(if (dx > 0) 1 else -1)
                }
                released && !moved -> {
                    onInput(RemoteInput.Button(PointerButton.LEFT, true, x, y))
                    onInput(RemoteInput.Button(PointerButton.LEFT, false, x, y))
                }
                moved && atEdge -> leftDrag(down.id, x, y)
                beforeTimeout == null && !moved -> {
                    haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                    // Lifting in place right-clicks; moving on drags with the left button.
                    var held = 0f
                    var dragging = false
                    while (true) {
                        val change = awaitPointerEvent().changes.firstOrNull { it.id == down.id } ?: break
                        if (!change.pressed) break
                        held += change.positionChange().getDistance()
                        if (held > slop) {
                            dragging = true
                            break
                        }
                    }
                    if (dragging) {
                        leftDrag(down.id, x, y)
                    } else {
                        onInput(RemoteInput.Button(PointerButton.RIGHT, true, x, y))
                        onInput(RemoteInput.Button(PointerButton.RIGHT, false, x, y))
                    }
                }
                else -> {
                    // Finger up moves content up, as on a phone: that is scrolling down.
                    while (true) {
                        val event = awaitPointerEvent()
                        val change = event.changes.firstOrNull { it.id == down.id } ?: break
                        if (!change.pressed) break
                        val d = change.positionChange()
                        change.consume()
                        pending = (pending.first - d.x) to (pending.second - d.y)
                        val clicksX = (pending.first / SCROLL_STEP_PX).toInt()
                        val clicksY = (pending.second / SCROLL_STEP_PX).toInt()
                        if (clicksX != 0 || clicksY != 0) {
                            onInput(RemoteInput.Scroll(clicksX.toFloat(), clicksY.toFloat()))
                            pending = (pending.first - clicksX * SCROLL_STEP_PX) to
                                (pending.second - clicksY * SCROLL_STEP_PX)
                        }
                    }
                }
            }
        }
    }
}

/**
 * An off-screen text field that owns the soft keyboard. Every change, composing text
 * included, is sent as the difference from what the computer already has, so letters
 * appear as they are typed and autocorrect becomes backspaces plus the new word. A
 * fixed sentinel prefix lets a backspace on an "empty" field still register.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun KeyboardBridge(onInput: (RemoteInput) -> Unit, onDismiss: () -> Unit) {
    val sentinel = "\u200B\u200B"
    val fresh = TextFieldValue(sentinel, TextRange(sentinel.length))
    var value by remember { mutableStateOf(fresh) }
    var committed by remember { mutableStateOf(sentinel) }
    val focus = remember { FocusRequester() }
    val keyboard = LocalSoftwareKeyboardController.current

    BasicTextField(
        value = value,
        onValueChange = { new ->
            value = new
            val text = new.text
            val common = committed.commonPrefixWith(text).length
            repeat(committed.length - common) { onInput(RemoteInput.Key(SpecialKey.BACKSPACE)) }
            text.substring(common).split('\n').forEachIndexed { i, part ->
                if (i > 0) onInput(RemoteInput.Key(SpecialKey.ENTER))
                if (part.isNotEmpty()) onInput(RemoteInput.Text(part))
            }
            committed = text
            // Start over at a word boundary so the field never grows without bound.
            val boundary = text.endsWith(' ') || text.endsWith('\n') || text.length > 64
            if (text.length < sentinel.length || (new.composition == null && boundary)) {
                value = fresh
                committed = sentinel
            }
        },
        keyboardOptions = KeyboardOptions(
            keyboardType = KeyboardType.Text,
            imeAction = ImeAction.None,
            autoCorrect = false,
        ),
        modifier = Modifier
            .size(1.dp)
            .focusRequester(focus)
            .onKeyEvent { e ->
                if (e.type != KeyEventType.KeyDown) return@onKeyEvent false
                val key = when (e.key) {
                    Key.Enter, Key.NumPadEnter -> SpecialKey.ENTER
                    Key.Tab -> SpecialKey.TAB
                    Key.Escape -> SpecialKey.ESCAPE
                    Key.DirectionLeft -> SpecialKey.LEFT
                    Key.DirectionRight -> SpecialKey.RIGHT
                    Key.DirectionUp -> SpecialKey.UP
                    Key.DirectionDown -> SpecialKey.DOWN
                    Key.MoveHome -> SpecialKey.HOME
                    Key.MoveEnd -> SpecialKey.END
                    Key.PageUp -> SpecialKey.PAGE_UP
                    Key.PageDown -> SpecialKey.PAGE_DOWN
                    Key.Delete -> SpecialKey.DELETE
                    else -> null
                } ?: return@onKeyEvent false
                onInput(RemoteInput.Key(key))
                true
            },
    )
    LaunchedEffect(Unit) {
        focus.requestFocus()
        keyboard?.show()
    }
    DisposableEffect(Unit) { onDispose { keyboard?.hide() } }
    BackHandler(onBack = onDismiss)
    // Back with the keyboard up only hides the IME and never reaches BackHandler,
    // so follow the IME itself; otherwise the next Back would just remove this field.
    val imeVisible = WindowInsets.isImeVisible
    var imeWasShown by remember { mutableStateOf(false) }
    LaunchedEffect(imeVisible) {
        if (imeVisible) imeWasShown = true else if (imeWasShown) onDismiss()
    }
}

/** Hides the status and navigation bars while a window is open; swipe shows them briefly. */
@Composable
private fun ImmersiveMode() {
    val activity = LocalContext.current as? Activity ?: return
    DisposableEffect(activity) {
        val controller = WindowCompat.getInsetsController(activity.window, activity.window.decorView)
        controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
        onDispose { controller.show(WindowInsetsCompat.Type.systemBars()) }
    }
}


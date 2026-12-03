package com.zeynsoft.zremote

import androidx.compose.animation.animateColorAsState
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Apps
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.DesktopWindows
import androidx.compose.material.icons.outlined.LinkOff
import androidx.compose.material.icons.outlined.MoreVert
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material.icons.outlined.SearchOff
import androidx.compose.material.icons.outlined.WebAsset
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilterChipDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LargeTopAppBar
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch
import uniffi.zremote_mobile.DesktopState
import uniffi.zremote_mobile.RemoteWindow
import uniffi.zremote_mobile.RemoteWorkspace

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun DesktopScreen(
    screen: Screen.Desktop,
    icons: Map<ULong, ImageBitmap>,
    onUnpair: () -> Unit,
    onOpen: (RemoteWindow) -> Unit,
    onApps: () -> Unit,
    notice: String?,
    onNoticeShown: () -> Unit,
) {
    val state = screen.state
    val scroll = TopAppBarDefaults.exitUntilCollapsedScrollBehavior()
    val snackbar = remember { SnackbarHostState() }
    val title = state?.hostName ?: screen.address

    LaunchedEffect(notice) {
        if (notice != null) {
            snackbar.currentSnackbarData?.dismiss()
            onNoticeShown()
            snackbar.showSnackbar(notice)
        }
    }

    Scaffold(
        modifier = Modifier.nestedScroll(scroll.nestedScrollConnection),
        snackbarHost = { SnackbarHost(snackbar) },
        floatingActionButton = {
            if (state != null) {
                ExtendedFloatingActionButton(
                    onClick = onApps,
                    icon = { Icon(Icons.Outlined.Apps, contentDescription = null) },
                    text = { Text(stringResource(R.string.apps)) },
                    expanded = scroll.state.collapsedFraction < 0.5f,
                )
            }
        },
        topBar = {
            LargeTopAppBar(
                title = { Text(title, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                actions = { OverflowMenu(title, onUnpair) },
                scrollBehavior = scroll,
            )
        },
    ) { padding ->
        Column(Modifier.padding(padding).fillMaxSize()) {
            StatusLine(screen)
            if (state == null) {
                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    CircularProgressIndicator()
                }
            } else {
                DesktopContent(state, icons, onOpen)
            }
        }
    }
}

@Composable
private fun StatusLine(screen: Screen.Desktop) {
    val (color, text) = when {
        screen.problem != null -> MaterialTheme.colorScheme.error to stringResource(R.string.status_reconnecting)
        screen.state == null -> MaterialTheme.colorScheme.outline to stringResource(R.string.status_connecting, screen.address)
        else -> StatusGreen to stringResource(R.string.status_connected, screen.address.substringBefore(':'))
    }
    val dot by animateColorAsState(color, label = "status")
    Row(
        Modifier.padding(start = 16.dp, end = 16.dp, bottom = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(Modifier.size(8.dp).background(dot, CircleShape))
        Text(
            text,
            style = MaterialTheme.typography.labelLarge,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(start = 8.dp),
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
private fun OverflowMenu(hostName: String, onUnpair: () -> Unit) {
    var open by remember { mutableStateOf(false) }
    var confirm by remember { mutableStateOf(false) }
    Box {
        IconButton(onClick = { open = true }) {
            Icon(Icons.Outlined.MoreVert, contentDescription = stringResource(R.string.more))
        }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            DropdownMenuItem(
                text = { Text(stringResource(R.string.forget)) },
                leadingIcon = { Icon(Icons.Outlined.LinkOff, contentDescription = null) },
                onClick = {
                    open = false
                    confirm = true
                },
            )
        }
    }
    if (confirm) {
        AlertDialog(
            onDismissRequest = { confirm = false },
            icon = { Icon(Icons.Outlined.LinkOff, contentDescription = null) },
            title = { Text(stringResource(R.string.forget_title, hostName)) },
            text = { Text(stringResource(R.string.forget_body)) },
            confirmButton = {
                TextButton(onClick = {
                    confirm = false
                    onUnpair()
                }) { Text(stringResource(R.string.forget)) }
            },
            dismissButton = {
                TextButton(onClick = { confirm = false }) { Text(stringResource(R.string.cancel)) }
            },
        )
    }
}

/** Page 0 shows every workspace; page i + 1 shows workspace i. */
@Composable
private fun DesktopContent(state: DesktopState, icons: Map<ULong, ImageBitmap>, onOpen: (RemoteWindow) -> Unit) {
    var query by rememberSaveable { mutableStateOf("") }
    val pages = state.workspaces.size + 1
    val pager = rememberPagerState(initialPage = state.currentWorkspace.toInt() + 1) { pages }
    val scope = rememberCoroutineScope()

    var followedDesktop by rememberSaveable { mutableStateOf(false) }
    LaunchedEffect(state.currentWorkspace) {
        if (!followedDesktop) {
            pager.scrollToPage((state.currentWorkspace.toInt() + 1).coerceIn(0, pages - 1))
            followedDesktop = true
        }
    }

    val matches: (RemoteWindow) -> Boolean = { w ->
        query.isBlank() || w.title.contains(query, ignoreCase = true) || w.appId.contains(query, ignoreCase = true)
    }

    Column(Modifier.fillMaxSize()) {
        SearchField(query, onChange = { query = it })
        WorkspaceChips(state, pager.currentPage) { page -> scope.launch { pager.animateScrollToPage(page) } }
        HorizontalPager(state = pager, modifier = Modifier.fillMaxSize(), beyondViewportPageCount = 1) { page ->
            // Stacking order is bottom first; show the most recently raised first.
            val windows = state.windows.asReversed().filter(matches)
            val sticky = windows.filter { it.workspace == null }
            LazyColumn(
                Modifier.fillMaxSize(),
                contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 96.dp),
            ) {
                val sections = if (page == 0) {
                    state.workspaces.map { ws -> ws to windows.filter { it.workspace == ws.index } }
                        .filter { it.second.isNotEmpty() }
                } else {
                    val ws = state.workspaces[page - 1]
                    listOf(ws to windows.filter { it.workspace == ws.index })
                }
                val nothing = sections.all { it.second.isEmpty() } && sticky.isEmpty()
                if (nothing) {
                    item { EmptyState(query) }
                } else {
                    for ((ws, list) in sections) {
                        sectionHeader(ws, list.size, ws.index == state.currentWorkspace, "h${ws.index}")
                        if (list.isEmpty()) {
                            item(key = "e${ws.index}") { EmptyState(query) }
                        }
                        windowGroup(list, state.activeWindow, icons, onOpen, "w${ws.index}")
                    }
                    if (sticky.isNotEmpty()) {
                        sectionHeader(null, sticky.size, false, "hs")
                        windowGroup(sticky, state.activeWindow, icons, onOpen, "s")
                    }
                }
            }
        }
    }
}

@Composable
private fun workspaceLabel(ws: RemoteWorkspace): String =
    if (ws.name.all { it.isDigit() }) stringResource(R.string.workspace_n, ws.name) else ws.name

@Composable
internal fun SearchField(query: String, onChange: (String) -> Unit, hint: String = stringResource(R.string.search_hint)) {
    Surface(
        shape = CircleShape,
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        modifier = Modifier
            .padding(horizontal = 16.dp, vertical = 4.dp)
            .fillMaxWidth()
            .height(56.dp),
    ) {
        Row(Modifier.padding(horizontal = 16.dp), verticalAlignment = Alignment.CenterVertically) {
            Icon(Icons.Outlined.Search, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
            Box(Modifier.weight(1f).padding(horizontal = 16.dp)) {
                if (query.isEmpty()) {
                    Text(
                        hint,
                        style = MaterialTheme.typography.bodyLarge,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                BasicTextField(
                    value = query,
                    onValueChange = onChange,
                    singleLine = true,
                    textStyle = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onSurface),
                    cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            if (query.isNotEmpty()) {
                IconButton(onClick = { onChange("") }) {
                    Icon(Icons.Outlined.Close, contentDescription = null)
                }
            }
        }
    }
}

@Composable
private fun WorkspaceChips(state: DesktopState, page: Int, onSelect: (Int) -> Unit) {
    Row(
        Modifier
            .horizontalScroll(rememberScrollState())
            .padding(horizontal = 16.dp, vertical = 8.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Chip(stringResource(R.string.filter_all), page == 0, onScreen = false) { onSelect(0) }
        state.workspaces.forEachIndexed { i, ws ->
            Chip(
                label = workspaceLabel(ws),
                selected = page == i + 1,
                onScreen = ws.index == state.currentWorkspace,
            ) { onSelect(i + 1) }
        }
    }
}

@Composable
private fun Chip(label: String, selected: Boolean, onScreen: Boolean, onClick: () -> Unit) {
    FilterChip(
        selected = selected,
        onClick = onClick,
        label = { Text(label) },
        leadingIcon = if (onScreen) {
            { Icon(Icons.Outlined.DesktopWindows, contentDescription = null, modifier = Modifier.size(FilterChipDefaults.IconSize)) }
        } else {
            null
        },
    )
}

private fun LazyListScope.sectionHeader(workspace: RemoteWorkspace?, count: Int, onScreen: Boolean, key: String) {
    item(key = key) {
        Row(
            Modifier.padding(start = 16.dp, top = 20.dp, bottom = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                workspace?.let { workspaceLabel(it) } ?: stringResource(R.string.all_workspaces),
                style = MaterialTheme.typography.titleSmall,
                color = MaterialTheme.colorScheme.primary,
            )
            val details = buildList {
                if (count > 0) add(pluralStringResource(R.plurals.window_count, count, count))
                if (onScreen) add(stringResource(R.string.workspace_current))
            }
            if (details.isNotEmpty()) {
                Text(
                    details.joinToString(" · ", prefix = " · "),
                    style = MaterialTheme.typography.titleSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    }
}

/** Rows of one section share a container: large outer corners, small inner ones. */
private fun LazyListScope.windowGroup(
    windows: List<RemoteWindow>,
    active: ULong?,
    icons: Map<ULong, ImageBitmap>,
    onOpen: (RemoteWindow) -> Unit,
    keyPrefix: String,
) {
    windows.forEachIndexed { i, w ->
        item(key = "$keyPrefix-${w.id}") {
            val outer = 24.dp
            val inner = 4.dp
            val shape = RoundedCornerShape(
                topStart = if (i == 0) outer else inner,
                topEnd = if (i == 0) outer else inner,
                bottomStart = if (i == windows.lastIndex) outer else inner,
                bottomEnd = if (i == windows.lastIndex) outer else inner,
            )
            WindowRow(w, w.id == active, icons[w.id], shape, Modifier.animateItem()) { onOpen(w) }
            if (i != windows.lastIndex) Spacer(Modifier.height(2.dp))
        }
    }
}

@Composable
private fun WindowRow(
    w: RemoteWindow,
    focused: Boolean,
    icon: ImageBitmap?,
    shape: RoundedCornerShape,
    modifier: Modifier,
    onClick: () -> Unit,
) {
    ListItem(
        modifier = modifier.clip(shape).clickable(onClick = onClick),
        colors = ListItemDefaults.colors(
            containerColor = if (focused) {
                MaterialTheme.colorScheme.secondaryContainer
            } else {
                MaterialTheme.colorScheme.surfaceContainer
            },
        ),
        leadingContent = { AppIcon(icon) },
        headlineContent = { Text(w.title, maxLines = 1, overflow = TextOverflow.Ellipsis) },
        supportingContent = {
            Text(
                appName(w.appId).let { if (focused) "$it · ${stringResource(R.string.focused)}" else it },
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        },
    )
}

@Composable
internal fun AppIcon(icon: ImageBitmap?) {
    if (icon != null) {
        Image(icon, contentDescription = null, modifier = Modifier.size(40.dp))
    } else {
        Box(
            Modifier
                .size(40.dp)
                .background(MaterialTheme.colorScheme.tertiaryContainer, RoundedCornerShape(12.dp)),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                Icons.Outlined.WebAsset,
                contentDescription = null,
                tint = MaterialTheme.colorScheme.onTertiaryContainer,
                modifier = Modifier.size(22.dp),
            )
        }
    }
}

@Composable
private fun EmptyState(query: String) {
    Column(
        Modifier
            .fillMaxWidth()
            .padding(vertical = 64.dp, horizontal = 32.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Box(
            Modifier.size(64.dp).background(MaterialTheme.colorScheme.surfaceContainerHigh, CircleShape),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                if (query.isBlank()) Icons.Outlined.DesktopWindows else Icons.Outlined.SearchOff,
                contentDescription = null,
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        Spacer(Modifier.height(16.dp))
        Text(
            if (query.isBlank()) stringResource(R.string.empty_workspace_title) else stringResource(R.string.no_results, query),
            style = MaterialTheme.typography.titleMedium,
        )
        if (query.isBlank()) {
            Spacer(Modifier.width(4.dp).height(4.dp))
            Text(
                stringResource(R.string.empty_workspace_body),
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}


private val knownApps = mapOf(
    "google-chrome" to "Google Chrome",
    "firefox-esr" to "Firefox",
    "firefox" to "Firefox",
    "code" to "Visual Studio Code",
    "xfce4-terminal" to "Terminal",
    "thunar" to "Files",
)

/** WM_CLASS values like "Google-chrome" or "xfce4-taskmanager" read as product names. */
internal fun appName(appId: String): String =
    knownApps[appId.lowercase()] ?: appId
        .split('-', '_', '.')
        .filter { it.isNotEmpty() && it.lowercase() !in setOf("xfce4", "org", "com") }
        .joinToString(" ") { part -> part.replaceFirstChar { it.uppercase() } }
        .ifEmpty { appId }

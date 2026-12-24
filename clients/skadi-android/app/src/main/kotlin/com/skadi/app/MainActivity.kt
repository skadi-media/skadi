package com.skadi.app

import androidx.activity.compose.PredictiveBackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.ExperimentalSharedTransitionApi
import androidx.compose.animation.SharedTransitionLayout
import androidx.compose.animation.core.SeekableTransitionState
import androidx.compose.animation.core.rememberTransition
import androidx.compose.animation.expandVertically
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import com.skadi.core.navChange
import kotlin.coroutines.cancellation.CancellationException
import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import kotlinx.coroutines.launch
import androidx.lifecycle.lifecycleScope
import android.content.Intent
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Headphones
import androidx.compose.material.icons.filled.Home
import androidx.compose.material.icons.filled.Movie
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Tv
import androidx.compose.material.icons.outlined.Headphones
import androidx.compose.material.icons.outlined.Home
import androidx.compose.material.icons.outlined.Movie
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material.icons.outlined.Tv
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationBarItemDefaults
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.produceState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import com.skadi.core.NavEntry
import com.skadi.core.NavState
import com.skadi.core.OfflineVideoStore
import com.skadi.core.SkadiApi
import com.skadi.core.VideoProgress
import com.skadi.core.WatchRecord

class MainActivity : ComponentActivity() {
    // API 33+: the media notification (lockscreen controls!) is suppressed
    // until POST_NOTIFICATIONS is granted (review pass 2, A5).
    private val askNotif =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) {}

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            askNotif.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
        pairFromLink(intent)
        // PiP actions (SKADI-T-0665): play/pause and ±10 s, sent by the system
        // as broadcasts to this app only.
        androidx.core.content.ContextCompat.registerReceiver(
            this,
            pipReceiver,
            android.content.IntentFilter(Pip.ACTION),
            androidx.core.content.ContextCompat.RECEIVER_NOT_EXPORTED,
        )
        setContent {
            // The stored theme (SKADI-T-0721). Nothing is drawn until DataStore
            // answers, so a stored Light never opens as Dark for a frame; Root
            // waits on the same read for the server anyway.
            val theme by Settings.theme(applicationContext).collectAsState(initial = null)
            theme?.let { SkadiTheme(it) { Root() } }
        }
    }

    private val pipReceiver = object : android.content.BroadcastReceiver() {
        override fun onReceive(context: android.content.Context, intent: Intent) {
            Pip.handle(intent.getIntExtra(Pip.EXTRA, 0))
            Pip.update(this@MainActivity)
        }
    }

    override fun onDestroy() {
        runCatching { unregisterReceiver(pipReceiver) }
        super.onDestroy()
    }

    /** Leaving while a video is on screen shrinks it into a PiP window (SKADI-T-0665). */
    override fun onUserLeaveHint() {
        super.onUserLeaveHint()
        if (Pip.video != null && !isInPictureInPictureMode) {
            runCatching { enterPictureInPictureMode(Pip.params(this)) }
        }
    }

    override fun onPictureInPictureModeChanged(
        isInPictureInPictureMode: Boolean,
        newConfig: android.content.res.Configuration,
    ) {
        super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
        Pip.inPip = isInPictureInPictureMode
        // Leaving PiP with the activity not back in front means the window was
        // closed, not expanded: stop the film and keep its place.
        if (!isInPictureInPictureMode &&
            !lifecycle.currentState.isAtLeast(androidx.lifecycle.Lifecycle.State.STARTED)
        ) {
            Pip.video?.onDismissed?.invoke()
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        pairFromLink(intent)
    }

    /**
     * A tapped `skadi://pair?host=&token=` link (SKADI-T-0616): the same payload
     * as the pairing QR, delivered by any message instead of a camera. Saving
     * the server re-pairs the phone as that member; `Root` observes the store
     * and redraws. Links without a host are ignored.
     */
    private fun pairFromLink(intent: Intent?) {
        val uri = intent?.data ?: return
        if (uri.scheme != "skadi" || uri.host != "pair") return
        val host = uri.getQueryParameter("host")?.trim().orEmpty()
        val token = uri.getQueryParameter("token")?.trim().orEmpty()
        if (host.isEmpty()) return
        val baseUrl = if (host.contains("://")) host else "http://$host"
        intent.data = null
        lifecycleScope.launch {
            runCatching { Settings.save(applicationContext, baseUrl, token) }
                .onSuccess { android.util.Log.i("skadi", "paired from link: $baseUrl") }
                .onFailure { android.util.Log.w("skadi", "pair from link failed: $it") }
        }
    }
}

/**
 * The three libraries, as tabs (SKADI-T-0577).
 *
 * Audiobooks used to *be* the app, with Movies and TV as text buttons in its
 * header that opened sub-screens ending in "Done". Three equal libraries were
 * presented as one library and two side doors. A bottom navigation bar is what
 * Material specifies for three to five top-level destinations, and it is what
 * every other media app on the phone does, so the model needs no learning.
 *
 * Five places since SKADI-T-0824: Home, the three libraries and Search.
 */
private enum class Tab(val label: String, val icon: ImageVector, val outline: ImageVector) {
    // Home first and default (SKADI-T-0578): the app opens on what you were in
    // the middle of, not on a list of everything.
    Home("Home", Icons.Filled.Home, Icons.Outlined.Home),
    Movies("Movies", Icons.Filled.Movie, Icons.Outlined.Movie),
    Tv("TV", Icons.Filled.Tv, Icons.Outlined.Tv),
    // "Books", not "Audiobooks": the long label does not fit a fifth of the bar.
    Audiobooks("Books", Icons.Filled.Headphones, Icons.Outlined.Headphones),
    // One search over the whole library, and the way to add a title
    // (SKADI-T-0824). It replaced the New tab and the Add item: six items
    // needed 10 sp labels. New is a shelf on Home.
    Search("Search", Icons.Filled.Search, Icons.Outlined.Search),
}

@Composable
fun Root() {
    val context = LocalContext.current
    // Three states, not two: "not read yet" used to be indistinguishable from
    // "not paired", so every launch flashed the pairing screen and started an
    // mDNS search before DataStore had answered.
    val server by produceState<Loaded?>(initialValue = null) {
        Settings.server(context).collect {
            android.util.Log.i("skadi", "server store: ${it?.baseUrl ?: "none"}")
            value = Loaded(it)
        }
    }

    // Who holds the phone (SKADI-T-0614): the cached role draws the right bar
    // on a cold start; `/me` refreshes it on every foreground (and every 15
    // minutes while open) so a role change on the server lands without a
    // re-pair. No cached role means a pairing older than roles: the operator.
    val cachedRole by Settings.role(context).collectAsState(initial = null)
    val role = cachedRole ?: "admin"

    Surface(modifier = Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
        when (val s = server?.server) {
            null -> if (server != null) PairingScreen(onPaired = {})
            else -> {
                val me = remember(s.baseUrl, s.token) { SkadiApi(s.baseUrl, s.token) }
                PollEffect(key = s.token, baseMs = 15 * 60 * 1000L) {
                    runCatching { me.me() }
                        .onSuccess { Settings.saveRole(context, it.role) }
                        .onFailure {
                            // Revoked server-side (or the password changed):
                            // drop the credential, which puts `Root` back on
                            // the login screen. Any other failure is the
                            // network and must NOT sign anyone out
                            // (SKADI-T-0622).
                            if (it is com.skadi.core.SessionExpiredException) {
                                android.util.Log.i("skadi", "signed out by the server")
                                // The next sign-in can be a different member's.
                                VideoSync.forget(context)
                                Settings.clear(context)
                            } else {
                                android.util.Log.w("skadi", "/me failed: $it")
                            }
                        }
                }
                CompositionLocalProvider(LocalRole provides role) {
                    Paired(baseUrl = s.baseUrl, token = s.token)
                }
            }
        }
    }
}

private class Loaded(val server: Settings.Server?)

@OptIn(ExperimentalSharedTransitionApi::class)
@Composable
private fun Paired(baseUrl: String, token: String) {
    val context = LocalContext.current
    val admin = isAdmin()
    // Unpair (Books → ⋮ → Unpair) used to be wired to nothing (SKADI-T-0616):
    // the confirm dialog closed and the phone stayed paired, so a wrong pairing
    // meant a reinstall. Clearing the store sends `Root` back to the pairing
    // screen; a tapped pairing link re-pairs without that, by overwriting.
    val unpairScope = rememberCoroutineScope()
    val unpair: () -> Unit = {
        unpairScope.launch {
            // The video progress is the member's, not the phone's
            // (SKADI-T-0817): send what is unsent, then delete it.
            VideoSync.signOut(context.applicationContext)
            Settings.clear(context.applicationContext)
        }
    }
    // The member's video progress, from every device (SKADI-T-0817): on each
    // foreground, every five minutes while open, and when the network is back.
    PollEffect(key = token, baseMs = 5 * 60 * 1000L) {
        VideoSync.attach(baseUrl, token)
        VideoSync.syncNow(context)
    }
    SyncWhenOnline()
    // The same four for everyone now (SKADI-T-0627): Downloads was a fifth tab
    // that only the operator saw, which pushed the bar to six items with Add
    // and clipped the labels. It is a status row on Home instead — the place
    // that already answers "what is happening right now".
    val tabs = Tab.entries
    // Where the app is (SKADI-T-0825): the tab, and each tab's stack of
    // opened screens. It was a pile of flags checked in a fixed order, and a
    // title opened from New, Home or Wanted switched the tab, so Back went
    // to that library's wall. Now a screen opens on top of the screen you
    // are on. The players are not on the stack: see `playingVideo`.
    var nav by rememberSaveable(stateSaver = NavSaver) { mutableStateOf(NavState.start(Tab.Home.name)) }
    val tab = Tab.entries.firstOrNull { it.name == nav.tab } ?: Tab.Home
    var playingFid by rememberSaveable { mutableStateOf<String?>(null) }
    var changingPassword by rememberSaveable { mutableStateOf(false) }
    // A narrator tapped on a book that a different screen opened: the Books
    // tab shows the search (SKADI-T-0604).
    var booksQuery by remember { mutableStateOf<String?>(null) }
    // Video is a separate destination, not a mode of the audio player
    // (SKADI-T-0575): it wants a surface, landscape and its own ExoPlayer, none
    // of which the audiobook MediaSession does. (url, title, progressKey) — a
    // Triple because `rememberSaveable` stores it directly.
    var playingVideo by rememberSaveable { mutableStateOf<Triple<String, String, String>?>(null) }
    // Created HERE, above the overlays' early returns: it used to be created
    // below them, so while a video played the holder itself left composition
    // and every tab's state with it — back from the player landed on the show
    // list instead of the episode you came from (SKADI-T-0586).
    val tabState = rememberSaveableStateHolder()
    // Every change of place goes through here: a screen that left the stack
    // loses its kept state, and a tab that was asked to start again loses
    // the state of its first screen.
    val go: (NavState) -> Unit = { next ->
        val kept = next.entries.map { it.id }.toSet()
        nav.entries.filter { it.id !in kept }.forEach { tabState.removeState(entryKey(it)) }
        tabs.forEach { t ->
            val was = nav.generation(t.name)
            if (next.generation(t.name) != was) tabState.removeState(rootKey(t.name, was))
        }
        nav = next
    }
    val back: () -> Unit = { nav.back()?.let(go) }
    val openSettings = { go(nav.open("settings")) }
    val openSeries: (String, Int?) -> Unit = { sid, season ->
        go(nav.open("series", sid, (season ?: 1).toString()))
    }
    // A film, a show or a book from New (SKADI-T-0746).
    val openImport: (String, String, Int?) -> Unit = { kind, id, season ->
        when (kind) {
            "series" -> openSeries(id, season)
            "audiobook" -> go(nav.open("book", id))
            else -> go(nav.open("movie", id))
        }
    }
    val playVideo: (String, String, String) -> Unit = { url, title, key -> playingVideo = Triple(url, title, key) }

    // What follows the episode being watched, resolved from the series once
    // per video (SKADI-T-0585): the Next button in the player, and where the
    // player goes when the file ends. Movies resolve to nothing.
    val api = remember(baseUrl, token) { SkadiApi(baseUrl, token) }
    var nextUp by remember { mutableStateOf<NextUp?>(null) }
    // Downloaded films and episodes (SKADI-T-0637): every Play goes through
    // here, so whichever screen asked, a copy on the phone plays from the phone.
    val videoStore = remember { OfflineVideoStore(context.filesDir) }
    LaunchedEffect(playingVideo?.third) {
        nextUp = null
        val key = playingVideo?.third ?: return@LaunchedEffect
        nextUp = resolveNext(api, key, videoStore) { hasNetwork(context) }
    }

    // Full-screen overlays, innermost first. Each owns its own BackHandler so
    // the system back gesture closes it instead of leaving the app — before
    // this there was no BackHandler anywhere, and back from Movies quit
    // (SKADI-T-0577).
    playingVideo?.let { (url, title, progressKey) ->
        BackHandler { playingVideo = null }
        val offline = remember(progressKey) { videoStore.meta(progressKey) }
        // Keyed by url: the player is `remember`ed inside, so advancing to the
        // next episode must be a fresh instance, not the old player with a
        // new title over it.
        androidx.compose.runtime.key(url) {
            VideoPlayerScreen(
                url = offline?.let { localVideoUri(videoStore, it.key) } ?: url,
                title = title,
                progressKey = progressKey,
                offline = offline,
                offlineStore = videoStore,
                onBack = { playingVideo = null },
                nextLabel = nextUp?.label,
                onNext = nextUp?.let { n ->
                    {
                        VideoProgress(context).start(n.record)
                        playingVideo = n.target
                    }
                },
            )
        }
        return
    }
    playingFid?.let { fid ->
        BackHandler { playingFid = null }
        PlayerScreen(fid = fid, onBack = { playingFid = null })
        return
    }
    if (changingPassword) {
        PasswordDialog(
            api = remember(baseUrl, token) { SkadiApi(baseUrl, token) },
            onDismiss = { changingPassword = false },
        )
    }

    // The display follows the stack through one transition (SKADI-T-0827).
    // It is seekable: the system back gesture moves it by hand, which is
    // the preview of the screen below.
    val motionOn = rememberMotionOn()
    val shown = nav.shown
    val seek = remember { SeekableTransitionState(shown) }
    val transition = rememberTransition(seek, label = "screen")
    val motionScope = rememberCoroutineScope()
    LaunchedEffect(shown) {
        if (seek.currentState != shown || seek.targetState != shown) seek.animateTo(shown)
    }
    // Back closes the top screen of the stack. It is declared before the
    // screens: a screen's own BackHandler (an open episode, a collection)
    // is composed later, so it runs first.
    PredictiveBackHandler(enabled = nav.top != null) { progress ->
        val below = nav.back()?.shown
        try {
            progress.collect { event ->
                if (motionOn && below != null) seek.seekTo(event.progress * BACK_PREVIEW, targetState = below)
            }
            back()
        } catch (e: CancellationException) {
            // The gesture was let go before the edge: the screen stays.
            motionScope.launch { seek.animateTo(nav.shown) }
            throw e
        }
    }

    // The screens that take the whole display have no tab bar.
    val full = shown.entry?.dest in FULL_SCREEN
    SharedTransitionLayout {
        CompositionLocalProvider(LocalSharedScope provides this) {
            Scaffold(
                containerColor = MaterialTheme.colorScheme.background,
                bottomBar = {
                    AnimatedVisibility(visible = !full, enter = expandVertically(), exit = shrinkVertically()) {
                        Column {
                            // Docked above the tabs, full width: the now-playing strip is
                            // part of the app's frame, not a card floating over a list.
                            MiniPlayerBar(onOpen = { playingFid = it })
                            NavigationBar(containerColor = MaterialTheme.colorScheme.surfaceContainer) {
                                tabs.forEach { t ->
                                    val selected = t == tab
                                    NavigationBarItem(
                                        selected = selected,
                                        // The selected tab again: back to its first screen.
                                        onClick = { go(nav.select(t.name)) },
                                        icon = { Icon(if (selected) t.icon else t.outline, contentDescription = null) },
                                        // Five places: the label has the default size and stays on one line.
                                        label = { Text(t.label, maxLines = 1, softWrap = false) },
                                        colors = NavigationBarItemDefaults.colors(
                                            selectedIconColor = MaterialTheme.colorScheme.onSecondaryContainer,
                                            selectedTextColor = MaterialTheme.colorScheme.onBackground,
                                            indicatorColor = MaterialTheme.colorScheme.secondaryContainer,
                                            unselectedIconColor = MaterialTheme.colorScheme.onSurfaceVariant,
                                            unselectedTextColor = MaterialTheme.colorScheme.onSurfaceVariant,
                                        ),
                                    )
                                }
                            }
                        }
                    }
                },
            ) { inset ->
                transition.AnimatedContent(
                    modifier = Modifier.fillMaxSize().padding(inset),
                    transitionSpec = { screenTransform(navChange(initialState, targetState), motionOn) },
                    // Each screen keeps its own state (query, season, scroll
                    // position) under its own key, so a tab is as you left it
                    // and a screen below the top one is as you left it.
                    contentKey = { it.entry?.let(::entryKey) ?: rootKey(it.tab, it.generation) },
                ) { screen ->
                    val key = screen.entry?.let(::entryKey) ?: rootKey(screen.tab, screen.generation)
                    CompositionLocalProvider(LocalOpenSettings provides openSettings, LocalScreenScope provides this) {
                        // Its own ground: a screen that slides is not seen through.
                        Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)) {
                            tabState.SaveableStateProvider(key) {
                                val entry = screen.entry
                                when (entry?.dest) {
                                    "settings" -> SettingsScreen(onBack = back)
                                    "storage" -> StorageScreen(onBack = back)
                                    "server" -> ServerScreen(baseUrl = baseUrl, token = token, onBack = back)
                                    "downloads" -> DownloadsScreen(
                                        baseUrl = baseUrl,
                                        token = token,
                                        onWanted = { go(nav.open("wanted")) },
                                        onServer = { go(nav.open("server")) },
                                    )
                                    "wanted" -> WantedScreen(baseUrl = baseUrl, token = token, onBack = back, onOpenSeries = openSeries)
                                    "add" -> AddMediaScreen(
                                        baseUrl = baseUrl,
                                        token = token,
                                        initial = runCatching { AddKind.valueOf(entry.arg(0).orEmpty()) }.getOrDefault(AddKind.Movies),
                                        onBack = back,
                                    )
                                    // A title's page, on top of the screen that opened it.
                                    "movie" -> MoviesScreen(
                                        baseUrl = baseUrl,
                                        token = token,
                                        onPlay = playVideo,
                                        pinned = entry.arg(0).orEmpty(),
                                        onClose = back,
                                    )
                                    "series" -> SeriesDetailScreen(
                                        api = api,
                                        seriesId = entry.arg(0).orEmpty(),
                                        initialSeason = entry.arg(1)?.toIntOrNull(),
                                        onPlay = playVideo,
                                        onBack = back,
                                    )
                                    "book" -> LibraryScreen(
                                        baseUrl = baseUrl,
                                        token = token,
                                        onPlay = { playingFid = it },
                                        pinned = entry.arg(0).orEmpty(),
                                        onClose = back,
                                        onNarrator = { name ->
                                            booksQuery = name
                                            // The first screen of Books, whatever was open there.
                                            val books = Tab.Audiobooks.name
                                            val there = if (nav.tab == books) nav else nav.select(books)
                                            go(if (there.top != null || nav.tab == books) there.select(books) else there)
                                        },
                                    )
                                    // The New list, from Home's shelf.
                                    "new" -> NewScreen(baseUrl = baseUrl, token = token, onOpen = openImport, onBack = back)
                                    else -> when (Tab.entries.firstOrNull { it.name == screen.tab } ?: Tab.Home) {
                                        Tab.Home -> HomeScreen(
                                            baseUrl = baseUrl,
                                            token = token,
                                            isAdmin = admin,
                                            onOpenDownloads = { go(nav.open("downloads")) },
                                            onManageStorage = { go(nav.open("storage")) },
                                            onChangePassword = { changingPassword = true },
                                            onSignOut = unpair,
                                            onPlayVideo = playVideo,
                                            onPlayBook = { playingFid = it },
                                            onOpenSeries = { sid, season -> openSeries(sid, season) },
                                            onOpenNew = { go(nav.open("new")) },
                                            onOpenImport = openImport,
                                        )
                                        Tab.Audiobooks -> LibraryScreen(
                                            baseUrl = baseUrl,
                                            token = token,
                                            onPlay = { playingFid = it },
                                            queryRequest = booksQuery,
                                            onQueryConsumed = { booksQuery = null },
                                            onOpenBook = { go(nav.open("book", it)) },
                                        )
                                        Tab.Movies -> MoviesScreen(
                                            baseUrl = baseUrl,
                                            token = token,
                                            onPlay = playVideo,
                                            onOpenMovie = { go(nav.open("movie", it)) },
                                        )
                                        Tab.Tv -> TvScreen(
                                            baseUrl = baseUrl,
                                            token = token,
                                            onPlay = playVideo,
                                            onOpenSeries = { go(nav.open("series", it)) },
                                        )
                                        Tab.Search -> SearchScreen(
                                            baseUrl = baseUrl,
                                            token = token,
                                            onOpen = { kind, id ->
                                                when (kind) {
                                                    "series" -> openSeries(id, null)
                                                    "book" -> go(nav.open("book", id))
                                                    else -> go(nav.open("movie", id))
                                                }
                                            },
                                            onPlayVideo = playVideo,
                                            onPlayBook = { playingFid = it },
                                            onAddMedia = { go(nav.open("add", AddKind.Movies.name)) },
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/** How far the back gesture moves the change to the screen below: enough
 *  to see that screen, and the gesture's end does the rest. */
private const val BACK_PREVIEW = 0.6f

/** The screens of the stack that take the whole display, with no tab bar. */
private val FULL_SCREEN = setOf("settings", "storage", "server", "downloads", "wanted", "add")

/** The key of a stack entry's kept state. */
private fun entryKey(e: NavEntry) = "entry:${e.id}"

/** The key of the kept state of a tab's first screen. */
private fun rootKey(tab: String, generation: Int) = "tab:$tab:$generation"

/** [NavState] through rotation and process death. A saved tab that this
 *  build does not have starts at Home. */
private val NavSaver = androidx.compose.runtime.saveable.Saver<NavState, ArrayList<String>>(
    save = { it.encode() },
    restore = { saved ->
        NavState.decode(saved, Tab.Home.name).takeIf { s -> Tab.entries.any { it.name == s.tab } }
            ?: NavState.start(Tab.Home.name)
    },
)

/** The episode after the one being watched: what to play, and how Home should record it. */
private class NextUp(val target: Triple<String, String, String>, val label: String, val record: WatchRecord)

/**
 * Resolve the next playable episode for a video progress key, or `null` for
 * a movie, the last episode, or a series that cannot be fetched. Same rule as
 * Home's Up next: broadcast order, specials skipped, only what is on disk.
 */
private suspend fun resolveNext(
    api: SkadiApi,
    key: String,
    store: OfflineVideoStore,
    online: () -> Boolean,
): NextUp? {
    val parts = key.split(':')
    if (parts.size != 3 || parts[0] != "episode") return null
    val (sid, eid) = parts[1] to parts[2]
    // With no server to ask, the next episode is the next one on the phone
    // (SKADI-T-0637): same order, only what is downloaded.
    val onPhone = {
        val here = store.meta(key)
        val downloaded = store.list()
        here?.let { h ->
            com.skadi.core.nextDownloadedEpisode(downloaded, sid, h.season ?: 0, h.number ?: 0)
        }?.let { n ->
            NextUp(
                target = Triple(api.episodeVideoUrl(sid, n.itemId), n.playerTitle, n.key),
                label = n.subtitle?.substringBefore(" · ") ?: "",
                record = n.watchRecord(),
            )
        }
    }
    val series = LibraryCache.seriesDetail[sid]
        ?: runCatching { api.series(sid) }.getOrNull()?.also { LibraryCache.seriesDetail[sid] = it }
        ?: return kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) { onPhone() }
    val current = series.episodes.firstOrNull { it.id == eid } ?: return null
    val next = nextEpisode(series.episodes, current.season, current.number) ?: return null
    val nextKey = "episode:$sid:${next.id}"
    // The show came from the cache but the phone is offline, and the next
    // episode is not on it: offer the next one that is.
    if (!online() && !store.isDownloaded(nextKey)) {
        return kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) { onPhone() }
    }
    return NextUp(
        target = Triple(api.episodeVideoUrl(sid, next.id), "${series.title} · ${next.code}", nextKey),
        label = next.code,
        record = WatchRecord(
            key = nextKey, kind = "episode", parentId = sid, itemId = next.id,
            title = series.title,
            subtitle = listOfNotNull(next.code, next.title).joinToString(" · "),
            posterUrl = series.poster_url, season = next.season, number = next.number,
        ),
    )
}

/** Is there any network at all? Not whether the server answers: just whether to try. */
private fun hasNetwork(context: android.content.Context): Boolean {
    val cm = context.getSystemService(android.net.ConnectivityManager::class.java) ?: return true
    val caps = cm.getNetworkCapabilities(cm.activeNetwork) ?: return false
    return caps.hasCapability(android.net.NetworkCapabilities.NET_CAPABILITY_INTERNET)
}

package com.skadi.app

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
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
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import coil.compose.AsyncImage
import com.skadi.core.OfflineStore
import com.skadi.core.OfflineVideo
import com.skadi.core.OfflineVideoStore
import com.skadi.core.SearchEntry
import com.skadi.core.SkadiApi
import com.skadi.core.VideoProgress
import com.skadi.core.offlineSearchEntries
import com.skadi.core.searchEntries
import com.skadi.core.searchLibrary
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** The most catalog hits of one kind under the library's results. The full
 *  Add screen has the rest. */
private const val CATALOG_HITS_PER_KIND = 5

/**
 * The Search tab (SKADI-T-0824): one field over films, shows and audiobooks.
 *
 * The library's titles come first, from the lists the three library tabs
 * load. The server gives each member the titles that the household policy
 * allows, so a kid finds only those. For a contributor or an admin, titles
 * that are not in the library follow, each with Add; the full Add screen is
 * one tap from there.
 *
 * With no connection the list is what is on the phone, and a tap plays it.
 */
@Composable
fun SearchScreen(
    baseUrl: String,
    token: String,
    /** Open the page of a library title: (`movie` | `series` | `book`, id). */
    onOpen: (kind: String, id: String) -> Unit,
    onPlayVideo: (url: String, title: String, progressKey: String) -> Unit,
    onPlayBook: (fid: String) -> Unit,
    /** Open the full Add screen. */
    onAddMedia: () -> Unit,
) {
    val api = remember(baseUrl, token) { SkadiApi(baseUrl, token) }
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val snackbar = remember { SnackbarHostState() }
    val canAdd = canContribute()
    val progress = remember { VideoProgress(context) }
    val bookStore = remember { OfflineStore(context.filesDir) }
    val videoStore = remember { OfflineVideoStore(context.filesDir) }

    var query by rememberSaveable { mutableStateOf("") }
    // The library's lists, from what the tabs loaded until the answer is in.
    var library by remember {
        mutableStateOf(searchEntries(LibraryCache.movies.orEmpty(), LibraryCache.series.orEmpty(), emptyList()))
    }
    var onPhone by remember { mutableStateOf<List<SearchEntry>>(emptyList()) }
    var videos by remember { mutableStateOf<Map<String, OfflineVideo>>(emptyMap()) }
    var online by remember { mutableStateOf(true) }
    var loaded by remember { mutableStateOf(false) }
    // Provider ids of the library's titles, to leave them out of the catalog hits.
    var ownedTmdb by remember { mutableStateOf(setOf<Long>()) }
    var ownedTvdb by remember { mutableStateOf(setOf<Long>()) }
    var ownedAsin by remember { mutableStateOf(setOf<String>()) }

    // Read when the tab opens, and again while it shows: each 10 seconds
    // with no connection, so the library is back when the connection is,
    // and each 5 minutes with one.
    PollEffect(key = api to online, baseMs = if (online) 5 * 60 * 1000L else 10_000L) {
        val (ms, ss, bs) = coroutineScope {
            val m = async { runCatching { api.listAllMovies() } }
            val s = async { runCatching { api.listAllSeries() } }
            val b = async { runCatching { api.listBooks() } }
            Triple(m.await(), s.await(), b.await())
        }
        ms.onSuccess { LibraryCache.movies = it }
        ss.onSuccess { LibraryCache.series = it }
        online = ms.isSuccess || ss.isSuccess || bs.isSuccess
        if (online) {
            val movies = ms.getOrNull() ?: LibraryCache.movies.orEmpty()
            val series = ss.getOrNull() ?: LibraryCache.series.orEmpty()
            val books = bs.getOrNull().orEmpty()
            library = searchEntries(movies, series, books)
            ownedTmdb = movies.mapNotNull { it.external_ids?.tmdb }.toSet()
            ownedTvdb = series.mapNotNull { it.external_ids?.tvdb }.toSet()
            ownedAsin = books.mapNotNull { it.external_ids?.asin ?: it.asin }.toSet()
        } else {
            val (vs, obs) = withContext(Dispatchers.IO) { videoStore.list() to bookStore.list() }
            videos = vs.associateBy { it.key }
            onPhone = offlineSearchEntries(vs, obs)
        }
        loaded = true
    }

    val q = query.trim()
    val found = remember(q, library, onPhone, online) { searchLibrary(if (online) library else onPhone, q) }

    // Titles that are not in the library: the three catalogs, after a pause
    // in typing. Only for an account that can add.
    var hits by remember { mutableStateOf<List<MediaHit>>(emptyList()) }
    var looking by remember { mutableStateOf(false) }
    var added by remember { mutableStateOf(setOf<String>()) }
    var profile by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(api, canAdd) {
        if (canAdd) runCatching { api.listProfiles() }.onSuccess { profile = it.firstOrNull()?.id }
    }
    LaunchedEffect(q, canAdd, online, ownedTmdb, ownedTvdb, ownedAsin) {
        if (!canAdd || !online || q.length < 2) { hits = emptyList(); looking = false; return@LaunchedEffect }
        looking = true
        delay(400)
        hits = coroutineScope {
            val m = async {
                runCatching { api.lookupMovies(q) }.getOrDefault(emptyList())
                    .filter { it.tmdb_id !in ownedTmdb }.take(CATALOG_HITS_PER_KIND).map { h ->
                        MediaHit(
                            key = "tmdb:${h.tmdb_id}", title = h.title,
                            subtitle = listOfNotNull("Film", h.year?.toString()).joinToString(" · "),
                            overview = null, art = h.poster_url, owned = false,
                            add = { p -> api.addMovie(h.tmdb_id, p) },
                        )
                    }
            }
            val s = async {
                runCatching { api.lookupSeries(q) }.getOrDefault(emptyList())
                    .filter { it.tvdb_id !in ownedTvdb }.take(CATALOG_HITS_PER_KIND).map { h ->
                        MediaHit(
                            key = "tvdb:${h.tvdb_id}", title = h.title,
                            subtitle = listOfNotNull("Show", h.year?.toString()).joinToString(" · "),
                            overview = null, art = h.poster_url, owned = false,
                            add = { p -> api.addSeries(h.tvdb_id, p) },
                        )
                    }
            }
            val b = async {
                runCatching { api.searchBooks(q) }.getOrDefault(emptyList())
                    .filter { it.asin !in ownedAsin }.take(CATALOG_HITS_PER_KIND).map { h ->
                        MediaHit(
                            key = "asin:${h.asin}", title = h.title,
                            subtitle = listOfNotNull("Audiobook", h.authors.joinToString(", ").ifEmpty { null }).joinToString(" · "),
                            overview = null, art = h.cover_url, owned = false,
                            // The daemon picks the profile of an audiobook itself.
                            add = { _ -> api.addBook(h.asin, null, search = true) },
                        )
                    }
            }
            m.await() + s.await() + b.await()
        }
        looking = false
    }

    val open: (SearchEntry) -> Unit = { e ->
        val key = e.play
        when {
            key == null -> onOpen(e.kind, e.id)
            e.kind == "book" -> onPlayBook(key)
            else -> videos[key]?.let { v ->
                progress.start(v.watchRecord())
                val url = if (v.isMovie) api.movieVideoUrl(v.parentId, v.itemId) else api.episodeVideoUrl(v.parentId, v.itemId)
                onPlayVideo(url, v.playerTitle, v.key)
            }
        }
    }

    val focus = remember { FocusRequester() }
    val keyboard = LocalSoftwareKeyboardController.current
    // The tab opens ready to type. With a query (Back from a title), it does not.
    LaunchedEffect(Unit) { if (query.isEmpty()) runCatching { focus.requestFocus() } }

    Scaffold(
        containerColor = MaterialTheme.colorScheme.background,
        snackbarHost = { SnackbarHost(snackbar) },
    ) { inset ->
        Column(modifier = Modifier.fillMaxSize().padding(inset)) {
            OutlinedTextField(
                value = query,
                onValueChange = { query = it },
                singleLine = true,
                placeholder = { Text(if (online) "Films, shows and audiobooks" else "Downloads on this phone") },
                leadingIcon = { Icon(Icons.Filled.Search, contentDescription = null) },
                trailingIcon = {
                    if (query.isNotEmpty()) {
                        IconButton(onClick = { query = ""; runCatching { focus.requestFocus() } }) {
                            Icon(Icons.Filled.Close, contentDescription = "Clear")
                        }
                    }
                },
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                keyboardActions = KeyboardActions(onSearch = { keyboard?.hide() }),
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 16.dp, end = 16.dp, top = 12.dp, bottom = 8.dp)
                    .focusRequester(focus),
            )
            if (!online) {
                Text(
                    "No connection. Search covers what is on this phone.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
                )
            }
            if (q.isEmpty()) {
                EmptyState(
                    when {
                        !online -> "Type a title to search your downloads."
                        canAdd -> "Type a title. Your library comes first, then titles you can add."
                        else -> "Type a title to search the library."
                    },
                ) {
                    if (canAdd && online) TextButton(onClick = onAddMedia) { Text("Open Add media") }
                }
                return@Column
            }
            // The keyboard covers the end of the list and the tab bar: a scroll
            // of the list puts it away.
            val listState = rememberLazyListState()
            LaunchedEffect(listState.isScrollInProgress) {
                if (listState.isScrollInProgress) keyboard?.hide()
            }
            LazyColumn(state = listState, contentPadding = PaddingValues(bottom = 24.dp)) {
                if (found.isEmpty() && loaded) {
                    item(key = "none") {
                        Text(
                            if (online) "Nothing in the library for “$q”." else "Nothing on this phone for “$q”.",
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            modifier = Modifier.padding(16.dp),
                        )
                    }
                }
                items(found, key = { "lib:${it.kind}:${it.play ?: it.id}" }) { e ->
                    SearchRow(
                        e = e,
                        art = when {
                            e.play == null -> e.art
                            e.kind == "book" -> bookStore.coverFile(e.play!!).takeIf { it.isFile }
                            else -> videoStore.posterFile(e.play!!).takeIf { it.isFile } ?: e.art
                        },
                        onClick = { keyboard?.hide(); open(e) },
                    )
                    HorizontalDivider()
                }
                if (canAdd && online && q.length >= 2) {
                    item(key = "catalog-head") {
                        Row(
                            modifier = Modifier.fillMaxWidth().padding(start = 16.dp, end = 8.dp, top = 20.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text("Not in the library", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                            TextButton(onClick = onAddMedia) { Text("Add media") }
                        }
                    }
                    if (looking && hits.isEmpty()) {
                        item(key = "catalog-busy") {
                            Row(Modifier.fillMaxWidth().padding(16.dp), horizontalArrangement = androidx.compose.foundation.layout.Arrangement.Center) {
                                CircularProgressIndicator(Modifier.width(24.dp).height(24.dp))
                            }
                        }
                    } else if (hits.isEmpty()) {
                        item(key = "catalog-none") {
                            Text(
                                "No more titles found for “$q”.",
                                style = MaterialTheme.typography.bodyMedium,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                modifier = Modifier.padding(16.dp),
                            )
                        }
                    }
                    items(hits, key = { "cat:${it.key}" }) { h ->
                        HitRow(
                            h = h,
                            added = h.key in added,
                            // A film or a show needs a quality profile; a book does not.
                            canAdd = profile != null || h.key.startsWith("asin:"),
                            onAdd = {
                                val p = profile ?: ""
                                scope.launch {
                                    val ok = runCatching { h.add(p) }.getOrDefault(false)
                                    if (ok) {
                                        added = added + h.key
                                        snackbar.showSnackbar("Added ${h.title}")
                                    } else {
                                        snackbar.showSnackbar("Couldn't add ${h.title}")
                                    }
                                }
                            },
                        )
                    }
                }
            }
        }
    }
}

/** What a result is, in a word. */
private fun kindWord(kind: String): String = when (kind) {
    "movie" -> "Film"
    "series" -> "Show"
    "episode" -> "Episode"
    else -> "Audiobook"
}

/** One title of the library: art, title, what it is, and a word when it has no file yet. */
@Composable
private fun SearchRow(e: SearchEntry, art: Any?, onClick: () -> Unit) {
    val shape = RoundedCornerShape(4.dp)
    // A title of the library opens its page: the art moves there. A
    // download plays, and has no page.
    val shared = if (e.play == null) artKey(e.kind, e.id) else null
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (art != null) {
            AsyncImage(
                model = art,
                contentDescription = null,
                contentScale = ContentScale.Crop,
                modifier = Modifier.sharedArt(shared).width(40.dp).height(60.dp).clip(shape),
            )
        } else {
            ArtPlaceholder(Modifier.sharedArt(shared).width(40.dp).height(60.dp), shape, poster = false)
        }
        Spacer(Modifier.width(12.dp))
        Column(Modifier.weight(1f)) {
            Text(e.title, style = MaterialTheme.typography.bodyLarge, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Text(
                listOfNotNull(kindWord(e.kind), e.subtitle?.takeIf { it.isNotEmpty() }).joinToString(" · "),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        if (!e.onDisk) {
            Spacer(Modifier.width(8.dp))
            Text("No file yet", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
}

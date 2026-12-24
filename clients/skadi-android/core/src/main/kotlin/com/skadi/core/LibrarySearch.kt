package com.skadi.core

import java.text.Normalizer

/**
 * One title that the Search tab can show (SKADI-T-0824): a film, a show or
 * an audiobook of the library, or a download on the phone.
 */
data class SearchEntry(
    /** `movie`, `series` or `book`. */
    val kind: String,
    /** The movie id, the series id or the book id. */
    val id: String,
    val title: String,
    /** The year, or the authors of a book. */
    val subtitle: String? = null,
    val art: String? = null,
    /** There is a file to play: on the server, or on the phone. */
    val onDisk: Boolean = false,
    /** The server's sort key for the title, when it gave one. */
    val sortTitle: String? = null,
    /** More text to match that is not shown as the title: a book's authors. */
    val also: String = "",
    /** A download on the phone: what to play. The video's progress key, or
     *  the book's file id. `null` for a title of the server's library. */
    val play: String? = null,
)

/** The words of a text for matching: lower case, accents removed, letters
 *  and digits only. "Amélie" and "amelie" give the same word. */
fun searchWords(text: String): List<String> =
    Normalizer.normalize(text, Normalizer.Form.NFD)
        .replace(Regex("\\p{M}+"), "")
        .lowercase()
        .split(Regex("[^\\p{L}\\p{N}]+"))
        .filter { it.isNotEmpty() }

/** The library's lists as search entries. */
fun searchEntries(movies: List<Movie>, series: List<Series>, books: List<Book>): List<SearchEntry> =
    movies.map {
        SearchEntry(
            kind = "movie", id = it.id, title = it.title, subtitle = it.year?.toString(),
            art = it.poster_url, onDisk = it.playableEditionId != null, sortTitle = it.sort_title,
        )
    } + series.map {
        // A show has a file when one episode can play. A list that carries
        // no episodes says nothing, and the show counts as having one.
        SearchEntry(
            kind = "series", id = it.id, title = it.title, subtitle = it.year?.toString(),
            art = it.poster_url, onDisk = it.episodes.isEmpty() || it.playableCount > 0,
            sortTitle = it.sort_title,
        )
    } + books.map {
        val authors = it.authors.joinToString(", ")
        SearchEntry(
            kind = "book", id = it.id, title = it.title, subtitle = authors.ifEmpty { null },
            art = it.coverUrl, onDisk = it.importedFileId != null, sortTitle = it.sortTitle,
            also = authors,
        )
    }

/**
 * The entries that match [query], in the order of the list on the page.
 *
 * An entry matches when each word of the query is the start of a word of its
 * title (or of a book's authors). So "glass orch" finds "Glass Orchard", and
 * "king" finds a book by an author named King.
 *
 * The order: titles with a file first, then titles whose first word starts
 * with the query's first word, then by title. An empty query gives no entry.
 */
fun searchLibrary(entries: List<SearchEntry>, query: String): List<SearchEntry> {
    val wanted = searchWords(query)
    if (wanted.isEmpty()) return emptyList()
    return entries
        .mapNotNull { e ->
            val title = searchWords(e.title)
            val all = title + searchWords(e.also)
            if (wanted.all { w -> all.any { it.startsWith(w) } }) e to (title.firstOrNull()?.startsWith(wanted[0]) == true)
            else null
        }
        .sortedWith(
            compareByDescending<Pair<SearchEntry, Boolean>> { it.first.onDisk }
                .thenByDescending { it.second }
                .thenBy { (it.first.sortTitle ?: it.first.title).lowercase() }
                .thenBy { it.first.kind },
        )
        .map { it.first }
}

/**
 * The downloads on the phone as search entries: what the Search tab covers
 * with no connection. Each one plays from the phone, so an episode is its
 * own entry (kind `episode`), with the show's name in front.
 */
fun offlineSearchEntries(videos: List<OfflineVideo>, books: List<OfflineBook>): List<SearchEntry> =
    videos.map {
        SearchEntry(
            kind = if (it.isMovie) "movie" else "episode", id = it.itemId, title = it.title,
            subtitle = it.subtitle, art = it.posterUrl, onDisk = true, play = it.key,
            // An episode is found by its own title too.
            also = if (it.isMovie) "" else it.subtitle.orEmpty(),
        )
    } + books.map {
        val authors = it.authors.joinToString(", ")
        SearchEntry(
            kind = "book", id = it.bookId, title = it.title, subtitle = authors.ifEmpty { null },
            onDisk = true, sortTitle = it.sortTitle, also = authors, play = it.fileId,
        )
    }

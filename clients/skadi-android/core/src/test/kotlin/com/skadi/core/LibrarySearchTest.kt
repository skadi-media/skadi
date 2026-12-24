package com.skadi.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** The Search tab's list (SKADI-T-0824). */
class LibrarySearchTest {
    private fun film(title: String, onDisk: Boolean = true) =
        SearchEntry(kind = "movie", id = "m-$title", title = title, onDisk = onDisk)
    private fun show(title: String) = SearchEntry(kind = "series", id = "s-$title", title = title, onDisk = true)
    private fun book(title: String, authors: String, onDisk: Boolean = true) =
        SearchEntry(kind = "book", id = "b-$title", title = title, subtitle = authors, onDisk = onDisk, also = authors)

    private val library = listOf(
        film("Glass Orchard"),
        film("The Glass Key", onDisk = false),
        show("Glasshouse"),
        book("Orchard Songs", "Robin Glass"),
        film("Amélie"),
        film("Nine Lanterns"),
        book("Lantern Road", "Sam King", onDisk = false),
    )

    private fun titles(q: String) = searchLibrary(library, q).map { it.title }

    @Test
    fun `films, shows and books are in one list`() {
        assertEquals(setOf("movie", "series", "book"), searchLibrary(library, "glass").map { it.kind }.toSet())
    }

    @Test
    fun `titles with a file come first, then a title that starts with the query`() {
        assertEquals(
            // On disk: the two whose title starts with "glass", by title; then
            // the book that matches by its author. Last: the film with no file.
            listOf("Glass Orchard", "Glasshouse", "Orchard Songs", "The Glass Key"),
            titles("glass"),
        )
    }

    @Test
    fun `each word of the query must start a word of the title or the authors`() {
        // The book matches too: "Orchard Songs" by Robin Glass.
        assertEquals(listOf("Glass Orchard", "Orchard Songs"), titles("glass orch"))
        assertEquals(listOf("Orchard Songs", "Glass Orchard"), titles("  ORCH   gla "))
        assertEquals(listOf("Orchard Songs"), titles("songs"))
        assertEquals(listOf("Lantern Road"), titles("king"))
        assertEquals(listOf("Nine Lanterns", "Lantern Road"), titles("lantern"))
        // The middle of a word does not match: "lass" is not "glass".
        assertTrue(titles("lass").isEmpty())
        assertTrue(titles("glass zebra").isEmpty())
    }

    @Test
    fun `accents and case do not matter`() {
        assertEquals(listOf("Amélie"), titles("amelie"))
        assertEquals(listOf("Amélie"), titles("AMÉL"))
        assertEquals(listOf("amelie", "2001"), searchWords("Amélie (2001)"))
    }

    @Test
    fun `an empty query shows nothing`() {
        assertTrue(titles("").isEmpty())
        assertTrue(titles("  ").isEmpty())
        assertTrue(titles("…").isEmpty())
    }

    @Test
    fun `the library's lists become entries`() {
        val entries = searchEntries(
            movies = listOf(
                Movie(id = "m1", title = "Glass Orchard", year = 2019, poster_url = "/p.jpg"),
            ),
            series = listOf(Series(id = "s1", title = "Kite Season", year = 2021)),
            books = listOf(Book(id = "b1", title = "Lantern Road", authors = listOf("Sam King", "Robin Glass"))),
        )
        assertEquals(listOf("movie", "series", "book"), entries.map { it.kind })
        assertEquals("2019", entries[0].subtitle)
        // A film with no imported edition has no file; a book with no imported file neither.
        assertEquals(listOf(false, true, false), entries.map { it.onDisk })
        assertEquals("Sam King, Robin Glass", entries[2].subtitle)
        assertEquals(listOf("Lantern Road"), searchLibrary(entries, "robin").map { it.title })
    }

    @Test
    fun `offline, the list is what is on the phone, and each entry says what to play`() {
        fun ep(n: Int, name: String) = OfflineVideo(
            key = "episode:s1:e$n", kind = "episode", parentId = "s1", itemId = "e$n",
            title = "Kite Season", subtitle = "S01E0$n · $name", season = 1, number = n,
        )
        val entries = offlineSearchEntries(
            videos = listOf(
                OfflineVideo(key = "movie:m1:ed1", kind = "movie", parentId = "m1", itemId = "ed1", title = "Glass Orchard", subtitle = "2019"),
                ep(1, "The Wind"), ep(2, "The String"),
            ),
            books = listOf(OfflineBook(bookId = "b1", fileId = "f1", title = "Lantern Road", authors = listOf("Sam King"))),
        )
        assertEquals(listOf("movie", "episode", "episode", "book"), entries.map { it.kind })
        assertEquals(listOf("movie:m1:ed1", "episode:s1:e1", "episode:s1:e2", "f1"), entries.map { it.play })
        assertTrue(entries.all { it.onDisk })
        assertEquals(2, searchLibrary(entries, "kite").size)
        // An episode is found by its own name.
        assertEquals(listOf("episode:s1:e2"), searchLibrary(entries, "string").map { it.play })
        assertEquals(listOf("Lantern Road"), searchLibrary(entries, "king").map { it.title })
    }

    @Test
    fun `the new this week shelf holds the last seven days, newest first`() {
        val now = java.time.Instant.parse("2026-12-24T12:00:00Z").toEpochMilli()
        fun row(id: String, at: String) = NewImport(id = id, at = at, kind = "movie", itemId = "m-$id", title = id)
        val rows = listOf(
            row("old", "2026-12-10T09:00:00Z"),
            row("edge", "2026-12-17T12:00:00Z"),
            row("today", "2026-12-24T08:00:00.123456Z"),
            row("monday", "2026-12-21T20:00:00Z"),
            row("broken", "last week"),
        )
        assertEquals(listOf("today", "monday", "edge"), newThisWeek(rows, now).map { it.id })
        assertEquals(listOf("today"), newThisWeek(rows, now, max = 1).map { it.id })
        assertEquals("New this week (3)", newThisWeekTitle(3))
        assertEquals("New this week", newThisWeekTitle(0))
    }
}

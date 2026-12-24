package com.skadi.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Test

/** The app's back stack (SKADI-T-0825). */
class NavStackTest {
    private fun NavState.dests() = stack.map { it.dest }

    @Test
    fun `a title opens on top of the screen you are on, and Back returns to it`() {
        // From New: the film opens on New's stack, not on the Movies tab.
        var nav = NavState.start("New").open("movie", "m1")
        assertEquals("New", nav.tab)
        assertEquals(listOf("m1"), nav.top!!.args)
        nav = nav.back()!!
        assertEquals("New", nav.tab)
        assertNull(nav.top)
        // Nothing open: the system takes Back.
        assertNull(nav.back())
    }

    @Test
    fun `screens open in the order you opened them`() {
        var nav = NavState.start("Home")
            .open("downloads").open("wanted").open("series", "s1", "2").open("settings")
        assertEquals(listOf("downloads", "wanted", "series", "settings"), nav.dests())
        nav = nav.back()!!
        assertEquals("series", nav.top!!.dest)
        assertEquals("2", nav.top!!.arg(1))
        nav = nav.back()!!
        assertEquals("wanted", nav.top!!.dest)
        nav = nav.back()!!.back()!!
        assertNull(nav.top)
    }

    @Test
    fun `each tab keeps its own stack`() {
        var nav = NavState.start("Home").open("series", "s1", "1")
        nav = nav.select("Movies").open("movie", "m1")
        nav = nav.select("Home")
        assertEquals(listOf("series"), nav.dests())
        nav = nav.select("Movies")
        assertEquals(listOf("movie"), nav.dests())
        // Back on one tab does not touch the other.
        nav = nav.back()!!.select("Home")
        assertEquals(listOf("series"), nav.dests())
    }

    @Test
    fun `the selected tab again returns to its first screen, and only its own`() {
        var nav = NavState.start("Tv").open("series", "s1", "1")
        nav = nav.select("Home").open("downloads").open("wanted")
        val before = nav.generation("Home")
        nav = nav.select("Home")
        assertNull(nav.top)
        assertEquals(before + 1, nav.generation("Home"))
        assertEquals(0, nav.generation("Tv"))
        assertEquals(listOf("series"), nav.select("Tv").dests())
    }

    @Test
    fun `the same screen is not opened twice in a row, and each entry has its own id`() {
        val once = NavState.start("New").open("movie", "m1")
        assertSame(once, once.open("movie", "m1"))
        val more = once.open("movie", "m2").back()!!.open("movie", "m2")
        assertEquals(2, more.stack.size)
        assertEquals(more.entries.size, more.entries.map { it.id }.toSet().size)
        // A closed screen's id is not used again: its saved state is gone.
        assertNotEquals(once.open("movie", "m2").top!!.id, more.top!!.id)
    }

    @Test
    fun `the state survives a save and a restore`() {
        val nav = NavState.start("Home")
            .open("downloads").open("series", "s 1|x", "3")
            .select("Books").open("book", "b1")
            .select("Books").open("add", "Audiobooks")
            .select("Home")
        val back = NavState.decode(nav.encode(), "Home")
        assertEquals(nav, back)
        assertEquals(listOf("s 1|x", "3"), back.top!!.args)
        // The next id continues, so a new entry does not take an old state.
        assertEquals(nav.nextId, back.open("settings").top!!.id)
    }

    @Test
    fun `a saved state that is not one starts at the first tab`() {
        assertEquals(NavState.start("Home"), NavState.decode(emptyList(), "Home"))
        assertEquals(NavState.start("Home"), NavState.decode(listOf("Movies", "x", "junk"), "Home"))
    }

    @Test
    fun `a change of screen is a push, a pop or a change of tab`() {
        val home = NavState.start("Home")
        val film = home.open("movie", "m1")
        val settings = film.open("settings")
        assertEquals(NavChange.Push, navChange(home.shown, film.shown))
        assertEquals(NavChange.Push, navChange(film.shown, settings.shown))
        assertEquals(NavChange.Pop, navChange(settings.shown, settings.back()!!.shown))
        assertEquals(NavChange.Pop, navChange(film.shown, film.back()!!.shown))
        assertEquals(NavChange.None, navChange(film.shown, film.shown))
        // A different tab, also when each has a screen open.
        val movies = film.select("Movies")
        assertEquals(NavChange.Tab, navChange(film.shown, movies.shown))
        assertEquals(NavChange.Tab, navChange(movies.open("movie", "m2").shown, movies.open("movie", "m2").select("Home").shown))
        // The selected tab again, on its first screen: that screen starts again.
        assertEquals(NavChange.Tab, navChange(home.shown, home.select("Home").shown))
        // The selected tab again with a screen open: the screen closes.
        assertEquals(NavChange.Pop, navChange(film.shown, film.select("Home").shown))
    }
}

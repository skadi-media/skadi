package com.skadi.core

import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.IOException
import java.time.Instant

/**
 * The phone's video progress and the server's (SKADI-T-0817): both
 * directions, the later play wins, offline reports wait, a removal on the
 * phone reaches the web, and one member's records never go up as another's.
 */
class ProgressSyncTest {
    /** The server's rules (skadi-store `PlaybackProgressRepo`), per member. */
    private class Server : ProgressRemote {
        var now = 0L
        var online = true
        var member = "robin"
        val rows = mutableMapOf<String, MutableMap<String, ServerProgress>>()
        val reports = mutableListOf<Pair<String, ProgressReport>>()
        val removes = mutableListOf<String>()
        var reject: String? = null

        private fun mine() = rows.getOrPut(member) { mutableMapOf() }
        private fun text(ms: Long) = Instant.ofEpochMilli(ms).toString()
        private fun up() { if (!online) throw IOException("offline") }

        fun has(key: String) = mine()[key]

        /** A play on a different device. */
        fun played(key: String, positionMs: Long, at: Long, title: String = "Glass Orchard") {
            val (kind, parent, item) = key.split(":")
            mine()[key] = ServerProgress(
                key = key, kind = kind, parentId = parent, itemId = item,
                positionMs = positionMs, durationMs = 7_200_000, playedAt = text(at), title = title,
            )
        }

        override suspend fun list(): List<ServerProgress> { up(); return mine().values.toList() }

        override suspend fun report(key: String, report: ProgressReport): ServerProgress {
            up()
            if (key == reject) throw ProgressRejectedException("title cannot be empty")
            reports += key to report
            val (kind, parent, item) = key.split(":")
            val at = minOf(Instant.parse(report.playedAt).toEpochMilli(), now)
            val old = mine()[key]
            if (old != null && old.playedAtMs > at) return old
            val row = ServerProgress(
                key = key, kind = kind, parentId = parent, itemId = item,
                positionMs = report.positionMs, durationMs = report.durationMs,
                finished = report.finished, hidden = false, playedAt = text(at),
                title = report.title, subtitle = report.subtitle, posterUrl = report.posterUrl,
                season = report.season, number = report.number,
            )
            mine()[key] = row
            return row
        }

        override suspend fun remove(key: String): Boolean {
            up()
            removes += key
            val old = mine()[key] ?: return false
            if (old.playedAtMs <= now) mine()[key] = old.copy(hidden = true, playedAt = text(now))
            return true
        }
    }

    private var time = 1_000_000L
    private val server = Server()
    private val phone = VideoProgress(FakePrefs()) { time }
    private val sync = ProgressSync(phone, server)

    private val film = phone.movieKey("m1", "e1")
    private val episode = phone.episodeKey("s1", "ep2")

    private fun at(ms: Long) { time = ms; server.now = ms }

    /** A play on the phone: the screens call start, then save as it plays. */
    private fun play(key: String, positionMs: Long, title: String = "Glass Orchard") {
        val (kind, parent, item) = key.split(":")
        phone.start(
            WatchRecord(
                key = key, kind = kind, parentId = parent, itemId = item, title = title,
                season = if (kind == "episode") 1 else null, number = if (kind == "episode") 2 else null,
            ),
        )
        phone.save(key, positionMs, 7_200_000)
    }

    @Test
    fun `the first sync uploads what the phone holds, each with its own play time`() = runTest {
        at(1_000); play(film, 600_000)
        at(5_000); play(episode, 90_000, "Kite Season")
        at(9_000_000)
        sync.sync("robin")

        assertEquals(setOf(film, episode), server.reports.map { it.first }.toSet())
        assertEquals(1_000, server.has(film)!!.playedAtMs)
        assertEquals(5_000, server.has(episode)!!.playedAtMs)
        assertEquals(600_000, server.has(film)!!.positionMs)
        assertEquals(2, server.has(episode)!!.number)
        assertEquals("robin", phone.owner)
        assertTrue(phone.unsent().isEmpty())

        // Nothing changed: a second sync sends nothing.
        server.reports.clear()
        sync.sync("robin")
        assertTrue(server.reports.isEmpty())
    }

    @Test
    fun `a film started on the web shows on the phone and resumes at its position`() = runTest {
        at(50_000)
        server.played(film, 1_800_000, at = 40_000)
        sync.sync("robin")

        val rec = phone.recent().single()
        assertEquals("Glass Orchard", rec.title)
        assertEquals(1_800_000L, phone.resumeAt(film))
        assertTrue(server.reports.isEmpty())
    }

    @Test
    fun `the later play wins, in both directions`() = runTest {
        at(10_000); play(film, 300_000)
        sync.sync("robin")

        // Later on the web: the phone takes it.
        server.played(film, 900_000, at = 20_000)
        at(30_000); sync.sync("robin")
        assertEquals(900_000L, phone.get(film)!!.positionMs)

        // Later on the phone: the server takes it.
        at(40_000); play(film, 1_200_000)
        sync.sync("robin")
        assertEquals(1_200_000, server.has(film)!!.positionMs)

        // An unsent phone play that is older than the web's loses.
        at(50_000); server.online = false; play(film, 1_300_000)
        runCatching { sync.sync("robin") }
        server.online = true
        server.played(film, 2_000_000, at = 60_000)
        at(70_000); sync.sync("robin")
        assertEquals(2_000_000L, phone.get(film)!!.positionMs)
        assertEquals(2_000_000, server.has(film)!!.positionMs)
        assertTrue(phone.unsent().isEmpty())
    }

    @Test
    fun `a report made offline waits, and goes up with its own time`() = runTest {
        at(10_000); sync.sync("robin")
        server.online = false
        at(20_000); play(film, 450_000)
        assertTrue(runCatching { sync.push(film) }.isFailure)
        assertTrue(runCatching { sync.sync("robin") }.isFailure)
        // Offline, Home and resume still work from the phone's copy.
        assertEquals(450_000L, phone.resumeAt(film))
        assertEquals(setOf(film), phone.unsent())

        server.online = true
        at(900_000); sync.sync("robin")
        assertEquals(450_000, server.has(film)!!.positionMs)
        assertEquals(20_000, server.has(film)!!.playedAtMs)
        assertTrue(phone.unsent().isEmpty())
    }

    @Test
    fun `a finished episode goes up as finished`() = runTest {
        at(10_000); play(episode, 1_000_000)
        at(20_000); phone.markFinished(episode)
        sync.sync("robin")
        assertTrue(server.has(episode)!!.finished)
        assertTrue(phone.get(episode)!!.finished)
        assertNull(phone.resumeAt(episode))
    }

    @Test
    fun `remove from Home on the phone removes the item on the web`() = runTest {
        at(10_000); play(film, 300_000); sync.sync("robin")
        at(20_000); phone.forget(film)
        assertTrue(phone.recent().isEmpty())
        at(30_000); sync.sync("robin")

        assertEquals(listOf(film), server.removes)
        assertTrue(server.has(film)!!.hidden)
        assertTrue(phone.recent().isEmpty())
        assertTrue(phone.removals().isEmpty())
        // And it stays off: the next sync does not bring it back.
        at(40_000); sync.sync("robin")
        assertTrue(phone.recent().isEmpty())
    }

    @Test
    fun `a removal made offline loses to a later play on the web`() = runTest {
        at(10_000); play(film, 300_000); sync.sync("robin")
        server.online = false
        at(20_000); phone.forget(film)
        server.online = true
        server.played(film, 2_400_000, at = 25_000)
        at(30_000); sync.sync("robin")

        assertTrue(server.removes.isEmpty())
        assertFalse(server.has(film)!!.hidden)
        assertEquals(2_400_000L, phone.resumeAt(film))
    }

    @Test
    fun `a play on the phone after a removal cancels the removal`() = runTest {
        at(10_000); play(film, 300_000); sync.sync("robin")
        server.online = false
        at(20_000); phone.forget(film)
        at(25_000); play(film, 60_000)
        assertTrue(phone.removals().isEmpty())
        server.online = true
        at(30_000); sync.sync("robin")

        assertTrue(server.removes.isEmpty())
        assertFalse(server.has(film)!!.hidden)
        assertEquals(60_000, server.has(film)!!.positionMs)
        assertEquals(60_000L, phone.resumeAt(film))
    }

    @Test
    fun `an item taken off Home on the web leaves the phone, until it is played again`() = runTest {
        at(10_000); play(film, 300_000); sync.sync("robin")
        at(20_000); server.remove(film); server.removes.clear()
        at(30_000); sync.sync("robin")
        assertTrue(phone.recent().isEmpty())
        assertTrue(server.reports.none { it.second.playedAt == Instant.ofEpochMilli(30_000).toString() })

        // Played again on the phone: it is back, on the server as well.
        at(40_000); play(film, 700_000); sync.sync("robin")
        assertFalse(server.has(film)!!.hidden)
        assertEquals(700_000, server.has(film)!!.positionMs)
        assertEquals(700_000L, phone.resumeAt(film))
    }

    @Test
    fun `a different member gets their own list, and nothing of the first goes up`() = runTest {
        at(10_000); play(film, 300_000); sync.sync("robin")
        // Robin plays more, offline, and the phone is handed to Sam.
        server.online = false
        at(20_000); play(episode, 120_000, "Kite Season")
        server.online = true
        server.member = "sam"
        server.played(phone.movieKey("m9", "e9"), 500_000, at = 15_000, title = "Nine Lanterns")
        server.reports.clear()
        at(30_000); sync.sync("sam")

        assertEquals(listOf("Nine Lanterns"), phone.recent().map { it.title })
        assertTrue(server.reports.isEmpty())
        assertEquals("sam", phone.owner)
        assertEquals(setOf(phone.movieKey("m9", "e9")), server.rows["sam"]!!.keys)
        assertEquals(setOf(film), server.rows["robin"]!!.keys)
    }

    @Test
    fun `sign-out clears the records, the marks and the owner`() = runTest {
        at(10_000); play(film, 300_000); sync.sync("robin")
        at(20_000); play(episode, 1_000); phone.forget(film)
        phone.clear()
        assertTrue(phone.recent().isEmpty())
        assertTrue(phone.unsent().isEmpty())
        assertTrue(phone.removals().isEmpty())
        assertNull(phone.owner)
    }

    @Test
    fun `a phone with a fast clock takes the server's time, and does not send again`() = runTest {
        time = 9_000_000; server.now = 10_000
        play(film, 300_000)
        sync.sync("robin")
        assertEquals(10_000, server.has(film)!!.playedAtMs)
        assertEquals(10_000L, phone.get(film)!!.updatedAt)

        server.reports.clear()
        server.now = 20_000
        sync.sync("robin")
        assertTrue(server.reports.isEmpty())
        // A later play on the web still wins.
        server.played(film, 800_000, at = 15_000)
        sync.sync("robin")
        assertEquals(800_000L, phone.resumeAt(film))
    }

    @Test
    fun `a record that the server refuses leaves the queue`() = runTest {
        at(10_000); play(film, 300_000); play(episode, 90_000, "Kite Season")
        server.reject = film
        sync.sync("robin")
        assertTrue(phone.unsent().isEmpty())
        assertNull(server.has(film))
        assertEquals(90_000, server.has(episode)!!.positionMs)
        // The phone keeps its own record of it.
        assertEquals(300_000L, phone.resumeAt(film))
    }

    @Test
    fun `a record that changes during its upload stays unsent`() = runTest {
        at(10_000); sync.sync("robin")
        at(20_000); play(film, 300_000)
        val slow = object : ProgressRemote by server {
            override suspend fun report(key: String, report: ProgressReport): ServerProgress {
                val answer = server.report(key, report)
                // The player saves again before the answer is back.
                at(25_000); phone.save(film, 310_000, 7_200_000)
                return answer
            }
        }
        ProgressSync(phone, slow).push(film)
        assertEquals(310_000L, phone.get(film)!!.positionMs)
        assertEquals(setOf(film), phone.unsent())
        sync.sync("robin")
        assertEquals(310_000, server.has(film)!!.positionMs)
    }
}

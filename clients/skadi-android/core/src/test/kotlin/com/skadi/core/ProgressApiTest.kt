package com.skadi.core

import kotlinx.coroutines.test.runTest
import okio.Buffer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** The progress calls of [SkadiApi] (SKADI-T-0817), as the server reads them. */
class ProgressApiTest {
    private val server = FakeServer()
    private val api = SkadiApi("http://skadi.test", "token-1", server.client)
    private val row = """{"key":"movie:m1:e1","kind":"movie","parent_id":"m1","item_id":"e1",
        "position_ms":600000,"duration_ms":7200000,"finished":false,"hidden":false,
        "played_at":"2026-12-01T10:00:00.250Z","title":"Glass Orchard","subtitle":"2019",
        "poster_url":null,"season":null,"number":null}"""

    @Test
    fun `the list reads the server's rows`() = runTest {
        server.texts["/api/v1/progress"] = "[$row]"
        val got = api.progress().single()
        assertEquals("movie:m1:e1", got.key)
        assertEquals(600_000L, got.positionMs)
        assertEquals(java.time.Instant.parse("2026-12-01T10:00:00.250Z").toEpochMilli(), got.playedAtMs)
        assertEquals(got.playedAtMs, got.toRecord().updatedAt)
        assertEquals("Bearer token-1", server.requests.last().header("Authorization"))
    }

    @Test
    fun `a report is a PUT with the play time, and the answer is the server's row`() = runTest {
        server.texts["/api/v1/progress/movie%3Am1%3Ae1"] = row
        val record = WatchRecord(
            key = "movie:m1:e1", kind = "movie", parentId = "m1", itemId = "e1",
            title = "Glass Orchard", positionMs = 600_000, durationMs = 7_200_000, updatedAt = 1_000,
        )
        val answer = api.reportProgress(record.key, ProgressReport.of(record))
        assertEquals("Glass Orchard", answer.title)

        val req = server.requests.last()
        assertEquals("PUT", req.method)
        val body = Buffer().also { req.body!!.writeTo(it) }.readUtf8()
        assertTrue(body, body.contains(""""position_ms":600000"""))
        assertTrue(body, body.contains(""""played_at":"1970-01-01T00:00:01Z""""))
        assertTrue(body, body.contains(""""title":"Glass Orchard""""))
    }

    @Test
    fun `a removal of an item that the server does not hold is not an error`() = runTest {
        assertFalse(api.removeProgress("movie:m1:e1"))
        assertEquals("DELETE", server.requests.last().method)
        server.texts["/api/v1/progress/movie%3Am1%3Ae1"] = ""
        assertTrue(api.removeProgress("movie:m1:e1"))
    }
}

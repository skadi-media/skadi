package com.skadi.core

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import java.time.Instant

/**
 * One item of the member's progress as the server holds it (`GET /progress`,
 * SKADI-T-0813). The fields are a [WatchRecord]'s, with the play time as text
 * and a `hidden` mark for an item the member took off Home.
 */
@Serializable
data class ServerProgress(
    val key: String,
    val kind: String,
    @SerialName("parent_id") val parentId: String,
    @SerialName("item_id") val itemId: String,
    @SerialName("position_ms") val positionMs: Long = 0,
    @SerialName("duration_ms") val durationMs: Long = 0,
    val finished: Boolean = false,
    val hidden: Boolean = false,
    @SerialName("played_at") val playedAt: String,
    val title: String,
    val subtitle: String? = null,
    @SerialName("poster_url") val posterUrl: String? = null,
    val season: Int? = null,
    val number: Int? = null,
) {
    /** The play time in milliseconds; 0 when the text is not a time. */
    val playedAtMs: Long
        get() = runCatching { Instant.parse(playedAt).toEpochMilli() }.getOrDefault(0L)

    fun toRecord() = WatchRecord(
        key = key, kind = kind, parentId = parentId, itemId = itemId,
        title = title, subtitle = subtitle, posterUrl = posterUrl,
        season = season, number = number,
        positionMs = positionMs, durationMs = durationMs,
        finished = finished, updatedAt = playedAtMs,
    )
}

/** The body of `PUT /progress/{key}`: where the member is in one item. */
@Serializable
data class ProgressReport(
    @SerialName("position_ms") val positionMs: Long,
    @SerialName("duration_ms") val durationMs: Long,
    val finished: Boolean,
    /** When it was played, so a report sent late keeps its own time. */
    @SerialName("played_at") val playedAt: String,
    val title: String,
    val subtitle: String? = null,
    @SerialName("poster_url") val posterUrl: String? = null,
    val season: Int? = null,
    val number: Int? = null,
) {
    companion object {
        fun of(r: WatchRecord) = ProgressReport(
            positionMs = r.positionMs.coerceAtLeast(0),
            durationMs = r.durationMs.coerceAtLeast(0),
            finished = r.finished,
            playedAt = Instant.ofEpochMilli(r.updatedAt).toString(),
            title = r.title, subtitle = r.subtitle, posterUrl = r.posterUrl,
            season = r.season, number = r.number,
        )
    }
}

/** The server refused a report as not valid. A retry gives the same answer. */
class ProgressRejectedException(message: String) : IllegalStateException(message)

/** The phone's copy of the video progress, as [ProgressSync] uses it.
 *  [VideoProgress] is the real one. */
interface ProgressLocal {
    /** The member that the records belong to. `null` before the first sync. */
    var owner: String?

    fun records(): List<WatchRecord>
    fun record(key: String): WatchRecord?

    /** Keep a record that came from the server. It is not marked unsent. */
    fun keep(record: WatchRecord)

    /** Delete a record because the server says so. No removal is recorded. */
    fun drop(key: String)

    /** The keys of the records that the server has not got yet. */
    fun unsent(): Set<String>
    fun markUnsent(key: String)
    fun markSent(key: String)

    /** "Remove from Home" on the phone that the server has not got yet: key
     *  to the time of the removal. */
    fun removals(): Map<String, Long>
    fun removalDone(key: String)

    /** Delete every record, every mark and the owner. */
    fun clear()
}

/** The server's side of the sync. [SkadiApi.progressRemote] is the real one. */
interface ProgressRemote {
    suspend fun list(): List<ServerProgress>

    /** Send a report. The answer is the item as the server holds it after
     *  the call: this report, or a later play that stays. */
    suspend fun report(key: String, report: ProgressReport): ServerProgress

    /** Take the item off Home. False when the server has no such item. */
    suspend fun remove(key: String): Boolean
}

/**
 * Keeps the phone's video progress and the server's the same (SKADI-T-0817,
 * SKADI-A-0006).
 *
 * The phone's records stay the working copy: Home and resume read them, so
 * both work offline. The sync merges in both directions by play time, and the
 * later play wins. A record that the server has not got is marked unsent and
 * is sent by the next sync, so a report made offline is not lost.
 */
class ProgressSync(private val local: ProgressLocal, private val remote: ProgressRemote) {
    /**
     * One full sync for [memberId]. Throws what the network throws: the
     * unsent marks stay, and the next sync continues.
     *
     * The records are per phone, not per member. Records of a different
     * member are deleted first, so one member's history is never sent as
     * another's. Records from before the first sync have no owner: they
     * become this member's, and each one is sent with its own play time.
     */
    suspend fun sync(memberId: String) {
        if (local.owner != null && local.owner != memberId) local.clear()
        val rows = remote.list().associateBy { it.key }
        if (local.owner == null) {
            local.records().forEach { local.markUnsent(it.key) }
            local.owner = memberId
        }

        // Removals made on the phone. A play on a different device after the
        // removal wins: the removal is then not sent.
        val removed = mutableSetOf<String>()
        for ((key, at) in local.removals()) {
            val row = rows[key]
            if (row != null && !row.hidden && row.playedAtMs <= at) {
                remote.remove(key)
                removed += key
            }
            local.removalDone(key)
        }

        for (row in rows.values) {
            if (row.key in removed) continue
            val mine = local.record(row.key)
            when {
                row.hidden ->
                    // Taken off Home on a different device. A play on the
                    // phone after that is newer, and goes up.
                    if (mine != null) {
                        if (mine.updatedAt > row.playedAtMs) local.markUnsent(row.key) else local.drop(row.key)
                    }
                mine == null || row.playedAtMs > mine.updatedAt -> {
                    local.keep(row.toRecord())
                    local.markSent(row.key)
                }
                mine.updatedAt > row.playedAtMs -> local.markUnsent(row.key)
                else -> local.markSent(row.key)
            }
        }
        local.records().filter { it.key !in rows }.forEach { local.markUnsent(it.key) }

        for (key in local.unsent()) push(key)
    }

    /**
     * Send one record, if it is unsent. The answer replaces the record when
     * the record did not change during the call: the play time is then the
     * server's (a phone with a fast clock does not win twice), and a later
     * play from a different device comes down.
     */
    suspend fun push(key: String) {
        val record = local.record(key)
        if (record == null) {
            local.markSent(key)
            return
        }
        val answer = try {
            remote.report(key, ProgressReport.of(record))
        } catch (e: ProgressRejectedException) {
            // Not valid for the server (a record with no title): a retry
            // cannot succeed, so do not keep it in the queue.
            local.markSent(key)
            return
        }
        if (local.record(key)?.updatedAt != record.updatedAt) return
        if (answer.hidden) local.drop(key) else local.keep(answer.toRecord())
        local.markSent(key)
    }
}

/** [SkadiApi] as the server's side of [ProgressSync]. */
fun SkadiApi.progressRemote(): ProgressRemote = object : ProgressRemote {
    override suspend fun list() = progress()
    override suspend fun report(key: String, report: ProgressReport) = reportProgress(key, report)
    override suspend fun remove(key: String) = removeProgress(key)
}

package com.skadi.app

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.ui.platform.LocalContext
import com.skadi.core.ProgressSync
import com.skadi.core.SkadiApi
import com.skadi.core.VideoProgress
import com.skadi.core.progressRemote
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Keeps the phone's video progress and the server's the same (SKADI-T-0817):
 * the app's one door to [ProgressSync].
 *
 * A full sync runs when the app comes to the foreground, every few minutes
 * while it is open, when the network comes back, when a player closes and
 * after "remove from Home". While a film plays, each save sends that one
 * record. A call that fails changes nothing: the record stays unsent on the
 * phone, and the next sync sends it.
 *
 * Its scope is the process's, not a screen's: a report sent as the player
 * closes must not be cancelled with the player.
 */
object VideoSync {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val lock = Mutex()

    private class Session(val baseUrl: String, val token: String) {
        val api = SkadiApi(baseUrl, token)

        /** The owner of the records for this sign-in: the server and the
         *  member. Read from `/me` one time. */
        @Volatile var owner: String? = null
    }

    @Volatile private var session: Session? = null

    private val changes = MutableStateFlow(0)

    /** Goes up after each sync. Home reads its shelves again when it does. */
    val version: StateFlow<Int> get() = changes

    /** The sign-in to sync for. A different one starts with no member known. */
    fun attach(baseUrl: String, token: String) {
        val s = session
        if (s == null || s.baseUrl != baseUrl || s.token != token) session = Session(baseUrl, token)
    }

    private suspend fun owner(s: Session): String =
        s.owner ?: "${s.baseUrl}|${s.api.me().id}".also { s.owner = it }

    /** One full sync. Returns whether it ran to the end. Never throws. */
    suspend fun syncNow(context: Context): Boolean = withContext(Dispatchers.IO) {
        val s = session ?: return@withContext false
        val local = VideoProgress(context.applicationContext)
        val done = lock.withLock {
            runCatching { ProgressSync(local, s.api.progressRemote()).sync(owner(s)) }
                .onFailure { android.util.Log.w("skadi", "progress sync failed: $it") }
                .isSuccess
        }
        changes.update { it + 1 }
        done
    }

    /** A full sync, not waited for. */
    fun kick(context: Context) {
        val app = context.applicationContext
        scope.launch { syncNow(app) }
    }

    /**
     * Send the record of [key] after the player saved it. Before the first
     * sync of this sign-in the records can be a different member's, so a
     * full sync runs instead: it sorts that out first.
     */
    fun report(context: Context, key: String) {
        val app = context.applicationContext
        scope.launch {
            val s = session ?: return@launch
            val local = VideoProgress(app)
            val owner = s.owner
            if (owner == null || local.owner != owner) {
                syncNow(app)
                return@launch
            }
            // A sync that runs now sends the record itself.
            if (!lock.tryLock()) return@launch
            try {
                runCatching { ProgressSync(local, s.api.progressRemote()).push(key) }
            } finally {
                lock.unlock()
            }
        }
    }

    /**
     * The member signs out: send what the server has not got (a short try),
     * then delete the phone's records. The next member starts with none.
     */
    suspend fun signOut(context: Context) {
        withTimeoutOrNull(4_000) { syncNow(context) }
        forget(context)
    }

    /** Delete the phone's records with no try to send: the server ended the
     *  session, so it takes no report. */
    suspend fun forget(context: Context) = withContext(Dispatchers.IO) {
        lock.withLock {
            session = null
            VideoProgress(context.applicationContext).clear()
        }
        changes.update { it + 1 }
    }
}

/** Sync when the network comes back, so reports made offline go up without
 *  a wait for the next foreground (SKADI-T-0817). */
@Composable
fun SyncWhenOnline() {
    val context = LocalContext.current.applicationContext
    DisposableEffect(Unit) {
        val cm = context.getSystemService(ConnectivityManager::class.java)
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) = VideoSync.kick(context)
        }
        runCatching { cm?.registerDefaultNetworkCallback(callback) }
        onDispose { runCatching { cm?.unregisterNetworkCallback(callback) } }
    }
}

package com.skadi.core

/**
 * One screen that was opened on top of a tab's first screen (SKADI-T-0825).
 *
 * [id] is unique in the app's lifetime: the app keeps the screen's own state
 * (scroll position, the season picked) under it, and drops that state when
 * the screen is closed.
 */
data class NavEntry(val id: Int, val dest: String, val args: List<String> = emptyList()) {
    fun arg(i: Int): String? = args.getOrNull(i)
}

/**
 * Where the app is: the tab, and each tab's stack of opened screens.
 *
 * The app had a fixed pile of flags checked in order, and a title opened
 * from New, Home or Wanted switched the tab, so Back went to that library's
 * wall. Here a screen opens on top of the screen you are on, and Back
 * returns to it.
 *
 * The rules:
 * - [open] puts a screen on the stack of the current tab.
 * - [back] closes the top screen. With none open it gives `null`: the
 *   system then handles Back, as it did.
 * - [select] of a different tab shows that tab as you left it. [select] of
 *   the current tab closes every screen on it and asks for a fresh first
 *   screen ([generation] goes up).
 *
 * Not here: the video and audio players. They sit above every screen, so
 * Back from a player returns to whatever started it (SKADI-T-0586).
 *
 * The state is plain data so that it survives rotation and process death:
 * [encode] and [decode]. It is the app's own stack, not Navigation Compose:
 * SKADI-A-0008.
 */
data class NavState(
    val tab: String,
    val stacks: Map<String, List<NavEntry>> = emptyMap(),
    /** How many times each tab's first screen was asked to start again. */
    val generations: Map<String, Int> = emptyMap(),
    val nextId: Int = 1,
) {
    /** The stack of the current tab, the first opened screen first. */
    val stack: List<NavEntry> get() = stacks[tab].orEmpty()

    /** The screen to show, or `null` for the tab's first screen. */
    val top: NavEntry? get() = stack.lastOrNull()

    fun generation(tab: String): Int = generations[tab] ?: 0

    /** Every opened screen, of every tab. */
    val entries: List<NavEntry> get() = stacks.values.flatten()

    /** The screen on the display. */
    val shown: Shown get() = Shown(tab, top, generation(tab))

    /** Open a screen on top of the current one. The screen that is already
     *  on top is not opened a second time (a double tap). */
    fun open(dest: String, vararg args: String): NavState {
        val wanted = args.toList()
        top?.let { if (it.dest == dest && it.args == wanted) return this }
        return copy(
            stacks = stacks + (tab to stack + NavEntry(nextId, dest, wanted)),
            nextId = nextId + 1,
        )
    }

    /** Close the top screen. `null`: no screen is open on this tab. */
    fun back(): NavState? {
        if (stack.isEmpty()) return null
        return copy(stacks = stacks + (tab to stack.dropLast(1)))
    }

    /** Go to a tab. The current tab again: back to its first screen. */
    fun select(to: String): NavState =
        if (to != tab) copy(tab = to)
        else copy(stacks = stacks - tab, generations = generations + (tab to generation(tab) + 1))

    /** As a list of strings, for the saved instance state. */
    fun encode(): ArrayList<String> {
        val out = arrayListOf(tab, nextId.toString())
        generations.forEach { (t, g) -> out += listOf("g", t, g.toString()).joinToString(SEP) }
        stacks.forEach { (t, entries) ->
            entries.forEach { e -> out += (listOf("e", t, e.id.toString(), e.dest) + e.args).joinToString(SEP) }
        }
        return out
    }

    companion object {
        private const val SEP = "\u0001"

        fun start(tab: String) = NavState(tab = tab)

        /** The state that [encode] gave. A list that is not one gives
         *  [fallback]'s start: a saved state from an older build must not
         *  stop the app. */
        fun decode(saved: List<String>, fallback: String): NavState = runCatching {
            val stacks = linkedMapOf<String, List<NavEntry>>()
            val generations = linkedMapOf<String, Int>()
            for (line in saved.drop(2)) {
                val parts = line.split(SEP)
                when (parts[0]) {
                    "g" -> generations[parts[1]] = parts[2].toInt()
                    "e" -> stacks[parts[1]] =
                        stacks[parts[1]].orEmpty() + NavEntry(parts[2].toInt(), parts[3], parts.drop(4))
                    else -> error("not a line of a NavState")
                }
            }
            NavState(saved[0], stacks, generations, saved[1].toInt())
        }.getOrElse { start(fallback) }
    }
}

/**
 * The screen on the display (SKADI-T-0827): the top entry of the tab's
 * stack, or with no entry the tab's first screen at its generation.
 */
data class Shown(val tab: String, val entry: NavEntry?, val generation: Int)

/** How the display goes from one screen to the next one. */
enum class NavChange {
    /** The same screen. */
    None,

    /** A different tab, or the tab's first screen started again. */
    Tab,

    /** A screen opened on top of the one shown. */
    Push,

    /** The top screen closed. */
    Pop,
}

/**
 * The change from [from] to [to]. Entry ids grow as screens open, so a
 * higher id on the same tab is a screen that opened later.
 */
fun navChange(from: Shown, to: Shown): NavChange {
    if (from == to) return NavChange.None
    if (from.tab != to.tab) return NavChange.Tab
    val a = from.entry
    val b = to.entry
    return when {
        a == null && b == null -> NavChange.Tab
        b != null && (a == null || b.id > a.id) -> NavChange.Push
        else -> NavChange.Pop
    }
}

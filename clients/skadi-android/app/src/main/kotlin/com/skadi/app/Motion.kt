package com.skadi.app

import android.provider.Settings
import androidx.compose.animation.AnimatedVisibilityScope
import androidx.compose.animation.ContentTransform
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.ExperimentalSharedTransitionApi
import androidx.compose.animation.SharedTransitionScope
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.skadi.core.NavChange

/*
 * Motion between screens (SKADI-T-0827).
 *
 * Three kinds of change, each with one look:
 * - a different tab fades through;
 * - a screen that opens slides in from the end, and slides out on Back;
 * - the art of a tapped title moves to its place on the title's page, and
 *   back on return.
 *
 * With animations turned off in the system settings there is no motion.
 */

/** The time of a slide and of the art's move, and of the two halves of a fade through. */
private const val SLIDE_MS = 300
private const val FADE_OUT_MS = 90
private const val FADE_IN_MS = 210

/** The scope that moves shared art between two screens; `null` outside the stack. */
@OptIn(ExperimentalSharedTransitionApi::class)
val LocalSharedScope = compositionLocalOf<SharedTransitionScope?> { null }

/** The scope of the screen that is entering or leaving; `null` outside the stack. */
val LocalScreenScope = compositionLocalOf<AnimatedVisibilityScope?> { null }

/**
 * Are animations on in the system settings? Read when the app comes to the
 * front, because the setting changes in a different app.
 */
@Composable
fun rememberMotionOn(): Boolean {
    val context = LocalContext.current
    val owner = LocalLifecycleOwner.current
    fun read() = Settings.Global.getFloat(context.contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) != 0f
    var on by remember { mutableStateOf(read()) }
    DisposableEffect(owner) {
        val observer = LifecycleEventObserver { _, event -> if (event == Lifecycle.Event.ON_RESUME) on = read() }
        owner.lifecycle.addObserver(observer)
        onDispose { owner.lifecycle.removeObserver(observer) }
    }
    return on
}

/** How the display changes for a [change] of screen. */
fun screenTransform(change: NavChange, motionOn: Boolean): ContentTransform {
    if (!motionOn) return EnterTransition.None togetherWith ExitTransition.None
    return when (change) {
        NavChange.None -> EnterTransition.None togetherWith ExitTransition.None
        // Fade through: the old screen goes first, then the new one comes.
        NavChange.Tab ->
            fadeIn(tween(FADE_IN_MS, delayMillis = FADE_OUT_MS)) togetherWith fadeOut(tween(FADE_OUT_MS))
        // The new screen comes from the end, over the old one.
        NavChange.Push ->
            (slideInHorizontally(tween(SLIDE_MS)) { it } togetherWith
                slideOutHorizontally(tween(SLIDE_MS)) { -it / 4 } + fadeOut(tween(SLIDE_MS)))
                .apply { targetContentZIndex = 1f }
        // The top screen leaves to the end; the one below is under it.
        NavChange.Pop ->
            (slideInHorizontally(tween(SLIDE_MS)) { -it / 4 } + fadeIn(tween(SLIDE_MS)) togetherWith
                slideOutHorizontally(tween(SLIDE_MS)) { it })
                .apply { targetContentZIndex = -1f }
    }
}

/**
 * The art of a title, shared between the list it is in and its page. Two
 * pieces of art with the same [key] on the two screens of a change move as
 * one. With no [key], or outside the stack, it does nothing.
 *
 * Put it before `clip`, so that the art keeps its corners while it moves.
 */
@OptIn(ExperimentalSharedTransitionApi::class)
@Composable
fun Modifier.sharedArt(key: String?): Modifier {
    val shared = LocalSharedScope.current
    val screen = LocalScreenScope.current
    if (key == null || shared == null || screen == null) return this
    return with(shared) {
        this@sharedArt.sharedElement(
            state = rememberSharedContentState(key = key),
            animatedVisibilityScope = screen,
            boundsTransform = { _, _ -> tween(SLIDE_MS) },
        )
    }
}

/** The key of a title's art for [sharedArt]: `movie`, `series` or `book`, and the id. */
fun artKey(kind: String, id: String): String = "art:$kind:$id"

// ---------------------------------------------------------------------------
// Loading: the shape of the page, not a spinner (SKADI-T-0827).
// ---------------------------------------------------------------------------

/** One grey block of a page that is loading. */
@Composable
private fun Block(modifier: Modifier, shape: Shape = SkadiShape.tile) {
    // A grey that reads on the light ground and on the dark one.
    Box(modifier.clip(shape).background(MaterialTheme.colorScheme.onSurface.copy(alpha = 0.09f)))
}

private fun Modifier.loading(what: String) = semantics { contentDescription = "Loading $what" }

/**
 * A wall of posters that is loading. The cells have the size of the wall's
 * own cells: [cell] wide at least, 2:3 for a poster and 1:1 for a cover.
 */
@Composable
fun SkeletonGrid(cell: Dp = 100.dp, square: Boolean = false) {
    LazyVerticalGrid(
        columns = GridCells.Adaptive(cell),
        contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 4.dp, bottom = 16.dp),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
        userScrollEnabled = false,
        modifier = Modifier.fillMaxSize().loading("the list"),
    ) {
        items(18) {
            Column {
                Block(Modifier.fillMaxWidth().aspectRatio(if (square) 1f else 2f / 3f))
                Block(Modifier.padding(top = 8.dp).fillMaxWidth(0.8f).height(12.dp), shape = SkadiShape.thumb)
                Block(Modifier.padding(top = 6.dp).fillMaxWidth(0.4f).height(10.dp), shape = SkadiShape.thumb)
            }
        }
    }
}

/** A list of rows that is loading: art, a title line and a line of facts. */
@Composable
fun SkeletonRows(artWidth: Dp = 48.dp, artHeight: Dp = 72.dp, rows: Int = 8) {
    Column(modifier = Modifier.fillMaxSize().loading("the list")) {
        repeat(rows) {
            Row(modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp)) {
                Block(Modifier.size(width = artWidth, height = artHeight), shape = SkadiShape.thumb)
                Column(modifier = Modifier.padding(start = 16.dp, top = 8.dp)) {
                    Block(Modifier.fillMaxWidth(0.6f).height(14.dp), shape = SkadiShape.thumb)
                    Block(Modifier.padding(top = 10.dp).fillMaxWidth(0.35f).height(10.dp), shape = SkadiShape.thumb)
                }
            }
        }
    }
}

/** A title's page that is loading: the poster, the title, the action and the text. */
@Composable
fun SkeletonDetail(square: Boolean = false) {
    Column(modifier = Modifier.fillMaxSize().loading("the page")) {
        Spacer(Modifier.height(96.dp))
        Row(modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp)) {
            Block(Modifier.width(110.dp).aspectRatio(if (square) 1f else 2f / 3f))
            Column(modifier = Modifier.padding(start = 16.dp, top = 24.dp)) {
                Block(Modifier.fillMaxWidth(0.8f).height(22.dp), shape = SkadiShape.thumb)
                Block(Modifier.padding(top = 12.dp).fillMaxWidth(0.5f).height(12.dp), shape = SkadiShape.thumb)
            }
        }
        Block(Modifier.padding(start = 16.dp, end = 16.dp, top = 20.dp).fillMaxWidth().height(48.dp), shape = SkadiShape.tile)
        repeat(4) { i ->
            Block(
                Modifier.padding(start = 16.dp, top = if (i == 0) 24.dp else 10.dp)
                    .fillMaxWidth(if (i == 3) 0.5f else 0.9f).height(12.dp),
                shape = SkadiShape.thumb,
            )
        }
    }
}

/** Home that is loading: two shelves of cards. */
@Composable
fun SkeletonShelves() {
    Column(modifier = Modifier.fillMaxSize().loading("Home")) {
        repeat(2) {
            Block(Modifier.padding(start = 16.dp, top = 16.dp, bottom = 12.dp).width(160.dp).height(16.dp), shape = SkadiShape.thumb)
            Row(modifier = Modifier.padding(start = 16.dp), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                repeat(4) {
                    Column {
                        Block(Modifier.width(120.dp).aspectRatio(2f / 3f))
                        Block(Modifier.padding(top = 8.dp).width(96.dp).height(12.dp), shape = SkadiShape.thumb)
                    }
                }
            }
        }
    }
}

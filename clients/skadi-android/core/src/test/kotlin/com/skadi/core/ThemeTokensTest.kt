package com.skadi.core

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The app's theme file is the only place with a raw colour, a font name or
 * a radius (SKADI-T-0828). The screens name a role (`SkadiShape.tile`,
 * `MaterialTheme.typography.bodySmall`), so a change of the web's tokens is
 * a change of one file.
 *
 * This test reads the app's sources. It is in `core` because `core` has the
 * JVM tests of the app.
 */
class ThemeTokensTest {
    private val app: File = generateSequence(File("").absoluteFile) { it.parentFile }
        .map { File(it, "app/src/main") }
        .first { it.isDirectory }

    private val screens: List<File> =
        File(app, "kotlin").walkTopDown().filter { it.extension == "kt" && it.name != "Theme.kt" }.toList()

    private fun uses(pattern: Regex): List<String> = screens.flatMap { f ->
        f.readLines().mapIndexedNotNull { i, line ->
            val code = line.substringBefore("//")
            if (pattern.containsMatchIn(code) && !code.trimStart().startsWith("import ")) "${f.name}:${i + 1}: ${line.trim()}" else null
        }
    }

    @Test
    fun `no screen holds a radius`() {
        assertEquals(emptyList<String>(), uses(Regex("""RoundedCornerShape\(|CutCornerShape\(""")))
    }

    @Test
    fun `no screen names a font or sets a font size`() {
        assertEquals(emptyList<String>(), uses(Regex("""FontFamily\b|R\.font\.|fontSize\s*=|\d\.sp\b""")))
    }

    @Test
    fun `no screen holds a raw colour`() {
        assertEquals(emptyList<String>(), uses(Regex("""Color\(0x""")))
    }

    @Test
    fun `the fonts and their licence are in the app`() {
        val fonts = File(app, "res/font").list().orEmpty().toSet()
        for (name in listOf(
            "ibm_plex_sans_regular.ttf", "ibm_plex_sans_medium.ttf", "ibm_plex_sans_semibold.ttf",
            "ibm_plex_sans_bold.ttf", "ibm_plex_mono_regular.ttf", "ibm_plex_mono_medium.ttf",
        )) assertTrue("$name is in res/font", name in fonts)
        val licence = File(app, "assets/licenses/IBM-Plex-OFL.txt").readText()
        assertTrue(licence.contains("SIL Open Font License"))
        // Nothing asks the network for a font.
        assertEquals(emptyList<String>(), uses(Regex("""fonts\.googleapis|fonts\.gstatic|GoogleFont""")))
    }
}

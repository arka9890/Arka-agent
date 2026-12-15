package com.arka.agent

import com.arka.agent.core.OpenCodeChatItem
import com.arka.agent.ui.screens.openCodeCopyText
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Uji murni [SlashSkills] + teks salin bubble OpenCode: saran skill harus
 * muncul untuk kata "/…" di posisi mana pun (mode Arka maupun OpenCode),
 * dan bubble OpenCode punya teks yang bisa disalin.
 */
class SlashSkillsTest {

    // ------------------------------------------------------------- query

    @Test
    fun queryBareSlashAtStartIsEmpty() {
        assertEquals("", SlashSkills.query("/"))
    }

    @Test
    fun queryAtStart() {
        assertEquals("pd", SlashSkills.query("/pd"))
    }

    @Test
    fun queryAfterSentence() {
        assertEquals("pd", SlashSkills.query("tolong pakai /pd"))
    }

    @Test
    fun queryAfterNewline() {
        assertEquals("pd", SlashSkills.query("baris satu\n/pd"))
    }

    @Test
    fun queryWithoutSlashIsNull() {
        assertNull(SlashSkills.query("halo dunia"))
        assertNull(SlashSkills.query(""))
    }

    @Test
    fun queryAfterTrailingSpaceIsNull() {
        // "/pdf " adalah keadaan sesudah saran dipilih — saran harus sembunyi.
        assertNull(SlashSkills.query("/pdf "))
    }

    // ------------------------------------------------------------ filter

    @Test
    fun filterMatchesCaseInsensitiveContains() {
        val skills = listOf("pdf-tools", "CodeReview", "translate")
        assertEquals(listOf("pdf-tools"), SlashSkills.filter(skills, "/PDF"))
        assertEquals(skills, SlashSkills.filter(skills, "pakai /"))
    }

    @Test
    fun filterWithoutSlashQueryIsEmpty() {
        assertTrue(SlashSkills.filter(listOf("pdf-tools"), "pdf").isEmpty())
    }

    // ------------------------------------------------------------- apply

    @Test
    fun applyAtStart() {
        assertEquals("/pdf-tools ", SlashSkills.apply("/pd", "pdf-tools"))
    }

    @Test
    fun applyMidSentenceKeepsPrefix() {
        assertEquals("tolong pakai /pdf-tools ", SlashSkills.apply("tolong pakai /pd", "pdf-tools"))
    }

    @Test
    fun applyWithoutSlashReturnsInputUnchanged() {
        assertEquals("halo", SlashSkills.apply("halo", "pdf-tools"))
    }

    // ------------------------------------------------- openCodeCopyText

    @Test
    fun copyTextPrefersMessageText() {
        val item = OpenCodeChatItem(id = "1", kind = "assistant", text = "halo", tools = listOf("tool a"))
        assertEquals("halo", openCodeCopyText(item))
    }

    @Test
    fun copyTextFallsBackToTools() {
        val item = OpenCodeChatItem(id = "2", kind = "assistant", text = "", tools = listOf("tool a", "tool b"))
        assertEquals("tool a\ntool b", openCodeCopyText(item))
    }

    @Test
    fun copyTextEmptyWhenNothingToCopy() {
        val item = OpenCodeChatItem(id = "3", kind = "assistant", text = "  ")
        assertEquals("", openCodeCopyText(item))
    }
}

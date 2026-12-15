package com.arka.agent

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Uji murni [OcTurnScope]: turn OpenCode dikunci per pasangan (sesi Arka,
 * sesi OpenCode tujuan) supaya pindah sesi —termasuk pindah sesi OpenCode
 * di drawer selagi sesi Arka tetap— tidak menyisakan tombol Stop /
 * penolakan kirim dari turn sesi lain.
 */
class OcTurnScopeTest {

    private fun key(arka: String?, oc: String?) = OcTurnScope.key(arka, oc)

    // --------------------------------------------------------- isTurnFor

    @Test
    fun samePairMatches() {
        val keys = setOf(key("arka-a", "oc-1"))
        assertTrue(OcTurnScope.isTurnFor(keys, "arka-a", "oc-1"))
    }

    @Test
    fun otherOcSessionSameArkaDoesNotMatch() {
        // Kasus laporan: turn jalan di sesi OpenCode lama, pengguna pindah
        // ke sesi OpenCode lain (sesi Arka tetap) -> tombol harus Kirim.
        val keys = setOf(key("arka-a", "oc-1"))
        assertFalse(OcTurnScope.isTurnFor(keys, "arka-a", "oc-2"))
    }

    @Test
    fun otherArkaSessionSameOcDoesNotMatch() {
        val keys = setOf(key("arka-a", "oc-1"))
        assertFalse(OcTurnScope.isTurnFor(keys, "arka-b", "oc-1"))
    }

    @Test
    fun pendingKeyOnlyMatchesPending() {
        // Turn sesi baru yang ID OpenCode-nya belum ter-resolve.
        val keys = setOf(key("arka-a", null))
        assertTrue(OcTurnScope.isTurnFor(keys, "arka-a", null))
        assertFalse(OcTurnScope.isTurnFor(keys, "arka-a", "oc-1"))
        assertFalse(OcTurnScope.isTurnFor(keys, "arka-b", null))
    }

    @Test
    fun noSessionKeyMatchesNoSession() {
        val keys = setOf(key(null, "oc-1"))
        assertTrue(OcTurnScope.isTurnFor(keys, null, "oc-1"))
        assertFalse(OcTurnScope.isTurnFor(keys, "arka-a", "oc-1"))
    }

    // ----------------------------------------------------- hasTurnForArka

    @Test
    fun hasTurnForArkaMatchesAnyOcSession() {
        val keys = setOf(key("arka-a", "oc-1"), key("arka-a", "oc-2"), key("arka-b", "oc-3"))
        assertTrue(OcTurnScope.hasTurnForArka(keys, "arka-a"))
        assertTrue(OcTurnScope.hasTurnForArka(keys, "arka-b"))
        assertFalse(OcTurnScope.hasTurnForArka(keys, "arka-c"))
    }

    @Test
    fun hasTurnForOtherArkaExcludesOwner() {
        val keys = setOf(key("arka-a", "oc-1"))
        assertFalse(OcTurnScope.hasTurnForOtherArka(keys, "arka-a"))
        assertTrue(OcTurnScope.hasTurnForOtherArka(keys, "arka-b"))
        assertTrue(OcTurnScope.hasTurnForOtherArka(keys, null))
        assertFalse(OcTurnScope.hasTurnForOtherArka(emptySet(), "arka-b"))
    }

    // ------------------------------------------------------------- parsing

    @Test
    fun keyRoundTripsParts() {
        val k = key("arka-a", "oc-1")
        assertEquals("arka-a", OcTurnScope.arkaIdOf(k))
        assertEquals("oc-1", OcTurnScope.ocSessionIdOf(k))
    }

    @Test
    fun pendingOcSessionParsesAsNull() {
        assertNull(OcTurnScope.ocSessionIdOf(key("arka-a", null)))
        assertEquals(OcTurnScope.NO_SESSION, OcTurnScope.arkaIdOf(key(null, "oc-1")))
    }
}

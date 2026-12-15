package com.arka.agent

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Uji murni [OcSessionRouting] (AND-T4 / C-1 + gerbang tulis I-3):
 * penurunan sesi OpenCode dari mapping persisten per sesi Arka dan
 * gerbang sesi penangkap untuk tulis async muat/poll.
 */
class OcSessionRoutingTest {

    // ------------------------------------------------ resolveShownOcSessionId

    @Test
    fun resolveMappedEqualsCurrentKeepsCurrent() {
        assertEquals(
            "oc-a",
            OcSessionRouting.resolveShownOcSessionId(mapped = "oc-a", currentOcId = "oc-a"),
        )
    }

    @Test
    fun resolveMappedDiffersDerivesMapped() {
        assertEquals(
            "oc-b",
            OcSessionRouting.resolveShownOcSessionId(mapped = "oc-b", currentOcId = "oc-a"),
        )
    }

    @Test
    fun resolveMappedBlankDerivesNullEvenWhenCurrentExists() {
        assertNull(OcSessionRouting.resolveShownOcSessionId(mapped = "", currentOcId = "oc-a"))
        assertNull(OcSessionRouting.resolveShownOcSessionId(mapped = "   ", currentOcId = "oc-a"))
    }

    @Test
    fun resolveMappedAbsentDerivesNull() {
        assertNull(OcSessionRouting.resolveShownOcSessionId(mapped = null, currentOcId = "oc-a"))
        assertNull(OcSessionRouting.resolveShownOcSessionId(mapped = null, currentOcId = null))
    }

    @Test
    fun resolveCurrentNullWithMappedDerivesMapped() {
        assertEquals(
            "oc-a",
            OcSessionRouting.resolveShownOcSessionId(mapped = "oc-a", currentOcId = null),
        )
    }

    // ------------------------------------------------ shouldApplyOcWrite

    @Test
    fun gateCapturedEqualsCurrentApplies() {
        assertTrue(OcSessionRouting.shouldApplyOcWrite(capturedArkaId = "arka-a", currentArkaId = "arka-a"))
    }

    @Test
    fun gateCapturedDiffersFromCurrentDrops() {
        assertFalse(OcSessionRouting.shouldApplyOcWrite(capturedArkaId = "arka-a", currentArkaId = "arka-b"))
    }

    @Test
    fun gateCurrentNullDropsCapturedSessionWrite() {
        assertFalse(OcSessionRouting.shouldApplyOcWrite(capturedArkaId = "arka-a", currentArkaId = null))
    }

    @Test
    fun gateCapturedNullWithCurrentSessionDrops() {
        assertFalse(OcSessionRouting.shouldApplyOcWrite(capturedArkaId = null, currentArkaId = "arka-a"))
    }

    @Test
    fun gateBothNullAppliesStandaloneContext() {
        assertTrue(OcSessionRouting.shouldApplyOcWrite(capturedArkaId = null, currentArkaId = null))
    }
}

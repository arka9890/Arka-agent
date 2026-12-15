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
    fun resolveMappedReturnsMapped() {
        assertEquals(
            "oc-a",
            OcSessionRouting.resolveShownOcSessionId(mapped = "oc-a"),
        )
    }

    @Test
    fun resolveOtherMappedReturnsOther() {
        assertEquals(
            "oc-b",
            OcSessionRouting.resolveShownOcSessionId(mapped = "oc-b"),
        )
    }

    @Test
    fun resolveMappedBlankDerivesNull() {
        assertNull(OcSessionRouting.resolveShownOcSessionId(mapped = ""))
    }

    @Test
    fun resolveMappedWhitespaceDerivesNull() {
        assertNull(OcSessionRouting.resolveShownOcSessionId(mapped = "   "))
    }

    @Test
    fun resolveMappedAbsentDerivesNull() {
        assertNull(OcSessionRouting.resolveShownOcSessionId(mapped = null))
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

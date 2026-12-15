package com.arka.agent

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Uji murni [OcSessionRouting] (AND-T4 / C-1 + gerbang tulis I-3):
 * penurunan sesi OpenCode dari mapping persisten per sesi Arka dan
 * gerbang sesi penangkap untuk tulis async muat/poll. Ditambah gerbang
 * picker (AND-T5 / I-5), akar sesi tag kartu (I-7), dan [ComposerSend]
 * penerimaan kirim (I-2) — semuanya keputusan murni tanpa framework.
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

    // ------------------------------------------- shouldApplyModelList (I-5)

    @Test
    fun modelListCapturedEqualsActiveApplies() {
        assertTrue(
            OcSessionRouting.shouldApplyModelList(
                capturedPid = "p1", activePid = "p1", requireActiveChatProvider = true,
            ),
        )
    }

    @Test
    fun modelListCapturedDiffersFromActiveDrops() {
        // Provider pindah saat muat/refresh berjalan: daftar provider lama
        // tidak boleh menimpa daftar provider yang sekarang efektif.
        assertFalse(
            OcSessionRouting.shouldApplyModelList(
                capturedPid = "p1", activePid = "p2", requireActiveChatProvider = true,
            ),
        )
    }

    @Test
    fun modelListCapturedNullDrops() {
        assertFalse(
            OcSessionRouting.shouldApplyModelList(
                capturedPid = null, activePid = "p1", requireActiveChatProvider = true,
            ),
        )
    }

    @Test
    fun modelListActiveNullDrops() {
        assertFalse(
            OcSessionRouting.shouldApplyModelList(
                capturedPid = "p1", activePid = null, requireActiveChatProvider = true,
            ),
        )
    }

    @Test
    fun modelListBothNullDrops() {
        assertFalse(
            OcSessionRouting.shouldApplyModelList(
                capturedPid = null, activePid = null, requireActiveChatProvider = true,
            ),
        )
    }

    @Test
    fun modelListNoActiveRequirementAlwaysApplies() {
        // Pemanggil non-chat (dialog provider): provider mana pun selalu
        // diterapkan, termasuk saat pid tidak sama dengan provider chat
        // aktif — dan default parameternya adalah perilaku ini.
        assertTrue(OcSessionRouting.shouldApplyModelList(capturedPid = "p1", activePid = "p2"))
        assertTrue(
            OcSessionRouting.shouldApplyModelList(
                capturedPid = "p1", activePid = "p2", requireActiveChatProvider = false,
            ),
        )
        assertTrue(
            OcSessionRouting.shouldApplyModelList(
                capturedPid = null, activePid = null, requireActiveChatProvider = false,
            ),
        )
        assertTrue(
            OcSessionRouting.shouldApplyModelList(
                capturedPid = "p1", activePid = null, requireActiveChatProvider = false,
            ),
        )
    }

    // ------------------------------------------------ ocPromptBody (I-2/B)

    @Test
    fun ocPromptBodyEmptyUsesDesktopFallback() {
        assertEquals("Lihat lampiran berikut.", OcSessionRouting.ocPromptBody(""))
    }

    @Test
    fun ocPromptBodyNonEmptyUnchanged() {
        assertEquals("tolong ringkas", OcSessionRouting.ocPromptBody("tolong ringkas"))
    }

    // --------------------------------------------------- rootSessionId (I-7)

    @Test
    fun rootPlainTagUnchanged() {
        assertEquals("sesi-a", OcSessionRouting.rootSessionId("sesi-a"))
    }

    @Test
    fun rootSubAgentTagStripsToParent() {
        assertEquals("sesi-a", OcSessionRouting.rootSessionId("sesi-a:sub2"))
    }

    @Test
    fun rootStripsAtFirstSubMarker() {
        assertEquals("sesi-a", OcSessionRouting.rootSessionId("sesi-a:sub1:sub2"))
    }

    @Test
    fun rootEmptyTagStaysEmpty() {
        assertEquals("", OcSessionRouting.rootSessionId(""))
    }

    // ------------------------------------------------ ComposerSend (I-2)

    @Test
    fun sendWithTextNoAttachmentsAccepted() {
        assertTrue(ComposerSend.shouldAcceptSend(body = "halo", attachmentCount = 0))
    }

    @Test
    fun sendAttachmentsOnlyAccepted() {
        assertTrue(ComposerSend.shouldAcceptSend(body = "", attachmentCount = 1))
    }

    @Test
    fun sendWhitespaceBodyWithAttachmentsAccepted() {
        assertTrue(ComposerSend.shouldAcceptSend(body = "   ", attachmentCount = 2))
    }

    @Test
    fun sendEmptyNoAttachmentsRefused() {
        assertFalse(ComposerSend.shouldAcceptSend(body = "", attachmentCount = 0))
    }

    @Test
    fun sendWhitespaceNoAttachmentsRefused() {
        assertFalse(ComposerSend.shouldAcceptSend(body = " \t\n", attachmentCount = 0))
    }
}

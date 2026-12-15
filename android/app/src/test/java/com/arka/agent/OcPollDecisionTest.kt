package com.arka.agent

import com.arka.agent.core.OpenCodeChatItem
import com.arka.agent.core.OpenCodeFormFieldUi
import com.arka.agent.core.OpenCodeFormOptionUi
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Uji murni AND-T6: keputusan terminal poll OpenCode (tabel presedensi
 * cancel>deadline>fetch4>pending>never-active>idle), deteksi teks turn
 * baseline, klasifikasi 404, defer workspace, predikat isAtBottom/clamp,
 * predikat wajib form, dan aturan omisi jawaban form.
 */
class OcPollDecisionTest {

    private fun inputs(
        cancelled: Boolean = false,
        deadlineExceeded: Boolean = false,
        activeFails: Int = 0,
        messagesFails: Int = 0,
        sawActive: Boolean = true,
        idleStreak: Int = 0,
        pollsSincePrompt: Int = 0,
        hasPending: Boolean = false,
    ): OcPollDecision.Inputs = OcPollDecision.Inputs(
        cancelled = cancelled,
        deadlineExceeded = deadlineExceeded,
        activeFails = activeFails,
        messagesFails = messagesFails,
        sawActive = sawActive,
        idleStreak = idleStreak,
        pollsSincePrompt = pollsSincePrompt,
        hasPending = hasPending,
    )

    private fun errKind(d: OcPollDecision.Decision): OcPollDecision.ErrKind? =
        (d as? OcPollDecision.Decision.Err)?.kind

    // ---------------------------------------------------- poll table

    @Test
    fun thresholdsMirrorDesktop() {
        assertEquals(4, OcPollDecision.FETCH_FAIL_LIMIT)
        assertEquals(10, OcPollDecision.NEVER_ACTIVE_GRACE_POLLS)
        assertEquals(2, OcPollDecision.IDLE_COMPLETE_STREAK)
    }

    @Test
    fun cancelBeatsEverything() {
        val d = OcPollDecision.decide(
            inputs(
                cancelled = true, deadlineExceeded = true, messagesFails = 9,
                activeFails = 9, sawActive = false, pollsSincePrompt = 99, idleStreak = 9,
            ),
        )
        assertEquals(OcPollDecision.Decision.Cancelled, d)
    }

    @Test
    fun deadlineBeatsFetchAndNeverActive() {
        val d = OcPollDecision.decide(
            inputs(deadlineExceeded = true, messagesFails = 9, sawActive = false, pollsSincePrompt = 99),
        )
        assertEquals(OcPollDecision.ErrKind.DEADLINE, errKind(d))
    }

    @Test
    fun messagesFetchLimitErrBelowAtAndAbove() {
        assertEquals(
            OcPollDecision.Decision.Continue,
            OcPollDecision.decide(inputs(messagesFails = 3)),
        )
        assertEquals(
            OcPollDecision.ErrKind.MESSAGES_FETCH,
            errKind(OcPollDecision.decide(inputs(messagesFails = 4))),
        )
        assertEquals(
            OcPollDecision.ErrKind.MESSAGES_FETCH,
            errKind(OcPollDecision.decide(inputs(messagesFails = 7))),
        )
    }

    @Test
    fun activeFetchLimitErrBelowAtAndAbove() {
        assertEquals(
            OcPollDecision.Decision.Continue,
            OcPollDecision.decide(inputs(activeFails = 3)),
        )
        assertEquals(
            OcPollDecision.ErrKind.ACTIVE_FETCH,
            errKind(OcPollDecision.decide(inputs(activeFails = 4))),
        )
    }

    @Test
    fun messagesErrBeatsActiveErr() {
        assertEquals(
            OcPollDecision.ErrKind.MESSAGES_FETCH,
            errKind(OcPollDecision.decide(inputs(messagesFails = 4, activeFails = 4))),
        )
    }

    @Test
    fun fetchErrBeatsPendingIdleAndNeverActive() {
        // Presedensi: batas fetch di atas pending/grace/idle.
        assertEquals(
            OcPollDecision.ErrKind.MESSAGES_FETCH,
            errKind(OcPollDecision.decide(inputs(messagesFails = 4, hasPending = true, idleStreak = 9))),
        )
        assertEquals(
            OcPollDecision.ErrKind.ACTIVE_FETCH,
            errKind(
                OcPollDecision.decide(
                    inputs(activeFails = 4, sawActive = false, pollsSincePrompt = 99),
                ),
            ),
        )
    }

    @Test
    fun pendingContinuesEvenWithIdleStreakOrGraceExhausted() {
        assertEquals(
            OcPollDecision.Decision.Continue,
            OcPollDecision.decide(inputs(hasPending = true, idleStreak = 9)),
        )
        assertEquals(
            OcPollDecision.Decision.Continue,
            OcPollDecision.decide(inputs(hasPending = true, sawActive = false, pollsSincePrompt = 99)),
        )
    }

    @Test
    fun neverActiveGraceErrAtLimitNotIdleComplete() {
        assertEquals(
            OcPollDecision.Decision.Continue,
            OcPollDecision.decide(inputs(sawActive = false, pollsSincePrompt = 9, idleStreak = 9)),
        )
        val d = OcPollDecision.decide(inputs(sawActive = false, pollsSincePrompt = 10, idleStreak = 9))
        assertEquals(OcPollDecision.ErrKind.NEVER_ACTIVE, errKind(d))
        assertTrue((d as OcPollDecision.Decision.Err).message.isNotBlank())
    }

    @Test
    fun idleCompleteOnlyAfterSawActiveAtStreak() {
        assertEquals(
            OcPollDecision.Decision.Continue,
            OcPollDecision.decide(inputs(sawActive = true, idleStreak = 1)),
        )
        assertEquals(
            OcPollDecision.Decision.Complete,
            OcPollDecision.decide(inputs(sawActive = true, idleStreak = 2)),
        )
        assertEquals(
            OcPollDecision.Decision.Complete,
            OcPollDecision.decide(inputs(sawActive = true, idleStreak = 5)),
        )
    }

    @Test
    fun pendingDoesNotMaskDeadline() {
        assertEquals(
            OcPollDecision.ErrKind.DEADLINE,
            errKind(OcPollDecision.decide(inputs(deadlineExceeded = true, hasPending = true))),
        )
    }

    @Test
    fun errMessagesDistinct() {
        val msgs = listOf(
            OcPollDecision.DEADLINE_ERROR,
            OcPollDecision.MESSAGES_ERROR,
            OcPollDecision.ACTIVE_ERROR,
            OcPollDecision.NEVER_ACTIVE_ERROR,
        )
        assertEquals(4, msgs.toSet().size)
    }

    // ---------------------------------------------------- baseline detection

    private fun item(id: String, kind: String, text: String) =
        OpenCodeChatItem(id = id, kind = kind, text = text)

    @Test
    fun baselineIdsFromSnapshot() {
        assertEquals(
            setOf("m1", "m2"),
            OcTurnBaseline.baselineIds(listOf(item("m1", "user", "a"), item("m2", "assistant", "b"))),
        )
    }

    @Test
    fun onlyBaselineTextIsNotNew() {
        val baseline = setOf("m1", "m2")
        assertFalse(
            OcTurnBaseline.hasNewAssistantText(
                baseline,
                listOf(item("m1", "user", "a"), item("m2", "assistant", "lama")),
            ),
        )
    }

    @Test
    fun newAssistantIdIsNew() {
        val baseline = setOf("m1", "m2")
        assertTrue(
            OcTurnBaseline.hasNewAssistantText(
                baseline,
                listOf(item("m2", "assistant", "lama"), item("m3", "assistant", "baru")),
            ),
        )
    }

    @Test
    fun blankAssistantAndNewUserDoNotCount() {
        val baseline = setOf("m1")
        assertFalse(
            OcTurnBaseline.hasNewAssistantText(
                baseline,
                listOf(item("m2", "assistant", "  "), item("m3", "user", "halo")),
            ),
        )
    }

    @Test
    fun sameIdChangedTextCountsForAskBaselineNotForPollIds() {
        val msgs = listOf(item("m2", "assistant", "berubah"))
        // Varian id (poll): id dikenal -> bukan baru.
        assertFalse(OcTurnBaseline.hasNewAssistantText(setOf("m2"), msgs))
        // Varian peta (askOpenCode): teks berubah -> baru, mengembalikan teksnya.
        assertEquals("berubah", OcTurnBaseline.newAssistantText(mapOf("m2" to "lama"), msgs))
    }

    @Test
    fun newAssistantTextReturnsLatestNewAndNullWhenNone() {
        val baseline = mapOf("m1" to "satu")
        val msgs = listOf(
            item("m1", "assistant", "satu"),
            item("m2", "assistant", "dua"),
            item("m3", "assistant", "tiga"),
        )
        assertEquals("tiga", OcTurnBaseline.newAssistantText(baseline, msgs))
        assertNull(OcTurnBaseline.newAssistantText(baseline, msgs.take(1)))
        assertNull(OcTurnBaseline.newAssistantText(baseline, emptyList()))
    }

    // ---------------------------------------------------- 404 classification

    @Test
    fun rustHttp404IsDefinitive() {
        assertTrue(OcHttpError.isNotFound("HTTP 404 Not Found: session not found"))
        assertTrue(OcHttpError.isNotFound("HTTP 404"))
    }

    @Test
    fun transportAndOtherErrorsAreNot404() {
        assertFalse(OcHttpError.isNotFound("Server OpenCode tidak terjangkau: timeout"))
        assertFalse(OcHttpError.isNotFound("HTTP 500 Internal Server Error: x"))
        // Fix round 1 / Minor-1: hanya awalan kontrak Rust yang sah —
        // "404" telanjang dan "HTTP 404" di tengah snippet bukan 404.
        assertFalse(OcHttpError.isNotFound("404"))
        assertFalse(OcHttpError.isNotFound("HTTP 500 Internal Server Error: HTTP 404 Not Found"))
        assertFalse(OcHttpError.isNotFound("gagal: HTTP 404 Not Found: x"))
        assertFalse(OcHttpError.isNotFound(null))
        assertFalse(OcHttpError.isNotFound(""))
    }

    // ---------------------------------------------------- pending shape (fix round 2 / Minor-B)

    @Test
    fun pendingShapeValidPasses() {
        // Form sah: objek + id terisi + fields hadir.
        assertEquals(
            null,
            OcPendingShape.malformedMessage(
                firstIsObject = true, idBlank = false,
                requiresFields = true, fieldsPresent = true,
            ),
        )
        // Izin sah: tanpa syarat fields.
        assertEquals(
            null,
            OcPendingShape.malformedMessage(
                firstIsObject = true, idBlank = false,
                requiresFields = false, fieldsPresent = false,
            ),
        )
    }

    @Test
    fun pendingShapeMalformedThrowsMessage() {
        // Elemen pertama bukan objek.
        assertEquals(
            OcPendingShape.INVALID_MESSAGE,
            OcPendingShape.malformedMessage(
                firstIsObject = false, idBlank = true,
                requiresFields = true, fieldsPresent = false,
            ),
        )
        // Id kosong pada objek yang sah bentuknya.
        assertEquals(
            OcPendingShape.INVALID_MESSAGE,
            OcPendingShape.malformedMessage(
                firstIsObject = true, idBlank = true,
                requiresFields = false, fieldsPresent = true,
            ),
        )
        // Form tanpa array fields.
        assertEquals(
            OcPendingShape.INVALID_MESSAGE,
            OcPendingShape.malformedMessage(
                firstIsObject = true, idBlank = false,
                requiresFields = true, fieldsPresent = false,
            ),
        )
        // fieldsPresent=false TIDAK masalah untuk izin (tidak disyaratkan).
        assertEquals(
            null,
            OcPendingShape.malformedMessage(
                firstIsObject = true, idBlank = false,
                requiresFields = false, fieldsPresent = false,
            ),
        )
    }

    // ---------------------------------------------------- workspace defer

    @Test
    fun deferOnlyWhenInFlightAndWorkspaceDiffers() {
        assertTrue(OcWorkspaceDefer.shouldDefer(true, "/ws/a", "/ws/b"))
        assertFalse(OcWorkspaceDefer.shouldDefer(false, "/ws/a", "/ws/b"))
        assertFalse(OcWorkspaceDefer.shouldDefer(true, "/ws/a", "/ws/a"))
        assertFalse(OcWorkspaceDefer.shouldDefer(true, null, "/ws/b"))
        assertTrue(OcWorkspaceDefer.shouldDefer(true, "/ws/a", ""))
    }

    @Test
    fun effectiveServerWorkspacePrefersStatusThenFallback() {
        assertEquals("/ws/a", OcWorkspaceDefer.effectiveServerWorkspace("/ws/a", "/ws/b"))
        assertEquals("/ws/b", OcWorkspaceDefer.effectiveServerWorkspace("", "/ws/b"))
        assertNull(OcWorkspaceDefer.effectiveServerWorkspace("", null))
    }

    // ---------------------------------------------------- list scroll predicates

    @Test
    fun isAtBottomTable() {
        // Tepat di bawah: item terakhir terlihat penuh.
        assertTrue(OcListScroll.isAtBottom(5, 4, 900, 900))
        assertTrue(OcListScroll.isAtBottom(5, 4, 800, 900))
        // Item terakhir terpotong -> belum bawah.
        assertFalse(OcListScroll.isAtBottom(5, 4, 950, 900))
        // Item terakhir belum terlihat.
        assertFalse(OcListScroll.isAtBottom(5, 3, 900, 900))
        // Daftar kosong / tak ada yang terlihat.
        assertFalse(OcListScroll.isAtBottom(0, -1, 0, 900))
        // Satu item pendek dalam viewport -> bawah.
        assertTrue(OcListScroll.isAtBottom(1, 0, 100, 900))
    }

    @Test
    fun clampTargetTable() {
        assertEquals(-1, OcListScroll.clampTarget(3, 0))
        assertEquals(-1, OcListScroll.clampTarget(0, -1))
        assertEquals(0, OcListScroll.clampTarget(0, 1))
        assertEquals(4, OcListScroll.clampTarget(9, 5))
        assertEquals(0, OcListScroll.clampTarget(-2, 5))
        assertEquals(2, OcListScroll.clampTarget(2, 5))
    }

    // ---------------------------------------------------- form answers

    private fun field(
        key: String,
        type: String = "string",
        required: Boolean = false,
        options: List<OpenCodeFormOptionUi> = emptyList(),
    ): OpenCodeFormFieldUi = OpenCodeFormFieldUi(
        key = key,
        title = key,
        type = type,
        options = options,
        required = required,
    )

    @Test
    fun requiredTextBlankMissingNonBlankAnswered() {
        val f = listOf(field("nama", required = true))
        assertTrue(OcFormAnswers.hasMissingRequired(f, emptyMap()))
        assertTrue(OcFormAnswers.hasMissingRequired(f, mapOf("nama" to listOf("  "))))
        assertTrue(OcFormAnswers.hasMissingRequired(f, mapOf("nama" to listOf(""))))
        assertFalse(OcFormAnswers.hasMissingRequired(f, mapOf("nama" to listOf("Budi"))))
    }

    @Test
    fun requiredOptionNeedsSelection() {
        val f = listOf(
            field(
                "mode",
                type = "select",
                required = true,
                options = listOf(
                    OpenCodeFormOptionUi("Cepat", "fast"),
                    OpenCodeFormOptionUi("Akurat", "accurate"),
                ),
            ),
        )
        assertTrue(OcFormAnswers.hasMissingRequired(f, emptyMap()))
        assertTrue(OcFormAnswers.hasMissingRequired(f, mapOf("mode" to listOf(""))))
        assertFalse(OcFormAnswers.hasMissingRequired(f, mapOf("mode" to listOf("Cepat"))))
    }

    @Test
    fun requiredBooleanNumberIntegerNeedParseable() {
        val b = listOf(field("setuju", type = "boolean", required = true))
        assertTrue(OcFormAnswers.hasMissingRequired(b, mapOf("setuju" to listOf("mungkin"))))
        assertFalse(OcFormAnswers.hasMissingRequired(b, mapOf("setuju" to listOf("true"))))
        assertFalse(OcFormAnswers.hasMissingRequired(b, mapOf("setuju" to listOf("false"))))

        val n = listOf(field("skor", type = "number", required = true))
        assertTrue(OcFormAnswers.hasMissingRequired(n, mapOf("skor" to listOf("abc"))))
        assertFalse(OcFormAnswers.hasMissingRequired(n, mapOf("skor" to listOf("0"))))
        // Fix round 1 / Minor-5: non-finite ter-parse sebagai Double
        // tapi adalah belum-terjawab (JSONObject.put menolaknya).
        assertTrue(OcFormAnswers.hasMissingRequired(n, mapOf("skor" to listOf("NaN"))))
        assertTrue(OcFormAnswers.hasMissingRequired(n, mapOf("skor" to listOf("Infinity"))))
        assertTrue(OcFormAnswers.hasMissingRequired(n, mapOf("skor" to listOf("1e999"))))

        val i = listOf(field("jumlah", type = "integer", required = true))
        assertTrue(OcFormAnswers.hasMissingRequired(i, mapOf("jumlah" to listOf("1.5"))))
        assertFalse(OcFormAnswers.hasMissingRequired(i, mapOf("jumlah" to listOf("3"))))
    }

    @Test
    fun optionalUnansweredNeverBlocks() {
        val f = listOf(field("opsional"), field("flag", type = "boolean"))
        assertFalse(OcFormAnswers.hasMissingRequired(f, emptyMap()))
    }

    @Test
    fun buildOmitsUnansweredFabrications() {
        val fields = listOf(
            field("teks"),
            field("flag", type = "boolean"),
            field("angka", type = "number"),
            field("bulat", type = "integer"),
            field("banyak", type = "multiselect"),
        )
        // Tak ada jawaban sama sekali (jalur Lewati {}): semua omit.
        assertTrue(OcFormAnswers.buildValues(fields, emptyMap()).isEmpty())
        // Jawaban tak ter-parse untuk numerik/boolean juga omit, bukan 0/false.
        val junk = mapOf(
            "flag" to listOf("ya"),
            "angka" to listOf("abc"),
            "bulat" to listOf(""),
            "banyak" to listOf(""),
        )
        assertTrue(OcFormAnswers.buildValues(fields, junk).isEmpty())
        // Fix round 1 / Minor-5: non-finite diomit, tidak pernah
        // mencapai JSONObject.put(Double) yang melempar.
        assertTrue(
            OcFormAnswers.buildValues(fields, mapOf("angka" to listOf("NaN"))).isEmpty()
        )
        assertTrue(
            OcFormAnswers.buildValues(fields, mapOf("angka" to listOf("Infinity"))).isEmpty()
        )
        assertTrue(
            OcFormAnswers.buildValues(fields, mapOf("angka" to listOf("1e999"))).isEmpty()
        )
    }

    @Test
    fun buildIncludesEnteredValuesPerType() {
        val fields = listOf(
            field("teks"),
            field("flag", type = "boolean"),
            field("angka", type = "number"),
            field("bulat", type = "integer"),
            field("banyak", type = "multiselect"),
            field("pilih", type = "select", options = listOf(OpenCodeFormOptionUi("Cepat", "fast"))),
        )
        val answers = mapOf(
            "teks" to listOf("halo"),
            "flag" to listOf("true"),
            "angka" to listOf("2.5"),
            "bulat" to listOf("7"),
            "banyak" to listOf("a", "b"),
            "pilih" to listOf("Cepat"),
        )
        val out = OcFormAnswers.buildValues(fields, answers)
        assertEquals("halo", out["teks"])
        assertEquals(true, out["flag"])
        assertEquals(2.5, out["angka"])
        assertEquals(7L, out["bulat"])
        assertEquals(listOf("a", "b"), out["banyak"])
        // Label opsi dipetakan ke value-nya (perilaku builder lama).
        assertEquals("fast", out["pilih"])
    }

    @Test
    fun buildTextEmptyStringIsEnteredAnswer() {
        val fields = listOf(field("teks"))
        // Kunci hadir dengan string kosong (diketik lalu dihapus) = jawaban teks.
        assertEquals("", OcFormAnswers.buildValues(fields, mapOf("teks" to listOf("")))["teks"])
        // Tanpa kunci = tak terjawab = omit.
        assertFalse(OcFormAnswers.buildValues(fields, emptyMap()).containsKey("teks"))
    }

    @Test
    fun buildFalseAndZeroWhenActuallyAnswered() {
        val fields = listOf(
            field("flag", type = "boolean"),
            field("angka", type = "number"),
            field("bulat", type = "integer"),
        )
        val out = OcFormAnswers.buildValues(
            fields,
            mapOf(
                "flag" to listOf("false"),
                "angka" to listOf("0"),
                "bulat" to listOf("0"),
            ),
        )
        assertEquals(false, out["flag"])
        assertEquals(0.0, out["angka"])
        assertEquals(0L, out["bulat"])
    }
}

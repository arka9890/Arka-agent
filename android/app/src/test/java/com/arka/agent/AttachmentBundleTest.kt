package com.arka.agent

import com.arka.agent.core.ArkaRepo
import com.arka.agent.core.AttachmentCaps
import com.arka.agent.core.AttachmentRef
import com.arka.agent.core.escapeJsonString
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/**
 * Uji murni bundel lampiran AND-T7: gerbang agregat (I-12), escape JSON
 * [AttachmentRef.toJson] (M-11), sanitize nama tampil (S-9), dan encoder
 * segmen path (B-M13 bagian Kotlin).
 */
class AttachmentBundleTest {

    private val mib = 1024L * 1024

    // ----------------------------------------------------- AttachmentCaps

    @Test
    fun capsExactlyAtCountAccepted() {
        val sizes = List(AttachmentCaps.MAX_COUNT) { 1L }
        assertAccepted(sizes)
        val selection = AttachmentCaps.selectWithinCaps(emptyList(), sizes)
        assertEquals(AttachmentCaps.MAX_COUNT, selection.acceptedIndices.size)
        assertEquals(0, selection.rejectedForCount)
        assertEquals(0, selection.rejectedForSize)
    }

    @Test
    fun capsOverCountRejected() {
        val sizes = List(AttachmentCaps.MAX_COUNT + 1) { 1L }
        assertEquals(AttachmentCaps.RejectReason.COUNT, AttachmentCaps.rejectReason(sizes))
        val selection = AttachmentCaps.selectWithinCaps(emptyList(), sizes)
        assertEquals(AttachmentCaps.MAX_COUNT, selection.acceptedIndices.size)
        assertEquals(1, selection.rejectedForCount)
    }

    @Test
    fun capsExistingCountBlocksNewcomers() {
        val existing = List(AttachmentCaps.MAX_COUNT) { 1L }
        val selection = AttachmentCaps.selectWithinCaps(existing, listOf(1L, 1L))
        assertEquals(emptyList<Int>(), selection.acceptedIndices)
        assertEquals(2, selection.rejectedForCount)
    }

    @Test
    fun capsExactlyAtAggregateAccepted() {
        val sizes = listOf(16 * mib, 16 * mib)
        assertEquals(AttachmentCaps.MAX_AGGREGATE_BYTES, sizes.sum())
        assertNull(AttachmentCaps.rejectReason(sizes))
    }

    @Test
    fun capsOneByteOverAggregateRejected() {
        val sizes = listOf(AttachmentCaps.MAX_AGGREGATE_BYTES, 1L)
        assertEquals(
            AttachmentCaps.RejectReason.AGGREGATE_SIZE,
            AttachmentCaps.rejectReason(sizes),
        )
    }

    @Test
    fun capsUnknownSizesCountOnly() {
        // -1 (SIZE tak diketahui) tidak menambah byte, hanya jumlah.
        val unknowns = List(AttachmentCaps.MAX_COUNT) { -1L }
        assertNull(AttachmentCaps.rejectReason(unknowns))
        val selection = AttachmentCaps.selectWithinCaps(emptyList(), unknowns + 5 * mib)
        assertEquals(AttachmentCaps.MAX_COUNT, selection.acceptedIndices.size)
        assertEquals(1, selection.rejectedForCount)
        assertEquals(0, selection.rejectedForSize)
    }

    @Test
    fun capsSubsetSkipsOversizeKeepsSmallerThatFits() {
        val selection = AttachmentCaps.selectWithinCaps(
            emptyList(),
            listOf(30 * mib, 5 * mib, 1 * mib),
        )
        assertEquals(listOf(0, 2), selection.acceptedIndices)
        assertEquals(0, selection.rejectedForCount)
        assertEquals(1, selection.rejectedForSize)
    }

    @Test
    fun capsExistingAggregateLeavesOnlyRemainder() {
        val selection = AttachmentCaps.selectWithinCaps(
            listOf(31 * mib),
            listOf(2 * mib, 1 * mib),
        )
        assertEquals(listOf(1), selection.acceptedIndices)
        assertEquals(1, selection.rejectedForSize)
    }

    // --------------------------------------------------- escapeJsonString

    @Test
    fun escapePlainUnchanged() {
        assertEquals("\"abc.txt\"", escapeJsonString("abc.txt"))
    }

    @Test
    fun escapeQuoteAndBackslash() {
        assertEquals("\"a\\\"b\\\\c\"", escapeJsonString("a\"b\\c"))
    }

    @Test
    fun escapeNewlineTabCarriageReturn() {
        assertEquals("\"a\\nb\\tc\\rd\"", escapeJsonString("a\nb\tc\rd"))
    }

    @Test
    fun escapeBackspaceFormFeed() {
        assertEquals("\"\\b\\f\"", escapeJsonString("\b\u000C"))
    }

    @Test
    fun escapeControlCharAsUnicode() {
        assertEquals("\"\\u0001\"", escapeJsonString("\u0001"))
        assertEquals("\"\\u001f\"", escapeJsonString("\u001F"))
    }

    @Test
    fun escapeUnicodeAndDelPassThrough() {
        assertEquals("\"café-日本\"", escapeJsonString("café-日本"))
        assertEquals("\"a\u007Fb\"", escapeJsonString("a\u007Fb"))
    }

    @Test
    fun attachmentToJsonEscapesNameAndKeepsShape() {
        val ref = AttachmentRef(
            uri = "content://media/1",
            name = "baris\nbaru\t\"kutip\"\\.txt",
            kind = "text",
        )
        assertEquals(
            "{\"path\":\"content://media/1\",\"kind\":\"text\"," +
                "\"name\":\"baris\\nbaru\\t\\\"kutip\\\"\\\\.txt\"}",
            ref.toJson(),
        )
    }

    @Test
    fun attachmentToJsonDoesNotCarrySizeField() {
        val ref = AttachmentRef(uri = "content://x/1", name = "a.png", kind = "image", size = 42)
        assertEquals(
            "{\"path\":\"content://x/1\",\"kind\":\"image\",\"name\":\"a.png\"}",
            ref.toJson(),
        )
    }

    // --------------------------------------------------- sanitizeDisplayName

    @Test
    fun sanitizeStripsTraversalAndAbsoluteDirs() {
        assertEquals("evil.txt", ArkaRepo.sanitizeDisplayName("../evil.txt"))
        assertEquals("path.txt", ArkaRepo.sanitizeDisplayName("/abs/path.txt"))
        assertEquals("c.txt", ArkaRepo.sanitizeDisplayName("a/b/c.txt"))
        assertEquals("win.txt", ArkaRepo.sanitizeDisplayName("..\\win.txt"))
        assertEquals("win.txt", ArkaRepo.sanitizeDisplayName("a\\b\\win.txt"))
    }

    @Test
    fun sanitizeEmptyAndDotOnlyFallBackToFile() {
        assertEquals("file", ArkaRepo.sanitizeDisplayName(""))
        assertEquals("file", ArkaRepo.sanitizeDisplayName(null))
        assertEquals("file", ArkaRepo.sanitizeDisplayName("   "))
        assertEquals("file", ArkaRepo.sanitizeDisplayName("."))
        assertEquals("file", ArkaRepo.sanitizeDisplayName(".."))
        assertEquals("file", ArkaRepo.sanitizeDisplayName("\u0001\u0002"))
    }

    @Test
    fun sanitizeStripsLeadingDots() {
        assertEquals("hidden", ArkaRepo.sanitizeDisplayName(".hidden"))
        assertEquals("hidden", ArkaRepo.sanitizeDisplayName("..hidden"))
    }

    @Test
    fun sanitizeStripsDotSpaceDotSequences() {
        // Fix round 1 / M-5: trim dan strip titik-depan berselang sampai
        // stabil — ". .hidden" dulu lolos sebagai ".hidden".
        assertEquals("hidden", ArkaRepo.sanitizeDisplayName(". .hidden"))
        assertEquals("foo", ArkaRepo.sanitizeDisplayName(" . ..foo "))
    }

    @Test
    fun sanitizeKeepsNormalNamesAndStripsControls() {
        assertEquals("normal name.pdf", ArkaRepo.sanitizeDisplayName("normal name.pdf"))
        assertEquals("ab.txt", ArkaRepo.sanitizeDisplayName("a\u0001b.txt"))
        assertEquals("spaced.txt", ArkaRepo.sanitizeDisplayName("  spaced.txt  "))
    }

    // --------------------------------------------------- encodePathSegment

    @Test
    fun segmentEncoderLeavesUnreservedAndPlainIds() {
        assertEquals("Az09-._~", ArkaRepo.encodePathSegment("Az09-._~"))
        assertEquals("ses_123-abc.DEF", ArkaRepo.encodePathSegment("ses_123-abc.DEF"))
    }

    @Test
    fun segmentEncoderEncodesSpaceAsPercent20NotPlus() {
        assertEquals("a%20b", ArkaRepo.encodePathSegment("a b"))
    }

    @Test
    fun segmentEncoderEncodesSlashPlusPercent() {
        assertEquals("a%2Fb", ArkaRepo.encodePathSegment("a/b"))
        assertEquals("a%2Bb", ArkaRepo.encodePathSegment("a+b"))
        assertEquals("a%25b", ArkaRepo.encodePathSegment("a%b"))
        assertEquals("a%3Fb%26c%3Dd", ArkaRepo.encodePathSegment("a?b&c=d"))
    }

    @Test
    fun segmentEncoderEncodesUnicodeAsUtf8Percent() {
        assertEquals("caf%C3%A9", ArkaRepo.encodePathSegment("café"))
        assertEquals("%E6%97%A5%E6%9C%AC", ArkaRepo.encodePathSegment("日本"))
    }

    @Test
    fun segmentEncoderEmptyStaysEmpty() {
        assertEquals("", ArkaRepo.encodePathSegment(""))
    }

    private fun assertAccepted(sizes: List<Long>) {
        assertNull(AttachmentCaps.rejectReason(sizes))
    }
}

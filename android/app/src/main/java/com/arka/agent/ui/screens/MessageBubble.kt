package com.arka.agent.ui.screens

import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Download
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material.icons.outlined.Description
import androidx.compose.material.icons.outlined.PictureAsPdf
import androidx.compose.material.icons.outlined.PlayCircle
import androidx.compose.material.icons.outlined.Reply
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import com.arka.agent.ChatEngine
import com.arka.agent.ui.tr
import com.arka.agent.core.Message
import com.arka.agent.ui.theme.clay
import java.io.File
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import androidx.compose.ui.text.font.FontStyle

data class Attachment(
    val path: String,
    val kind: String,
    val name: String,
)


/** Jam (HH:mm) lokal dari stempel waktu milidetik epoch. */
private fun chatTimeLabel(ms: Long): String {
    if (ms <= 0) return ""
    val fmt = java.text.SimpleDateFormat("HH:mm", java.util.Locale.getDefault())
    return fmt.format(java.util.Date(ms))
}

/** 1234 → "1.2K" supaya angka besar tetap ringkas. */
private fun formatTokens(n: Long): String = when {
    n >= 1_000_000 -> String.format(java.util.Locale.US, "%.1fM", n / 1_000_000.0)
    n >= 1_000 -> String.format(java.util.Locale.US, "%.1fK", n / 1_000.0)
    else -> n.toString()
}

private fun parseAttachments(json: String): List<Attachment> = runCatching {
    val arr = org.json.JSONArray(json)
    (0 until arr.length()).map { i ->
        val o = arr.getJSONObject(i)
        val path = o.optString("path")
        Attachment(
            path = path,
            kind = o.optString("kind", "text"),
            // Nama disimpan saat memilih (SAF); fallback untuk pesan lama.
            name = o.optString("name").ifBlank { path.substringAfterLast('/') },
        )
    }
}.getOrDefault(emptyList())

/**
 * Bubble pesan.
 *
 * User: rata kanan, warna aksen. AI: rata kiri, permukaan clay.
 * `streaming = true` menambahkan kursor berkedip di akhir teks.
 *
 * Untuk bubble jawaban yang sedang berjalan, [steps] berisi langkah tool yang
 * sudah/sedang dijalankan. Panelnya dilipat supaya riwayat tidak tenggelam
 * oleh output perintah, tapi tetap terbuka sendiri selama ada yang berjalan.
 */
@Composable
fun MessageBubble(
    message: Message,
    /** Beri penanda sesaat saat kutipan reply diketuk. */
    highlighted: Boolean = false,
    streaming: Boolean = false,
    steps: List<ChatEngine.ToolStep> = emptyList(),
    stepsRunning: Boolean = false,
    status: String = "",
    resolveFile: (String) -> File = { File(it) },
    onOpenFile: (String) -> Unit = {},
    onCopy: (String) -> Unit = {},
    onDownload: (String) -> Unit = {},
    onReply: (Message) -> Unit = {},
    /** Callback untuk mengambil pesan yang di-reply (opsional). */
    onFetchReplyMessage: ((String, (Message?) -> Unit) -> Unit)? = null,
    /** Ketuk kutipan → lompat ke pesan aslinya. */
    onJumpToReply: (String) -> Unit = {},
) {
    val isUser = message.role == "user"
    val attachments = remember(message.attachments) { parseAttachments(message.attachments) }
    // State untuk kutipan reply
    var repliedMessage by remember(message.replyTo) { mutableStateOf<Message?>(null) }
    var repliedText by remember(message.replyTo) { mutableStateOf<String?>(null) }
    var menu by remember { mutableStateOf(false) }

    // Ambil pesan yang di-reply untuk kutipan
    LaunchedEffect(message.replyTo) {
        val replyId = message.replyTo
        if (replyId != null && onFetchReplyMessage != null) {
            onFetchReplyMessage(replyId) { msg ->
                repliedMessage = msg
                repliedText = if (msg != null) {
                    val siapa = if (msg.role == "user") "pengguna" else "asisten"
                    "Membalas ${siapa}: ${msg.content.take(60)}"
                } else {
                    "Membalas pesan (tidak ditemukan)"
                }
            }
        } else if (replyId != null) {
            repliedText = "Membalas pesan"
        } else {
            repliedText = null
        }
    }

    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = if (isUser) Arrangement.End else Arrangement.Start,
    ) {
        Column(
            modifier = Modifier
                .widthIn(max = 320.dp)
                .clip(
                    RoundedCornerShape(
                        topStart = 20.dp,
                        topEnd = 20.dp,
                        bottomStart = if (isUser) 20.dp else 6.dp,
                        bottomEnd = if (isUser) 6.dp else 20.dp,
                    ),
                )
                .background(
                    if (highlighted) clay.accentSoft
                    else if (isUser) clay.userBubble
                    else clay.aiBubble,
                )
                .padding(horizontal = 14.dp, vertical = 10.dp),
        ) {
            if (attachments.isNotEmpty()) {
                attachments.forEach { att ->
                    AttachmentPreview(att, resolveFile, onOpenFile, onDownload)
                    Spacer(Modifier.height(6.dp))
                }
            }
            // Kutipan pesan yang di-reply (seperti WhatsApp/Telegram).
            if (repliedText != null) {
                Column(
                    Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(8.dp))
                        .clickable { onJumpToReply(message.replyTo.orEmpty()) }
                        .background(
                            if (isUser) clay.onUserBubble.copy(alpha = 0.18f)
                            else clay.accentSoft
                        )
                        .padding(horizontal = 8.dp, vertical = 4.dp),
                ) {
                    Text(
                        text = repliedMessage?.let { rm ->
                            (if (rm.role == "user") {
                                tr("Pengguna", "User", "ユーザー")
                            } else {
                                tr("Asisten", "Assistant", "アシスタント")
                            }) + " ▾"
                        } ?: tr("Balasan", "Reply", "返信"),
                        style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Bold),
                        color = if (isUser) clay.onUserBubble.copy(alpha = 0.9f) else clay.accent,
                    )
                    Spacer(Modifier.height(2.dp))
                    Text(
                        text = repliedMessage?.content?.take(80)
                            ?: repliedText?.take(80)
                            ?: tr("Membalas pesan", "Replying to a message", "メッセージに返信"),
                        style = MaterialTheme.typography.bodySmall,
                        color = if (isUser) clay.onUserBubble.copy(alpha = 0.85f) else clay.onSurface,
                        maxLines = 2,
                        overflow = androidx.compose.ui.text.style.TextOverflow.Ellipsis,
                    )
                }
                Spacer(Modifier.height(6.dp))
            }
            // Panel aktivitas hanya untuk jawaban AI yang sedang berjalan.
            if (!isUser && steps.isNotEmpty()) {
                ActivityPanel(steps = steps, running = stepsRunning)
                Spacer(Modifier.height(6.dp))
            }
            if (message.content.isEmpty() && streaming) {
                // Belum ada token: tampilkan status nyata (mis. "Tool 1/2
                // berjalan…") supaya layar tidak terlihat diam.
                ThinkingLine(status.ifBlank { tr("Menyiapkan jawaban…", "Preparing…", "準備中…") })
            } else {
                MarkdownText(
                    text = message.content,
                    color = if (isUser) clay.onUserBubble else clay.onSurface,
                    showCursor = streaming,
                )
            }
            if (!streaming) {
                Row(
                    Modifier.fillMaxWidth().padding(top = 2.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.End,
                ) {
                    // Jam balasan + token yang dipakai (kalau diketahui) di
                    // kiri, tombol aksi di kanan.
                    Text(
                        text = buildString {
                            append(chatTimeLabel(message.createdAt))
                            if (!isUser && message.tokens > 0) {
                                append("  ·  ")
                                append(formatTokens(message.tokens))
                                append(" token")
                            }
                        },
                        style = MaterialTheme.typography.labelSmall,
                        color = if (isUser) {
                            clay.onUserBubble.copy(alpha = 0.7f)
                        } else {
                            clay.muted
                        },
                        modifier = Modifier.weight(1f),
                    )
                    IconButton(
                        onClick = { onCopy(message.content) },
                        modifier = Modifier.size(26.dp),
                    ) {
                        Icon(
                            Icons.Outlined.ContentCopy,
                            tr("Salin pesan", "Copy message", "メッセージをコピー"),
                            tint = if (isUser) {
                                Color.White.copy(alpha = 0.85f)
                            } else {
                                clay.muted
                            },
                            modifier = Modifier.size(16.dp),
                        )
                    }
                    IconButton(
                        onClick = { menu = true },
                        modifier = Modifier.size(26.dp),
                    ) {
                        Icon(
                            Icons.Outlined.Reply,
                            tr("Balas", "Reply", "返信"),
                            tint = if (isUser) {
                                Color.White.copy(alpha = 0.85f)
                            } else {
                                clay.muted
                            },
                            modifier = Modifier.size(16.dp),
                        )
                    }
                }
                DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                    DropdownMenuItem(
                        text = { Text(tr("Balas", "Reply", "返信")) },
                        onClick = {
                            menu = false
                            onReply(message)
                        },
                    )
                    androidx.compose.material3.Divider()
                    DropdownMenuItem(
                        text = { Text(tr("Salin", "Copy", "コピー")) },
                        onClick = {
                            menu = false
                            onCopy(message.content)
                        },
                    )
                }
            }
        }
    }
}

/**
 * Baris "sedang berpikir" sebelum token pertama tiba.
 *
 * Hanya tampil di dalam bubble jawaban yang sedang berjalan; begitu ada teks,
 * baris ini hilang sendiri. Tujuannya satu: pengguna tahu aplikasi sedang
 * bekerja, bukan menggantung.
 */
@Composable
private fun ThinkingLine(status: String) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        androidx.compose.material3.CircularProgressIndicator(
            modifier = Modifier.size(12.dp),
            color = clay.accent,
            strokeWidth = 2.dp,
        )
        Spacer(Modifier.width(6.dp))
        Text(
            status,
            style = MaterialTheme.typography.labelSmall,
            color = clay.muted,
        )
    }
}

/**
 * Preview lampiran di dalam bubble.
 *
 * Gambar dirender sebagai thumbnail (dibatasi 200x200 sesuai PRD), teks
 * ditampilkan beberapa baris pertama, video/PDF/binary hanya metadata +
 * tombol — file besar tidak boleh didekode ke memori di tengah chat.
 */
@Composable
private fun AttachmentPreview(
    att: Attachment,
    resolveFile: (String) -> File,
    onOpenFile: (String) -> Unit,
    onDownload: (String) -> Unit,
) {
    // Lampiran SAF berupa URI content:// — tidak bisa diubah jadi File.
    // Path workspace lama tetap diresolusi relatif ke root workspace.
    val isUri = att.path.startsWith("content://")
    val file = remember(att.path) {
        if (isUri) File("") else resolveFile(att.path)
    }
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .background(Color.Black.copy(alpha = 0.18f))
            .clickable { onOpenFile(att.path) }
            .padding(8.dp),
    ) {
        when (att.kind) {
            "image" -> if (isUri) {
                UriImageThumbnail(att.path, att.name)
            } else {
                ImageThumbnail(file)
            }
            "video" -> Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(Icons.Outlined.PlayCircle, "Putar video", tint = Color.White)
                Spacer(Modifier.width(8.dp))
                Text(
                    att.name,
                    style = MaterialTheme.typography.bodySmall,
                    color = Color.White,
                )
            }
            "pdf" -> Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(Icons.Outlined.PictureAsPdf, "PDF", tint = Color.White)
                Spacer(Modifier.width(8.dp))
                Text(
                    att.name,
                    style = MaterialTheme.typography.bodySmall,
                    color = Color.White,
                )
            }
            else -> Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(Icons.Outlined.Description, tr("File", "File", "ファイル"), tint = Color.White)
                Spacer(Modifier.width(8.dp))
                Column {
                    Text(
                        att.name,
                        style = MaterialTheme.typography.bodySmall,
                        color = Color.White,
                    )
                    // Ukuran file SAF tidak selalu tersedia di pesan lama;
                    // tampilkan hanya bisa dibaca dari file workspace.
                    if (!isUri) {
                        Text(
                            if (file.exists()) "${file.length() / 1024} KB" else tr(
                                "tidak ditemukan", "not found", "見つかりません",
                            ),
                            style = MaterialTheme.typography.labelSmall,
                            color = Color.White.copy(alpha = 0.7f),
                        )
                    }
                }
            }
        }

            // Tombol unduh langsung dari bubble chat.
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 4.dp),
                horizontalArrangement = Arrangement.End,
            ) {
                IconButton(
                    onClick = { onDownload(att.path) },
                    modifier = Modifier.size(32.dp),
                ) {
                    Icon(
                        Icons.Outlined.Download,
                        tr("Unduh", "Download", "ダウンロード"),
                        tint = Color.White.copy(alpha = 0.85f),
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
    }
}

/**
 * Thumbnail gambar dari URI SAF (`content://`).
 *
 * Stream dibuka lewat ContentResolver; `inSampleSize` dihitung dari batas
 * decode supaya gambar 4000px tidak memenuhi RAM hanya untuk thumbnail.
 */
@Composable
private fun UriImageThumbnail(uri: String, name: String) {
    val context = androidx.compose.ui.platform.LocalContext.current
    var bitmap by remember(uri) { mutableStateOf<android.graphics.Bitmap?>(null) }
    var failed by remember(uri) { mutableStateOf(false) }

    LaunchedEffect(uri) {
        bitmap = withContext(Dispatchers.IO) {
            runCatching {
                val resolver = context.contentResolver
                val bounds = android.graphics.BitmapFactory.Options().apply {
                    inJustDecodeBounds = true
                }
                resolver.openInputStream(android.net.Uri.parse(uri))?.use {
                    android.graphics.BitmapFactory.decodeStream(it, null, bounds)
                }
                if (bounds.outWidth <= 0) return@runCatching null
                var sample = 1
                while (bounds.outWidth / sample > 400 || bounds.outHeight / sample > 400) {
                    sample *= 2
                }
                val opts = android.graphics.BitmapFactory.Options().apply { inSampleSize = sample }
                resolver.openInputStream(android.net.Uri.parse(uri))?.use {
                    android.graphics.BitmapFactory.decodeStream(it, null, opts)
                }
            }.getOrNull()
        }
        failed = bitmap == null
    }

    val image = bitmap
    when {
        image != null -> androidx.compose.foundation.Image(
            bitmap = image.asImageBitmap(),
            contentDescription = name,
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 140.dp, max = 240.dp)
                .clip(RoundedCornerShape(10.dp)),
            contentScale = ContentScale.Crop,
        )
        failed -> Text(
            tr("Gambar tidak bisa dibaca", "Image could not be read", "画像を読み込めません"),
            style = MaterialTheme.typography.labelSmall,
            color = Color.White.copy(alpha = 0.8f),
        )
        else -> Text(
            tr("Memuat gambar…", "Loading image…", "画像を読み込み中…"),
            style = MaterialTheme.typography.labelSmall,
            color = Color.White.copy(alpha = 0.8f),
        )
    }
}

@Composable
private fun ImageThumbnail(file: File) {
    var bitmap by remember(file.path) { mutableStateOf<android.graphics.Bitmap?>(null) }

    LaunchedEffect(file.path) {
        bitmap = withContext(Dispatchers.IO) {
            runCatching {
                val path = file.path
                if (!file.isFile) return@runCatching null
                // Decode dengan inSampleSize supaya gambar 4000px tidak
                // menghabiskan RAM hanya untuk thumbnail 200px.
                val bounds = android.graphics.BitmapFactory.Options().apply {
                    inJustDecodeBounds = true
                }
                android.graphics.BitmapFactory.decodeFile(path, bounds)
                var sample = 1
                while (bounds.outWidth / sample > 400 || bounds.outHeight / sample > 400) {
                    sample *= 2
                }
                android.graphics.BitmapFactory.decodeFile(
                    path,
                    android.graphics.BitmapFactory.Options().apply { inSampleSize = sample },
                )
            }.getOrNull()
        }
    }

    val image = bitmap
    if (image == null) {
        Text(
            tr("Gambar tidak bisa dibaca", "Image could not be read", "画像を読み込めません"),
            style = MaterialTheme.typography.labelSmall,
            color = Color.White.copy(alpha = 0.8f),
        )
    } else {
        androidx.compose.foundation.Image(
            bitmap = image.asImageBitmap(),
            contentDescription = "Lampiran gambar",
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 140.dp, max = 240.dp)
                .clip(RoundedCornerShape(10.dp)),
            contentScale = ContentScale.Crop,
        )
    }
}

/**
 * Markdown minimal.
 *
 * Tidak memakai library markdown: PRD hanya butuh code block + bold/italic,
 * dan parser ini menghindari satu dependensi + satu Compose-renderer besar.
 */
@Composable
fun MarkdownText(
    text: String,
    color: Color,
    showCursor: Boolean = false,
) {
    val blocks = remember(text) { splitCodeBlocks(text) }
    Column {
        blocks.forEach { block ->
            if (block.isCode) {
                CodeBlock(block.text)
            } else {
                Text(
                    text = inlineMarkdown(block.text),
                    style = MaterialTheme.typography.bodyMedium,
                    color = color,
                )
            }
        }
        if (showCursor) {
            // Kursor berkedip: hanya alpha yang dianimasikan (bukan layout),
            // jadi tiap frame tidak memicu re-layout bubble streaming.
            val cursorTransition = rememberInfiniteTransition(label = "typing-cursor")
            val cursorAlpha by cursorTransition.animateFloat(
                initialValue = 0.2f,
                targetValue = 1f,
                animationSpec = infiniteRepeatable(
                    animation = tween(durationMillis = 600),
                    repeatMode = RepeatMode.Reverse,
                ),
                label = "typing-cursor-alpha",
            )
            Text(
                "▍",
                color = clay.accent.copy(alpha = cursorAlpha),
                style = MaterialTheme.typography.bodyMedium,
            )
        }
    }
}

private data class Block(val text: String, val isCode: Boolean, val lang: String = "")

private fun splitCodeBlocks(text: String): List<Block> {
    if (!text.contains("```")) return listOf(Block(text, false))
    val out = mutableListOf<Block>()
    val parts = text.split("```")
    parts.forEachIndexed { index, part ->
        if (index % 2 == 0) {
            if (part.isNotEmpty()) out += Block(part, false)
        } else {
            val lang = part.lineSequence().firstOrNull()?.trim().orEmpty()
            val body = part.removePrefix(lang).trimStart('\n')
            out += Block(body.trimEnd('\n'), true, lang)
        }
    }
    return out
}

@Composable
private fun CodeBlock(code: String) {
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 4.dp)
            .clip(RoundedCornerShape(10.dp))
            .background(Color.Black.copy(alpha = 0.35f))
            .padding(10.dp),
    ) {
        Text(
            text = code,
            style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
            color = Color(0xFFE6E6F0),
        )
    }
}

/**
 * Terapkan **tebal**, *miring*, dan `kode` ke satu paragraf.
 *
 * Dulu setiap karakter membuat `text.substring(i)` — salinan sisa teks
 * sepanjang n-i. Untuk jawaban 10.000 karakter itu berarti puluhan juta
 * karakter disalin (dan langsung jadi sampah) **setiap kali** teks berubah.
 * Karena fungsi ini juga dipakai bubble streaming yang berubah tiap token,
 * GC tidak pernah tenang. Sekarang penanda dicari dengan indeks dan bagian
 * teks disalin sekali lewat `append(text, start, end)`.
 */
private fun inlineMarkdown(text: String): AnnotatedString = buildAnnotatedString {
    var i = 0
    val n = text.length
    while (i < n) {
        // `startsWith(text, offset)` tidak menyalin string seperti
        // `text.substring(i).startsWith(...)`.
        if (text.startsWith("**", i)) {
            val end = text.indexOf("**", i + 2)
            if (end > 0) {
                withStyle(SpanStyle(fontWeight = FontWeight.Bold)) {
                    append(text, i + 2, end)
                }
                i = end + 2
                continue
            }
        }
        if (text[i] == '`') {
            val end = text.indexOf('`', i + 1)
            if (end > 0) {
                withStyle(SpanStyle(fontFamily = FontFamily.Monospace)) {
                    append(text, i + 1, end)
                }
                i = end + 1
                continue
            }
        }
        if (text[i] == '*') {
            val end = text.indexOf('*', i + 1)
            if (end > 0) {
                withStyle(SpanStyle(fontStyle = FontStyle.Italic)) {
                    append(text, i + 1, end)
                }
                i = end + 1
                continue
            }
        }
        append(text[i])
        i++
    }
}


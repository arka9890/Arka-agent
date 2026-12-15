package com.arka.agent.ui.screens

import android.graphics.BitmapFactory
import android.media.MediaMetadataRetriever
import android.media.MediaPlayer
import android.net.Uri
import android.widget.MediaController
import android.widget.VideoView
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.PlayCircle
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.core.content.FileProvider
import com.arka.agent.core.ApprovalRequest
import com.arka.agent.core.FilePreview
import com.arka.agent.core.QuestionRequest
import com.arka.agent.ui.components.ClayCard
import com.arka.agent.ui.components.ClayPill
import com.arka.agent.ui.theme.Space
import com.arka.agent.ui.theme.clay
import com.arka.agent.ui.tr
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Kartu persetujuan: model menunggu sampai pengguna menekan Izinkan/Tolak.
 *
 * [sessionTitle] adalah judul sesi asal persetujuan (cermin
 * [QuestionCardDialog]): beberapa sesi bisa menunggu persetujuan bersamaan
 * dan kartu harus menyebut milik sesi mana. [fromOtherSession] menandai
 * kartu yang bukan milik sesi aktif.
 */
@Composable
fun ApprovalCardDialog(
    request: ApprovalRequest,
    onApprove: () -> Unit,
    onReject: () -> Unit,
    onApproveSession: () -> Unit = {},
    sessionTitle: String? = null,
    fromOtherSession: Boolean = false,
) {
    Dialog(
        onDismissRequest = onReject,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Box(
            Modifier
                .fillMaxSize()
                .background(Color(0x99000000)),
            contentAlignment = Alignment.Center,
        ) {
            ClayCard(
                Modifier
                    .fillMaxWidth()
                    .padding(Space.lg),
            ) {
                Text(
                    tr("Persetujuan aksi", "Action approval", "操作の承認"),
                    style = MaterialTheme.typography.titleMedium,
                )
                // Label sesi: pembeda utama saat dua sesi berjalan bersamaan
                // (pola yang sama dengan QuestionCardDialog).
                val sessionLabel = sessionTitle?.takeIf { it.isNotBlank() }
                    ?: request.sessionId.takeIf { it.isNotBlank() }?.takeLast(6)
                if (sessionLabel != null) {
                    Spacer(Modifier.height(Space.xs))
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        ClayPill(
                            text = tr(
                                "Sesi: $sessionLabel",
                                "Session: $sessionLabel",
                                "セッション: $sessionLabel",
                            ),
                            color = clay.accent,
                        )
                        if (fromOtherSession) {
                            Spacer(Modifier.width(Space.xs))
                            ClayPill(
                                text = tr("Bukan sesi aktif", "Not the open session", "表示中のセッションではありません"),
                                color = clay.muted,
                            )
                        }
                    }
                }
                Spacer(Modifier.height(Space.sm))
                Text(
                    request.action,
                    style = MaterialTheme.typography.bodyMedium,
                    color = clay.accent,
                )
                if (request.target.isNotBlank()) {
                    Text(
                        "Target: ${request.target}",
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.muted,
                    )
                }
                if (request.detail.isNotBlank()) {
                    Spacer(Modifier.height(Space.xs))
                    Text(
                        request.detail,
                        style = MaterialTheme.typography.bodySmall,
                        modifier = Modifier.verticalScroll(rememberScrollState()).heightIn(max = 220.dp),
                    )
                }
                Spacer(Modifier.height(Space.md))
                Row(
                    Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.End,
                ) {
                    TextButton(onClick = onReject) {
                        Text(tr("Tolak", "Reject", "拒否"))
                    }
                    Spacer(Modifier.width(Space.xs))
                    // Izin bertingkat hanya untuk tool yang memang tidak bisa
                    // dibatasi per operasi (`run_command`). Default-nya tetap
                    // "sekali", jadi pengguna harus memilih naik sendiri.
                    if (request.allowSession) {
                        TextButton(onClick = onApproveSession) {
                            Text(tr("Izinkan sesi ini", "Allow for session", "このセッションで許可"))
                        }
                        Spacer(Modifier.width(Space.xs))
                    }
                    Button(onClick = onApprove) {
                        Text(
                            if (request.allowSession) {
                                tr("Izinkan sekali", "Allow once", "1 回だけ許可")
                            } else {
                                tr("Izinkan", "Allow", "許可")
                            }
                        )
                    }
                }
            }
        }
    }
}

/**
 * Kartu pertanyaan pilihan ganda dari model.
 *
 * [sessionTitle] adalah judul sesi asal pertanyaan. Pengguna bisa menjalankan
 * beberapa sesi sekaligus; tanpa label ini kartu dari sesi latar belakang
 * terlihat sama dengan kartu sesi yang sedang dibuka. `null`/kosong berarti
 * judul sesi belum termuat — label jatuh ke potongan id sesi.
 *
 * [fromOtherSession] menandai pertanyaan yang bukan milik sesi aktif, supaya
 * pengguna tidak menjawab sambil mengira itu sesi yang sedang dilihat.
 */
@Composable
fun QuestionCardDialog(
    request: QuestionRequest,
    onAnswer: (Int) -> Unit,
    sessionTitle: String? = null,
    fromOtherSession: Boolean = false,
) {
    Dialog(
        onDismissRequest = { onAnswer(-1) },
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Box(
            Modifier
                .fillMaxSize()
                .background(Color(0x99000000)),
            contentAlignment = Alignment.Center,
        ) {
            ClayCard(
                Modifier
                    .fillMaxWidth()
                    .padding(Space.lg),
            ) {
                Text(
                    tr("Pertanyaan dari AI", "Question from AI", "AIからの質問"),
                    style = MaterialTheme.typography.titleMedium,
                )
                // Label sesi: pembeda utama saat dua sesi berjalan bersamaan.
                val sessionLabel = sessionTitle?.takeIf { it.isNotBlank() }
                    ?: request.sessionId.takeIf { it.isNotBlank() }?.takeLast(6)
                if (sessionLabel != null) {
                    Spacer(Modifier.height(Space.xs))
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        ClayPill(
                            text = tr(
                                "Sesi: $sessionLabel",
                                "Session: $sessionLabel",
                                "セッション: $sessionLabel",
                            ),
                            color = clay.accent,
                        )
                        if (fromOtherSession) {
                            Spacer(Modifier.width(Space.xs))
                            ClayPill(
                                text = tr("Bukan sesi aktif", "Not the open session", "表示中のセッションではありません"),
                                color = clay.muted,
                            )
                        }
                    }
                }
                Spacer(Modifier.height(Space.sm))
                Text(request.question, style = MaterialTheme.typography.bodyMedium)
                val previews = request.files.ifEmpty { listOfNotNull(request.file) }
                if (previews.isNotEmpty()) {
                    Spacer(Modifier.height(Space.sm))
                    Column(
                        Modifier
                            .fillMaxWidth()
                            .heightIn(max = 420.dp)
                            .verticalScroll(rememberScrollState()),
                        verticalArrangement = Arrangement.spacedBy(Space.sm),
                    ) {
                        previews.take(5).forEach { preview ->
                            FilePreviewBlock(preview, autoplay = previews.size == 1)
                        }
                    }
                }
                Spacer(Modifier.height(Space.md))
                Column(
                    Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(Space.xs),
                ) {
                    request.options.forEachIndexed { index, option ->
                        Text(
                            option,
                            style = MaterialTheme.typography.bodySmall,
                            color = clay.accent,
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(12.dp))
                                .background(clay.accentSoft)
                                .clickable { onAnswer(index) }
                                .padding(Space.sm),
                        )
                    }
                }
                Spacer(Modifier.height(Space.sm))
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                    TextButton(onClick = { onAnswer(-1) }) {
                        Text(tr("Batal", "Cancel", "キャンセル"))
                    }
                }
            }
        }
    }
}

/** Pratinjau lampiran pada kartu pertanyaan: gambar, video, suara, atau file. */
@Composable
private fun FilePreviewBlock(preview: FilePreview, autoplay: Boolean = false) {
    val context = LocalContext.current
    Column(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .background(clay.surface)
            .padding(Space.sm),
    ) {
        Text(preview.name, style = MaterialTheme.typography.labelSmall, color = clay.muted)
        Spacer(Modifier.height(Space.xs))
        when (preview.kind) {
            "image" -> {
                // Decode tersampling di IO (AND-T7 / I-14), meniru pola
                // ImageThumbnail MessageBubble: bounds dulu, sample
                // pangkat dua sampai sisi terpanjang <= ~512px. State
                // menyimpan ImageBitmap; teks gagal lama tampil hanya
                // sesudah decode selesai dan gagal, bukan selama loading.
                var imageBitmap by remember(preview.hostPath) {
                    mutableStateOf<ImageBitmap?>(null)
                }
                var failed by remember(preview.hostPath) { mutableStateOf(false) }
                LaunchedEffect(preview.hostPath) {
                    failed = false
                    val decoded = withContext(Dispatchers.IO) {
                        runCatching { decodeSampledImage(preview.hostPath) }.getOrNull()
                    }
                    imageBitmap = decoded?.asImageBitmap()
                    failed = decoded == null
                }
                val bitmap = imageBitmap
                if (bitmap != null) {
                    Image(
                        bitmap = bitmap,
                        contentDescription = preview.name,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(max = 260.dp)
                            .clip(RoundedCornerShape(10.dp)),
                        contentScale = ContentScale.Fit,
                    )
                } else if (failed) {
                    Text(
                        tr("Pratinjau gambar tidak tersedia", "Image preview unavailable", "画像を表示できません"),
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.danger,
                    )
                } else {
                    Text(
                        tr("Memuat pratinjau…", "Loading preview…", "プレビューを読み込み中…"),
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.muted,
                    )
                }
            }
            "video" -> VideoPreview(preview, autoplay = autoplay)
            "audio" -> {
                val uri = remember(preview.hostPath) { uriFor(context, preview.hostPath) }
                AudioPreview(uri)
            }
            else -> Text(
                tr("File: ", "File: ", "ファイル: ") + preview.name,
                style = MaterialTheme.typography.labelSmall,
                color = clay.accent,
            )
        }
    }
}

/**
 * Pratinjau video: tampilkan frame pertama + tombol putar, lalu ganti dengan
 * VideoView saat diputar. VideoView tanpa tinggi pasti bisa terukur 0 dp,
 * itulah sebabnya pratinjau lama terlihat kosong.
 */
@Composable
private fun VideoPreview(preview: FilePreview, autoplay: Boolean) {
    val context = LocalContext.current
    var playing by remember(preview.hostPath) { mutableStateOf(autoplay) }
    val uri = remember(preview.hostPath) { uriFor(context, preview.hostPath) }

    if (playing) {
        AndroidView(
            factory = { ctx ->
                VideoView(ctx).apply {
                    val controller = MediaController(ctx)
                    controller.setAnchorView(this)
                    setMediaController(controller)
                    setVideoURI(uri)
                    setOnPreparedListener { start() }
                }
            },
            modifier = Modifier
                .fillMaxWidth()
                .height(220.dp)
                .clip(RoundedCornerShape(10.dp)),
        )
    } else {
        // Ambil frame pertama di IO (AND-T7 / I-14): retriever dibuka,
        // dibaca, dan selalu di-release di dispatcher yang sama.
        var thumbnail: android.graphics.Bitmap? by remember(preview.hostPath) {
            mutableStateOf(null)
        }
        LaunchedEffect(preview.hostPath) {
            thumbnail = withContext(Dispatchers.IO) {
                // Konstruksi retriever DI DALAM try (fix round 2 / N-2):
                // throw/OOM dari konstruktor tertangkap di bawah, bukan
                // lolos dari LaunchedEffect; rilis lewat finally ?.release().
                var retriever: MediaMetadataRetriever? = null
                try {
                    val created = MediaMetadataRetriever()
                    retriever = created
                    created.setDataSource(preview.hostPath)
                    // Panggil nama method Java eksplisit: Kotlin menganggap
                    // `frameAtTime` (tanpa argumen) sebagai property Bitmap?.
                    val frame = created.getFrameAtTime(1_000_000L) // ~1 detik, bukan frame hitam
                    if (frame == null || maxOf(frame.width, frame.height) <= 512) {
                        frame
                    } else {
                        // Frame retriever full-res: kecilkan ke ~512px sisi
                        // terpanjang (sampling pangkat dua ala MessageBubble
                        // diterapkan ke dimensi hasil) supaya bitmap besar
                        // tidak tertahan di state (fix round 1 / M-1).
                        var sample = 1
                        while (frame.width / sample > 512 || frame.height / sample > 512) {
                            sample *= 2
                        }
                        val scaled = android.graphics.Bitmap.createScaledBitmap(
                            frame,
                            maxOf(1, frame.width / sample),
                            maxOf(1, frame.height / sample),
                            true,
                        )
                        if (scaled !== frame) frame.recycle()
                        scaled
                    }
                } catch (_: OutOfMemoryError) {
                    // Error bukan Exception: tangkap eksplisit supaya frame
                    // raksasa gagal ke placeholder, bukan crash (M-1).
                    null
                } catch (_: Exception) {
                    null
                } finally {
                    retriever?.release()
                }
            }
        }
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(220.dp)
                .clip(RoundedCornerShape(10.dp))
                .background(Color(0x99000000))
                .clickable { playing = true },
            contentAlignment = Alignment.Center,
        ) {
            thumbnail?.let { frame ->
                Image(
                    bitmap = frame.asImageBitmap(),
                    contentDescription = preview.name,
                    modifier = Modifier.fillMaxSize(),
                    contentScale = ContentScale.Crop,
                )
            }
            Icon(
                imageVector = Icons.Outlined.PlayCircle,
                contentDescription = tr("Putar video", "Play video", "動画を再生"),
                tint = Color.White,
                modifier = Modifier.size(52.dp),
            )
        }
    }
}

/**
 * Decode gambar tersampling (AND-T7 / I-14): pass bounds, lalu
 * `inSampleSize` pangkat dua sampai tiap sisi <= 512px. Pola sampling
 * pangkat-dua ini sama dengan `ImageThumbnail` MessageBubble, tetapi
 * targetnya pratinjau dialog 512px (MessageBubble memakai target
 * thumbnail 400px). Hanya boleh dipanggil dari dispatcher IO.
 */
private fun decodeSampledImage(path: String): android.graphics.Bitmap? {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeFile(path, bounds)
    if (bounds.outWidth <= 0) return null
    var sample = 1
    while (bounds.outWidth / sample > 512 || bounds.outHeight / sample > 512) {
        sample *= 2
    }
    return BitmapFactory.decodeFile(
        path,
        BitmapFactory.Options().apply { inSampleSize = sample },
    )
}

@Composable
private fun AudioPreview(uri: Uri) {
    val context = LocalContext.current
    var playing by remember { mutableStateOf(false) }
    val player = remember { MediaPlayer() }
    DisposableEffect(uri) {
        runCatching {
            player.setDataSource(context, uri)
            player.prepare()
        }
        onDispose { player.release() }
    }
    Button(onClick = {
        runCatching {
            if (playing) player.pause() else player.start()
            playing = !playing
        }
    }) {
        Text(if (playing) tr("Jeda", "Pause", "一時停止") else tr("Putar suara", "Play audio", "音声を再生"))
    }
}

private fun uriFor(context: android.content.Context, hostPath: String): Uri =
    runCatching {
        FileProvider.getUriForFile(
            context,
            "${context.packageName}.files",
            java.io.File(hostPath),
        )
    }.getOrElse {
        // File di rootfs Ubuntu memang di bawah filesDir, tapi kalau path
        // belum terdaftar di file_paths.xml, jangan sampai kartu question
        // crash — VideoView masih bisa membaca file milik aplikasi sendiri.
        Uri.fromFile(java.io.File(hostPath))
    }

/**
 * Dialog pemilihan workspace untuk sesi baru.
 *
 * Pengguna memilih membuat folder kerja baru (terpisah dari sesi lain) atau
 * memakai folder sesi lain yang sudah ada. Tanpa pilihan ini, semua sesi
 * akan berbagi satu folder tanpa disadari.
 */
@Composable
fun NewSessionWorkspaceDialog(
    sessions: List<com.arka.agent.core.Session>,
    onNewWorkspace: () -> Unit,
    onShare: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    Dialog(onDismissRequest = onDismiss, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Box(
            Modifier.fillMaxSize().background(Color(0x99000000)),
            contentAlignment = Alignment.Center,
        ) {
            ClayCard(
                Modifier.fillMaxWidth().padding(Space.lg),
            ) {
                Text(
                    tr("Workspace sesi baru", "Workspace for new session", "新しいセッションのワークスペース"),
                    style = MaterialTheme.typography.titleMedium,
                )
                Spacer(Modifier.height(Space.sm))
                Text(
                    tr(
                        "Sesi ini bisa punya folder kerja sendiri, atau memakai folder sesi lain yang sudah ada.",
                        "This session can have its own working folder, or share an existing session's folder.",
                        "このセッション専用の作業フォルダーを使うか、既存のセッションのフォルダーを共有できます。",
                    ),
                    style = MaterialTheme.typography.bodySmall,
                    color = clay.muted,
                )
                Spacer(Modifier.height(Space.md))
                Button(
                    onClick = onNewWorkspace,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Text(tr("Buat workspace baru", "Create new workspace", "新しいワークスペースを作成"))
                }

                // Hanya workspace yang sudah dipilih tampil di sini: sesi lama
                // (workspace kosong) memakai folder global dan tidak bisa dibagi.
                val shared = sessions.filter { it.workspace.isNotBlank() }
                if (shared.isNotEmpty()) {
                    Spacer(Modifier.height(Space.sm))
                    Text(
                        tr("Atau pakai yang sudah ada:", "Or use an existing one:", "または既存のものを使用:"),
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.muted,
                    )
                    shared.forEach { session ->
                        TextButton(
                            onClick = { onShare(session.workspace) },
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Text(
                                "${session.title}\n${session.workspace}",
                                style = MaterialTheme.typography.bodySmall,
                            )
                        }
                    }
                }

                Spacer(Modifier.height(Space.sm))
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                    TextButton(onClick = onDismiss) {
                        Text(tr("Batal", "Cancel", "キャンセル"))
                    }
                }
            }
        }
    }
}

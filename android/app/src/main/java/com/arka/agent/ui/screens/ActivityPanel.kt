package com.arka.agent.ui.screens

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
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
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Build
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material.icons.outlined.KeyboardArrowDown
import androidx.compose.material.icons.outlined.KeyboardArrowUp
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.arka.agent.ChatEngine
import com.arka.agent.ui.components.ClayPill
import com.arka.agent.ui.theme.Space
import com.arka.agent.ui.theme.clay
import com.arka.agent.ui.tr

/**
 * Panel aktivitas agent yang bisa dilipat.
 *
 * Kenapa dilipat: satu tugas bisa menjalankan belasan tool, dan masing-masing
 * bisa mengeluarkan puluhan baris output. Kalau semuanya ditampilkan, riwayat
 * percakapan tenggelam dan pengguna harus menggulir jauh untuk membaca
 * jawaban. Di sini yang selalu terlihat hanya satu baris ringkasan
 * ("Mengerjakan · 3 langkah · 12s"); rinciannya dibuka kalau diperlukan.
 *
 * Saat ada tool yang berjalan, panel **otomatis terbuka** — pengguna perlu
 * melihat apa yang sedang terjadi tanpa harus menebak-nebak. Begitu semuanya
 * selesai, panel menutup lagi dengan sendirinya.
 */
@Composable
fun ActivityPanel(
    steps: List<ChatEngine.ToolStep>,
    running: Boolean,
    modifier: Modifier = Modifier,
) {
    if (steps.isEmpty()) return

    // Terbuka otomatis selama ada langkah berjalan; pengguna tetap bisa
    // menutupnya sendiri (dan pilihannya dihormati sampai turn berikutnya).
    var manual by remember(steps.hashCode(), running) { mutableStateOf<Boolean?>(null) }
    // Daftar langkah juga dilipat: default hanya [MAX_VISIBLE] langkah terakhir
    // yang tampil, sisanya dibuka lewat satu baris "lihat sebelumnya". Tanpa ini
    // satu tugas dengan belasan tool mendorong jawaban jauh ke bawah layar.
    var showAll by remember { mutableStateOf(false) }
    val expanded = manual ?: running

    val aktif = steps.count { it.isRunning }
    val totalMs = steps.sumOf { it.durationMs() }
    val ringkas = when {
        aktif > 0 -> tr(
            "Mengerjakan…",
            "Working…",
            "実行中…",
        )
        else -> tr("Selesai", "Done", "完了")
    }
    // Warna status ikut berubah halus saat langkah terakhir selesai
    // (running → done), bukan langsung lompat.
    val statusColor by animateColorAsState(
        targetValue = if (aktif > 0) clay.accent else clay.muted,
        animationSpec = tween(durationMillis = 220),
        label = "activity-status-color",
    )

    Column(
        modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(clay.surface)
            .clickable { manual = !expanded }
            .padding(horizontal = Space.sm, vertical = 6.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            if (aktif > 0) {
                CircularProgressIndicator(
                    modifier = Modifier.size(13.dp),
                    color = clay.accent,
                    strokeWidth = 2.dp,
                )
            } else {
                Icon(
                    Icons.Outlined.CheckCircle,
                    null,
                    tint = clay.success,
                    modifier = Modifier.size(14.dp),
                )
            }
            Spacer(Modifier.width(Space.xs))
            Text(
                ringkas,
                style = MaterialTheme.typography.labelMedium,
                color = statusColor,
                maxLines = 1,
            )
            Spacer(Modifier.width(Space.xs))
            ClayPill(
                text = tr(
                    "${steps.size} langkah · ${durasi(totalMs)}",
                    "${steps.size} steps · ${durasi(totalMs)}",
                    "${steps.size} ステップ · ${durasi(totalMs)}",
                ),
                color = clay.muted,
            )
            Spacer(Modifier.weight(1f))
            Icon(
                if (expanded) Icons.Outlined.KeyboardArrowUp else Icons.Outlined.KeyboardArrowDown,
                tr("Buka rincian", "Expand details", "詳細を開く"),
                tint = clay.muted,
                modifier = Modifier.size(18.dp),
            )
        }

        AnimatedVisibility(
            visible = expanded,
            enter = expandVertically(animationSpec = tween(180)) +
                fadeIn(animationSpec = tween(180)),
            exit = shrinkVertically(animationSpec = tween(150)) +
                fadeOut(animationSpec = tween(150)),
        ) {
            Column(Modifier.padding(top = 6.dp)) {
                val tersembunyi = (steps.size - MAX_VISIBLE).coerceAtLeast(0)
                if (tersembunyi > 0) {
                    MoreStepsRow(
                        tersembunyi = tersembunyi,
                        showAll = showAll,
                        onClick = { showAll = !showAll },
                    )
                }
                val tampil = if (showAll || tersembunyi == 0) steps else steps.takeLast(MAX_VISIBLE)
                tampil.forEach { step -> StepRow(step) }
            }
        }
    }
}

/** Berapa langkah yang tetap terlihat sebelum sisanya dilipat. */
private const val MAX_VISIBLE = 6

/** Baris "lihat N langkah sebelumnya" / "sembunyikan" di atas daftar langkah. */
@Composable
private fun MoreStepsRow(tersembunyi: Int, showAll: Boolean, onClick: () -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClick = onClick)
            .padding(vertical = 4.dp, horizontal = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(
            if (showAll) Icons.Outlined.KeyboardArrowUp else Icons.Outlined.KeyboardArrowDown,
            null,
            tint = clay.accent,
            modifier = Modifier.size(13.dp),
        )
        Spacer(Modifier.width(6.dp))
        Text(
            if (showAll) {
                tr(
                    "Sembunyikan $tersembunyi langkah",
                    "Hide $tersembunyi steps",
                    "$tersembunyi ステップを隠す",
                )
            } else {
                tr(
                    "Lihat $tersembunyi langkah sebelumnya",
                    "Show $tersembunyi earlier steps",
                    "以前の $tersembunyi ステップを表示",
                )
            },
            style = MaterialTheme.typography.labelSmall,
            color = clay.accent,
            maxLines = 1,
        )
    }
}

/** Satu baris langkah: label, status, durasi; diketuk untuk melihat output. */
@Composable
private fun StepRow(step: ChatEngine.ToolStep) {
    var open by remember(step.label, step.isRunning) { mutableStateOf(false) }
    // Warna label ikut status langkah: terang saat berjalan, redup saat
    // selesai. Animasi singkat supaya transisinya terbaca, bukan lompatan.
    val labelColor by animateColorAsState(
        targetValue = if (step.isRunning) clay.onSurface else clay.muted,
        animationSpec = tween(durationMillis = 220),
        label = "step-label-color",
    )

    Column(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .clickable { open = !open }
            .padding(vertical = 4.dp, horizontal = 2.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            if (step.isRunning) {
                // Titik berdenyut: penanda "masih jalan" tanpa animasi berat.
                val pulse = rememberInfiniteTransition(label = "tool-pulse")
                val alpha by pulse.animateFloat(
                    initialValue = 0.35f,
                    targetValue = 1f,
                    animationSpec = infiniteRepeatable(
                        animation = tween(700),
                        repeatMode = RepeatMode.Reverse,
                    ),
                    label = "tool-pulse-alpha",
                )
                Box(
                    Modifier
                        .size(6.dp)
                        .clip(RoundedCornerShape(50))
                        .background(clay.accent.copy(alpha = alpha)),
                )
            } else {
                Icon(
                    Icons.Outlined.Build,
                    null,
                    tint = clay.muted,
                    modifier = Modifier.size(12.dp),
                )
            }
            Spacer(Modifier.width(6.dp))
            Text(
                step.label,
                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                color = labelColor,
                maxLines = 1,
                modifier = Modifier.weight(1f),
            )
            Text(
                durasi(step.durationMs()),
                style = MaterialTheme.typography.labelSmall,
                color = clay.muted,
            )
        }
        AnimatedVisibility(
            visible = open && step.output.isNotBlank(),
            enter = expandVertically(animationSpec = tween(180)) +
                fadeIn(animationSpec = tween(180)),
            exit = shrinkVertically(animationSpec = tween(150)) +
                fadeOut(animationSpec = tween(150)),
        ) {
            Box(
                Modifier
                    .fillMaxWidth()
                    .padding(top = 4.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .background(Color.Black.copy(alpha = 0.28f))
                    .heightIn(max = 220.dp)
                    .padding(8.dp),
            ) {
                Text(
                    step.output.trimEnd(),
                    style = MaterialTheme.typography.labelSmall.copy(
                        fontFamily = FontFamily.Monospace,
                    ),
                    color = Color(0xFFE6E6F0),
                    modifier = Modifier.verticalScroll(rememberScrollState()),
                )
            }
        }
    }
}

/** Durasi ringkas: `0,4s`, `12s`, `1m 03s`. */
private fun durasi(ms: Long): String {
    if (ms <= 0) return "0s"
    val s = ms / 1000.0
    return when {
        s < 1 -> String.format("%.1fs", s)
        s < 60 -> "${s.toInt()}s"
        else -> "${(s / 60).toInt()}m ${String.format("%02d", (s % 60).toInt())}s"
    }
}

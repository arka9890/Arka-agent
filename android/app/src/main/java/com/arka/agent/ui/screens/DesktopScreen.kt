package com.arka.agent.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.horizontalScroll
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
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import com.arka.agent.DesktopView
import com.arka.agent.MainViewModel
import com.arka.agent.VncFrame
import com.arka.agent.ui.components.ClayCard
import com.arka.agent.ui.tr
import com.arka.agent.ui.theme.Space
import com.arka.agent.ui.theme.clay

/**
 * Tab Desktop: akses Ubuntu grafis lewat VNC langsung dari aplikasi.
 *
 * Tidak ada prompt AI yang diperlukan untuk menyalakan, melihat, atau
 * mematikan desktop. Klien RFB ada di [com.arka.agent.VncClient].
 */
@Composable
fun DesktopScreen(
    vm: MainViewModel,
    fullscreen: Boolean = false,
    onToggleFullscreen: () -> Unit = {},
) {
    if (fullscreen) {
        DesktopFullscreen(vm, onToggleFullscreen)
        return
    }
    val status by vm.desktopStatus.collectAsState()
    val settings by vm.settings.collectAsState()
    val distro by vm.distro.collectAsState()
    val session by vm.desktopSession.collectAsState()
    val busy by vm.desktopBusy.collectAsState()
    val log by vm.desktopInstallLog.collectAsState()
    val frame by vm.desktopFrame.collectAsState()
    val state by vm.desktopState.collectAsState()
    val gpuProbe by vm.gpuProbe.collectAsState()
    val gpuStatus by vm.gpuStatus.collectAsState()
    val gpuAccel = settings["gpu_accel"] == "true"
    var typed by remember { mutableStateOf("") }
    var showWeb by remember { mutableStateOf(false) }

    if (showWeb) {
        WebGlScreen(onClose = { showWeb = false })
        return
    }

    // Sambung ulang hanya kalau sesinya berubah. Pindah tab tidak memutus
    // koneksi karena klien dimiliki ViewModel, bukan Composable ini.
    LaunchedEffect(session?.port, session?.width) {
        if (session != null && status.host.isNotBlank()) {
            vm.connectDesktop(status.host, status.port)
        }
    }
    DisposableEffect(Unit) { onDispose { /* klien sengaja tetap hidup */ } }

    LazyColumn(
        modifier = Modifier.fillMaxSize().padding(horizontal = Space.md),
        verticalArrangement = Arrangement.spacedBy(Space.md),
        contentPadding = androidx.compose.foundation.layout.PaddingValues(vertical = Space.md),
    ) {
        item {
            Text(tr("Desktop", "Desktop", "デスクトップ"), style = MaterialTheme.typography.titleLarge)
            Text(
                tr(
                    "Akses Ubuntu 24.04 grafis langsung dari aplikasi — tanpa lewat model AI.",
                    "Direct graphical access to Ubuntu 24.04 — no AI prompt needed.",
                    "AI を使わず Ubuntu 24.04 のデスクトップに直接アクセス。",
                ),
                style = MaterialTheme.typography.bodySmall,
                color = clay.muted,
            )
        }

        item {
            ClayCard {
                Text(tr("Status Ubuntu", "Ubuntu status", "Ubuntu の状態"), style = MaterialTheme.typography.titleMedium)
                Spacer(Modifier.height(Space.sm))
                StatusRow("Ubuntu 24", if (status.ubuntu) "siap" else "belum dipasang", status.ubuntu)
                StatusRow("Server VNC", if (status.vncInstalled) "terpasang" else "belum", status.vncInstalled)
                StatusRow("Desktop XFCE", if (status.xfceInstalled) "terpasang" else "belum", status.xfceInstalled)
                StatusRow("Sesi VNC", if (status.running) "berjalan" else "mati", status.running)
                Spacer(Modifier.height(Space.sm))
                Row(
                    Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(Modifier.weight(1f)) {
                        Text("GPU VirGL (eksperimen)", style = MaterialTheme.typography.bodyMedium)
                        Text(
                            tr(
                                "Pakai GPU Android lewat VirGL. Berlaku saat desktop dinyalakan.",
                                "Use Android GPU via VirGL. Applies on next desktop start.",
                                "VirGL で Android GPU を使う（再起動時に適用）",
                            ),
                            style = MaterialTheme.typography.labelSmall,
                            color = clay.muted,
                        )
                    }
                    Switch(checked = gpuAccel, onCheckedChange = { vm.setGpuAccel(it) })
                }
                if (gpuStatus.isNotBlank()) {
                    Text(
                        gpuStatus,
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.accent,
                    )
                }
                if (!status.ubuntu) {
                    Spacer(Modifier.height(Space.sm))
                    Text(
                        distro.message.ifBlank { "Pasang Ubuntu dulu lewat tab Setelan → Sistem." },
                        style = MaterialTheme.typography.bodySmall,
                        color = clay.muted,
                    )
                }
                Spacer(Modifier.height(Space.sm))
                Row(horizontalArrangement = Arrangement.spacedBy(Space.sm)) {
                    OutlinedButton(onClick = { vm.refreshDesktop(); vm.refreshDistro() }, enabled = !busy) {
                        Text(tr("Segarkan", "Refresh", "更新"))
                    }
                    OutlinedButton(
                        onClick = { vm.installDesktop() },
                        // Tetap bisa ditekan walau paket utama sudah ada: ada
                        // paket pendukung baru (dbus-x11) yang perlu diambil.
                        enabled = !busy && status.ubuntu,
                    ) {
                        Text(if (busy) "Memasang…" else tr("Pasang desktop", "Install desktop", "導入"))
                    }
                    OutlinedButton(onClick = { vm.checkGpu() }, enabled = !busy) {
                        Text(tr("Cek GPU", "Check GPU", "GPU 確認"))
                    }
                }
                Spacer(Modifier.height(Space.sm))
                // WebGL native: halaman web dibuka WebView aplikasi (GPU
                // Android langsung), bukan lewat VNC/proot. Di sinilah
                // WebGL/WebGL2 benar-benar bisa jalan untuk Rustudio Web dll.
                OutlinedButton(onClick = { showWeb = true }) {
                    Text(tr("WebGL native (WebView)", "Native WebGL (WebView)", "ネイティブ WebGL"))
                }
                Text(
                    tr(
                        "Buka situs WebGL langsung di aplikasi, tanpa VNC/proot.",
                        "Open WebGL sites directly in the app, no VNC/proot.",
                        "WebGL サイトを VNC なしでアプリ内で開きます。",
                    ),
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
                if (gpuProbe.isNotBlank()) {
                    Spacer(Modifier.height(Space.sm))
                    Text(
                        gpuProbe,
                        style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                        color = clay.muted,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(max = 240.dp)
                            .verticalScroll(rememberScrollState()),
                    )
                }
            }
        }

        item {
            ClayCard {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(tr("Kontrol desktop", "Desktop control", "制御"), style = MaterialTheme.typography.titleMedium)
                    Spacer(Modifier.width(Space.sm))
                    if (busy) {
                        Text("…", color = clay.muted)
                    }
                }
                Spacer(Modifier.height(Space.sm))
                Text(
                    tr(
                        "VNC hanya mendengar di 127.0.0.1:5901 tanpa password (tidak bisa diakses dari jaringan lain).",
                        "VNC listens only on 127.0.0.1:5901 without a password (not reachable from other devices).",
                        "VNC は 127.0.0.1:5901 のみで待機し、パスワードはありません。",
                    ),
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
                val sess = session
                if (sess != null && sess.gpu.isNotBlank()) {
                    Spacer(Modifier.height(Space.sm))
                    Text(
                        "Render: ${sess.gpu}" + if (sess.gpu == "software") " (VirGL tidak terpakai)" else "",
                        style = MaterialTheme.typography.labelSmall,
                        color = if (sess.gpu == "virgl") clay.accent else clay.muted,
                    )
                }
                Spacer(Modifier.height(Space.sm))
                Row(horizontalArrangement = Arrangement.spacedBy(Space.sm)) {
                    if (session == null) {
                        Button(
                            onClick = { vm.startDesktop() },
                            enabled = !busy && status.ubuntu && status.vncInstalled && status.xfceInstalled,
                        ) { Text(tr("Nyalakan desktop", "Start desktop", "起動")) }
                    } else {
                        Button(onClick = { vm.stopDesktop() }) { Text(tr("Matikan", "Stop", "停止")) }
                        OutlinedButton(onClick = { vm.connectDesktop(status.host, status.port) }) {
                            Text(tr("Sambung ulang", "Reconnect", "再接続"))
                        }
                        OutlinedButton(onClick = onToggleFullscreen) {
                            Text(tr("Layar penuh", "Fullscreen", "全画面"))
                        }
                    }
                }
                if (log.isNotBlank()) {
                    Spacer(Modifier.height(Space.sm))
                    Text(
                        log.takeLast(1_500),
                        style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                        color = clay.muted,
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(120.dp)
                            .verticalScroll(rememberScrollState()),
                    )
                }
            }
        }

        if (session != null) {
            item {
                ClayCard(contentPadding = 10.dp) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text(
                            tr("Layar Ubuntu", "Ubuntu screen", "Ubuntu 画面"),
                            style = MaterialTheme.typography.titleMedium,
                        )
                        Spacer(Modifier.width(Space.sm))
                        Text(state, style = MaterialTheme.typography.labelSmall, color = clay.muted)
                    }
                    Spacer(Modifier.height(Space.sm))
                    DesktopViewer(
                        vm = vm,
                        frame = frame,
                        state = state,
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(320.dp),
                    )
                    Spacer(Modifier.height(Space.sm))
                    Row(
                        modifier = Modifier.horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        KeyButton("Esc", 0xFF1B, vm)
                        KeyButton("Tab", 0xFF09, vm)
                        KeyButton("⌫", 0xFF08, vm)
                        KeyButton("↵", 0xFF0D, vm)
                        KeyButton("←", 0xFF51, vm)
                        KeyButton("→", 0xFF53, vm)
                        KeyButton("↑", 0xFF52, vm)
                        KeyButton("↓", 0xFF54, vm)
                    }
                    Spacer(Modifier.height(Space.sm))
                    OutlinedTextField(
                        value = typed,
                        onValueChange = { typed = it },
                        modifier = Modifier.fillMaxWidth(),
                        label = { Text(tr("Kirim teks ke desktop", "Send text to desktop", "テキストを送信")) },
                        singleLine = true,
                    )
                    Spacer(Modifier.height(Space.sm))
                    Row(horizontalArrangement = Arrangement.spacedBy(Space.sm)) {
                        Button(
                            onClick = {
                                if (typed.isNotEmpty()) {
                                    vm.desktopType(typed)
                                    typed = ""
                                }
                            },
                        ) { Text(tr("Kirim", "Send", "送信")) }
                        OutlinedButton(onClick = { vm.desktopKey(0xFF0D) }) { Text("Enter") }
                    }
                }
            }
        }
    }
}

/** Permukaan desktop yang dipakai mode biasa maupun fullscreen. */
@Composable
private fun DesktopViewer(
    vm: MainViewModel,
    frame: VncFrame?,
    state: String,
    modifier: Modifier = Modifier,
) {
    val bitmap = frame?.bitmap
    val pointerCount by vm.desktopPointerCount.collectAsState()
    Box(
        modifier = modifier
            .clip(RoundedCornerShape(14.dp))
            .background(Color(0xFF10151B))
            .border(1.dp, clay.shadowLight.copy(alpha = 0.2f), RoundedCornerShape(14.dp))
            // Gesture ditangani di Compose, bukan di AndroidView: node scroll
            // LazyColumn bisa merebut MOVE sebelum sampai ke View. Di sini
            // event dikonsumsi sehingga jari benar-benar jadi mouse.
            .pointerInput(bitmap) {
                detectTapGestures(
                    onTap = { offset ->
                        val bmp = bitmap ?: return@detectTapGestures
                        val (x, y) = desktopCoords(offset, size, bmp)
                        vm.desktopClick(x, y)
                    },
                )
            }
            .pointerInput(bitmap) {
                var last = Offset.Zero
                detectDragGestures(
                    onDragStart = { offset ->
                        last = offset
                        val bmp = bitmap ?: return@detectDragGestures
                        val (x, y) = desktopCoords(offset, size, bmp)
                        vm.desktopMove(x, y)
                    },
                    onDrag = { change, _ ->
                        last = change.position
                        val bmp = bitmap ?: return@detectDragGestures
                        val (x, y) = desktopCoords(change.position, size, bmp)
                        vm.desktopMove(x, y)
                        change.consume()
                    },
                    onDragEnd = {
                        val bmp = bitmap ?: return@detectDragGestures
                        val (x, y) = desktopCoords(last, size, bmp)
                        vm.desktopMove(x, y)
                    },
                    onDragCancel = {
                        val bmp = bitmap ?: return@detectDragGestures
                        val (x, y) = desktopCoords(last, size, bmp)
                        vm.desktopMove(x, y)
                    },
                )
            },
        contentAlignment = Alignment.Center,
    ) {
        AndroidView(
            modifier = Modifier.fillMaxSize(),
            factory = { ctx -> DesktopView(ctx) },
            update = { view -> view.bitmap = bitmap },
        )
        if (bitmap == null) {
            Text(
                tr("Menunggu frame desktop…", "Waiting for desktop frame…", "待機中…"),
                color = clay.muted,
                style = MaterialTheme.typography.bodySmall,
            )
        }
        if (pointerCount > 0) {
            Text(
                "$state · pointer ×$pointerCount",
                style = MaterialTheme.typography.labelSmall,
                color = clay.accent,
                modifier = Modifier
                    .align(Alignment.TopStart)
                    .padding(6.dp),
            )
        }
    }
}

/** Ubah koordinat jari (dp) ke koordinat framebuffer VNC. */
private fun desktopCoords(offset: Offset, size: IntSize, bitmap: android.graphics.Bitmap): Pair<Int, Int> {
    val scale = minOf(size.width.toFloat() / bitmap.width, size.height.toFloat() / bitmap.height)
    val ox = (size.width - bitmap.width * scale) / 2f
    val oy = (size.height - bitmap.height * scale) / 2f
    val x = ((offset.x - ox) / scale).toInt().coerceIn(0, bitmap.width - 1)
    val y = ((offset.y - oy) / scale).toInt().coerceIn(0, bitmap.height - 1)
    return x to y
}

/** Mode fullscreen: tab bar & system bar disembunyikan AppScreen. */
@Composable
private fun DesktopFullscreen(vm: MainViewModel, onExit: () -> Unit) {
    val frame by vm.desktopFrame.collectAsState()
    val state by vm.desktopState.collectAsState()
    var typed by remember { mutableStateOf("") }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(clay.background)
            .padding(horizontal = Space.sm, vertical = Space.sm),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(tr("Ubuntu desktop", "Ubuntu desktop", "Ubuntu デスクトップ"), style = MaterialTheme.typography.titleMedium)
            Spacer(Modifier.width(Space.sm))
            Text(state, style = MaterialTheme.typography.labelSmall, color = clay.muted)
            Spacer(Modifier.weight(1f))
            OutlinedButton(onClick = onExit) {
                Text(tr("Keluar", "Exit", "終了"))
            }
        }
        Spacer(Modifier.height(Space.sm))
        DesktopViewer(
            vm = vm,
            frame = frame,
            state = state,
            modifier = Modifier.fillMaxWidth().weight(1f),
        )
        Spacer(Modifier.height(Space.sm))
        Row(
            modifier = Modifier.horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            KeyButton("Esc", 0xFF1B, vm)
            KeyButton("Tab", 0xFF09, vm)
            KeyButton("⌫", 0xFF08, vm)
            KeyButton("↵", 0xFF0D, vm)
            KeyButton("←", 0xFF51, vm)
            KeyButton("→", 0xFF53, vm)
            KeyButton("↑", 0xFF52, vm)
            KeyButton("↓", 0xFF54, vm)
        }
        Spacer(Modifier.height(Space.sm))
        Row(verticalAlignment = Alignment.CenterVertically) {
            OutlinedTextField(
                value = typed,
                onValueChange = { typed = it },
                modifier = Modifier.weight(1f),
                label = { Text(tr("Kirim teks ke desktop", "Send text to desktop", "テキストを送信")) },
                singleLine = true,
            )
            Spacer(Modifier.width(Space.sm))
            Button(onClick = {
                if (typed.isNotEmpty()) {
                    vm.desktopType(typed)
                    typed = ""
                }
            }) { Text(tr("Kirim", "Send", "送信")) }
            Spacer(Modifier.width(6.dp))
            OutlinedButton(onClick = { vm.desktopKey(0xFF0D) }) { Text("Enter") }
        }
    }
}

@Composable
private fun StatusRow(label: String, value: String, ok: Boolean) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(label, style = MaterialTheme.typography.bodyMedium)
        Text(value, style = MaterialTheme.typography.labelSmall, color = if (ok) clay.accent else clay.muted)
    }
}

@Composable
private fun KeyButton(label: String, keysym: Int, vm: MainViewModel) {
    OutlinedButton(
        onClick = { vm.desktopKey(keysym) },
        modifier = Modifier.size(width = 52.dp, height = 40.dp),
        contentPadding = androidx.compose.foundation.layout.PaddingValues(0.dp),
    ) { Text(label, style = MaterialTheme.typography.labelSmall) }
}

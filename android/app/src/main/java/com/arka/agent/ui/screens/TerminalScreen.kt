package com.arka.agent.ui.screens

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Delete
import androidx.compose.material.icons.outlined.Download
import androidx.compose.material.icons.outlined.History
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material.icons.outlined.PlayArrow
import androidx.compose.material.icons.outlined.Stop
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalContext
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.arka.agent.MainViewModel
import com.arka.agent.ui.LocalLanguage
import com.arka.agent.ui.tr
import com.arka.agent.ui.trFor
import com.arka.agent.ui.components.ClayCard
import com.arka.agent.ui.components.ClayPill
import com.arka.agent.ui.theme.Space
import com.arka.agent.ui.theme.clay

/**
 * Tab Terminal.
 *
 * Selama Ubuntu belum terpasang, layar ini menampilkan tombol unduh + progres
 * (PRD 4.2: "Auto-Download Rootfs ... saat pertama aplikasi dibuka"), bukan
 * terminal kosong yang membingungkan.
 */
@Composable
fun TerminalScreen(vm: MainViewModel) {
    val distro by vm.distro.collectAsState()
    val lines by vm.terminalLines.collectAsState()
    val running by vm.terminalRunning.collectAsState()
    val revision by vm.terminalRevision.collectAsState()
    val progress by vm.installProgress.collectAsState()
    val history by vm.terminalHistory.collectAsState()
    val sessions by vm.sessions.collectAsState()
    val owner by vm.terminalOwner.collectAsState()
    val queued by vm.terminalQueuedBehind.collectAsState()

    var command by remember { mutableStateOf("") }
    var showHistory by remember { mutableStateOf(false) }
    var showSessions by remember { mutableStateOf(false) }
    val listState = rememberLazyListState()
    val lang = LocalLanguage.current
    val context = LocalContext.current

    LaunchedEffect(revision) {
        if (lines.isNotEmpty()) listState.animateScrollToItem(lines.lastIndex)
    }

    // Sesi yang buffer-nya sedang ditampilkan. Owner `local` (perintah manual
    // sebelum sesi pertama, atau output instalasi) tidak punya judul sesi.
    val ownerTitle = sessions.firstOrNull { it.id == owner }?.title
        ?: tr("Tanpa sesi", "No session", "セッションなし")

    val copyAll: () -> Unit = {
        val text = vm.terminalText()
        if (text.isBlank()) {
            vm.notify(trFor(lang, "Terminal masih kosong.", "Terminal is empty.", "ターミナルは空です。"))
        } else {
            runCatching {
                val clip = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                clip.setPrimaryClip(ClipData.newPlainText("Arka Terminal", text))
            }
                .onSuccess {
                    vm.notify(trFor(lang, "Isi terminal disalin.", "Terminal copied.", "ターミナルをコピーしました。"))
                }
                .onFailure { vm.notify(it.message ?: trFor(lang, "Gagal menyalin.", "Copy failed.", "コピーに失敗しました。")) }
        }
    }

    Column(Modifier.fillMaxSize().padding(horizontal = Space.md).imePadding()) {
        Row(
            Modifier.fillMaxWidth().padding(vertical = Space.md),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text(tr("Terminal", "Terminal", "ターミナル"), style = MaterialTheme.typography.titleLarge)
                Text(
                    if (distro.installed) "Ubuntu 24 · /root/storage" else tr("Ubuntu 24 belum terpasang", "Ubuntu 24 not installed", "Ubuntu 24は未インストール"),
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
            }
            ClayPill(
                text = if (distro.installed) tr("siap", "ready", "準備完了") else tr("belum siap", "not ready", "未準備"),
                color = if (distro.installed) clay.success else clay.danger,
            )
            // Terminal per sesi: pemilih ini yang menentukan buffer mana yang
            // tampil. Tanpa ini pengguna tidak punya cara kembali ke output
            // sesi lain selain pindah tab Chat.
            Box {
                ClayPill(
                    text = ownerTitle.take(18),
                    color = clay.accent,
                    onClick = { showSessions = true },
                )
                DropdownMenu(expanded = showSessions, onDismissRequest = { showSessions = false }) {
                    sessions.forEach { session ->
                        DropdownMenuItem(
                            text = {
                                Text(
                                    session.title,
                                    style = MaterialTheme.typography.bodySmall,
                                    maxLines = 1,
                                )
                            },
                            onClick = {
                                vm.selectSession(session.id)
                                showSessions = false
                            },
                        )
                    }
                    if (sessions.isEmpty()) {
                        DropdownMenuItem(
                            text = { Text(tr("Belum ada sesi", "No session yet", "セッションがありません")) },
                            onClick = { showSessions = false },
                        )
                    }
                }
            }
            IconButton(onClick = copyAll) {
                Icon(Icons.Outlined.ContentCopy, tr("Salin semua", "Copy all", "すべてコピー"), tint = clay.muted)
            }
            Box {
                IconButton(onClick = { showHistory = true }) {
                    Icon(Icons.Outlined.History, tr("Riwayat", "History", "履歴"), tint = clay.muted)
                }
                DropdownMenu(expanded = showHistory, onDismissRequest = { showHistory = false }) {
                    if (history.isEmpty()) {
                        DropdownMenuItem(
                            text = { Text(tr("Belum ada riwayat", "No history yet", "履歴がありません")) },
                            onClick = { showHistory = false },
                        )
                    }
                    history.reversed().take(20).forEach { cmd ->
                        DropdownMenuItem(
                            text = { Text(cmd, style = MaterialTheme.typography.bodySmall, maxLines = 1) },
                            onClick = {
                                command = cmd
                                showHistory = false
                            },
                        )
                    }
                }
            }
            IconButton(onClick = { vm.clearTerminal() }) {
                Icon(Icons.Outlined.Delete, tr("Bersihkan", "Clear", "クリア"), tint = clay.muted)
            }
        }

        val install = progress
        if (install != null) {
            ClayCard(Modifier.fillMaxWidth()) {
                Text(tr("Menyiapkan Ubuntu 24", "Preparing Ubuntu 24", "Ubuntu 24を準備中"), style = MaterialTheme.typography.titleSmall)
                Spacer(Modifier.height(Space.xs))
                Text(
                    install.second,
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
                Spacer(Modifier.height(Space.sm))
                LinearProgressIndicator(
                    progress = { install.first / 100f },
                    modifier = Modifier.fillMaxWidth().clip(RoundedCornerShape(50)),
                    color = clay.accent,
                )
                Spacer(Modifier.height(Space.sm))
                TextButton(onClick = { vm.cancelInstall() }) {
                    Text(tr("Batalkan", "Cancel", "キャンセル"), color = clay.danger)
                }
            }
        } else if (!distro.installed) {
            ClayCard(Modifier.fillMaxWidth()) {
                Text(tr("Pasang Ubuntu 24", "Install Ubuntu 24", "Ubuntu 24をインストール"), style = MaterialTheme.typography.titleSmall)
                Spacer(Modifier.height(Space.xs))
                Text(
                    tr(
                        "Unduh rootfs resmi Ubuntu (±30 MB) lalu pasang Python 3, Git, curl, " +
                            "wget, dan nano secara otomatis. Butuh koneksi internet.",
                        "Download the official Ubuntu rootfs (~30 MB), then automatically " +
                            "install Python 3, Git, curl, wget, and nano. Internet required.",
                        "公式Ubuntu rootfs（約30MB）をダウンロードし、Python 3、Git、curl、wget、nanoを自動インストールします。インターネット接続が必要です。",
                    ),
                    style = MaterialTheme.typography.bodySmall,
                    color = clay.muted,
                )
                Spacer(Modifier.height(Space.sm))
                Row(verticalAlignment = Alignment.CenterVertically) {
                    IconButton(
                        onClick = { vm.installUbuntu() },
                        modifier = Modifier
                            .size(44.dp)
                            .clip(RoundedCornerShape(14.dp))
                            .background(clay.accent),
                    ) {
                        Icon(Icons.Outlined.Download, tr("Pasang", "Install", "インストール"), tint = androidx.compose.ui.graphics.Color.White)
                    }
                    Spacer(Modifier.width(Space.sm))
                    Text(tr("Pasang sekarang", "Install now", "今すぐインストール"), style = MaterialTheme.typography.bodyMedium)
                }
                if (!distro.prootAvailable) {
                    Spacer(Modifier.height(Space.xs))
                    Text(
                        tr(
                            "Catatan: APK ini dibangun tanpa binary proot, jadi perintah tidak " +
                                "akan bisa dijalankan.",
                            "Note: this APK was built without the proot binary, so commands " +
                                "cannot be run.",
                            "注意: このAPKにはprootバイナリが含まれていないため、コマンドを実行できません。",
                        ),
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.danger,
                    )
                }
            }
        }

        Box(
            Modifier
                .weight(1f)
                .fillMaxWidth()
                .padding(top = Space.sm)
                .clip(RoundedCornerShape(16.dp))
                .background(clay.surface)
                .padding(Space.sm),
        ) {
            // SelectionContainer: teks output bisa dipilih dan disalin dengan
            // long-press sistem, sama seperti bubble di tab Chat. Sebelumnya
            // baris terminal hanya `Text` biasa, jadi tekan-lama tidak
            // menampilkan apa pun dan satu-satunya cara menyalin adalah
            // mengetik ulang dari layar.
            SelectionContainer {
                LazyColumn(state = listState) {
                    itemsIndexed(lines) { _, line ->
                        Text(
                            text = line,
                            style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                            color = if (line.startsWith("$ ")) clay.accent else clay.onSurface,
                        )
                    }
                    if (lines.isEmpty()) {
                        item {
                            Text(
                                if (distro.installed) {
                                    tr("Ketik perintah, mis. python3 --version", "Type a command, e.g. python3 --version", "コマンドを入力（例: python3 --version）")
                                } else {
                                    tr("Pasang Ubuntu 24 dulu untuk membuka terminal.", "Install Ubuntu 24 first to use the terminal.", "ターミナルを使うには先にUbuntu 24をインストールしてください。")
                                },
                                style = MaterialTheme.typography.labelSmall,
                                color = clay.muted,
                            )
                        }
                    }
                }
            }
        }

        // Eksekutor proot hanya satu (rootfs dipakai bersama), jadi perintah
        // sesi ini bisa menunggu perintah sesi lain. Tanpa keterangan ini
        // tombol Run tampak tidak melakukan apa-apa.
        if (queued != null) {
            Text(
                trFor(
                    lang,
                    "Menunggu perintah sesi lain selesai…",
                    "Waiting for another session's command to finish…",
                    "他のセッションのコマンド完了を待っています…",
                ),
                style = MaterialTheme.typography.labelSmall,
                color = clay.muted,
                modifier = Modifier.padding(bottom = Space.xs),
            )
        }

        Row(
            Modifier.fillMaxWidth().padding(vertical = Space.sm),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            OutlinedTextField(
                value = command,
                onValueChange = { command = it },
                modifier = Modifier.weight(1f),
                placeholder = { Text(tr("perintah…", "command…", "コマンド…"), color = clay.muted) },
                singleLine = true,
                shape = RoundedCornerShape(16.dp),
                textStyle = MaterialTheme.typography.bodyMedium.copy(fontFamily = FontFamily.Monospace),
                keyboardOptions = KeyboardOptions(
                    keyboardType = KeyboardType.Ascii,
                    imeAction = ImeAction.Send,
                ),
                keyboardActions = KeyboardActions(onSend = {
                    when {
                        running -> vm.notify(trFor(lang, "Tunggu perintah sebelumnya selesai.", "Wait for the previous command to finish.", "前のコマンドの完了をお待ちください。"))
                        !distro.installed -> vm.notify(trFor(lang, "Pasang Ubuntu 24 dulu.", "Install Ubuntu 24 first.", "先にUbuntu 24をインストールしてください。"))
                        else -> {
                            vm.runCommand(command)
                            command = ""
                        }
                    }
                }),
            )
            Spacer(Modifier.width(Space.sm))
            IconButton(
                onClick = {
                    when {
                        running -> vm.stopCommand()
                        !distro.installed -> vm.notify(trFor(lang, "Pasang Ubuntu 24 dulu.", "Install Ubuntu 24 first.", "先にUbuntu 24をインストールしてください。"))
                        command.isBlank() -> vm.notify(trFor(lang, "Ketik perintah dulu.", "Type a command first.", "まずコマンドを入力してください。"))
                        else -> {
                            vm.runCommand(command)
                            command = ""
                        }
                    }
                },
                modifier = Modifier
                    .size(46.dp)
                    .clip(RoundedCornerShape(16.dp))
                    .background(if (running) clay.danger else clay.accent),
            ) {
                Icon(
                    imageVector = if (running) Icons.Outlined.Stop else Icons.Outlined.PlayArrow,
                    contentDescription = if (running) tr("Hentikan", "Stop", "停止") else tr("Jalankan", "Run", "実行"),
                    tint = androidx.compose.ui.graphics.Color.White,
                )
            }
        }
    }
}

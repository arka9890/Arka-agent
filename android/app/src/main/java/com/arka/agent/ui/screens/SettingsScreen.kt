package com.arka.agent.ui.screens

import android.content.Context
import android.os.Build
import android.os.Debug
import android.os.StatFs
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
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
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.Icon
import androidx.compose.material3.TextButton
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
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import com.arka.agent.BatteryOptimization
import com.arka.agent.BuildConfig
import com.arka.agent.MainViewModel
import com.arka.agent.ui.tr
import com.arka.agent.ui.components.ClayCard
import com.arka.agent.ui.components.ClayPill
import com.arka.agent.ui.theme.Space
import com.arka.agent.ui.theme.clay
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext


@Composable
private fun SettingRowWithIcon(
    icon: androidx.compose.ui.graphics.vector.ImageVector?,
    content: @Composable () -> Unit
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically
    ) {
        if (icon != null) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                modifier = Modifier.padding(end = Space.sm),
                tint = MaterialTheme.colorScheme.primary
            )
        }
        Column(modifier = Modifier.weight(1f)) {
            content()
        }
    }
}

/** Tab Settings: tema, bahasa, font, workspace, statistik, tentang. */
@Composable
fun SettingsScreen(vm: MainViewModel) {
    val settings by vm.settings.collectAsState()
    val distro by vm.distro.collectAsState()
    val diag by vm.diagnostic.collectAsState()
    val install by vm.installProgress.collectAsState()
    val ocStatus by vm.opencodeStatus.collectAsState()
    val ocProgress by vm.opencodeProgress.collectAsState()
    val ocBusy by vm.opencodeBusy.collectAsState()
    val ocLatest by vm.ocLatest.collectAsState()
    val context = LocalContext.current

    var stats by remember { mutableStateOf<SystemStats?>(null) }
    var workspaceBytes by remember { mutableStateOf(0L) }
    var showRoundsDialog by remember { mutableStateOf(false) }
    var roundsDraft by remember { mutableStateOf("40") }
    var showPromptDialog by remember { mutableStateOf(false) }
    var promptDraft by remember { mutableStateOf("") }
    var showBudgetDialog by remember { mutableStateOf(false) }
    var budgetDraft by remember { mutableStateOf("24000") }
    var showToolOutputDialog by remember { mutableStateOf(false) }
    var toolOutputDraft by remember { mutableStateOf("4000") }
    var showTimeoutDialog by remember { mutableStateOf(false) }
    var timeoutDraft by remember { mutableStateOf("900") }
    var ocPrompt by remember { mutableStateOf("") }
    var ocReply by remember { mutableStateOf("") }
    var ocAsking by remember { mutableStateOf(false) }

    LaunchedEffect(Unit) {
        vm.refreshOpenCode()
        vm.refreshOpenCodeLatest()
    }

    // Statistik dimuat ulang berkala supaya angka selalu real-time, bukan
    // hanya sekali saat layar dibuka. Loop berhenti otomatis begitu
    // SettingsScreen keluar dari layar (LaunchedEffect dibatalkan).
    LaunchedEffect(distro.installed, distro.sizeBytes) {
        while (true) {
            stats = withContext(Dispatchers.IO) { readStats(context) }
            workspaceBytes = withContext(Dispatchers.IO) {
                runCatching { vm.workspaceSizeNow() }.getOrDefault(0L)
            }
            delay(2_000)
        }
    }

    LazyColumn(
        modifier = Modifier.fillMaxSize().padding(horizontal = Space.md),
        verticalArrangement = Arrangement.spacedBy(Space.md),
        contentPadding = androidx.compose.foundation.layout.PaddingValues(vertical = Space.md),
    ) {
        item {
            Text(tr("Setelan", "Settings", "設定"), style = MaterialTheme.typography.titleLarge)
        }

        item {
            SettingCard(tr("Tampilan", "Appearance", "外観")) {
                ChoiceRow(
                    label = tr("Tema", "Theme", "テーマ"),
                    options = listOf("system" to tr("Sistem", "System", "システム"), "dark" to tr("Gelap", "Dark", "ダーク"), "light" to tr("Terang", "Light", "ライト")),
                    selected = settings["theme"] ?: "system",
                    onSelect = { vm.updateSetting("theme", it) },
                )
                Spacer(Modifier.height(Space.sm))
                ChoiceRow(
                    label = tr("Bahasa", "Language", "言語"),
                    options = listOf("id" to tr("Indonesia", "Indonesian", "インドネシア語"), "en" to "English", "ja" to "日本語"),
                    selected = settings["language"] ?: "id",
                    onSelect = { vm.updateSetting("language", it) },
                )
                Text(
                    tr(
                        "Perubahan bahasa langsung diterapkan pada teks antarmuka.",
                        "Language changes apply immediately to the interface.",
                        "言語の変更はすぐに画面に反映されます。",
                    ),
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
                Spacer(Modifier.height(Space.sm))
                ChoiceRow(
                    label = tr("Ukuran font", "Font size", "フォントサイズ"),
                    options = listOf("small" to tr("Kecil", "Small", "小"), "medium" to tr("Sedang", "Medium", "中"), "large" to tr("Besar", "Large", "大")),
                    selected = settings["font_size"] ?: "medium",
                    onSelect = { vm.updateSetting("font_size", it) },
                )
            }
        }

        item {
            SettingCard(tr("Chat", "Chat", "チャット")) {
                ToggleRow(
                    label = tr("Gulir otomatis ke pesan terbaru", "Auto-scroll to latest message", "最新メッセージへ自動スクロール"),
                    checked = settings["auto_scroll"] != "false",
                    onChange = { vm.updateSetting("auto_scroll", it.toString()) },
                )
                // Notifikasi hanya muncul kalau jawaban datang saat tab Chat
                // tidak sedang dibuka (lihat Notifications + ChatEngine).
                ToggleRow(
                    label = tr("Notifikasi pesan baru", "New message notifications", "新着メッセージ通知"),
                    checked = settings["notifications"] != "false",
                    onChange = { vm.updateSetting("notifications", it.toString()) },
                )
            }
        }

        item {
            SettingCard(tr("Agent", "Agent", "エージェント")) {
                // Batas putaran tool: nilai ini dipakai agent loop di Rust
                // (`settings::max_tool_rounds`). Terlalu kecil membuat tugas
                // panjang (clone/build) berhenti di tengah jalan.
                val roundsValue = settings["max_tool_rounds"]?.toIntOrNull() ?: 40
                Row(
                    Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(Modifier.weight(1f)) {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Icon(Icons.Filled.Build, contentDescription = null, modifier = Modifier.size(20.dp))
                            Spacer(Modifier.width(Space.sm))
                        Text(tr("Batas putaran tool", "Max tool rounds", "ツール呼び出しの上限"), style = MaterialTheme.typography.bodyMedium)
                        }
                        Text(
                            tr(
                                "Jumlah maksimal perintah yang dijalankan model dalam satu balasan (1–2000).",
                                "Maximum commands the model may run in one reply (1–2,000).",
                                "1回の返信でモデルが実行できるコマンドの最大数（1〜2,000）。",
                            ),
                            style = MaterialTheme.typography.labelSmall,
                            color = clay.muted,
                        )
                    }
                    Spacer(Modifier.width(Space.sm))
                    TextButton(onClick = { roundsDraft = roundsValue.toString(); showRoundsDialog = true }) {
                        Text("$roundsValue")
                    }
                }
                Spacer(Modifier.height(Space.sm))
                // Ringkasan konteks: mencegah model "lupa" awal obrolan saat
                // router memilih model dengan context window kecil.
                ToggleRow(
                    label = tr("Ringkas otomatis konteks lama", "Auto-compact old context", "古いコンテキストを自動要約"),
                    checked = settings["auto_summary"] != "false",
                    onChange = { vm.updateSetting("auto_summary", it.toString()) },
                )
                Text(
                    tr(
                        "Pesan lama diringkas sebelum dikirim. Pesan asli tetap tersimpan di riwayat.",
                        "Older messages are summarized before sending. The originals stay in the history.",
                        "古いメッセージは送信前に要約されます。元のメッセージは履歴に残ります。",
                    ),
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
                Spacer(Modifier.height(Space.sm))
                // Foreground service + wake lock: mencegah Android membekukan
                // proses/stream saat layar dikunci atau aplikasi diminimize.
                ToggleRow(
                    label = tr("Jalan di latar belakang", "Run in background", "バックグラウンドで実行"),
                    checked = settings["background_run"] != "false",
                    onChange = { vm.updateSetting("background_run", it.toString()) },
                )
                Text(
                    tr(
                        "Chat tetap berjalan saat layar dikunci/minimize. Muncul notifikasi 'AI sedang menjawab'. Matikan untuk menghemat baterai.",
                        "Chat keeps running when the screen is locked/minimized. Shows an 'AI is replying' notification. Turn off to save battery.",
                        "画面をロック/最小化してもチャットは継続します。「AIが応答中」通知が表示されます。バッテリー節約のため無効にできます。",
                    ),
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
                Spacer(Modifier.height(Space.sm))
                ToggleRow(
                    label = tr(
                        "Sesuaikan konteks otomatis",
                        "Match context to model",
                        "モデルに合わせてコンテキストを自動調整",
                    ),
                    checked = settings["context_auto"] != "false",
                    onChange = { vm.updateSetting("context_auto", it.toString()) },
                )
                Text(
                    tr(
                        "Anggaran konteks mengikuti jendela konteks model yang terdeteksi (endpoint /models, nama model, atau keluarga model), jadi model besar tidak dipaksa meringkas riwayat dan model kecil tidak kena error konteks. Matikan untuk memakai 'Batas konteks' berapa pun modelnya.",
                        "The context budget follows the model's detected context window (via /models, model name, or model family), so big models aren't forced to compact early and small ones don't hit context errors. Turn off to use 'Context budget' regardless of model.",
                        "コンテキスト上限は検出されたモデルのコンテキストウィンドウ（/models・モデル名・モデルファミリー）に追従します。大きいモデルは早期要約を強いられず、小さいモデルはコンテキストエラーになりません。オフにすると「コンテキスト上限」が常に適用されます。",
                    ),
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
                Spacer(Modifier.height(Space.sm))
                val budgetValue = settings["context_budget"]?.toIntOrNull() ?: 24000
                Row(
                    Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(Modifier.weight(1f)) {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Icon(Icons.Filled.DataUsage, contentDescription = null, modifier = Modifier.size(20.dp))
                            Spacer(Modifier.width(Space.sm))
                        Text(tr("Batas konteks", "Context budget", "コンテキスト上限"), style = MaterialTheme.typography.bodyMedium)
                        }
                        Text(
                            tr(
                                "Perkiraan token yang dikirim per request (4.000–128.000). Dipakai saat otomatis mati atau angka ini diubah.",
                                "Approximate tokens sent per request (4,000–128,000). Used when auto-match is off or this value is changed.",
                                "1リクエストあたりの推定トークン数（4,000〜128,000）。自動調整がオフか、この値を変更した場合に適用されます。",
                            ),
                            style = MaterialTheme.typography.labelSmall,
                            color = clay.muted,
                        )
                    }
                    Spacer(Modifier.width(Space.sm))
                    TextButton(onClick = { budgetDraft = budgetValue.toString(); showBudgetDialog = true }) {
                        Text("$budgetValue")
                    }
                }
                Spacer(Modifier.height(Space.sm))
                val toolCharsValue = settings["tool_output_chars"]?.toIntOrNull() ?: 4000
                Row(
                    Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(Modifier.weight(1f)) {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Icon(Icons.Filled.TextSnippet, contentDescription = null, modifier = Modifier.size(20.dp))
                            Spacer(Modifier.width(Space.sm))
                        Text(tr("Batas output tool", "Tool output limit", "ツール出力の上限"), style = MaterialTheme.typography.bodyMedium)
                        }
                        Text(
                            tr(
                                "Karakter output perintah yang disimpan di konteks (1.000–20.000).",
                                "Characters of command output kept in context (1,000–20,000).",
                                "コンテキストに保持するコマンド出力の文字数（1,000〜20,000）。",
                            ),
                            style = MaterialTheme.typography.labelSmall,
                            color = clay.muted,
                        )
                    }
                    Spacer(Modifier.width(Space.sm))
                    TextButton(onClick = { toolOutputDraft = toolCharsValue.toString(); showToolOutputDialog = true }) {
                        Text("$toolCharsValue")
                    }
                }
                Spacer(Modifier.height(Space.sm))
                val timeoutValue = settings["chat_timeout_secs"]?.toIntOrNull() ?: 900
                Row(
                    Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(Modifier.weight(1f)) {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Icon(Icons.Filled.Timer, contentDescription = null, modifier = Modifier.size(20.dp))
                            Spacer(Modifier.width(Space.sm))
                        Text(tr("Batas waktu chat", "Chat timeout", "チャットのタイムアウト"), style = MaterialTheme.typography.bodyMedium)
                        }
                        Text(
                            tr(
                                "Maksimal durasi satu balasan (60–7200 detik, default 900). Cegah chat berjalan terlalu lama.",
                                "Max duration of one reply (60–7200 seconds, default 900). Prevents overly long runs.",
                                "1回の返信の最大時間（60〜7200秒、既定900）。長時間の実行を防ぎます。",
                            ),
                            style = MaterialTheme.typography.labelSmall,
                            color = clay.muted,
                        )
                    }
                    Spacer(Modifier.width(Space.sm))
                    TextButton(onClick = { timeoutDraft = timeoutValue.toString(); showTimeoutDialog = true }) {
                        Text("${timeoutValue / 60} mnt")
                    }
                }
                Spacer(Modifier.height(Space.sm))
                // System prompt kustom: kosong = prompt bawaan Arka Agent.
                val customPrompt = settings["system_prompt"].orEmpty()
                Row(
                    Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(Modifier.weight(1f)) {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Icon(Icons.Filled.Description, contentDescription = null, modifier = Modifier.size(20.dp))
                            Spacer(Modifier.width(Space.sm))
                        Text(tr("System prompt", "System prompt", "システムプロンプト"), style = MaterialTheme.typography.bodyMedium)
                        }
                        Text(
                            if (customPrompt.isBlank()) {
                                tr("Memakai prompt bawaan Arka Agent.", "Using the built-in Arka Agent prompt.", "Arka Agentの標準プロンプトを使用中。")
                            } else {
                                tr(
                                    "Kustom · ${customPrompt.length} karakter",
                                    "Custom · ${customPrompt.length} characters",
                                    "カスタム · ${customPrompt.length}文字",
                                )
                            },
                            style = MaterialTheme.typography.labelSmall,
                            color = clay.muted,
                        )
                    }
                    Spacer(Modifier.width(Space.sm))
                    TextButton(onClick = {
                        if (customPrompt.isBlank()) {
                            // Isi awal dengan prompt bawaan supaya pengguna
                            // bisa mengubah sedikit-sedikit, bukan mulai kosong.
                            vm.loadDefaultSystemPrompt { text ->
                                promptDraft = text
                                showPromptDialog = true
                            }
                        } else {
                            promptDraft = customPrompt
                            showPromptDialog = true
                        }
                    }) { Text(tr("Ubah", "Edit", "編集")) }
                }
                if (customPrompt.isNotBlank()) {
                    TextButton(onClick = { vm.updateSetting("system_prompt", "") }) {
                        Text(tr("Kembalikan ke bawaan", "Reset to default", "標準に戻す"))
                    }
                }
            }
        }

        item {
            SettingCard(tr("MCP", "MCP", "MCP")) {
                // Server MCP disimpan sebagai JSON array di tabel settings yang
                // sama dengan versi Windows (`mcp_servers`), jadi formatnya
                // persis sama: name, command, args, env, enabled.
                val saved = settings["mcp_servers"].orEmpty()
                var mcpText by remember(saved) {
                    mutableStateOf(saved.ifBlank { "[]" })
                }
                var mcpError by remember(saved) { mutableStateOf<String?>(null) }
                Text(
                    tr(
                        "Server MCP dijalankan saat chat dimulai dan tool-nya ikut tersedia untuk model.",
                        "MCP servers are started when a chat begins and their tools are offered to the model.",
                        "MCP サーバーはチャット開始時に起動され、そのツールがモデルに提供されます。",
                    ),
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
                Spacer(Modifier.height(Space.sm))
                OutlinedTextField(
                    value = mcpText,
                    onValueChange = {
                        mcpText = it
                        mcpError = null
                    },
                    modifier = Modifier.fillMaxWidth().heightIn(min = 140.dp),
                    textStyle = MaterialTheme.typography.labelSmall,
                    placeholder = {
                        Text(
                            """[{"name":"rustudio","command":"rustudio","args":["mcp"],"enabled":true}]"""
                        )
                    },
                )
                Spacer(Modifier.height(Space.xs))
                Row(verticalAlignment = Alignment.CenterVertically) {
                    TextButton(onClick = {
                        val err = validateMcpServers(mcpText)
                        if (err != null) {
                            mcpError = err
                        } else {
                            vm.updateSetting("mcp_servers", mcpText.trim().ifBlank { "[]" })
                        }
                    }) { Text(tr("Simpan MCP", "Save MCP", "MCPを保存")) }
                    TextButton(onClick = {
                        mcpText = MCP_RUSTUDIO_EXAMPLE
                        mcpError = null
                    }) { Text(tr("Contoh rustudio", "rustudio example", "rustudio の例")) }
                }
                mcpError?.let {
                    Text(
                        it,
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.error,
                    )
                }
                Text(
                    tr(
                        "Berlaku untuk chat berikutnya. Server stdio dijalankan sebagai proses aplikasi (bukan lewat proot).",
                        "Applies to the next chat. stdio servers run as app processes (not through proot).",
                        "次のチャットから適用されます。stdio サーバーはアプリのプロセスとして起動します（proot 経由ではありません）。",
                    ),
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
            }
        }

        item {
            SettingCard(tr("OpenCode (engine)", "OpenCode (engine)", "OpenCode（エンジン）")) {
                // Engine OpenCode = binary `opencode serve` resmi yang berjalan
                // di proot (port 4096). Chat Arka Biasa tidak lewat sini;
                // kartu ini untuk memasang/menyalakan server dan tes prompt.
                val st = ocStatus
                Text(
                    when {
                        st == null -> tr("Memeriksa engine…", "Checking engine…", "エンジンを確認中…")
                        st.installed -> tr(
                            "Terpasang: v${st.version ?: "?"}",
                            "Installed: v${st.version ?: "?"}",
                            "インストール済み: v${st.version ?: "?"}",
                        )
                        else -> tr(
                            "Belum terpasang (unduhan ~100 MB).",
                            "Not installed (about 100 MB download).",
                            "未インストール（約100 MB のダウンロード）。",
                        )
                    },
                    style = MaterialTheme.typography.bodyMedium,
                )
                Text(
                    when {
                        st == null -> ""
                        !st.running -> tr("Server: mati", "Server: stopped", "サーバー: 停止中")
                        st.healthy -> tr(
                            "Server: berjalan & sehat di port ${st.port}",
                            "Server: running & healthy on port ${st.port}",
                            "サーバー: ポート ${st.port} で実行中",
                        )
                        else -> tr(
                            "Server: proses hidup, belum sehat di port ${st.port}",
                            "Server: process alive, not healthy yet on port ${st.port}",
                            "サーバー: プロセスは実行中ですが未応答です（ポート ${st.port}）",
                        )
                    },
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
                Text(
                    tr(
                        "Provider dari tab Provider disinkronkan otomatis ke OpenCode saat server dimulai.",
                        "Providers from the Provider tab are synced to OpenCode automatically at server start.",
                        "プロバイダータブのプロバイダーはサーバー起動時に自動で OpenCode に同期されます。",
                    ),
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
                ocLatest?.let { latest ->
                    Text(
                        if (latest.updateAvailable) {
                            tr(
                                "Pembaruan tersedia: v${latest.latest}",
                                "Update available: v${latest.latest}",
                                "更新あり: v${latest.latest}",
                            )
                        } else {
                            tr(
                                "Engine sudah versi terbaru (v${latest.latest ?: "?"})",
                                "Engine is up to date (v${latest.latest ?: "?"})",
                                "エンジンは最新です（v${latest.latest ?: "?"}）",
                            )
                        },
                        style = MaterialTheme.typography.labelSmall,
                        color = if (latest.updateAvailable) clay.accent else clay.muted,
                    )
                }
                ocProgress?.let { (pct, label) ->
                    Text(
                        "$label ($pct%)",
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.accent,
                    )
                }
                Spacer(Modifier.height(Space.xs))
                Row(verticalAlignment = Alignment.CenterVertically) {
                    TextButton(
                        onClick = { vm.installOpenCode() },
                        enabled = !ocBusy && st?.installed != true,
                    ) { Text(tr("Pasang engine", "Install engine", "エンジンをインストール")) }
                    if (st?.running == true) {
                        TextButton(onClick = { vm.stopOpenCode() }, enabled = !ocBusy) {
                            Text(tr("Matikan server", "Stop server", "サーバーを停止"))
                        }
                    } else {
                        TextButton(
                            onClick = { vm.startOpenCode() },
                            enabled = !ocBusy && st?.installed == true,
                        ) { Text(tr("Mulai server", "Start server", "サーバーを開始")) }
                    }
                    TextButton(
                        onClick = {
                            vm.refreshOpenCode()
                            vm.refreshOpenCodeLatest()
                        },
                        enabled = !ocBusy,
                    ) {
                        Text(tr("Segarkan", "Refresh", "更新"))
                    }
                }
                // Baris sendiri: empat TextButton dalam satu Row membuat
                // label terakhir terdesak sampai patah per huruf di layar kecil.
                Row(verticalAlignment = Alignment.CenterVertically) {
                    TextButton(
                        onClick = { vm.updateOpenCode() },
                        enabled = !ocBusy && ocLatest?.updateAvailable == true,
                    ) {
                        Text(tr("Perbarui engine", "Update engine", "エンジンを更新"))
                    }
                    if (ocLatest?.updateAvailable == true) {
                        Text(
                            tr(
                                "Unduh versi terbaru dari registry npm.",
                                "Download the latest version from the npm registry.",
                                "npm レジストリから最新版をダウンロードします。",
                            ),
                            style = MaterialTheme.typography.labelSmall,
                            color = clay.muted,
                        )
                    }
                }
                val tail = st?.logTail.orEmpty()
                if (tail.isNotBlank()) {
                    Text(
                        tail,
                        style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                        color = clay.muted,
                    )
                }
                Spacer(Modifier.height(Space.sm))
                Text(
                    tr(
                        "Tes chat langsung ke OpenCode:",
                        "Test chat directly to OpenCode:",
                        "OpenCode への直接チャットテスト:",
                    ),
                    style = MaterialTheme.typography.labelMedium,
                )
                OutlinedTextField(
                    value = ocPrompt,
                    onValueChange = { ocPrompt = it },
                    modifier = Modifier.fillMaxWidth(),
                    placeholder = {
                        Text(tr("Tulis pesan tes…", "Type a test prompt…", "テストメッセージを入力…"))
                    },
                )
                Row(verticalAlignment = Alignment.CenterVertically) {
                    TextButton(
                        onClick = {
                            val q = ocPrompt.trim()
                            if (q.isBlank() || ocAsking) return@TextButton
                            ocAsking = true
                            ocReply = ""
                            vm.askOpenCode(q) { result ->
                                ocAsking = false
                                ocReply = result.getOrElse { it.message ?: "Gagal" }
                            }
                        },
                        enabled = !ocBusy && ocPrompt.isNotBlank() && st?.healthy == true,
                    ) {
                        Text(
                            if (ocAsking) tr("Menunggu…", "Waiting…", "待機中…")
                            else tr("Kirim ke OpenCode", "Send to OpenCode", "OpenCode に送信")
                        )
                    }
                    if (st?.healthy != true) {
                        Text(
                            tr(
                                "Nyalakan server dulu untuk tes chat.",
                                "Start the server first to test chat.",
                                "チャットテストには先にサーバーを起動してください。",
                            ),
                            style = MaterialTheme.typography.labelSmall,
                            color = clay.muted,
                        )
                    }
                }
                if (ocReply.isNotBlank()) {
                    Text(
                        ocReply,
                        style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                        color = clay.onSurface,
                    )
                }
            }
        }

        item {
            SettingCard(tr("Baterai & latar belakang", "Battery & background", "バッテリーとバックグラウンド")) {
                // Status di-refresh tiap kali tab dibuka kembali dari dialog
                // sistem, supaya tombol tidak menampilkan status lama.
                val lifecycle = LocalLifecycleOwner.current.lifecycle
                var ignoring by remember {
                    mutableStateOf(BatteryOptimization.isIgnoring(context))
                }
                DisposableEffect(lifecycle) {
                    val observer = LifecycleEventObserver { _, event ->
                        if (event == Lifecycle.Event.ON_RESUME) {
                            ignoring = BatteryOptimization.isIgnoring(context)
                        }
                    }
                    lifecycle.addObserver(observer)
                    onDispose { lifecycle.removeObserver(observer) }
                }

                InfoRow(
                    tr("Optimasi baterai", "Battery optimization", "バッテリー最適化"),
                    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) {
                        tr("tidak berlaku", "not applicable", "対象外")
                    } else if (ignoring) {
                        tr("Arka Agent dikecualikan ✓", "Arka Agent is exempt ✓", "Arka Agentは除外済み ✓")
                    } else {
                        tr("masih dibatasi", "still restricted", "まだ制限されています")
                    },
                )
                Text(
                    tr(
                        "Supaya chat tidak mati saat layar dikunci/minimize, izinkan Arka Agent mengabaikan optimasi baterai. Di Xiaomi/OPPO/Vivo, aktifkan juga Auto-start di info aplikasi.",
                        "To keep chat running when the screen is locked/minimized, allow Arka Agent to ignore battery optimization. On Xiaomi/OPPO/Vivo, also enable Auto-start in app info.",
                        "画面ロック/最小化時にチャットを止めないため、Arka Agentをバッテリー最適化の対象外にしてください。Xiaomi/OPPO/Vivoではアプリ情報で自動起動も有効にしてください。",
                    ),
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
                Spacer(Modifier.height(Space.sm))
                Row {
                    TextButton(
                        onClick = {
                            runCatching {
                                context.startActivity(BatteryOptimization.requestIntent(context))
                            }.onFailure {
                                runCatching { context.startActivity(BatteryOptimization.settingsIntent()) }
                            }
                        },
                        enabled = Build.VERSION.SDK_INT >= Build.VERSION_CODES.M && !ignoring,
                    ) {
                        Text(tr("Kecualikan", "Exempt", "除外する"))
                    }
                    Spacer(Modifier.width(Space.xs))
                    TextButton(onClick = {
                        runCatching { context.startActivity(BatteryOptimization.appDetailsIntent(context)) }
                    }) {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Icon(Icons.Filled.Info, contentDescription = null, modifier = Modifier.size(20.dp))
                            Spacer(Modifier.width(Space.sm))
                        Text(tr("Info aplikasi", "App info", "アプリ情報"))
                        }
                    }
                }
            }
        }

        item {
            SettingCard(tr("Workspace", "Workspace", "ワークスペース")) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Icon(Icons.Filled.Folder, contentDescription = null, modifier = Modifier.size(20.dp))
                    Spacer(Modifier.width(Space.sm))
                InfoRow(tr("Path di aplikasi", "App path", "アプリ内パス"), "/root/storage")
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Icon(Icons.Filled.Storage, contentDescription = null, modifier = Modifier.size(20.dp))
                    Spacer(Modifier.width(Space.sm))
                InfoRow(tr("Ukuran workspace", "Workspace size", "ワークスペースのサイズ"), humanSize(workspaceBytes))
                }
                InfoRow("Rootfs Ubuntu", humanSize(distro.sizeBytes))
                InfoRow(
                    tr("Status Ubuntu", "Ubuntu status", "Ubuntuの状態"),
                    if (distro.installed) tr("terpasang", "installed", "インストール済み") else tr("belum terpasang", "not installed", "未インストール"),
                )
                Spacer(Modifier.height(Space.sm))
                Row {
                    TextButton(onClick = { vm.runDiagnostic() }) { Text(tr("Tes distro", "Test distro", "ディストリをテスト")) }
                    if (!distro.installed) {
                        Spacer(Modifier.width(Space.xs))
                        TextButton(
                            onClick = { vm.installUbuntu() },
                            enabled = install == null,
                        ) { Text(if (install == null) tr("Pasang Ubuntu 24", "Install Ubuntu 24", "Ubuntu 24をインストール") else tr("Memasang…", "Installing…", "インストール中…")) }
                    }
                }
                install?.let { progress ->
                    Text(
                        "${progress.first}% · ${progress.second}",
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.accent,
                    )
                }
                diag?.let {
                    Text(
                        it,
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.muted,
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(10.dp))
                            .background(clay.background)
                            .padding(10.dp),
                    )
                }
            }
        }

        item {
            SettingCard(tr("Sistem", "System", "システム")) {
                stats?.let { s ->
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Icon(Icons.Filled.Memory, contentDescription = null, modifier = Modifier.size(20.dp))
                        Spacer(Modifier.width(Space.sm))
                    InfoRow(tr("RAM aplikasi", "App RAM", "アプリRAM"), "${s.appRamMb} MB")
                    }
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Icon(Icons.Filled.SdStorage, contentDescription = null, modifier = Modifier.size(20.dp))
                        Spacer(Modifier.width(Space.sm))
                    InfoRow(tr("Storage bebas", "Free storage", "空きストレージ"), humanSize(s.freeStorageBytes))
                    }
                    InfoRow("CPU", s.cpuAbi)
                    InfoRow("Android", "API ${Build.VERSION.SDK_INT}")
                } ?: Text(tr("Memuat…", "Loading…", "読み込み中…"), style = MaterialTheme.typography.labelSmall, color = clay.muted)
            }
        }

        item {
            SettingCard(tr("Tentang", "About", "アプリについて")) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Arka Agent", style = MaterialTheme.typography.titleSmall)
                    Spacer(Modifier.width(Space.sm))
                    ClayPill("v${BuildConfig.VERSION_NAME}", clay.accent)
                }
                Spacer(Modifier.height(Space.xs))
                Text(
                    tr(
                        "AI Agent dengan workspace Ubuntu 24 di perangkat. " +
                            "Chat AI, jalankan Python/Git, kelola file — tanpa server.",
                        "AI agent with an Ubuntu 24 workspace on your device. " +
                            "Chat with AI, run Python/Git, manage files — no server needed.",
                        "端末内にUbuntu 24ワークスペースを持つAIエージェント。AIとチャットし、Python/Gitを実行し、ファイルを管理できます。サーバー不要です。",
                    ),
                    style = MaterialTheme.typography.bodySmall,
                    color = clay.muted,
                )
            }
        }
    }

    if (showRoundsDialog) {
        val parsed = roundsDraft.trim().toIntOrNull()
        val valid = parsed != null && parsed in 1..2000
        AlertDialog(
            onDismissRequest = { showRoundsDialog = false },
            title = { Text(tr("Batas putaran tool", "Max tool rounds", "ツール呼び出しの上限")) },
            text = {
                Column {
                    OutlinedTextField(
                        value = roundsDraft,
                        onValueChange = { roundsDraft = it.filter(Char::isDigit).take(4) },
                        singleLine = true,
                        label = { Text(tr("Jumlah putaran", "Number of rounds", "回数")) },
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Spacer(Modifier.height(Space.xs))
                    Text(
                        tr(
                            "1–2000. Default 40. Naikkan untuk tugas panjang seperti clone atau build.",
                            "1–2,000. Default 40. Raise it for long tasks like clone or build.",
                            "1〜2,000。既定値は40。cloneやbuildなど長い作業では増やしてください。",
                        ),
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.muted,
                    )
                }
            },
            confirmButton = {
                TextButton(
                    enabled = valid,
                    onClick = {
                        vm.updateSetting("max_tool_rounds", parsed.toString())
                        showRoundsDialog = false
                    },
                ) { Text(tr("Simpan", "Save", "保存")) }
            },
            dismissButton = {
                TextButton(onClick = { showRoundsDialog = false }) { Text(tr("Batal", "Cancel", "キャンセル")) }
            },
        )
    }

    if (showBudgetDialog) {
        val parsed = budgetDraft.trim().toIntOrNull()
        val valid = parsed != null && parsed in 4_000..128_000
        AlertDialog(
            onDismissRequest = { showBudgetDialog = false },
            title = { Text(tr("Batas konteks", "Context budget", "コンテキスト上限")) },
            text = {
                Column {
                    OutlinedTextField(
                        value = budgetDraft,
                        onValueChange = { budgetDraft = it.filter(Char::isDigit).take(6) },
                        singleLine = true,
                        label = { Text(tr("Token", "Tokens", "トークン")) },
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Spacer(Modifier.height(Space.xs))
                    Text(
                        tr(
                            "4.000–128.000. Default 24.000. Turunkan kalau combo/router sering memakai model berkonteks kecil.",
                            "4,000–128,000. Default 24,000. Lower it if your combo/router often uses small-context models.",
                            "4,000〜128,000。既定値は24,000。小さいコンテキストのモデルを使う場合は下げてください。",
                        ),
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.muted,
                    )
                }
            },
            confirmButton = {
                TextButton(
                    enabled = valid,
                    onClick = {
                        vm.updateSetting("context_budget", parsed.toString())
                        showBudgetDialog = false
                    },
                ) { Text(tr("Simpan", "Save", "保存")) }
            },
            dismissButton = {
                TextButton(onClick = { showBudgetDialog = false }) { Text(tr("Batal", "Cancel", "キャンセル")) }
            },
        )
    }

    if (showTimeoutDialog) {
        val parsed = timeoutDraft.trim().toIntOrNull()
        val valid = parsed != null && parsed in 60..7_200
        AlertDialog(
            onDismissRequest = { showTimeoutDialog = false },
            title = { Text(tr("Batas waktu chat", "Chat timeout", "チャットのタイムアウト")) },
            text = {
                Column {
                    OutlinedTextField(
                        value = timeoutDraft,
                        onValueChange = { timeoutDraft = it.filter(Char::isDigit).take(4) },
                        singleLine = true,
                        label = { Text(tr("Detik", "Seconds", "秒")) },
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Spacer(Modifier.height(Space.xs))
                    Text(
                        tr(
                            "60–7200 detik. Default 900 (15 menit). Chat yang melewati batas dihentikan otomatis.",
                            "60–7200 seconds. Default 900 (15 min). Chats exceeding the limit stop automatically.",
                            "60〜7200秒。既定900秒（15分）。超過すると自動停止します。",
                        ),
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.muted,
                    )
                }
            },
            confirmButton = {
                TextButton(
                    enabled = valid,
                    onClick = {
                        vm.updateSetting("chat_timeout_secs", parsed.toString())
                        showTimeoutDialog = false
                    },
                ) { Text(tr("Simpan", "Save", "保存")) }
            },
            dismissButton = {
                TextButton(onClick = { showTimeoutDialog = false }) { Text(tr("Batal", "Cancel", "キャンセル")) }
            },
        )
    }

    if (showToolOutputDialog) {
        val parsed = toolOutputDraft.trim().toIntOrNull()
        val valid = parsed != null && parsed in 1_000..20_000
        AlertDialog(
            onDismissRequest = { showToolOutputDialog = false },
            title = { Text(tr("Batas output tool", "Tool output limit", "ツール出力の上限")) },
            text = {
                Column {
                    OutlinedTextField(
                        value = toolOutputDraft,
                        onValueChange = { toolOutputDraft = it.filter(Char::isDigit).take(5) },
                        singleLine = true,
                        label = { Text(tr("Karakter", "Characters", "文字数")) },
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Spacer(Modifier.height(Space.xs))
                    Text(
                        tr(
                            "1.000–20.000. Default 4.000. Output lebih panjang memakan konteks dan mempercepat model lupa.",
                            "1,000–20,000. Default 4,000. Longer output consumes context and makes the model forget sooner.",
                            "1,000〜20,000。既定値は4,000。出力が長いとコンテキストを消費し、モデルが忘れやすくなります。",
                        ),
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.muted,
                    )
                }
            },
            confirmButton = {
                TextButton(
                    enabled = valid,
                    onClick = {
                        vm.updateSetting("tool_output_chars", parsed.toString())
                        showToolOutputDialog = false
                    },
                ) { Text(tr("Simpan", "Save", "保存")) }
            },
            dismissButton = {
                TextButton(onClick = { showToolOutputDialog = false }) { Text(tr("Batal", "Cancel", "キャンセル")) }
            },
        )
    }

    if (showPromptDialog) {
        AlertDialog(
            onDismissRequest = { showPromptDialog = false },
            title = { Text(tr("System prompt", "System prompt", "システムプロンプト")) },
            text = {
                Column {
                    OutlinedTextField(
                        value = promptDraft,
                        onValueChange = { promptDraft = it },
                        modifier = Modifier.fillMaxWidth().heightIn(min = 180.dp, max = 320.dp),
                        textStyle = MaterialTheme.typography.bodySmall,
                    )
                    Spacer(Modifier.height(Space.xs))
                    Text(
                        tr(
                            "Kosongkan lalu simpan untuk kembali ke prompt bawaan. Berlaku untuk chat berikutnya.",
                            "Clear and save to return to the built-in prompt. Applies to the next chat.",
                            "空にして保存すると標準プロンプトに戻ります。次のチャットから適用されます。",
                        ),
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.muted,
                    )
                }
            },
            confirmButton = {
                TextButton(onClick = {
                    vm.updateSetting("system_prompt", promptDraft.trim())
                    showPromptDialog = false
                }) { Text(tr("Simpan", "Save", "保存")) }
            },
            dismissButton = {
                Row {
                    TextButton(onClick = {
                        vm.loadDefaultSystemPrompt { promptDraft = it }
                    }) { Text(tr("Muat bawaan", "Load default", "標準を読込")) }
                    TextButton(onClick = { showPromptDialog = false }) { Text(tr("Batal", "Cancel", "キャンセル")) }
                }
            },
        )
    }
}

private data class SystemStats(
    val appRamMb: Long,
    val freeStorageBytes: Long,
    val cpuAbi: String,
)

private fun readStats(context: Context): SystemStats {
    val stat = StatFs(context.filesDir.absolutePath)

    // RAM yang dipakai aplikasi ini saja (PSS), bukan total RAM perangkat.
    val mem = Debug.MemoryInfo()
    Debug.getMemoryInfo(mem)
    val appRamMb = (mem.totalPss * 1024L) / (1024L * 1024L)

    return SystemStats(
        appRamMb = appRamMb,
        freeStorageBytes = stat.availableBytes,
        cpuAbi = Build.SUPPORTED_ABIS.firstOrNull() ?: "—",
    )
}

/** Contoh konfigurasi MCP untuk rustudio (tombol di Setelan). */
private const val MCP_RUSTUDIO_EXAMPLE =
    """[{"name":"rustudio","command":"rustudio","args":["mcp"],"enabled":true}]"""

/**
 * Validasi JSON server MCP sebelum disimpan.
 *
 * `null` = sah. Rust juga memvalidasi saat dipakai, tapi pesan di sini
 * muncul langsung saat tombol ditekan, bukan diam-diam jatuh ke daftar kosong.
 */
private fun validateMcpServers(text: String): String? {
    val raw = text.trim().ifBlank { "[]" }
    val arr = try {
        org.json.JSONArray(raw)
    } catch (e: Exception) {
        return "JSON tidak valid: ${e.message}"
    }
    for (i in 0 until arr.length()) {
        val o = arr.optJSONObject(i) ?: return "Item ${i + 1} harus berupa objek"
        if (o.optString("command").isBlank()) return "Item ${i + 1}: command wajib diisi"
    }
    return null
}

@Composable
private fun SettingCard(title: String, content: @Composable () -> Unit) {
    ClayCard(Modifier.fillMaxWidth()) {
        Text(title, style = MaterialTheme.typography.titleSmall, color = clay.accent)
        Spacer(Modifier.height(Space.sm))
        content()
    }
}

@Composable
private fun ChoiceRow(
    label: String,
    options: List<Pair<String, String>>,
    selected: String,
    onSelect: (String) -> Unit,
) {
    Column {
        Text(label, style = MaterialTheme.typography.bodyMedium)
        Spacer(Modifier.height(Space.xs))
        Row(horizontalArrangement = Arrangement.spacedBy(Space.xs)) {
            options.forEach { (id, text) ->
                FilterChip(
                    selected = selected == id,
                    onClick = { onSelect(id) },
                    label = { Text(text, style = MaterialTheme.typography.labelSmall) },
                )
            }
        }
    }
}

@Composable
private fun ToggleRow(
    label: String,
    checked: Boolean,
    enabled: Boolean = true,
    onChange: (Boolean) -> Unit,
) {
    Row(
        Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Text(
            label,
            style = MaterialTheme.typography.bodyMedium,
            color = if (enabled) clay.onSurface else clay.muted,
        )
        Switch(checked = checked, onCheckedChange = onChange, enabled = enabled)
    }
}

@Composable
private fun InfoRow(label: String, value: String) {
    Row(
        Modifier.fillMaxWidth().padding(vertical = 2.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Text(label, style = MaterialTheme.typography.bodySmall, color = clay.muted)
        Text(value, style = MaterialTheme.typography.bodySmall)
    }
}

package com.arka.agent.ui.screens

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Add
import androidx.compose.material.icons.outlined.AttachFile
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.Delete
import androidx.compose.material.icons.outlined.Edit
import androidx.compose.material.icons.outlined.KeyboardArrowDown
import androidx.compose.material.icons.outlined.Menu
import androidx.compose.material.icons.outlined.MoreVert
import androidx.compose.material.icons.outlined.Refresh
import androidx.compose.material.icons.outlined.Send
import androidx.compose.material.icons.outlined.Stop
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.Divider
import androidx.compose.material3.IconButton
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
import androidx.compose.runtime.setValue
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.snapshotFlow
import kotlinx.coroutines.flow.first
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.arka.agent.ChatEngine
import com.arka.agent.ComposerSend
import com.arka.agent.MainViewModel
import com.arka.agent.OcTurnScope
import com.arka.agent.SlashSkills
import com.arka.agent.OcListScroll
import com.arka.agent.ui.LocalLanguage
import com.arka.agent.ui.tr
import com.arka.agent.ui.trFor
import com.arka.agent.core.AttachmentCaps
import com.arka.agent.core.AttachmentRef
import com.arka.agent.core.FileInfo
import com.arka.agent.core.OPENCODE_LOCAL_PROVIDER_ID
import com.arka.agent.core.Message
import com.arka.agent.core.Session
import com.arka.agent.ui.components.ClayCard
import com.arka.agent.ui.components.ClayPill
import com.arka.agent.ui.theme.Space
import com.arka.agent.ui.theme.clay

/**
 * Tab Chat.
 *
 * Layar saat belum ada sesi: ajakan mulai. Saat sesi aktif: riwayat pesan,
 * kolom input, lampiran file, dan pemilih model di kanan atas. Sidebar kiri
 * berisi daftar sesi (⋮: ganti nama / hapus) dan tombol sesi baru.
 */
@Composable
fun ChatScreen(vm: MainViewModel) {
    val sessions by vm.sessions.collectAsState()
    val currentId by vm.currentSessionId.collectAsState()
    val messages by vm.messages.collectAsState()
    val streaming by vm.streamingText.collectAsState()
    val busy by vm.busy.collectAsState()
    val agentStatus by vm.agentStatus.collectAsState()
    val activity by vm.activity.collectAsState()
    val turnActive by vm.turnActive.collectAsState()
    val settings by vm.settings.collectAsState()
    val providers by vm.providers.collectAsState()
    val approvals by vm.approvals.collectAsState()
    val questions by vm.questions.collectAsState()
    val skills by vm.skills.collectAsState()
    val ocModels by vm.ocModels.collectAsState()
    val ocMessages by vm.ocMessages.collectAsState()
    val ocTurnsInFlight by vm.ocTurnsInFlight.collectAsState()
    val ocPendingPermission by vm.ocPendingPermission.collectAsState()
    val ocPendingQuestion by vm.ocPendingQuestion.collectAsState()
    val ocFormSubmittingKey by vm.ocFormSubmittingKey.collectAsState()
    val ocSessions by vm.ocSessions.collectAsState()
    val ocSessionId by vm.ocSessionId.collectAsState()
    val ocStatus by vm.opencodeStatus.collectAsState()

    val current = sessions.firstOrNull { it.id == currentId }
    // Backend ditentukan provider sesi ini: provider lokal OpenCode berarti
    // chat lewat engine, provider lain lewat loop Arka. Satu tab Chat.
    val viaOpenCode = current?.providerId == OPENCODE_LOCAL_PROVIDER_ID
    // Sesi lama bisa punya provider_id kosong. Pakai provider default sebagai
    // fallback supaya daftar model tetap bisa dimuat dan dipilih.
    val activeProvider = current?.providerId?.let { pid -> providers.firstOrNull { it.id == pid } }
        ?: providers.firstOrNull { it.isDefault }
        ?: providers.firstOrNull()
    // Turn OpenCode milik pasangan sesi yang TAMPIL saja: turn di sesi
    // OpenCode/sesi Arka lain yang jalan di latar tidak menyamar jadi
    // tombol Stop di sini, dan sesi yang tampil tetap bisa dikirimi
    // pesan. Mengamati StateFlow turn-nya supaya perubahan di latar
    // (mulai/selesai) langsung recompose.
    val ocTurnHere = OcTurnScope.isTurnFor(ocTurnsInFlight, currentId, ocSessionId)

    var drawer by remember { mutableStateOf(false) }
    // Composer di-key per sesi + per engine: draft/lampiran/reply dari sesi
    // (atau engine) sebelumnya tidak boleh terbawa ke sesi yang dibuka,
    // apalagi ikut terkirim ke sana. Pindah sesi = composer mulai kosong.
    var input by remember(currentId, viaOpenCode) { mutableStateOf("") }
    var attachments by remember(currentId, viaOpenCode) { mutableStateOf<List<AttachmentRef>>(emptyList()) }
    // Menu model di-key per sesi+provider: popup sesi/provider lama tidak
    // boleh tertinggal terbuka saat pengguna berpindah.
    var showModelMenu by remember(currentId, activeProvider?.id) { mutableStateOf(false) }
    var modelQuery by remember { mutableStateOf("") }
    var models by remember { mutableStateOf<List<String>>(emptyList()) }
    var refreshingModels by remember { mutableStateOf(false) }
    var modelInput by remember { mutableStateOf<String?>(null) }
    var preview by remember { mutableStateOf<FileInfo?>(null) }
    // Dialog pilihan workspace untuk sesi baru: buat folder baru, atau pakai
    // folder sesi lain yang sudah ada.
    var newSessionPicker by remember { mutableStateOf(false) }
    // Reply state: pesan mana yang sedang dibalas, teksnya untuk preview.
    var replyingTo by remember(currentId, viaOpenCode) { mutableStateOf<Message?>(null) }
    var replyPreview by remember(currentId, viaOpenCode) { mutableStateOf<String?>(null) }
    // Reply di mode OpenCode: pesan engine yang sedang dibalas.
    var ocReplyingTo by remember(currentId, viaOpenCode) { mutableStateOf<com.arka.agent.core.OpenCodeChatItem?>(null) }
    var ocReplyPreview by remember(currentId, viaOpenCode) { mutableStateOf<String?>(null) }
    // Target rename/hapus sesi OpenCode di drawer.
    var ocRenameTarget by remember { mutableStateOf<com.arka.agent.core.OpenCodeSessionUi?>(null) }
    var ocDeleteTarget by remember { mutableStateOf<com.arka.agent.core.OpenCodeSessionUi?>(null) }
    // Target lompatan saat kutipan reply diketuk (diisi hasil jumpToMessage).
    var jumpRequest by remember { mutableStateOf<String?>(null) }
    val lang = LocalLanguage.current
    val context = LocalContext.current
    val clipboard = remember {
        context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
    }
    val onCopy: (String) -> Unit = { text ->
        runCatching {
            clipboard.setPrimaryClip(ClipData.newPlainText("Arka Agent", text))
            vm.notify(trFor(
                lang, "Pesan disalin.", "Message copied.", "メッセージをコピーしました。",
            ))
        }.onFailure { vm.notify(it.message ?: "Gagal menyalin") }
    }

    // Pemilih lampiran langsung ke file manager perangkat (SAF). File tidak
    // disalin ke workspace — cukup URI content:// yang dibawa ke pesan.
    val attachLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.OpenMultipleDocuments(),
    ) { uris ->
        if (uris.isNotEmpty()) {
            vm.describeUris(uris) { refs ->
                // Gerbang agregat picker (AND-T7 / I-12): jumlah + total
                // ukuran yang diketahui diterapkan SEBELUM masuk state;
                // subset yang diterima tetap ditambahkan, sisanya
                // diberitahu lewat notify. Duplikat URI yang sudah
                // terlampir dibuang dulu supaya tidak memakan jatah.
                val fresh = refs.filter { ref -> attachments.none { it.uri == ref.uri } }
                val selection = AttachmentCaps.selectWithinCaps(
                    attachments.map { it.size },
                    fresh.map { it.size },
                )
                val accepted = selection.acceptedIndices.map { fresh[it] }
                // Izin persistable hanya untuk yang diterima (M-10):
                // tanpa ini grant SAF mati saat reboot dan lampiran lama
                // tidak terbaca. Provider yang menolak persistable
                // (banyak SAF tidak meng-grant) hanya gagal sesi ini —
                // binding dibungkus runCatching per URI, lampiran tetap
                // berfungsi selama proses hidup.
                accepted.forEach { ref ->
                    runCatching {
                        context.contentResolver.takePersistableUriPermission(
                            Uri.parse(ref.uri),
                            Intent.FLAG_GRANT_READ_URI_PERMISSION,
                        )
                    }
                }
                attachments = attachments + accepted
                val reasons = mutableListOf<String>()
                if (selection.rejectedForCount > 0) {
                    reasons += trFor(
                        lang,
                        "maksimal ${AttachmentCaps.MAX_COUNT} lampiran",
                        "at most ${AttachmentCaps.MAX_COUNT} attachments",
                        "添付は最大${AttachmentCaps.MAX_COUNT}件まで",
                    )
                }
                if (selection.rejectedForSize > 0) {
                    reasons += trFor(
                        lang,
                        "total ukuran lampiran melebihi 32 MB",
                        "total attachment size exceeds 32 MB",
                        "添付の合計サイズが32 MBを超えています",
                    )
                }
                if (reasons.isNotEmpty()) {
                    vm.notify(trFor(
                        lang,
                        "Sebagian lampiran ditolak: ${reasons.joinToString(", ")}.",
                        "Some attachments were rejected: ${reasons.joinToString(", ")}.",
                        "一部の添付が拒否されました: ${reasons.joinToString(", ")}。",
                    ))
                }
            }
        }
    }
    val menuModels = (listOfNotNull(current?.model?.takeIf { it.isNotBlank() }) + models).distinct()
    val filteredModels = menuModels.filter { it.contains(modelQuery, ignoreCase = true) }
    val topBarModels = if (viaOpenCode) {
        ocModels.map { it.entry }.filter { it.contains(modelQuery, ignoreCase = true) }
    } else {
        filteredModels
    }

    LaunchedEffect(currentId, activeProvider?.id) {
        // Refresh model sesi/provider lama tidak lagi relevan: indikator
        // refresh dimatikan di sini karena callback refresh yang digerbang
        // (provider sudah pindah) tidak akan pernah tiba.
        refreshingModels = false
        val pid = activeProvider?.id
        if (pid != null) {
            vm.loadModels(pid, requireActiveChatProvider = true) { models = it }
        } else {
            models = emptyList()
        }
    }

    // Muat daftar skill sekali saat layar tampil untuk command suggestions.
    LaunchedEffect(Unit) {
        vm.loadSkills()
    }

    // Muat ulang tepat saat pengguna mulai mengetik kata "/…": skill yang
    // baru dipasang (atau muat pertama yang gagal/kosong) langsung muncul
    // tanpa harus keluar-masuk tab. Key boolean jadi efek hanya jalan
    // pada transisi tidak-mengetik-slash -> mengetik-slash.
    val slashActive = SlashSkills.query(input) != null
    LaunchedEffect(slashActive) {
        if (slashActive) vm.loadSkills()
    }

    LaunchedEffect(currentId, viaOpenCode) {
        if (viaOpenCode) vm.onLocalProviderSessionShown()
    }

    Box(Modifier.fillMaxSize()) {
        Column(Modifier.fillMaxSize()) {
            ChatTopBar(
                title = if (viaOpenCode) {
                    ocSessions.firstOrNull { it.id == ocSessionId }?.title?.takeIf { it.isNotBlank() }
                        ?: "OpenCode"
                } else {
                    current?.title ?: "Arka Agent"
                },
                model = if (viaOpenCode) {
                    ocModels.firstOrNull { it.entry == current?.model }?.name
                        ?: current?.model?.substringAfterLast('/')?.takeIf { it.isNotBlank() }
                        ?: "OpenCode"
                } else {
                    current?.model
                },
                modelLabels = if (viaOpenCode) {
                    ocModels.associate { it.entry to it.name.ifBlank { it.id } }
                } else {
                    emptyMap()
                },
                // Label tombol header: provider efektif + model, supaya
                // penggantian provider diam-diam (sesi lama/provider terhapus)
                // terlihat oleh pengguna, bukan cuma modelnya.
                providerName = if (viaOpenCode) {
                    "OpenCode"
                } else {
                    activeProvider?.name?.takeIf { it.isNotBlank() }
                },
                hasSession = viaOpenCode || current != null,
                viaOpenCode = viaOpenCode,
                engineInstalled = ocStatus?.installed == true,
                onSelectLocalProvider = { vm.setLocalOpenCodeProvider() },
                arkaProviders = providers.map { it.id to it.name },
                onSelectArkaProvider = { pid -> vm.detachLocalOpenCodeSession(pid) },
                showModelMenu = showModelMenu,
                models = topBarModels,
                modelQuery = modelQuery,
                refreshingModels = refreshingModels,
                onModelQuery = { modelQuery = it },
                onRefreshModels = {
                    if (viaOpenCode) {
                        vm.refreshOpenCodeModels()
                    } else {
                        val pid = activeProvider?.id
                        if (pid == null) {
                            vm.notify(trFor(lang, "Pilih provider dulu.", "Choose a provider first.", "先にプロバイダーを選択してください。"))
                        } else {
                            refreshingModels = true
                            vm.refreshModels(
                                pid,
                                requireActiveChatProvider = true,
                                onFailure = { refreshingModels = false },
                            ) {
                                models = it
                                refreshingModels = false
                            }
                        }
                    }
                },
                onMenu = { drawer = true },
                onToggleModels = {
                    if (!showModelMenu) modelQuery = ""
                    showModelMenu = !showModelMenu
                },
                onSelectModel = { model ->
                    showModelMenu = false
                    if (viaOpenCode) {
                        vm.setOpenCodeSessionModel(model)
                    } else {
                        vm.setSessionModel(activeProvider?.id ?: current?.providerId, model)
                    }
                },
                onManualModel = { modelInput = "" },
            )

            if (!viaOpenCode && current == null) {
                EmptyChat(onStart = { newSessionPicker = true })
            } else {
                // Box dengan weight: tinggi daftar pesan dibatasi sisa ruang
                // kolom, sehingga InputBar selalu terlihat di bawah. Jangan
                // menaruh weight langsung di SelectionContainer — kalau dia
                // tidak meneruskan parent data, daftar pesan tumbuh tanpa
                // batas dan kolom input terdorong keluar layar.
                Box(
                    Modifier
                        .weight(1f)
                        .fillMaxWidth(),
                ) {
                    if (viaOpenCode) {
                        OpenCodeMessageList(
                            messages = ocMessages,
                            onCopy = onCopy,
                            modifier = Modifier.fillMaxSize(),
                            // "Berpikir…" hanya untuk turn pasangan sesi
                            // yang tampil — bukan turn sesi lain di latar.
                            busy = ocTurnHere,
                            sessionKey = "$currentId|$ocSessionId",
                            onReplyClick = { item ->
                                ocReplyingTo = item
                                ocReplyPreview = "Balas ke: " + item.text.take(100)
                            },
                        )
                    } else {
                    MessageList(
                        sessionId = currentId,
                        messages = messages,
                        streaming = streaming,
                        busy = busy,
                        agentStatus = agentStatus,
                        turnActive = turnActive == currentId,
                        activity = activity,
                        autoScroll = settings["auto_scroll"] != "false",
                        resolveFile = vm::workspaceFile,
                        onOpenFile = { path ->
                            // Lampiran diketuk → buka dialog pratinjau yang sama
                            // dengan tab File (gambar, teks, PDF, video).
                            vm.statFile(path) { result ->
                                result.onSuccess { preview = it }
                                    .onFailure { vm.notify(it.message ?: trFor(lang, "File tidak ditemukan", "File not found", "ファイルが見つかりません")) }
                            }
                        },
                        onCopy = onCopy,
                        onDownload = { path -> vm.exportFile(path) },
                        onReply = { message ->
                            replyingTo = message
                            replyPreview = "Balas ke: " + message.content.take(100)
                        },
                        onFetchReplyMessage = { replyId, callback ->
                            vm.fetchMessage(replyId) { callback(it) }
                        },
                        onJumpToReply = { replyId ->
                            vm.jumpToMessage(replyId) { found, targetId ->
                                jumpRequest = targetId
                                if (found) {
                                    vm.notify(trFor(
                                        lang,
                                        "Lompat ke pesan yang dibalas.",
                                        "Jumped to the replied message.",
                                        "返信元のメッセージに移動しました。",
                                    ))
                                } else {
                                    vm.notify(trFor(
                                        lang,
                                        "Pesan asli sudah tidak ada.",
                                        "Original message is no longer available.",
                                        "元のメッセージは見つかりません。",
                                    ))
                                }
                            }
                        },
                        jumpRequest = jumpRequest,
                        onJumpConsumed = { jumpRequest = null },
                        modifier = Modifier.fillMaxSize(),
                    )
                    }
                }
                if (viaOpenCode) {
                    ocPendingPermission?.let { perm ->
                        ClayCard(
                            Modifier
                                .fillMaxWidth()
                                .padding(horizontal = Space.md),
                        ) {
                            Text(
                                tr("Izin diminta OpenCode", "OpenCode is asking for permission", "OpenCode が権限を求めています"),
                                style = MaterialTheme.typography.labelMedium,
                                color = clay.accent,
                            )
                            Text(
                                perm.summary,
                                style = MaterialTheme.typography.labelSmall.copy(
                                    fontFamily = androidx.compose.ui.text.font.FontFamily.Monospace,
                                ),
                                color = clay.onSurface,
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(Space.sm)) {
                                TextButton(onClick = { vm.replyOpenCodePermission("reject") }) {
                                    Text(tr("Tolak", "Reject", "拒否"))
                                }
                                TextButton(onClick = { vm.replyOpenCodePermission("once") }) {
                                    Text(tr("Izinkan sekali", "Allow once", "1回だけ許可"))
                                }
                                TextButton(onClick = { vm.replyOpenCodePermission("always") }) {
                                    Text(tr("Selalu izinkan", "Always allow", "常に許可"))
                                }
                            }
                        }
                    }
                    ocPendingQuestion?.let { form ->
                        OpenCodeFormCard(
                            form = form,
                            onSubmit = { answers -> vm.answerOpenCodeQuestion(answers) },
                            submitting = ocFormSubmittingKey ==
                                "${form.sessionId}:${form.id}",
                        )
                    }
                }
                InputBar(
                    input = input,
                    // Saran skill berlaku untuk kedua engine (seperti desktop):
                    // di mode OpenCode sebelumnya daftar ini dipaksa kosong,
                    // jadi ketik "/" tidak pernah menampilkan skill terpasang.
                    skills = skills,
                    attachments = attachments,
                    // Kirim/Stop milik sesi yang TAMPIL saja: turn di sesi
                    // lain tetap jalan di latar tanpa menyamar jadi Stop
                    // di sini (paritas running() desktop per sesi aktif).
                    busy = if (viaOpenCode) {
                        ocTurnHere
                    } else {
                        busy && turnActive == currentId
                    },
                    replyPreview = if (viaOpenCode) ocReplyPreview else replyPreview,
                    onInputChange = { input = it },
                    onAttach = { attachLauncher.launch(arrayOf("*/*")) },
                    onRemoveAttachment = { ref ->
                        attachments = attachments - ref
                        // Hanya cabut lampiran BELUM terkirim yang melepas
                        // grant persistable-nya (fix round 1 / M-9).
                        // Pembersihan sesudah kirim sukses di onSend TIDAK
                        // boleh melepas: URI itu kini milik riwayat DB dan
                        // harus tetap terbaca.
                        runCatching {
                            context.contentResolver.releasePersistableUriPermission(
                                Uri.parse(ref.uri),
                                Intent.FLAG_GRANT_READ_URI_PERMISSION,
                            )
                        }
                    },
                    onSend = {
                        val text = input
                        // Composer hanya dikosongkan kalau VM menerima kirim:
                        // kirim ditolak (kosong tanpa lampiran / sesi sibuk)
                        // mempertahankan draft dan lampiran apa adanya.
                        if (viaOpenCode) {
                            if (vm.sendOpenCodeChat(text, attachments, ocReplyingTo?.text)) {
                                input = ""
                                attachments = emptyList()
                                ocReplyingTo = null
                                ocReplyPreview = null
                            }
                        } else {
                            val files = attachments
                            val replyId = replyingTo?.id
                            if (vm.send(text, files, replyId)) {
                                input = ""
                                attachments = emptyList()
                                replyingTo = null
                                replyPreview = null
                            }
                        }
                    },
                    onStop = {
                        if (viaOpenCode) vm.interruptOpenCode() else vm.stopChat()
                    },
                    onCancelReply = {
                        if (viaOpenCode) {
                            ocReplyingTo = null
                            ocReplyPreview = null
                        } else {
                            replyingTo = null
                            replyPreview = null
                        }
                    },
                )
            }
        }

        if (drawer && viaOpenCode) {
            Box(Modifier.fillMaxSize()) {
                Box(
                    Modifier
                        .fillMaxSize()
                        .background(Color.Black.copy(alpha = 0.35f))
                        .clickable(onClick = { drawer = false }),
                )
                ClayCard(
                    Modifier
                        .widthIn(max = 320.dp)
                        .fillMaxHeight()
                        .padding(Space.sm),
                    shape = RoundedCornerShape(bottomStart = 24.dp, bottomEnd = 24.dp),
                    contentPadding = Space.md,
                ) {
                    // Dua bagian: sesi Arka di perangkat ini selalu bisa
                    // dipilih dari sini — mode OpenCode tidak lagi
                    // mengunci pengguna di daftar sesi server saja.
                    // Isi digulir karena kedua daftar bisa panjang.
                    Column(
                        Modifier
                            .weight(1f)
                            .verticalScroll(rememberScrollState()),
                    ) {
                        Text(
                            tr("Sesi Arka", "Arka sessions", "Arka セッション"),
                            style = MaterialTheme.typography.titleMedium,
                        )
                        if (sessions.isEmpty()) {
                            Text(
                                tr("Belum ada sesi.", "No sessions yet.", "セッションがありません。"),
                                style = MaterialTheme.typography.bodySmall,
                                color = clay.muted,
                            )
                        }
                        sessions.forEach { s ->
                            TextButton(
                                onClick = {
                                    vm.selectSession(s.id)
                                    drawer = false
                                },
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Text(
                                    s.title.ifBlank { s.id.take(8) } +
                                        if (s.providerId == OPENCODE_LOCAL_PROVIDER_ID) " · OpenCode" else "",
                                    color = if (s.id == currentId) clay.accent else clay.onSurface,
                                    modifier = Modifier.weight(1f),
                                    maxLines = 1,
                                )
                            }
                        }
                        TextButton(onClick = {
                            newSessionPicker = true
                            drawer = false
                        }) {
                            Icon(Icons.Outlined.Add, null, tint = clay.accent)
                            Spacer(Modifier.width(Space.xs))
                            Text(tr("Sesi Arka baru", "New Arka session", "新しい Arka セッション"))
                        }
                        Spacer(Modifier.height(Space.sm))
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Text(
                                tr("Sesi OpenCode", "OpenCode sessions", "OpenCode セッション"),
                                style = MaterialTheme.typography.titleMedium,
                                modifier = Modifier.weight(1f),
                            )
                            IconButton(onClick = {
                                vm.newOpenCodeSession()
                                drawer = false
                            }) {
                                Icon(Icons.Outlined.Add, tr("Sesi baru", "New session", "新しいセッション"), tint = clay.accent)
                            }
                        }
                        if (ocSessions.isEmpty()) {
                            Text(
                                tr(
                                    "Belum ada sesi. Kirim pesan untuk membuat sesi pertama.",
                                    "No sessions yet. Send a message to create the first one.",
                                    "セッションはまだありません。メッセージを送信して作成します。",
                                ),
                                style = MaterialTheme.typography.bodySmall,
                                color = clay.muted,
                            )
                        }
                        ocSessions.forEach { sess ->
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                TextButton(
                                    onClick = {
                                        vm.selectOpenCodeSession(sess.id)
                                        drawer = false
                                    },
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Text(
                                        sess.title.ifBlank { sess.id.take(8) },
                                        color = if (sess.id == ocSessionId) clay.accent else clay.onSurface,
                                        maxLines = 1,
                                    )
                                }
                                TextButton(onClick = { ocRenameTarget = sess }) {
                                    Text(tr("Nama", "Rename", "名前"))
                                }
                                TextButton(onClick = { ocDeleteTarget = sess }) {
                                    Text(tr("Hapus", "Delete", "削除"), color = clay.danger)
                                }
                            }
                        }
                        Text(
                            tr(
                                "Hapus hanya menyembunyikan sesi dari perangkat ini.",
                                "Delete only hides the session on this device.",
                                "削除はこの端末からセッションを非表示にします。",
                            ),
                            style = MaterialTheme.typography.labelSmall,
                            color = clay.muted,
                        )
                    }
                }
            }
        } else if (drawer) {
            SessionDrawer(
                sessions = sessions,
                currentId = currentId,
                onDismiss = { drawer = false },
                onSelect = {
                    vm.selectSession(it)
                    drawer = false
                },
                onNew = {
                    newSessionPicker = true
                    drawer = false
                },
                onRename = { id, title -> vm.renameSession(id, title) },
                onDelete = { id -> vm.deleteSession(id) },
                onCompact = { id -> vm.compactSession(id) },
            )
        }

        if (newSessionPicker) {
            NewSessionWorkspaceDialog(
                sessions = sessions,
                onNewWorkspace = {
                    newSessionPicker = false
                    vm.newSession()
                },
                onShare = { workspace ->
                    newSessionPicker = false
                    vm.newSession(workspace)
                },
                onDismiss = { newSessionPicker = false },
            )
        }

        preview?.let { file ->
            FilePreviewDialog(vm = vm, file = file, onDismiss = { preview = null })
        }

        approvals.firstOrNull()?.let { request ->
            // Label pemilik seperti kartu pertanyaan: judul sesi asal dari
            // snapshot sesi (fallback ekor id di dalam dialog).
            val approvalSession = sessions.firstOrNull { it.id == request.sessionId }
            ApprovalCardDialog(
                request = request,
                onApprove = { vm.resolveApprovalChoice(request.id, 1) },
                onApproveSession = { vm.resolveApprovalChoice(request.id, 2) },
                onReject = { vm.resolveApprovalChoice(request.id, 0) },
                sessionTitle = approvalSession?.title,
                fromOtherSession = request.sessionId.isNotBlank() && request.sessionId != currentId,
            )
        }

        // Satu dialog per pertanyaan: dua sesi bisa bertanya bersamaan dan
        // masing-masing menunggu jawabannya sendiri.
        questions.forEach { request ->
            // Judul sesi asal pertanyaan. Daftar sesi bisa belum memuat sesi
            // ini (mis. baru dibuat), jadi dialog memakai id sebagai cadangan.
            val questionSession = sessions.firstOrNull { it.id == request.sessionId }
            QuestionCardDialog(
                request = request,
                onAnswer = { choice -> vm.answerQuestion(request.id, choice) },
                sessionTitle = questionSession?.title,
                fromOtherSession = request.sessionId.isNotBlank() && request.sessionId != currentId,
            )
        }

        ocRenameTarget?.let { target ->
            var renameDraft by remember(target.id) { mutableStateOf(target.title) }
            AlertDialog(
                onDismissRequest = { ocRenameTarget = null },
                title = { Text(tr("Ganti nama sesi", "Rename session", "セッション名を変更")) },
                text = {
                    OutlinedTextField(
                        value = renameDraft,
                        onValueChange = { renameDraft = it },
                        label = { Text(tr("Nama", "Name", "名前")) },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                },
                confirmButton = {
                    TextButton(onClick = {
                        vm.renameOpenCodeSession(target.id, renameDraft)
                        ocRenameTarget = null
                    }) { Text(tr("Simpan", "Save", "保存")) }
                },
                dismissButton = {
                    TextButton(onClick = { ocRenameTarget = null }) {
                        Text(tr("Batal", "Cancel", "キャンセル"))
                    }
                },
            )
        }

        ocDeleteTarget?.let { target ->
            AlertDialog(
                onDismissRequest = { ocDeleteTarget = null },
                title = { Text(tr("Hapus sesi OpenCode?", "Delete OpenCode session?", "OpenCode セッションを削除しますか？")) },
                text = {
                    Text(tr(
                        "Sesi hanya disembunyikan dari daftar di perangkat ini.",
                        "The session is only hidden from the list on this device.",
                        "セッションはこの端末の一覧から非表示になります。",
                    ))
                },
                confirmButton = {
                    TextButton(onClick = {
                        vm.hideOpenCodeSession(target.id)
                        ocDeleteTarget = null
                        drawer = false
                    }) { Text(tr("Hapus", "Delete", "削除"), color = clay.danger) }
                },
                dismissButton = {
                    TextButton(onClick = { ocDeleteTarget = null }) {
                        Text(tr("Batal", "Cancel", "キャンセル"))
                    }
                },
            )
        }

        modelInput?.let { draft ->
            var typed by remember { mutableStateOf(draft) }
            AlertDialog(
                onDismissRequest = { modelInput = null },
                title = { Text(tr("Pilih model", "Choose a model", "モデルを選択")) },
                text = {
                    OutlinedTextField(
                        value = typed,
                        onValueChange = { typed = it },
                        label = { Text(tr("Nama model", "Model name", "モデル名")) },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                },
                confirmButton = {
                    TextButton(onClick = {
                        if (typed.isNotBlank()) {
                            vm.setSessionModel(activeProvider?.id ?: current?.providerId, typed.trim())
                        }
                        modelInput = null
                    }) { Text(tr("Pakai", "Use", "使用")) }
                },
                dismissButton = {
                    TextButton(onClick = { modelInput = null }) {
                        Text(tr("Batal", "Cancel", "キャンセル"))
                    }
                },
            )
        }
    }
}

/** Item dropdown model yang digambar sekaligus; sisanya lewat pencarian. */
private const val MAX_MODEL_ROWS = 100

@Composable
private fun ChatTopBar(
    title: String,
    model: String?,
    hasSession: Boolean,
    showModelMenu: Boolean,
    models: List<String>,
    modelQuery: String,
    refreshingModels: Boolean,
    onModelQuery: (String) -> Unit,
    onRefreshModels: () -> Unit,
    onMenu: () -> Unit,
    onToggleModels: () -> Unit,
    onSelectModel: (String) -> Unit,
    onManualModel: () -> Unit,
    viaOpenCode: Boolean = false,
    engineInstalled: Boolean = false,
    onSelectLocalProvider: () -> Unit = {},
    /** Provider Arka biasa (id ke nama) untuk melepas sesi dari OpenCode lokal. */
    arkaProviders: List<Pair<String, String>> = emptyList(),
    onSelectArkaProvider: (String) -> Unit = {},
    modelLabels: Map<String, String> = emptyMap(),
    providerName: String? = null,
) {
    Row(
        Modifier
            .fillMaxWidth()
            .padding(horizontal = Space.md, vertical = Space.sm),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        IconButton(onClick = onMenu) {
            Icon(Icons.Outlined.Menu, tr("Menu sesi", "Session menu", "セッションメニュー"), tint = clay.onSurface)
        }
        Spacer(Modifier.width(Space.xs))
        Column(Modifier.weight(1f)) {
            Text(title, style = MaterialTheme.typography.titleMedium, maxLines = 1)
            if (hasSession) {
                Text(
                    model ?: tr("tanpa model", "no model", "モデルなし"),
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
            }
        }
        if (hasSession) {
            Box {
                Row(
                    Modifier
                        .widthIn(max = 220.dp)
                        .clip(RoundedCornerShape(50))
                        .background(clay.surface)
                        .clickable { onToggleModels() }
                        .padding(horizontal = 12.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        listOfNotNull(
                            providerName?.takeIf { it.isNotBlank() },
                            // Mode OpenCode: nama model pendek bisa sama
                            // dengan nama provider ("OpenCode") — tampilkan
                            // sekali saja.
                            model?.substringAfterLast('/')?.takeIf {
                                it.isNotBlank() && it != providerName
                            },
                        ).joinToString(" · ").ifBlank { tr("Model", "Model", "モデル") },
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.accent,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Spacer(Modifier.width(Space.xs))
                    Icon(
                        Icons.Outlined.KeyboardArrowDown,
                        null,
                        tint = clay.accent,
                        modifier = Modifier.size(16.dp),
                    )
                }
                DropdownMenu(expanded = showModelMenu, onDismissRequest = { onToggleModels() }) {
                    // Sengaja Column + verticalScroll, BUKAN LazyColumn:
                    // DropdownMenu sendiri sudah scrollable searah, dan
                    // LazyColumn di dalamnya rawan crash/freeze. Supaya
                    // daftar ratusan model tetap ringan, item yang digambar
                    // dibatasi; sisanya cukup lewat pencarian.
                    Column(
                        Modifier
                            .heightIn(max = 320.dp)
                            .verticalScroll(rememberScrollState()),
                    ) {
                        if (engineInstalled) {
                            DropdownMenuItem(
                                text = {
                                    Text(if (viaOpenCode) "✓ OpenCode (lokal)" else "OpenCode (lokal)")
                                },
                                onClick = {
                                    onSelectLocalProvider()
                                    onToggleModels()
                                },
                            )
                        }
                        if (viaOpenCode) {
                            // Jalan keluar dari mode OpenCode untuk sesi
                            // yang sudah ada, di paling atas supaya terlihat
                            // tanpa menggulir daftar model: pilih provider
                            // Arka biasa — provider sesi diganti dan mapping
                            // sesi OpenCode-nya dikosongkan (VM).
                            Text(
                                tr(
                                    "Pindah ke provider Arka (lepas dari OpenCode):",
                                    "Switch to an Arka provider (detach from OpenCode):",
                                    "Arka プロバイダーへ切り替え（OpenCode を外す）:",
                                ),
                                style = MaterialTheme.typography.labelSmall,
                                color = clay.muted,
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 2.dp),
                            )
                            if (arkaProviders.isEmpty()) {
                                DropdownMenuItem(
                                    text = {
                                        Text(tr(
                                            "Belum ada provider Arka — buat dulu di tab Provider.",
                                            "No Arka providers yet — create one in the Provider tab first.",
                                            "Arka プロバイダーがまだありません — プロバイダータブで作成してください。",
                                        ))
                                    },
                                    onClick = {},
                                )
                            }
                            arkaProviders.forEach { (pid, pname) ->
                                DropdownMenuItem(
                                    text = { Text(pname.ifBlank { pid }, maxLines = 1) },
                                    onClick = {
                                        onSelectArkaProvider(pid)
                                        onToggleModels()
                                    },
                                )
                            }
                            Text(
                                tr(
                                    "Model dari server OpenCode lokal.",
                                    "Models from the local OpenCode server.",
                                    "ローカル OpenCode サーバーのモデルです。",
                                ),
                                style = MaterialTheme.typography.labelSmall,
                                color = clay.muted,
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 2.dp),
                            )
                            if (models.isEmpty()) {
                                DropdownMenuItem(
                                    text = {
                                        Text(tr(
                                            "Belum ada model dari server — nyalakan server dulu.",
                                            "No models from the server yet — start the server first.",
                                            "サーバーのモデルがまだありません。先にサーバーを起動してください。",
                                        ))
                                    },
                                    onClick = {},
                                )
                            }
                            models.take(MAX_MODEL_ROWS).forEach { m ->
                                DropdownMenuItem(
                                    text = {
                                        Text(
                                            modelLabels[m] ?: m.substringAfterLast('/'),
                                            maxLines = 1,
                                        )
                                    },
                                    onClick = { onSelectModel(m) },
                                )
                            }
                        } else {
                        Row(
                            Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 8.dp, vertical = 4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            OutlinedTextField(
                                value = modelQuery,
                                onValueChange = onModelQuery,
                                placeholder = {
                                    Text(tr("Cari model…", "Search models…", "モデルを検索…"))
                                },
                                singleLine = true,
                                textStyle = MaterialTheme.typography.labelSmall,
                                modifier = Modifier.weight(1f),
                            )
                            IconButton(onClick = onRefreshModels, enabled = !refreshingModels) {
                                Icon(
                                    Icons.Outlined.Refresh,
                                    tr("Cek model dari server", "Refresh models", "モデルを再取得"),
                                    tint = clay.accent,
                                )
                            }
                        }
                        if (models.isEmpty()) {
                            DropdownMenuItem(
                                text = {
                                    Text(
                                        if (modelQuery.isBlank()) {
                                            tr("Belum ada model", "No models yet", "モデルがありません")
                                        } else {
                                            tr("Tidak ada model cocok", "No matching models", "一致するモデルがありません")
                                        },
                                    )
                                },
                                onClick = { onToggleModels() },
                            )
                        }
                        models.take(MAX_MODEL_ROWS).forEach { m ->
                            DropdownMenuItem(
                                text = { Text(m, maxLines = 1) },
                                onClick = { onSelectModel(m) },
                            )
                        }
                        if (models.size > MAX_MODEL_ROWS) {
                            DropdownMenuItem(
                                text = {
                                    Text(
                                        tr(
                                            "… ${models.size - MAX_MODEL_ROWS} model lain — ketik untuk mencari",
                                            "… ${models.size - MAX_MODEL_ROWS} more models — type to search",
                                            "… 他 ${models.size - MAX_MODEL_ROWS} 件 — 検索してください",
                                        ),
                                        style = MaterialTheme.typography.labelSmall,
                                        color = clay.muted,
                                    )
                                },
                                onClick = {},
                            )
                        }
                        DropdownMenuItem(
                            text = {
                                Text(tr(
                                    "Ketik nama model…", "Type a model name…", "モデル名を入力…",
                                ))
                            },
                            onClick = { onManualModel() },
                        )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun EmptyChat(onStart: () -> Unit) {
    Box(Modifier.fillMaxSize().padding(Space.xl), contentAlignment = Alignment.Center) {
        Column(horizontalAlignment = Alignment.CenterHorizontally) {
            ClayCard {
                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                    Text("Arka Agent", style = MaterialTheme.typography.titleLarge)
                    Spacer(Modifier.height(Space.sm))
                    Text(
                        tr(
                            "Chat dengan AI + jalankan Python, Git, dan file di workspace " +
                                "Ubuntu 24 langsung dari perangkat.",
                            "Chat with AI + run Python, Git, and files in the Ubuntu 24 " +
                                "workspace right from your device.",
                            "AIとチャットし、Ubuntu 24ワークスペースのPythonやGit、ファイルを端末から操作できます。",
                        ),
                        style = MaterialTheme.typography.bodySmall,
                        color = clay.muted,
                    )
                    Spacer(Modifier.height(Space.md))
                    ClayPill(tr("Mulai sesi baru", "Start a new session", "新しいセッションを開始"), clay.accent, onClick = onStart)
                }
            }
            Spacer(Modifier.height(Space.lg))
            TextButton(onClick = onStart) { Text(tr("Buat sesi", "New session", "新しいセッション")) }
        }
    }
}

@Composable
private fun MessageList(
    sessionId: String?,
    messages: List<Message>,
    streaming: String,
    busy: Boolean,
    agentStatus: String,
    /**
     * Turn sedang berjalan, termasuk saat token pertama belum tiba. Selama ini
     * true, bubble jawaban sudah tampil — jadi pengguna melihat "mengerjakan"
     * alih-alih layar diam.
     */
    turnActive: Boolean,
    /** Langkah tool turn ini untuk panel aktivitas yang bisa dilipat. */
    activity: List<ChatEngine.ToolStep>,
    autoScroll: Boolean,
    resolveFile: (String) -> java.io.File,
    onOpenFile: (String) -> Unit,
    onCopy: (String) -> Unit,
    onDownload: (String) -> Unit,
    onReply: (Message) -> Unit,
    onFetchReplyMessage: ((String, (Message?) -> Unit) -> Unit)?,
    /** Ketuk kutipan → lompat ke pesan aslinya. */
    onJumpToReply: (String) -> Unit = {},
    /** Target lompatan hasil ViewModel (id pesan tujuan). */
    jumpRequest: String? = null,
    /** Dipanggil setelah lompatan selesai diproses. */
    onJumpConsumed: () -> Unit = {},
    modifier: Modifier = Modifier,
) {
    // State ter-key sesi (AND-T6 / M-1): ganti sesi me-reset posisi scroll
    // alih-alih mewarisi posisi sesi sebelumnya. rememberLazyListState di
    // BOM ini hanya menerima index/offset, jadi keying lewat remember{}
    // yang menghasilkan LazyListState baru per sesi.
    val listState = remember(sessionId) { LazyListState() }
    // Indeks pesan yang sedang dibalas, dipakai untuk highlight sesaat setelah
    // kutipan diketuk. `derivedStateOf` menjaga recompose tetap ringan.
    var highlightedId by remember(sessionId) { mutableStateOf<String?>(null) }
    val highlightedIndex by remember(messages, highlightedId) {
        derivedStateOf { messages.indexOfFirst { it.id == highlightedId } }
    }

    LaunchedEffect(jumpRequest) {
        val id = jumpRequest ?: return@LaunchedEffect
        val idx = messages.indexOfFirst { it.id == id }
        if (idx < 0 || idx > messages.lastIndex) {
            onJumpConsumed()
            return@LaunchedEffect
        }
        // Clamp terhadap layout terukur saat ini (fix round 1 /
        // Minor-7d): daftar bisa menyusut sejak idx dihitung.
        val totalNow = listState.layoutInfo.totalItemsCount
        if (totalNow <= 0) {
            onJumpConsumed()
            return@LaunchedEffect
        }
        val target = OcListScroll.clampTarget(idx, totalNow)
        highlightedId = id
        listState.animateScrollToItem(target)
        kotlinx.coroutines.delay(1400)
        if (highlightedId == id) highlightedId = null
        onJumpConsumed()
    }
    val lastContent = streaming.ifEmpty { messages.lastOrNull()?.content.orEmpty() }
    // Bubble live memakan satu slot di akhir daftar. Semua perhitungan posisi
    // scroll memakai nilai ini supaya ikut turun saat panel aktivitas tumbuh.
    val liveIndex = if (turnActive || streaming.isNotEmpty()) messages.size else -1

    // SATU pendorong scroll bawah (AND-T6 / M-1+M-2): landing instan saat
    // pesan sesi ini tiba (async load — efek sesi lama membaca daftar basi
    // sesi sebelumnya), lalu follow streaming HANYA bila pengguna sudah di
    // bawah — membaca ke atas tidak lagi ditarik balik per batch token.
    // `activity.size` ikut jadi kunci: tool baru menambah tinggi bubble
    // live. Lompatan kutipan (highlightedId) tetap menekan follow sesaat.
    var landedFor by remember { mutableStateOf<String?>(null) }
    // "Terpaku di bawah" diperbarui HANYA saat POSISI gulir berubah —
    // bukan dievaluasi sesudah konten tumbuh. Sesudah token/pesan baru
    // tiba, layout baru selalu membuat predikat bawah bernilai false
    // (item terakhir terpotong / item baru di bawah fold), jadi follow
    // yang membacanya sesudah layout konten baru tidak pernah
    // men-scroll. Pertumbuhan konten tanpa perubahan posisi tidak
    // menyentuh penanda ini; gulir pengguna (termasuk saat menunggu
    // layout di efek bawah) yang mengubahnya.
    var pinnedToBottom by remember(listState) { mutableStateOf(true) }
    LaunchedEffect(listState) {
        snapshotFlow {
            listState.firstVisibleItemIndex to listState.firstVisibleItemScrollOffset
        }.collect {
            val info = listState.layoutInfo
            val lastVisible = info.visibleItemsInfo.lastOrNull()
            pinnedToBottom = OcListScroll.isAtBottom(
                totalItems = info.totalItemsCount,
                lastVisibleIndex = lastVisible?.index ?: -1,
                lastVisibleItemEnd = lastVisible?.let { it.offset + it.size } ?: 0,
                viewportEnd = info.viewportEndOffset - info.afterContentPadding,
            )
        }
    }
    LaunchedEffect(
        sessionId, messages.size, messages.lastOrNull()?.id, lastContent.length,
        activity.size, liveIndex, autoScroll, highlightedId,
    ) {
        if (highlightedId != null) {
            // Fix round 1 / Minor-7a: lompatan kutipan selama landing
            // awal menghormati targetnya — tandai sudah-landing di
            // sini supaya efek sesudah highlight bersih tidak melompat
            // ke bawah menimpanya.
            if (messages.isNotEmpty()) landedFor = sessionId
            return@LaunchedEffect
        }
        val target = if (liveIndex >= 0) liveIndex else messages.lastIndex
        if (target < 0) return@LaunchedEffect
        val landing = messages.isNotEmpty() && landedFor != sessionId
        // Landing pembukaan TIDAK digerbang autoScroll (paritas desktop:
        // membuka sesi selalu mendarat di bawah); preferensi itu hanya
        // mengatur follow streaming sesudahnya.
        if (!autoScroll && !landing) return@LaunchedEffect
        // Tunggu layout memuat item target lalu clamp ke total terukur
        // (kelas S-1); lompatan INSTAN untuk landing maupun follow.
        // Keputusan follow membaca pinnedToBottom SESUDAH tunggu layout
        // (fix round 1 / Minor-7b): gulir naik selama menunggu mengubah
        // penanda itu lewat posisi, jadi tidak ditarik balik — sedangkan
        // pertumbuhan konten sendiri tidak mengubah penanda.
        snapshotFlow { listState.layoutInfo.totalItemsCount }.first { it > target }
        val clamped = OcListScroll.clampTarget(target, listState.layoutInfo.totalItemsCount)
        if (clamped < 0) return@LaunchedEffect
        if (landing) landedFor = sessionId
        if (landing || pinnedToBottom) {
            // Int.MAX_VALUE: ujung bawah item target menempel ke ujung
            // bawah viewport (paritas daftar OpenCode). Tanpa offset
            // ini scrollToItem hanya menaruh puncak pesan terakhir di
            // atas viewport — pesan terakhir yang panjang tetap harus
            // digulir manual sampai ujungnya.
            listState.scrollToItem(clamped, Int.MAX_VALUE)
        }
    }

    // SelectionContainer: teks bisa dipilih/dicopy dengan long-press sistem,
    // selain tombol copy di tiap bubble.
    // PENTING: `modifier` (berisi weight(1f)) harus dipasang di sini, bukan di
    // LazyColumn. Kalau weight ada di LazyColumn, SelectionContainer tidak
    // ikut terukur dan kolom input terdorong keluar layar.
    SelectionContainer(modifier = modifier.fillMaxSize()) {
        LazyColumn(
            modifier = Modifier.fillMaxSize().padding(horizontal = Space.md),
            state = listState,
            contentPadding = PaddingValues(vertical = Space.sm),
            verticalArrangement = Arrangement.spacedBy(Space.sm),
        ) {
            itemsIndexed(messages, key = { _, m -> m.id }) { index, m ->
                // animateItem (LazyItemScope, Compose 1.7): pesan baru
                // fade-in dan posisi pesan lama bergeser halus saat daftar
                // berubah. Key stabil di atas yang membuat animasinya benar.
                Box(Modifier.animateItem()) {
                    MessageBubble(
                        message = m,
                        highlighted = index == highlightedIndex,
                        resolveFile = resolveFile,
                        onOpenFile = onOpenFile,
                        onCopy = onCopy,
                        onDownload = onDownload,
                        onReply = onReply,
                        onFetchReplyMessage = onFetchReplyMessage,
                        onJumpToReply = onJumpToReply,
                    )
                }
            }
            // Bubble jawaban muncul sejak turn dimulai dan tumbuh selama
            // token mengalir — bukan satu bubble utuh setelah turn selesai.
            // Di dalamnya: panel aktivitas (dilipat) di atas, teks jawaban di
            // bawah. `busy` dipakai untuk penanda "masih berjalan" saja, tidak
            // lagi menentukan apakah bubble ada.
            if (liveIndex >= 0) {
                item(key = "streaming") {
                    // Bubble live ikut animasi masuk/keluar yang sama; isinya
                    // tumbuh per token tanpa animasi layout tambahan.
                    Box(Modifier.animateItem()) {
                        MessageBubble(
                            message = Message(
                                id = "streaming",
                                sessionId = "",
                                role = "assistant",
                                content = streaming,
                            ),
                            streaming = true,
                            steps = activity,
                            stepsRunning = busy,
                            status = if (busy) agentStatus else "",
                            resolveFile = resolveFile,
                            onOpenFile = onOpenFile,
                            onCopy = onCopy,
                            onDownload = onDownload,
                            onReply = onReply,
                            onFetchReplyMessage = onFetchReplyMessage,
                            onJumpToReply = onJumpToReply,
                        )
                    }
                }
            }
            if (messages.isEmpty() && liveIndex < 0) {
                item {
                    Text(
                        if (busy) {
                            tr("Berpikir…", "Thinking…", "考えています…")
                        } else {
                            tr(
                                "Kirim pesan untuk mulai.",
                                "Send a message to start.",
                                "メッセージを送信して始めましょう。",
                            )
                        },
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.muted,
                        modifier = Modifier.fillMaxWidth().padding(vertical = Space.lg),
                    )
                }
            }
        }
    }
}

@Composable
private fun SessionDrawer(
    sessions: List<Session>,
    currentId: String?,
    onDismiss: () -> Unit,
    onSelect: (String) -> Unit,
    onNew: () -> Unit,
    onRename: (String, String) -> Unit,
    onDelete: (String) -> Unit,
    onCompact: (String) -> Unit,
) {
    Box(Modifier.fillMaxSize()) {
        // Latar tembus pandang: klik di luar panel menutup.
        Box(
            Modifier
                .fillMaxSize()
                .background(Color.Black.copy(alpha = 0.35f))
                .clickable(onClick = onDismiss),
        )
        ClayCard(
            Modifier
                .widthIn(max = 320.dp)
                .fillMaxHeight()
                .padding(Space.sm),
            shape = RoundedCornerShape(bottomStart = 24.dp, bottomEnd = 24.dp),
            contentPadding = Space.md,
        ) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(tr("Sesi", "Sessions", "セッション"), style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                IconButton(onClick = onNew) {
                    Icon(Icons.Outlined.Add, tr("Sesi baru", "New session", "新しいセッション"), tint = clay.accent)
                }
            }
            Spacer(Modifier.height(Space.sm))
            if (sessions.isEmpty()) {
                Text(tr("Belum ada sesi.", "No sessions yet.", "セッションがありません。"), style = MaterialTheme.typography.bodySmall, color = clay.muted)
            }
            LazyColumn(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(Space.xs)) {
                items(sessions, key = { it.id }) { s ->
                    SessionRow(
                        session = s,
                        active = s.id == currentId,
                        onClick = { onSelect(s.id) },
                        onRename = { newTitle -> onRename(s.id, newTitle) },
                        onDelete = { onDelete(s.id) },
                        onCompact = { onCompact(s.id) },
                    )
                }
            }
            Spacer(Modifier.height(Space.sm))
            TextButton(onClick = onNew, modifier = Modifier.fillMaxWidth()) {
                Icon(Icons.Outlined.Add, null, tint = clay.accent)
                Spacer(Modifier.width(Space.xs))
                Text(tr("Sesi baru", "New session", "新しいセッション"))
            }
        }
    }
}

@Composable
private fun SessionRow(
    session: Session,
    active: Boolean,
    onClick: () -> Unit,
    onRename: (String) -> Unit,
    onDelete: () -> Unit,
    onCompact: () -> Unit,
) {
    var menu by remember { mutableStateOf(false) }
    var renaming by remember { mutableStateOf(false) }
    var title by remember(session.title) { mutableStateOf(session.title) }

    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(if (active) clay.accentSoft else Color.Transparent)
            .clickable { onClick() }
            .padding(horizontal = Space.sm, vertical = Space.sm),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            if (renaming) {
                OutlinedTextField(
                    value = title,
                    onValueChange = { title = it },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                Row {
                    TextButton(onClick = {
                        if (title.isNotBlank()) onRename(title.trim())
                        renaming = false
                    }) { Text(tr("Simpan", "Save", "保存")) }
                    TextButton(onClick = { renaming = false }) { Text(tr("Batal", "Cancel", "キャンセル")) }
                }
            } else {
                Text(
                    session.title,
                    style = MaterialTheme.typography.bodyMedium,
                    color = if (active) clay.accent else clay.onSurface,
                    maxLines = 1,
                )
                if (session.messageCount > 0) {
                    Text(
                        "${session.messageCount} ${tr("pesan", "messages", "メッセージ")}",
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.muted,
                    )
                }
            }
        }
        Box {
            IconButton(onClick = { menu = true }) {
                Icon(Icons.Outlined.MoreVert, "Aksi", tint = clay.muted)
            }
            DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                DropdownMenuItem(
                    text = { Text(tr("Ganti nama", "Rename", "名前を変更")) },
                    leadingIcon = { Icon(Icons.Outlined.Edit, null) },
                    onClick = {
                        menu = false
                        title = session.title
                        renaming = true
                    },
                )
                DropdownMenuItem(
                    text = { Text(tr("Ringkas konteks", "Compact context", "コンテキストを要約")) },
                    leadingIcon = { Icon(Icons.Outlined.Refresh, null) },
                    onClick = {
                        menu = false
                        onCompact()
                    },
                )
                DropdownMenuItem(
                    text = { Text(tr("Hapus", "Delete", "削除")) },
                    leadingIcon = { Icon(Icons.Outlined.Delete, null, tint = clay.danger) },
                    onClick = {
                        menu = false
                        onDelete()
                    },
                )
            }
        }
    }
}
/**
 * Dropdown suggestions untuk skill commands.
 */
@Composable
private fun SkillSuggestions(
    suggestions: List<String>,
    query: String,
    onSelect: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    if (suggestions.isEmpty()) return

    Box(
        modifier = modifier
            .widthIn(min = 200.dp, max = 300.dp)
            .clip(RoundedCornerShape(12.dp))
            .shadow(8.dp, RoundedCornerShape(12.dp))
            .background(Color.White)
    ) {
        Column {
            Text(
                text = "Skill suggestions",
                fontSize = 12.sp,
                color = clay.muted,
                fontWeight = FontWeight.Medium,
                modifier = Modifier.padding(horizontal = Space.md, vertical = Space.sm)
            )
            
            Divider(color = clay.muted.copy(alpha = 0.2f))
            
            LazyColumn(Modifier.heightIn(max = 220.dp)) {
                items(suggestions) { skill ->
                    Text(
                        text = skill,
                        fontSize = 14.sp,
                        color = Color.Black,
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable { onSelect(skill) }
                            .padding(horizontal = Space.md, vertical = Space.sm)
                    )
                    
                    if (skill != suggestions.last()) {
                        Divider(
                            color = clay.muted.copy(alpha = 0.1f),
                            modifier = Modifier.padding(horizontal = Space.sm)
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun InputBar(
    input: String,
    attachments: List<AttachmentRef>,
    busy: Boolean,
    skills: List<String>,
    replyPreview: String?,
    onInputChange: (String) -> Unit,
    onAttach: () -> Unit,
    onRemoveAttachment: (AttachmentRef) -> Unit,
    onSend: () -> Unit,
    onStop: () -> Unit,
    onCancelReply: () -> Unit,
) {
    // Kata terakhir yang diawali "/" (bukan harus seluruh input diawali "/"),
    // sama seperti desktop: "tolong pakai /pdf" juga memunculkan saran.
    val showSuggestions = SlashSkills.query(input) != null && skills.isNotEmpty()
    val filteredSkills = if (showSuggestions) {
        SlashSkills.filter(skills, input)
    } else {
        emptyList()
    }

    Column(
        Modifier
            .fillMaxWidth()
            .padding(horizontal = Space.md, vertical = Space.sm),
    ) {
        // Reply preview (kutipan pesan yang dibalas)
        if (replyPreview != null) {
            Row(
                Modifier.fillMaxWidth().padding(bottom = Space.xs),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = replyPreview,
                    style = MaterialTheme.typography.bodySmall,
                    color = clay.muted,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Spacer(Modifier.width(Space.xs))
                IconButton(onClick = onCancelReply) {
                    Icon(Icons.Outlined.Close, tr("Batalkan reply", "Cancel reply", "返信をキャンセル"), tint = clay.muted)
                }
            }
        }
        if (attachments.isNotEmpty()) {
            Row(
                Modifier.fillMaxWidth().padding(bottom = Space.xs),
                horizontalArrangement = Arrangement.spacedBy(Space.xs),
            ) {
                attachments.take(3).forEach { ref ->
                    ClayPill(
                        text = ref.name,
                        color = clay.accent,
                        onClick = { onRemoveAttachment(ref) },
                    )
                }
                if (attachments.size > 3) {
                    ClayPill("+${attachments.size - 3}", clay.muted)
                }
                Spacer(Modifier.weight(1f))
                IconButton(onClick = { attachments.forEach { onRemoveAttachment(it) } }) {
                    Icon(Icons.Outlined.Close, tr("Hapus lampiran", "Remove attachment", "添付を削除"), tint = clay.muted)
                }
            }
        }
        
        // Suggestions ditempatkan SEBELUM input bar di dalam Column ini.
        // Karena MessageList di atas pakai weight(1f), saat suggestions muncul,
        // yang menyusut adalah daftar pesan — input bar tetap menempel di bawah
        // layar dan tidak "ngangkat".
        if (showSuggestions && filteredSkills.isNotEmpty()) {
            SkillSuggestions(
                suggestions = filteredSkills,
                query = input.drop(1),
                onSelect = { skill -> onInputChange(SlashSkills.apply(input, skill)) },
                modifier = Modifier.padding(bottom = Space.xs),
            )
        }

        Row(verticalAlignment = Alignment.CenterVertically) {
                ClayCard(
                    Modifier.weight(1f),
                    shape = RoundedCornerShape(20.dp),
                    elevation = 2.dp,
                    contentPadding = 0.dp,
                ) {
                    Row(
                        Modifier.padding(horizontal = Space.sm, vertical = Space.xs),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        IconButton(onClick = onAttach) {
                            Icon(Icons.Outlined.AttachFile, tr("Lampirkan", "Attach", "添付"), tint = clay.muted)
                        }
                        OutlinedTextField(
                            value = input,
                            onValueChange = onInputChange,
                            modifier = Modifier.weight(1f),
                            placeholder = { Text(tr("Kirim pesan…", "Type a message…", "メッセージを入力…"), color = clay.muted) },
                            textStyle = MaterialTheme.typography.bodyMedium,
                            maxLines = 4,
                            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
                            keyboardActions = KeyboardActions(onSend = {
                                // Jalur IME mengikuti tombol kirim: kirim
                                // hanya lampiran diterima juga dari keyboard.
                                if (!busy && ComposerSend.shouldAcceptSend(input, attachments.size)) onSend()
                            }),
                        )
                    }
                }
                Spacer(Modifier.width(Space.sm))
                Box(
                    Modifier
                        .size(46.dp)
                        .clip(RoundedCornerShape(16.dp))
                        .background(if (busy) clay.danger else clay.accent)
                        .clickable { if (busy) onStop() else onSend() },
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = if (busy) Icons.Outlined.Stop else Icons.Outlined.Send,
                        contentDescription = if (busy) tr("Hentikan", "Stop", "停止") else tr("Kirim", "Send", "送信"),
                        tint = Color.White,
                    )
                }
            }
        }
    }

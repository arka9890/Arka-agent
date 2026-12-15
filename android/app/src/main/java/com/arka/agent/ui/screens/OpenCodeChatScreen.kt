package com.arka.agent.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import kotlinx.coroutines.flow.first
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import com.arka.agent.MainViewModel
import com.arka.agent.OcFormAnswers
import com.arka.agent.OcListScroll
import com.arka.agent.core.OpenCodeChatItem
import com.arka.agent.core.OpenCodeFormUi
import com.arka.agent.ui.components.ClayCard
import com.arka.agent.ui.theme.Space
import com.arka.agent.ui.theme.clay
import com.arka.agent.ui.tr

/**
 * Panel chat lewat engine OpenCode lokal (`opencode serve`).
 *
 * Berbeda dari tab Chat Arka (loop Rust sendiri): di sini semua agent loop,
 * tool, dan permission milik server OpenCode di proot. Panel ini hanya
 * mengirim prompt, menampilkan pesan/panggilan tool dari server, dan
 * menjawab kartu izin yang muncul selagi turn berjalan.
 */
@Composable
fun OpenCodeChatScreen(vm: MainViewModel, onClose: () -> Unit) {
    val sessions by vm.ocSessions.collectAsState()
    val sessionId by vm.ocSessionId.collectAsState()
    val messages by vm.ocMessages.collectAsState()
    val busy by vm.ocBusy.collectAsState()
    val pending by vm.ocPendingPermission.collectAsState()
    val ocStatus by vm.opencodeStatus.collectAsState()
    var draft by remember { mutableStateOf("") }

    LaunchedEffect(Unit) {
        vm.refreshOpenCode()
        vm.refreshOpenCodeSessions()
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(clay.background)
            .padding(horizontal = Space.sm, vertical = Space.sm),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            OutlinedButton(onClick = onClose) { Text("←") }
            Spacer(Modifier.width(Space.xs))
            Text(
                "OpenCode",
                style = MaterialTheme.typography.titleMedium,
                color = clay.onSurface,
            )
            Spacer(Modifier.weight(1f))
            TextButton(onClick = { vm.newOpenCodeSession() }, enabled = !busy) {
                Text(tr("Sesi baru", "New session", "新しいセッション"))
            }
            TextButton(onClick = { vm.refreshOpenCodeSessions() }, enabled = !busy) {
                Text(tr("Segarkan", "Refresh", "更新"))
            }
        }

        if (ocStatus?.healthy != true) {
            Text(
                tr(
                    "Server belum sehat. Nyalakan dulu di Setelan → OpenCode (engine).",
                    "Server is not healthy yet. Start it in Settings → OpenCode (engine).",
                    "サーバーはまだ正常ではありません。設定 → OpenCode（エンジン）で起動してください。",
                ),
                style = MaterialTheme.typography.labelSmall,
                color = clay.muted,
            )
        }

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(Space.xs),
        ) {
            if (sessions.isEmpty()) {
                Text(
                    tr(
                        "Belum ada sesi. Kirim pesan pertama untuk membuat sesi.",
                        "No sessions yet. Send the first message to create one.",
                        "セッションはまだありません。最初のメッセージで作成します。",
                    ),
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
            }
            sessions.forEach { sess ->
                val active = sess.id == sessionId
                TextButton(onClick = { vm.selectOpenCodeSession(sess.id) }) {
                    Text(
                        sess.title.ifBlank { sess.id.take(8) },
                        style = MaterialTheme.typography.labelSmall,
                        color = if (active) clay.accent else clay.muted,
                    )
                }
            }
        }

        LazyColumn(
            modifier = Modifier.fillMaxWidth().weight(1f),
            verticalArrangement = Arrangement.spacedBy(Space.sm),
        ) {
            if (messages.isEmpty()) {
                item {
                    Text(
                        tr(
                            "Belum ada pesan di sesi ini.",
                            "No messages in this session yet.",
                            "このセッションにはまだメッセージがありません。",
                        ),
                        style = MaterialTheme.typography.bodySmall,
                        color = clay.muted,
                    )
                }
            }
            items(messages, key = { it.id }) { item ->
                OpenCodeBubble(item)
            }
        }

        pending?.let { perm ->
            Spacer(Modifier.height(Space.sm))
            ClayCard(Modifier.fillMaxWidth()) {
                Text(
                    tr("Izin diminta OpenCode", "OpenCode is asking for permission", "OpenCode が権限を求めています"),
                    style = MaterialTheme.typography.labelMedium,
                    color = clay.accent,
                )
                Text(
                    perm.summary,
                    style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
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

        Spacer(Modifier.height(Space.sm))
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            OutlinedTextField(
                value = draft,
                onValueChange = { draft = it },
                modifier = Modifier.weight(1f),
                placeholder = {
                    Text(tr("Pesan untuk OpenCode…", "Message OpenCode…", "OpenCode にメッセージ…"))
                },
                singleLine = false,
            )
            Spacer(Modifier.width(Space.xs))
            if (busy) {
                Button(onClick = { vm.interruptOpenCode() }) {
                    Text(tr("Stop", "Stop", "停止"))
                }
            } else {
                Button(
                    onClick = {
                        val q = draft.trim()
                        if (q.isNotEmpty()) {
                            draft = ""
                            vm.sendOpenCodeChat(q)
                        }
                    },
                    enabled = draft.isNotBlank() && ocStatus?.healthy == true,
                ) {
                    Text(tr("Kirim", "Send", "送信"))
                }
            }
        }
    }
}

/**
 * Daftar pesan OpenCode untuk disematkan di tab Chat utama Arka.
 *
 * Scroll (AND-T6 / I-11): state ter-key oleh [sessionKey] supaya ganti
 * sesi me-reset posisi; landing instan ke bawah saat pesan sesi itu tiba
 * (async load), lalu follow hanya bila pengguna sudah di bawah
 * ([OcListScroll.isAtBottom] dari layoutInfo) — daftar yang ditarik naik
 * untuk membaca tidak ditarik balik oleh poll berikutnya.
 */
@Composable
fun OpenCodeMessageList(
    messages: List<OpenCodeChatItem>,
    modifier: Modifier = Modifier,
    onReplyClick: ((OpenCodeChatItem) -> Unit)? = null,
    busy: Boolean = false,
    sessionKey: String? = null,
) {
    // rememberLazyListState di BOM ini hanya menerima index/offset;
    // keying sesi via remember{} penghasil LazyListState baru.
    val listState = remember(sessionKey) { LazyListState() }
    var landedFor by remember(sessionKey) { mutableStateOf<String?>(null) }
    // Penjaga landing untuk sessionKey null (fix round 1 / Minor-7c):
    // default API tanpa key tetap boleh landing SEKALI, bukan tidak
    // pernah (landedFor null == sessionKey null) atau setiap poll.
    var landedOnce by remember { mutableStateOf(false) }
    // Baris "Berpikir…" (AND-T6 / M-12): string sama dengan bubble inti.
    val showThinking = busy && (messages.isEmpty() || messages.lastOrNull()?.kind == "user")
    val lastItem = messages.lastOrNull()
    val atBottom by remember(listState) {
        derivedStateOf {
            val info = listState.layoutInfo
            val lastVisible = info.visibleItemsInfo.lastOrNull()
            OcListScroll.isAtBottom(
                totalItems = info.totalItemsCount,
                lastVisibleIndex = lastVisible?.index ?: -1,
                lastVisibleItemEnd = lastVisible?.let { it.offset + it.size } ?: 0,
                viewportEnd = info.viewportEndOffset - info.afterContentPadding,
            )
        }
    }
    LaunchedEffect(sessionKey, messages.size, lastItem?.id, lastItem?.text?.length, showThinking) {
        if (messages.isEmpty()) return@LaunchedEffect
        val target0 = if (showThinking) messages.size else messages.lastIndex
        // Tunggu layout memuat item target, lalu clamp ke total terukur
        // (kelas S-1: indeks di luar rentang tidak pernah di-scroll).
        snapshotFlow { listState.layoutInfo.totalItemsCount }.first { it > target0 }
        val target = OcListScroll.clampTarget(target0, listState.layoutInfo.totalItemsCount)
        if (target < 0) return@LaunchedEffect
        val landing = if (sessionKey == null) !landedOnce else landedFor != sessionKey
        if (landing) {
            landedFor = sessionKey
            landedOnce = true
        }
        if (landing || atBottom) {
            listState.scrollToItem(target, Int.MAX_VALUE)
        }
    }
    LazyColumn(
        modifier = modifier,
        state = listState,
        contentPadding = PaddingValues(Space.md),
        verticalArrangement = Arrangement.spacedBy(Space.sm),
    ) {
        if (messages.isEmpty() && !showThinking) {
            item {
                Text(
                    tr(
                        "Kirim pesan untuk memulai sesi OpenCode.",
                        "Send a message to start an OpenCode session.",
                        "OpenCode セッションを開始するにはメッセージを送信してください。",
                    ),
                    style = MaterialTheme.typography.bodySmall,
                    color = clay.muted,
                )
            }
        }
        items(messages, key = { it.id }) { item ->
            OpenCodeBubble(
                item,
                onReply = if (onReplyClick != null) ({ onReplyClick(item) }) else null,
            )
        }
        if (showThinking) {
            item(key = "oc-thinking") {
                Text(
                    tr("Berpikir…", "Thinking…", "考えています…"),
                    style = MaterialTheme.typography.labelSmall,
                    color = clay.muted,
                )
            }
        }
    }
}

/** Kartu form pertanyaan (question tool v2) yang menunggu jawaban. */
@Composable
fun OpenCodeFormCard(
    form: OpenCodeFormUi,
    onSubmit: (Map<String, List<String>>) -> Unit,
    submitting: Boolean = false,
) {
    var texts by remember(form.id) { mutableStateOf<Map<String, String>>(emptyMap()) }
    var selections by remember(form.id) { mutableStateOf<Map<String, List<String>>>(emptyMap()) }
    ClayCard(Modifier.fillMaxWidth()) {
        Text(
            tr("Pertanyaan OpenCode", "OpenCode question", "OpenCode の質問"),
            style = MaterialTheme.typography.labelMedium,
            color = clay.accent,
        )
        Column(
            Modifier
                .fillMaxWidth()
                .heightIn(max = 300.dp)
                .verticalScroll(rememberScrollState()),
        ) {
            form.fields.forEach { field ->
                Spacer(Modifier.height(Space.xs))
                Text(field.title, style = MaterialTheme.typography.bodyMedium)
                if (field.description.isNotBlank() && field.description != field.title) {
                    Text(
                        field.description,
                        style = MaterialTheme.typography.labelSmall,
                        color = clay.muted,
                    )
                }
                if (field.options.isNotEmpty()) {
                    field.options.forEach { opt ->
                        val selected = selections[field.key]?.contains(opt.label) == true
                        TextButton(onClick = {
                            val cur = selections[field.key].orEmpty()
                            val next = if (field.type == "multiselect") {
                                if (selected) cur - opt.label else cur + opt.label
                            } else {
                                listOf(opt.label)
                            }
                            selections = selections + (field.key to next)
                        }) {
                            Text((if (selected) "✓ " else "") + opt.label)
                        }
                    }
                } else {
                    OutlinedTextField(
                        value = texts[field.key].orEmpty(),
                        onValueChange = { texts = texts + (field.key to it) },
                        label = { Text(field.title) },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
            }
        }
        Spacer(Modifier.height(Space.xs))
        val answers = selections + texts.mapValues { listOf(it.value) }
        Row(horizontalArrangement = Arrangement.spacedBy(Space.sm)) {
            // Jawab mati selagi field wajib belum terjawab (AND-T6 / M-5);
            // Lewati mengirim {} lewat jalur reply yang sama (kartu hanya
            // bersih bila server menerima, sisi VM).
            Button(
                onClick = { onSubmit(answers) },
                enabled = !submitting &&
                    !OcFormAnswers.hasMissingRequired(form.fields, answers),
            ) {
                Text(tr("Jawab", "Answer", "回答"))
            }
            OutlinedButton(
                onClick = { onSubmit(emptyMap()) },
                enabled = !submitting,
            ) {
                Text(tr("Lewati", "Skip", "スキップ"))
            }
        }
    }
}

@Composable
fun OpenCodeBubble(item: OpenCodeChatItem, onReply: (() -> Unit)? = null) {
    val isUser = item.kind == "user"
    Box(
        modifier = Modifier.fillMaxWidth(),
        contentAlignment = if (isUser) Alignment.CenterEnd else Alignment.CenterStart,
    ) {
        ClayCard(
            modifier = Modifier.fillMaxWidth(0.88f),
            color = if (isUser) clay.userBubble else clay.surface,
        ) {
            if (item.text.isNotBlank()) {
                Text(
                    item.text,
                    style = MaterialTheme.typography.bodyMedium,
                    color = if (isUser) androidx.compose.ui.graphics.Color.White else clay.onSurface,
                )
            }
            item.tools.forEach { tool ->
                if (item.text.isNotBlank()) Spacer(Modifier.height(Space.xs))
                Text(
                    tool,
                    style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                    color = if (isUser) androidx.compose.ui.graphics.Color.White else clay.muted,
                )
            }
            if (onReply != null) {
                TextButton(onClick = onReply) {
                    Text(
                        "↩ " + tr("Balas", "Reply", "返信"),
                        style = MaterialTheme.typography.labelSmall,
                        color = if (isUser) androidx.compose.ui.graphics.Color.White else clay.muted,
                    )
                }
            }
        }
    }
}

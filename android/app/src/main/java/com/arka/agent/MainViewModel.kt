package com.arka.agent

import android.app.Application
import android.content.Intent
import android.net.Uri
import android.util.Base64
import android.os.Build
import android.util.Log
import android.webkit.MimeTypeMap
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.arka.agent.core.ApprovalRequest
import com.arka.agent.core.ArkaRepo
import com.arka.agent.core.AttachmentCaps
import com.arka.agent.core.AttachmentRef
import com.arka.agent.core.DesktopSession
import com.arka.agent.core.DesktopStatus
import com.arka.agent.core.DistroStatus
import com.arka.agent.core.FileInfo
import com.arka.agent.core.Message
import com.arka.agent.core.OpenCodeChatItem
import com.arka.agent.core.OpenCodeEngineStatus
import com.arka.agent.core.OpenCodeFormFieldUi
import com.arka.agent.core.OpenCodeFormOptionUi
import com.arka.agent.core.OpenCodeFormUi
import com.arka.agent.core.OpenCodeIntegrationUi
import com.arka.agent.core.OpenCodeLatestStatus
import com.arka.agent.core.OpenCodeModelUi
import com.arka.agent.core.OpenCodeOAuthAttemptUi
import com.arka.agent.core.OpenCodePermissionUi
import com.arka.agent.core.OpenCodeSessionUi
import com.arka.agent.core.OPENCODE_LOCAL_PROVIDER_ID
import com.arka.agent.core.Provider
import com.arka.agent.core.ProviderStats
import com.arka.agent.core.QuestionRequest
import com.arka.agent.core.Session
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.launchIn

import java.util.concurrent.atomic.AtomicBoolean


/**
 * State seluruh aplikasi.
 *
 * Satu ViewModel dipakai bersama lima tab karena datanya saling terkait
 * (mis. file yang dibuat dari Terminal langsung muncul di tab File, dan sesi
 * chat menentukan provider mana yang dipakai). Pemecahan per tab akan membuat
 * sinkronisasi antar-tab jauh lebih rumit daripada manfaatnya.
 */
class MainViewModel(app: Application) : AndroidViewModel(app) {

    companion object {
        /**
         * Owner buffer terminal untuk perintah yang tidak terikat sesi.
         *
         * Dipakai sebelum sesi pertama dibuat, dan oleh pekerjaan global
         * seperti instalasi Ubuntu yang berjalan di luar percakapan.
         */
        const val LOCAL_OWNER = "local"

        /** Setting penanda kapan auto-install terakhir dicoba. */
        private const val AUTO_INSTALL_KEY = "rootfs_auto_attempt"

        /** Jeda minimum sebelum auto-install boleh mencoba lagi (6 jam). */
        private const val AUTO_INSTALL_RETRY_MS = 6 * 60 * 60 * 1000L
    }

    private val repo = ArkaRepo(app)

    /** Konteks Application untuk memulai dialog sistem dari luar Activity. */
    private val appContext: Application = app

    // ------------------------------------------------------------- state

    private val _settings = MutableStateFlow<Map<String, String>>(emptyMap())
    val settings: StateFlow<Map<String, String>> = _settings.asStateFlow()

    private val _sessions = MutableStateFlow<List<Session>>(emptyList())
    val sessions: StateFlow<List<Session>> = _sessions.asStateFlow()

    private val _currentSessionId = MutableStateFlow<String?>(null)
    val currentSessionId: StateFlow<String?> = _currentSessionId.asStateFlow()

    private val _messages = MutableStateFlow<List<Message>>(emptyList())
    val messages: StateFlow<List<Message>> = _messages.asStateFlow()

    /** Teks jawaban yang sedang dialirkan (belum tersimpan). */
    private val _streamingText = MutableStateFlow("")
    val streamingText: StateFlow<String> = _streamingText.asStateFlow()

    private val _busy = MutableStateFlow(false)
    val busy: StateFlow<Boolean> = _busy.asStateFlow()

    /** Status agent saat menunggu/berjalan, ditampilkan di bubble chat. */
    private val _agentStatus = MutableStateFlow("")
    val agentStatus: StateFlow<String> = _agentStatus.asStateFlow()

    /** Langkah tool sesi aktif untuk panel aktivitas yang bisa dilipat. */
    private val _activity = MutableStateFlow<List<ChatEngine.ToolStep>>(emptyList())
    val activity: StateFlow<List<ChatEngine.ToolStep>> = _activity.asStateFlow()

    /**
     * Sesi yang sedang menampilkan bubble jawaban walau token pertama belum
     * tiba.
     *
     * `streamingText` sengaja tetap kosong sampai ada teks sungguhan (dipakai
     * untuk kursor & markdown). Bubble "sedang mengerjakan" butuh penanda
     * sendiri, kalau tidak layar tampak diam selama model berpikir atau
     * menjalankan tool yang lama.
     */
    private val _turnActive = MutableStateFlow<String?>(null)
    val turnActive: StateFlow<String?> = _turnActive.asStateFlow()

    private val _providers = MutableStateFlow<List<Provider>>(emptyList())
    val providers: StateFlow<List<Provider>> = _providers.asStateFlow()

    private val _providerStats = MutableStateFlow<List<ProviderStats>>(emptyList())
    val providerStats: StateFlow<List<ProviderStats>> = _providerStats.asStateFlow()

    private val _skills = MutableStateFlow<List<String>>(emptyList())
    val skills: StateFlow<List<String>> = _skills.asStateFlow()

    private val _files = MutableStateFlow<List<FileInfo>>(emptyList())
    val files: StateFlow<List<FileInfo>> = _files.asStateFlow()

    private val _currentDir = MutableStateFlow("")
    val currentDir: StateFlow<String> = _currentDir.asStateFlow()

    /**
     * Akar workspace sesi yang sedang dibuka (path host absolut).
     *
     * Kosong = sesi lama tanpa workspace sendiri, atau belum ada sesi; native
     * menafsirkan string kosong sebagai workspace global. Semua operasi berkas
     * dan terminal memakai nilai ini supaya tab File, preview, ekspor, dan
     * terminal menunjuk folder yang sama dengan tempat model bekerja.
     */
    private fun currentWorkspace(): String {
        val id = _currentSessionId.value ?: return ""
        return _sessions.value.firstOrNull { it.id == id }?.workspace.orEmpty()
    }

    private val _terminalHistory = MutableStateFlow<List<String>>(emptyList())
    val terminalHistory: StateFlow<List<String>> = _terminalHistory.asStateFlow()

    /**
     * Owner buffer terminal yang sedang ditampilkan.
     *
     * Terminal kini per sesi: output sesi A tidak muncul saat membuka sesi B.
     * Saat belum ada sesi (mis. sebelum sesi pertama dibuat) perintah manual
     * tetap punya tempat sendiri lewat [LOCAL_OWNER], jadi tab Terminal tidak
     * pernah kosong tanpa alasan.
     */
    private val _terminalOwner = MutableStateFlow(LOCAL_OWNER)
    val terminalOwner: StateFlow<String> = _terminalOwner.asStateFlow()

    /** Baris milik owner yang sedang ditampilkan. */
    val terminalLines: StateFlow<List<String>> = combine(
        _terminalOwner, TerminalStore.lines,
    ) { owner, all -> all[owner].orEmpty() }.stateIn(
        viewModelScope, SharingStarted.Eagerly, emptyList(),
    )

    val terminalRunning: StateFlow<Boolean> = combine(
        _terminalOwner, TerminalStore.running,
    ) { owner, running -> owner in running }.stateIn(
        viewModelScope, SharingStarted.Eagerly, false,
    )

    /**
     * Nomor urut setiap kali isi buffer owner ini berubah (pemicu auto-scroll).
     *
     * `lines.size` tidak bisa dipakai: setelah cap [TerminalStore.MAX_LINES]
     * tercapai, ukurannya selalu sama walaupun isinya bergeser.
     */
    val terminalRevision: StateFlow<Long> = combine(
        _terminalOwner, TerminalStore.revision,
    ) { owner, all -> all[owner] ?: 0L }.stateIn(
        viewModelScope, SharingStarted.Eagerly, 0L,
    )

    /** Sesi lain sedang memakai eksekutor; UI bisa menjelaskan antreannya. */
    val terminalQueuedBehind: StateFlow<String?> = combine(
        _terminalOwner, TerminalStore.execOwner,
    ) { owner, exec -> exec?.takeIf { it != owner } }.stateIn(
        viewModelScope, SharingStarted.Eagerly, null,
    )

    private val _distro = MutableStateFlow(DistroStatus())
    val distro: StateFlow<DistroStatus> = _distro.asStateFlow()

    /** Status paket desktop (Xvnc + XFCE) di dalam Ubuntu. */
    private val _desktopStatus = MutableStateFlow(DesktopStatus())
    val desktopStatus: StateFlow<DesktopStatus> = _desktopStatus.asStateFlow()

    /** Sesi VNC yang sedang aktif; null kalau belum dinyalakan. */
    private val _desktopSession = MutableStateFlow<DesktopSession?>(null)
    val desktopSession: StateFlow<DesktopSession?> = _desktopSession.asStateFlow()

    private val _desktopBusy = MutableStateFlow(false)
    private val desktopAtomic = java.util.concurrent.atomic.AtomicBoolean(false)
    val desktopBusy: StateFlow<Boolean> = _desktopBusy.asStateFlow()

    /** Log apt saat memasang desktop grafis. */
    private val _desktopInstallLog = MutableStateFlow("")
    val desktopInstallLog: StateFlow<String> = _desktopInstallLog.asStateFlow()

    /** Frame desktop terakhir untuk viewer VNC. */
    private val _desktopFrame = MutableStateFlow<VncFrame?>(null)
    val desktopFrame: StateFlow<VncFrame?> = _desktopFrame.asStateFlow()

    private val _desktopState = MutableStateFlow("")
    val desktopState: StateFlow<String> = _desktopState.asStateFlow()

    /** Jumlah PointerEvent yang benar-benar dikirim ke VNC (diagnostik UI). */
    private val _desktopPointerCount = MutableStateFlow(0)
    val desktopPointerCount: StateFlow<Int> = _desktopPointerCount.asStateFlow()

    private val _gpuProbe = MutableStateFlow("")
    val gpuProbe: StateFlow<String> = _gpuProbe.asStateFlow()

    private val _gpuStatus = MutableStateFlow("")
    val gpuStatus: StateFlow<String> = _gpuStatus.asStateFlow()

    // --------------------------------------------------------- OpenCode engine

    private val _opencodeStatus = MutableStateFlow<OpenCodeEngineStatus?>(null)
    val opencodeStatus: StateFlow<OpenCodeEngineStatus?> = _opencodeStatus.asStateFlow()

    private val _ocLatest = MutableStateFlow<OpenCodeLatestStatus?>(null)
    val ocLatest: StateFlow<OpenCodeLatestStatus?> = _ocLatest.asStateFlow()

    private val _opencodeProgress = MutableStateFlow<Pair<Int, String>?>(null)
    val opencodeProgress: StateFlow<Pair<Int, String>?> = _opencodeProgress.asStateFlow()

    private val _opencodeBusy = MutableStateFlow(false)
    val opencodeBusy: StateFlow<Boolean> = _opencodeBusy.asStateFlow()

    /** Sesi OpenCode yang dipakai kartu tes di Setelan (dibuat sekali per proses). */
    private var opencodeSessionId: String? = null

    // Panel chat engine OpenCode (terpisah dari chat Arka biasa di atas).
    private val _ocSessions = MutableStateFlow<List<OpenCodeSessionUi>>(emptyList())
    val ocSessions: StateFlow<List<OpenCodeSessionUi>> = _ocSessions.asStateFlow()

    private val _ocSessionId = MutableStateFlow<String?>(null)
    val ocSessionId: StateFlow<String?> = _ocSessionId.asStateFlow()

    private val _ocMessages = MutableStateFlow<List<OpenCodeChatItem>>(emptyList())
    val ocMessages: StateFlow<List<OpenCodeChatItem>> = _ocMessages.asStateFlow()

    private val _ocBusy = MutableStateFlow(false)
    val ocBusy: StateFlow<Boolean> = _ocBusy.asStateFlow()

    private val _ocPendingPermission = MutableStateFlow<OpenCodePermissionUi?>(null)
    val ocPendingPermission: StateFlow<OpenCodePermissionUi?> = _ocPendingPermission.asStateFlow()

    private val _ocPendingQuestion = MutableStateFlow<OpenCodeFormUi?>(null)
    val ocPendingQuestion: StateFlow<OpenCodeFormUi?> = _ocPendingQuestion.asStateFlow()

    /** Override judul sesi OpenCode (lokal perangkat, bukan dari server). */
    private val _ocTitles = MutableStateFlow<Map<String, String>>(emptyMap())

    /** Sesi OpenCode yang disembunyikan dari daftar di perangkat ini. */
    private val _ocHiddenIds = MutableStateFlow<Set<String>>(emptySet())

    /** Token interrupt satu turn OpenCode, diinterupsi per sesi pemilik. */
    private class OcTurnToken {
        @Volatile var interrupted = false
    }

    /**
     * Turn-turn OpenCode yang sedang in-flight (kebenaran internal,
     * terpisah dari [_ocBusy] yang digerbang sesi), dikunci per pasangan
     * (sesi Arka, sesi OpenCode tujuan) — lihat [OcTurnScope]. StateFlow
     * supaya UI yang menampilkan sesi lain recompose saat turn di latar
     * mulai/selesai: tombol Kirim/Stop mengikuti sesi yang TAMPIL, bukan
     * sesi mana pun yang sedang jalan. Turn sesi lain tidak saling
     * memblokir: yang diserialkan hanya kirim ke pasangan yang sama dan
     * restart server beda-workspace (registry Rust per id + predikat
     * defer di ensure). Entri sendiri dihapus TERAKHIR di finally turn —
     * sesudah `opencodeTurnEnd` — supaya Begin kirim berikutnya di
     * pasangan yang sama tidak pernah menyusul End turn sebelumnya.
     */
    private val _ocTurnsInFlight = MutableStateFlow<Set<String>>(emptySet())
    val ocTurnsInFlight: StateFlow<Set<String>> = _ocTurnsInFlight.asStateFlow()

    /** Token interrupt per kunci turn yang sedang in-flight. */
    private val ocTurnTokens = mutableMapOf<String, OcTurnToken>()

    /** Kunci turn; sesi OpenCode null = turn baru yang belum ter-resolve server. */
    private fun ocTurnKey(arkaId: String?, ocSessionId: String?): String =
        OcTurnScope.key(arkaId, ocSessionId)

    /** Daftarkan turn in-flight dan cerminkan [_ocBusy] = ada turn jalan. */
    private fun addOcTurn(key: String) {
        _ocTurnsInFlight.value = _ocTurnsInFlight.value + key
        _ocBusy.value = true
    }

    /** Hapus turn in-flight; [_ocBusy] disinkronkan ulang tanpa syarat sesi. */
    private fun removeOcTurn(key: String) {
        ocTurnTokens.remove(key)
        _ocTurnsInFlight.value = _ocTurnsInFlight.value - key
        _ocBusy.value = _ocTurnsInFlight.value.isNotEmpty()
    }

    /** Pindahkan kunci turn (sesi OpenCode baru ter-resolve) beserta tokennya. */
    private fun rekeyOcTurn(oldKey: String, newKey: String) {
        if (oldKey == newKey) return
        val token = ocTurnTokens.remove(oldKey)
        _ocTurnsInFlight.value = (_ocTurnsInFlight.value - oldKey) + newKey
        if (token != null) ocTurnTokens[newKey] = token
        _ocBusy.value = _ocTurnsInFlight.value.isNotEmpty()
    }

    /**
     * Cermin optimistis mapping OC yang tulis DB-nya belum terkonfirmasi
     * snapshot settings berikutnya. Dipakai [mergePendingOcMappingMirrors]
     * supaya muat ulang settings tidak menghapus cermin kunci lain yang
     * snapshot-nya diambil sebelum tulis DB kunci itu mendarat. Semua
     * akses di thread utama (aksi UI + viewModelScope).
     */
    private val pendingOcMappingMirrors = mutableMapOf<String, String>()

    /**
     * Kartu izin/form OpenCode yang sudah berhasil dijawab ("sid:id"),
     * supaya fetch poll yang tertinggal (server belum konsisten) tidak
     * menghidupkan lagi kartu yang sudah dijawab (AND-T6 / M-4). Entri
     * dipangkas poll saat fetch sukses mengembalikan null/id lain untuk
     * sesi itu. Akses hanya thread utama (aksi UI + viewModelScope).
     */
    private val answeredOcPerms = mutableSetOf<String>()
    private val answeredOcForms = mutableSetOf<String>()

    /**
     * Kunci ("sid:id") reply izin/form OC yang sedang POST (AND-T6 fix
     * round 1 / Minor-5): ketukan ganda Jawab/Lewati atau tombol izin
     * tidak boleh mem-POST reply kedua untuk kartu yang sama. Akses
     * hanya thread utama (aksi UI + viewModelScope Main).
     */
    private val ocPermReplyInFlight = mutableSetOf<String>()
    private val ocFormReplyInFlight = mutableSetOf<String>()

    /** Kunci form OC yang reply-nya sedang berjalan; null = tidak ada. */
    private val _ocFormSubmittingKey = MutableStateFlow<String?>(null)
    val ocFormSubmittingKey: StateFlow<String?> = _ocFormSubmittingKey.asStateFlow()

    /**
     * Workspace terakhir yang diluncurkan ke `opencodeStart` oleh VM ini;
     * fallback [OcWorkspaceDefer] bila status server tidak mengisi field
     * workspace. Di-set sesudah start sukses di jalur ensure/start.
     */
    @Volatile
    private var lastLaunchedOcWorkspace: String? = null

    /** Workspace host sesi Arka [arkaId]; kosong = global/tak dikenal. */
    private fun workspaceOf(arkaId: String?): String =
        _sessions.value.firstOrNull { it.id == arkaId }?.workspace.orEmpty()

    /** Hasil [ensureOpenCodeServerForWorkspace] (AND-T6 / I-10). */
    private enum class OcEnsureResult { READY, DEFERRED, SKIPPED, START_FAILED }

    // OpenCode lokal bukan mode terpisah lagi: ia satu provider
    // (OPENCODE_LOCAL_PROVIDER_ID) yang dipilih per sesi lewat dropdown
    // model yang sama seperti provider lain. Sesi yang provider_id-nya itu
    // dikirim lewat engine; sesi lain lewat loop Arka. Tidak ada flag global.

    private val _ocModels = MutableStateFlow<List<OpenCodeModelUi>>(emptyList())
    val ocModels: StateFlow<List<OpenCodeModelUi>> = _ocModels.asStateFlow()

    private val _ocIntegrations = MutableStateFlow<List<OpenCodeIntegrationUi>>(emptyList())
    val ocIntegrations: StateFlow<List<OpenCodeIntegrationUi>> = _ocIntegrations.asStateFlow()

    private val _ocOAuthAttempt = MutableStateFlow<OpenCodeOAuthAttemptUi?>(null)
    val ocOAuthAttempt: StateFlow<OpenCodeOAuthAttemptUi?> = _ocOAuthAttempt.asStateFlow()

    private val _ocOAuthStatus = MutableStateFlow("")
    val ocOAuthStatus: StateFlow<String> = _ocOAuthStatus.asStateFlow()

    /** Sesi Arka yang sedang dibuka adalah sesi provider lokal OpenCode. */
    fun isLocalOpenCodeSession(): Boolean =
        _sessions.value.firstOrNull { it.id == _currentSessionId.value }?.providerId ==
            OPENCODE_LOCAL_PROVIDER_ID

    /**
     * Dipanggil UI saat sesi provider lokal dibuka: muat sesi OpenCode
     * yang terpetakan dan segarkan daftar model dari server — hanya
     * bila server sudah sehat di workspace sesi ini. Membuka/menampilkan
     * sesi tidak menyalakan server kecuali [startServer] (pemilihan
     * provider lokal yang disengaja); jalur kirim yang menyalakan.
     */
    fun onLocalProviderSessionShown(startServer: Boolean = false) {
        // Turn lama yang selesai saat sesi lain tampil meninggalkan
        // _ocBusy=true (finally-nya digerbang sesi); pulihkan di sini.
        if (_ocTurnsInFlight.value.isEmpty()) _ocBusy.value = false
        val arkaId = _currentSessionId.value
        // Workspace sesi yang sedang ditampilkan, ditangkap sinkron:
        // muat pesan menunggu pemeriksaan server di workspace sesi ini
        // (fix round 1 / Important-1) supaya 404 dari server yang
        // masih di workspace sesi lain tidak menghapus mapping sah.
        val desiredWs = currentWorkspace()
        var sidToLoad: String? = null
        if (arkaId != null) {
            // Turunkan ulang dari mapping persisten SETIAP sesi lokal
            // ditampilkan (C-1): _ocSessionId global tidak boleh mewarisi
            // percakapan OpenCode sesi Arka sebelumnya. Mapping kosong =
            // sesi ini belum punya percakapan OpenCode sendiri (null).
            val derived = OcSessionRouting.resolveShownOcSessionId(
                mapped = _settings.value["oc_session_for_$arkaId"],
            )
            if (derived != _ocSessionId.value) {
                _ocSessionId.value = derived
                _ocMessages.value = emptyList()
                _ocPendingPermission.value = null
                _ocPendingQuestion.value = null
                sidToLoad = derived
            } else if (derived != null && _ocMessages.value.isEmpty()) {
                // Fix round 2 / Minor-A: slot sama tapi pesan kosong —
                // sesi ini pernah dibuka saat DEFERRED/restart (muat
                // 404-nya ditekan, daftar sudah dikosongkan derivasi
                // saat itu). Jalankan siklus ensure+load yang sama
                // supaya sekarang termuat dari server yang benar.
                // Sekali per tunjukkan sesi: launch di bawah berjalan
                // satu kali, tidak ada loop di dalam satu show; sesi
                // yang memang kosong hanya termuat ulang sekali per
                // show (kelas biaya yang sama dengan muat slot-null).
                sidToLoad = derived
            }
            // derived == current && pesan tidak kosong: dipertahankan
            // apa adanya, tanpa muat ulang (semantik lama).
        }
        val loadSid = sidToLoad
        viewModelScope.launch {
            // Tampil pasif (mis. kembali ke tab Chat) TIDAK menyalakan
            // server: muat riwayat + segarkan daftar hanya bila server
            // sudah sehat di workspace sesi ini. Start hanya dari jalur
            // kirim, tombol mulai eksplisit, dan pemilihan provider
            // lokal yang disengaja ([startServer]).
            val res = ensureOpenCodeServerForWorkspace(
                desiredWs,
                excludeOwnerArkaId = null,
                startIfNeeded = startServer,
            )
            if (res != OcEnsureResult.READY) return@launch
            if (loadSid != null &&
                _currentSessionId.value == arkaId &&
                _ocSessionId.value == loadSid
            ) {
                loadOpenCodeMessages(
                    allowNotFoundClear = true,
                )
            }
            refreshOpenCodeSessions(selectFirst = false)
            refreshOpenCodeModels()
        }
    }

    /** Pilih OpenCode lokal sebagai provider sesi saat ini. */
    fun setLocalOpenCodeProvider() {
        val cur = _sessions.value.firstOrNull { it.id == _currentSessionId.value }
        setSessionModel(
            OPENCODE_LOCAL_PROVIDER_ID,
            cur?.model?.takeIf { it.contains('/') } ?: "",
        )
        // Pemilihan eksplisit lewat dropdown adalah niat menyalakan:
        // server boleh start + riwayat/daftar model dimuat sekarang.
        onLocalProviderSessionShown(startServer = true)
    }

    /**
     * Lepaskan sesi aktif dari OpenCode lokal ke provider Arka
     * [providerId] (dipilih eksplisit dari dropdown model): provider
     * sesi diganti ke provider biasa dan mapping
     * `oc_session_for_<id>` dikosongkan, supaya sesi chat ini tidak
     * lagi punya sesi OpenCode terikat. Slot OpenCode yang tampil
     * dibersihkan bila sesi ini yang sedang dibuka; riwayat Arka sesi
     * ini dimuat ulang. Percakapan OpenCode di server tidak dihapus —
     * memilih OpenCode lokal lagi kelak membuat sesi server baru.
     * Turn OpenCode sesi ini yang sedang berjalan harus dihentikan
     * dulu (Stop), supaya poll-nya tidak menulis di tengah pelepasan.
     */
    fun detachLocalOpenCodeSession(providerId: String) {
        val id = _currentSessionId.value ?: return
        if (OcTurnScope.hasTurnForArka(_ocTurnsInFlight.value, id)) {
            notify("Hentikan turn OpenCode sesi ini dulu (tombol Stop), lalu pindah provider.")
            return
        }
        viewModelScope.launch {
            runCatching {
                val provider = _providers.value.firstOrNull { it.id == providerId }
                repo.setSessionModel(id, providerId, provider?.model.orEmpty())
                persistOcSessionMapping(id, "")
                if (_currentSessionId.value == id) {
                    _ocSessionId.value = null
                    _ocMessages.value = emptyList()
                    _ocPendingPermission.value = null
                    _ocPendingQuestion.value = null
                    // Riwayat Arka sesi ini yang akan tampil sesudah
                    // provider beralih (gerbang sesi yang sama seperti
                    // muat di selectSession).
                    val msgs = repo.messages(id)
                    if (OcSessionRouting.shouldApplyOcWrite(id, _currentSessionId.value)) {
                        _messages.value = msgs
                    }
                }
                refreshSessions()
            }.onFailure { notify(it.message ?: "Gagal melepas sesi dari OpenCode lokal") }
        }
    }

    /** Segarkan daftar model dari server OpenCode (`GET /api/model`). */
    fun refreshOpenCodeModels() = viewModelScope.launch {
        // Gagal: daftar lama dipertahankan, kegagalan diberitahukan
        // (AND-T6 / M-6) — sebelumnya runCatching telan tanpa handler.
        runCatching {
            val raw = repo.opencodeHttp("GET", "/api/model", "", 30)
            val arr = dataArrayOf(raw)
                ?: throw IllegalStateException("Respons model OpenCode tidak valid")
            val out = mutableListOf<OpenCodeModelUi>()
            for (i in 0 until arr.length()) {
                val o = arr.optJSONObject(i) ?: continue
                val mid = o.optString("id")
                val pid = o.optString("providerID")
                if (mid.isBlank() || pid.isBlank()) continue
                // Lewati provider kustom hasil sinkronisasi kita sendiri
                // (id "arka-<uuid>"): namanya daftar mentah yang mengotori
                // picker. Model Console/builtin tetap muncul dari server.
                if (pid.startsWith("arka-")) continue
                out.add(
                    OpenCodeModelUi(
                        id = mid,
                        providerID = pid,
                        name = o.optString("name").ifBlank { mid },
                    ),
                )
            }
            _ocModels.value = out
                .distinctBy { it.entry }
                .sortedWith(
                    compareBy({ it.providerID.lowercase() }, { it.name.lowercase() })
                )
        }.onFailure { notify(it.message ?: "Gagal memuat model OpenCode") }
    }

    /** Ganti model sesi OpenCode yang sedang aktif (server-side switch). */
    fun setOpenCodeSessionModel(entry: String) {
        // Sesi asal + nilai sebelumnya ditangkap di pintu masuk supaya
        // jalur gagal tidak pernah membaca/mengubah sesi lain yang
        // kebetulan tampil saat POST selesai (fix round 1 / Minor-8).
        val arkaId = _currentSessionId.value
        // Nilai sebelumnya ditangkap sebelum set optimistis supaya POST
        // yang gagal bisa mengembalikan model lokal (AND-T6 / M-6).
        val prevEntry = _sessions.value
            .firstOrNull { it.id == arkaId }?.model.orEmpty()
        val sid = _ocSessionId.value
        val parts = entry.split("/", limit = 2)
        if (sid == null || parts.size != 2) {
            // Tanpa sesi server tujuan: hanya preferensi lokal sesi ini
            // yang berubah (perilaku lama), tidak ada POST.
            setSessionModel(OPENCODE_LOCAL_PROVIDER_ID, entry)
            return
        }
        viewModelScope.launch {
            // Set lokal -> POST -> revert berurutan dalam SATU launch
            // (fix round 1 / Minor-8): refreshSessions sesudah tulis DB
            // membuat pembacaan model lokal di handler gagal tidak basi.
            if (arkaId != null) {
                runCatching {
                    repo.setSessionModel(arkaId, OPENCODE_LOCAL_PROVIDER_ID, entry)
                    refreshSessions()
                }.onFailure { notify(it.message ?: "Gagal mengganti model") }
            } else {
                setSessionModel(OPENCODE_LOCAL_PROVIDER_ID, entry)
            }
            runCatching {
                val body = org.json.JSONObject()
                    .put(
                        "model",
                        org.json.JSONObject()
                            .put("id", parts[1])
                            .put("providerID", parts[0]),
                    )
                    .toString()
                repo.opencodeHttp("POST", "/api/session/${ArkaRepo.encodePathSegment(sid.orEmpty())}/model", body, 30)
            }.onFailure { e ->
                notify(e.message ?: "Gagal menerapkan model OpenCode")
                // Kembalikan hanya bila sesi asal masih tampil DAN model
                // lokalnya masih entri gagal ini (belum diganti lagi).
                if (arkaId != null && _currentSessionId.value == arkaId) {
                    val cur = _sessions.value
                        .firstOrNull { it.id == arkaId }?.model.orEmpty()
                    if (cur == entry) {
                        setSessionModel(OPENCODE_LOCAL_PROVIDER_ID, prevEntry)
                    }
                }
            }
        }
    }

    /** Klien VNC dimiliki ViewModel supaya tidak putus saat tab berganti. */
    private var vncClient: VncClient? = null

    private val _installProgress = MutableStateFlow<Pair<Int, String>?>(null)
    val installProgress: StateFlow<Pair<Int, String>?> = _installProgress.asStateFlow()

    private val _diagnostic = MutableStateFlow<String?>(null)

    /** Hasil "Tes distro" terakhir (ditampilkan di tab Setelan). */
    val diagnostic: StateFlow<String?> = _diagnostic.asStateFlow()

    /**
     * Kartu persetujuan aksi skill yang sedang menunggu pengguna, urut
     * kedatangan dan bertag sesi asal (cermin [_questions]).
     *
     * Dulu hanya satu slot: persetujuan dari sesi kedua menimpa sesi pertama
     * (thread-nya tetap terblokir tak terlihat), dan `finally` satu turn
     * menghapus kartu sesi lain. Sekarang tiap entri ditandai
     * [ApprovalRequest.sessionId] dari closure `onApproval`, dan pembersihan
     * hanya membuang entri milik sesi yang selesai.
     */
    private val _approvals = MutableStateFlow<List<ApprovalRequest>>(emptyList())
    val approvals: StateFlow<List<ApprovalRequest>> = _approvals.asStateFlow()

    /**
     * Kartu pertanyaan pilihan ganda yang menunggu jawaban, urut kedatangan.
     *
     * Dulu hanya satu slot: pertanyaan dari sesi kedua menimpa pertanyaan sesi
     * pertama, dan `finally` satu sesi menghapus kartu sesi lain. Karena
     * `ask_user` memblok thread sesinya sampai dijawab, kartu yang hilang
     * berarti sesi itu menunggu sia-sia sampai batas waktu 5 menit.
     */
    private val _questions = MutableStateFlow<List<QuestionRequest>>(emptyList())
    val questions: StateFlow<List<QuestionRequest>> = _questions.asStateFlow()

    private val _notice = MutableStateFlow<String?>(null)

    /** Pesan sekali-tampil (snackbar): error atau konfirmasi aksi. */
    val notice: StateFlow<String?> = _notice.asStateFlow()

    // Job dan buffer stream dipindahkan ke ChatEngine (scope Application).
    // Kalau tetap di sini, `viewModelScope.cancel()` saat Activity dihancurkan
    // mematikan chat dan native tidak pernah diberitahu. Lihat ChatEngine.

    /** Cegah auto-install dipicu dua kali dalam satu proses. */
    private var autoInstallStarted = false

    /** Dialog pengecualian baterai hanya ditampilkan sekali per proses. */
    private val batteryPromptShown = java.util.concurrent.atomic.AtomicBoolean(false)

    init {
        viewModelScope.launch {
            // Dimuat berurutan (bukan lewat refreshXxx yang melempar coroutine
            // baru) supaya state di bawah sudah terisi saat dipakai.
            // Kegagalan muat awal dicatat dan ditampilkan lewat initError
            // (jalur yang sama dengan kegagalan nativeInit di ArkaApp):
            // daftar kosong karena belum ada data harus bisa dibedakan dari
            // daftar kosong karena gagal memuat. Nilai awal flow tetap
            // kosong/tidak berubah saat muat gagal.
            val loadFailures = mutableListOf<String>()
            runCatching { repo.settings() }.onSuccess { _settings.value = it }
                .onFailure { loadFailures += "setelan: ${it.message ?: "gagal dimuat"}" }
            runCatching { repo.providers() }.onSuccess { _providers.value = it }
                .onFailure { loadFailures += "provider: ${it.message ?: "gagal dimuat"}" }
            runCatching { repo.providerStats() }.onSuccess { _providerStats.value = it }
                .onFailure { loadFailures += "statistik provider: ${it.message ?: "gagal dimuat"}" }
            runCatching { repo.sessions() }.onSuccess { _sessions.value = it }
                .onFailure { loadFailures += "sesi: ${it.message ?: "gagal dimuat"}" }
            runCatching { repo.distroStatus() }.onSuccess { _distro.value = it }
                .onFailure { loadFailures += "distro: ${it.message ?: "gagal dimuat"}" }
            runCatching { repo.desktopStatus() }.onSuccess { _desktopStatus.value = it }
                .onFailure { loadFailures += "desktop: ${it.message ?: "gagal dimuat"}" }
            runCatching { repo.files(currentWorkspace(), "") }.onSuccess { _files.value = it }
                .onFailure { loadFailures += "file: ${it.message ?: "gagal dimuat"}" }
            runCatching { repo.terminalHistory() }.onSuccess { _terminalHistory.value = it }
                .onFailure { loadFailures += "riwayat terminal: ${it.message ?: "gagal dimuat"}" }
            val startupError = listOfNotNull(
                ArkaApp.initError,
                loadFailures.takeIf { it.isNotEmpty() }
                    ?.joinToString("; ")?.let { "Gagal memuat data awal ($it)" },
            ).joinToString("; ")
            if (startupError.isNotBlank()) {
                ArkaApp.initError = startupError
                notify(startupError)
            }
            // Pilih sesi terbaru supaya pengguna langsung bisa mengetik.
            _sessions.value.firstOrNull()?.let { selectSession(it.id) }
            autoInstallIfNeeded()
        }
    
        // Konsumsi ChatEngine.finished untuk menampilkan notifikasi
        viewModelScope.launch {
            ChatEngine.finished.collect { sessionId ->
                // Cek apakah notifikasi diaktifkan
                if (settings.value["notifications"] == "false") return@collect
                
                // Cek apakah sesi tersembunyi (pengguna tidak di tab Chat)
                if (!ChatEngine.isHidden(sessionId)) return@collect
                
                // Dapatkan sesi dan pesan terakhir
                val session = sessions.value.find { it.id == sessionId }
                if (session == null) return@collect
                
                // Dapatkan pesan assistant terakhir untuk sesi ini
                val messages = runCatching { repo.messages(sessionId) }.getOrNull() ?: return@collect
                val lastAssistantMsg = messages.lastOrNull { it.role == "assistant" }
                if (lastAssistantMsg == null) return@collect
                
                // Tampilkan notifikasi
                Notifications.newMessage(
                    context = appContext,
                    sessionId = sessionId,
                    title = session.title.takeIf { it.isNotEmpty() } ?: "Pesan baru",
                    body = lastAssistantMsg.content.takeIf { it.isNotEmpty() } ?: "AI telah membalas"
                )
            }
        }

    }

    /**
     * PRD 4.2: rootfs Ubuntu diunduh otomatis saat aplikasi pertama kali
     * dibuka. Dipanggil setelah status distro diketahui.
     *
     * Percobaan otomatis dibatasi (maksimal sekali per [AUTO_INSTALL_RETRY_MS])
     * supaya perangkat offline tidak mencoba mengunduh 30 MB setiap aplikasi
     * dibuka; tombol "Pasang sekarang" tetap bisa dipakai kapan saja.
     */
    private fun autoInstallIfNeeded() {
        val status = _distro.value
        if (status.installed || autoInstallStarted) return
        if (!status.prootAvailable) {
            // Tanpa binary proot rootfs tidak bisa dijalankan sama sekali.
            return
        }
        val last = _settings.value[AUTO_INSTALL_KEY]?.toLongOrNull() ?: 0L
        if (System.currentTimeMillis() - last < AUTO_INSTALL_RETRY_MS) return

        autoInstallStarted = true
        updateSetting(AUTO_INSTALL_KEY, System.currentTimeMillis().toString())
        notify("Mengunduh Ubuntu 24 (±30 MB). Progres ada di tab Terminal.")
        installUbuntu()
    }

    fun notify(message: String) {
        _notice.value = message
    }

    fun clearNotice() {
        _notice.value = null
    }

    /** Jawab kartu persetujuan skill (Izinkan / Tolak). */
    fun resolveApproval(id: String, approved: Boolean) = viewModelScope.launch {
        // Kartu baru ditutup setelah jawaban benar-benar terkirim: kalau
        // dipanggil gagal, pengguna masih bisa mencoba lagi alih-alih
        // menunggu native timeout 5 menit tanpa kartu.
        runCatching { repo.resolveApproval(id, approved) }
            .onSuccess { _approvals.update { list -> list.filterNot { it.id == id } } }
            .onFailure { notify(it.message ?: "Gagal menjawab persetujuan") }
    }

    /**
     * Jawab kartu persetujuan dengan tingkat izin:
     * 0 tolak, 1 izinkan sekali, 2 izinkan untuk sesi ini.
     */
    fun resolveApprovalChoice(id: String, choice: Int) = viewModelScope.launch {
        runCatching { repo.resolveApprovalChoice(id, choice) }
            .onSuccess { _approvals.update { list -> list.filterNot { it.id == id } } }
            .onFailure { notify(it.message ?: "Gagal menjawab persetujuan") }
    }

    /** Jawab kartu pertanyaan pilihan ganda. Kartu lain tetap menunggu. */
    fun answerQuestion(id: String, choice: Int) = viewModelScope.launch {
        runCatching { repo.answerQuestion(id, choice) }
            .onSuccess { _questions.update { list -> list.filterNot { it.id == id } } }
            .onFailure { notify(it.message ?: "Gagal menjawab pertanyaan") }
    }

    // ------------------------------------------------------------- sesi

    fun refreshSessions() = viewModelScope.launch { reloadSessions() }

    /** Versi suspend: daftar sesi sudah terisi saat baris berikutnya berjalan. */
    private suspend fun reloadSessions() {
        // Gagal muat: nilai lama dipertahankan (hanya notifikasi). Mengosongkan
        // daftar karena satu gangguan sesaat membuat UI tampak belum ada sesi
        // dan kirim berikutnya jatuh ke provider default + workspace global.
        runCatching { repo.sessions() }
            .onSuccess { _sessions.value = it }
            .onFailure { notify(it.message ?: "Gagal memuat sesi") }
    }

    fun selectSession(id: String) {
        // Jangan batalkan chat sesi lama saat pindah sesi: streaming di sesi
        // lama boleh lanjut di latar belakang dan jawabannya tetap disimpan
        // ke sesinya sendiri. Yang kita lakukan hanya "lepas" dari tampilan
        // streaming sesi lama supaya UI sesi baru bersih.
        _currentSessionId.value = id
        // Kosongkan riwayat di layar SEKARANG (paritas jalur OpenCode):
        // pesan sesi lama yang masih tampil sesudah pindah sesi membuat
        // efek landing daftar chat mengonsumsi penanda "sudah mendarat"
        // untuk id baru pada daftar basi; riwayat baru yang tiba sesudah
        // muat async lalu tidak lagi dianggap landing dan pengguna
        // berhenti di atas, harus menggulir sendiri. Muat di bawah
        // mengisi ulang daftar ini begitu tiba.
        _messages.value = emptyList()
        // Terminal mengikuti sesi yang dibuka: output sesi lain tidak ikut
        // tampil, dan perintah yang diketik di sini masuk ke buffer sesi ini.
        _terminalOwner.value = id
        // Sesi ini masih menerima jawaban di latar belakang? Tampilkan lagi
        // streaming-nya dan kunci tombol kirim jadi tombol berhenti.
        val running = ChatEngine.isRunning(id)
        _busy.value = running
        _streamingText.value = if (running) ChatEngine.buffered(id) else ""
        _activity.value = ChatEngine.activityOf(id)
        _turnActive.value = if (running) id else null
        viewModelScope.launch {
            // Tangkap id sesi asal muat; hasil yang tiba setelah pengguna
            // pindah sesi dibuang supaya riwayat sesi lama tidak menimpa
            // tampilan sesi yang baru dibuka (gerbang yang sama dengan muat
            // OpenCode: captured == current saat selesai).
            val capturedId = id
            runCatching { repo.messages(capturedId) }
                .onSuccess { msgs ->
                    if (OcSessionRouting.shouldApplyOcWrite(capturedId, _currentSessionId.value)) {
                        _messages.value = msgs
                    }
                }
                .onFailure { e ->
                    if (OcSessionRouting.shouldApplyOcWrite(capturedId, _currentSessionId.value)) {
                        notify(e.message ?: "Gagal memuat pesan")
                        _messages.value = emptyList()
                    }
                }
        }
        // Tab File mengikuti workspace sesi ini. Folder yang sedang dibuka
        // dikembalikan ke akar: subfolder sesi lama belum tentu ada di sesi
        // baru, dan pesan "Bukan folder" saat berpindah sesi membingungkan.
        _currentDir.value = ""
        val capturedWorkspace = currentWorkspace()
        viewModelScope.launch {
            runCatching { repo.files(capturedWorkspace, "") }
                .onSuccess { files ->
                    if (OcSessionRouting.shouldApplyOcWrite(id, _currentSessionId.value)) {
                        _files.value = files
                    }
                }
                .onFailure { e ->
                    if (OcSessionRouting.shouldApplyOcWrite(id, _currentSessionId.value)) {
                        notify(e.message ?: "Gagal membaca folder")
                    }
                }
        }
    }

    /**
     * Buat sesi baru.
     *
     * [workspace] kosong = buat folder workspace baru untuk sesi ini. Isi
     * dengan path folder sesi lain = pakai bersama (mis. melanjutkan proyek
     * yang sama di sesi berbeda).
     */
    fun newSession(workspace: String = "") = viewModelScope.launch {
        val provider = _providers.value.firstOrNull { it.isDefault } ?: _providers.value.firstOrNull()
        // Sesi baru SELALU mulai dari provider default, bukan mewarisi
        // provider sesi yang sedang dibuka: warisan OpenCode lokal
        // membuat chat baru diam-diam terkunci ke engine lokal (dan
        // servernya menyala saat tab Chat dibuka) padahal pengguna
        // tidak memilihnya untuk sesi baru. Provider lokal tetap bisa
        // dipilih eksplisit lewat dropdown model di header.
        runCatching {
            val ws = workspace.ifBlank { repo.newSessionWorkspace() }
            val s = repo.createSession(
                "Sesi baru",
                provider?.id,
                provider?.model,
                ws,
            )
            // Tunggu daftar sesi terisi dulu supaya UI tidak sempat menampilkan
            // layar "belum ada sesi" setelah menekan tombol buat sesi.
            reloadSessions()
            selectSession(s.id)
        }.onFailure { notify(it.message ?: "Gagal membuat sesi") }
    }

    fun renameSession(id: String, title: String) = viewModelScope.launch {
        runCatching {
            repo.renameSession(id, title)
            refreshSessions()
        }.onFailure { notify(it.message ?: "Gagal mengganti nama sesi") }
    }

    fun deleteSession(id: String) = viewModelScope.launch {
        runCatching {
            // Hentikan turn sesi ini lebih dulu (kalau sedang berjalan):
            // tanpa ini job Kotlin + loop native tetap hidup melawan sesi
            // dan workspace yang sudah dihapus. Cancel best-effort — sisi
            // core juga membatalkan waiter sesi ini saat delete (AND-T3b),
            // jadi gagal cancel tidak boleh menggagalkan penghapusan.
            val runningTurn = ChatEngine.isRunning(id) ||
                (_currentSessionId.value == id && _turnActive.value == id)
            if (runningTurn) {
                runCatching { repo.cancelChat(id) }
                ChatEngine.cancelJob(id)
            }
            // Turn OpenCode milik sesi ini juga dihentikan (jalur Stop yang
            // sama): token sesi ini diperiksa loop poll-nya antar-fetch.
            if (OcTurnScope.hasTurnForArka(_ocTurnsInFlight.value, id)) {
                interruptOcTurn(id)
            }
            // Buang state per sesi (buffer/langkah/activity) dan kartu
            // persetujuan/pertanyaan milik sesi ini sebelum barisnya dihapus.
            ChatEngine.clearSession(id)
            _approvals.update { list ->
                list.filterNot { OcSessionRouting.rootSessionId(it.sessionId) == id }
            }
            _questions.update { list ->
                list.filterNot { OcSessionRouting.rootSessionId(it.sessionId) == id }
            }
            repo.deleteSession(id)
            // Buffer terminal sesi ini tidak ada gunanya lagi; menahannya
            // hanya memakan memori dan membuat "salin semua" menyalin
            // percakapan yang sudah dihapus.
            TerminalStore.drop(id)
            reloadSessions()
            if (_currentSessionId.value == id) {
                _currentSessionId.value = null
                _terminalOwner.value = LOCAL_OWNER
                _messages.value = emptyList()
                // Turn sesi terhapus sudah dibatalkan di atas; reset UI
                // streaming supaya tidak tertinggal sibuk kalau tidak ada
                // sesi pengganti (selectSession di bawah menimpanya lagi
                // dari ChatEngine untuk sesi pengganti).
                _busy.value = false
                _streamingText.value = ""
                _turnActive.value = null
                _agentStatus.value = ""
                _activity.value = emptyList()
                _sessions.value.firstOrNull()?.let { selectSession(it.id) }
            }
        }.onFailure { notify(it.message ?: "Gagal menghapus sesi") }
    }

    /**
     * Ringkas riwayat sesi sekarang (menu sesi). Pesan asli tidak dihapus;
     * ringkasan hanya dipakai saat mengirim konteks ke model.
     */
    fun compactSession(id: String) = viewModelScope.launch {
        if (ChatEngine.isRunning(id)) {
            notify("Hentikan chat dulu sebelum meringkas konteks.")
            return@launch
        }
        notify("Meringkas konteks…")
        runCatching { repo.compactSession(id) }
            .onSuccess {
                notify("Konteks diringkas. Pesan lama tetap tersimpan di riwayat.")
            }
            .onFailure { notify(it.message ?: "Gagal meringkas konteks") }
    }

    // -------------------------------------------------------------- chat

    /**
     * Kirim pesan user lalu alirkan jawaban AI.
     *
     * [attachments] adalah lampiran dari file manager perangkat (SAF). File
     * TIDAK disalin ke workspace: hanya URI `content://` yang disimpan, dan
     * isinya dibaca langsung dari penyedia dokumen saat dibutuhkan.
     *
     * [replyTo] (opsional) adalah id pesan yang dibalas: pesan disimpan dengan
     * `reply_to` di DB, dan sisi native mengubahnya menjadi kutipan di teks
     * sebelum dikirim ke model.
     */
    /**
     * @return `true` kalau kirim diterima (turn dimulai); `false` kalau
     * ditolak (kosong tanpa lampiran, belum ada sesi, atau sesi sibuk).
     * UI hanya boleh mengosongkan composer saat `true` supaya draft tidak
     * hilang pada kirim yang ditolak.
     */
    fun send(text: String, attachments: List<AttachmentRef> = emptyList(), replyTo: String? = null): Boolean {
        val body = text.trim()
        // Kirim hanya lampiran (teks kosong) diterima: pesan tersimpan dengan
        // content kosong + JSON lampiran, dan konteks file teks disuntikkan ke
        // salinan riwayat di bawah persis seperti jalur teks+lampiran.
        if (!ComposerSend.shouldAcceptSend(body, attachments.size)) {
            notify("Tulis pesan atau lampirkan file dulu.")
            return false
        }
        val sessionId = _currentSessionId.value ?: run {
            notify("Buat sesi baru dulu.")
            return false
        }
        // Sesi lain tidak terganggu; kirim ke sesi yang masih sibuk ditolak
        // dengan pesan yang jelas (dulu dibuang diam-diam → terasa freeze).
        if (ChatEngine.isRunning(sessionId)) {
            notify("Chat masih berjalan. Tekan Stop atau tunggu selesai.")
            return false
        }

        _busy.value = true
        _agentStatus.value = "Menyiapkan jawaban…"
        _streamingText.value = ""
        // Bubble jawaban muncul SEKARANG, bukan setelah turn selesai. Isi
        // awalnya kosong; UI menampilkan indikator "mengerjakan" sampai token
        // pertama tiba.
        _turnActive.value = sessionId
        _activity.value = emptyList()
        ChatEngine.clearBuffer(sessionId)

        // Job dipilik oleh ChatEngine (scope Application), bukan viewModelScope:
        // kalau Activity dibuat ulang saat model masih menjawab, chat tidak
        // ikut terbatalkan. Foreground service menyalakan CPU + jaringan.
        val background = settings.value["background_run"] != "false"
        if (background && Build.VERSION.SDK_INT >= Build.VERSION_CODES.M &&
            !BatteryOptimization.isIgnoring(appContext) && batteryPromptShown.compareAndSet(false, true)
        ) {
            // Dialog sistem sekali jalan. Kalau pengguna menolak, masih bisa
            // mengaktifkannya kapan saja di Setelan → Agent.
            runCatching {
                appContext.startActivity(
                    BatteryOptimization.requestIntent(appContext)
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                )
            }
        }
        var job: Job? = null
        // LAZY: badan tidak berjalan sebelum begin() mendaftarkan job ini
        // dan start() dipanggil di bawah — tidak ada jendela job selesai
        // sebelum terdaftar. Scope tetap ChatEngine.scope (bukan
        // viewModelScope) supaya chat tidak ikut mati saat Activity dibuat
        // ulang; identitas finally tetap lewat currentCoroutineContext.
        job = ChatEngine.scope.launch(start = CoroutineStart.LAZY) {
            // Job sendiri, ditangkap di dalam launch supaya finally bisa
            // membedakan turn ini dari turn pengganti sesi yang sama.
            val myJob = currentCoroutineContext()[Job]
            try {
                val attachmentJson = attachments.joinToString(",", "[", "]") { it.toJson() }
                val userMsg = if (replyTo != null) {
                    repo.addMessageReply(sessionId, "user", body, attachmentJson, replyTo)
                } else {
                    repo.addMessage(sessionId, "user", body, attachmentJson)
                }
                // Jangan tampilkan pesan dari sesi latar belakang di chat
                // sesi lain. Saat sesinya dibuka, riwayat dibaca ulang dari DB.
                if (_currentSessionId.value == sessionId) {
                    _messages.value = _messages.value + userMsg
                }
                repo.autotitle(sessionId, body)
                refreshSessions()

                val session = _sessions.value.firstOrNull { it.id == sessionId }
                val provider = session?.providerId?.let { pid -> _providers.value.find { it.id == pid } }
                    ?: _providers.value.firstOrNull { it.isDefault }
                    ?: _providers.value.firstOrNull()

                // Konteks file: sertakan isi file teks yang dilampirkan supaya
                // model benar-benar "melihat" file tanpa tool tambahan.
                val fileContext = attachments.mapNotNull { att ->
                    if (att.kind != "text") return@mapNotNull null
                    runCatching {
                        // Lampiran berupa URI SAF, jadi workspace tidak dipakai
                        // di sini — tetapi parameternya tetap dikirim supaya
                        // satu bentuk API dipakai di seluruh aplikasi.
                        val content = repo.readText(currentWorkspace(), att.uri).take(20_000)
                        "Isi file `${att.name}`:\n```\n$content\n```"
                    }.getOrNull()
                }.joinToString("\n\n")

                // Riwayat dibaca langsung dari database, bukan dari _messages:
                // state UI bisa masih berisi pesan sesi lain kalau pengguna
                // baru pindah sesi lalu langsung mengirim. Kalau itu terjadi,
                // model menerima percakapan yang salah dan terlihat seperti
                // "kehilangan konteks".
                val history = repo.messages(sessionId).map { m ->
                    if (m.role == "user" && m.id == userMsg.id && fileContext.isNotEmpty()) {
                        m.copy(content = "${m.content}\n\n$fileContext")
                    } else {
                        m
                    }
                }

                val result = repo.chat(
                    sessionId = sessionId,
                    providerId = provider?.id,
                    model = session?.model ?: provider?.model,
                    history = history,
                    // Workspace sesi ini (kosong = sesi lama → global).
                    workspace = session?.workspace.orEmpty(),
                    onDelta = { delta ->
                        // Simpan ke buffer global dulu supaya UI baru yang
                        // dibuat ulang tetap bisa menampilkan jawaban yang
                        // sedang berjalan.
                        ChatEngine.onDelta(sessionId, delta)
                        // Tampilkan hanya jika sesi ini masih yang terbuka;
                        // kalau pengguna pindah sesi, jawaban tetap disimpan
                        // ke sesinya tanpa mengganggu tampilan sesi aktif.
                        if (_currentSessionId.value == sessionId) {
                            _streamingText.value = ChatEngine.buffered(sessionId)
                        }
                    },
                    onToolStart = { label -> ChatEngine.onToolStart(sessionId, label) },
                    onTool = { command, output ->
                        // Langkah yang sama berubah dari "berjalan" menjadi
                        // selesai di panel aktivitas chat (bukan baris baru).
                        ChatEngine.onToolDone(sessionId, command, output)
                        if (_currentSessionId.value == sessionId) {
                            _activity.value = ChatEngine.activityOf(sessionId)
                        }
                        // Perintah agent masuk ke buffer SESI INI, bukan
                        // buffer bersama: membuka sesi lain tidak lagi
                        // menampilkan perintah yang tidak dijalankan di sana.
                        // Leading newline memisahkan dari output sebelumnya
                        // yang mungkin belum berakhir dengan newline. Event
                        // tool yang tiba setelah sesi dihapus (dan buffer
                        // terminalnya di-drop) tidak boleh menghidupkannya
                        // kembali.
                        if (!ChatEngine.isCleared(sessionId)) {
                            TerminalStore.append(sessionId, "\n\$ $command\n$output\n")
                        }
                        // Refresh daftar file tanpa mengubah folder yang sedang
                        // dibuka pengguna (dulu sesi latar bisa memindahkan
                        // tab File ke direktori lain).
                        ChatEngine.scope.launch {
                            runCatching {
                                _files.value = repo.files(currentWorkspace(), _currentDir.value)
                            }
                        }
                    },
                    onOutput = { chunk ->
                        // Output live tool yang sedang berjalan, ditampilkan
                        // di panel aktivitas (dengan throttle di ChatEngine).
                        ChatEngine.onOutput(sessionId, chunk)
                        if (_currentSessionId.value == sessionId) {
                            _activity.value = ChatEngine.activityOf(sessionId)
                        }
                    },
                    onApproval = { request ->
                        // Callback datang dari thread native; StateFlow aman
                        // ditulis dari thread mana pun. Tandai sesi asal dari
                        // closure (payload core tidak membawa sesi) dan
                        // tambahkan — bukan menimpa — supaya persetujuan sesi
                        // lain tidak hilang (cermin kartu pertanyaan).
                        val tagged = request.copy(sessionId = sessionId)
                        _approvals.update { list -> list.filterNot { it.id == tagged.id } + tagged }
                    },
                    onQuestion = { request ->
                        // Tandai sesi asalnya: pengguna bisa menjalankan dua
                        // sesi sekaligus, dan kartu pertanyaan harus jelas
                        // milik sesi mana. Tambahkan (bukan timpa) supaya
                        // pertanyaan sesi lain tidak hilang.
                        val tagged = request.copy(sessionId = sessionId)
                        _questions.update { list -> list.filterNot { it.id == tagged.id } + tagged }
                    },
                    onProgress = { _, label -> _agentStatus.value = label },
                )

                result.onFailure { notify(it.message ?: "Gagal menghubungi AI") }
                if (_currentSessionId.value == sessionId) {
                    _streamingText.value = ""
                    _messages.value = repo.messages(sessionId)
                }
                refreshSessions()
            } catch (e: Exception) {
                // Pembatalan (stopChat) bukan error: jangan tampilkan notif.
                if (e is kotlinx.coroutines.CancellationException) throw e
                notify(e.message ?: "Terjadi kesalahan")
            } finally {
                // Hanya reset UI kalau job ini masih job aktif sesi ini.
                // Setelah Stop lalu kirim ulang, job lama sudah dicabut dari
                // registry (dan job baru terdaftar): finally lama yang masih
                // unwinding tidak boleh mematikan busy/streaming turn baru.
                // Dicek SEBELUM finish() karena finish mencabut job ini.
                // Reset milik aksi Stop sendiri tetap dilakukan stopChat.
                val mine = myJob != null && ChatEngine.isCurrentJob(sessionId, myJob)
                try {
                    ChatEngine.finish(sessionId, job)
                } catch (e: Exception) {
                    // Log error but ensure UI state is reset
                    Log.e("MainViewModel", "Error in ChatEngine.finish", e)
                }
                if (mine) {
                    // Chat selesai: hanya kartu milik sesi ini yang tidak
                    // relevan lagi — kartu sesi lain masih ditunggu
                    // thread-nya. Kecocokan memakai akar sesi supaya tag
                    // sub-agent (`induk:subN`) ikut terbuang bersama induknya.
                    _approvals.update { list ->
                        list.filterNot { OcSessionRouting.rootSessionId(it.sessionId) == sessionId }
                    }
                    _questions.update { list ->
                        list.filterNot { OcSessionRouting.rootSessionId(it.sessionId) == sessionId }
                    }
                    _agentStatus.value = ""
                    if (_currentSessionId.value == sessionId) {
                        _busy.value = false
                        _streamingText.value = ""
                        _turnActive.value = null
                        // Langkah terakhir sudah selesai; panel tetap tersedia
                        // sampai turn berikutnya dimulai.
                        _activity.value = ChatEngine.activityOf(sessionId)
                    }
                }
            }
        }
        ChatEngine.begin(sessionId, job!!, background)
        job!!.start()
        // publish() di dalam begin berjalan sebelum start (job LAZY state
        // New terfilter dari _running); publikasikan ulang sesudah start
        // supaya sesi ini langsung tercatat berjalan.
        ChatEngine.publishRunning()
        return true
    }

    /**
     * Cari pesan untuk lompatan dari kutipan reply.
     *
     * Mengembalikan id pesan aslinya kalau masih ada di sesi ini. Kalau sudah
     * dihapus, dipakai pesan pengganti terdekat sebelum turn itu supaya
     * konteksnya tetap terbaca; `true` hanya kalau lompatannya tepat.
     */
    fun jumpToMessage(replyId: String, onResult: (Boolean, String?) -> Unit) {
        viewModelScope.launch {
            val list = _messages.value.ifEmpty { runCatching { repo.messages(_currentSessionId.value ?: "") }.getOrNull().orEmpty() }
            if (list.any { it.id == replyId }) {
                onResult(true, replyId)
                return@launch
            }
            val source = list.indexOfFirst { it.replyTo == replyId }
            val fallback = if (source > 0) list[source - 1].id else null
            onResult(false, fallback)
        }
    }

    /** Ambil satu pesan berdasarkan id untuk kutipan reply. */
    fun fetchMessage(id: String, onResult: (Message?) -> Unit) = viewModelScope.launch {
        onResult(runCatching { repo.message(id) }.getOrNull())
    }

    /** Hentikan chat yang sedang berjalan pada sesi aktif. */
    fun stopChat() {
        val sessionId = _currentSessionId.value ?: return
        viewModelScope.launch {
            // Beritahu sisi native dulu: flag cancel dicek di loop stream dan
            // eksekusi tool, jadi perintah lama ikut berhenti.
            // Gunakan withTimeout untuk memastikan tidak hang terlalu lama
            runCatching {
                withTimeout(5000) {
                    repo.cancelChat(sessionId)
                }
            }
            ChatEngine.cancelJob(sessionId)
            // Beri sedikit waktu untuk native cleanup sebelum reset UI
            delay(100)
            _agentStatus.value = ""
            if (_currentSessionId.value == sessionId) {
                _busy.value = false
                _streamingText.value = ""
                _turnActive.value = null
            }
        }
    }

    // --------------------------------------------------------- provider

    fun refreshProviderStats() = viewModelScope.launch {
        _providerStats.value = runCatching { repo.providerStats() }.getOrElse { emptyList() }
    }

    fun refreshProviders() = viewModelScope.launch {
        // Gagal muat: daftar lama dipertahankan (lihat reloadSessions).
        runCatching { repo.providers() }
            .onSuccess { _providers.value = it }
            .onFailure { notify(it.message ?: "Gagal memuat provider") }
    }

    /**
     * Provider efektif sesi yang sedang dibuka, dengan penurunan yang sama
     * seperti UI (provider sesi -> default -> pertama). Dipakai sebagai
     * gerbang hasil async picker: daftar model hanya diterapkan kalau
     * provider asalnya masih provider efektif saat hasil tiba.
     */
    private fun activeProviderId(): String? {
        val current = _sessions.value.firstOrNull { it.id == _currentSessionId.value }
        return current?.providerId?.let { pid -> _providers.value.firstOrNull { it.id == pid } }?.id
            ?: _providers.value.firstOrNull { it.isDefault }?.id
            ?: _providers.value.firstOrNull()?.id
    }

    /** Nama tampil provider [providerId] (fallback ke id itu sendiri). */
    private fun providerDisplayName(providerId: String): String =
        _providers.value.firstOrNull { it.id == providerId }?.name?.takeIf { it.isNotBlank() }
            ?: providerId

    fun saveProvider(provider: Provider, onDone: () -> Unit = {}) = viewModelScope.launch {
        runCatching {
            repo.saveProvider(provider)
            refreshProviders()
            onDone()
        }.onFailure { notify(it.message ?: "Gagal menyimpan provider") }
    }

    fun deleteProvider(id: String) = viewModelScope.launch {
        runCatching {
            repo.deleteProvider(id)
            refreshProviders()
        }.onFailure { notify(it.message ?: "Gagal menghapus provider") }
    }

    fun setDefaultProvider(id: String) = viewModelScope.launch {
        runCatching {
            repo.setDefaultProvider(id)
            refreshProviders()
        }.onFailure { notify(it.message ?: "Gagal mengubah provider default") }
    }

    fun testProvider(provider: Provider, onResult: (String) -> Unit) = viewModelScope.launch {
        onResult("Menguji koneksi…")
        val message = runCatching { repo.testProvider(provider) }
            .getOrElse { it.message ?: "Gagal menguji koneksi" }
        onResult(message)
    }

    /**
     * Muat daftar model lokal provider. [requireActiveChatProvider] hanya
     * untuk picker chat: hasil (dan notifikasi kegagalan) diterapkan hanya
     * kalau providernya masih provider efektif sesi tampil saat tiba.
     * Pemanggil lain (dialog provider) memakai default `false` = selalu
     * terapkan seperti sebelumnya. Gagal muat tidak memanggil [onResult]
     * untuk pemanggil chat, jadi daftar lama di UI dipertahankan.
     */
    fun loadModels(
        providerId: String,
        requireActiveChatProvider: Boolean = false,
        onResult: (List<String>) -> Unit,
    ) = viewModelScope.launch {
        runCatching { repo.models(providerId) }
            .onSuccess { models ->
                if (OcSessionRouting.shouldApplyModelList(providerId, activeProviderId(), requireActiveChatProvider)) {
                    onResult(models)
                }
            }
            .onFailure { e ->
                if (OcSessionRouting.shouldApplyModelList(providerId, activeProviderId(), requireActiveChatProvider)) {
                    notify("Gagal memuat model ${providerDisplayName(providerId)}: ${e.message ?: "gagal dimuat"}")
                }
            }
    }

    /** Muat daftar skill untuk command suggestions. */
    fun loadSkills() = viewModelScope.launch {
        try {
            _skills.value = repo.skills()
        } catch (e: Exception) {
            // Jika gagal, tetap tampilkan daftar kosong
            _skills.value = emptyList()
        }
    }

    /**
     * Cek model dari server hanya saat tombol refresh ditekan.
     *
     * [requireActiveChatProvider] hanya untuk picker chat (lihat
     * [loadModels]). Kegagalan native: notifikasi menyebut provider
     * target (digate sama), lalu daftar lokal persisten provider dipakai
     * sebagai daftar sebelumnya — bukan list kosong. Kalau daftar lokal
     * juga gagal: pemanggil chat mendapat [onFailure] (daftar UI lama
     * dipertahankan, indikator refresh dimatikan pemanggil); pemanggil
     * non-chat mempertahankan perilaku lama (`onResult(emptyList())`).
     */
    fun refreshModels(
        providerId: String,
        requireActiveChatProvider: Boolean = false,
        onFailure: (() -> Unit)? = null,
        onResult: (List<String>) -> Unit,
    ) = viewModelScope.launch {
        fun applies(): Boolean = OcSessionRouting.shouldApplyModelList(
            providerId, activeProviderId(), requireActiveChatProvider,
        )
        runCatching { repo.refreshModels(providerId) }
            .onSuccess { models ->
                if (applies()) onResult(models)
            }
            .onFailure { e ->
                if (applies()) {
                    notify("Gagal mengecek model ${providerDisplayName(providerId)}: ${e.message ?: "gagal dicek"}")
                }
                runCatching { repo.models(providerId) }
                    .onSuccess { local ->
                        if (applies()) onResult(local)
                    }
                    .onFailure {
                        if (requireActiveChatProvider) {
                            onFailure?.invoke()
                        } else {
                            onResult(emptyList())
                        }
                    }
            }
    }

    /** Ganti model/provider untuk sesi aktif (dipilih di header chat). */
    fun setSessionModel(providerId: String?, model: String?) = viewModelScope.launch {
        val id = _currentSessionId.value ?: return@launch
        runCatching {
            repo.setSessionModel(id, providerId, model)
            refreshSessions()
        }.onFailure { notify(it.message ?: "Gagal mengganti model") }
    }

    // ------------------------------------------------------------- file

    fun refreshFiles(path: String) = viewModelScope.launch {
        runCatching {
            // Workspace dibaca sekali: kalau pengguna pindah sesi di tengah
            // pemuatan, daftar yang tampil tetap milik satu folder (bukan
            // campuran folder sesi lama dan baru).
            val ws = currentWorkspace()
            _files.value = repo.files(ws, path)
            _currentDir.value = path
        }.onFailure { notify(it.message ?: "Gagal membaca folder") }
    }

    fun deleteFile(path: String) = viewModelScope.launch {
        runCatching {
            repo.deleteFile(currentWorkspace(), path)
            refreshFiles(_currentDir.value)
        }.onFailure { notify(it.message ?: "Gagal menghapus file") }
    }

    fun newFolder(name: String) = viewModelScope.launch {
        val dir = _currentDir.value
        val rel = if (dir.isBlank()) name else "$dir/$name"
        runCatching {
            repo.mkdir(currentWorkspace(), rel)
            refreshFiles(dir)
        }.onFailure { notify(it.message ?: "Gagal membuat folder") }
    }

    fun importFile(uri: android.net.Uri) = viewModelScope.launch {
        runCatching {
            repo.importFromUri(uri, currentWorkspace(), _currentDir.value)
            refreshFiles(_currentDir.value)
            notify("File diimpor.")
        }.onFailure { notify(it.message ?: "Gagal mengimpor file") }
    }

    fun exportFile(path: String) = viewModelScope.launch {
        // Lampiran SAF (content://) disalin dari penyedia dokumen; file
        // workspace disalin dari folder sesi yang sedang dibuka.
        val job = if (path.startsWith("content://")) {
            runCatching { repo.exportUriToDownloads(path) }
        } else {
            runCatching { repo.exportToDownloads(currentWorkspace(), path) }
        }
        job.onSuccess { notify(it) }
            .onFailure { notify(it.message ?: "Gagal mengunduh file") }
    }

    fun readText(path: String, onResult: (Result<String>) -> Unit) = viewModelScope.launch {
        val ws = currentWorkspace()
        onResult(runCatching { repo.readText(ws, path) })
    }

    /** Info satu file; dipakai saat lampiran chat diketuk (buka pratinjau). */
    fun statFile(path: String, onResult: (Result<FileInfo>) -> Unit) = viewModelScope.launch {
        val ws = currentWorkspace()
        onResult(
            if (path.startsWith("content://")) {
                runCatching { repo.statUri(path) }
            } else {
                runCatching { repo.fileStat(ws, path) }
            },
        )
    }

    /**
     * Bangun [AttachmentRef] dari URI yang dipilih lewat SAF.
     *
     * Nama + jenis diambil dari penyedia dokumen supaya bubble chat bisa
     * menampilkan ikon/thumbnail yang benar tanpa menyentuh workspace.
     */
    fun describeUris(
        uris: List<android.net.Uri>,
        onDone: (List<AttachmentRef>) -> Unit,
    ) = viewModelScope.launch {
        val refs = uris.mapNotNull { uri ->
            runCatching {
                val info = repo.statUri(uri.toString())
                // Ukuran dibawa di AttachmentRef untuk gerbang agregat
                // (AND-T7 / I-12); -1 = provider tidak memberi SIZE.
                val size = repo.uriSizeBytes(uri.toString())
                AttachmentRef(uri = info.path, name = info.name, kind = info.kind, size = size)
            }.getOrNull()
        }
        onDone(refs)
    }

    /** Ukuran isi workspace sesi aktif (kosong = global). */
    suspend fun workspaceSizeNow(): Long = repo.workspaceSize(currentWorkspace())

    fun workspaceFile(path: String) = repo.workspaceFile(currentWorkspace(), path)

    // --------------------------------------------------------- terminal

    fun refreshDistro() = viewModelScope.launch {
        _distro.value = runCatching { repo.distroStatus() }.getOrElse { DistroStatus() }
    }

    // --------------------------------------------------------- desktop/VNC

    fun refreshDesktop() = viewModelScope.launch {
        _desktopStatus.value = runCatching { repo.desktopStatus() }
            .getOrDefault(DesktopStatus())
    }

    /** Aktif/nonaktif VirGL. Berlaku saat desktop dinyalakan berikutnya. */
    fun setGpuAccel(on: Boolean) {
        updateSetting("gpu_accel", on.toString())
        if (!on) {
            viewModelScope.launch {
                runCatching { repo.gpuDisable() }
                _gpuStatus.value = ""
            }
        }
    }

    /** Periksa dukungan GPU perangkat + apa yang terlihat Ubuntu di proot. */
    fun checkGpu() {
        if (_desktopBusy.value) return
        _desktopBusy.value = true
        _gpuProbe.value = "Memeriksa perangkat dan Ubuntu…"
        viewModelScope.launch {
            val hasil = runCatching { repo.gpuProbe() }
            _gpuProbe.value = hasil.getOrElse { "Gagal memeriksa GPU: ${it.message}" }
            _desktopBusy.value = false
        }
    }

    // --------------------------------------------------------- OpenCode engine

    fun refreshOpenCode() = viewModelScope.launch {
        runCatching { repo.opencodeStatus() }.onSuccess { _opencodeStatus.value = it }
    }

    /** Cek versi engine terbaru di registry npm (network, dipanggil eksplisit). */
    fun refreshOpenCodeLatest() = viewModelScope.launch {
        runCatching { repo.opencodeLatest() }
            .onSuccess { _ocLatest.value = it }
            .onFailure { notify(it.message ?: "Gagal memeriksa pembaruan engine") }
    }

    fun updateOpenCode() {
        if (_opencodeBusy.value || _ocBusy.value || _opencodeProgress.value != null) {
            notify("Engine sedang sibuk.")
            return
        }
        _opencodeBusy.value = true
        _opencodeProgress.value = 0 to "Memeriksa pembaruan…"
        viewModelScope.launch {
            val result = repo.opencodeUpdate(
                onProgress = { percent, label -> _opencodeProgress.value = percent to label },
            )
            _opencodeProgress.value = null
            _opencodeBusy.value = false
            result
                .onSuccess { notify("Engine OpenCode diperbarui.") }
                .onFailure { notify(it.message ?: "Pembaruan engine gagal") }
            refreshOpenCode()
            refreshOpenCodeLatest()
        }
    }

    fun installOpenCode() {
        if (_opencodeBusy.value || _opencodeProgress.value != null) return
        _opencodeBusy.value = true
        _opencodeProgress.value = 0 to "Menyiapkan…"
        viewModelScope.launch {
            val result = repo.opencodeInstall(
                onProgress = { percent, label -> _opencodeProgress.value = percent to label },
            )
            _opencodeProgress.value = null
            _opencodeBusy.value = false
            result
                .onSuccess { notify("Engine OpenCode terpasang.") }
                .onFailure { notify(it.message ?: "Pemasangan engine gagal") }
            refreshOpenCode()
        }
    }

    /**
     * Pastikan server OpenCode jalan di workspace sesi Arka yang aktif.
     * Tidak melakukan apa-apa bila engine belum terpasang atau server
     * sudah sehat di workspace yang sama; bila workspace berganti,
     * panggilan start di Rust yang me-restart server dengan bind baru.
     */
    fun ensureOpenCodeServer() = viewModelScope.launch {
        // desired dibaca di sini (perilaku lama: workspace sesi tampil saat
        // coroutine berjalan). Turn lain in-flight dihitung apa adanya:
        // pemanggil ini bukan turn.
        when (ensureOpenCodeServerForWorkspace(currentWorkspace(), excludeOwnerArkaId = null)) {
            OcEnsureResult.DEFERRED -> notify(
                "Memindahkan server OpenCode ditunda: turn OpenCode lain masih berjalan.",
            )
            OcEnsureResult.START_FAILED -> {
                // Pesan kegagalan sudah diberitahukan helper.
            }
            else -> Unit
        }
    }

    /**
     * Pastikan server OpenCode sehat di [desired] (AND-T6 / I-10). Bila
     * workspace harus berganti selagi turn OpenCode lain in-flight —
     * dihitung [OcWorkspaceDefer.shouldDefer] dengan turn milik
     * [excludeOwnerArkaId] dikecualikan (jalur kirim mengecualikan
     * turn-nya sendiri; gerbang masuk kirim sudah menolak bila turn LAIN
     * berjalan) — restart DITUNDA: `opencodeStart` tidak dipanggil sama
     * sekali dan hasilnya [OcEnsureResult.DEFERRED]. Pemanggil jalur
     * buka-sesi tetap melanjutkan muat pesan (tulis UI tergerbang sesi
     * AND-T4); pemanggil jalur kirim membatalkan SEBELUM prompt POST.
     * Workspace server dari status JNI, fallback [lastLaunchedOcWorkspace].
     */
    private suspend fun ensureOpenCodeServerForWorkspace(
        desired: String,
        excludeOwnerArkaId: String?,
        startIfNeeded: Boolean = true,
    ): OcEnsureResult {
        var startedBusy = false
        try {
            if (_opencodeBusy.value) return OcEnsureResult.SKIPPED
            val st = runCatching { repo.opencodeStatus() }.getOrNull()
                ?: return OcEnsureResult.SKIPPED
            if (!st.installed) return OcEnsureResult.SKIPPED
            if (st.healthy && st.workspace == desired) return OcEnsureResult.READY
            // Tampil pasif (tab Chat dibuka / sesi ditampilkan): jangan
            // menyalakan server hanya karena layar dibuka. Start hanya
            // dari jalur kirim dan tombol mulai eksplisit.
            if (!startIfNeeded) return OcEnsureResult.SKIPPED
            val turnInFlight =
                OcTurnScope.hasTurnForOtherArka(_ocTurnsInFlight.value, excludeOwnerArkaId)
            val serverWs = OcWorkspaceDefer.effectiveServerWorkspace(
                st.workspace, lastLaunchedOcWorkspace,
            )
            if (OcWorkspaceDefer.shouldDefer(turnInFlight, serverWs, desired)) {
                return OcEnsureResult.DEFERRED
            }
            _opencodeBusy.value = true
            startedBusy = true
            return runCatching { repo.opencodeStart(desired) }
                .onSuccess { lastLaunchedOcWorkspace = desired }
                .fold(
                    { OcEnsureResult.READY },
                    { e ->
                        notify(e.message ?: "Gagal menyalakan server OpenCode")
                        OcEnsureResult.START_FAILED
                    },
                )
        } finally {
            if (startedBusy) {
                _opencodeBusy.value = false
                refreshOpenCode()
            }
        }
    }

    fun startOpenCode() {
        if (_opencodeBusy.value) return
        _opencodeBusy.value = true
        viewModelScope.launch {
            val desired = currentWorkspace()
            runCatching { repo.opencodeStart(desired) }
                .onSuccess {
                    lastLaunchedOcWorkspace = desired
                    notify(it)
                }
                .onFailure { notify(it.message ?: "Gagal menyalakan server OpenCode") }
            _opencodeBusy.value = false
            refreshOpenCode()
        }
    }

    fun stopOpenCode() {
        if (_opencodeBusy.value) return
        _opencodeBusy.value = true
        viewModelScope.launch {
            runCatching { repo.opencodeStop() }
                .onSuccess { notify(it) }
                .onFailure { notify(it.message ?: "Gagal mematikan server OpenCode") }
            _opencodeBusy.value = false
            refreshOpenCode()
        }
    }

    /**
     * Tes chat langsung ke `opencode serve`: buat sesi (sekali), kirim prompt,
     * tunggu idle, lalu ambil teks assistant terakhir. Ini jalur yang sama
     * dengan yang akan dipakai panel chat OpenCode nanti.
     */
    fun askOpenCode(text: String, onDone: (Result<String>) -> Unit) {
        if (_opencodeBusy.value) {
            onDone(Result.failure(IllegalStateException("Engine OpenCode sedang sibuk")))
            return
        }
        _opencodeBusy.value = true
        viewModelScope.launch {
            val result = runCatching {
                val sid = opencodeSessionId ?: run {
                    val raw = repo.opencodeHttp("POST", "/api/session", "{}", 30)
                    val data = org.json.JSONObject(raw).optJSONObject("data")
                    val id = data?.optString("id").orEmpty()
                    if (id.isBlank()) throw IllegalStateException("Server tidak mengembalikan id sesi")
                    id.also { opencodeSessionId = it }
                }
                // Baseline pra-prompt (AND-T6 Lane-B M-4): sesi dipakai ulang
                // antar uji, jadi balasan sukses hanya boleh teks assistant
                // BARU (id belum ada di baseline atau teksnya berubah) —
                // teks basi sesi yang sama tidak lagi lolos sebagai balasan.
                // Fetch baseline gagal ditoleransi sebagai baseline kosong
                // (prompt berikutnya hampir pasti gagal juga dan errornya
                // yang tampil).
                val baseline = runCatching {
                    parseOpenCodeMessages(
                        repo.opencodeHttp(
                            "GET",
                            "/api/session/${ArkaRepo.encodePathSegment(sid)}/message?limit=50&order=desc",
                            "",
                            30,
                        ),
                    )
                }.getOrDefault(emptyList())
                    .filter { it.kind == "assistant" }
                    .associate { it.id to it.text }
                val body = org.json.JSONObject().put("text", text).toString()
                repo.opencodeHttp("POST", "/api/session/${ArkaRepo.encodePathSegment(sid.orEmpty())}/prompt", body, 30)
                repo.opencodeHttp("POST", "/api/experimental/session/${ArkaRepo.encodePathSegment(sid)}/wait", "", 900)
                val raw = repo.opencodeHttp(
                    "GET",
                    "/api/session/${ArkaRepo.encodePathSegment(sid)}/message?limit=50&order=desc",
                    "",
                    30,
                )
                OcTurnBaseline.newAssistantText(baseline, parseOpenCodeMessages(raw))
                    ?: throw IllegalStateException("Balasan OpenCode kosong")
            }
            _opencodeBusy.value = false
            refreshOpenCode()
            onDone(result)
        }
    }

    // ------------------------------------------------- panel chat OpenCode
    //
    // Chat lewat server engine lokal (bukan loop Arka). Alurnya polling:
    // kirim prompt (async di server) -> loop 1,5 dtk memeriksa izin yang
    // menggantung + pesan terbaru + status aktif sesi, sampai sesi idle.
    // Polling dipilih daripada SSE untuk potongan pertama ini karena jalur
    // request/response yang sudah ada; UI tetap terasa live.

    /**
     * Segarkan daftar sesi OpenCode dari server.
     *
     * [selectFirst] hanya berlaku tanpa konteks sesi Arka berjalan
     * (`_currentSessionId == null`, jalur layar standalone): sesi pertama
     * server boleh mengisi slot. Dengan sesi Arka aktif, slot dimiliki
     * penurunan mapping di [onLocalProviderSessionShown] — memilih sesi
     * pertama server di sini akan menimpa percakapan sesi itu (C-1).
     */
    fun refreshOpenCodeSessions(selectFirst: Boolean = true) = viewModelScope.launch {
        runCatching {
            val raw = repo.opencodeHttp("GET", "/api/session?limit=50&order=desc", "", 30)
            val parsed = parseOpenCodeSessions(raw)
            _ocSessions.value = parsed
            if (selectFirst && _ocSessionId.value == null && _currentSessionId.value == null) {
                parsed.firstOrNull()?.id?.let { id ->
                    _ocSessionId.value = id
                    loadOpenCodeMessages()
                }
            }
        }.onFailure { notify(it.message ?: "Gagal memuat sesi OpenCode") }
    }

    /**
     * Simpan mapping sesi Arka -> sesi OpenCode lewat toko settings yang
     * sama dengan sisi baca ([updateSetting] -> repo.setSetting), plus
     * cermin [_settings] optimistis supaya penurunan sesi pada
     * [onLocalProviderSessionShown] berikutnya tidak membaca snapshot basi
     * selagi tulis async belum selesai dimuat ulang.
     */
    private fun persistOcSessionMapping(arkaId: String, ocSessionId: String) {
        val key = "oc_session_for_$arkaId"
        pendingOcMappingMirrors[key] = ocSessionId
        _settings.value = _settings.value + (key to ocSessionId)
        updateSetting(key, ocSessionId)
    }

    /**
     * Gabungkan snapshot settings dari DB dengan cermin optimistis
     * mapping OC yang belum terkonfirmasi: kunci yang nilai DB-nya sudah
     * sama dengan cermin dibuang dari antrean, kunci lain ditimpa cermin
     * (dan dipertahankan sampai muat ulang yang snapshot-nya melihat
     * nilai DB yang sama). Tanpa ini, snapshot yang diambil sebelum
     * tulis DB kunci lain mendarat menghapus cermin kunci itu.
     */
    private fun mergePendingOcMappingMirrors(dbSettings: Map<String, String>): Map<String, String> {
        if (pendingOcMappingMirrors.isEmpty()) return dbSettings
        val merged = dbSettings.toMutableMap()
        val entries = pendingOcMappingMirrors.entries.iterator()
        while (entries.hasNext()) {
            val (key, mirrorValue) = entries.next()
            if (dbSettings[key] == mirrorValue) {
                entries.remove()
            } else {
                merged[key] = mirrorValue
            }
        }
        return merged
    }

    fun selectOpenCodeSession(id: String) {
        // Pilihan drawer disimpan per sesi Arka yang sedang tampil (C-1),
        // supaya proses mati tidak mengembalikannya ke mapping lama.
        // Tanpa sesi Arka berjalan: perilaku lama (hanya memori global).
        _currentSessionId.value?.let { arkaId -> persistOcSessionMapping(arkaId, id) }
        _ocSessionId.value = id
        _ocMessages.value = emptyList()
        _ocPendingPermission.value = null
        _ocPendingQuestion.value = null
        loadOpenCodeMessages()
    }

    fun newOpenCodeSession() = viewModelScope.launch {
        runCatching { createOpenCodeSessionInternal() }
            .onFailure { notify(it.message ?: "Gagal membuat sesi OpenCode") }
    }

    fun loadOpenCodeMessages(allowNotFoundClear: Boolean = false) = viewModelScope.launch {
        // Tangkap sesi Arka asal muat; hasil basi dari sesi sebelumnya
        // dibuang saat tiba bila pengguna sudah pindah (I-3).
        val capturedArkaId = _currentSessionId.value
        val sid = _ocSessionId.value ?: return@launch
        runCatching { fetchOpenCodeMessages(sid) }
            .onSuccess { msgs ->
                if (OcSessionRouting.shouldApplyOcWrite(capturedArkaId, _currentSessionId.value) &&
                    _ocSessionId.value == sid
                ) {
                    _ocMessages.value = msgs
                }
            }
            .onFailure { e ->
                // AND-T6 (G), digerbang fix round 1 / Important-1: 404
                // hanya definitif bila server TERBUKTI di workspace sesi
                // ini (allowNotFoundClear = ensure READY dari pemanggil).
                // Di server workspace lain, 404 sesi ini adalah noise
                // yang diharapkan selama defer/restart — mapping+slot
                // dipertahankan dan notify generiknya ditekan. Kegagalan
                // transient lain mempertahankan mapping+slot. Keduanya
                // hanya bila sesi asal masih tampil (gerbang AND-T4).
                if (OcSessionRouting.shouldApplyOcWrite(capturedArkaId, _currentSessionId.value) &&
                    _ocSessionId.value == sid
                ) {
                    if (OcHttpError.isNotFound(e.message)) {
                        if (allowNotFoundClear) {
                            capturedArkaId?.let { arkaId ->
                                persistOcSessionMapping(arkaId, "")
                            }
                            _ocSessionId.value = null
                            _ocMessages.value = emptyList()
                            _ocPendingPermission.value = null
                            _ocPendingQuestion.value = null
                            notify("Sesi server tidak ditemukan; sesi baru dibuat saat kirim berikutnya.")
                        }
                    } else {
                        notify(e.message ?: "Gagal memuat pesan OpenCode")
                    }
                }
            }
    }

    /**
     * @return `true` kalau kirim diterima (turn dimulai); `false` kalau
     * ditolak (kosong tanpa lampiran atau turn sesi ini masih jalan).
     * Kirim hanya lampiran diterima: badan prompt memakai fallback desktop
     * [OcSessionRouting.ocPromptBody] ("Lihat lampiran berikut.") + array
     * `files`, sama seperti jalur teks+lampiran.
     */
    fun sendOpenCodeChat(
        text: String,
        attachments: List<AttachmentRef> = emptyList(),
        replyText: String? = null,
    ): Boolean {
        val q = text.trim()
        if (!ComposerSend.shouldAcceptSend(q, attachments.size)) {
            notify("Tulis pesan atau lampirkan file dulu.")
            return false
        }
        // Gerbang agregat sinkron (AND-T7 / I-12): ukuran yang sudah
        // dibawa AttachmentRef dievaluasi sebelum busy/turn apa pun
        // dimulai, supaya penolakan mempertahankan composer. Ukuran
        // tak dikenal (-1) hanya dihitung jumlahnya di sini; lapisan
        // kedua di dalam launch meng-query ulang sebelum membaca byte.
        when (AttachmentCaps.rejectReason(attachments.map { it.size })) {
            AttachmentCaps.RejectReason.COUNT -> {
                notify("Lampiran ditolak: maksimal ${AttachmentCaps.MAX_COUNT} berkas.")
                return false
            }
            AttachmentCaps.RejectReason.AGGREGATE_SIZE -> {
                notify("Lampiran ditolak: total ukuran melebihi 32 MB.")
                return false
            }
            null -> Unit
        }
        // Satu turn per pasangan sesi: kirim ke pasangan (sesi Arka,
        // sesi OpenCode tujuan) yang turn-nya masih in-flight ditolak di
        // sini (termasuk sampai `opencodeTurnEnd`-nya selesai di finally
        // turn itu, supaya Begin berikutnya tidak pernah mendahului End
        // sebelumnya untuk id yang sama). Turn di pasangan LAIN —termasuk
        // sesi OpenCode lain di sesi Arka yang sama lewat drawer— tidak
        // memblokir: poll loop terisolasi per sesi asal (tulis UI
        // digerbang capturedArkaId + sid) dan registry Rust memang per
        // id sesi; restart beda-workspace tetap ditahan predikat defer
        // di ensure.
        // Sesi asal kirim, ditangkap sekarang: semua tulis poll di bawah
        // hanya berlaku selagi sesi ini masih tampil (I-3).
        val capturedArkaId = _currentSessionId.value
        var turnKey = ocTurnKey(capturedArkaId, _ocSessionId.value)
        if (turnKey in _ocTurnsInFlight.value) {
            notify("Chat di sesi ini masih berjalan. Tunggu selesai atau tekan Stop dulu.")
            return false
        }
        addOcTurn(turnKey)
        val turnToken = OcTurnToken()
        ocTurnTokens[turnKey] = turnToken
        viewModelScope.launch {
            var sid: String? = null
            var mappedSid: String? = null
            var ensureResult: OcEnsureResult? = null
            try {
                // Lapis kedua gerbang agregat (AND-T7 / I-12): ukuran yang
                // belum diketahui AttachmentRef di-query dari provider
                // SEKARANG, sebelum satu byte pun dibaca/di-Base64 di
                // bawah. Penolakan di sini abort sebelum ensure/prompt.
                if (attachments.any { it.size < 0 }) {
                    val effectiveSizes = attachments.map { ref ->
                        if (ref.size >= 0) ref.size
                        else runCatching { repo.uriSizeBytes(ref.uri) }.getOrDefault(-1L)
                    }
                    val reason = AttachmentCaps.rejectReason(effectiveSizes)
                    if (reason != null) {
                        if (OcSessionRouting.shouldApplyOcWrite(capturedArkaId, _currentSessionId.value)) {
                            notify(
                                when (reason) {
                                    AttachmentCaps.RejectReason.COUNT ->
                                        "Lampiran ditolak: maksimal ${AttachmentCaps.MAX_COUNT} berkas."
                                    AttachmentCaps.RejectReason.AGGREGATE_SIZE ->
                                        "Lampiran ditolak: total ukuran melebihi 32 MB."
                                },
                            )
                        }
                        return@launch
                    }
                }
                // Petakan sesi Arka -> sesi OpenCode supaya satu sesi chat
                // Arka selalu membuka percakapan OpenCode yang sama.
                // Sid dihitung lokal dulu (mapping sesi asal > slot);
                // sesi BARU dibuat hanya sesudah ensure lolos (fix round
                // 1 / Minor-3) supaya abort defer/start-failed tidak
                // menanam mapping sesi yang lahir di server workspace
                // lain. Slot global hanya ditulis bila sesi asal masih
                // tampil, supaya prep kirim turn latar tidak menanamkan
                // percakapannya ke sesi yang sedang dibuka.
                val arkaId = capturedArkaId
                mappedSid = arkaId?.let {
                    _settings.value["oc_session_for_$it"]?.takeIf { v -> v.isNotBlank() }
                }
                sid = mappedSid ?: _ocSessionId.value
                // Pastikan server di workspace sesi asal SEBELUM prompt
                // (AND-T6 / I-10). Turn sendiri dikecualikan dari predikat
                // defer — gerbang masuk di atas sudah menolak kirim bila
                // turn LAIN masih in-flight — jadi di sini ensure hanya
                // me-restart server bila perlu, dan abort bila hasil
                // akhirnya tetap bukan server di workspace yang benar:
                // prompt tidak pernah diposting ke server workspace lain.
                // SKIPPED (engine tak terpasang/status gagal/start sibuk)
                // mempertahankan perilaku lama: buat sesi bila perlu lalu
                // prompt POST yang gagal memberitakan lewat catch.
                ensureResult = ensureOpenCodeServerForWorkspace(
                    workspaceOf(capturedArkaId),
                    excludeOwnerArkaId = capturedArkaId,
                )
                when (ensureResult) {
                    OcEnsureResult.DEFERRED -> {
                        if (OcSessionRouting.shouldApplyOcWrite(capturedArkaId, _currentSessionId.value)) {
                            notify("Kirim ditunda: server OpenCode masih dipakai turn lain di workspace berbeda.")
                        }
                        return@launch
                    }
                    OcEnsureResult.START_FAILED -> return@launch
                    else -> Unit
                }
                if (sid == null) {
                    sid = createOpenCodeSessionInternal(capturedArkaId)
                }
                if (OcSessionRouting.shouldApplyOcWrite(capturedArkaId, _currentSessionId.value)) {
                    _ocSessionId.value = sid
                }
                // Kunci turn kini memakai sid asli: tombol Stop, gerbang
                // kirim ulang, dan interrupt mengikuti sesi OpenCode ini —
                // bukan penanda "__pending__" untuk sesi yang baru dibuat.
                sid?.let { resolvedSid ->
                    val resolvedKey = ocTurnKey(capturedArkaId, resolvedSid)
                    rekeyOcTurn(turnKey, resolvedKey)
                    turnKey = resolvedKey
                }
                // Terapkan model sesi (bentuk providerID/modelID) di server.
                val entry = _sessions.value.firstOrNull { it.id == arkaId }
                    ?.model?.takeIf { it.contains('/') }
                if (entry != null) {
                    val parts = entry.split("/", limit = 2)
                    runCatching {
                        val body = org.json.JSONObject()
                            .put(
                                "model",
                                org.json.JSONObject()
                                    .put("id", parts[1])
                                    .put("providerID", parts[0]),
                            )
                            .toString()
                        repo.opencodeHttp("POST", "/api/session/${ArkaRepo.encodePathSegment(sid.orEmpty())}/model", body, 30)
                    }
                }
                val quoted = replyText?.let { r ->
                    r.split(' ', '\n', '\t', '\r')
                        .filter { it.isNotBlank() }
                        .joinToString(" ")
                        .take(200)
                }?.takeIf { it.isNotBlank() }
                // Paritas desktop (chat.rs: prompt_body fallback dulu, baru
                // komposisi kutipan): teks kosong karena hanya lampiran
                // menjadi "Lihat lampiran berikut." supaya prompt tidak
                // kosong. Kosong+tanpa lampiran sudah ditolak di pintu masuk.
                val promptBody = OcSessionRouting.ocPromptBody(q)
                val finalText = if (quoted != null) {
                    "> Kutipan pesan sebelumnya:\n> $quoted\n\n$promptBody"
                } else {
                    promptBody
                }
                val filesJson = org.json.JSONArray()
                for (ref in attachments) {
                    runCatching {
                        val bytes = withContext(Dispatchers.IO) { readAttachmentBytes(ref) }
                            ?: throw IllegalStateException("tidak terbaca")
                        val b64 = Base64.encodeToString(bytes, Base64.NO_WRAP)
                        filesJson.put(
                            org.json.JSONObject()
                                .put("uri", "data:${mimeForAttachment(ref)};base64,$b64")
                                .put("name", ref.name),
                        )
                    }.onFailure {
                        notify("Lampiran ${ref.name} dilewati: ${it.message}")
                    }
                }
                val bodyObj = org.json.JSONObject().put("text", finalText)
                if (filesJson.length() > 0) bodyObj.put("files", filesJson)
                // Daftarkan turn ke registry Rust sebelum prompt POST,
                // supaya restart server beda-workspace ditolak selagi
                // turn ini berjalan. Registrasi best-effort: gagalnya
                // tidak boleh menggagalkan kirim; End tetap dipanggil
                // di finally (remove id tak terdaftar = no-op).
                if (capturedArkaId != null) {
                    runCatching { repo.opencodeTurnBegin(capturedArkaId) }
                        .onFailure { Log.e("MainViewModel", "opencodeTurnBegin gagal", it) }
                }
                repo.opencodeHttp("POST", "/api/session/${ArkaRepo.encodePathSegment(sid.orEmpty())}/prompt", bodyObj.toString(), 30)
                val deadline = System.currentTimeMillis() + 900_000
                // Loop terus berjalan di server setelah pengguna pindah
                // sesi (tidak dibatalkan), tetapi tulis UI hanya berlaku
                // bila sesi asal masih tampil DAN percakapan yang
                // ditampilkan masih sesi ini. Dievaluasi ulang tiap tulis.
                fun appliesNow() = OcSessionRouting.shouldApplyOcWrite(
                    capturedArkaId, _currentSessionId.value,
                ) && _ocSessionId.value == sid
                // Semantik terminal loop (AND-T6 / I-9, M-4, M-17; mirror
                // desktop poll_decision): kegagalan fetch dihitung beruntun
                // (batas 4), turn tak pernah aktif dihukum grace 10 poll,
                // idle 2x sesudah pernah aktif = Complete. Cancel dicek di
                // puncak iterasi DAN di antara tiap fetch.
                var activeFails = 0
                var messagesFails = 0
                var sawActive = false
                var idleStreak = 0
                var pollsSincePrompt = 0
                var baselineIds: Set<String>? = null
                var turnHasNewAssistant = false
                // Kartu pending terakhir yang fetch-nya SUKSES: fetch gagal
                // mempertahankan nilai sebelumnya (kartu + ketikan form
                // tidak lagi hilang satu siklus, M-4).
                var lastPerm: OpenCodePermissionUi? = null
                var lastForm: OpenCodeFormUi? = null
                suspend fun interruptTurn() {
                    // Minta server menghentikan turn; best-effort (server
                    // mungkin justru penyebab Err terminal).
                    runCatching {
                        repo.opencodeHttp("POST", "/api/session/${ArkaRepo.encodePathSegment(sid.orEmpty())}/interrupt", "", 15)
                    }
                }
                var terminal: OcPollDecision.Decision = OcPollDecision.Decision.Cancelled
                loop@ while (true) {
                    if (turnToken.interrupted) {
                        terminal = OcPollDecision.Decision.Cancelled
                        break@loop
                    }
                    runCatching { fetchOpenCodeMessages(sid) }
                        .onSuccess { msgs ->
                            messagesFails = 0
                            if (appliesNow()) _ocMessages.value = msgs
                            val base = baselineIds
                            if (base == null) {
                                // Fetch sukses pertama: definisikan baseline
                                // saja (mirror desktop; teks turn lalu /
                                // race turn-cepat tidak ikut terhitung).
                                baselineIds = OcTurnBaseline.baselineIds(msgs)
                            } else if (OcTurnBaseline.hasNewAssistantText(base, msgs)) {
                                turnHasNewAssistant = true
                            }
                        }
                        .onFailure { messagesFails++ }
                    if (turnToken.interrupted) {
                        terminal = OcPollDecision.Decision.Cancelled
                        break@loop
                    }
                    runCatching { fetchOpenCodePermission(sid) }
                        .onSuccess { perm ->
                            // Pangkas entri answered sesi ini selain id yang
                            // dikembalikan; id yang sudah dijawab tidak
                            // ditulis ulang (fetch tertinggal, M-4).
                            answeredOcPerms.removeAll { it.startsWith("$sid:") && it != "$sid:${perm?.id}" }
                            if (perm != null && "$sid:${perm.id}" in answeredOcPerms) {
                                lastPerm = null
                            } else {
                                lastPerm = perm
                                if (appliesNow()) _ocPendingPermission.value = perm
                            }
                        }
                    if (turnToken.interrupted) {
                        terminal = OcPollDecision.Decision.Cancelled
                        break@loop
                    }
                    runCatching { fetchOpenCodeForm(sid) }
                        .onSuccess { form ->
                            answeredOcForms.removeAll { it.startsWith("$sid:") && it != "$sid:${form?.id}" }
                            if (form != null && "$sid:${form.id}" in answeredOcForms) {
                                lastForm = null
                            } else {
                                lastForm = form
                                if (appliesNow()) _ocPendingQuestion.value = form
                            }
                        }
                    if (turnToken.interrupted) {
                        terminal = OcPollDecision.Decision.Cancelled
                        break@loop
                    }
                    val hasPending = lastPerm != null || lastForm != null
                    if (!hasPending) {
                        runCatching { fetchOpenCodeActive() }
                            .onSuccess { active ->
                                activeFails = 0
                                if (sid in active) {
                                    sawActive = true
                                    idleStreak = 0
                                } else {
                                    idleStreak++
                                    if (!sawActive) pollsSincePrompt++
                                }
                            }
                            .onFailure { activeFails++ }
                    } else {
                        // Menunggu kartu dijawab: bukan idle, bukan belum
                        // mulai — kedua counter dibiarkan (mirror desktop);
                        // hanya deadline yang membatasinya.
                        idleStreak = 0
                    }
                    val decision = OcPollDecision.decide(
                        OcPollDecision.Inputs(
                            cancelled = turnToken.interrupted,
                            deadlineExceeded = System.currentTimeMillis() >= deadline,
                            activeFails = activeFails,
                            messagesFails = messagesFails,
                            sawActive = sawActive,
                            idleStreak = idleStreak,
                            pollsSincePrompt = pollsSincePrompt,
                            hasPending = hasPending,
                        ),
                    )
                    if (decision != OcPollDecision.Decision.Continue) {
                        terminal = decision
                        break@loop
                    }
                    delay(1_500)
                }
                when (terminal) {
                    OcPollDecision.Decision.Cancelled -> {
                        // Batal oleh user: interrupt + fetch akhir best-effort
                        // (perilaku lama dipertahankan), tanpa notify error.
                        interruptTurn()
                        runCatching { fetchOpenCodeMessages(sid) }
                            .onSuccess { msgs -> if (appliesNow()) _ocMessages.value = msgs }
                    }
                    is OcPollDecision.Decision.Err -> {
                        // Kegagalan terminal: interrupt server turn, coba
                        // snapshot terakhir apa adanya, lalu notify SEKALI
                        // dan hanya bila sesi asal masih tampil (gerbang
                        // yang sama dengan catch turn); turn latar yang
                        // berakhir di tempat lain tidak berteriak di depan.
                        interruptTurn()
                        runCatching { fetchOpenCodeMessages(sid) }
                            .onSuccess { msgs -> if (appliesNow()) _ocMessages.value = msgs }
                        if (OcSessionRouting.shouldApplyOcWrite(capturedArkaId, _currentSessionId.value)) {
                            notify(terminal.message)
                        }
                    }
                    OcPollDecision.Decision.Complete -> {
                        // Hanya jalur ini yang nasibnya ditentukan fetch
                        // akhir: gagal + belum ada teks assistant BARU turn
                        // ini (baseline fetch pertama) -> Err terlihat;
                        // gagal tapi teks baru sudah tampil -> diam.
                        runCatching { fetchOpenCodeMessages(sid) }
                            .onSuccess { msgs -> if (appliesNow()) _ocMessages.value = msgs }
                            .onFailure { e ->
                                if (!turnHasNewAssistant &&
                                    OcSessionRouting.shouldApplyOcWrite(capturedArkaId, _currentSessionId.value)
                                ) {
                                    notify(
                                        "Turn OpenCode selesai, tetapi balasan akhirnya gagal " +
                                            "diambil dari server: ${e.message}",
                                    )
                                }
                            }
                    }
                    OcPollDecision.Decision.Continue -> {
                        // Tak tercapai (loop hanya keluar via keputusan
                        // terminal); jaga invarian desktop Minor-3: jangan
                        // pernah jatuh ke sukses diam.
                        interruptTurn()
                        if (OcSessionRouting.shouldApplyOcWrite(capturedArkaId, _currentSessionId.value)) {
                            notify("Keputusan polling tidak terminal (bug internal).")
                        }
                    }
                }
            } catch (e: Exception) {
                // Error turn latar tidak muncul di sesi depan.
                if (OcSessionRouting.shouldApplyOcWrite(capturedArkaId, _currentSessionId.value)) {
                    // 404 definitif pada sesi terpetakan (AND-T6 / G),
                    // digerbang fix round 1 / Important-1: hanya bila
                    // ensure membuktikan server di workspace sesi ini
                    // (READY) — 404 dari server workspace lain (jalur
                    // SKIPPED) tidak menghapus mapping yang sah. Tanpa
                    // auto-resend. Slot/pesan/pending hanya dibersihkan
                    // bila slot tampil masih sid ini (Minor-2), supaya
                    // pilihan sesi lain di tengah jalan tidak terhapus.
                    // Fix round 2 / Minor-C: notify "sesi baru" hanya
                    // di dalam guard yang benar-benar membersihkan
                    // (termasuk slot masih sid ini); race reselect
                    // jatuh ke notify generik di bawah. Tepat satu
                    // notify di semua cabang catch.
                    if (mappedSid != null && sid == mappedSid &&
                        ensureResult == OcEnsureResult.READY &&
                        OcHttpError.isNotFound(e.message) &&
                        _ocSessionId.value == sid
                    ) {
                        capturedArkaId?.let { arkaId ->
                            if (_settings.value["oc_session_for_$arkaId"] == sid) {
                                persistOcSessionMapping(arkaId, "")
                            }
                        }
                        _ocSessionId.value = null
                        _ocMessages.value = emptyList()
                        _ocPendingPermission.value = null
                        _ocPendingQuestion.value = null
                        notify("Sesi server tidak ditemukan; sesi baru dibuat saat kirim berikutnya.")
                    } else {
                        notify(e.message ?: "Gagal mengirim ke OpenCode")
                    }
                }
            } finally {
                // Urutan serialisasi Begin/End per sesi: tulis UI
                // digerbang sesi, lalu TurnEnd, dan entri in-flight sesi
                // ini dihapus TERAKHIR dalam finally-nya sendiri. Pintu
                // masuk kirim menolak selama sesi yang sama in-flight,
                // jadi Begin(n+1) ter-dispatch ketat sesudah End(n)
                // selesai — End(n) yang antre tidak bisa lagi menghapus
                // registrasi turn yang lebih baru (id sama).
                // [_ocBusy] disinkronkan ulang dari himpunan in-flight di
                // removeOcTurn TANPA syarat sesi tampil, supaya tidak ada
                // boolean basi yang mengunci composer sesi mana pun.
                try {
                    if (OcSessionRouting.shouldApplyOcWrite(capturedArkaId, _currentSessionId.value)) {
                        _ocPendingPermission.value = null
                        _ocPendingQuestion.value = null
                    }
                    if (capturedArkaId != null) {
                        runCatching { repo.opencodeTurnEnd(capturedArkaId) }
                            .onFailure { Log.e("MainViewModel", "opencodeTurnEnd gagal", it) }
                    }
                } finally {
                    removeOcTurn(turnKey)
                }
                refreshOpenCodeSessions(selectFirst = false)
            }
        }
        return true
    }

    fun interruptOpenCode() {
        // Stop hanya untuk turn pasangan sesi yang sedang tampil: turn
        // sesi lain yang berjalan di latar tidak ikut mati.
        ocTurnTokens[ocTurnKey(_currentSessionId.value, _ocSessionId.value)]?.interrupted = true
        if (_ocTurnsInFlight.value.isEmpty()) _ocBusy.value = false
    }

    /** Interupsi semua turn OpenCode milik [arkaId] bila sedang in-flight. */
    private fun interruptOcTurn(arkaId: String) {
        ocTurnTokens
            .filterKeys { OcTurnScope.arkaIdOf(it) == OcTurnScope.arkaPart(arkaId) }
            .values
            .forEach { it.interrupted = true }
    }

    /** Jawab kartu izin: "reject" | "once" | "always" (bawaan v2). */
    fun replyOpenCodePermission(reply: String) = viewModelScope.launch {
        val p = _ocPendingPermission.value ?: return@launch
        // Guard in-flight (fix round 1 / Minor-5): ketukan kedua selagi
        // POST pertama berjalan tidak mem-POST reply kedua.
        val replyKey = "${p.sessionId}:${p.id}"
        if (replyKey in ocPermReplyInFlight) return@launch
        ocPermReplyInFlight.add(replyKey)
        runCatching {
            val body = org.json.JSONObject().put("reply", reply).toString()
            repo.opencodeHttp(
                "POST",
                "/api/session/${ArkaRepo.encodePathSegment(p.sessionId)}/permission/${ArkaRepo.encodePathSegment(p.id)}/reply",
                body,
                30,
            )
        }.onSuccess {
            ocPermReplyInFlight.remove(replyKey)
            // Catat jawaban sukses supaya poll yang tertinggal tidak
            // menghidupkan lagi kartu ini (AND-T6 / M-4); kartu dibersihkan
            // hanya di jalur sukses (perilaku lama dipertahankan).
            answeredOcPerms.add("${p.sessionId}:${p.id}")
            _ocPendingPermission.value = null
        }
            .onFailure {
                ocPermReplyInFlight.remove(replyKey)
                notify(it.message ?: "Gagal menjawab izin")
            }
    }

    // ------------------------------------------------- login OAuth OpenCode
    //
    // Alur sama dengan Arkacode: GET /api/integration -> POST connect/oauth
    // (dapat URL otorisasi) -> buka browser -> poll status -> complete
    // (mode "code" diselesaikan manual dengan kode dari browser). Setelah
    // complete, server di-restart agar kredensial baru termuat.

    fun refreshOpenCodeIntegrations() = viewModelScope.launch {
        runCatching {
            val raw = repo.opencodeHttp("GET", "/api/integration", "", 30)
            val arr = dataArrayOf(raw) ?: return@runCatching
            val out = mutableListOf<OpenCodeIntegrationUi>()
            for (i in 0 until arr.length()) {
                val o = arr.optJSONObject(i) ?: continue
                val id = o.optString("id")
                if (id.isBlank()) continue
                var oauthMethod: String? = null
                val methods = o.optJSONArray("methods")
                if (methods != null) {
                    for (j in 0 until methods.length()) {
                        val m = methods.optJSONObject(j) ?: continue
                        if (m.optString("type") == "oauth" && oauthMethod == null) {
                            oauthMethod = m.optString("id").takeIf { it.isNotBlank() }
                        }
                    }
                }
                val conns = o.optJSONArray("connections")
                out.add(
                    OpenCodeIntegrationUi(
                        id = id,
                        name = o.optString("name").ifBlank { id },
                        connected = conns != null && conns.length() > 0,
                        oauthMethodId = oauthMethod,
                    ),
                )
            }
            _ocIntegrations.value = out
        }.onFailure { notify(it.message ?: "Gagal memuat integrasi OpenCode") }
    }

    fun beginOpenCodeOAuth(
        integrationId: String,
        methodId: String,
        openUrl: (String) -> Unit,
    ) = viewModelScope.launch {
        _ocOAuthStatus.value = "Memulai login browser…"
        runCatching {
            val enc = ArkaRepo.encodePathSegment(integrationId)
            val body = org.json.JSONObject()
                .put("methodID", methodId)
                .put("answer", org.json.JSONObject())
                .toString()
            val raw = repo.opencodeHttp("POST", "/api/integration/$enc/connect/oauth", body, 30)
            val root = org.json.JSONObject(raw)
            val o = root.optJSONObject("data") ?: root
            OpenCodeOAuthAttemptUi(
                attemptID = o.optString("attemptID"),
                url = o.optString("url"),
                instructions = o.optString("instructions"),
                mode = o.optString("mode").ifBlank { "auto" },
                integrationId = integrationId,
            )
        }.onSuccess { att ->
            if (att.attemptID.isBlank()) {
                _ocOAuthStatus.value = "Server tidak mengembalikan attempt OAuth"
                return@onSuccess
            }
            _ocOAuthAttempt.value = att
            _ocOAuthStatus.value = att.instructions.ifBlank {
                "Selesaikan login di browser yang terbuka…"
            }
            if (att.url.isNotBlank()) openUrl(att.url)
            if (att.mode != "code") pollOpenCodeOAuth(att)
        }.onFailure {
            _ocOAuthStatus.value = it.message ?: "Gagal memulai login OAuth"
        }
    }

    /** Selesaikan OAuth mode manual dengan kode dari browser. */
    fun completeOpenCodeOAuth(code: String) = viewModelScope.launch {
        val att = _ocOAuthAttempt.value ?: return@launch
        runCatching {
            val enc = ArkaRepo.encodePathSegment(att.integrationId)
            val body = org.json.JSONObject().put("code", code.trim()).toString()
            repo.opencodeHttp(
                "POST",
                "/api/integration/$enc/connect/oauth/${ArkaRepo.encodePathSegment(att.attemptID)}/complete",
                body,
                30,
            )
        }.onSuccess { pollOpenCodeOAuth(att) }
            .onFailure { _ocOAuthStatus.value = it.message ?: "Kode ditolak server" }
    }

    fun cancelOpenCodeOAuth() = viewModelScope.launch {
        val att = _ocOAuthAttempt.value
        if (att != null) {
            runCatching {
                val enc = ArkaRepo.encodePathSegment(att.integrationId)
                repo.opencodeHttp(
                    "DELETE",
                    "/api/integration/$enc/connect/oauth/${ArkaRepo.encodePathSegment(att.attemptID)}",
                    "",
                    15,
                )
            }
        }
        _ocOAuthAttempt.value = null
        _ocOAuthStatus.value = ""
    }

    private fun pollOpenCodeOAuth(att: OpenCodeOAuthAttemptUi) = viewModelScope.launch {
        val enc = ArkaRepo.encodePathSegment(att.integrationId)
        repeat(120) {
            delay(2_500)
            val st = runCatching {
                val raw = repo.opencodeHttp(
                    "GET",
                    "/api/integration/$enc/connect/oauth/${ArkaRepo.encodePathSegment(att.attemptID)}",
                    "",
                    15,
                )
                val root = org.json.JSONObject(raw)
                val o = root.optJSONObject("data") ?: root
                o.optString("status") to o.optString("message")
            }.getOrNull() ?: return@repeat
            when (st.first) {
                "complete" -> {
                    _ocOAuthStatus.value = "Login selesai. Memulai ulang server…"
                    runCatching { repo.opencodeStop() }
                    val oauthWs = currentWorkspace()
                    runCatching { repo.opencodeStart(oauthWs) }
                        .onSuccess { lastLaunchedOcWorkspace = oauthWs }
                    _ocOAuthAttempt.value = null
                    _ocOAuthStatus.value = "Login OpenCode selesai."
                    refreshOpenCodeIntegrations()
                    refreshOpenCode()
                    return@launch
                }
                "failed", "expired" -> {
                    _ocOAuthStatus.value = st.second.ifBlank { "Login OAuth gagal (${st.first})" }
                    _ocOAuthAttempt.value = null
                    return@launch
                }
                else -> _ocOAuthStatus.value = "Menunggu login di browser…"
            }
        }
        _ocOAuthStatus.value = "Login belum selesai. Buka dialog ini lagi untuk mencoba."
        _ocOAuthAttempt.value = null
    }

    private suspend fun createOpenCodeSessionInternal(
        mappingArkaId: String? = _currentSessionId.value,
    ): String {
        val raw = repo.opencodeHttp("POST", "/api/session", "{}", 30)
        val data = org.json.JSONObject(raw).optJSONObject("data")
        val id = data?.optString("id").orEmpty()
        if (id.isBlank()) throw IllegalStateException("Server tidak mengembalikan id sesi")
        // Pengguna bisa pindah sesi selagi POST berjalan: slot tampil dan
        // mapping hanya untuk sesi asal ([mappingArkaId], ditangkap
        // pemanggil), bukan sesi yang kebetulan tampil saat selesai.
        if (OcSessionRouting.shouldApplyOcWrite(mappingArkaId, _currentSessionId.value)) {
            _ocSessionId.value = id
            _ocMessages.value = emptyList()
        }
        _ocSessions.value = listOf(OpenCodeSessionUi(id = id, title = "Sesi baru")) +
            _ocSessions.value.filter { it.id != id }
        mappingArkaId?.let { arkaId -> persistOcSessionMapping(arkaId, id) }
        return id
    }

    private suspend fun fetchOpenCodeForm(sessionId: String): OpenCodeFormUi? {
        val raw = repo.opencodeHttp("GET", "/api/session/${ArkaRepo.encodePathSegment(sessionId)}/form", "", 10)
        // Null sah HANYA data:null / array kosong (tidak ada form).
        // Bentuk elemen rusak (fix round 2 / Minor-B) = throw supaya
        // poll mempertahankan kartu + ketikan form sebelumnya.
        val arr = pendingDataArrayOf(raw) ?: return null
        if (arr.length() == 0) return null
        val o = arr.optJSONObject(0)
        val fieldsArr = o?.optJSONArray("fields")
        OcPendingShape.malformedMessage(
            firstIsObject = o != null,
            idBlank = o?.optString("id").isNullOrBlank(),
            requiresFields = true,
            fieldsPresent = fieldsArr != null,
        )?.let { throw IllegalStateException(it) }
        val formObj = o!!
        val id = formObj.optString("id")
        val fieldsArray = fieldsArr!!
        val fields = mutableListOf<OpenCodeFormFieldUi>()
        for (j in 0 until fieldsArray.length()) {
            val f = fieldsArr.optJSONObject(j) ?: continue
            if (f.optBoolean("hidden")) continue
            val key = f.optString("key")
            if (key.isBlank()) continue
            val optsArr = f.optJSONArray("options")
            val options = mutableListOf<OpenCodeFormOptionUi>()
            if (optsArr != null) {
                for (k in 0 until optsArr.length()) {
                    val op = optsArr.optJSONObject(k) ?: continue
                    val v = op.optString("value")
                    if (v.isBlank()) continue
                    options.add(
                        OpenCodeFormOptionUi(
                            label = op.optString("label").ifBlank { v },
                            value = v,
                        ),
                    )
                }
            }
            fields.add(
                OpenCodeFormFieldUi(
                    key = key,
                    title = f.optString("title").ifBlank { f.optString("description") }
                        .ifBlank { key },
                    description = f.optString("description"),
                    type = f.optString("type").ifBlank { "string" },
                    options = options,
                    required = f.optBoolean("required"),
                ),
            )
        }
        if (fields.isEmpty()) return null
        return OpenCodeFormUi(id = id, sessionId = sessionId, fields = fields)
    }

    /** Jawab form question v2 yang sedang menunggu jawaban pengguna. */
    fun answerOpenCodeQuestion(answers: Map<String, List<String>>) =
        viewModelScope.launch {
            val form = _ocPendingQuestion.value ?: return@launch
            // Guard in-flight (fix round 1 / Minor-5): Jawab/Lewati
            // kedua selagi POST pertama berjalan kembali tanpa POST.
            // State submitting menonaktifkan kedua tombol di UI.
            val replyKey = "${form.sessionId}:${form.id}"
            if (replyKey in ocFormReplyInFlight) return@launch
            ocFormReplyInFlight.add(replyKey)
            _ocFormSubmittingKey.value = replyKey
            runCatching {
                // Nilai final dari [OcFormAnswers.buildValues] (AND-T6 /
                // M-5): field opsional tak terjawab diomit, tidak lagi
                // memfabricasi false/0/0.0. Skip dari UI mengirim map
                // kosong -> {"answer":{}} lewat jalur reply yang sama.
                val answer = org.json.JSONObject()
                for ((key, value) in OcFormAnswers.buildValues(form.fields, answers)) {
                    when (value) {
                        is List<*> -> answer.put(
                            key,
                            org.json.JSONArray(value.filterIsInstance<String>()),
                        )
                        is Boolean -> answer.put(key, value)
                        is Double -> answer.put(key, value)
                        is Long -> answer.put(key, value)
                        else -> answer.put(key, value.toString())
                    }
                }
                val body = org.json.JSONObject().put("answer", answer).toString()
                repo.opencodeHttp(
                    "POST",
                    "/api/session/${ArkaRepo.encodePathSegment(form.sessionId)}/form/${ArkaRepo.encodePathSegment(form.id)}/reply",
                    body,
                    30,
                )
            }.onSuccess {
                ocFormReplyInFlight.remove(replyKey)
                if (_ocFormSubmittingKey.value == replyKey) {
                    _ocFormSubmittingKey.value = null
                }
                // Sukses saja yang membersihkan (non-optimistic, lama);
                // catat di set answered supaya poll tertinggal tidak
                // menghidupkan lagi kartu ini (AND-T6 / M-4).
                answeredOcForms.add("${form.sessionId}:${form.id}")
                _ocPendingQuestion.value = null
            }
                .onFailure {
                    ocFormReplyInFlight.remove(replyKey)
                    if (_ocFormSubmittingKey.value == replyKey) {
                        _ocFormSubmittingKey.value = null
                    }
                    notify(it.message ?: "Gagal menjawab pertanyaan")
                }
        }

    /** Baca bytes lampiran SAF dengan batas 6 MiB per berkas. */
    private fun readAttachmentBytes(ref: AttachmentRef): ByteArray? {
        val uri = Uri.parse(ref.uri)
        val input = appContext.contentResolver.openInputStream(uri) ?: return null
        input.use {
            val out = java.io.ByteArrayOutputStream()
            val buf = ByteArray(64 * 1024)
            var total = 0L
            while (true) {
                val n = it.read(buf)
                if (n < 0) break
                total += n
                if (total > 6L * 1024 * 1024) return null
                out.write(buf, 0, n)
            }
            return out.toByteArray()
        }
    }

    private fun mimeForAttachment(ref: AttachmentRef): String {
        val uri = Uri.parse(ref.uri)
        appContext.contentResolver.getType(uri)?.let { return it }
        val ext = ref.name.substringAfterLast('.', "").lowercase()
        MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)?.let { return it }
        return when (ref.kind) {
            "image" -> "image/png"
            "video" -> "video/mp4"
            "audio" -> "audio/mpeg"
            "text" -> "text/plain"
            else -> "application/octet-stream"
        }
    }

    private suspend fun fetchOpenCodeMessages(sessionId: String): List<OpenCodeChatItem> {
        val raw = repo.opencodeHttp(
            "GET",
            "/api/session/${ArkaRepo.encodePathSegment(sessionId)}/message?limit=200&order=desc",
            "",
            30,
        )
        return parseOpenCodeMessages(raw)
    }

    private fun parseOpenCodeSessions(raw: String): List<OpenCodeSessionUi> {
        val arr = dataArrayOf(raw) ?: return emptyList()
        val saved = _settings.value
        _ocTitles.value = saved.entries
            .filter { it.key.startsWith("oc_title_") && it.value.isNotBlank() }
            .associate { it.key.removePrefix("oc_title_") to it.value }
        _ocHiddenIds.value = saved.entries
            .filter { it.key.startsWith("oc_hidden_") && it.value == "1" }
            .map { it.key.removePrefix("oc_hidden_") }
            .toSet()
        val out = mutableListOf<OpenCodeSessionUi>()
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            val id = o.optString("id")
            if (id.isBlank() || id in _ocHiddenIds.value) continue
            val title = _ocTitles.value[id] ?: o.optString("title")
            out.add(OpenCodeSessionUi(id = id, title = title))
        }
        return out
    }

    /** Ganti nama sesi OpenCode (override lokal, sama seperti Arkacode). */
    fun renameOpenCodeSession(sessionId: String, title: String) {
        val clean = title.trim().take(80)
        _ocTitles.value = if (clean.isEmpty()) {
            _ocTitles.value - sessionId
        } else {
            _ocTitles.value + (sessionId to clean)
        }
        _ocSessions.value = _ocSessions.value.map {
            if (it.id == sessionId) it.copy(title = clean) else it
        }
        updateSetting("oc_title_$sessionId", clean)
    }

    /** Sembunyikan sesi OpenCode dari daftar perangkat ini (bukan hapus server). */
    fun hideOpenCodeSession(sessionId: String) {
        _ocHiddenIds.value = _ocHiddenIds.value + sessionId
        updateSetting("oc_hidden_$sessionId", "1")
        if (_ocSessionId.value == sessionId) {
            _ocSessionId.value = null
            _ocMessages.value = emptyList()
            _currentSessionId.value?.let { arkaId ->
                if (_settings.value["oc_session_for_$arkaId"] == sessionId) {
                    persistOcSessionMapping(arkaId, "")
                }
            }
        }
        _ocSessions.value = _ocSessions.value.filter { it.id != sessionId }
    }

    private fun dataArrayOf(raw: String): org.json.JSONArray? {
        return try {
            org.json.JSONArray(raw)
        } catch (e: Exception) {
            org.json.JSONObject(raw).optJSONArray("data")
        }
    }

    /**
     * Array amplop v2 untuk fetcher kartu pending (fix round 1 /
     * Minor-6): amplop tidak ada / bentuk salah = throw (fetch gagal,
     * poll mempertahankan kartu + ketikan sebelumnya); `data: null`
     * eksplisit = pending kosong yang sah -> null seperti sebelumnya.
     * Array telanjang (tanpa amplop) tetap diterima seperti
     * [dataArrayOf].
     */
    private fun pendingDataArrayOf(raw: String): org.json.JSONArray? {
        try {
            return org.json.JSONArray(raw)
        } catch (e: Exception) {
            // Bukan array telanjang: lanjutkan sebagai amplop objek.
        }
        val root = org.json.JSONObject(raw)
        if (!root.has("data")) {
            throw IllegalStateException("Respons OpenCode tidak valid")
        }
        val data = root.opt("data")
        if (data == null || data == org.json.JSONObject.NULL) return null
        return data as? org.json.JSONArray
            ?: throw IllegalStateException("Respons OpenCode tidak valid")
    }

    private fun parseOpenCodeMessages(raw: String): List<OpenCodeChatItem> {
        // Fix round 1 / Minor-6: amplop TIDAK ADA / bentuk salah =
        // throw supaya poll menghitungnya sebagai kegagalan fetch dan
        // mempertahankan daftar sebelumnya. Riwayat kosong yang sah
        // adalah amplop hadir dengan data kosong ("[]" / {"data":[]})
        // -> daftar kosong di sini.
        val desc = dataArrayOf(raw)
            ?: throw IllegalStateException("Respons pesan OpenCode tidak valid")
        val out = mutableListOf<OpenCodeChatItem>()
        // Server mengembalikan terbaru dulu; balik ke urutan tampil (lama->baru).
        for (idx in desc.length() - 1 downTo 0) {
            val item = desc.optJSONObject(idx) ?: continue
            parseOpenCodeMessage(item)?.let { out.add(it) }
        }
        return out
    }

    private fun parseOpenCodeMessage(item: org.json.JSONObject): OpenCodeChatItem? {
        val info = item.optJSONObject("info") ?: item
        val id = info.optString("id").ifBlank { item.optString("id") }
        if (id.isBlank()) return null
        val kind = info.optString("type").ifBlank { info.optString("role") }
            .ifBlank { item.optString("type") }
        val parts = when {
            item.has("parts") -> item.optJSONArray("parts")
            item.has("content") -> item.optJSONArray("content")
            info.has("parts") -> info.optJSONArray("parts")
            else -> info.optJSONArray("content")
        }
        fun partTexts(type: String): List<String> {
            if (parts == null) return emptyList()
            val out = mutableListOf<String>()
            for (j in 0 until parts.length()) {
                val p = parts.optJSONObject(j) ?: continue
                if (p.optString("type") == type) {
                    p.optString("text").takeIf { it.isNotBlank() }?.let { out.add(it) }
                }
            }
            return out
        }
        return when (kind) {
            "user" -> {
                val text = info.optString("text")
                    .ifBlank { item.optString("text") }
                    .ifBlank { partTexts("text").joinToString("\n") }
                // Pesan file-saja: teks kosong tetapi ada part file — ikut
                // tampil (lampiran tanpa teks, AND-T6 / M-12) alih-alih
                // terbuang ke null. Nama file masuk daftar tools supaya
                // bubble menampilkannya.
                val fileLabels = mutableListOf<String>()
                var hasFilePart = false
                if (parts != null) {
                    for (j in 0 until parts.length()) {
                        val p = parts.optJSONObject(j) ?: continue
                        if (p.optString("type") == "file") {
                            hasFilePart = true
                            val name = p.optString("name")
                                .ifBlank { p.optString("filename") }
                                .ifBlank { p.optString("mime") }
                            if (name.isNotBlank()) fileLabels.add(name)
                        }
                    }
                }
                when {
                    text.isBlank() && !hasFilePart -> null
                    else -> OpenCodeChatItem(
                        id,
                        "user",
                        text,
                        if (hasFilePart && fileLabels.isEmpty()) listOf("lampiran") else fileLabels,
                    )
                }
            }
            "assistant" -> {
                val texts = partTexts("text")
                val tools = mutableListOf<String>()
                if (parts != null) {
                    for (j in 0 until parts.length()) {
                        val p = parts.optJSONObject(j) ?: continue
                        if (p.optString("type") == "tool") {
                            val st = p.optJSONObject("state")?.optString("status").orEmpty()
                            val nm = p.optString("name").ifBlank { "tool" }
                            tools.add(if (st.isBlank()) nm else "$nm ($st)")
                        }
                    }
                }
                val err = info.optJSONObject("error")?.optString("message").orEmpty()
                    .ifBlank { item.optJSONObject("error")?.optString("message").orEmpty() }
                val body = texts.joinToString("\n")
                when {
                    body.isNotBlank() || tools.isNotEmpty() ->
                        OpenCodeChatItem(id, "assistant", body, tools)
                    err.isNotBlank() -> OpenCodeChatItem(id, "assistant", "Error: $err", tools)
                    else -> null
                }
            }
            "synthetic", "system" -> {
                val text = info.optString("text").ifBlank { info.optString("description") }
                    .ifBlank { item.optString("text") }
                if (text.isBlank()) null else OpenCodeChatItem(id, "note", text)
            }
            else -> null
        }
    }

    private suspend fun fetchOpenCodeActive(): Set<String> {
        val raw = repo.opencodeHttp("GET", "/api/session/active", "", 10)
        val root = org.json.JSONObject(raw)
        val data: Any? = root.opt("data") ?: root
        val out = mutableSetOf<String>()
        when (data) {
            is org.json.JSONObject -> {
                val keys = data.keys()
                while (keys.hasNext()) {
                    val k = keys.next()
                    val type = data.optJSONObject(k)?.optString("type").orEmpty()
                    if (type.isEmpty() || type == "running" || type == "busy") out.add(k)
                }
            }
            is org.json.JSONArray -> {
                for (i in 0 until data.length()) {
                    val o = data.optJSONObject(i) ?: continue
                    val id = o.optString("id").ifBlank { o.optString("sessionID") }
                    val type = o.optString("type").ifBlank { o.optString("status") }
                    if (id.isNotBlank() && (type.isEmpty() || type == "running" || type == "busy")) {
                        out.add(id)
                    }
                }
            }
        }
        return out
    }

    private suspend fun fetchOpenCodePermission(sessionId: String): OpenCodePermissionUi? {
        val raw = repo.opencodeHttp("GET", "/api/session/${ArkaRepo.encodePathSegment(sessionId)}/permission", "", 10)
        // Null sah HANYA data:null / array kosong (tidak ada izin).
        // Bentuk elemen rusak (fix round 2 / Minor-B) = throw.
        val arr = pendingDataArrayOf(raw) ?: return null
        if (arr.length() == 0) return null
        val o = arr.optJSONObject(0)
        OcPendingShape.malformedMessage(
            firstIsObject = o != null,
            idBlank = o?.optString("id").isNullOrBlank(),
            requiresFields = false,
            fieldsPresent = true,
        )?.let { throw IllegalStateException(it) }
        val permObj = o!!
        val id = permObj.optString("id")
        val summary = buildString {
            permObj.optString("action").takeIf { it.isNotBlank() }?.let { append(it) }
            permObj.optString("tool").takeIf { it.isNotBlank() }?.let {
                if (isNotEmpty()) append(" ")
                append(it)
            }
            val rest = mutableListOf<String>()
            val keys = permObj.keys()
            while (keys.hasNext()) {
                val k = keys.next()
                if (k == "id") continue
                val v = permObj.opt(k).toString()
                if (v.length < 200) rest.add("$k=$v")
            }
            if (rest.isNotEmpty()) {
                if (isNotEmpty()) append(" · ")
                append(rest.joinToString(" ").take(280))
            }
        }.ifBlank { "Permintaan persetujuan" }
        return OpenCodePermissionUi(id = id, sessionId = sessionId, summary = summary)
    }

    /** Pasang Xvnc + XFCE (~ratusan MB). Output apt ditampilkan di kartu. */
    fun installDesktop() {
        // Gunakan AtomicBoolean untuk menghindari race condition
        if (!desktopAtomic.compareAndSet(false, true)) return
        _desktopBusy.value = true
        _desktopInstallLog.value = "Menyiapkan apt di Ubuntu…"
        viewModelScope.launch {
            try {
                val result = repo.installDesktop { chunk ->
                    val gabung = _desktopInstallLog.value + chunk
                    _desktopInstallLog.value = if (gabung.length > 6_000) {
                        gabung.takeLast(6_000)
                    } else {
                        gabung
                    }
                }
                result.onFailure { notify(it.message ?: "Gagal memasang desktop") }
                if (result.isSuccess) refreshDesktop()
            } finally {
                _desktopBusy.value = false
                desktopAtomic.set(false)
            }
        }
    }

    /** Nyalakan Xvnc + XFCE, lalu simpan sesinya untuk viewer. */
    fun startDesktop() {
        // Gunakan AtomicBoolean untuk menghindari race condition
        if (!desktopAtomic.compareAndSet(false, true)) return
        _desktopBusy.value = true
        viewModelScope.launch {
            try {
                // GPU VirGL (eksperimen) harus dinyalakan SEBELUM Xvnc,
                // supaya socket /tmp/.virgl_test sudah ada saat Mesa dimulai.
                if (settings.value["gpu_accel"] == "true") {
                    _gpuStatus.value = "Menyiapkan server VirGL…"
                    val gpu = runCatching { repo.gpuEnable() }
                    _gpuStatus.value = gpu.getOrElse { "Gagal VirGL: ${it.message}" }
                }
                val result = runCatching { repo.startDesktop() }
                result.onSuccess {
                    _desktopSession.value = it
                    refreshDesktop()
                }
                result.onFailure { notify(it.message ?: "Gagal menyalakan desktop") }
            } finally {
                _desktopBusy.value = false
                desktopAtomic.set(false)
            }
        }
    }

    fun stopDesktop() {
        if (desktopAtomic.get()) return  // Gunakan atomic flag untuk konsistensi
        disconnectDesktop()
        viewModelScope.launch {
            runCatching { repo.stopDesktop() }
                .onFailure { notify(it.message ?: "Gagal mematikan desktop") }
            if (settings.value["gpu_accel"] == "true") {
                runCatching { repo.gpuDisable() }
                _gpuStatus.value = "VirGL dimatikan."
            }
            _desktopSession.value = null
            refreshDesktop()
        }
    }

    fun connectDesktop(host: String, port: Int) {
        vncClient?.stop()
        _desktopFrame.value = null
        vncClient = VncClient(
            host,
            port,
            onFrame = { _desktopFrame.value = it },
            onState = { _desktopState.value = it },
        )
        vncClient?.start()
    }

    fun disconnectDesktop() {
        vncClient?.stop()
        vncClient = null
        _desktopFrame.value = null
        _desktopState.value = ""
    }

    /** Geser kursor tanpa menekan tombol. */
    fun desktopMove(x: Int, y: Int) {
        _desktopPointerCount.value += 1
        vncClient?.pointer(x, y, 0)
        viewModelScope.launch { runCatching { repo.desktopMouse(x, y, false) } }
    }

    /** Geser ke titik lalu klik kiri. */
    fun desktopClick(x: Int, y: Int) {
        _desktopPointerCount.value += 1
        vncClient?.pointer(x, y, 1)
        vncClient?.pointer(x, y, 0)
        viewModelScope.launch { runCatching { repo.desktopMouse(x, y, true) } }
    }
    /** Kirim tombol lewat xdotool di sesi X (sama seperti jalur mouse). */
    fun desktopKey(keysym: Int) {
        val name = when (keysym) {
            0xFF0D -> "Return"
            0xFF1B -> "Escape"
            0xFF08 -> "BackSpace"
            0xFF09 -> "Tab"
            0xFF51 -> "Left"
            0xFF53 -> "Right"
            0xFF52 -> "Up"
            0xFF54 -> "Down"
            else -> null
        } ?: return
        viewModelScope.launch { runCatching { repo.desktopKey(name) } }
    }

    /** Ketik teks lewat xdotool, bukan KeyEvent RFB yang tidak sampai. */
    fun desktopType(text: String) {
        if (text.isEmpty()) return
        viewModelScope.launch { runCatching { repo.desktopType(text) } }
    }

    override fun onCleared() {
        disconnectDesktop()
        super.onCleared()
    }

    fun installUbuntu() {
        if (_installProgress.value != null) return
        _installProgress.value = 0 to "Menyiapkan…"
        viewModelScope.launch {
            val result = repo.installUbuntu(
                onProgress = { percent, label ->
                    _installProgress.value = percent to label
                },
                // Output apt-get ikut ditampilkan di tab Terminal supaya
                // pengguna tahu prosesnya benar-benar berjalan. Instalasi
                // bukan milik satu percakapan, jadi masuk ke buffer lokal.
                onOutput = { chunk -> TerminalStore.append(LOCAL_OWNER, chunk) },
            )
            TerminalStore.flush(LOCAL_OWNER)
            _installProgress.value = null
            refreshDistro()
            result
                .onSuccess { notify("Ubuntu 24 siap dipakai.") }
                .onFailure { notify(it.message ?: "Pemasangan gagal") }
        }
    }

    fun cancelInstall() = viewModelScope.launch {
        repo.cancelInstall()
        _installProgress.value = null
    }

    fun runCommand(command: String) {
        val owner = _terminalOwner.value
        if (command.isBlank()) return
        if (TerminalStore.isRunning(owner)) return
        // Instalasi memegang TOOL_LOCK; kalau dibiarkan, perintah diam tanpa
        // output sampai instalasi selesai. Lebih baik ditolak dengan jelas.
        if (_installProgress.value != null) {
            notify("Ubuntu masih dipasang — tunggu sampai selesai.")
            return
        }
        // Eksekutor proot hanya satu (rootfs dipakai bersama). Sesi lain yang
        // kebetulan sedang menjalankan perintah tidak dibatalkan; perintah ini
        // antre di TOOL_LOCK dan diberi tahu sebabnya.
        TerminalStore.execOwner.value?.takeIf { it != owner }?.let { other ->
            val label = _sessions.value.firstOrNull { it.id == other }?.title
                ?: if (other == LOCAL_OWNER) null else other.take(8)
            if (label != null) notify("Menunggu perintah di \"$label\" selesai…")
        }
        TerminalStore.beginRun(owner)
        TerminalStore.append(owner, "\$ $command\n")
        // Folder kerja diambil sekarang, bukan setelah perintah antre: kalau
        // pengguna berpindah sesi selagi menunggu, perintah ini tetap harus
        // jalan di folder sesi tempat ia diketik.
        val workspace = currentWorkspace()
        viewModelScope.launch {
            try {
                _terminalHistory.value = runCatching { repo.pushTerminalHistory(command) }
                    .getOrDefault(_terminalHistory.value)
                // Terminal mengikuti workspace sesi yang sedang dibuka: file
                // yang dibuat di sini muncul di tab File sesi itu.
                repo.exec(command, workspace) { chunk ->
                    TerminalStore.append(owner, chunk)
                }
                // Perintah bisa membuat/menghapus file: segarkan tab File.
                refreshFiles(_currentDir.value)
            } catch (e: Exception) {
                // Job dibatalkan (Activity hancur): hentikan juga proses native
                // supaya TOOL_LOCK tidak terus dipegang oleh perintah yatim.
                runCatching { repo.cancelExec() }
                TerminalStore.append(owner, "${e.message}\n")
            } finally {
                TerminalStore.flush(owner)
                TerminalStore.endRun(owner)
            }
        }
    }

    fun stopCommand() = viewModelScope.launch {
        repo.cancelExec()
    }

    fun clearTerminal() {
        TerminalStore.clear(_terminalOwner.value)
    }

    fun clearTerminalHistory() = viewModelScope.launch {
        runCatching { repo.clearTerminalHistory() }
        _terminalHistory.value = emptyList()
    }

    /** Salin seluruh isi terminal sesi ini ke clipboard. */
    fun terminalText(): String = TerminalStore.text(_terminalOwner.value)

    fun runDiagnostic() = viewModelScope.launch {
        // Diagnostik milik sesi yang sedang dibuka, bukan buffer global, supaya
        // hasilnya tetap terlihat saat pengguna kembali ke sesi itu.
        val owner = _terminalOwner.value
        _diagnostic.value = "Menjalankan tes distro…"
        TerminalStore.append(owner, "\$ arka-diagnostic\n")
        runCatching { repo.diagnostic() }
            .onSuccess {
                _diagnostic.value = it
                TerminalStore.append(owner, "$it\n")
            }
            .onFailure {
                _diagnostic.value = it.message ?: "Tes distro gagal"
                TerminalStore.append(owner, "${it.message}\n")
            }
        TerminalStore.flush(owner)
    }

    // --------------------------------------------------------- settings

    fun updateSetting(key: String, value: String) = viewModelScope.launch {
        runCatching {
            repo.setSetting(key, value)
            _settings.value = mergePendingOcMappingMirrors(repo.settings())
        }.onFailure { notify(it.message ?: "Gagal menyimpan pengaturan") }
    }

    /** Muat prompt sistem bawaan (dipakai dialog Setelan → Agent). */
    fun loadDefaultSystemPrompt(onResult: (String) -> Unit) = viewModelScope.launch {
        onResult(runCatching { repo.defaultSystemPrompt() }.getOrDefault(""))
    }
}

/**
 * Keputusan routing sesi OpenCode yang murni (tanpa Android framework)
 * supaya bisa diuji di JVM. Dipakai [MainViewModel.onLocalProviderSessionShown]
 * untuk menurunkan ulang sesi OpenCode dari mapping persisten setiap
 * sesi lokal ditampilkan, dan untuk menggerbang tulis async (muat/poll)
 * berdasarkan sesi Arka yang menangkapnya.
 */
object OcSessionRouting {

    /**
     * Sesi OpenCode hasil penurunan untuk sesi Arka yang ditampilkan:
     * nilai mapping persisten yang dinormalkan (kosong/absen -> `null`,
     * artinya sesi ini belum punya percakapan OpenCode sendiri),
     * terlepas dari sesi yang sedang terpasang di slot global.
     */
    fun resolveShownOcSessionId(mapped: String?): String? =
        mapped?.takeIf { it.isNotBlank() }

    /**
     * Tulis hasil async hanya boleh diterapkan bila sesi yang menangkap
     * ([capturedArkaId]) masih sesi tampil saat ini. Konteks tanpa sesi
     * (`null == null`) tetap berlaku, sama seperti perilaku lama untuk
     * jalur tanpa sesi Arka berjalan.
     */
    fun shouldApplyOcWrite(capturedArkaId: String?, currentArkaId: String?): Boolean =
        capturedArkaId == currentArkaId

    /**
     * Gerbang hasil picker model. Tanpa [requireActiveChatProvider]
     * (pemanggil non-chat seperti dialog provider untuk provider mana pun)
     * hasil selalu diterapkan — perilaku lama. Dengan gerbang aktif (picker
     * chat), hasil hanya diterapkan kalau provider asal muat ([capturedPid])
     * masih provider efektif saat hasil tiba ([activePid]).
     */
    fun shouldApplyModelList(
        capturedPid: String?,
        activePid: String?,
        requireActiveChatProvider: Boolean = false,
    ): Boolean =
        !requireActiveChatProvider || (capturedPid != null && capturedPid == activePid)

    /**
     * Badan prompt OpenCode untuk [body]: kirim hanya lampiran memakai
     * fallback yang sama dengan desktop ("Lihat lampiran berikut.") —
     * diterapkan SEBELUM komposisi kutipan reply di pemanggil.
     */
    fun ocPromptBody(body: String): String =
        if (body.isEmpty()) "Lihat lampiran berikut." else body

    /**
     * Sesi induk untuk tag bertipe sub agent: potong di `":sub"` pertama
     * (`induk:subN` -> `induk`), sama seperti desktop dan
     * `cancel_session_waiters` di core. Tag biasa/kosong pulang apa adanya.
     */
    fun rootSessionId(tag: String): String = tag.substringBefore(":sub")
}

/**
 * Identitas turn OpenCode yang in-flight, murni supaya bisa diuji di JVM.
 *
 * Kuncinya pasangan (sesi Arka, sesi OpenCode yang dituju) — BUKAN sesi Arka
 * saja: di mode OpenCode pengguna "pindah sesi" lewat drawer OpenCode
 * sementara sesi Arka tetap, dan turn di sesi OpenCode lama tidak boleh
 * menyamar jadi tombol Stop / penolakan kirim di sesi OpenCode lain.
 * Sesi OpenCode `null` (turn baru yang ID-nya belum dibuat server) memakai
 * penanda [NO_OC_SESSION]; kunci di-rekey ke ID asli begitu ter-resolve.
 */
object OcTurnScope {

    const val NO_SESSION = "__no_session__"
    const val NO_OC_SESSION = "__pending__"

    fun arkaPart(arkaId: String?): String = arkaId ?: NO_SESSION

    /** Kunci turn untuk pasangan sesi Arka + sesi OpenCode yang dituju. */
    fun key(arkaId: String?, ocSessionId: String?): String =
        "${arkaPart(arkaId)}|${ocSessionId ?: NO_OC_SESSION}"

    fun arkaIdOf(key: String): String = key.substringBefore("|")

    fun ocSessionIdOf(key: String): String? =
        key.substringAfter("|").takeIf { it.isNotBlank() && it != NO_OC_SESSION }

    /** Turn yang terlihat di pasangan sesi Arka + sesi OpenCode ini sedang jalan. */
    fun isTurnFor(keys: Set<String>, arkaId: String?, ocSessionId: String?): Boolean =
        key(arkaId, ocSessionId) in keys

    /** Ada turn in-flight milik sesi Arka ini (di sesi OpenCode mana pun). */
    fun hasTurnForArka(keys: Set<String>, arkaId: String?): Boolean =
        keys.any { arkaIdOf(it) == arkaPart(arkaId) }

    /** Ada turn in-flight milik sesi Arka LAIN selain [excludeArkaId]. */
    fun hasTurnForOtherArka(keys: Set<String>, excludeArkaId: String?): Boolean =
        keys.any { arkaIdOf(it) != arkaPart(excludeArkaId) }
}

/**
 * Keputusan penerimaan kirim composer yang murni (tanpa Android framework)
 * supaya bisa diuji di JVM. Kirim diterima kalau ada teks non-blank ATAU
 * ada lampiran — lampiran-saja adalah kirim yang sah di jalur core maupun
 * OpenCode (lihat [MainViewModel.send] / [MainViewModel.sendOpenCodeChat]).
 */
object ComposerSend {

    fun shouldAcceptSend(body: String, attachmentCount: Int): Boolean =
        body.isNotBlank() || attachmentCount > 0
}

/**
 * Logika saran skill untuk ketikan `/` di composer (Android + OpenCode sama,
 * seperti desktop). Yang dilihat adalah kata TERAKHIR, bukan seluruh input —
 * jadi "tolong pakai /pdf" tetap memunculkan saran. Murni supaya bisa diuji
 * di JVM; keputusan tampil/tidak dan penggantian katanya di pemanggil.
 */
object SlashSkills {

    /** Awal kata terakhir: sesudah spasi/tab/newline terakhir, atau 0. */
    private fun lastTokenStart(input: String): Int =
        maxOf(input.lastIndexOf(' '), input.lastIndexOf('\t'), input.lastIndexOf('\n')) + 1

    /**
     * Query skill dari kata terakhir, tanpa `/`. Null bila kata terakhir
     * bukan kata `/…` (termasuk tepat sesudah spasi, mis. "/pdf " yang baru
     * dipilih) — saran tidak ditampilkan.
     */
    fun query(input: String): String? {
        val token = input.substring(lastTokenStart(input))
        return if (token.startsWith("/")) token.drop(1) else null
    }

    /** Skill yang cocok dengan query (case-insensitive contains); kosong bila bukan kata `/…`. */
    fun filter(skills: List<String>, input: String): List<String> {
        val q = query(input)?.lowercase() ?: return emptyList()
        return skills.filter { it.lowercase().contains(q) }
    }

    /**
     * Ganti kata `/…` terakhir dengan "/<skill> " supaya pengguna bisa
     * langsung mengetik argumen sesudahnya. Kata lain tidak disentuh.
     */
    fun apply(input: String, skill: String): String {
        val start = lastTokenStart(input)
        if (!input.substring(start).startsWith("/")) return input
        return input.substring(0, start) + "/$skill "
    }
}

/**
 * Keputusan terminal loop poll OpenCode yang murni (AND-T6 / I-9), dicerminkan
 * dari semantik desktop `poll_decision` (crates/arka-desktop ocengine.rs T6b)
 * — bukan kode desktopnya. Presedensi: cancel > deadline > fetch beruntun
 * (pesan lalu aktif, ambang [FETCH_FAIL_LIMIT]) > pending (Continue) >
 * never-active grace > idle-complete. Counter dirawat pemanggil: tiap fetch
 * sukses mereset counternya sendiri; poll berpending tidak menghitung
 * grace/idle (idle direset pemanggil selagi pending).
 */
object OcPollDecision {

    /** Kegagalan fetch beruntun sebelum turn dinyatakan gagal (desktop: 4). */
    const val FETCH_FAIL_LIMIT = 4

    /** Poll sukses tanpa sesi sebelum pernah aktif yang ditoleransi (desktop: 10). */
    const val NEVER_ACTIVE_GRACE_POLLS = 10

    /** Idle sukses beruntun sesudah pernah aktif untuk Complete (desktop: 2). */
    const val IDLE_COMPLETE_STREAK = 2

    const val DEADLINE_ERROR = "Turn OpenCode melewati batas waktu tanpa selesai dari server."
    const val MESSAGES_ERROR = "Gagal mengambil pesan OpenCode dari server secara beruntun."
    const val ACTIVE_ERROR = "Server OpenCode tidak terjangkau secara beruntun."
    const val NEVER_ACTIVE_ERROR = "Prompt OpenCode terkirim, tetapi turn tidak pernah mulai di server."

    enum class ErrKind { DEADLINE, MESSAGES_FETCH, ACTIVE_FETCH, NEVER_ACTIVE }

    sealed interface Decision {
        data object Continue : Decision
        data object Complete : Decision
        data object Cancelled : Decision
        data class Err(val kind: ErrKind, val message: String) : Decision
    }

    data class Inputs(
        val cancelled: Boolean,
        val deadlineExceeded: Boolean,
        val activeFails: Int,
        val messagesFails: Int,
        val sawActive: Boolean,
        val idleStreak: Int,
        val pollsSincePrompt: Int,
        val hasPending: Boolean,
    )

    fun decide(i: Inputs): Decision {
        if (i.cancelled) return Decision.Cancelled
        if (i.deadlineExceeded) {
            return Decision.Err(ErrKind.DEADLINE, DEADLINE_ERROR)
        }
        if (i.messagesFails >= FETCH_FAIL_LIMIT) {
            return Decision.Err(ErrKind.MESSAGES_FETCH, MESSAGES_ERROR)
        }
        if (i.activeFails >= FETCH_FAIL_LIMIT) {
            return Decision.Err(ErrKind.ACTIVE_FETCH, ACTIVE_ERROR)
        }
        if (i.hasPending) return Decision.Continue
        if (!i.sawActive) {
            return if (i.pollsSincePrompt >= NEVER_ACTIVE_GRACE_POLLS) {
                Decision.Err(ErrKind.NEVER_ACTIVE, NEVER_ACTIVE_ERROR)
            } else {
                Decision.Continue
            }
        }
        if (i.idleStreak >= IDLE_COMPLETE_STREAK) return Decision.Complete
        return Decision.Continue
    }
}

/**
 * Deteksi teks assistant baru satu turn terhadap baseline (AND-T6).
 * Poll loop memakai varian id (mirror desktop T3a-R1): baseline = semua id
 * dari fetch sukses pertama turn; fetch pertama hanya mendefinisikan
 * baseline. `askOpenCode` memakai varian peta id->teks: id baru ATAU teks
 * berubah dihitung baru.
 */
object OcTurnBaseline {

    /** Id semua pesan pada snapshot pertama yang sukses. */
    fun baselineIds(messages: List<OpenCodeChatItem>): Set<String> =
        messages.map { it.id }.toSet()

    fun hasNewAssistantText(baselineIds: Set<String>, messages: List<OpenCodeChatItem>): Boolean =
        messages.any { it.kind == "assistant" && it.text.isNotBlank() && it.id !in baselineIds }

    /** Teks assistant terbaru yang id-nya baru atau teksnya berubah vs [baseline]. */
    fun newAssistantText(
        baseline: Map<String, String>,
        messages: List<OpenCodeChatItem>,
    ): String? =
        messages.lastOrNull { m ->
            m.kind == "assistant" && m.text.isNotBlank() &&
                (m.id !in baseline || baseline[m.id] != m.text)
        }?.text
}

/**
 * Klasifikasi error HTTP OpenCode dari kontrak string Rust
 * `http_status_error` ("HTTP {status}: {snippet}", status tampilan reqwest
 * — arka-android opencode_engine.rs). Hanya 404 yang definitif; error
 * transport/kegagalan lain bukan 404.
 */
object OcHttpError {

    // Fix round 1 / Minor-1: kontrak Rust selalu MENGJAWAL pesan
    // ("HTTP {status}: {snippet}"), jadi hanya awalan yang sah.
    // `contains` akan cocok dengan isi snippet error non-404.
    fun isNotFound(message: String?): Boolean =
        message != null && message.startsWith("HTTP 404")
}

/**
 * Klasifikasi bentuk elemen pending OC (fix round 2 / Minor-B), murni
 * supaya teruji di JVM tanpa org.json Android: fetcher memanggil ini
 * sesudah memastikan amplop ada dan tidak kosong. Null = bentuk sah,
 * lanjutkan parse; string = pesan untuk IllegalStateException yang
 * dilempar fetcher (poll menghitungnya sebagai kegagalan fetch dan
 * mempertahankan kartu sebelumnya). Kasus null sah (tidak ada
 * pending) TIDAK lewat sini: `data: null` / array kosong ditangani
 * pemanggil sebelum klasifikasi ini.
 */
object OcPendingShape {

    const val INVALID_MESSAGE = "Respons OpenCode tidak valid"

    fun malformedMessage(
        firstIsObject: Boolean,
        idBlank: Boolean,
        requiresFields: Boolean,
        fieldsPresent: Boolean,
    ): String? = when {
        !firstIsObject -> INVALID_MESSAGE
        idBlank -> INVALID_MESSAGE
        requiresFields && !fieldsPresent -> INVALID_MESSAGE
        else -> null
    }
}

/**
 * Penundaan restart server beda-workspace selagi turn OpenCode lain
 * in-flight (AND-T6 / I-10), lapisan UX Kotlin di depan gerbang registry
 * Rust (AND-T1). [turnInFlight] harus sudah dibersihkan pemanggil dari
 * turn-nya sendiri (kirim mengecualikan pemiliknya sendiri).
 */
object OcWorkspaceDefer {

    /**
     * Workspace server efektif: status otoritatif bila terisi; fallback
     * workspace terakhir yang diluncurkan VM-side (status kosong bisa
     * berarti global "" maupun tak terlacak).
     */
    fun effectiveServerWorkspace(statusWorkspace: String, lastLaunched: String?): String? =
        statusWorkspace.takeIf { it.isNotBlank() } ?: lastLaunched

    fun shouldDefer(turnInFlight: Boolean, serverWorkspace: String?, desiredWorkspace: String): Boolean =
        turnInFlight && serverWorkspace != null && serverWorkspace != desiredWorkspace
}

/**
 * Predikat murni daftar scroll (AND-T6 / I-11, M-1, M-2) dari angka
 * layoutInfo LazyList: total item, indeks item terlihat terakhir, ujung
 * bawah item itu, dan ujung viewport (sesudah padding akhir dikurangi
 * pemanggil).
 */
object OcListScroll {

    fun isAtBottom(
        totalItems: Int,
        lastVisibleIndex: Int,
        lastVisibleItemEnd: Int,
        viewportEnd: Int,
    ): Boolean =
        totalItems > 0 && lastVisibleIndex == totalItems - 1 && lastVisibleItemEnd <= viewportEnd

    /** Indeks target scroll yang aman: -1 bila daftar kosong. */
    fun clampTarget(index: Int, totalItems: Int): Int =
        if (totalItems <= 0) -1 else index.coerceIn(0, totalItems - 1)
}

/**
 * Jawaban form OpenCode (AND-T6 / M-5): predikat terpenuhi untuk field
 * wajib dan pembangunan nilai final dengan omisi field opsional yang tak
 * terjawab (tidak memfabricasi false/0/0.0). Nilai [Any] hanya Boolean,
 * Double, Long, String, atau List<String>; pemanggil mengubahnya ke JSON.
 *
 * "Terjawab" per tipe ([isAnswered], untuk gerbang wajib):
 * - opsi (field ber-options, termasuk select/multiselect): ada label non-blank;
 * - boolean/number/integer tanpa opsi: label ter-parse sebagai tipenya;
 * - teks: label pertama non-blank.
 * Opsi bertipe boolean/number/integer memakai nilai opsi hasil mapping
 * label->value untuk parse.
 *
 * Omisi ([buildValues]): boolean/number/integer yang tak ter-parse dan
 * multiselect kosong dibuang; teks dimasukkan apa adanya bila kunci hadir
 * (string kosong hasil ketikan--lalu-dihapus adalah jawaban teks yang
 * dimasukkan), opsi tunggal dimasukkan bila ada pilihan.
 */
object OcFormAnswers {

    private fun mappedValues(
        field: OpenCodeFormFieldUi,
        labels: List<String>?,
    ): List<String> =
        labels.orEmpty().map { lbl ->
            field.options.firstOrNull { it.label == lbl }?.value ?: lbl
        }

    fun isAnswered(field: OpenCodeFormFieldUi, labels: List<String>?): Boolean {
        val values = mappedValues(field, labels)
        return when (field.type) {
            "boolean" -> values.firstOrNull()?.toBooleanStrictOrNull() != null
            // Non-finite ("NaN"/"Infinity") = belum terjawab (fix round
            // 1 / Minor-5): JSONObject.put(Double) menolaknya.
            "number" -> values.firstOrNull()?.toDoubleOrNull()?.isFinite() == true
            "integer" -> values.firstOrNull()?.toLongOrNull() != null
            else -> values.any { it.isNotBlank() }
        }
    }

    fun hasMissingRequired(
        fields: List<OpenCodeFormFieldUi>,
        answers: Map<String, List<String>>,
    ): Boolean =
        fields.any { it.required && !isAnswered(it, answers[it.key]) }

    fun buildValues(
        fields: List<OpenCodeFormFieldUi>,
        answers: Map<String, List<String>>,
    ): Map<String, Any> {
        val out = linkedMapOf<String, Any>()
        for (field in fields) {
            val labels = answers[field.key]
            val values = mappedValues(field, labels)
            when (field.type) {
                "multiselect" -> {
                    val picked = values.filter { it.isNotBlank() }
                    if (picked.isNotEmpty()) out[field.key] = picked
                }
                "boolean" ->
                    values.firstOrNull()?.toBooleanStrictOrNull()?.let { out[field.key] = it }
                "number" ->
                    values.firstOrNull()?.toDoubleOrNull()
                        ?.takeIf { it.isFinite() }
                        ?.let { out[field.key] = it }
                "integer" ->
                    values.firstOrNull()?.toLongOrNull()?.let { out[field.key] = it }
                else -> {
                    // Kunci hadir = pengguna berinteraksi (teks diketik opsi
                    // dipilih); teks kosong tetap jawaban teks. Tanpa kunci
                    // = tak terjawab -> omisi.
                    if (labels != null) {
                        values.firstOrNull()?.let { out[field.key] = it }
                    }
                }
            }
        }
        return out
    }
}

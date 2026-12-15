package com.arka.agent.core

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

/** Satu sesi chat. `messageCount` hanya terisi saat daftar sesi dimuat. */
@Serializable
data class Session(
    val id: String,
    val title: String,
    @SerialName("provider_id") val providerId: String? = null,
    val model: String? = null,
    @SerialName("created_at") val createdAt: Long = 0,
    @SerialName("updated_at") val updatedAt: Long = 0,
    /** Root workspace sesi ini; kosong = sesi lama yang memakai workspace global. */
    val workspace: String = "",
    @SerialName("message_count") val messageCount: Int = 0,
)

/** Satu pesan. [attachments] berisi JSON `[{path,kind}]` file workspace. */
@Serializable
data class Message(
    val id: String,
    @SerialName("session_id") val sessionId: String,
    /** `user` | `assistant` | `system` */
    val role: String,
    val content: String,
    val attachments: String = "[]",
    @SerialName("created_at") val createdAt: Long = 0,
    /** Id pesan yang dibalas (fitur reply seperti WhatsApp). */
    @SerialName("reply_to") val replyTo: String? = null,
    /**
     * Token yang dipakai provider untuk menghasilkan pesan ini.
     * 0 = tidak diketahui (pesan lama / provider tanpa metadata usage);
     * UI menyembunyikannya alih-alih menulis "0 token".
     */
    val tokens: Long = 0,
)

@Serializable
data class Provider(
    val id: String = "",
    val name: String = "",
    /** `openai` | `anthropic` */
    val kind: String = "openai",
    @SerialName("base_url") val baseUrl: String = "",
    @SerialName("api_key") val apiKey: String = "",
    /** Model utama yang dipakai chat kalau sesi tidak punya model. */
    val model: String = "",
    /** Semua model yang dipilih di tab Provider (ditampilkan di dropdown chat). */
    val models: List<String> = emptyList(),
    @SerialName("is_default") val isDefault: Boolean = false,
    @SerialName("created_at") val createdAt: Long = 0,
    /**
     * Kunci tersimpan tidak bisa dibuka Rust (mis. DPAPI mesin lain); `apiKey`
     * datang kosong dalam kasus itu. Rust hanya mengirim field ini saat `true`
     * (`skip_serializing_if` di sisi Rust), dan save berikutnya WAJIB
     * menyertakannya agar Rust mempertahankan ciphertext lama alih-alih
     * menimpanya dengan kunci kosong. Default `false` menjaga payload lama
     * (tanpa field ini) tetap bisa dibaca.
     */
    @SerialName("key_unreadable") val keyUnreadable: Boolean = false,
)

@Serializable
data class ProviderStats(
    val id: String = "",
    val total_tokens: Long = 0,
    val total_requests: Long = 0,
    val last_used_at: Long? = null,
)

/** Satu entri di tab File. [path] relatif terhadap workspace. */
@Serializable
data class FileInfo(
    val path: String = "",
    val name: String = "",
    @SerialName("is_dir") val isDir: Boolean = false,
    val size: Long = 0,
    val modified: Long = 0,
    /** `dir` | `text` | `image` | `video` | `pdf` | `binary` */
    val kind: String = "binary",
)

/**
 * Lampiran chat yang dipilih dari file manager perangkat lewat SAF.
 *
 * [uri] berupa `content://…` — file TIDAK disalin ke workspace (PRD: pilih
 * langsung dari file manager, jangan upload dulu). [kind] dihitung dari MIME
 * saat dipilih supaya bubble chat bisa menampilkan thumbnail yang benar.
 */
data class AttachmentRef(
    val uri: String,
    val name: String,
    val kind: String,
) {
    /** JSON yang disimpan di kolom `attachments` pesan. */
    fun toJson(): String =
        """{"path":${jsonStr(uri)},"kind":${jsonStr(kind)},"name":${jsonStr(name)}}"""

    private fun jsonStr(s: String) =
        "\"" + s.replace("\\", "\\\\").replace("\"", "\\\"") + "\""
}

/** Permintaan persetujuan aksi skill dari model ke pengguna. */
@Serializable
data class ApprovalRequest(
    val id: String = "",
    val action: String = "",
    val target: String = "",
    val detail: String = "",
    /** Tampilkan tombol "izinkan untuk sesi ini" (tool `run_command`). */
    val allowSession: Boolean = false,
    /**
     * Sesi asal persetujuan. Payload core (`onApproval`) tidak membawa sesi,
     * jadi field ini diisi `MainViewModel` dari closure `onApproval` (sama
     * seperti [QuestionRequest.sessionId]): satu proses bisa menjalankan
     * beberapa sesi sekaligus dan kartu harus jelas milik sesi mana.
     * Default `""` menjaga payload lama (tanpa field) tetap bisa dibaca.
     */
    val sessionId: String = "",
)

/** Lampiran file yang ikut ditampilkan pada kartu pertanyaan. */
@Serializable
data class FilePreview(
    val path: String = "",
    @SerialName("hostPath") val hostPath: String = "",
    val kind: String = "file",
    val name: String = "",
)

/** Pertanyaan pilihan ganda dari model ke pengguna. */
@Serializable
data class QuestionRequest(
    val id: String = "",
    val question: String = "",
    val options: List<String> = emptyList(),
    /** Kompatibel dengan versi lama: file pertama. */
    val file: FilePreview? = null,
    /** Daftar pratinjau file (maksimal 5). */
    val files: List<FilePreview> = emptyList(),
    /**
     * Sesi asal pertanyaan. Diisi `MainViewModel` dari closure `onQuestion`,
     * bukan oleh core: satu proses bisa menjalankan beberapa sesi sekaligus,
     * dan kartu harus menyebut sesi mana yang sedang bertanya.
     */
    val sessionId: String = "",
)

@Serializable
data class DistroStatus(
    val installed: Boolean = false,
    @SerialName("proot_available") val prootAvailable: Boolean = false,
    @SerialName("size_bytes") val sizeBytes: Long = 0,
    @SerialName("rootfs_path") val rootfsPath: String = "",
    val message: String = "",
)

@Serializable
data class DesktopStatus(
    val ubuntu: Boolean = false,
    @SerialName("vnc_installed") val vncInstalled: Boolean = false,
    @SerialName("xfce_installed") val xfceInstalled: Boolean = false,
    val running: Boolean = false,
    val host: String = "127.0.0.1",
    val port: Int = 5901,
    val width: Int = 1024,
    val height: Int = 640,
)

/** Status engine OpenCode (`opencode serve`) di dalam proot. */
@Serializable
data class OpenCodeEngineStatus(
    val installed: Boolean = false,
    val running: Boolean = false,
    val healthy: Boolean = false,
    val version: String? = null,
    val port: Int = 4096,
    /** Workspace host tempat server diluncurkan ("" = global). */
    val workspace: String = "",
    @SerialName("logTail") val logTail: String = "",
)

/**
 * ProviderId semu untuk engine OpenCode lokal.
 *
 * Bukan baris di tabel providers: engine-nya sendiri yang menyimpan
 * provider/model sesi. Sesi Arka yang provider_id-nya ini diarahkan ke
 * server lokal saat mengirim pesan (lihat MainViewModel.sendOpenCodeChat).
 */
const val OPENCODE_LOCAL_PROVIDER_ID = "__opencode_local__"

/** Hasil cek versi terbaru engine OpenCode dari registry npm. */
@Serializable
data class OpenCodeLatestStatus(
    val latest: String? = null,
    val installed: String? = null,
    val updateAvailable: Boolean = false,
)

/** Satu integrasi yang bisa dihubungkan di server OpenCode (login OAuth/key). */
data class OpenCodeIntegrationUi(
    val id: String,
    val name: String,
    val connected: Boolean = false,
    val oauthMethodId: String? = null,
)

/** Satu model dari server OpenCode, bentuk entri dropdown: providerID/modelID. */
data class OpenCodeModelUi(
    val id: String,
    val providerID: String,
    val name: String = id,
) {
    val entry: String get() = "$providerID/$id"
}

/** Attempt OAuth yang sedang berjalan di server OpenCode. */
data class OpenCodeOAuthAttemptUi(
    val attemptID: String,
    val url: String = "",
    val instructions: String = "",
    val mode: String = "auto",
    val integrationId: String = "",
)

/** Satu field form pertanyaan (question tool v2) dari server OpenCode. */
data class OpenCodeFormOptionUi(
    val label: String,
    val value: String,
)

data class OpenCodeFormFieldUi(
    val key: String,
    val title: String,
    val description: String = "",
    val type: String = "string",
    val options: List<OpenCodeFormOptionUi> = emptyList(),
    val required: Boolean = false,
)

/** Form pertanyaan yang menunggu jawaban pengguna di sesi OpenCode. */
data class OpenCodeFormUi(
    val id: String,
    val sessionId: String,
    val fields: List<OpenCodeFormFieldUi>,
)

/** Satu sesi di server OpenCode lokal (panel chat engine). */
data class OpenCodeSessionUi(
    val id: String,
    val title: String = "",
)

/** Satu pesan di panel chat OpenCode: user/assistant/note + ringkasan tool. */
data class OpenCodeChatItem(
    val id: String,
    val kind: String,
    val text: String,
    val tools: List<String> = emptyList(),
)

/** Permintaan izin generatif yang menunggu jawaban pengguna. */
data class OpenCodePermissionUi(
    val id: String,
    val sessionId: String,
    val summary: String,
)

@Serializable
data class DesktopSession(
    val port: Int = 5901,
    val width: Int = 1024,
    val height: Int = 640,
    val gpu: String = "",
)

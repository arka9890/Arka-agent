package com.arka.agent.core

import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.OpenableColumns
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import java.io.File
import java.io.FileOutputStream
import java.util.UUID

/**
 * Satu-satunya pintu ke [Arka]: membungkus panggilan native dengan
 * `Dispatchers.IO` dan mengubah JSON menjadi model.
 *
 * UI tidak pernah memanggil [Arka] langsung supaya tidak ada operasi berat
 * yang tidak sengaja berjalan di main thread.
 */
class ArkaRepo(private val context: Context) {

    companion object {
        private val json = Json {
            ignoreUnknownKeys = true
            encodeDefaults = true
        }

        /** Ukuran maksimum file yang boleh diimpor ke workspace (50 MB). */
        private const val MAX_IMPORT_BYTES = 50L * 1024 * 1024

        /**
         * Bersihkan nama tampil dari provider (AND-T7 / S-9) menjadi satu
         * nama berkas aman untuk dipakai sebagai komponen path tunggal.
         *
         * Semantik: ambil komponen terakhir setelah `/` maupun `\`, buang
         * karakter kontrol, lalu ulangi {trim; buang titik di depan}
         * sampai stabil (supaya pola campur titik-spasi seperti
         * `. .hidden` ikut bersih), baru strip titik/spasi ujung dan
         * trim akhir. Hasil kosong (input null/kosong/blank,
         * hanya kontrol, atau hanya titik seperti `.`/`..`) jatuh ke
         * `"file"`. Jadi: `../evil.txt` -> `evil.txt`, `/abs/path.txt`
         * -> `path.txt`, `..\win.txt` -> `win.txt`, `.hidden` -> `hidden`,
         * `normal name.pdf` tetap. Nama fallback lama `berkas-<millis>`
         * untuk query tanpa nama tidak terpengaruh (lolos apa adanya).
         */
        fun sanitizeDisplayName(raw: String?): String {
            val lastComponent = raw
                ?.substringAfterLast('/')
                ?.substringAfterLast('\\')
                .orEmpty()
            var cleaned = lastComponent.filter { it.code >= 0x20 && it.code != 0x7F }
            // Trim dan strip titik-depan harus berselang-seling sampai
            // stabil: satu trimStart('.') berhenti di spasi pada pola
            // ". .hidden", menyisakan titik depan (fix round 1 / M-5).
            while (true) {
                val before = cleaned
                cleaned = cleaned.trim().trimStart('.')
                if (cleaned == before) break
            }
            cleaned = cleaned
                .trimEnd('.', ' ')
                .trim()
            return cleaned.ifEmpty { "file" }
        }

        /**
         * Percent-encode satu segmen path URL (AND-T7 / B-M13): hanya
         * unreserved RFC 3986 (`A-Z a-z 0-9 - . _ ~`) yang lolos; sisanya
         * `%XX` dari byte UTF-8. BUKAN form encoding — spasi menjadi
         * `%20` (bukan `+` seperti `URLEncoder`), `/` menjadi `%2F`
         * supaya id tidak bisa menyusup sebagai segmen tambahan.
         */
        fun encodePathSegment(segment: String): String {
            val hex = "0123456789ABCDEF"
            val out = StringBuilder(segment.length)
            for (byte in segment.toByteArray(Charsets.UTF_8)) {
                val b = byte.toInt() and 0xFF
                val c = b.toChar()
                val unreserved = c in 'A'..'Z' || c in 'a'..'z' || c in '0'..'9' ||
                    c == '-' || c == '.' || c == '_' || c == '~'
                if (unreserved) {
                    out.append(c)
                } else {
                    out.append('%')
                    out.append(hex[b shr 4])
                    out.append(hex[b and 0x0F])
                }
            }
            return out.toString()
        }
    }

    private val appContext = context.applicationContext

    // ------------------------------------------------------------- sesi

    suspend fun sessions(): List<Session> = io {
        json.decodeFromString(Arka.sessionsJson())
    }

    suspend fun createSession(title: String, providerId: String?, model: String?, workspace: String = ""): Session = io {
        json.decodeFromString(
            Arka.createSession(title, providerId.orEmpty(), model.orEmpty(), workspace),
        )
    }

    suspend fun renameSession(id: String, title: String) = io { Arka.renameSession(id, title) }

    suspend fun deleteSession(id: String) = io { Arka.deleteSession(id) }

    suspend fun messages(sessionId: String): List<Message> = io {
        json.decodeFromString(Arka.messagesJson(sessionId))
    }

    suspend fun addMessage(
        sessionId: String,
        role: String,
        content: String,
        attachments: String = "[]",
    ): Message = io {
        json.decodeFromString(Arka.addMessage(sessionId, role, content, attachments))
    }

    suspend fun addMessageReply(
        sessionId: String,
        role: String,
        content: String,
        attachments: String = "[]",
        replyTo: String? = null,
    ): Message = io {
        json.decodeFromString(
            Arka.addMessageReply(
                sessionId, role, content, attachments,
                replyTo ?: "",
            ),
        )
    }

    suspend fun message(id: String): Message? = io {
        val raw = Arka.messageJson(id)
        if (raw == "null") null else json.decodeFromString(raw)
    }

    suspend fun autotitle(sessionId: String, text: String) =
        io { Arka.autotitleSession(sessionId, text) }

    suspend fun setSessionModel(sessionId: String, providerId: String?, model: String?) =
        io { Arka.setSessionModel(sessionId, providerId.orEmpty(), model.orEmpty()) }

    /**
     * Ringkas riwayat sesi sekarang (manual). Mengembalikan teks ringkasan
     * yang baru disimpan; string kosong kalau provider tidak mengirim teks.
     */
    suspend fun compactSession(sessionId: String): String = io {
        val raw = Arka.compactSession(sessionId)
        runCatching {
            json.parseToJsonElement(raw).jsonObject["summary"]?.jsonPrimitive?.content.orEmpty()
        }.getOrDefault("")
    }

    // --------------------------------------------------------- provider

    suspend fun providers(): List<Provider> = io {
        json.decodeFromString(Arka.providersJson())
    }

    suspend fun saveProvider(provider: Provider): Provider = io {
        // Serializer + encodeDefaults menyertakan `key_unreadable` apa adanya:
        // saat true Rust mempertahankan ciphertext lama (jangan pernah
        // membangun JSON manual di sini tanpa field itu).
        json.decodeFromString(Arka.saveProvider(json.encodeToString(Provider.serializer(), provider)))
    }

    suspend fun deleteProvider(id: String) = io { Arka.deleteProvider(id) }

    suspend fun setDefaultProvider(id: String) = io { Arka.setDefaultProvider(id) }

    suspend fun testProvider(provider: Provider): String = io {
        Arka.testProvider(json.encodeToString(Provider.serializer(), provider))
    }

    /** Daftar model lokal (instan, tanpa network). */
    suspend fun models(providerId: String): List<String> = io {
        json.decodeFromString(Arka.modelsJson(providerId))
    }

    /** Cek model dari server saat tombol refresh ditekan. */
    suspend fun refreshModels(providerId: String): List<String> = io {
        json.decodeFromString(Arka.refreshModels(providerId))
    }

    /** Statistik penggunaan semua provider (id, total_tokens, total_requests, last_used_at). */
    suspend fun providerStats(): List<ProviderStats> = io {
        json.decodeFromString(Arka.providerStatsJson())
    }

    // --------------------------------------------------------------- AI

    /**
     * Kirim percakapan; [onDelta] dipanggil untuk tiap potongan jawaban.
     *
     * Native memanggil callback dari thread latar, jadi di sini hasilnya
     * diteruskan apa adanya — pemanggil (ViewModel) yang memindahkan ke
     * main thread.
     */
    suspend fun chat(
        sessionId: String,
        providerId: String?,
        model: String?,
        history: List<Message>,
        /** Root workspace sesi ini; kosong = workspace global (sesi lama). */
        workspace: String = "",
        onDelta: (String) -> Unit,
        onToolStart: (String) -> Unit = {},
        onTool: (String, String) -> Unit = { _, _ -> },
        onOutput: (String) -> Unit = {},
        onApproval: (ApprovalRequest) -> Unit = {},
        onQuestion: (QuestionRequest) -> Unit = {},
        onProgress: (Int, String) -> Unit = { _, _ -> },
    ): Result<String> = io {
        runCatching {
            val payload = json.encodeToString(
                kotlinx.serialization.builtins.ListSerializer(Message.serializer()),
                history,
            )
            var error: String? = null
            val id = Arka.chatStream(
                sessionId,
                providerId.orEmpty(),
                model.orEmpty(),
                payload,
                workspace,
                object : Arka.ChatCallback {
                    override fun onDelta(text: String) = onDelta(text)
                    override fun onDone(fullText: String) {}
                    override fun onError(message: String) {
                        error = message
                    }
                    override fun onToolStart(label: String) = onToolStart(label)
                    override fun onTool(command: String, output: String) = onTool(command, output)
                    override fun onOutput(text: String) = onOutput(text)
                    override fun onApproval(requestJson: String) = onApproval(
                        json.decodeFromString(requestJson)
                    )
                    override fun onQuestion(requestJson: String) = onQuestion(
                        json.decodeFromString(requestJson)
                    )
                    override fun onProgress(percent: Int, label: String) = onProgress(percent, label)
                },
            )
            error?.let { throw IllegalStateException(it) }
            id
        }
    }

    suspend fun cancelChat(sessionId: String) = io { Arka.cancelChat(sessionId) }

    suspend fun resolveApproval(id: String, approved: Boolean) = io {
        Arka.resolveApproval(id, approved)
    }

    /** Jawab kartu persetujuan dengan tingkat izin (1 sekali, 2 sesi ini). */
    suspend fun resolveApprovalChoice(id: String, choice: Int) = io {
        Arka.resolveApprovalChoice(id, choice)
    }

    suspend fun answerQuestion(id: String, choice: Int) = io {
        Arka.answerQuestion(id, choice)
    }

    // ------------------------------------------------------------ file
    //
    // Semua fungsi berkas menerima [workspace]: akar workspace sesi yang
    // sedang dibuka (path host absolut, lihat [Session.workspace]). Kosong =
    // workspace global, dipakai sesi lama yang belum punya folder sendiri.
    //
    // Sebelumnya fungsi-fungsi ini selalu membaca workspace global, sehingga
    // file yang dibuat model (yang berjalan di folder sesi) tidak pernah
    // muncul di tab File. Sekarang keduanya menunjuk folder yang sama.

    /**
     * Akar workspace untuk string [workspace] dari [Session].
     *
     * Harus sama persis dengan yang dipakai native: `arka_core::paths` memakai
     * `<filesDir>/workspace` untuk workspace global, dan Kotlin memakai
     * `<filesDir>/sessions/<uuid>` untuk workspace sesi. Kalau aturan ini
     * berbeda, preview gambar dan ekspor ke Download akan mencari file di
     * folder yang salah walau daftar file sudah benar.
     */
    fun workspaceRoot(workspace: String): File =
        if (workspace.isBlank()) File(appContext.filesDir, "workspace") else File(workspace)

    suspend fun files(workspace: String, path: String): List<FileInfo> = io {
        json.decodeFromString(Arka.filesJson(workspace, path))
    }

    /**
     * Baca isi file teks.
     *
     * [path] bisa berupa path relatif workspace ATAU URI SAF `content://`
     * (lampiran chat tidak disalin ke workspace, jadi dibaca langsung dari
     * penyedia dokumen perangkat).
     *
     * Kedua cabang terbatas karena semua pemanggil bersifat pratinjau/
     * konteks model, bukan konsumsi penuh: cabang SAF membaca maksimal
     * 64 KB lalu memotong 20.000 karakter; cabang native dibatasi di
     * lapisan JNI Rust — `read_text_at` menolak file > 2 MiB dan JNI
     * memotong hasilnya ke prefiks 1 MiB (AND-T7 / S-4).
     */
    suspend fun readText(workspace: String, path: String): String = io {
        if (path.startsWith("content://")) readUriText(path) else Arka.readText(workspace, path)
    }

    /** Baca maksimal 64 KB pertama dari URI SAF (cukup untuk konteks model). */
    private fun readUriText(uri: String): String {
        val stream = appContext.contentResolver.openInputStream(Uri.parse(uri))
            ?: throw IllegalStateException("File tidak bisa dibaca")
        val text: String = stream.use { input ->
            val buf = java.io.ByteArrayOutputStream()
            val tmp = ByteArray(8192)
            while (buf.size() < 64 * 1024) {
                val n = input.read(tmp)
                if (n <= 0) break
                buf.write(tmp, 0, n)
            }
            buf.toString("UTF-8")
        }
        return text.take(20_000)
    }

    /**
     * Info satu file dari URI SAF: nama, ukuran, dan jenis dari MIME.
     *
     * Dipakai saat user memilih lampiran dan saat lampiran diketuk untuk
     * pratinjau — path `content://` tidak bisa distat lewat native workspace.
     */
    suspend fun statUri(uri: String): FileInfo = io { statUriSync(uri) }

    /**
     * Ukuran berkas SAF apa adanya dari `OpenableColumns.SIZE`
     * (-1 = tidak diketahui provider). Berbeda dari [statUriSync] yang
     * memaksa ukuran tak dikenal menjadi 0 untuk tampilan; gerbang
     * agregat lampiran butuh membedakan "0 byte" dari "tidak tahu".
     */
    suspend fun uriSizeBytes(uri: String): Long = io {
        appContext.contentResolver.query(
            Uri.parse(uri), arrayOf(OpenableColumns.SIZE), null, null, null,
        )?.use { cursor ->
            if (cursor.moveToFirst() && !cursor.isNull(0)) cursor.getLong(0) else -1L
        } ?: -1L
    }

    /** Versi sinkron dari [statUri]; hanya dipanggil dari dalam [io]. */
    private fun statUriSync(uri: String): FileInfo {
        val u = Uri.parse(uri)
        val resolver = appContext.contentResolver
        var name = u.lastPathSegment?.substringAfterLast('/') ?: "berkas"
        var size = -1L
        resolver.query(u, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)
            ?.use { c ->
                if (c.moveToFirst()) {
                    val di = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (di >= 0 && !c.isNull(di)) name = c.getString(di)
                    val si = c.getColumnIndex(OpenableColumns.SIZE)
                    if (si >= 0 && !c.isNull(si)) size = c.getLong(si)
                }
            }
        val mime = resolver.getType(u).orEmpty()
        return FileInfo(
            path = uri,
            name = name,
            isDir = false,
            size = size.coerceAtLeast(0),
            modified = 0,
            kind = kindOf(mime, name),
        )
    }

    /**
     * Salin isi URI SAF ke folder Download publik.
     *
     * Sama seperti [exportToDownloads] memakai MediaStore (tanpa izin sejak
     * Android 10) — hanya sumbernya stream SAF, bukan file workspace.
     */
    suspend fun exportUriToDownloads(uri: String): String = io {
        val src = appContext.contentResolver.openInputStream(Uri.parse(uri))
            ?: throw IllegalStateException("File tidak bisa dibaca")
        val name = sanitizeDisplayName(statUriSync(uri).name)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val values = android.content.ContentValues().apply {
                put(android.provider.MediaStore.MediaColumns.DISPLAY_NAME, name)
                put(android.provider.MediaStore.MediaColumns.MIME_TYPE, mimeOf(name))
                put(
                    android.provider.MediaStore.MediaColumns.RELATIVE_PATH,
                    Environment.DIRECTORY_DOWNLOADS,
                )
            }
            val target = appContext.contentResolver.insert(
                android.provider.MediaStore.Downloads.EXTERNAL_CONTENT_URI,
                values,
            ) ?: throw IllegalStateException("Gagal membuat file di Download")
            src.use { input ->
                appContext.contentResolver.openOutputStream(target)?.use { out ->
                    input.copyTo(out)
                } ?: throw IllegalStateException("Gagal menulis ke Download")
            }
        } else {
            val dir = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
            dir.mkdirs()
            val target = File(dir, name)
            src.use { input -> FileOutputStream(target).use { input.copyTo(it) } }
        }
        "Tersimpan di Download/$name"
    }

    /** Jenis konten lampiran SAF dari MIME + nama berkas. */
    private fun kindOf(mime: String, name: String): String = when {
        mime.startsWith("image/") -> "image"
        mime.startsWith("video/") -> "video"
        mime == "application/pdf" -> "pdf"
        mime.startsWith("text/") ||
            mime == "application/json" ||
            mime == "application/xml" ||
            mime.endsWith("+json") -> "text"
        else -> when (name.substringAfterLast('.', "").lowercase()) {
            "png", "jpg", "jpeg", "gif", "webp", "bmp" -> "image"
            "mp4", "mkv", "webm", "3gp" -> "video"
            "pdf" -> "pdf"
            "txt", "md", "log", "json", "xml", "csv", "py", "kt", "rs", "sh", "java", "js", "html", "css", "yml", "yaml", "toml" -> "text"
            else -> "binary"
        }
    }

    suspend fun fileStat(workspace: String, path: String): FileInfo = io {
        json.decodeFromString(Arka.fileStat(workspace, path))
    }

    suspend fun deleteFile(workspace: String, path: String) = io {
        Arka.deleteFile(workspace, path)
    }

    suspend fun mkdir(workspace: String, path: String) = io { Arka.mkdir(workspace, path) }

    suspend fun renameFile(workspace: String, from: String, to: String) = io {
        Arka.renameFile(workspace, from, to)
    }

    /** Ukuran total isi workspace [workspace] (kosong = global). */
    suspend fun workspaceSize(workspace: String): Long = io { Arka.workspaceSize(workspace) }

    /**
     * Salin file yang dipilih user (SAF) ke workspace.
     *
     * Ukuran dibaca dari `OpenableColumns` lebih dulu sebagai penolakan
     * cepat; bila provider tidak mengisi `SIZE` (-1), isi tetap dibatasi
     * saat streaming: salinan manual per 8 KB menghitung byte dan abort
     * begitu melewati [MAX_IMPORT_BYTES] yang sama — batas lama lolos
     * untuk ukuran tak dikenal, lalu `readBytes()` menelan seluruh file
     * ke RAM (AND-T7 / I-13). Salinan ditulis ke berkas temp saudara
     * (`<nama>.tmp-part`) dan baru di-rename ke tujuan sesudah sukses,
     * jadi kegagalan di tengah jalan tidak pernah menimpa salinan lama
     * yang baik — abort hanya menghapus file temp (fix round 1 / M-3).
     * Abort melempar [IllegalArgumentException] yang sama dengan
     * pra-cek, sehingga notify pemanggil tidak berubah. Nama tujuan
     * selalu [sanitizeDisplayName] (S-9) dan hasil kanonik tujuan
     * maupun temp wajib di dalam root workspace (pengganti validasi
     * `resolve_at` native yang dulu menjaga jalur `writeBytes`).
     */
    suspend fun importFromUri(uri: Uri, workspace: String, dir: String = ""): FileInfo = io {
        val resolver = appContext.contentResolver
        val rawName = resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
            ?.use { cursor ->
                if (cursor.moveToFirst()) cursor.getString(0) else null
            }
            ?: "berkas-${System.currentTimeMillis()}"
        val name = sanitizeDisplayName(rawName)

        val size = resolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)
            ?.use { cursor ->
                if (cursor.moveToFirst() && !cursor.isNull(0)) cursor.getLong(0) else -1L
            } ?: -1L
        if (size > MAX_IMPORT_BYTES) {
            throw IllegalArgumentException(
                "File terlalu besar (${size / 1024 / 1024} MB). Maksimum 50 MB.",
            )
        }

        val input = resolver.openInputStream(uri)
            ?: throw IllegalStateException("File tidak bisa dibaca")
        val rel = if (dir.isBlank()) name else "$dir/$name"
        val root = workspaceRoot(workspace)
        val dest = File(root, rel)
        // Saudara temp di folder yang sama supaya rename selalu satu
        // filesystem (M-3): tujuan lama tidak disentuh sampai salinan
        // baru terbukti utuh.
        val tempDest = File(root, "$rel.tmp-part")
        var total = 0L
        try {
            input.use { ins ->
                // rootCanonical dihitung DI DALAM use{} (fix round 2 /
                // N-1): canonicalFile yang throw sesudah stream dibuka
                // tidak boleh membocorkan input.
                val rootCanonical = root.canonicalFile
                fun insideWorkspace(file: File): Boolean {
                    val path = file.canonicalFile.path
                    return path == rootCanonical.path ||
                        path.startsWith(rootCanonical.path + File.separator)
                }
                if (!insideWorkspace(dest) || !insideWorkspace(tempDest)) {
                    throw IllegalArgumentException("Path tidak boleh keluar dari workspace")
                }
                tempDest.parentFile?.mkdirs()
                FileOutputStream(tempDest).use { out ->
                    val buf = ByteArray(8192)
                    while (true) {
                        val n = ins.read(buf)
                        if (n < 0) break
                        total += n
                        if (total > MAX_IMPORT_BYTES) {
                            throw IllegalArgumentException(
                                "File terlalu besar (${total / 1024 / 1024} MB). Maksimum 50 MB.",
                            )
                        }
                        out.write(buf, 0, n)
                    }
                }
            }
            if (!tempDest.renameTo(dest)) {
                tempDest.delete()
                throw IllegalStateException("File tidak bisa dipindahkan")
            }
        } catch (e: Exception) {
            // Hanya temp yang dibersihkan; dest lama tetap apa adanya.
            tempDest.delete()
            throw e
        }
        FileInfo(
            path = rel,
            name = name,
            isDir = false,
            size = dest.length(),
            modified = dest.lastModified(),
            kind = kindOf(resolver.getType(uri).orEmpty(), name),
        )
    }

    /**
     * Salin file workspace ke folder Download publik supaya bisa dibuka
     * aplikasi lain. Sejak Android 10 memakai MediaStore (tanpa izin).
     */
    suspend fun exportToDownloads(workspace: String, path: String): String = io {
        val source = File(workspaceRoot(workspace), path)
        if (!source.isFile) throw IllegalStateException("File tidak ditemukan")
        val name = sanitizeDisplayName(source.name)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val values = android.content.ContentValues().apply {
                put(android.provider.MediaStore.MediaColumns.DISPLAY_NAME, name)
                put(android.provider.MediaStore.MediaColumns.MIME_TYPE, mimeOf(name))
                put(
                    android.provider.MediaStore.MediaColumns.RELATIVE_PATH,
                    Environment.DIRECTORY_DOWNLOADS,
                )
            }
            val uri = appContext.contentResolver.insert(
                android.provider.MediaStore.Downloads.EXTERNAL_CONTENT_URI,
                values,
            ) ?: throw IllegalStateException("Gagal membuat file di Download")
            appContext.contentResolver.openOutputStream(uri)?.use { out ->
                source.inputStream().use { it.copyTo(out) }
            } ?: throw IllegalStateException("Gagal menulis ke Download")
            "Tersimpan di Download/$name"
        } else {
            val dir = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
            dir.mkdirs()
            val target = File(dir, name)
            source.inputStream().use { input ->
                FileOutputStream(target).use { input.copyTo(it) }
            }
            "Tersimpan di ${target.absolutePath}"
        }
    }

    /** Path host file workspace (untuk preview gambar/video/PDF). */
    fun workspaceFile(workspace: String, path: String): File =
        File(workspaceRoot(workspace), path)

    /**
     * Buat folder workspace baru untuk satu sesi dan kembalikan path host-nya.
     *
     * Dipakai saat pengguna memilih "buat workspace baru": tiap sesi mendapat
     * folder sendiri, jadi perintah dari sesi berbeda tidak saling menimpa
     * berkas. Folder induk `sessions/` sengaja terpisah dari `workspace/`
     * (workspace global lama) supaya sesi lama tetap jalan apa adanya.
     */
    suspend fun newSessionWorkspace(): String = io {
        val dir = File(File(appContext.filesDir, "sessions"), UUID.randomUUID().toString())
        dir.mkdirs()
        dir.absolutePath
    }

    private fun mimeOf(name: String): String = when (name.substringAfterLast('.', "").lowercase()) {
        "png" -> "image/png"
        "jpg", "jpeg" -> "image/jpeg"
        "gif" -> "image/gif"
        "webp" -> "image/webp"
        "mp4" -> "video/mp4"
        "pdf" -> "application/pdf"
        "txt", "md", "log", "json", "py", "kt", "rs", "sh" -> "text/plain"
        else -> "application/octet-stream"
    }

    // ---------------------------------------------------- distro/shell

    suspend fun distroStatus(): DistroStatus = io {
        json.decodeFromString(Arka.distroStatusJson())
    }

    /**
     * Pasang Ubuntu 24. [onProgress] dipanggil dari thread native dengan
     * persentase + label tahap.
     */
    suspend fun installUbuntu(
        onProgress: (Int, String) -> Unit,
        onOutput: (String) -> Unit = {},
    ): Result<Unit> = io {
        runCatching {
            var error: String? = null
            Arka.installUbuntu(object : Arka.InstallCallback {
                override fun onProgress(percent: Int, label: String) = onProgress(percent, label)
                override fun onOutput(chunk: String) = onOutput(chunk)
                override fun onError(message: String) {
                    error = message
                }
            })
            error?.let { throw IllegalStateException(it) }
            Unit
        }
    }

    suspend fun cancelInstall() = io { Arka.cancelInstall() }

    // ------------------------------------------------------- desktop/VNC

    suspend fun desktopStatus(): DesktopStatus = io {
        json.decodeFromString(Arka.desktopStatusJson())
    }

    /** Pasang Xvnc + XFCE di Ubuntu. Output apt mengalir ke [onOutput]. */
    suspend fun installDesktop(onOutput: (String) -> Unit): Result<Unit> = io {
        runCatching {
            var error: String? = null
            Arka.installDesktop(object : Arka.InstallCallback {
                override fun onProgress(percent: Int, label: String) = Unit
                override fun onOutput(chunk: String) = onOutput(chunk)
                override fun onError(message: String) {
                    error = message
                }
            })
            error?.let { throw IllegalStateException(it) }
            Unit
        }
    }

    suspend fun startDesktop(): DesktopSession = io {
        json.decodeFromString(Arka.startDesktop())
    }

    suspend fun stopDesktop() = io { Arka.stopDesktop() }

    /** Gerakkan kursor X lewat xdotool di dalam Ubuntu (cadangan RFB). */
    suspend fun desktopMouse(x: Int, y: Int, click: Boolean): Int = io {
        Arka.desktopMouse(x, y, click)
    }

    suspend fun desktopKey(key: String): Int = io { Arka.desktopKey(key) }

    suspend fun desktopType(text: String): Int = io { Arka.desktopType(text) }

    suspend fun gpuProbe(): String = io { Arka.gpuProbeText() }

    suspend fun gpuEnable(): String = io { Arka.gpuEnableText() }

    suspend fun gpuDisable() = io { Arka.gpuDisable() }

    // ------------------------------------------------------- OpenCode engine
    //
    // Engine = binary `opencode serve` resmi yang diunduh Rust ke rootfs
    // proot dan dijalankan di 127.0.0.1:4096. Semua logika agent ada di
    // server itu; dari sini hanya HTTP + siklus hidup engine.

    suspend fun opencodeStatus(): OpenCodeEngineStatus = io {
        json.decodeFromString(Arka.opencodeStatusJson())
    }

    suspend fun opencodeInstall(
        onProgress: (Int, String) -> Unit,
        onOutput: (String) -> Unit = {},
    ): Result<Unit> = io {
        runCatching {
            var error: String? = null
            Arka.opencodeInstall(object : Arka.InstallCallback {
                override fun onProgress(percent: Int, label: String) = onProgress(percent, label)
                override fun onOutput(chunk: String) = onOutput(chunk)
                override fun onError(message: String) {
                    error = message
                }
            })
            error?.let { throw IllegalStateException(it) }
            Unit
        }
    }

    suspend fun opencodeStart(workspace: String = ""): String = io { Arka.opencodeStart(workspace) }

    suspend fun opencodeStop(): String = io { Arka.opencodeStop() }

    suspend fun opencodeLatest(): OpenCodeLatestStatus = io {
        json.decodeFromString(Arka.opencodeLatestJson())
    }

    suspend fun opencodeUpdate(
        onProgress: (Int, String) -> Unit,
        onOutput: (String) -> Unit = {},
    ): Result<Unit> = io {
        runCatching {
            var error: String? = null
            Arka.opencodeUpdate(object : Arka.InstallCallback {
                override fun onProgress(percent: Int, label: String) = onProgress(percent, label)
                override fun onOutput(chunk: String) = onOutput(chunk)
                override fun onError(message: String) {
                    error = message
                }
            })
            error?.let { throw IllegalStateException(it) }
            Unit
        }
    }

    /** Satu permintaan ke server OpenCode lokal; body respons apa adanya. */
    suspend fun opencodeHttp(
        method: String,
        path: String,
        body: String = "",
        timeoutSecs: Int = 30,
    ): String = io { Arka.opencodeHttp(method, path, body, timeoutSecs) }

    /**
     * Daftarkan turn sesi lokal [sessionId] (id sesi Arka) sedang berjalan
     * (registry restart-gate Rust, B-I2). Panggil sebelum prompt POST dan
     * pasangannya [opencodeTurnEnd] di semua jalur keluar turn.
     */
    suspend fun opencodeTurnBegin(sessionId: String) = io { Arka.opencodeTurnBegin(sessionId) }

    /** Cabut registrasi turn [sessionId] dari [opencodeTurnBegin]. */
    suspend fun opencodeTurnEnd(sessionId: String) = io { Arka.opencodeTurnEnd(sessionId) }

    /**
     * Jalankan perintah di Ubuntu. Output mengalir ke [onOutput]; nilai
     * kembalian adalah exit code (-1 kalau gagal/dihentikan).
     */
    suspend fun exec(
        command: String,
        /** Folder sesi yang sedang dibuka; kosong = workspace global. */
        workspace: String = "",
        onOutput: (String) -> Unit,
    ): Int = io {
        Arka.execCommand(
            command,
            workspace,
            object : Arka.ExecCallback {
                override fun onOutput(chunk: String) = onOutput(chunk)
            },
        )
    }

    suspend fun cancelExec() = io { Arka.cancelExec() }

    suspend fun diagnostic(): String = io { Arka.diagnostic() }

    // --------------------------------------------------------- setting

    suspend fun settings(): Map<String, String> = io {
        json.decodeFromString(Arka.settingsJson())
    }

    suspend fun setSetting(key: String, value: String) = io { Arka.setSetting(key, value) }

    /** Prompt sistem bawaan, untuk tombol "kembalikan default" di Setelan. */
    suspend fun defaultSystemPrompt(): String = io { Arka.defaultSystemPrompt() }

    suspend fun terminalHistory(): List<String> = io {
        json.decodeFromString(Arka.terminalHistoryJson())
    }

    suspend fun pushTerminalHistory(command: String): List<String> = io {
        json.decodeFromString(Arka.pushTerminalHistory(command))
    }

    suspend fun clearTerminalHistory() = io { Arka.clearTerminalHistory() }

    /** Daftar nama skill (untuk command suggestions di UI). */
    suspend fun skills(): List<String> = io {
        runCatching { json.decodeFromString<List<String>>(Arka.skillsJson()) }
            .getOrDefault(emptyList())
    }

    private suspend fun <T> io(block: () -> T): T = withContext(Dispatchers.IO) { block() }
}

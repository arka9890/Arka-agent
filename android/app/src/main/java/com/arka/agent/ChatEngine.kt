package com.arka.agent

import android.app.Application
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Pemilik job chat yang **tidak terikat pada Activity/ViewModel**.
 *
 * Alasan: `viewModelScope` dibatalkan saat Activity dihancurkan permanen
 * (mis. perubahan konfigurasi yang tidak ada di `configChanges`, atau ROM
 * agresif). Kalau chat berada di scope itu, model mendadak berhenti dan sisi
 * native tidak pernah diberitahu. Di sini job, buffer stream, dan status
 * disimpan di singleton yang di-scope ke Application, jadi chat tetap jalan
 * walau UI dibuat ulang.
 */
object ChatEngine {

    /** Scope aplikasi: tidak ikut dibatalkan saat ViewModel di-clear. */
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)

    private lateinit var app: Application

    private val jobs = mutableMapOf<String, Job>()
    private val buffers = mutableMapOf<String, StringBuilder>()
    /** Sesi yang luarannya sedang terlihat di UI (tab Chat). */
    private val visible = mutableSetOf<String>()

    private val _finished = MutableSharedFlow<String>(extraBufferCapacity = 8)
    /** Nama sesi yang baru selesai dijawab (untuk notifikasi). */
    val finished: SharedFlow<String> = _finished.asSharedFlow()

    /**
     * Dipanggil dari UI: sesi ini sedang tampil, jadi jawabannya tidak perlu
     * dinotifikasikan. Mengosongkan berarti pengguna meninggalkan tab Chat.
     */
    fun setVisible(sessionId: String?) = synchronized(stateLock) {
        visible.clear()
        if (sessionId != null) visible.add(sessionId)
    }

    /** Langkah tool yang ditampilkan di panel aktivitas chat. */
    data class ToolStep(
        val label: String,
        /** `running` selama berjalan, `done` setelah selesai. */
        val status: String = "running",
        /** Output perintah (dipotong) untuk panel yang dibuka. */
        val output: String = "",
        val startedAt: Long = 0L,
        val endedAt: Long = 0L,
    ) {
        val isRunning: Boolean get() = status == RUNNING

        /** Durasi langkah ini; langkah yang masih jalan dihitung sampai sekarang. */
        fun durationMs(now: Long = System.currentTimeMillis()): Long =
            if (startedAt == 0L) 0L else (if (endedAt == 0L) now else endedAt) - startedAt

        companion object {
            const val RUNNING = "running"
            const val DONE = "done"
        }
    }

    /** Batas panjang output per langkah yang disimpan untuk tampilan. */
    private const val MAX_STEP_OUTPUT = 6_000

    /** Jeda minimum antar-publikasi output live (ms) supaya UI tidak dibanjiri. */
    private const val OUTPUT_THROTTLE_MS = 120L

    private val stateLock = Any()
    /**
     * Sesi yang sudah dibersihkan lewat [clearSession] (dihapus): callback
     * native yang terlambat (delta/tool sesi lama yang masih unwinding)
     * tidak boleh menghidupkan kembali entri buffer/langkah sesi itu.
     * Dicabut oleh [begin] saat sesi yang sama mengirim turn baru.
     */
    private val tombstoned = mutableSetOf<String>()
    private val steps = mutableMapOf<String, MutableList<ToolStep>>()
    private val liveOutput = mutableMapOf<String, StringBuilder>()
    private val lastPublishAt = mutableMapOf<String, Long>()

    private val _activity = MutableStateFlow<Map<String, List<ToolStep>>>(emptyMap())
    /** Langkah tool per sesi, untuk panel aktivitas yang bisa dilipat. */
    val activity: StateFlow<Map<String, List<ToolStep>>> = _activity.asStateFlow()

    private val _running = MutableStateFlow<Set<String>>(emptySet())
    /** Id sesi yang sedang menerima jawaban. */
    val running: StateFlow<Set<String>> = _running.asStateFlow()

    fun init(application: Application) {
        app = application
    }

    fun isRunning(sessionId: String): Boolean =
        synchronized(stateLock) { jobs[sessionId]?.isActive == true }

    /**
     * True kalau [job] masih job terdaftar untuk sesi ini. Dipakai `finally`
     * turn lama supaya tidak mereset UI turn baru setelah Stop lalu kirim
     * ulang (job lama sudah dicabut/diganti saat `finally`-nya jalan).
     */
    fun isCurrentJob(sessionId: String, job: Job): Boolean =
        synchronized(stateLock) { jobs[sessionId] === job }

    /**
     * True kalau sesi ini sudah dibersihkan lewat [clearSession] (tombstone
     * terpasang). Dipakai pemanggil di luar ChatEngine untuk tidak
     * menghidupkan kembali state sesi yang sudah dihapus (mis. append
     * buffer terminal dari event tool yang terlambat).
     */
    fun isCleared(sessionId: String): Boolean =
        synchronized(stateLock) { sessionId in tombstoned }

    /** True kalau jawaban sesi ini tidak sedang dilihat pengguna. */
    fun isHidden(sessionId: String): Boolean =
        synchronized(stateLock) { sessionId !in visible }

    fun buffered(sessionId: String): String =
        synchronized(stateLock) { buffers[sessionId]?.toString().orEmpty() }

    /**
     * Daftarkan job baru. [background] = apakah foreground service boleh
     * dinyalakan (pengguna bisa mematikannya di Setelan → Agent).
     */
    fun begin(sessionId: String, job: Job, background: Boolean) {
        // Semantik state New: job LAZY yang belum di-start() berada di
        // state New dengan isActive=false (konstruktor JobSupport
        // active=false) TETAPI isCompleted=false, jadi gerbang ini
        // mendaftarkannya. Job yang dibatalkan sebelum start berakhir
        // CompletedExceptionally (isCompleted=true) dan ditolak di sini.
        if (job.isCompleted) return
        synchronized(stateLock) {
            tombstoned.remove(sessionId)
            jobs[sessionId] = job
            buffers[sessionId] = StringBuilder()
        }
        clearActivity(sessionId)
        publish()
        if (background) ArkaChatService.start(app)
    }

    /** Tambahkan potongan jawaban dari native. */
    fun onDelta(sessionId: String, delta: String) {
        // Callback native datang dari thread IO, bisa bersamaan dengan sesi
        // lain: map harus selalu diakses di bawah lock yang sama. Sesi yang
        // sudah dibersihkan (tombstone) dilewati supaya tidak bangkit lagi.
        synchronized(stateLock) {
            if (sessionId !in tombstoned) {
                buffers.getOrPut(sessionId) { StringBuilder() }.append(delta)
            }
        }
        publish()
    }

    /**
     * Reset buffer untuk sesi (dipanggil setelah pesan assistant disimpan).
     * Sengaja tidak digerbang tombstone: satu-satunya pemanggil adalah
     * pintu masuk send() untuk sesi hidup, dan begin() mereset buffer ini
     * lagi sesudahnya.
     */
    fun clearBuffer(sessionId: String) {
        synchronized(stateLock) {
            buffers[sessionId] = StringBuilder()
        }
        publish()
    }

    /** Salinan langkah tool sesi ini (aman dipakai UI). */
    fun activityOf(sessionId: String): List<ToolStep> = synchronized(stateLock) {
        steps[sessionId]?.toList() ?: emptyList()
    }

    /** Model mulai menjalankan satu tool. */
    fun onToolStart(sessionId: String, label: String) {
        synchronized(stateLock) {
            if (sessionId in tombstoned) return@synchronized
            val list = steps.getOrPut(sessionId) { mutableListOf() }
            list += ToolStep(label = label, startedAt = System.currentTimeMillis())
            // Output live selalu milik langkah yang paling baru berjalan.
            liveOutput[sessionId] = StringBuilder()
            lastPublishAt[sessionId] = 0L
            publishActivityLocked(sessionId)
        }
    }

    /**
     * Potongan output dari tool yang sedang berjalan.
     *
     * Dipanggil dari thread native dan bisa sangat sering (tiap baris apt/git),
     * jadi publikasi ke UI dibatasi [OUTPUT_THROTTLE_MS]. Tanpa throttle, satu
     * `apt install` bisa memicu ribuan recomposition per detik.
     */
    fun onOutput(sessionId: String, chunk: String) {
        synchronized(stateLock) {
            if (sessionId in tombstoned) return@synchronized
            val buf = liveOutput.getOrPut(sessionId) { StringBuilder() }
            buf.append(chunk)
            // Simpan hanya ekor output: cukup untuk konteks visual, dan tidak
            // membuat memori membengkak pada perintah yang mencetak puluhan MB.
            if (buf.length > MAX_STEP_OUTPUT * 2) {
                buf.delete(0, buf.length - MAX_STEP_OUTPUT)
            }
            val now = System.currentTimeMillis()
            val last = lastPublishAt[sessionId] ?: 0L
            if (now - last < OUTPUT_THROTTLE_MS) return@synchronized
            lastPublishAt[sessionId] = now
            val list = steps[sessionId] ?: return@synchronized
            val i = list.indexOfLast { it.isRunning }
            if (i < 0) return@synchronized
            list[i] = list[i].copy(output = tail(buf.toString(), MAX_STEP_OUTPUT))
            publishActivityLocked(sessionId)
        }
    }

    /**
     * Tool selesai. [label] dicocokkan dengan langkah yang sedang berjalan
     * supaya baris yang sama berubah status, bukan menambah baris baru.
     */
    fun onToolDone(sessionId: String, label: String, output: String) {
        synchronized(stateLock) {
            if (sessionId in tombstoned) return@synchronized
            val list = steps.getOrPut(sessionId) { mutableListOf() }
            val now = System.currentTimeMillis()
            val idx = list.indexOfLast { it.isRunning && it.label == label }
                .takeIf { it >= 0 }
                ?: list.indexOfLast { it.isRunning }
            val text = tail(output, MAX_STEP_OUTPUT)
            if (idx >= 0) {
                list[idx] = list[idx].copy(
                    status = ToolStep.DONE,
                    output = text,
                    endedAt = now,
                )
            } else {
                // Tool tanpa penanda awal (mis. langkah dari sub agent versi
                // lama): tetap tampilkan sebagai langkah yang sudah selesai.
                list += ToolStep(
                    label = label,
                    status = ToolStep.DONE,
                    output = text,
                    startedAt = now,
                    endedAt = now,
                )
            }
            liveOutput[sessionId] = StringBuilder()
            publishActivityLocked(sessionId)
        }
    }

    /** Buang seluruh langkah sesi (dipakai saat turn baru dimulai). */
    fun clearActivity(sessionId: String) {
        synchronized(stateLock) {
            steps.remove(sessionId)
            liveOutput.remove(sessionId)
            lastPublishAt.remove(sessionId)
            publishActivityLocked(sessionId)
        }
    }

    private fun publishActivityLocked(sessionId: String) {
        // Salin peta: StateFlow membandingkan nilai, dan daftar yang sama
        // tidak akan memicu recomposition kalau objeknya identik.
        _activity.value = _activity.value + (sessionId to activityOf(sessionId))
    }

    private fun tail(text: String, max: Int): String =
        if (text.length <= max) text else "…\n" + text.takeLast(max)

    /**
     * Job selesai secara normal / error. [job] dipakai supaya `finally` dari
     * chat lama tidak menghapus chat baru untuk sesi yang sama (bisa terjadi
     * kalau pengguna menekan Stop lalu langsung mengirim lagi).
     */
    fun finish(sessionId: String, job: Job? = null) {
        synchronized(stateLock) {
            if (job != null) {
                val current = jobs[sessionId]
                if (current != null && current !== job) return
            }
            jobs.remove(sessionId)
            buffers.remove(sessionId)
        }
        publish()
        _finished.tryEmit(sessionId)
        if (_running.value.isEmpty()) ArkaChatService.stop(app)
    }

    /**
     * Batalkan job Kotlin. Flag cancel native dipanggil terpisah dari VM
     * (lewat `repo.cancelChat`) supaya thread JNI ikut berhenti.
     */
    fun cancelJob(sessionId: String) {
        val job = synchronized(stateLock) { jobs.remove(sessionId) }
        job?.cancel()
        finish(sessionId, job)
    }

    /**
     * Buang seluruh state per sesi (job, buffer, langkah tool, output live,
     * penanda tampil). Dipakai saat sesi dihapus supaya tidak ada sisa yang
     * tertahan selamanya; pembatalan job-nya sendiri lewat [cancelJob].
     */
    fun clearSession(sessionId: String) {
        synchronized(stateLock) {
            tombstoned.add(sessionId)
            jobs.remove(sessionId)
            buffers.remove(sessionId)
            steps.remove(sessionId)
            liveOutput.remove(sessionId)
            lastPublishAt.remove(sessionId)
            visible.remove(sessionId)
            _activity.value = _activity.value - sessionId
        }
        publish()
        // Kondisi berhenti yang sama dengan finish(): tidak ada sesi yang
        // masih berjalan -> foreground service tidak perlu menyala.
        if (_running.value.isEmpty()) ArkaChatService.stop(app)
    }

    /**
     * Perbarui daftar sesi yang sedang menjawab.
     *
     * Dulu fungsi ini juga menyalin isi buffer **semua** sesi ke sebuah
     * `StateFlow<Map<String, String>>` yang ternyata tidak pernah dibaca UI.
     * Karena `publish()` dipanggil pada setiap potongan jawaban, satu balasan
     * panjang berarti puluhan ribu salinan teks utuh yang langsung jadi
     * sampah — dan itu memicu GC berulang di tengah streaming. Isi buffer
     * cukup diambil saat dibutuhkan lewat [buffered].
     */
    private fun publish() {
        // Salin di bawah lock: `filterValues` mengembalikan view yang menunjuk
        // map asli, dan map itu diubah thread lain.
        val active = synchronized(stateLock) {
            jobs.filterValues { it.isActive }.keys.toSet()
        }
        // Set baru hanya kalau isinya berubah: StateFlow sudah membandingkan
        // nilai, tapi Set hasil `filterValues` selalu objek baru.
        if (active != _running.value) _running.value = active
    }

    /**
     * Publikasikan ulang daftar sesi berjalan dari luar. Dipakai setelah
     * job LAZY di-start(): publish() di dalam [begin] berjalan sebelum
     * start — job state New terfilter keluar oleh `isActive` — jadi
     * [_running] baru memuat sesi ini setelah panggilan ini.
     */
    fun publishRunning() = publish()
}

package com.arka.agent

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Output terminal per sesi chat.
 *
 * Dulu semua output ditumpuk di satu daftar global, jadi membuka sesi A ikut
 * memperlihatkan perintah yang dijalankan sesi B — dan perintah manual
 * pengguna bercampur dengan perintah agent. Sekarang tiap sesi punya buffer
 * sendiri, dengan pola yang sama seperti [ChatEngine]: state disimpan di
 * object (bukan ViewModel) supaya tetap hidup saat Activity dibuat ulang dan
 * output yang datang dari thread native tidak hilang di tengah jalan.
 *
 * ## Eksekusi tetap satu, buffer yang terpisah
 * `run_capture` di sisi Rust memegang `TOOL_LOCK` global, karena semua
 * perintah berbagi satu rootfs proot — dua perintah bersamaan bisa saling
 * menimpa file (mis. `apt` dan `git`). Jadi [execOwner] mencatat sesi mana
 * yang sedang memakai eksekutor; sesi lain yang menekan Run akan menunggu
 * antrean, bukan berjalan paralel.
 */
object TerminalStore {

    /** Batas baris per sesi; sama dengan batas lama supaya scroll tetap ringan. */
    const val MAX_LINES = 2000

    /**
     * Jumlah sesi yang buffer-nya disimpan. Sesi lama (mis. percakapan
     * seminggu lalu) tidak perlu menahan ratusan ribu baris di memori.
     */
    private const val MAX_OWNERS = 24

    private val lock = Any()

    private val _lines = MutableStateFlow<Map<String, List<String>>>(emptyMap())
    val lines: StateFlow<Map<String, List<String>>> = _lines.asStateFlow()

    /**
     * Nomor urut tiap kali isi satu buffer berubah.
     *
     * `lines.size` tidak bisa dipakai sebagai pemicu scroll: setelah cap
     * [MAX_LINES] tercapai, ukurannya selalu sama walaupun isinya bergeser,
     * sehingga auto-scroll berhenti dan output baru tidak terlihat.
     */
    private val _revision = MutableStateFlow<Map<String, Long>>(emptyMap())
    val revision: StateFlow<Map<String, Long>> = _revision.asStateFlow()

    private val _running = MutableStateFlow<Set<String>>(emptySet())
    val running: StateFlow<Set<String>> = _running.asStateFlow()

    /** Sesi yang sedang memegang eksekutor proot; null kalau menganggur. */
    private val _execOwner = MutableStateFlow<String?>(null)
    val execOwner: StateFlow<String?> = _execOwner.asStateFlow()

    /** Potongan terakhir yang belum berakhir dengan newline, per owner. */
    private val pending = mutableMapOf<String, StringBuilder>()

    /** Urutan pemakaian (paling lama di depan) untuk membuang buffer basi. */
    private val recency = ArrayDeque<String>()

    /**
     * Tambahkan output mentah ke buffer [owner].
     *
     * Output proot datang sebagai potongan sembarang (bisa di tengah baris),
     * jadi potongan disimpan dulu sampai ada newline. Tanpa buffer ini setiap
     * potongan tampil sebagai baris baru dan output `apt`/`git` jadi berantakan.
     */
    fun append(owner: String, chunk: String) {
        if (chunk.isEmpty()) return
        synchronized(lock) {
            val buf = pending.getOrPut(owner) { StringBuilder() }
            buf.append(chunk.replace("\r\n", "\n").replace('\r', '\n'))
            val text = buf.toString()
            val cut = text.lastIndexOf('\n')
            if (cut < 0) {
                // Belum ada baris utuh. Potongan sangat panjang (mis. prompt
                // tanpa newline) tetap ditampilkan supaya tidak "hilang".
                if (buf.length > 8192) {
                    pending[owner] = StringBuilder()
                    push(owner, listOf(text))
                }
                return
            }
            pending[owner] = StringBuilder(text.substring(cut + 1))
            push(owner, text.substring(0, cut).split("\n"))
        }
    }

    /**
     * Tampilkan sisa potongan yang belum punya newline.
     *
     * Tanpa ini, output seperti `printf hello` (tanpa `\n`) tertahan di
     * [pending] selamanya dan layar hanya menampilkan prompt-nya.
     */
    fun flush(owner: String) {
        synchronized(lock) {
            val rest = pending[owner]?.toString().orEmpty()
            pending[owner] = StringBuilder()
            if (rest.isNotEmpty()) push(owner, listOf(rest))
        }
    }

    fun clear(owner: String) {
        synchronized(lock) {
            pending[owner] = StringBuilder()
            touch(owner)
            _lines.value = _lines.value + (owner to emptyList())
            bump(owner)
        }
    }

    fun linesOf(owner: String): List<String> = _lines.value[owner].orEmpty()

    fun revisionOf(owner: String): Long = _revision.value[owner] ?: 0L

    fun isRunning(owner: String): Boolean = owner in _running.value

    /** Tandai bahwa [owner] mulai memakai eksekutor. */
    fun beginRun(owner: String) {
        synchronized(lock) {
            _running.value = _running.value + owner
            _execOwner.value = owner
            touch(owner)
        }
    }

    fun endRun(owner: String) {
        synchronized(lock) {
            _running.value = _running.value - owner
            if (_execOwner.value == owner) _execOwner.value = null
        }
    }

    /** Buang seluruh jejak satu sesi (dipakai saat sesi dihapus). */
    fun drop(owner: String) {
        synchronized(lock) {
            pending.remove(owner)
            recency.remove(owner)
            _lines.value = _lines.value - owner
            _revision.value = _revision.value - owner
            _running.value = _running.value - owner
            if (_execOwner.value == owner) _execOwner.value = null
        }
    }

    /** Teks utuh satu buffer, untuk tombol "salin semua". */
    fun text(owner: String): String = linesOf(owner).joinToString("\n")

    private fun push(owner: String, newLines: List<String>) {
        if (newLines.isEmpty()) return
        touch(owner)
        val merged = (_lines.value[owner].orEmpty() + newLines).takeLast(MAX_LINES)
        _lines.value = _lines.value + (owner to merged)
        bump(owner)
        evictIfNeeded()
    }

    private fun bump(owner: String) {
        _revision.value = _revision.value + (owner to ((_revision.value[owner] ?: 0L) + 1))
    }

    private fun touch(owner: String) {
        recency.remove(owner)
        recency.addLast(owner)
    }

    /** Buang buffer sesi paling lama, tapi jangan yang sedang menjalankan perintah. */
    private fun evictIfNeeded() {
        while (recency.size > MAX_OWNERS) {
            val oldest = recency.firstOrNull { it !in _running.value } ?: return
            recency.remove(oldest)
            pending.remove(oldest)
            _lines.value = _lines.value - oldest
            _revision.value = _revision.value - oldest
        }
    }
}

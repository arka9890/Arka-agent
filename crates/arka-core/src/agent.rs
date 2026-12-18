//! Agent loop: kirim percakapan, alirkan jawaban, jalankan tool, ulangi.
//!
//! Modul ini sebelumnya hidup di `lib.rs` dan memanggil method Kotlin langsung
//! lewat `JNIEnv`. Sekarang semua interaksi UI lewat [`Events`] dan semua
//! eksekusi perintah lewat trait [`crate::shell::Shell`], sehingga alur yang
//! sama dipakai Android (JNI + proot) dan Windows (egui + PowerShell).
//!
//! Pembatalan **per sesi**: satu chat yang dibatalkan tidak mengganggu chat
//! lain yang berjalan bersamaan.

use crate::ai::{self, ChatMsg};
use crate::events::{drain, ChannelEvents, Events};
use crate::paths::Platform;
use crate::provider::Provider as AiProvider;
use crate::sandbox;
use crate::shell;
use crate::tools;
use crate::ui;
use crate::{mcp, memory, paths, prompt, provider, session, settings, skill};

use serde_json::json;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// Permintaan satu putaran chat dari UI.
#[derive(Clone, Debug, Default)]
pub struct ChatRequest {
    pub session_id: String,
    pub provider_id: String,
    pub model: String,
    /// Riwayat pesan (JSON array `ai::ChatMsg`).
    pub messages_json: String,
    /// Root workspace sesi ini (path host).
    ///
    /// Dikirim per permintaan, bukan dibaca dari state global: dua sesi bisa
    /// berjalan bersamaan dengan folder berbeda, dan `paths::workspace()`
    /// hanya menyimpan satu nilai.
    pub workspace: String,
}

impl ChatRequest {
    /// Root workspace yang berlaku untuk permintaan ini.
    ///
    /// Kosong = sesi lama tanpa workspace sendiri; pakai workspace global
    /// supaya perilakunya sama seperti sebelum fitur ini ada.
    fn root(&self) -> std::path::PathBuf {
        let raw = self.workspace.trim();
        if raw.is_empty() {
            paths::workspace_current()
        } else {
            std::path::PathBuf::from(raw)
        }
    }
}

/// Satu entri registry batal per sesi.
///
/// Entri dengan flag `true` yang dibuat `request_cancel` **sebelum** run
/// sempat mendaftarkan flag-nya adalah tombstone secara konseptual: tidak
/// ada run hidup yang memilikinya, tapi maksud "berhenti" tidak hilang
/// dalam celah antar-thread. Semantiknya murni dari nilai flag-nya —
/// tidak ada penanda terpisah di entri.
struct CancelEntry {
    flag: Arc<AtomicBool>,
}

static CHAT_CANCELS: OnceLock<Mutex<HashMap<String, CancelEntry>>> = OnceLock::new();

fn cancel_map() -> &'static Mutex<HashMap<String, CancelEntry>> {
    CHAT_CANCELS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Kunci mutex dengan pemulihan poison: panic di thread lain yang sedang
/// memegang registry tidak boleh membuat semua operasi batal berikutnya
/// gagal diam-diam (pola lama `if let Ok` menelan kunci teracuni).
fn lock_recover<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Daftarkan run baru untuk sesi ini secara eksklusif.
///
/// Semantik per keadaan entri lama:
///
/// | Keadaan lama                            | Hasil |
/// |-----------------------------------------|-------|
/// | tidak ada entri                         | entri live baru (`false`), run berjalan |
/// | entri live, belum dibatalkan            | `None` — run baru ditolak sebelum panggilan provider apa pun |
/// | tombstone (`true` dari `request_cancel`) | diadopsi: `Arc` yang sama; `run_chat` keluar batal **segera** di pemeriksaan pasca-registrasi, sebelum `prepare` (Done kosong, tanpa persist) |
/// | entri live yang sudah dibatalkan        | diadopsi: `Arc` yang sama; run lama sedang selesai, run baru melihat `true` dan keluar batal dengan segera di pemeriksaan yang sama |
///
/// Kasus adopsi flag run-yang-sedang-selesai aman untuk guard: guard run lama
/// menghapus entri hanya bila map masih memegang `Arc`-nya sendiri
/// (`ptr_eq`), jadi ia bisa mencabut entri saat run pengadopsi masih memegang
/// `Arc` lokalnya — run pengadopsi toh sudah keluar batal di pemeriksaan
/// pasca-registrasi, dan run ketiga setelah itu mendaftarkan flag baru yang
/// bersih.
fn try_register_chat_cancel(session_id: &str) -> Option<Arc<AtomicBool>> {
    let mut guard = lock_recover(cancel_map());
    if let Some(entry) = guard.get(session_id) {
        if entry.flag.load(Ordering::SeqCst) {
            return Some(Arc::clone(&entry.flag));
        }
        return None;
    }
    let flag = Arc::new(AtomicBool::new(false));
    guard.insert(
        session_id.to_string(),
        CancelEntry {
            flag: Arc::clone(&flag),
        },
    );
    Some(flag)
}

fn remove_chat_cancel(session_id: &str, flag: &Arc<AtomicBool>) {
    let mut guard = lock_recover(cancel_map());
    if guard
        .get(session_id)
        .map(|e| Arc::ptr_eq(&e.flag, flag))
        .unwrap_or(false)
    {
        guard.remove(session_id);
    }
}

/// Lupakan entri batal sesi ini tanpa syarat (flag hidup, tombstone, apa pun).
///
/// Untuk jalur hapus sesi yang akan datang: entri yang tertinggal dari run
/// yang sudah mati tidak boleh membatalkan run berikutnya selamanya.
pub fn forget_chat_cancel(session_id: &str) {
    lock_recover(cancel_map()).remove(session_id);
}

/// Bersihkan flag saat run selesai (termasuk lewat `?` lebih awal).
struct CancelGuard {
    session_id: String,
    flag: Arc<AtomicBool>,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        remove_chat_cancel(&self.session_id, &self.flag);
    }
}

/// Set flag batal untuk sesi yang sedang menjawab.
///
/// Bila belum ada run untuk sesi ini, sisipkan **tombstone** (flag `true`
/// tanpa pemilik run): run yang mulai sesaat kemudian mengadopsinya dan
/// langsung keluar di pemeriksaan pasca-registrasi `run_chat` — sebelum
/// `prepare` atau kerja berat apa pun — alih-alih berjalan sampai selesai
/// walau pengguna sudah menekan Stop. Tombstone hidup sampai run itu
/// selesai (guard-nya mencabut) atau [`forget_chat_cancel`] dipanggil.
pub fn request_cancel(session_id: &str) {
    let mut guard = lock_recover(cancel_map());
    if let Some(entry) = guard.get_mut(session_id) {
        entry.flag.store(true, Ordering::SeqCst);
    } else {
        guard.insert(
            session_id.to_string(),
            CancelEntry {
                flag: Arc::new(AtomicBool::new(true)),
            },
        );
    }
}

/// Potong output perintah supaya tidak membengkakkan prompt berikutnya.
///
/// Sengaja **tidak** mengumpulkan seluruh teks ke `Vec<char>` dulu: `char`
/// berukuran 4 byte, jadi output 40 MB akan menyalin 160 MB ke memori hanya
/// untuk mengambil 4.000 karakter terakhir. Di sini salinan yang dibuat
/// sebesar hasil potongannya saja.
pub fn tail_chars(text: String, max: usize) -> String {
    let total = text.chars().count();
    if total <= max {
        return text;
    }
    let skipped = total - max;
    // `char_indices().nth()` berhenti di batas karakter pertama yang dipakai,
    // jadi tidak perlu daftar indeks seluruh teks.
    let start = text
        .char_indices()
        .nth(skipped)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let mut out = format!("…(terpotong, {skipped} karakter sebelumnya)\n");
    out.push_str(&text[start..]);
    out
}

/// Label singkat sebuah tool **sebelum** ia dijalankan.
///
/// Dipakai untuk memberi tahu UI bahwa langkah ini sedang berjalan. Nilainya
/// sengaja identik dengan label yang dikirim setelah tool selesai, supaya UI
/// bisa memperbarui baris yang sama alih-alih menambah baris baru.
///
/// `None` untuk tool yang tidak punya label berarti (mis. argumennya rusak).
fn tool_preview_label(name: &str, args: &serde_json::Value) -> Option<String> {
    let arg = |key: &str| {
        args.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let label = match name {
        "install_skill" => format!("install_skill {}", arg("url")),
        "delete_skill" => format!("delete_skill {}", arg("name")),
        "edit_skill" => format!("edit_skill {}", arg("name")),
        "set_skill_config" => {
            let (key, value) = (arg("key"), arg("value"));
            let name = arg("name");
            format!("set_skill_config {name} {key}={value}")
        }
        "ask_user" => format!("ask_user: {}", arg("question")),
        // Sama dengan label hasil di dalam body sub agent, jadi baris yang
        // muncul saat mulai langsung digenapi hasilnya.
        "subagent" => format!("subagent {}", tail_chars(arg("task"), 100)),
        _ => {
            let command = arg("command");
            if command.trim().is_empty() {
                "(perintah kosong)".to_string()
            } else {
                command
            }
        }
    };
    if label.trim().is_empty() {
        None
    } else {
        Some(label)
    }
}

fn platform() -> Platform {
    paths::platform().unwrap_or(Platform::Android)
}

/// Ubah `reply_to` menjadi kutipan di awal `content`, sebelum dikirim ke model.
///
/// Model tidak punya konsep "reply": satu-satunya cara ia tahu sebuah pesan
/// menanggapi pesan lain adalah kalau kutipannya ada di teks. Yang dikutip
/// adalah isi **saat ini** dari pesan tujuan (dicari lewat `id` di riwayat
/// yang sama), jadi kalau pesan itu sudah dihapus/terpotong ringkasan, kutipan
/// tidak mengarang isi lama.
///
/// Panjang kutipan dibatasi: tujuan fitur ini menunjuk sasaran, bukan
/// mengirim ulang seluruh jawaban panjang — riwayatnya sudah ada di konteks.
fn apply_reply_quotes(msgs: &mut [ChatMsg]) {
    // Salinan (id → ringkasan) diambil lebih dulu supaya pencarian tidak
    // meminjam `msgs` sambil `msgs` diubah.
    let index: Vec<(String, String, String)> = msgs
        .iter()
        .filter_map(|m| {
            let id = m.id.clone()?;
            Some((id, m.role.clone(), m.content.clone()))
        })
        .collect();

    for m in msgs.iter_mut() {
        let Some(target_id) = m.reply_to.clone() else {
            continue;
        };
        let Some((_, role, content)) = index.iter().find(|(id, _, _)| *id == target_id) else {
            continue;
        };
        // Sudah dikutip sebelumnya (mis. riwayat dipakai dua kali): jangan
        // menumpuk kutipan yang sama.
        if m.content.starts_with("> ") {
            continue;
        }
        let siapa = if role == "user" {
            "pengguna"
        } else {
            "asisten"
        };
        let cuplikan = reply_excerpt(content);
        m.content = format!(
            "> Kutipan pesan {siapa}:
> {cuplikan}

{}",
            m.content
        );
    }
}

/// Satu baris ringkas untuk kutipan reply.
///
/// Dipakai agent saat membangun konteks dan dipakai UI desktop untuk
/// menampilkan kutipan yang sama persis dengan yang dibaca model.
pub fn reply_excerpt(text: &str) -> String {
    let satu_baris: String = text
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let batas = 200;
    let chars: Vec<char> = satu_baris.chars().collect();
    if chars.len() <= batas {
        satu_baris
    } else {
        let mut s: String = chars[..batas].iter().collect();
        s.push('…');
        s
    }
}

/// Jalankan satu sesi chat sampai model selesai (atau dibatalkan).
///
/// Error yang membuat sesi berhenti sudah dikirim lewat `ev.error(...)`;
/// nilai `Err` dipakai pemanggil untuk berhenti tanpa mengulang pesan.
pub fn chat(req: ChatRequest, ev: &dyn Events) -> Result<String, String> {
    run_chat(req, ev, RunOpts::default())
}

/// Opsi pemanggilan internal — dipakai sub agent, bukan oleh UI.
#[derive(Clone)]
struct RunOpts {
    /// Flag batal bersama induk: sub agent berhenti ketika induknya dibatalkan.
    shared_cancel: Option<Arc<AtomicBool>>,
    /// Kedalaman berjalan (0 = chat dari UI) untuk mencegah rekursi tak terbatas.
    depth: u32,
    /// Simpan jawaban ke DB. Sub agent tidak boleh membuat pesan di sesi induk.
    persist: bool,
    /// Sesi yang dipakai untuk izin shell. Sub agent memakai sesi induk:
    /// kalau tidak, "izinkan untuk sesi ini" hilang begitu sub agent selesai.
    permission_session: Option<String>,
    /// Deadline induk. Sub agent tidak boleh memperpanjang batas waktu chat.
    deadline: Option<Instant>,
}

impl Default for RunOpts {
    fn default() -> Self {
        Self {
            shared_cancel: None,
            depth: 0,
            persist: true,
            permission_session: None,
            deadline: None,
        }
    }
}

/// System prompt aktif (bisa diganti pengguna) + seluruh skill yang terpasang.
fn system_prompt_with_skills() -> String {
    let mut system_prompt = settings::system_prompt();
    let skills = skill::system_prompt_section();
    if !skills.is_empty() {
        system_prompt.push_str("\n\n");
        system_prompt.push_str(&skills);
    }
    system_prompt
}

/// Ganti penyebutan workspace global di system prompt dengan workspace sesi.
///
/// Prompt bawaan dirender dengan path global (`{{WORKSPACE}}`), sedangkan
/// tool berjalan di folder sesi. Dua path berbeda dalam satu prompt membuat
/// model sering salah folder — kartu `LINGKUNGAN AKTIF` sudah benar, tapi
/// kalimat awal prompt masih menyebut yang global. Satu sumber kebenaran:
/// path yang dilihat model = path yang dipakai tool.
fn with_session_workspace(system: String, root: &std::path::Path) -> String {
    let global = paths::agent_workspace_display();
    let session = paths::agent_workspace_display_at(root);
    if global.is_empty() || global == session {
        system
    } else {
        system.replace(&global, &session)
    }
}

/// Jeda maksimum antar penulisan placeholder streaming (milidetik). Bersama
/// batas pertumbuhan byte di bawah, ini menentukan kebasian maksimum
/// baris placeholder kalau proses mati di tengah turn: ~1 detik / 512 byte.
const PLACEHOLDER_FLUSH_MS: u64 = 1_000;

/// Pertumbuhan byte maksimum sejak penulisan terakhir sebelum placeholder
/// ditulis ulang (lihat [`PLACEHOLDER_FLUSH_MS`]). Dihitung dalam BYTE
/// (`len()` string), bukan karakter: teks multibyte mencapai batas ini lebih
/// dini dari jumlah karakternya — aman, batas kebasian byte tetap terjaga.
const PLACEHOLDER_FLUSH_BYTES: usize = 512;

/// Predikat murni throttle penulisan placeholder: sudah waktunya menulis lagi
/// bila sudah lewat [`PLACEHOLDER_FLUSH_MS`] sejak penulisan terakhir ATAU
/// teks tumbuh [`PLACEHOLDER_FLUSH_BYTES`] byte sejak itu. `bytes_since`
/// adalah selisih panjang BYTE (bukan jumlah karakter).
fn streaming_flush_due(elapsed_ms: u64, bytes_since: usize) -> bool {
    elapsed_ms >= PLACEHOLDER_FLUSH_MS || bytes_since >= PLACEHOLDER_FLUSH_BYTES
}

/// Pelacak baris placeholder assistant untuk satu turn yang di-persist
/// (C-M10): teks streaming ditulis ke DB **selagi** turn berjalan, bukan
/// hanya di akhir, supaya kematian proses (OEM killer Android itu rutin)
/// tidak membuang seluruh jawaban yang sudah ter-stream.
///
/// Semantik kematian proses: baris placeholder yang sudah dibuat bertahan
/// dengan kebasian maksimum ~1 detik / 512 byte dari teks terakhir yang
/// terlihat pengguna; saat sesi dibuka lagi baris itu terbaca sebagai jawaban
/// parsial (desktop reload dan Android history sama-sama membaca baris DB —
/// tidak ada perubahan UI yang dibutuhkan).
///
/// Aturan kegagalan placeholder TIDAK PERNAH menggagalkan turn:
/// - pembuatan gagal (termasuk FK untuk sesi yang terhapus di tengah turn)
///   → placeholder tetap kosong dan tidak dicoba lagi; jalur insert terminal
///   lama menjadi fallback persis seperti hari ini.
/// - update berkala gagal → pelacakan berhenti (`failed_id` mengingat baris
///   basi yang masih ada); jalur terminal menghapus baris basi itu lalu
///   insert final, jadi riwayat tidak pernah berakhir ganda parsial+final
///   dari satu turn yang selesai normal.
/// - turn sub agent (`persist=false`): `enabled=false`, tidak pernah menulis.
///
/// Penulisan dibatasi [`streaming_flush_due`], jadi biaya tambahannya paling
/// banyak satu UPDATE per detik / 512 byte pertumbuhan selama streaming.
struct StreamPlaceholder<I, U, D>
where
    I: FnMut(&str) -> Result<String, String>,
    U: FnMut(&str, &str, i64) -> Result<(), String>,
    D: FnMut(&str) -> Result<(), String>,
{
    enabled: bool,
    insert: I,
    update: U,
    delete: D,
    /// Id baris placeholder hidup yang boleh di-update.
    id: Option<String>,
    /// Pembuatan sudah pernah dicoba: gagal sekali = tidak dicoba lagi
    /// (penyebab tersering adalah sesi terhapus, yang tidak sembuh sendiri;
    /// insert terminal tetap menjadi fallback).
    create_attempted: bool,
    /// Id baris basi: pembuatan berhasil tapi update berkala gagal, jadi
    /// baris masih ada di DB dengan teks parsial terakhir yang tertulis.
    /// Jalur terminal menghapusnya sebelum insert final.
    failed_id: Option<String>,
    last_write: Instant,
    bytes_at_last_write: usize,
}

impl<I, U, D> StreamPlaceholder<I, U, D>
where
    I: FnMut(&str) -> Result<String, String>,
    U: FnMut(&str, &str, i64) -> Result<(), String>,
    D: FnMut(&str) -> Result<(), String>,
{
    fn new(enabled: bool, insert: I, update: U, delete: D, now: Instant) -> Self {
        Self {
            enabled,
            insert,
            update,
            delete,
            id: None,
            create_attempted: false,
            failed_id: None,
            last_write: now,
            bytes_at_last_write: 0,
        }
    }

    /// Beri tahu pelacak bahwa satu delta teks baru tiba. `committed` adalah
    /// teks putaran-putaran sebelumnya yang sudah ter-append ke `final_text`;
    /// `current` adalah akumulasi `answer` putaran berjalan. Gabungan
    /// keduanya persis teks yang sedang dilihat pengguna.
    ///
    /// Pembuatan placeholder ditunda sampai `current` berisi teks
    /// non-kosong (spasi saja — yang di akhir putaran juga tidak ter-append
    /// ke `final_text`), supaya turn tool-only yang belum bicara apa pun
    /// tidak membuat baris assistant kosong.
    fn on_delta(&mut self, committed: &str, current: &str, now: Instant) {
        if !self.enabled {
            return;
        }
        let total_len = committed.len() + current.len();
        if self.id.is_none() {
            if self.create_attempted || self.failed_id.is_some() {
                return;
            }
            if current.trim().is_empty() {
                return;
            }
            self.create_attempted = true;
            let mut text = String::with_capacity(total_len);
            text.push_str(committed);
            text.push_str(current);
            if let Ok(id) = (self.insert)(&text) {
                self.id = Some(id);
                self.last_write = now;
                self.bytes_at_last_write = total_len;
            }
            return;
        }
        let bytes_since = total_len.saturating_sub(self.bytes_at_last_write);
        let elapsed_ms =
            u64::try_from(now.duration_since(self.last_write).as_millis()).unwrap_or(u64::MAX);
        if !streaming_flush_due(elapsed_ms, bytes_since) {
            return;
        }
        // Putaran berjalan whitespace-only DAN gabungan teks tidak tumbuh
        // sama sekali sejak tulisan terakhir (total == stamp terakhir):
        // konten yang akan ditulis identik dengan yang sudah ada di DB —
        // jangan tulis ulang. Stamp sengaja TIDAK diubah, jadi delta teks
        // nyata berikutnya tetap flush-due oleh waktu. Akuntansi aman di
        // batas putaran: whitespace putaran ini tidak ter-append ke
        // committed di akhir putaran, jadi committed tidak pernah mundur
        // dan bytes_since putaran berikutnya hanya menghitung pertumbuhan
        // committed + teks nyata (saturating_sub menjaga sisanya).
        if current.trim().is_empty() && total_len == self.bytes_at_last_write {
            return;
        }
        let id = self.id.clone().unwrap_or_default();
        let mut text = String::with_capacity(total_len);
        text.push_str(committed);
        text.push_str(current);
        match (self.update)(&id, &text, 0) {
            Ok(()) => {
                self.last_write = now;
                self.bytes_at_last_write = total_len;
            }
            // Berhenti mencoba menulis berkala; baris yang sudah ada tetap
            // di DB sampai jalur terminal membersihkannya (lihat `failed_id`).
            Err(_) => {
                self.failed_id = self.id.take();
            }
        }
    }

    /// Bersihkan placeholder (hidup MAUPUN baris basi `failed_id`) bila teks
    /// terminal kosong total. Secara konstruksi cabang ini tak tercapai
    /// bersama placeholder (placeholder hanya lahir dari delta non-kosong
    /// yang ikut ter-append ke `final_text`), jadi ini pertahanan satu baris
    /// terakhir: baris kosong tidak boleh tertinggal sebagai bubble
    /// assistant di riwayat. Baris basi ikut dibersihkan demi kelengkapan —
    /// isinya pun teks non-kosong secara konstruksi, jadi penghapusan di
    /// sini sama defensifnya.
    fn discard_if_empty(&mut self, final_text: &str) {
        if !final_text.trim().is_empty() {
            return;
        }
        if let Some(id) = self.id.take() {
            let _ = (self.delete)(&id);
        }
        if let Some(id) = self.failed_id.take() {
            let _ = (self.delete)(&id);
        }
    }

    /// Ambil (id placeholder hidup, id baris basi) untuk jalur persist
    /// terminal [`persist_final`].
    fn finish_ids(&mut self) -> (Option<String>, Option<String>) {
        (self.id.take(), self.failed_id.take())
    }
}

/// Hasil [`persist_final`]: tersimpan, dilewati karena sesi terhapus di
/// tengah turn (semantik T3b lama: tetap Done, tanpa error), atau gagal
/// simpan sungguhan dengan baris sesi masih ada (terminal error lama).
#[derive(Debug, PartialEq)]
enum PersistOutcome {
    Saved(String),
    SkippedDeleted,
    Failed(String),
}

/// Persist terminal satu turn — satu-satunya titik tulis assistant di akhir
/// turn, menangani tiga bentuk:
/// 1. placeholder hidup → UPDATE barisnya dengan teks final (termasuk marker
///    batal/deadline/stream-error yang sudah ter-append pemanggil) + token
///    final, tanpa INSERT kedua.
/// 2. placeholder basi (`failed_placeholder`) atau update terminal gagal →
///    hapus baris basi itu (best-effort), lalu INSERT final.
/// 3. tidak ada placeholder → INSERT final, persis jalur lama.
///
/// Guard sesi-terhapus T3b berlaku untuk KEDUA bentuk tulis: `session_exists`
/// dicek sebelum update maupun insert; sesi yang hilang di antara cek dan
/// tulis (TOCTOU) dideteksi oleh cek ulang setelah error tulis — baris sesi
/// kini hilang = `SkippedDeleted` persis jalur-skip lama (jatuh ke Done yang
/// sama, tanpa ev.error), baris masih ada = `Failed` (terminal error lama:
/// "Jawaban diterima tetapi gagal disimpan: …"). Semantik jalur insert
/// dipertahankan byte-for-byte; yang berubah hanyalah placeholder hidup
/// mengganti INSERT dengan UPDATE.
#[allow(clippy::too_many_arguments)]
fn persist_final<E, I, U, D>(
    session_id: &str,
    final_text: &str,
    tokens: i64,
    placeholder: Option<&str>,
    failed_placeholder: Option<&str>,
    enabled: bool,
    session_exists: E,
    insert: I,
    update: U,
    delete: D,
) -> PersistOutcome
where
    E: Fn(&str) -> bool,
    I: FnOnce(&str, &str, i64) -> Result<String, String>,
    U: FnOnce(&str, &str, i64) -> Result<(), String>,
    D: FnOnce(&str) -> Result<(), String>,
{
    if !enabled {
        return PersistOutcome::Saved(String::new());
    }
    if !session_exists(session_id) {
        return PersistOutcome::SkippedDeleted;
    }
    if let Some(id) = placeholder {
        if update(id, final_text, tokens).is_ok() {
            return PersistOutcome::Saved(id.to_string());
        }
        // Update terminal gagal: buang baris basi itu lalu jatuh ke insert.
        // Risiko diterima (M3): kalau delete ini gagal DAN insert sukses,
        // tersisa pasangan parsial+final yang ganda — sempit, dan prioritas
        // tetap "teks final tidak pernah hilang" di atas "tidak pernah
        // ganda". Perilaku ini dipin di test delete-gagal persist_final.
        let _ = delete(id);
    } else if let Some(id) = failed_placeholder {
        // Baris parsial basi dari update berkala yang gagal: hapus supaya
        // turn yang selesai normal tidak meninggalkan bubble ganda.
        // Risiko diterima yang sama seperti di atas bila delete gagal:
        // insert tetap jalan, pasangan ganda parsial+final mungkin tersisa.
        let _ = delete(id);
    }
    match insert(session_id, final_text, tokens) {
        Ok(id) => PersistOutcome::Saved(id),
        Err(e) => {
            if session_exists(session_id) {
                PersistOutcome::Failed(e)
            } else {
                PersistOutcome::SkippedDeleted
            }
        }
    }
}

fn run_chat(req: ChatRequest, ev: &dyn Events, opts: RunOpts) -> Result<String, String> {
    let session_id = req.session_id.clone();
    // Satu run hidup per sesi pada live (non-subagent) jalan: run kedua
    // ditolak sebelum prepare/panggilan provider apa pun, persis terminal
    // tunggalnya jalur Err prepare di bawah. Sub agent memakai flag induk
    // bersama dan tidak melewati gerbang ini.
    let cancel = if let Some(shared) = opts.shared_cancel.clone() {
        shared
    } else {
        match try_register_chat_cancel(&session_id) {
            Some(flag) => flag,
            None => {
                let msg = "Sesi ini sudah memiliki chat yang berjalan…";
                ev.error(msg);
                return Err(msg.to_string());
            }
        }
    };
    let _guard = CancelGuard {
        session_id: session_id.clone(),
        flag: cancel.clone(),
    };
    // Pengadopsi (tombstone dari request_cancel yang mendahului run ini,
    // flag run sebelumnya yang sedang selesai, atau flag bersama induk yang
    // sudah batal) keluar **di sini**: sebelum prepare, reply quotes,
    // memory prepare, shell::active(), mkdir, dan Hub::start_enabled().
    // Terminalnya persis terminal batal-tanpa-teks di seksi akhir: satu
    // Done kosong, tanpa persist, tanpa error. Run segar (flag false)
    // tidak terpengaruh.
    if cancel.load(Ordering::SeqCst) {
        ev.done("");
        return Ok(String::new());
    }
    let depth = opts.depth;
    let permission_session = opts
        .permission_session
        .clone()
        .unwrap_or_else(|| session_id.clone());

    // Provider + model dipasangkan oleh resolver terhadap baris sesi
    // tersimpan (lihat provider::resolve_provider_model): model sesi lama
    // tidak lagi terbawa ke provider pengganti.
    let (p, model, mut msgs) = match prepare(&req, &session_id) {
        Ok(v) => v,
        Err(e) => {
            ev.error(&e);
            return Err(e);
        }
    };

    // Reply: ubah metadata `reply_to` menjadi kutipan teks yang dilihat model.
    apply_reply_quotes(&mut msgs);

    // Ringkas riwayat lama sebelum dikirim. Anggarannya otomatis mengikuti
    // jendela konteks model, jadi model 128k tidak dipaksa meringkas di 24k
    // dan model kecil tidak kena error konteks.
    let budget = effective_context_budget(&p, &model);

    // Root workspace untuk tool berkas sesi ini. Dihitung sekali di awal
    // (bukan dibaca ulang tiap tool) supaya perubahan setelan global di
    // tengah jalan tidak membuat satu sesi berpindah folder di tengah tugas.
    // Dipakai juga oleh kartu memori agar path yang dilihat model sama
    // dengan path yang dipakai tool.
    let tool_root = req.root();

    // Kartu memori dibangun dari riwayat LENGKAP, sebelum `memory::prepare`
    // membuang/meringkas pesan. Berisi path workspace + skill persis (juga
    // dipakai walau pengguna mengganti system prompt) dan ringkasan tetap
    // berisi tujuan/keputusan/path yang tidak ikut terkompresi.
    let memory_card = memory::context_section_for(
        &msgs,
        budget,
        &paths::agent_workspace_display_at(&tool_root),
    );
    match msgs.iter().position(|m| m.role == "system") {
        // Sub agent sudah punya instruksi khusus di system prompt-nya;
        // kartu ditambahkan supaya ia tetap tahu workspace & skill yang sama.
        Some(i) => {
            msgs[i].content.push_str("\n\n");
            msgs[i].content.push_str(&memory_card);
        }
        None => {
            let mut system = with_session_workspace(system_prompt_with_skills(), &tool_root);
            system.push_str("\n\n");
            system.push_str(&memory_card);
            msgs.insert(0, ChatMsg::plain("system", &system));
        }
    }

    if settings::auto_summary() {
        msgs = memory::prepare(&p, &model, &session_id, msgs, budget, &cancel);
    }

    let shell = match shell::active() {
        Ok(s) => s,
        Err(e) => {
            ev.error(&e);
            return Err(e);
        }
    };

    let max_tool_rounds = settings::max_tool_rounds();
    let tool_output_chars = settings::tool_output_chars();
    let mut final_text = String::new();
    let mut rounds = 0usize;
    // Token dari setiap putaran dijumlahkan: satu jawaban bisa terdiri dari
    // puluhan panggilan provider (tiap putaran tool = 1 permintaan).
    let mut total_tokens: i64 = 0;
    let mut effective_budget = budget;
    let mut context_retries = 0usize;
    let platform = platform();

    let _ = std::fs::create_dir_all(&tool_root);

    // Tool MCP hanya untuk chat utama. Sub agent tidak boleh menyalakan
    // server MCP baru (bisa jadi puluhan proses) dan sudah punya tool sendiri.
    let mut mcp_hub = if depth == 0 {
        mcp::Hub::start_enabled()
    } else {
        mcp::Hub::empty()
    };
    for e in &mcp_hub.errors {
        ev.output(&format!("MCP: {e}\n"));
    }

    // Deadline total: tanpa ini satu balasan bisa berjalan berjam-jam dan
    // terasa seperti freeze (apalagi kalau model/combo lambat).
    let started = Instant::now();
    let deadline = opts
        .deadline
        .unwrap_or_else(|| started + Duration::from_secs(settings::chat_timeout_secs()));
    ev.progress(0, &format!("Menyiapkan jawaban (konteks ±{budget} token)…"));

    // Placeholder persist streaming (C-M10): baris assistant dibuat saat
    // delta teks pertama putaran mana pun dan di-update berkala selama
    // streaming (lihat StreamPlaceholder). Terkunci pada `opts.persist` yang
    // sama dengan insert terminal: sub agent (`persist=false`) tidak pernah
    // menulis. Semua kegagalan placeholder ditelan pelacaknya sendiri —
    // turn tidak pernah gagal karenanya.
    let placeholder_session = session_id.clone();
    let mut placeholder = StreamPlaceholder::new(
        opts.persist,
        move |text: &str| {
            session::add_message_full(&placeholder_session, "assistant", text, "[]", None, 0)
                .map(|m| m.id)
        },
        |id: &str, text: &str, tokens: i64| session::update_message_content(id, text, tokens),
        |id: &str| session::delete_message(id),
        Instant::now(),
    );
    // Satu wiring persist_final untuk terminal normal DAN keluar-dini
    // best-effort (M4, mis. stream-open Err putaran >= 2): closure yang sama
    // di kedua tempat supaya tidak ada jalur tulis kedua yang menyimpang.
    let persist_with = |text: &str, tokens: i64, live: Option<&str>, failed: Option<&str>| {
        persist_final(
            &session_id,
            text,
            tokens,
            live,
            failed,
            opts.persist,
            |id| session::get(id).is_ok(),
            |sid, t, tok| {
                session::add_message_full(sid, "assistant", t, "[]", None, tok).map(|m| m.id)
            },
            |id, t, tok| session::update_message_content(id, t, tok),
            |id| session::delete_message(id),
        )
    };

    loop {
        if cancel.load(Ordering::SeqCst) {
            break;
        }
        if Instant::now() >= deadline {
            final_text.push_str(&format!(
                "\n\n_(Batas waktu {} menit tercapai. Naikkan 'Batas waktu chat' di Setelan → Agent kalau tugas belum selesai.)_",
                settings::chat_timeout_secs() / 60
            ));
            break;
        }
        let percent = ((rounds * 100) / max_tool_rounds.max(1)).min(99) as i32;
        ev.progress(
            percent,
            &format!(
                "Putaran {}/{} — menunggu model…",
                rounds + 1,
                max_tool_rounds
            ),
        );

        // Output tool dari putaran sebelumnya bisa membengkakkan konteks di
        // tengah tugas. Pangkas output paling lama, bukan pesan terbaru.
        memory::fit_tool_outputs(&mut msgs, effective_budget);
        let mcp_tools = mcp_hub.schemas_for(p.kind == "anthropic");
        let mut stream = match ai::ChatStream::open_with_tools_cancel(
            &p,
            &model,
            &msgs,
            platform,
            &mcp_tools,
            Some(cancel.clone()),
        ) {
            Ok(s) => s,
            Err(e)
                if settings::auto_summary()
                    // 5 kali: anggaran otomatis bisa jauh lebih besar dulu
                    // (mis. 120k), jadi perlu ruang turun (60→30→15→7→4k)
                    // sampai muat di model kecil.
                    && context_retries < 5
                    && effective_budget > settings::CONTEXT_BUDGET_MIN
                    && ai::is_context_error(&e) =>
            {
                if cancel.load(Ordering::SeqCst) || Instant::now() >= deadline {
                    break;
                }
                context_retries += 1;
                effective_budget = (effective_budget / 2).max(settings::CONTEXT_BUDGET_MIN);
                ev.progress(percent, "Konteks terlalu panjang — meringkas riwayat…");
                // `prepare` hanya menyaring pesan lama berdasarkan created_at
                // dan menyimpan urutan relatif, jadi aman dipanggil ulang.
                msgs = memory::prepare(&p, &model, &session_id, msgs, effective_budget, &cancel);
                continue;
            }
            // Batal masuk tepat saat open gagal (mis. pre-check sebelum
            // send): ini bukan error provider — biarkan seksi terminal yang
            // memutuskan Done-batal vs marker dari teks yang sudah ada.
            Err(_e) if cancel.load(Ordering::SeqCst) => {
                break;
            }
            Err(e) => {
                // M4: keluar dini yang mungkin SETELAH placeholder lahir
                // (putaran >= 2) — teks parsial yang sudah ter-stream tidak
                // boleh tertinggal tanpa marker sementara terminalnya
                // ev.error. Persist best-effort dengan marker yang sama
                // seperti stream_error, hasil persist DIABAIKAN (termasuk
                // Failed): terminal tetap tepat satu ev.error asli ini.
                // Tanpa teks/placeholder apa pun (putaran pertama) perilaku
                // lama persis: tidak ada yang disimpan.
                let (live_ph, failed_ph) = placeholder.finish_ids();
                if live_ph.is_some() || failed_ph.is_some() || !final_text.trim().is_empty() {
                    append_stream_error_marker(&mut final_text, &e);
                    let _ = persist_with(
                        &final_text,
                        total_tokens,
                        live_ph.as_deref(),
                        failed_ph.as_deref(),
                    );
                }
                ev.error(&e);
                return Err(e);
            }
        };
        let mut answer = String::new();
        let mut stream_error: Option<String> = None;
        while let Some(item) = stream.next() {
            if cancel.load(Ordering::SeqCst) || Instant::now() >= deadline {
                break;
            }
            match item {
                Ok(delta) => {
                    answer.push_str(&delta);
                    ev.delta(&delta);
                    // `final_text` = teks putaran sebelumnya yang sudah
                    // ter-append; `answer` = akumulasi putaran ini. Pelacak
                    // yang memutuskan kapan menulis (buat-sekali + throttle).
                    placeholder.on_delta(&final_text, &answer, Instant::now());
                }
                Err(e) => {
                    stream_error = Some(e);
                    break;
                }
            }
        }
        total_tokens += stream.usage_tokens();

        // Simpan semua teks dari tiap putaran (bukan hanya yang terakhir):
        // kalau ditimpa, jawaban yang sudah tampil mendadak menyusut.
        if !answer.trim().is_empty() {
            final_text.push_str(&answer);
        }
        if let Some(e) = stream_error {
            if final_text.trim().is_empty() {
                ev.error(&e);
                return Err(e);
            }
            // Teks parsial tetap disimpan, tapi jangan tampak utuh: error
            // providernya ikut tertulis di riwayat yang dibaca turn berikut.
            append_stream_error_marker(&mut final_text, &e);
            break;
        }
        let calls = stream.take_tool_calls();
        if calls.is_empty() || cancel.load(Ordering::SeqCst) {
            break;
        }
        if rounds >= max_tool_rounds {
            final_text.push_str(&format!(
                "\n\n_(Batas {max_tool_rounds} putaran tool tercapai. Naikkan di Setelan → Agent kalau tugas belum selesai.)_"
            ));
            break;
        }
        rounds += 1;

        // Sub agent dijalankan lebih dulu dan paralel, maksimal empat per
        // sesi per putaran. Event mereka dikirim lewat channel dan
        // **disalurkan ke UI dari thread utama** (JNIEnv/state UI tidak boleh
        // dipakai lintas thread). Tool biasa tetap berjalan berurutan.
        let (chan_events, chan_rx) = ChannelEvents::new();
        let mut sub_results: HashMap<usize, (String, String, String)> = HashMap::new();
        let sub_indices: Vec<usize> = calls
            .iter()
            .enumerate()
            .filter(|(_, c)| c.name == "subagent")
            .map(|(i, _)| i)
            .collect();
        for batch in sub_indices.chunks(MAX_PARALLEL_SUBAGENTS) {
            std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for &idx in batch {
                    if cancel.load(Ordering::SeqCst) || Instant::now() >= deadline {
                        break;
                    }
                    let call = calls[idx].clone();
                    // Sub agent berjalan di sini (paralel), jadi penanda
                    // "sedang berjalan" harus dikirim sekarang — bukan di
                    // loop tool di bawah yang baru berjalan setelah semuanya
                    // selesai.
                    if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.arguments) {
                        if let Some(label) = tool_preview_label(&call.name, &args) {
                            ev.tool_start(&label);
                        }
                    }
                    let cev = chan_events.clone();
                    let cancel2 = cancel.clone();
                    let p2 = p.clone();
                    let model2 = model.clone();
                    let session2 = session_id.clone();
                    let perm2 = permission_session.clone();
                    let depth2 = depth;
                    let out_chars = tool_output_chars;
                    let deadline2 = deadline;
                    // Sub agent mewarisi workspace induk. Tanpa ini ia
                    // memakai workspace global dan bisa mengubah folder lain.
                    let ws2 = tool_root.clone();
                    handles.push((
                        idx,
                        scope.spawn(move || {
                            let args: serde_json::Value =
                                serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}));
                            let task = args
                                .get("task")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let label = format!("subagent {}", tail_chars(task.clone(), 100));
                            let msg = if task.trim().is_empty() {
                                "Tugas sub agent kosong.".to_string()
                            } else {
                                run_subagent(
                                    &session2, &perm2, &p2, &model2, &task, depth2, &cancel2, &cev,
                                    out_chars, &ws2, deadline2,
                                )
                            };
                            (label, msg.clone(), msg)
                        }),
                    ));
                }

                // Penting: kartu persetujuan/pertanyaan dari sub agent harus
                // sampai ke UI **selagi** thread-nya menunggu jawaban. Kalau
                // `drain` ditunda sampai semua thread selesai, kartu baru
                // muncul setelah 5 menit timeout dan jawabannya terlambat.
                // Thread-thread sub agent memakai `ChannelEvents`, jadi aman
                // dibaca dari sini; `ev` tetap dipanggil di thread utama.
                while !handles.iter().all(|(_, h)| h.is_finished()) {
                    drain(&chan_rx, ev);
                    std::thread::sleep(Duration::from_millis(10));
                }
                drain(&chan_rx, ev);

                for (idx, handle) in handles {
                    let label = format!("subagent #{idx}");
                    match handle.join() {
                        Ok(result) => {
                            sub_results.insert(idx, result);
                        }
                        Err(_) => {
                            // Thread panic tidak boleh berubah menjadi pesan
                            // generik "tidak berjalan" tanpa sebab.
                            let msg = format!("Sub agent panic saat menjalankan {label}.");
                            ev.tool(&label, &msg);
                            sub_results.insert(idx, (label, msg.clone(), msg));
                        }
                    }
                }
            });
        }
        drain(&chan_rx, ev);

        let call_count = calls.len();
        for (tool_index, call) in calls.into_iter().enumerate() {
            if cancel.load(Ordering::SeqCst) || Instant::now() >= deadline {
                break;
            }
            ev.progress(
                percent,
                &format!("Tool {}/{} berjalan…", tool_index + 1, call_count),
            );
            let args: serde_json::Value =
                serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}));
            let arg = |key: &str| {
                args.get(key)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };

            // Kabari UI bahwa langkah ini SEDANG berjalan, sebelum aksinya
            // dieksekusi. Tanpa ini pengguna hanya melihat daftar tool setelah
            // semuanya selesai — untuk perintah `apt install` yang butuh
            // semenit, layar tampak diam tanpa penjelasan.
            //
            // Label harus sama persis dengan yang dikirim lewat `ev.tool(...)`
            // di bawah, karena UI mencocokkan awal & akhir langkah dari label.
            // Sub agent sudah mendapat penandanya saat thread-nya dijalankan.
            if call.name != "subagent" {
                if let Some(preview) = tool_preview_label(&call.name, &args) {
                    ev.tool_start(&preview);
                }
            }

            // Konteks tool berkas: root sesi ini + alias path di lingkungan
            // tool (Android melihat workspace sebagai `/root/storage`).
            let tool_ctx = tools::Ctx {
                root: &tool_root,
                alias: tools_alias(),
                session: &permission_session,
            };
            // Dicek sebelum match: guard `match` tidak boleh meminjam
            // `mcp_hub` sambil arm-nya memanggil `mcp_hub.call`.
            let is_mcp_tool = mcp_hub.is_tool(&call.name);

            let (tool_label, display, output) = match call.name.as_str() {
                // ── Tool berkas terstruktur ──────────────────────────────
                //
                // Path di-resolve oleh core (bukan shell), jadi batas
                // workspace benar-benar ditegakkan: `..`, path absolut di
                // luar root, dan symlink keluar ditolak atau minta izin.
                "list_files" => {
                    let label = format!("list_files {}", arg("path"));
                    match tools::list_files(&tool_ctx, ev, &cancel, &args) {
                        Ok((full, model_out)) => (label, full, model_out),
                        Err(e) => (label, e.clone(), e),
                    }
                }
                "read_file" => {
                    let label = format!("read_file {}", arg("path"));
                    match tools::read_file(&tool_ctx, ev, &cancel, &args) {
                        Ok((full, model_out)) => (label, full, model_out),
                        Err(e) => (label, e.clone(), e),
                    }
                }
                "write_file" => {
                    let label = format!("write_file {}", arg("path"));
                    match tools::write_file(&tool_ctx, ev, &cancel, &args) {
                        Ok((full, model_out)) => (label, full, model_out),
                        Err(e) => (label, e.clone(), e),
                    }
                }
                "delete_path" => {
                    let label = format!("delete_path {}", arg("path"));
                    match tools::delete_path(&tool_ctx, ev, &cancel, &args) {
                        Ok((full, model_out)) => (label, full, model_out),
                        Err(e) => (label, e.clone(), e),
                    }
                }
                "install_skill" => {
                    let url = arg("url");
                    let label = format!("install_skill {url}");
                    let msg = if url.trim().is_empty() {
                        "URL skill kosong.".to_string()
                    } else {
                        match ui::ask_approval(
                            ev,
                            &permission_session,
                            "Pasang skill",
                            &url,
                            &format!(
                                "Unduh SKILL.md / repo dan simpan ke {}.",
                                skill_location_hint()
                            ),
                            &cancel,
                        ) {
                            Ok(true) => match skill::install_from_url(&url) {
                                Ok(m) => m,
                                Err(e) => format!("Gagal memasang skill: {e}"),
                            },
                            Ok(false) => "Ditolak pengguna.".to_string(),
                            Err(e) => format!("Gagal meminta persetujuan: {e}"),
                        }
                    };
                    (label, msg.clone(), msg)
                }
                "delete_skill" => {
                    let name = arg("name");
                    let label = format!("delete_skill {name}");
                    let msg = match ui::ask_approval(
                        ev,
                        &permission_session,
                        "Hapus skill",
                        &name,
                        "Folder skill dan konfigurasinya akan dihapus.",
                        &cancel,
                    ) {
                        Ok(true) => match skill::delete(&name) {
                            Ok(()) => format!("Skill '{name}' dihapus."),
                            Err(e) => format!("Gagal menghapus skill: {e}"),
                        },
                        Ok(false) => "Ditolak pengguna.".to_string(),
                        Err(e) => format!("Gagal meminta persetujuan: {e}"),
                    };
                    (label, msg.clone(), msg)
                }
                "edit_skill" => {
                    let name = arg("name");
                    let content = arg("content");
                    let label = format!("edit_skill {name}");
                    let msg = match ui::ask_approval(
                        ev,
                        &permission_session,
                        "Ubah skill",
                        &name,
                        &format!(
                            "Timpa SKILL.md. Isi baru:\n{}",
                            tail_chars(content.clone(), 800)
                        ),
                        &cancel,
                    ) {
                        Ok(true) => match skill::edit(&name, &content) {
                            Ok(m) => format!("Skill diperbarui: {m}."),
                            Err(e) => format!("Gagal mengubah skill: {e}"),
                        },
                        Ok(false) => "Ditolak pengguna.".to_string(),
                        Err(e) => format!("Gagal meminta persetujuan: {e}"),
                    };
                    (label, msg.clone(), msg)
                }
                "set_skill_config" => {
                    let name = arg("name");
                    let key = arg("key");
                    let value = arg("value");
                    let label = format!("set_skill_config {name} {key}={value}");
                    let config_hint =
                        format!("{}/{name}/config.json", paths::agent_config_dir_display());
                    let msg = match ui::ask_approval(
                        ev,
                        &permission_session,
                        "Ubah konfigurasi skill",
                        &name,
                        &format!("{key} = {value} (disimpan di {config_hint})"),
                        &cancel,
                    ) {
                        Ok(true) => match skill::set_config(&name, &key, &value) {
                            Ok(v) => format!("Konfigurasi tersimpan: {v}."),
                            Err(e) => format!("Gagal menyimpan konfigurasi: {e}"),
                        },
                        Ok(false) => "Ditolak pengguna.".to_string(),
                        Err(e) => format!("Gagal meminta persetujuan: {e}"),
                    };
                    (label, msg.clone(), msg)
                }
                "ask_user" => {
                    let question = arg("question");
                    let options: Vec<String> = args
                        .get("options")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let label = format!("ask_user: {question}");
                    let msg = if options.len() < 2 {
                        "Minimal dua pilihan jawaban diperlukan.".to_string()
                    } else {
                        let mut paths_in: Vec<String> = args
                            .get("files")
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let single = arg("file");
                        if !single.trim().is_empty() {
                            paths_in.push(single);
                        }
                        paths_in.truncate(5);
                        let files = paths_in
                            .iter()
                            .filter_map(|p| ui::file_preview_in(Some(tool_root.as_path()), p))
                            .collect();
                        match ui::ask_question(
                            ev,
                            &permission_session,
                            &question,
                            &options,
                            files,
                            &cancel,
                        ) {
                            Ok(Some(index)) => format!(
                                "Pengguna memilih: {}",
                                options.get(index).cloned().unwrap_or_default()
                            ),
                            Ok(None) => "Tidak ada jawaban dari pengguna.".to_string(),
                            Err(e) => format!("Gagal bertanya: {e}"),
                        }
                    };
                    (label, msg.clone(), msg)
                }
                "subagent" => sub_results.remove(&tool_index).unwrap_or_else(|| {
                    let msg = "Sub agent tidak berjalan (dibatalkan atau melewati batas waktu)."
                        .to_string();
                    ("subagent".to_string(), msg.clone(), msg)
                }),
                // ── Tool MCP ────────────────────────────────────────────
                //
                // Server MCP bisa mengubah aplikasi lain (mis. rustudio:
                // edit place, jalankan Luau), jadi diperlakukan seperti
                // shell: minta izin dulu, dengan opsi "sesi ini".
                _ if is_mcp_tool => {
                    let label = call.name.clone();
                    let detail = tail_chars(args.to_string(), 800);
                    let msg = match ui::ask_approval_scoped(
                        ev,
                        &permission_session,
                        "Jalankan tool MCP",
                        &label,
                        &detail,
                        true,
                        &cancel,
                    ) {
                        Ok(a) if a.allowed() => match mcp_hub.call(&label, &args) {
                            Ok(out) => out,
                            Err(e) => format!("Gagal menjalankan tool MCP: {e}"),
                        },
                        Ok(_) => "Ditolak pengguna.".to_string(),
                        Err(e) => format!("Gagal meminta persetujuan: {e}"),
                    };
                    (label.clone(), msg.clone(), msg)
                }
                _ => {
                    let command = arg("command");
                    // Timeout per panggilan: model boleh menaikkan untuk
                    // pekerjaan lama (render/build/instalasi), dijepit ke
                    // rentang setelan. Tanpa ini berlaku setelan pengguna.
                    let effective_timeout_secs = effective_tool_timeout(&args);
                    if command.trim().is_empty() {
                        // Jangan `continue`: kalau tidak ada pasangan
                        // tool_call/tool_result, model bisa mengulang tool
                        // kosong yang sama sampai habis batas putaran.
                        let msg = "(model mengirim perintah kosong; tool dilewati)".to_string();
                        ("(perintah kosong)".to_string(), msg.clone(), msg)
                    } else if let Err(denied) = ensure_shell_allowed(
                        ev,
                        &cancel,
                        &permission_session,
                        &command,
                        &tool_root,
                        effective_timeout_secs,
                    ) {
                        // Ditolak: jangan jalankan apa pun, tapi tetap kirim
                        // hasil tool supaya model tahu dan bisa menyesuaikan,
                        // bukan mengulang perintah yang sama terus.
                        (command.clone(), denied.clone(), denied)
                    } else {
                        // Perintah dijalankan di workspace sesi ini, bukan
                        // folder global: dua sesi bisa berjalan bersamaan.
                        match shell.exec_in_with_timeout(
                            &command,
                            Some(&tool_root),
                            &cancel,
                            &mut |chunk| ev.output(chunk),
                            Some(Duration::from_secs(effective_timeout_secs)),
                        ) {
                            Ok(outcome) => {
                                let full = outcome.report();
                                // Terminal boleh menampilkan lebih banyak;
                                // konteks model dibatasi supaya tidak cepat penuh.
                                (
                                    command.clone(),
                                    tail_chars(full.clone(), 20_000),
                                    tail_chars(full, tool_output_chars),
                                )
                            }
                            Err(e) => {
                                let msg = format!("Gagal menjalankan perintah: {e}");
                                (command.clone(), msg.clone(), msg)
                            }
                        }
                    }
                }
            };
            ev.tool(&tool_label, &display);

            if p.kind == "anthropic" {
                // Teks jawaban putaran ini disimpan bersama tool_call pertama.
                // Tanpa ini model tidak melihat kalimat yang barusan ia tulis
                // di dekat hasil tool-nya, sehingga giliran berikutnya ia tidak
                // bisa mengoreksi klaimnya sendiri.
                let mut blocks = Vec::new();
                if tool_index == 0 && !answer.trim().is_empty() {
                    blocks.push(json!({ "type": "text", "text": answer }));
                }
                blocks.push(json!({
                    "type": "tool_use",
                    "id": call.id.clone(),
                    "name": call.name,
                    "input": args,
                }));
                msgs.push(ChatMsg {
                    role: "assistant".into(),
                    content: String::new(),
                    blocks: Some(json!(blocks)),
                    tool_calls: None,
                    tool_call_id: None,
                    id: None,
                    created_at: None,
                    reply_to: None,
                });
                msgs.push(ChatMsg {
                    role: "user".into(),
                    content: String::new(),
                    blocks: Some(json!([{
                        "type": "tool_result",
                        "tool_use_id": call.id,
                        "content": output,
                    }])),
                    tool_calls: None,
                    tool_call_id: None,
                    id: None,
                    created_at: None,
                    reply_to: None,
                });
            } else {
                let name = if call.name.is_empty() {
                    "run_command"
                } else {
                    &call.name
                };
                msgs.push(ChatMsg {
                    role: "assistant".into(),
                    // Sama seperti cabang Anthropic: kalimat dari putaran ini
                    // ikut terkirim supaya riwayat yang dilihat model lengkap.
                    content: if tool_index == 0 {
                        answer.clone()
                    } else {
                        String::new()
                    },
                    tool_calls: Some(json!([{
                        "id": call.id.clone(),
                        "type": "function",
                        "function": { "name": name, "arguments": call.arguments },
                    }])),
                    tool_call_id: None,
                    blocks: None,
                    id: None,
                    created_at: None,
                    reply_to: None,
                });
                msgs.push(ChatMsg {
                    role: "tool".into(),
                    content: output,
                    tool_calls: None,
                    tool_call_id: Some(call.id),
                    blocks: None,
                    id: None,
                    created_at: None,
                    reply_to: None,
                });
            }
        }
    }

    if final_text.trim().is_empty() {
        // Defensif (C-M10): placeholder hanya bisa lahir dari delta teks
        // non-kosong yang ikut ter-append ke `final_text`, jadi tak tercapai
        // bersamanya — batal-tanpa-teks tetap Done("") tanpa baris assistant.
        placeholder.discard_if_empty(&final_text);
        if cancel.load(Ordering::SeqCst) {
            // Stop dari pengguna sebelum teks apa pun: bukan error di kedua
            // platform, dan tidak ada pesan asisten yang perlu disimpan.
            // Tipe terminal harus sama dengan batal-berteks (Done), hanya
            // isinya kosong; penjaga tunggal-terminal tetap satu Done ini.
            ev.done("");
            return Ok(String::new());
        }
        let msg = "Provider tidak mengirim jawaban.";
        ev.error(msg);
        return Err(msg.to_string());
    }

    // Penanda jujur: jawaban parsial setelah tombol Stop jangan terlihat
    // seperti pekerjaan yang tuntas.
    let canceled = cancel.load(Ordering::SeqCst);
    if canceled {
        final_text.push_str("\n\n_(Dihentikan pengguna sebelum selesai.)_");
    }

    // Statistik provider: jawaban dihitung 1 permintaan, plus tiap putaran
    // tool yang dijalankan.
    let _ = provider::record_usage(&p.id, total_tokens, 1 + rounds as i64);

    // Sub agent tidak menulis ke DB: sesinya hanya milik run ini dan tidak
    // tampil di daftar sesi pengguna.
    //
    // `total_tokens` ikut disimpan bersama pesannya: satu jawaban bisa terdiri
    // dari puluhan permintaan ke provider, dan angka itulah yang ditampilkan
    // di bubble chat. 0 (provider tanpa metadata `usage`) tetap 0 supaya UI
    // bisa membedakan "tidak diketahui" dari angka asli.
    // Persist terminal terpusat di `persist_final` (C-M10 + guard C-I3/T3b):
    // placeholder hidup di-UPDATE dengan teks final + token (bukan INSERT
    // kedua), baris basi dari update berkala yang gagal dihapus lalu INSERT,
    // tanpa placeholder INSERT persis seperti dulu. Guard sesi-terhapus dan
    // cek-ulang TOCTOU-nya hidup di dalam helper itu; di sini hanya
    // pemetaan hasil ke terminal lama: `SkippedDeleted` = Done yang sama
    // dengan id kosong, `Failed` = ev.error + Err yang sama.
    let (live_placeholder, failed_placeholder) = placeholder.finish_ids();
    let message_id = match persist_with(
        &final_text,
        total_tokens,
        live_placeholder.as_deref(),
        failed_placeholder.as_deref(),
    ) {
        PersistOutcome::Saved(id) => id,
        PersistOutcome::SkippedDeleted => String::new(),
        PersistOutcome::Failed(e) => {
            let msg = format!("Jawaban diterima tetapi gagal disimpan: {e}");
            ev.error(&msg);
            return Err(msg);
        }
    };
    ev.progress(100, if canceled { "Dihentikan" } else { "Selesai" });
    ev.done(&final_text);
    Ok(message_id)
}

/// Batas kedalaman sub agent: 0 = chat dari UI, 1 = sub agent, 2 = sub-sub.
///
/// Tanpa batas ini model bisa membuat sub agent yang membuat sub agent lagi
/// sampai stack/kuota provider habis.
const MAX_SUBAGENT_DEPTH: u32 = 2;

/// Maksimal sub agent yang berjalan bersamaan dalam satu sesi.
///
/// Proot di Android tetap serial lewat `TOOL_LOCK`, tapi riset/analisis yang
/// tidak memakai tool bisa berjalan bersamaan dan jauh lebih cepat.
const MAX_PARALLEL_SUBAGENTS: usize = 4;

/// Penomoran sesi sub agent supaya dua sub agent tidak pernah bentrok.
static SUBAGENT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Events milik sub agent: hasil akhirnya dikumpulkan menjadi tool result,
/// sedangkan progres/tool diteruskan ke UI induk dengan penanda `[sub]`
/// supaya pengguna tetap tahu sedang terjadi apa.
struct SubEvents<'a> {
    inner: &'a dyn Events,
    answer: RefCell<String>,
    tools: RefCell<Vec<String>>,
}

impl<'a> SubEvents<'a> {
    fn new(inner: &'a dyn Events) -> Self {
        Self {
            inner,
            answer: RefCell::new(String::new()),
            tools: RefCell::new(Vec::new()),
        }
    }

    /// Gabungkan jawaban + ringkasan tool menjadi satu tool result.
    fn report(&self) -> String {
        let answer = self.answer.borrow().trim().to_string();
        let tools = self.tools.borrow().clone();
        let mut out = if answer.is_empty() {
            "(sub agent tidak menghasilkan jawaban)".to_string()
        } else {
            answer
        };
        if !tools.is_empty() {
            out.push_str(&format!(
                "\n\n_(sub agent menjalankan {} tool: {})_",
                tools.len(),
                tools.join(", ")
            ));
        }
        out
    }
}

impl Events for SubEvents<'_> {
    fn delta(&self, text: &str) {
        self.answer.borrow_mut().push_str(text);
    }
    fn done(&self, text: &str) {
        // `answer` sudah terisi dari delta; pakai ini hanya kalau delta kosong
        // (stream gagal tepat setelah jawaban terakhir).
        if self.answer.borrow().trim().is_empty() {
            self.answer.borrow_mut().push_str(text);
        }
    }
    fn error(&self, message: &str) {
        self.inner.output(&format!("(sub agent) {message}\n"));
    }
    fn tool_start(&self, label: &str) {
        // Harus memakai awalan yang sama dengan `tool` di bawah supaya UI
        // (Android ActivityPanel / desktop activity log) bisa mencocokkan
        // awal dan akhir satu langkah tanpa jadi baris "selesai" seketika.
        self.inner.tool_start(&format!("sub:{label}"));
    }
    fn tool(&self, label: &str, display: &str) {
        self.tools.borrow_mut().push(label.to_string());
        self.inner.tool(&format!("sub:{label}"), display);
    }
    fn approval(&self, id: &str, action: &str, target: &str, detail: &str) -> bool {
        // Persetujuan skill tetap harus dijawab pengguna. Hasil emit
        // diteruskan apa adanya supaya waiter sub agent juga langsung
        // ditolak kalau kartu gagal sampai ke UI induk.
        self.inner.approval(id, action, target, detail)
    }
    fn approval_scoped(
        &self,
        id: &str,
        action: &str,
        target: &str,
        detail: &str,
        allow_session: bool,
    ) -> bool {
        // Sub agent memakai sesi induk untuk izin shell, jadi pilihan "untuk
        // sesi ini" harus tetap ada — kalau diteruskan sebagai `approval`
        // biasa, tombolnya hilang dan pengguna tidak bisa menaikkan izin
        // saat sub agent yang sedang bekerja.
        self.inner
            .approval_scoped(id, action, target, detail, allow_session)
    }
    fn question(
        &self,
        id: &str,
        question: &str,
        options: &[String],
        files: &[serde_json::Value],
    ) -> bool {
        self.inner.question(id, question, options, files)
    }
    fn progress(&self, percent: i32, label: &str) {
        self.inner.progress(percent, &format!("Sub agent: {label}"));
    }
    fn output(&self, text: &str) {
        self.inner.output(text);
    }
}

/// Jalankan satu sub agent: agent loop penuh (punya tool sendiri) dengan
/// tugas tunggal, tanpa menulis ke sesi pengguna.
///
/// Berhenti bersama induknya: flag cancel yang sama dipakai, jadi tombol Stop
/// pada chat utama langsung menghentikan sub agent-nya juga.
fn run_subagent(
    parent_session: &str,
    permission_session: &str,
    p: &AiProvider,
    model: &str,
    task: &str,
    depth: u32,
    cancel: &Arc<AtomicBool>,
    ev: &dyn Events,
    output_chars: usize,
    workspace: &std::path::Path,
    deadline: Instant,
) -> String {
    if depth + 1 > MAX_SUBAGENT_DEPTH {
        return format!(
            "Ditolak: sub agent sudah mencapai batas kedalaman ({MAX_SUBAGENT_DEPTH}). Kerjakan sendiri dengan run_command."
        );
    }
    if cancel.load(Ordering::SeqCst) {
        return "Dibatalkan pengguna.".to_string();
    }

    let seq = SUBAGENT_SEQ.fetch_add(1, Ordering::SeqCst);
    let session_id = format!("{parent_session}:sub{seq}");

    let mut system = format!(
        "{}\n\n---\nKamu sedang berjalan sebagai SUB AGENT milik Arka Agent. \
Tugasmu TERBATAS pada satu perintah dari agent utama di bawah ini. \
Kerjakan sampai selesai, verifikasi hasilnya dengan tool, lalu jawab ringkas \
berisi: (1) apa yang dikerjakan, (2) hasil verifikasi beserta exit code, \
(3) masalah yang ditemukan. JANGAN mengklaim selesai tanpa output tool yang \
membuktikannya. Jangan bertanya ke pengguna (tanya lewat agent utama). \
Kalau tugas di luar kemampuanmu, katakan terus terang.",
        with_session_workspace(system_prompt_with_skills(), workspace)
    );
    // Sub agent tidak mewarisi riwayat percakapan induk. Tanpa ini ia bisa
    // mengulang pekerjaan yang sudah selesai atau bertentangan dengan
    // keputusan yang sudah diambil pengguna di sesi yang sama.
    if let Ok((ringkasan, _, _)) = session::memory(parent_session) {
        if !ringkasan.trim().is_empty() {
            system.push_str("\n\n## Ringkasan sesi induk (baca sebelum bekerja)\n");
            system.push_str(&tail_chars(ringkasan, 2_400));
        }
    }
    let messages_json = json!([
        { "role": "system", "content": system },
        { "role": "user", "content": format!("Tugas: {task}") },
    ])
    .to_string();

    let req = ChatRequest {
        session_id,
        provider_id: p.id.clone(),
        model: model.to_string(),
        messages_json,
        workspace: workspace.to_string_lossy().to_string(),
    };
    let sub_ev = SubEvents::new(ev);
    ev.progress(0, "Sub agent mulai bekerja…");
    match run_chat(
        req,
        &sub_ev,
        RunOpts {
            shared_cancel: Some(cancel.clone()),
            depth: depth + 1,
            persist: false,
            // Izin shell dan kartu persetujuan memakai sesi induk (bukan
            // `"parent:subN"` yang langsung mati saat sub agent selesai).
            permission_session: Some(permission_session.to_string()),
            // Batas waktu tidak direset tiap sub agent, kalau tidak chat
            // bisa berjalan jauh lebih lama dari setelan pengguna.
            deadline: Some(deadline),
        },
    ) {
        Ok(_) => tail_chars(sub_ev.report(), output_chars),
        Err(e) => format!("Sub agent gagal: {e}"),
    }
}

/// Anggaran konteks untuk satu chat.
///
/// Selalu mengikuti jendela konteks model yang terdeteksi (60% ruangnya,
/// menyisakan tempat untuk jawaban baru dan system prompt), dengan lantai
/// [`settings::CONTEXT_BUDGET_MIN`] dan tanpa cap atas. Setelan manual lama
/// (`context_budget`/`context_auto` di DB) diabaikan. Kalau jendela model
/// tidak terdeteksi, dipakai [`settings::CONTEXT_BUDGET_FALLBACK`].
fn effective_context_budget(p: &AiProvider, model: &str) -> usize {
    match ai::context_window(p, model) {
        Some(window) => (window * 6 / 10).max(settings::CONTEXT_BUDGET_MIN),
        None => settings::CONTEXT_BUDGET_FALLBACK,
    }
}

/// Gerbang izin untuk `run_command`.
///
/// Shell tidak bisa dibatasi per path: perintah bebas bisa `cd /`, memakai
/// path absolut, atau memanggil `bash -c`. Jadi satu-satunya pilihan yang
/// jujur adalah meminta izin sebelum shell dijalankan, dengan dua tingkat:
/// sekali (hanya perintah ini) atau untuk sesi ini (sampai sesi ditutup).
///
/// `Ok(())` = boleh jalan.
/// Batas waktu satu panggilan `run_command` yang efektif (detik).
///
/// Model boleh mengisi `timeout_secs` untuk pekerjaan lama (render, build,
/// instalasi); nilainya dijepit ke rentang setelan yang sama supaya satu
/// panggilan tidak menggantung tanpa batas. Tanpa parameter itu, setelan
/// pengguna (`tool_timeout_secs`, bawaan 120) yang dipakai.
fn effective_tool_timeout(args: &serde_json::Value) -> u64 {
    if let Some(v) = args.get("timeout_secs") {
        if let Some(u) = v.as_u64() {
            return u.clamp(settings::TOOL_TIMEOUT_MIN, settings::TOOL_TIMEOUT_MAX);
        }
        if let Some(i) = v.as_i64() {
            return (i.max(0) as u64).clamp(settings::TOOL_TIMEOUT_MIN, settings::TOOL_TIMEOUT_MAX);
        }
    }
    settings::tool_timeout_secs()
}

fn ensure_shell_allowed(
    ev: &dyn Events,
    cancel: &AtomicBool,
    session_id: &str,
    command: &str,
    root: &std::path::Path,
    timeout_secs: u64,
) -> Result<(), String> {
    if sandbox::session_shell_allowed(session_id) {
        return Ok(());
    }
    let detail = format!(
        "Perintah ini akan dijalankan oleh shell di workspace:\n{}\n\n\
         Batas waktu perintah ini: {timeout_secs} detik.\n\n\
         `run_command` menjalankan shell bebas, jadi batas workspace TIDAK bisa \
         ditegakkan untuk perintah di dalamnya. Setujui hanya kalau kamu percaya \
         perintah ini.\n\n         - Izinkan sekali: hanya perintah ini yang berjalan.\n\
         - Izinkan untuk sesi ini: perintah berikutnya di sesi yang sama tidak \
           bertanya lagi sampai sesi ditutup.",
        root.display()
    );
    match ui::ask_approval_scoped(
        ev,
        session_id,
        "Jalankan perintah shell",
        &tail_chars(command.to_string(), 300),
        &detail,
        true,
        cancel,
    )? {
        ui::Approval::Deny => Err(
            "Ditolak pengguna: perintah shell tidak dijalankan. Jangan mengulanginya; \
             pakai tool berkas (list_files/read_file/write_file) atau tanyakan ke pengguna."
                .to_string(),
        ),
        ui::Approval::Once => Ok(()),
        ui::Approval::Session => {
            sandbox::grant_session_shell(session_id);
            Ok(())
        }
    }
}

/// Nama root workspace di lingkungan tempat tool berjalan.
///
/// Di Android, tool berjalan di dalam proot sehingga folder yang sama terlihat
/// sebagai `/root/storage`. Path itu harus dianggap "di dalam workspace",
/// kalau tidak setiap bacaan yang benar akan dianggap menembus batas.
fn tools_alias() -> Option<&'static str> {
    match paths::platform() {
        Some(Platform::Android) => Some("/root/storage"),
        _ => None,
    }
}

fn skill_location_hint() -> String {
    paths::agent_skills_dir_display()
}

/// Tambahkan penanda jujur error provider tengah-stream ke teks parsial,
/// mengikuti gaya penanda batal/deadline yang sudah ada.
fn append_stream_error_marker(final_text: &mut String, error: &str) {
    final_text.push_str(&format!("\n\n_(Provider error: {error})_"));
}

/// Resolve provider + model + riwayat pesan dari permintaan UI.
///
/// Provider/model dipasangkan lewat
/// [`provider::resolve_provider_model`] terhadap baris sesi tersimpan —
/// tidak lagi dua string bebas dari pemanggil.
fn prepare(
    req: &ChatRequest,
    session_id: &str,
) -> Result<(AiProvider, String, Vec<ChatMsg>), String> {
    let (p, model) = provider::resolve_provider_model(session_id, &req.provider_id, &req.model)?;
    let msgs: Vec<ChatMsg> = serde_json::from_str::<Vec<ChatMsg>>(&req.messages_json)
        .map_err(|e| format!("Riwayat pesan tidak valid: {e}"))?;
    Ok((p, model, msgs))
}

/// System prompt bawaan untuk platform aktif (dipakai UI "reset ke bawaan").
pub fn default_system_prompt() -> String {
    prompt::active_system_prompt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Double `Events` yang hanya merekam terminal (done/error), untuk
    /// membuktikan run_chat berhenti sebelum prepare/provider.
    #[derive(Default)]
    struct TerminalLog(Mutex<Vec<String>>);

    impl TerminalLog {
        fn entries(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    impl Events for TerminalLog {
        fn delta(&self, _: &str) {}
        fn done(&self, text: &str) {
            self.0.lock().unwrap().push(format!("done:{text}"));
        }
        fn error(&self, message: &str) {
            self.0.lock().unwrap().push(format!("error:{message}"));
        }
        fn tool(&self, _: &str, _: &str) {}
        fn approval(&self, _: &str, _: &str, _: &str, _: &str) -> bool {
            true
        }
        fn question(&self, _: &str, _: &str, _: &[String], _: &[serde_json::Value]) -> bool {
            true
        }
        fn progress(&self, _: i32, _: &str) {}
        fn output(&self, _: &str) {}
    }

    fn dummy_request(session_id: &str) -> ChatRequest {
        ChatRequest {
            session_id: session_id.to_string(),
            // Invalid di prepare bila sempat tercapai — terminal yang
            // teramati karenanya membuktikan run berhenti sebelum prepare.
            provider_id: "provider-hilang".to_string(),
            model: "model-x".to_string(),
            messages_json: "[]".to_string(),
            workspace: String::new(),
        }
    }

    #[test]
    fn reply_quote_ditambahkan_dan_menunjuk_pesan_tujuan() {
        let mut msgs = vec![
            ChatMsg::plain("user", "berapa 2+2?"),
            ChatMsg::plain("assistant", "4"),
            ChatMsg {
                role: "user".into(),
                content: "terima kasih".into(),
                tool_calls: None,
                tool_call_id: None,
                blocks: None,
                id: Some("m3".into()),
                created_at: None,
                reply_to: Some("m2".into()),
            },
        ];
        // Beri id pada pesan kedua supaya reply menunjuk ke sana.
        msgs[1].id = Some("m2".into());
        apply_reply_quotes(&mut msgs);

        let quoted = &msgs[2].content;
        assert!(
            quoted.starts_with("> Kutipan pesan asisten:"),
            "harus diawali kutipan: {quoted}"
        );
        assert!(quoted.contains("4"), "kutipan memuat isi pesan tujuan");
        assert!(quoted.ends_with("terima kasih"), "pesan asli tetap utuh");
    }

    #[test]
    fn reply_ke_id_tak_ditemukan_dibiarkan_polos() {
        let mut msgs = vec![
            ChatMsg::plain("user", "halo"),
            ChatMsg {
                role: "user".into(),
                content: "balasan".into(),
                tool_calls: None,
                tool_call_id: None,
                blocks: None,
                id: Some("m9".into()),
                created_at: None,
                reply_to: Some("tidak-ada".into()),
            },
        ];
        apply_reply_quotes(&mut msgs);
        assert_eq!(msgs[1].content, "balasan");
    }

    #[test]
    fn reply_yang_sudah_dikutip_tidak_dikutip_lagi() {
        let mut msgs = vec![
            ChatMsg::plain("user", "isi asli"),
            ChatMsg {
                role: "user".into(),
                content: "> Kutipan pesan pengguna:\n> isi asli\n\nbalasan".into(),
                tool_calls: None,
                tool_call_id: None,
                blocks: None,
                id: Some("m5".into()),
                created_at: None,
                reply_to: Some("m1".into()),
            },
        ];
        msgs[0].id = Some("m1".into());
        apply_reply_quotes(&mut msgs);
        assert!(msgs[1].content.starts_with("> Kutipan"));
        assert_eq!(msgs[1].content.matches("Kutipan").count(), 1);
    }

    #[test]
    fn quote_excerpt_meratakan_baris_dan_membatasi_panjang() {
        let pendek = reply_excerpt("a\nb\n\nc");
        assert_eq!(pendek, "a b c");

        let panjang = "x".repeat(500);
        let hasil = reply_excerpt(&panjang);
        assert!(hasil.ends_with('…'));
        assert!(hasil.chars().count() <= 201);
    }

    #[test]
    fn tail_chars_keeps_tail_and_marks_truncation() {
        let s = "abcdefghij".to_string();
        let t = tail_chars(s, 4);
        assert!(t.ends_with("ghij"));
        assert!(t.contains("terpotong"));
        assert_eq!(tail_chars("abc".to_string(), 10), "abc");
    }

    #[test]
    fn preview_label_sama_dengan_label_hasil() {
        // Label "sedang berjalan" harus bisa dicocokkan dengan label akhir,
        // jadi bentuknya diuji langsung di sini: perintah apa adanya,
        // tool skill dengan argumennya, dan perintah kosong tetap berlabel.
        let j = |v: serde_json::Value| v;
        assert_eq!(
            tool_preview_label("run_command", &j(json!({"command": "ls -la"}))).as_deref(),
            Some("ls -la")
        );
        assert_eq!(
            tool_preview_label("run_command", &j(json!({}))).as_deref(),
            Some("(perintah kosong)")
        );
        assert_eq!(
            tool_preview_label("install_skill", &j(json!({"url": "https://x/y"}))).as_deref(),
            Some("install_skill https://x/y")
        );
        assert_eq!(
            tool_preview_label(
                "set_skill_config",
                &j(json!({"name": "pdf", "key": "defaultMode", "value": "ultra"}))
            )
            .as_deref(),
            Some("set_skill_config pdf defaultMode=ultra")
        );
        assert_eq!(
            tool_preview_label("subagent", &j(json!({"task": "riset"}))).as_deref(),
            Some("subagent riset")
        );
    }

    #[test]
    fn tool_start_dikirim_sebelum_tool_selesai() {
        use crate::events::{drain, ChannelEvents, Events};
        use std::sync::Mutex;

        #[derive(Default)]
        struct Log(Mutex<Vec<String>>);
        impl Events for Log {
            fn delta(&self, _: &str) {}
            fn done(&self, _: &str) {}
            fn error(&self, _: &str) {}
            fn tool_start(&self, l: &str) {
                self.0.lock().unwrap().push(format!("start:{l}"));
            }
            fn tool(&self, l: &str, _: &str) {
                self.0.lock().unwrap().push(format!("done:{l}"));
            }
            fn approval(&self, _: &str, _: &str, _: &str, _: &str) -> bool {
                true
            }
            fn question(&self, _: &str, _: &str, _: &[String], _: &[serde_json::Value]) -> bool {
                true
            }
            fn progress(&self, _: i32, _: &str) {}
            fn output(&self, _: &str) {}
        }

        let (chan, rx) = ChannelEvents::new();
        chan.tool_start("ls");
        chan.tool("ls", "a.txt");
        let log = Log::default();
        drain(&rx, &log);
        assert_eq!(
            *log.0.lock().unwrap(),
            vec!["start:ls".to_string(), "done:ls".to_string()]
        );
    }

    #[test]
    fn cancel_flags_are_per_session() {
        forget_chat_cancel("s-a");
        forget_chat_cancel("s-b");
        let a = try_register_chat_cancel("s-a").expect("run pertama terdaftar");
        let b = try_register_chat_cancel("s-b").expect("run sesi lain terdaftar");
        request_cancel("s-a");
        assert!(a.load(Ordering::SeqCst));
        assert!(!b.load(Ordering::SeqCst));
        remove_chat_cancel("s-a", &a);
        // Flag yang sudah dilepas (run selesai) tidak lagi bisa dibatalkan
        // dari luar: request_cancel berikut hanya membuat tombstone baru
        // untuk run berikutnya, bukan menyalakan ulang Arc lama.
        request_cancel("s-a");
        assert!(a.load(Ordering::SeqCst));
        forget_chat_cancel("s-a");
        remove_chat_cancel("s-b", &b);
    }

    #[test]
    fn timeout_per_panggilan_dijepit_ke_rentang_setelan() {
        // Tanpa parameter: setelan (bawaan 120).
        assert_eq!(
            effective_tool_timeout(&json!({"command": "ls"})),
            crate::settings::tool_timeout_secs()
        );
        // Render lama: model boleh menaikkan sampai batas maksimum setelan.
        assert_eq!(
            effective_tool_timeout(&json!({"command": "render", "timeout_secs": 1800})),
            1800
        );
        assert_eq!(
            effective_tool_timeout(&json!({"timeout_secs": 999_999})),
            crate::settings::TOOL_TIMEOUT_MAX
        );
        // Nilai tidak masuk akal dijepit ke batas bawah / ditolak ke bawaan.
        assert_eq!(
            effective_tool_timeout(&json!({"timeout_secs": 0})),
            crate::settings::TOOL_TIMEOUT_MIN
        );
        assert_eq!(
            effective_tool_timeout(&json!({"timeout_secs": -5})),
            crate::settings::TOOL_TIMEOUT_MIN
        );
        assert_eq!(
            effective_tool_timeout(&json!({"timeout_secs": "lama"})),
            crate::settings::tool_timeout_secs()
        );
    }

    #[test]
    fn cancel_guard_removes_only_its_own_flag() {
        forget_chat_cancel("s-x");
        let old = try_register_chat_cancel("s-x").expect("run lama");
        remove_chat_cancel("s-x", &old);
        let new = try_register_chat_cancel("s-x").expect("run baru");
        // Guard run lama tidak boleh menghapus flag run baru.
        remove_chat_cancel("s-x", &old);
        request_cancel("s-x");
        assert!(new.load(Ordering::SeqCst));
        remove_chat_cancel("s-x", &new);
    }

    #[test]
    fn register_twice_live_second_refused() {
        forget_chat_cancel("s-dup-live");
        let first = try_register_chat_cancel("s-dup-live").expect("run pertama");
        assert!(!first.load(Ordering::SeqCst));
        assert!(
            try_register_chat_cancel("s-dup-live").is_none(),
            "run kedua untuk sesi yang sama harus ditolak saat run pertama hidup"
        );
        // Penolakan tidak mengganggu flag run pertama.
        request_cancel("s-dup-live");
        assert!(first.load(Ordering::SeqCst));
        remove_chat_cancel("s-dup-live", &first);
    }

    #[test]
    fn request_cancel_before_register_tombstone_adopted() {
        forget_chat_cancel("s-tomb");
        request_cancel("s-tomb");
        let flag = try_register_chat_cancel("s-tomb")
            .expect("tombstone harus diadopsi run yang mulai setelahnya");
        assert!(
            flag.load(Ordering::SeqCst),
            "run pengadopsi harus langsung melihat batal"
        );
        // Guard pengadopsi mencabut entri: run berikutnya bersih lagi.
        remove_chat_cancel("s-tomb", &flag);
        let fresh = try_register_chat_cancel("s-tomb").expect("run setelah tombstone");
        assert!(!fresh.load(Ordering::SeqCst));
        assert!(!Arc::ptr_eq(&fresh, &flag));
        remove_chat_cancel("s-tomb", &fresh);
    }

    #[test]
    fn finishing_flag_adopted_and_third_run_registers_fresh() {
        forget_chat_cancel("s-finishing");
        let first = try_register_chat_cancel("s-finishing").expect("run pertama");
        // Run pertama dibatalkan dan sedang selesai (guard belum jatuh).
        request_cancel("s-finishing");
        let second =
            try_register_chat_cancel("s-finishing").expect("flag run yang sedang selesai diadopsi");
        assert!(Arc::ptr_eq(&second, &first));
        assert!(
            second.load(Ordering::SeqCst),
            "pengadopsi keluar batal segera"
        );
        // Guard run pertama jatuh: entri map tercabut walau pengadopsi
        // masih memegang Arc yang sama secara lokal.
        remove_chat_cancel("s-finishing", &first);
        // Run ketiga sesudah itu mendaftarkan flag baru yang bersih.
        let third = try_register_chat_cancel("s-finishing").expect("run ketiga");
        assert!(!third.load(Ordering::SeqCst));
        assert!(!Arc::ptr_eq(&third, &first));
        // Guard pengadopsi yang jatuh belakangan tidak mencabut flag ketiga.
        remove_chat_cancel("s-finishing", &second);
        request_cancel("s-finishing");
        assert!(third.load(Ordering::SeqCst));
        remove_chat_cancel("s-finishing", &third);
    }

    #[test]
    fn forget_chat_cancel_removes_any_entry() {
        forget_chat_cancel("s-forget");
        let flag = try_register_chat_cancel("s-forget").expect("run");
        forget_chat_cancel("s-forget");
        let fresh = try_register_chat_cancel("s-forget").expect("run sesudah forget");
        assert!(!fresh.load(Ordering::SeqCst));
        assert!(!Arc::ptr_eq(&fresh, &flag));
        remove_chat_cancel("s-forget", &fresh);

        // Tombstone pun dilupakan: run berikut tidak mewarisi batal basi.
        request_cancel("s-forget");
        forget_chat_cancel("s-forget");
        let fresh = try_register_chat_cancel("s-forget").expect("run sesudah forget tombstone");
        assert!(!fresh.load(Ordering::SeqCst));
        remove_chat_cancel("s-forget", &fresh);
    }

    #[test]
    fn cancel_registry_recovers_from_poisoned_lock() {
        forget_chat_cancel("s-poison");
        let poison = std::thread::spawn(|| {
            let _g = cancel_map().lock().unwrap();
            panic!("racuni kunci registry batal");
        });
        assert!(poison.join().is_err());

        // Dengan `if let Ok` lama semua operasi berikut gagal diam-diam.
        let flag = try_register_chat_cancel("s-poison")
            .expect("registrasi harus pulih dari kunci teracuni");
        request_cancel("s-poison");
        assert!(flag.load(Ordering::SeqCst));
        remove_chat_cancel("s-poison", &flag);
        forget_chat_cancel("s-poison");
    }

    #[test]
    fn stream_error_marker_appended_to_partial_text() {
        let mut text = "jawaban parsial".to_string();
        append_stream_error_marker(&mut text, "koneksi putus di tengah");
        assert_eq!(
            text,
            "jawaban parsial\n\n_(Provider error: koneksi putus di tengah)_"
        );
    }

    #[test]
    fn run_chat_duplicate_live_session_refused_before_prepare() {
        forget_chat_cancel("s-refuse-int");
        let held = try_register_chat_cancel("s-refuse-int").expect("run pertama hidup");
        let ev = TerminalLog::default();

        let result = run_chat(dummy_request("s-refuse-int"), &ev, RunOpts::default());

        let err = result.expect_err("run kedua untuk sesi yang sama harus ditolak");
        assert!(
            err.contains("sudah memiliki chat yang berjalan"),
            "pesan penolakan harus menyebut chat berjalan: {err}"
        );
        assert_eq!(
            ev.entries(),
            vec!["error:Sesi ini sudah memiliki chat yang berjalan…".to_string()],
            "tepat satu ev.error (bukan pesan prepare), tanpa ev.done"
        );
        remove_chat_cancel("s-refuse-int", &held);
    }

    #[test]
    fn run_chat_tombstone_adopter_exits_before_prepare() {
        forget_chat_cancel("s-adopt-int");
        request_cancel("s-adopt-int");
        let ev = TerminalLog::default();

        // Provider invalid hanya akan Err di prepare; Ok di sini membuktikan
        // run keluar sebelum prepare.
        let result = run_chat(dummy_request("s-adopt-int"), &ev, RunOpts::default());

        assert_eq!(result, Ok(String::new()));
        assert_eq!(
            ev.entries(),
            vec!["done:".to_string()],
            "tepat satu ev.done(\"\") terminal batal kosong, tanpa ev.error"
        );
        // Guard run pengadopsi mencabut tombstone saat keluar dini.
        let fresh =
            try_register_chat_cancel("s-adopt-int").expect("sesi bersih setelah pengadopsi");
        assert!(!fresh.load(Ordering::SeqCst));
        remove_chat_cancel("s-adopt-int", &fresh);
    }

    #[test]
    fn run_chat_shared_cancelled_subagent_exits_before_prepare() {
        forget_chat_cancel("s-adopt-shared:sub-int");
        let ev = TerminalLog::default();
        let opts = RunOpts {
            shared_cancel: Some(Arc::new(AtomicBool::new(true))),
            depth: 1,
            persist: false,
            permission_session: Some("s-adopt-shared".to_string()),
            deadline: None,
        };

        let result = run_chat(dummy_request("s-adopt-shared:sub-int"), &ev, opts);

        assert_eq!(result, Ok(String::new()));
        assert_eq!(
            ev.entries(),
            vec!["done:".to_string()],
            "jalur shared_cancel diperiksa di titik yang sama, sebelum prepare"
        );
    }

    // --- Placeholder persist streaming (C-M10) ---

    type CallLog = std::rc::Rc<std::cell::RefCell<Vec<String>>>;

    fn fake_tracker(
        log: &CallLog,
        enabled: bool,
        insert_fails: std::rc::Rc<std::cell::Cell<bool>>,
        update_fails: std::rc::Rc<std::cell::Cell<bool>>,
        now: Instant,
    ) -> StreamPlaceholder<
        impl FnMut(&str) -> Result<String, String>,
        impl FnMut(&str, &str, i64) -> Result<(), String>,
        impl FnMut(&str) -> Result<(), String>,
    > {
        let l1 = log.clone();
        let l2 = log.clone();
        let l3 = log.clone();
        StreamPlaceholder::new(
            enabled,
            move |text: &str| {
                l1.borrow_mut().push(format!("insert:{text}"));
                if insert_fails.get() {
                    Err("insert gagal".to_string())
                } else {
                    Ok("msg-1".to_string())
                }
            },
            move |id: &str, text: &str, tokens: i64| {
                l2.borrow_mut().push(format!("update:{id}:{text}:{tokens}"));
                if update_fails.get() {
                    Err("update gagal".to_string())
                } else {
                    Ok(())
                }
            },
            move |id: &str| {
                l3.borrow_mut().push(format!("delete:{id}"));
                Ok(())
            },
            now,
        )
    }

    fn tracker_bools() -> (
        std::rc::Rc<std::cell::Cell<bool>>,
        std::rc::Rc<std::cell::Cell<bool>>,
    ) {
        (
            std::rc::Rc::new(std::cell::Cell::new(false)),
            std::rc::Rc::new(std::cell::Cell::new(false)),
        )
    }

    #[test]
    fn streaming_flush_due_table_boundaries() {
        // Kedua batas persis: 999ms + 511 karakter belum waktunya.
        assert!(!streaming_flush_due(0, 0));
        assert!(!streaming_flush_due(999, 511));
        assert!(!streaming_flush_due(999, 0));
        assert!(!streaming_flush_due(0, 511));
        // 1000ms saja cukup, berapa pun karakternya.
        assert!(streaming_flush_due(1_000, 0));
        assert!(streaming_flush_due(1_000, 511));
        // 512 karakter saja cukup, walau 0ms berlalu.
        assert!(streaming_flush_due(0, 512));
        assert!(streaming_flush_due(999, 512));
        // Jauh di atas kedua batas tetap true (tidak ada jendela wrap).
        assert!(streaming_flush_due(u64::MAX, 0));
        assert!(streaming_flush_due(0, usize::MAX));
    }

    #[test]
    fn placeholder_flush_counts_bytes_not_chars_multibyte() {
        // M1: ambang dihitung BYTE. 128 emoji 4-byte = 512 byte → due di 0ms,
        // padahal baru 128 karakter.
        assert_eq!("🦀".repeat(128).len(), 512);
        assert!(streaming_flush_due(0, "🦀".repeat(128).len()));
        // 200 "é" (2 byte) = 400 byte: belum due oleh ukuran pada 0ms.
        assert_eq!("é".repeat(200).len(), 400);
        assert!(!streaming_flush_due(0, "é".repeat(200).len()));
        // 253 é = 506 byte belum; +4 é lagi (8 byte) → 257 é = 514 byte due.
        assert!(!streaming_flush_due(0, "é".repeat(253).len()));
        assert!(streaming_flush_due(0, "é".repeat(257).len()));

        // Tracker: buat dengan 1 emoji (4 byte); tumbuh ke 128 emoji pada
        // instant yang sama → since = 508 byte, belum flush; emoji ke-129
        // membuat since tepat 512 byte → flush.
        let log: CallLog = Default::default();
        let (ins_fail, upd_fail) = tracker_bools();
        let t0 = Instant::now();
        let mut tr = fake_tracker(&log, true, ins_fail, upd_fail, t0);
        tr.on_delta("", "🦀", t0);
        tr.on_delta("", &"🦀".repeat(128), t0);
        assert_eq!(log.borrow().len(), 1, "508 byte pertumbuhan: belum flush");
        tr.on_delta("", &"🦀".repeat(129), t0);
        assert_eq!(log.borrow().len(), 2, "512 byte pertumbuhan: flush");
        assert_eq!(
            log.borrow()[1],
            format!("update:msg-1:{}:0", "🦀".repeat(129))
        );
    }

    #[test]
    fn placeholder_created_on_first_text_delta_with_committed_prefix() {
        let log: CallLog = Default::default();
        let (ins_fail, upd_fail) = tracker_bools();
        let t0 = Instant::now();
        let mut tr = fake_tracker(&log, true, ins_fail, upd_fail, t0);

        // Delta kosong dan spasi-saja tidak membuat baris (turn tool yang
        // belum bicara tidak boleh membuat bubble assistant kosong).
        tr.on_delta("", "", t0);
        tr.on_delta("", "   ", t0);
        tr.on_delta("", "\n\t", t0);
        assert!(log.borrow().is_empty(), "belum ada teks: belum ada baris");

        // Delta teks pertama MEMBUAT baris dengan gabungan committed+current
        // (committed = teks putaran tool sebelumnya, current = putaran ini).
        tr.on_delta("Bagian satu. ", "Bagian dua.", t0);
        assert_eq!(
            *log.borrow(),
            vec!["insert:Bagian satu. Bagian dua.".to_string()]
        );

        // Delta berikutnya TIDAK membuat baris kedua.
        tr.on_delta("Bagian satu. ", "Bagian dua. Lanjut", t0);
        assert_eq!(log.borrow().len(), 1, "tetap satu insert, tanpa update dini");
        assert_eq!(
            tr.finish_ids(),
            (Some("msg-1".to_string()), None),
            "placeholder hidup teringat untuk persist terminal"
        );
    }

    #[test]
    fn placeholder_throttle_by_time_and_chars() {
        let log: CallLog = Default::default();
        let (ins_fail, upd_fail) = tracker_bools();
        let t0 = Instant::now();
        let mut tr = fake_tracker(&log, true, ins_fail, upd_fail, t0);
        tr.on_delta("", "ab", t0); // insert @2 char

        // 999ms + pertumbuhan kecil: belum waktunya.
        tr.on_delta("", "ab cd", t0 + Duration::from_millis(999));
        assert_eq!(log.borrow().len(), 1, "999ms: belum flush");

        // Tepat 1000ms: flush dengan konten gabungan terbaru, tokens 0.
        tr.on_delta("", "ab cd", t0 + Duration::from_millis(1_000));
        assert_eq!(log.borrow().len(), 2);
        assert_eq!(log.borrow()[1], "update:msg-1:ab cd:0");

        // Pertumbuhan: 511 karakter baru pada instant yang sama belum flush…
        let grow511 = format!("ab cd{}", "x".repeat(511));
        tr.on_delta("", &grow511, t0 + Duration::from_millis(1_000));
        assert_eq!(log.borrow().len(), 2, "511 karakter baru: belum flush");

        // …karakter ke-512 memicu flush walau 0ms berlalu sejak tulis terakhir.
        let grow512 = format!("ab cd{}", "x".repeat(512));
        tr.on_delta("", &grow512, t0 + Duration::from_millis(1_000));
        assert_eq!(log.borrow().len(), 3, "512 karakter baru: flush");
        assert_eq!(
            log.borrow()[2],
            format!("update:msg-1:{grow512}:0"),
            "konten flush adalah teks gabungan terbaru secara utuh"
        );
    }

    #[test]
    fn placeholder_update_failure_stops_and_remembers_stale_row() {
        let log: CallLog = Default::default();
        let (ins_fail, upd_fail) = tracker_bools();
        let t0 = Instant::now();
        let mut tr = fake_tracker(&log, true, ins_fail.clone(), upd_fail.clone(), t0);
        tr.on_delta("", "abc", t0);

        upd_fail.set(true);
        tr.on_delta("", "abcdef", t0 + Duration::from_millis(1_000));
        assert_eq!(
            *log.borrow(),
            vec![
                "insert:abc".to_string(),
                "update:msg-1:abcdef:0".to_string()
            ],
            "flush berkala dicoba sekali lalu gagal"
        );

        // Sesudah gagal: tidak ada tulisan lagi, sebesar apa pun delta dan
        // sepanjang apa pun waktu — pelacakan berhenti total.
        tr.on_delta("", &"y".repeat(5_000), t0 + Duration::from_secs(60));
        assert_eq!(log.borrow().len(), 2, "tidak mencoba lagi setelah gagal");

        // Baris yang sudah ada di DB diingat sebagai failed_id agar jalur
        // terminal menghapusnya sebelum insert final (tanpa bubble ganda).
        assert_eq!(tr.finish_ids(), (None, Some("msg-1".to_string())));
    }

    #[test]
    fn placeholder_create_failure_attempted_once_and_turn_continues() {
        let log: CallLog = Default::default();
        let (ins_fail, upd_fail) = tracker_bools();
        ins_fail.set(true);
        let t0 = Instant::now();
        let mut tr = fake_tracker(&log, true, ins_fail, upd_fail, t0);

        // Kegagalan pembuatan (mis. FK sesi terhapus di tengah turn) ditelan:
        // on_delta tidak panic/Err, turn jalan terus, insert terminal lama
        // yang jadi fallback. Dicoba hanya sekali — penyebab tersering
        // (sesi hilang) tidak sembuh dengan mencoba lagi tiap delta.
        tr.on_delta("", "abc", t0);
        tr.on_delta("", "abcdef", t0 + Duration::from_millis(1_000));
        tr.on_delta("", &"z".repeat(2_000), t0 + Duration::from_secs(30));
        assert_eq!(
            *log.borrow(),
            vec!["insert:abc".to_string()],
            "tepat satu percobaan pembuatan"
        );
        assert_eq!(tr.finish_ids(), (None, None));
    }

    #[test]
    fn placeholder_disabled_never_writes() {
        // Bentuk turn sub agent: persist=false → tidak pernah ada baris.
        let log: CallLog = Default::default();
        let (ins_fail, upd_fail) = tracker_bools();
        let t0 = Instant::now();
        let mut tr = fake_tracker(&log, false, ins_fail, upd_fail, t0);
        tr.on_delta("", "teks sub agent", t0);
        tr.on_delta("", &"q".repeat(5_000), t0 + Duration::from_secs(60));
        assert!(log.borrow().is_empty(), "persist=false tidak menulis apa pun");
        assert_eq!(tr.finish_ids(), (None, None));
    }

    #[test]
    fn placeholder_discard_if_empty_deletes_live_row_only_when_empty() {
        let log: CallLog = Default::default();
        let (ins_fail, upd_fail) = tracker_bools();
        let t0 = Instant::now();
        let mut tr = fake_tracker(&log, true, ins_fail, upd_fail, t0);
        tr.on_delta("", "parsial", t0);

        // Teks terminal non-kosong: placeholder dibiarkan (jalur normal
        // UPDATE di terminal).
        tr.discard_if_empty("parsial final");
        assert_eq!(log.borrow().len(), 1, "tidak ada delete untuk teks non-kosong");

        // Teks terminal kosong/spasi: baris kosong dibuang agar tidak jadi
        // bubble assistant (jalur defensif; di run_chat tak tercapai).
        tr.discard_if_empty("   ");
        assert_eq!(log.borrow()[1], "delete:msg-1");
        assert_eq!(tr.finish_ids(), (None, None));
    }

    #[test]
    fn placeholder_discard_if_empty_also_clears_failed_row() {
        // M2: baris basi failed_id ikut dibersihkan pada teks terminal kosong.
        let log: CallLog = Default::default();
        let (ins_fail, upd_fail) = tracker_bools();
        let t0 = Instant::now();
        let mut tr = fake_tracker(&log, true, ins_fail, upd_fail.clone(), t0);
        tr.on_delta("", "abc", t0);
        upd_fail.set(true);
        tr.on_delta("", "abcdef", t0 + Duration::from_millis(1_000));
        // Kini: id=None, failed_id=Some("msg-1"), log = [insert, update-gagal].
        let n = log.borrow().len();
        assert_eq!(n, 2);

        // Teks non-kosong: tidak ada delete untuk baris hidup maupun basi.
        tr.discard_if_empty("teks final non-kosong");
        assert_eq!(log.borrow().len(), n, "tidak ada delete untuk teks non-kosong");

        // Teks kosong: baris basi ikut dihapus (best-effort).
        tr.discard_if_empty("   ");
        assert_eq!(log.borrow()[n], "delete:msg-1");
        assert_eq!(tr.finish_ids(), (None, None));
    }

    #[test]
    fn placeholder_skips_identical_rewrite_when_nothing_grew() {
        // M5: current kosong/whitespace-only DAN total gabungan == stamp
        // tulisan terakhir → tidak ada tulis ulang konten identik walau
        // sudah lewat 1000ms; stamp tidak berubah sehingga delta teks
        // nyata berikutnya tetap flush-due oleh waktu.
        let log: CallLog = Default::default();
        let (ins_fail, upd_fail) = tracker_bools();
        let t0 = Instant::now();
        let mut tr = fake_tracker(&log, true, ins_fail, upd_fail, t0);
        tr.on_delta("", "ABCD", t0); // insert; stamp = 4 byte

        // Batas putaran: committed kini "ABCD" (answer ter-append), current
        // kosong — total 4 == stamp. Due oleh waktu, tapi konten identik.
        tr.on_delta("ABCD", "", t0 + Duration::from_millis(1_000));
        assert_eq!(
            log.borrow().len(),
            1,
            "tidak ada tulis ulang konten identik pada putaran kosong"
        );

        // Delta teks nyata: flush-due oleh waktu (stamp tak diubah skip)
        // dan kontennya persis committed + teks baru.
        tr.on_delta("ABCD", "EFGH", t0 + Duration::from_millis(1_000));
        assert_eq!(log.borrow().len(), 2);
        assert_eq!(log.borrow()[1], "update:msg-1:ABCDEFGH:0");

        // Akuntansi sesudah flush itu: pertumbuhan kecil pada instant yang
        // sama tidak flush — bytes_since dihitung dari stamp terbaru (8).
        tr.on_delta("ABCD", "EFGHIJ", t0 + Duration::from_millis(1_000));
        assert_eq!(log.borrow().len(), 2, "2 byte sejak stamp: belum flush lagi");
    }

    fn persist_fakes(
        log: &CallLog,
        insert_fails: bool,
    ) -> (
        impl Fn(&str) -> bool,
        impl FnOnce(&str, &str, i64) -> Result<String, String>,
        impl FnOnce(&str, &str, i64) -> Result<(), String>,
        impl FnOnce(&str) -> Result<(), String>,
    ) {
        let exists = {
            let cell = std::rc::Rc::new(std::cell::Cell::new(true));
            move |_id: &str| cell.get()
        };
        let l1 = log.clone();
        let insert = move |sid: &str, text: &str, tokens: i64| {
            l1.borrow_mut().push(format!("insert:{sid}:{text}:{tokens}"));
            if insert_fails {
                Err("db penuh".to_string())
            } else {
                Ok("msg-final".to_string())
            }
        };
        let l2 = log.clone();
        let update = move |id: &str, text: &str, tokens: i64| {
            l2.borrow_mut().push(format!("update:{id}:{text}:{tokens}"));
            Ok(())
        };
        let l3 = log.clone();
        let delete = move |id: &str| {
            l3.borrow_mut().push(format!("delete:{id}"));
            Ok(())
        };
        (exists, insert, update, delete)
    }

    #[test]
    fn persist_final_live_placeholder_updates_without_insert() {
        let log: CallLog = Default::default();
        let (exists, insert, update, delete) = persist_fakes(&log, false);
        let outcome = persist_final(
            "s-1",
            "teks final\n\n_(Dihentikan pengguna sebelum selesai.)_",
            77,
            Some("msg-1"),
            None,
            true,
            exists,
            insert,
            update,
            delete,
        );
        assert_eq!(outcome, PersistOutcome::Saved("msg-1".to_string()));
        assert_eq!(
            *log.borrow(),
            vec![
                "update:msg-1:teks final\n\n_(Dihentikan pengguna sebelum selesai.)_:77"
                    .to_string()
            ],
            "tepat satu UPDATE teks final + token; tanpa insert/delete"
        );
    }

    #[test]
    fn persist_final_failed_placeholder_deleted_then_inserted() {
        let log: CallLog = Default::default();
        let (exists, insert, update, delete) = persist_fakes(&log, false);
        let outcome = persist_final(
            "s-1",
            "teks final",
            9,
            None,
            Some("msg-stale"),
            true,
            exists,
            insert,
            update,
            delete,
        );
        assert_eq!(outcome, PersistOutcome::Saved("msg-final".to_string()));
        assert_eq!(
            *log.borrow(),
            vec![
                "delete:msg-stale".to_string(),
                "insert:s-1:teks final:9".to_string()
            ],
            "baris basi dihapus dulu, lalu insert final — tanpa bubble ganda"
        );
    }

    #[test]
    fn persist_final_delete_failure_still_inserts_pinned() {
        // M3 pin: delete baris basi GAGAL → insert tetap dijalankan dan
        // Saved dikembalikan. Prioritas yang diterima: teks final tidak
        // pernah hilang; konsekuensinya pasangan parsial+final ganda bisa
        // tersisa pada kegagalan ganda yang sempit ini.
        let log: CallLog = Default::default();
        let l_only = log.clone();
        let outcome = persist_final(
            "s-1",
            "teks final",
            9,
            None,
            Some("msg-stale"),
            true,
            |_id| true,
            {
                let l = log.clone();
                move |sid: &str, text: &str, tokens: i64| {
                    l.borrow_mut().push(format!("insert:{sid}:{text}:{tokens}"));
                    Ok("msg-final".to_string())
                }
            },
            |_id, _text, _tokens| Ok(()),
            move |id: &str| {
                l_only.borrow_mut().push(format!("delete:{id}"));
                Err("delete gagal".to_string())
            },
        );
        assert_eq!(outcome, PersistOutcome::Saved("msg-final".to_string()));
        assert_eq!(
            *log.borrow(),
            vec![
                "delete:msg-stale".to_string(),
                "insert:s-1:teks final:9".to_string()
            ],
            "delete gagal tidak menghentikan insert"
        );
    }

    #[test]
    fn persist_final_terminal_update_failure_falls_back_to_insert() {
        let log: CallLog = Default::default();
        let l = log.clone();
        let l2 = log.clone();
        let l3 = log.clone();
        let outcome = persist_final(
            "s-1",
            "teks final",
            5,
            Some("msg-1"),
            None,
            true,
            |_id| true,
            move |sid: &str, text: &str, tokens: i64| {
                l.borrow_mut().push(format!("insert:{sid}:{text}:{tokens}"));
                Ok("msg-final".to_string())
            },
            move |id: &str, text: &str, tokens: i64| {
                l2.borrow_mut().push(format!("update:{id}:{text}:{tokens}"));
                Err("baris hilang".to_string())
            },
            move |id: &str| {
                l3.borrow_mut().push(format!("delete:{id}"));
                Ok(())
            },
        );
        assert_eq!(outcome, PersistOutcome::Saved("msg-final".to_string()));
        assert_eq!(
            *log.borrow(),
            vec![
                "update:msg-1:teks final:5".to_string(),
                "delete:msg-1".to_string(),
                "insert:s-1:teks final:5".to_string()
            ],
            "update terminal gagal → baris dibuang → insert final"
        );
    }

    #[test]
    fn persist_final_deleted_session_skips_update_and_insert() {
        // Sesi terhapus di tengah turn: guard berlaku untuk update
        // placeholder MAUPUN insert — tidak ada tulis apa pun, SkippedDeleted
        // (di run_chat terpetakan ke Done lama tanpa ev.error).
        let log: CallLog = Default::default();
        let l = log.clone();
        let l2 = log.clone();
        let l3 = log.clone();
        let outcome = persist_final(
            "s-hilang",
            "teks final",
            5,
            Some("msg-1"),
            None,
            true,
            |_id| false,
            move |sid: &str, text: &str, tokens: i64| {
                l.borrow_mut().push(format!("insert:{sid}:{text}:{tokens}"));
                Ok("msg-final".to_string())
            },
            move |id: &str, text: &str, tokens: i64| {
                l2.borrow_mut().push(format!("update:{id}:{text}:{tokens}"));
                Ok(())
            },
            move |id: &str| {
                l3.borrow_mut().push(format!("delete:{id}"));
                Ok(())
            },
        );
        assert_eq!(outcome, PersistOutcome::SkippedDeleted);
        assert!(log.borrow().is_empty(), "sesi hilang: tidak ada tulis sama sekali");
    }

    #[test]
    fn persist_final_insert_t3b_semantics_preserved() {
        // (a) Insert gagal dan sesi MASIH ada (cek ulang exists) = Failed
        //     dengan error aslinya (terminal error lama dipertahankan).
        let log: CallLog = Default::default();
        let (exists, insert, update, delete) = persist_fakes(&log, true);
        let outcome = persist_final(
            "s-1",
            "teks",
            1,
            None,
            None,
            true,
            exists,
            insert,
            update,
            delete,
        );
        assert_eq!(
            outcome,
            PersistOutcome::Failed("db penuh".to_string()),
            "gagal simpan sungguhan tetap Failed"
        );

        // (b) TOCTOU: sesi ada saat guard, terhapus di antara guard dan
        //     insert sehingga insert Err — cek ulang menemukan sesi hilang
        //     → SkippedDeleted persis jalur-skip T3b.
        let log: CallLog = Default::default();
        let gone = std::rc::Rc::new(std::cell::Cell::new(false));
        let gone2 = gone.clone();
        let l = log.clone();
        let outcome = persist_final(
            "s-1",
            "teks",
            1,
            None,
            None,
            true,
            move |_id| !gone.get(),
            move |sid: &str, text: &str, tokens: i64| {
                l.borrow_mut().push(format!("insert:{sid}:{text}:{tokens}"));
                gone2.set(true); // sesi terhapus tepat di celah ini
                Err("foreign key".to_string())
            },
            |_id, _text, _tokens| Ok(()),
            |_id| Ok(()),
        );
        assert_eq!(
            outcome,
            PersistOutcome::SkippedDeleted,
            "insert gagal FK + sesi kini hilang = skip persis T3b"
        );
    }

    #[test]
    fn persist_final_disabled_writes_nothing() {
        // Sub agent (persist=false): tidak ada guard, update, insert, delete.
        let log: CallLog = Default::default();
        let (exists, insert, update, delete) = persist_fakes(&log, false);
        let outcome = persist_final(
            "s-sub",
            "jawaban sub",
            3,
            None,
            None,
            false,
            exists,
            insert,
            update,
            delete,
        );
        assert_eq!(outcome, PersistOutcome::Saved(String::new()));
        assert!(log.borrow().is_empty(), "persist=false tidak menulis apa pun");
    }

    /// Provider uji ber-`api_key` kosong supaya deteksi jendela murni lokal
    /// (tanpa jaringan). `base_url` unik per test karena cache deteksi
    /// di `ai::context_window` bersifat per proses (kunci `base_url|model`).
    fn test_provider(base_url: &str) -> AiProvider {
        AiProvider {
            id: String::new(),
            name: "Uji".into(),
            kind: "openai".into(),
            base_url: base_url.into(),
            api_key: String::new(),
            model: String::new(),
            models: Vec::new(),
            is_default: false,
            created_at: 0,
            key_unreadable: false,
        }
    }

    #[test]
    fn budget_follows_detected_window_without_cap() {
        let p = test_provider("https://test.invalid/gemini");
        // Keluarga gemini-2 → jendela 1.000.000; 60% = 600.000, bukan 128.000.
        assert_eq!(effective_context_budget(&p, "gemini-2.0-flash"), 600_000);
    }

    #[test]
    fn budget_unknown_model_falls_back_to_128k() {
        let p = test_provider("https://test.invalid/unknown");
        assert_eq!(
            effective_context_budget(&p, "model-asing-tanpa-ket"),
            settings::CONTEXT_BUDGET_FALLBACK
        );
        assert_eq!(settings::CONTEXT_BUDGET_FALLBACK, 128_000);
    }
}

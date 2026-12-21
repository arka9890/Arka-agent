//! State global UI — meniru `MainViewModel.kt`.
//!
//! Yang disimpan di sini hanya **state tampilan**. Data sungguhan (riwayat
//! chat, provider, setelan) milik `arka_core`; M4 menyambungkannya lewat
//! `AppState::refresh_sessions` / `open_session` / `send`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use arka_core::file::FileInfo;
use arka_core::paths::AppPaths;

use crate::preview::PreviewState;

use crate::pwsh::Detected;

use super::engine::Engine;
use super::fs_model::FilesCache;
use super::history::History;
use super::i18n::{tr, Lang};
use super::jobs::NetJob;
use super::prefs::Prefs;
use super::term_job::{ExitLine, Job, JobState, StatsJob, TaskKind, WsStats};
use super::theme::{FontScale, ThemeMode};
use crate::sysinfo::SysInfo;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tab {
    #[default]
    Chat,
    Provider,
    File,
    Terminal,
    Settings,
}

impl Tab {
    pub const ALL: [Tab; 5] = [
        Tab::Chat,
        Tab::Provider,
        Tab::File,
        Tab::Terminal,
        Tab::Settings,
    ];

    /// Label tiga bahasa, sama seperti `enum Tab` di `AppScreen.kt`.
    pub fn label(self, lang: Lang) -> String {
        match self {
            Tab::Chat => tr(lang, "Chat", "Chat", "チャット"),
            Tab::Provider => tr(lang, "Provider", "Provider", "プロバイダー"),
            Tab::File => tr(lang, "File", "Files", "ファイル"),
            Tab::Terminal => tr(lang, "Terminal", "Terminal", "ターミナル"),
            Tab::Settings => tr(lang, "Setelan", "Settings", "設定"),
        }
    }

    /// Ikon tab dikosongkan: emoji pictograph (💬 🔗 📁) tidak ada di font
    /// yang dibundel dan tampil sebagai kotak. Tab cukup berlabel teks +
    /// indikator aktif beranimasi. Metode dipertahankan supaya pemanggil
    /// lama tetap mudah membaca niatnya.
    pub fn glyph(self) -> &'static str {
        match self {
            Tab::Chat | Tab::Provider | Tab::File | Tab::Terminal | Tab::Settings => "",
        }
    }
}

/// Satu baris di drawer sesi.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRow {
    pub id: String,
    pub title: String,
    pub subtitle: String,
}

/// Satu pesan yang siap digambar `bubble.rs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MsgView {
    pub id: String,
    pub role: String,
    pub content: String,
    pub created_at: i64,
    pub attachments: Vec<String>,
    /// Id pesan yang dibalas (`reply` ala WhatsApp).
    pub reply_to: Option<String>,
    /// Kutipan pesan tujuan, diisi UI setelah seluruh riwayat dimuat.
    pub quote: Option<String>,
    /// Token yang dipakai provider; 0 = tidak diketahui (sembunyikan).
    pub tokens: i64,
}

impl MsgView {
    pub fn from_core(m: arka_core::session::Message) -> Self {
        Self {
            id: m.id,
            role: m.role,
            content: m.content,
            created_at: m.created_at,
            attachments: parse_attachments(&m.attachments),
            reply_to: m.reply_to,
            quote: None,
            tokens: m.tokens,
        }
    }

    pub fn is_user(&self) -> bool {
        self.role == "user"
    }
}

/// Isi kutipan `reply_to` dari pesan yang sudah dimuat.
///
/// Kutipan tidak disalin ke database (id saja yang disimpan), jadi teksnya
/// harus diisi ulang setiap riwayat dibaca. Memakai `reply_excerpt` milik core
/// supaya yang dilihat pengguna sama dengan yang dikirim ke model.
pub fn fill_quotes(messages: &mut [MsgView]) {
    let quotes: Vec<(String, String)> = messages
        .iter()
        .map(|m| (m.id.clone(), arka_core::agent::reply_excerpt(&m.content)))
        .collect();
    for m in messages.iter_mut() {
        if m.reply_to.is_none() {
            continue;
        }
        m.quote = quotes
            .iter()
            .find(|(id, _)| Some(id) == m.reply_to.as_ref())
            .map(|(_, text)| text.clone());
    }
}

/// Ambil nama file dari kolom `attachments` (`[{path,kind,name}]`).
///
/// Dibuat toleran: kalau JSON-nya rusak (versi lama, kolom kosong), tampilkan
/// kosong — bukan membuat seluruh riwayat gagal dibaca.
pub fn parse_attachments(raw: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    let Some(arr) = v.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .map(|x| {
            x.get("name")
                .and_then(|n| n.as_str())
                .or_else(|| x.get("path").and_then(|p| p.as_str()))
                .unwrap_or("?")
                .to_string()
        })
        .collect()
}

/// Lampiran yang menempel di kotak pesan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub path: String,
    pub name: String,
    /// `text` | `image` | `video` | `audio` | `file`
    pub kind: String,
}

impl Attachment {
    /// JSON yang disimpan di kolom `attachments` — bentuknya sama dengan
    /// `AttachmentRef.toJson()` di Android.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "path": self.path, "kind": self.kind, "name": self.name })
    }
}

/// Satu provider untuk dropdown model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderRow {
    pub id: String,
    pub name: String,
    pub model: String,
    pub models: Vec<String>,
    /// Apakah provider punya API key tersimpan (indikator di dropdown chat).
    pub has_key: bool,
    /// Provider default di database. Dipakai saat memilih provider untuk sesi
    /// yang provider-nya sudah tidak ada.
    pub is_default: bool,
}

/// Kartu persetujuan tool skill yang sedang menunggu jawaban.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalCard {
    /// Sesi asal permintaan; beberapa sesi bisa berjalan bersamaan.
    pub session: String,
    pub id: String,
    pub action: String,
    pub target: String,
    pub detail: String,
    /// Tampilkan tombol "Izinkan untuk sesi ini" (`run_command`). Tool berkas
    /// tidak memakainya karena izinnya memang per operasi.
    pub allow_session: bool,
    /// Dari engine OpenCode lokal: jawaban dikirim lewat HTTP ke server,
    /// bukan ke registry approval core.
    pub local: bool,
    /// Id sesi di server OpenCode (hanya untuk kartu lokal).
    pub oc_session: String,
}

/// Kartu pertanyaan pilihan ganda (`ask_user`).
#[derive(Clone, Debug, PartialEq)]
pub struct QuestionCard {
    /// Sesi asal pertanyaan. Beberapa sesi bisa berjalan bersamaan, dan
    /// `ask_user` memblok sesinya sendiri — tanpa field ini kartu tidak bisa
    /// dibedakan saat pengguna membuka sesi lain.
    pub session: String,
    pub id: String,
    pub question: String,
    pub options: Vec<String>,
    pub files: Vec<serde_json::Value>,
}

impl ApprovalCard {
    /// Sesi induk untuk kartu dari sub agent (`induk:subN`).
    pub fn root_session(&self) -> &str {
        self.session
            .split_once(":sub")
            .map(|(r, _)| r)
            .unwrap_or(&self.session)
    }

    pub fn session_title<'a>(&self, sessions: &'a [SessionRow]) -> Option<&'a str> {
        let root = self.root_session();
        sessions
            .iter()
            .find(|s| s.id == root || s.id == self.session)
            .map(|s| s.title.as_str())
            .filter(|t| !t.trim().is_empty())
    }
}

/// Kartu form pertanyaan OpenCode (question tool v2) yang menunggu jawaban.
///
/// Beda dari [`QuestionCard`] core yang hanya satu pilihan: form OpenCode
/// bisa banyak field (teks/pilihan/angka/boolean), jadi jawabannya dibangun
/// sebagai objek `{key: value}` saat dikirim.
#[derive(Clone, Debug)]
pub struct OcFormCard {
    /// Sesi Arka asal kartu.
    pub session: String,
    pub form: crate::ocengine::OcForm,
    /// Isi field teks per key.
    pub texts: HashMap<String, String>,
    /// Pilihan terpilih per key (label pilihan).
    pub selections: HashMap<String, Vec<String>>,
}

/// Jenis kartu OpenCode yang balasannya sedang dikirim lewat HTTP.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OcReplyKind {
    Permission,
    Form,
}

/// Hasil satu pengiriman jawaban OpenCode dari thread latar ke UI.
///
/// `session` adalah sesi Arka pemilik kartu (bukan sesi server OpenCode),
/// `id` adalah id izin/form — bersama `kind`, ketiganya kunci di
/// [`ChatState::oc_reply_inflight`] dan kunci pencocokan kartu saat hasil
/// diterapkan. `choice` hanya bermakna untuk izin (0 = tolak, 1 = sekali,
/// 2 = sesi), untuk memilih teks sukses yang dulu dikirim optimistis saat
/// klik; form tidak pernah memberi notice sukses.
#[derive(Clone, Debug)]
pub struct OcReplyOutcome {
    pub session: String,
    pub id: String,
    pub kind: OcReplyKind,
    pub choice: i32,
    pub result: Result<(), String>,
}

impl QuestionCard {
    /// Judul sesi asal kartu, kalau masih ada di daftar sesi.
    pub fn session_title<'a>(&self, sessions: &'a [SessionRow]) -> Option<&'a str> {
        // Sub agent tidak punya baris sesi sendiri; id-nya `induk:subN`.
        // Tampilkan judul induk supaya kartu tidak terlihat dari sesi lain.
        let root = self.session.split_once(":sub").map(|(r, _)| r).unwrap_or(&self.session);
        sessions
            .iter()
            .find(|s| s.id == root || s.id == self.session)
            .map(|s| s.title.as_str())
            .filter(|t| !t.trim().is_empty())
    }

    /// Sesi induk untuk perbandingan "sedang dibuka".
    pub fn root_session(&self) -> &str {
        self.session.split_once(":sub").map(|(r, _)| r).unwrap_or(&self.session)
    }
}

/// Satu langkah agent yang ditampilkan di panel aktivitas.
///
/// Padanan `ChatEngine.ToolStep` di Android. Semua waktu dalam detik jam
/// egui (`ctx.input(|i| i.time)`), bukan jam dinding, supaya durasi tetap
/// benar walau jam sistem diubah.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityStep {
    pub label: String,
    pub running: bool,
    /// Output tool (sudah dipotong). Kosong = tidak ada yang bisa dibuka.
    pub output: String,
    pub started: f64,
    pub ended: Option<f64>,
}

impl ActivityStep {
    pub fn duration(&self, now: f64) -> f64 {
        (self.ended.unwrap_or(now) - self.started).max(0.0)
    }
}

/// Format durasi ringkas: `0,4s`, `12s`, `1m 39s`.
pub fn fmt_duration(secs: f64) -> String {
    let s = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
    if s < 1.0 {
        format!("{:.1}s", s).replace('.', ",")
    } else if s < 60.0 {
        format!("{}s", s.round() as i64)
    } else {
        let m = (s / 60.0).floor() as i64;
        let rest = (s - m as f64 * 60.0).round() as i64;
        if rest >= 60 {
            format!("{}m", m + 1)
        } else {
            format!("{m}m {rest}s")
        }
    }
}

/// Baca paling banyak `max_chars` karakter pertama sebuah berkas teks,
/// tanpa pernah memuat seluruh berkas ke memori.
///
/// Budget byte dibatasi `max_chars * 4 + 4` (karakter UTF-8 terpanjang
/// 4 byte); berkas ratusan MB hanya membaca prefix seperlunya, ditambah
/// TEPAT SATU byte sentinel (`take(budget + 1)`) untuk mengintip apakah
/// ada byte sesudah budget — tidak pernah lebih dari budget + 1 byte.
/// Residu yang diterima dari semantik sentinel ini: peek hanya
/// membuktikan ada byte sesudah budget, bukan bahwa karakter yang
/// terpotong budget benar-benar lengkap, jadi berkas setepat budget+1
/// byte yang berakhir di tengah karakter mengembalikan `Some(prefix
/// terpotong)` — kasus patologis berukuran persis itu diterima apa adanya.
///
/// Prefix yang terpotong budget di tengah karakter (ada byte sesudahnya)
/// dibulatkan ke batas karakter. Berkas yang benar-benar berakhir di
/// tengah karakter (EOF asli, termasuk panjang pas-pasan budget) adalah
/// UTF-8 tidak valid sungguhan -> `None`, sama seperti `read_to_string`
/// lama; byte tidak valid di dalam prefix yang dipertahankan dan error
/// I/O juga `None` — pemanggil mempertahankan perilaku lewati-lampiran
/// lama pada semua kasus `None` ini.
pub(crate) fn read_text_prefix(path: &std::path::Path, max_chars: usize) -> Option<String> {
    use std::io::Read;
    let budget = max_chars.saturating_mul(4).saturating_add(4) as u64;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(budget.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    // Sentinel terpakai hanya sebagai bukti ada-b/tidaknya byte sesudah
    // budget; isinya sendiri tidak pernah dipertahankan.
    let truncated = (bytes.len() as u64) > budget;
    if truncated {
        bytes.truncate(budget as usize);
    }
    let mut end = bytes.len();
    let text = loop {
        match std::str::from_utf8(&bytes[..end]) {
            Ok(s) => break s.to_owned(),
            // `error_len() == None` = potongan berakhir di tengah karakter.
            // Bila budget yang memotong (ada sentinel, artinya berkas
            // berlanjut): buang karakter parsialnya, sisanya valid.
            // Bila tidak, ini EOF asli di tengah karakter: berkas memang
            // tidak valid, sama seperti `read_to_string` akan gagal.
            Err(e) if e.error_len().is_none() && truncated => {
                end = e.valid_up_to();
            }
            Err(_) => return None,
        }
    };
    Some(text.chars().take(max_chars).collect())
}

/// Jeda (dtk egui) antara kegagalan muat riwayat lokal dan percobaan
/// ulang otomatisnya. Cukup panjang supaya kegagalan beruntun tidak
/// men-spawn thread tiap frame, cukup pendek supaya riwayat pulih
/// sendiri sesudah penyebab sesaatnya (server berpindah workspace)
/// selesai.
const LOAD_RETRY_SECS: f64 = 5.0;

/// Batas langkah per sesi dan output per langkah (sama seperti Android).
const MAX_STEPS: usize = 40;
const MAX_STEP_OUTPUT: usize = 6_000;

/// Semua state tab Chat.
pub struct ChatState {
    pub messages: Vec<MsgView>,
    /// Jawaban yang sedang mengalir (buffer per sesi aktif).
    pub streaming: String,
    /// Langkah/progres terakhir dari agent (termasuk sub agent).
    pub activity: String,
    /// Langkah agent per sesi, untuk panel aktivitas.
    pub steps: HashMap<String, Vec<ActivityStep>>,
    /// Panel aktivitas dibuka (default) atau dilipat.
    pub steps_open: bool,
    /// Langkah yang outputnya dibuka: `"<sesi>#<indeks>"`.
    pub open_steps: HashSet<String>,
    pub providers: Vec<ProviderRow>,
    pub provider_id: String,
    pub model: String,
    /// Teks pencarian di dropdown model.
    pub model_query: String,
    /// Popup pemilih model sedang terbuka. Popup dibuat manual (bukan
    /// `ComboBox`) karena popup ComboBox menutup diri saat kotak cari di
    /// dalamnya diklik, sehingga pencarian tidak bisa diketik.
    pub model_menu_open: bool,
    /// Kotak cari perlu fokus pada frame berikutnya (baru dibuka).
    pub model_menu_focus: bool,
    /// Rect popup frame sebelumnya, untuk mendeteksi klik di luar popup.
    pub model_popup_rect: Option<eframe::egui::Rect>,
    /// Dialog "ketik nama model" yang sedang terbuka. `Some` = terbuka, isinya
    /// teks yang sedang diketik.
    ///
    /// Dipisah dari [`Self::model`] dan dijadikan dialog tersendiri — bukan
    /// kotak isian di dalam dropdown — karena popup `ComboBox` egui menutup
    /// diri pada klik pertama (`CloseOnClick`), sehingga kotak isian di
    /// dalamnya tidak pernah bisa dipakai mengetik.
    pub model_input: Option<String>,
    pub auto_scroll: bool,
    /// Nonce scroll daftar pesan: dinaikkan di setiap `open_session`
    /// (termasuk pembuatan sesi baru yang berakhir di `open_session`)
    /// dan dipakai sebagai bagian `id_salt` ScrollArea pesan. Id yang
    /// baru berarti `ScrollAreaState` egui yang segar untuk sesi yang
    /// dibuka — offset/stuck sesi sebelumnya tidak terbawa.
    pub scroll_nonce: u64,
    /// Sesi yang baru dibuka harus mendarat di bawah daftar pesan
    /// terlepas dari `auto_scroll`. Di-set `true` oleh `open_session`,
    /// dan hanya dibersihkan oleh `messages()` setelah frame yang
    /// benar-benar mendarat di bawah (`offset >= max_offset`). Sekali
    /// bersih, posisi gulir dikuasai lagi oleh pengguna + `auto_scroll`
    /// — tidak ada penarikan paksa berulang ke bawah.
    pub scroll_to_bottom_pending: bool,
    /// Kartu persetujuan yang menunggu, urut kedatangan. Satu slot dulu:
    /// permintaan sesi kedua menimpa sesi pertama, dan sesi yang tertimpa
    /// menunggu sia-sia sampai batas waktu core.
    pub approvals: Vec<ApprovalCard>,
    /// Kartu `ask_user` yang menunggu, urut kedatangan (alasan sama).
    pub questions: Vec<QuestionCard>,
    pub attachments: Vec<Attachment>,
    /// Pesan yang sedang dibalas oleh draft saat ini (fitur reply).
    pub reply_target: Option<String>,
    pub engine: Engine,
    /// Log perintah agent, ditampilkan di tab Terminal.
    pub terminal_log: String,
    /// Sesi yang judulnya sedang diubah langsung di sidebar.
    pub rename: Option<(String, String)>,
    pub focus_input: bool,
    /// Daftar sesi yang selesai saat jendela tidak fokus → badge "baru".
    pub unread: std::collections::HashSet<String>,
    /// Folder yang sedang dibuka di pemilih berkas lampiran.
    pub pick_dir: PathBuf,
    /// Asal engine sesi aktif: `true` = sesi OpenCode lokal, `false` = core.
    /// Ditentukan sekali saat sesi dibuka/dibuat (lihat
    /// [`session_origin_is_local`]) dan SENGAJA tidak berubah saat picker
    /// header diganti: sumber pesan, dispatch kirim, dan penjaga snapshot
    /// mengikuti asal ini, bukan provider yang sedang dipilih picker.
    pub session_is_local: bool,
    /// Pesan sesi OpenCode lokal yang sedang dibuka. Dipisah dari
    /// [`Self::messages`] (riwayat database Arka) karena sumber kebenaran
    /// sesi lokal ada di server OpenCode — sama seperti Android yang
    /// menampilkan daftar pesan server saat provider-nya lokal.
    pub oc_messages: Vec<MsgView>,
    /// Sesi Arka yang `oc_messages` di atas miliknya; `None` = belum dimuat.
    pub oc_loaded_for: Option<String>,
    /// Kartu form OpenCode yang menunggu jawaban, urut kedatangan.
    pub oc_forms: Vec<OcFormCard>,
    /// Balasan OpenCode (izin/form) yang POST-nya sedang berjalan, sebagai
    /// tripel `(sesi Arka, jenis, id izin/form)`. Jenis ikut dalam kunci
    /// supaya izin dan form yang kebetulan ber-id sama dalam satu sesi
    /// tidak saling memblokir. Selama kartu ada di sini tombolnya
    /// nonaktif dan klik duplikat ditolak
    /// ([`AppState::oc_reply_begin`]); kartu hanya dihapus saat hasilnya
    /// diterapkan ([`AppState::apply_oc_reply_result`]) — tidak pernah
    /// saat klik, supaya kegagalan POST tidak membuang kartu yang masih
    /// menunggu jawaban di server.
    pub oc_reply_inflight: HashSet<(String, OcReplyKind, String)>,
    /// Saluran hasil POST balasan OpenCode dari thread latar ke frame UI.
    /// Pemiliknya di sini (dibuat di `Default`); pengirim di-clone per
    /// spawn. Dikeringkan tiap frame di semua tab oleh
    /// [`AppState::poll_oc_replies`].
    pub oc_reply_tx: std::sync::mpsc::Sender<OcReplyOutcome>,
    pub oc_reply_rx: std::sync::mpsc::Receiver<OcReplyOutcome>,
    /// Sesi yang sudah dihapus (`purge_session_runtime`): turn-nya bisa
    /// masih mengirim kejadian susulan (Delta/Tool/Finished/dll.) yang
    /// harus dibuang di `handle()` supaya tidak menghidupkan lagi state
    /// runtime sesi mati. Berisi id AKAR saja; sub-agent `induk:subN`
    /// dicocokkan lewat [`Self::is_dead_session`].
    ///
    /// Tidak pernah dibersihkan: id sesi adalah UUID yang tidak dipakai
    /// ulang, jadi entri ini tidak akan pernah menunjuk sesi hidup.
    /// Pertumbuhannya satu entri per sesi yang dihapus selama aplikasi
    /// berjalan — dapat diabaikan dibanding manfaatnya.
    pub dead_sessions: HashSet<String>,
}

impl Default for ChatState {
    fn default() -> Self {
        let (oc_reply_tx, oc_reply_rx) = std::sync::mpsc::channel();
        Self {
            messages: Vec::new(),
            streaming: String::new(),
            activity: String::new(),
            steps: HashMap::new(),
            steps_open: true,
            open_steps: HashSet::new(),
            providers: Vec::new(),
            provider_id: String::new(),
            model: String::new(),
            model_query: String::new(),
            model_menu_open: false,
            model_menu_focus: false,
            model_popup_rect: None,
            model_input: None,
            auto_scroll: true,
            scroll_nonce: 0,
            scroll_to_bottom_pending: false,
            approvals: Vec::new(),
            questions: Vec::new(),
            attachments: Vec::new(),
            reply_target: None,
            engine: Engine::new(),
            terminal_log: String::new(),
            rename: None,
            focus_input: false,
            unread: std::collections::HashSet::new(),
            pick_dir: PathBuf::new(),
            session_is_local: false,
            oc_messages: Vec::new(),
            oc_loaded_for: None,
            oc_forms: Vec::new(),
            oc_reply_inflight: HashSet::new(),
            oc_reply_tx,
            oc_reply_rx,
            dead_sessions: HashSet::new(),
        }
    }
}

impl ChatState {
    /// Langkah baru mulai berjalan (event `tool_start`).
    pub fn push_step(&mut self, session: &str, label: &str, now: f64) {
        let list = self.steps.entry(session.to_string()).or_default();
        list.push(ActivityStep {
            label: label.to_string(),
            running: true,
            output: String::new(),
            started: now,
            ended: None,
        });
        // Panel tidak perlu riwayat tak terbatas; buang yang paling lama.
        if list.len() > MAX_STEPS {
            let drop = list.len() - MAX_STEPS;
            list.drain(..drop);
        }
    }

    /// Langkah selesai (event `tool`). Label dicocokkan dulu supaya baris yang
    /// sama berubah status, bukan menambah baris baru.
    pub fn finish_step(&mut self, session: &str, label: &str, output: &str, now: f64) {
        let list = self.steps.entry(session.to_string()).or_default();
        let idx = list
            .iter()
            .rposition(|s| s.running && s.label == label)
            .or_else(|| list.iter().rposition(|s| s.running));
        match idx {
            Some(i) => {
                list[i].running = false;
                list[i].ended = Some(now);
                list[i].output = tail_chars(output, MAX_STEP_OUTPUT);
            }
            None => list.push(ActivityStep {
                label: label.to_string(),
                running: false,
                output: tail_chars(output, MAX_STEP_OUTPUT),
                started: now,
                ended: Some(now),
            }),
        }
    }

    /// Output live ditambahkan ke langkah yang sedang berjalan.
    pub fn append_step_output(&mut self, session: &str, chunk: &str) {
        let Some(list) = self.steps.get_mut(session) else {
            return;
        };
        let Some(step) = list.iter_mut().rev().find(|s| s.running) else {
            return;
        };
        step.output.push_str(chunk);
        if step.output.len() > MAX_STEP_OUTPUT * 2 {
            step.output = tail_chars(&step.output, MAX_STEP_OUTPUT);
        }
    }

    /// Tandai semua langkah sesi selesai (dipakai saat chat berakhir/error).
    pub fn finish_all_steps(&mut self, session: &str, now: f64) {
        let Some(list) = self.steps.get_mut(session) else {
            return;
        };
        for s in list.iter_mut().filter(|s| s.running) {
            s.running = false;
            s.ended = Some(now);
        }
    }

    pub fn steps_of(&self, session: &str) -> &[ActivityStep] {
        self.steps
            .get(session)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// True bila sesi ini (atau induknya, untuk sub-agent `induk:subN`)
    /// sudah dihapus. Dipakai `handle()` untuk membuang kejadian susulan
    /// sesi mati sebelum kejadian itu menghidupkan lagi state runtime-nya.
    pub fn is_dead_session(&self, session: &str) -> bool {
        self.dead_sessions.contains(root_session_id(session))
    }
}

/// Id sesi induk dari id sesi/sub-agent (`induk:subN` → `induk`), sama
/// seperti `root_session()` pada kartu approval/pertanyaan.
fn root_session_id(session: &str) -> &str {
    session
        .split_once(":sub")
        .map(|(r, _)| r)
        .unwrap_or(session)
}

fn tail_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let skip = count - max;
    format!("…\n{}", text.chars().skip(skip).collect::<String>())
}

/// Satu baris daftar provider di tab Provider — beda dari [`ProviderRow`] yang
/// hanya dipakai dropdown model chat: di sini ada status kunci & statistik.
#[derive(Clone, Debug, PartialEq)]
pub struct ProvRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub base_url: String,
    pub model: String,
    pub is_default: bool,
    /// Sudah ada kunci tersimpan (bukan nilainya — layar ini sering terlihat
    /// orang lain, jadi nilai asli tidak pernah ditampilkan di daftar).
    pub has_key: bool,
    /// Ada kunci tetapi DPAPI mesin ini tidak bisa membukanya.
    pub key_unreadable: bool,
    pub total_tokens: i64,
    pub total_requests: i64,
}

/// Isi form tambah/ubah provider (padanan `ProviderDialog` di Android).
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderForm {
    /// Kosong = provider baru.
    pub id: String,
    pub name: String,
    /// `openai` | `anthropic`
    pub kind: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    /// Model yang dicentang pengguna.
    pub models: Vec<String>,
    pub is_default: bool,
    /// Model yang ditambahkan manual (di luar daftar server).
    pub manual_model: String,
    /// Kunci tersimpan tidak bisa dibuka DPAPI di mesin ini.
    pub key_unreadable: bool,
    /// Tampilkan API key sebagai teks (tombol mata).
    pub reveal_key: bool,
    /// Hasil tes koneksi terakhir.
    pub test_result: Option<String>,
    /// Daftar model dari server (hasil "Cek dari server" atau saat dibuka).
    pub available: Vec<String>,
    /// Teks pencarian lokal untuk memfilter daftar model di form.
    pub model_query: String,
    /// Kesalahan validasi di dalam form (nama/URL kosong).
    pub error: Option<String>,
}

impl Default for ProviderForm {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            kind: "openai".into(),
            base_url: String::new(),
            api_key: String::new(),
            model: String::new(),
            models: Vec::new(),
            is_default: false,
            manual_model: String::new(),
            key_unreadable: false,
            reveal_key: false,
            test_result: None,
            available: Vec::new(),
            model_query: String::new(),
            error: None,
        }
    }
}

impl ProviderForm {
    /// Form dari provider tersimpan (kunci sudah dibuka `provider::get`).
    pub fn from_provider(p: &arka_core::provider::Provider) -> Self {
        let mut models = p.models.clone();
        if !p.model.trim().is_empty() && !models.iter().any(|m| m == p.model.trim()) {
            models.insert(0, p.model.trim().to_string());
        }
        models.sort();
        models.dedup();
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            kind: if p.kind == "anthropic" {
                "anthropic".into()
            } else {
                "openai".into()
            },
            base_url: p.base_url.clone(),
            api_key: p.api_key.clone(),
            model: p.model.clone(),
            models,
            is_default: p.is_default,
            key_unreadable: p.key_unreadable,
            ..Default::default()
        }
    }

    /// URL yang benar-benar dipakai: kalau kolom kosong, pakai bawaan protokol.
    /// Tanpa ini provider baru langsung gagal karena field kosong.
    pub fn resolved_url(&self) -> String {
        let u = self.base_url.trim();
        if !u.is_empty() {
            return u.trim_end_matches('/').to_string();
        }
        if self.kind == "anthropic" {
            "https://api.anthropic.com".into()
        } else {
            "https://api.openai.com/v1".into()
        }
    }

    /// Semua model yang bisa dipilih: dari server + yang sudah dicentang +
    /// model utama, urut & tanpa duplikat.
    pub fn all_models(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .available
            .iter()
            .chain(self.models.iter())
            .chain(std::iter::once(&self.model))
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// `None` = boleh disimpan.
    pub fn validate(&self, lang: Lang) -> Option<String> {
        if self.name.trim().is_empty() {
            return Some(
                tr(
                    lang,
                    "Nama provider wajib diisi.",
                    "Provider name is required.",
                    "プロバイダー名は必須です。",
                )
                .to_string(),
            );
        }
        if self.kind != "anthropic" && self.kind != "openai" {
            return Some(
                tr(
                    lang,
                    "Jenis provider tidak dikenal.",
                    "Unknown provider type.",
                    "不明なプロバイダー種別です。",
                )
                .to_string(),
            );
        }
        None
    }

    /// Bentuk yang dikirim ke `provider::save`.
    pub fn to_provider(&self) -> arka_core::provider::Provider {
        let mut models = self.models.clone();
        if !self.model.trim().is_empty() && !models.iter().any(|m| m.trim() == self.model.trim()) {
            models.push(self.model.trim().to_string());
        }
        models.sort();
        models.dedup();
        arka_core::provider::Provider {
            id: self.id.clone(),
            name: self.name.trim().to_string(),
            kind: if self.kind == "anthropic" {
                "anthropic".into()
            } else {
                "openai".into()
            },
            base_url: self.resolved_url(),
            api_key: self.api_key.clone(),
            model: self.model.trim().to_string(),
            models,
            is_default: self.is_default,
            created_at: 0,
            key_unreadable: self.key_unreadable,
        }
    }
}

/// State tab Provider.
#[derive(Default)]
pub struct ProviderState {
    pub rows: Vec<ProvRow>,
    /// Form yang sedang terbuka; `None` = sedang melihat daftar.
    pub form: Option<ProviderForm>,
    /// Pekerjaan jaringan (tes koneksi / ambil daftar model).
    pub job: Option<NetJob>,
    /// Provider yang menunggu konfirmasi hapus: (id, nama).
    pub confirm_delete: Option<(String, String)>,
    /// Kesalahan terakhir dari database (mis. simpan gagal).
    pub error: Option<String>,
}

/// Yang disimpan permanen antar-jalankan (`eframe::Storage`).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Persisted {
    pub theme: ThemeMode,
    pub font_scale: FontScale,
    pub lang: Lang,
    pub sidebar_open: bool,
    pub tab: TabSerde,
    #[serde(default = "ya")]
    pub auto_scroll: bool,
}

fn ya() -> bool {
    true
}

impl Default for Persisted {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            font_scale: FontScale::Medium,
            lang: Lang::Id,
            sidebar_open: true,
            tab: TabSerde(Tab::Chat),
            auto_scroll: true,
        }
    }
}

/// Pembungkus supaya `Tab` bisa diserialisasi tanpa menambah derive di enum UI.
#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct TabSerde(#[serde(with = "tab_codec")] pub Tab);

mod tab_codec {
    use super::Tab;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(t: &Tab, s: S) -> Result<S::Ok, S::Error> {
        let v = match t {
            Tab::Chat => "chat",
            Tab::Provider => "provider",
            Tab::File => "file",
            Tab::Terminal => "terminal",
            Tab::Settings => "settings",
        };
        v.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Tab, D::Error> {
        let s = String::deserialize(d)?;
        Ok(match s.as_str() {
            "provider" => Tab::Provider,
            "file" => Tab::File,
            "terminal" => Tab::Terminal,
            "settings" => Tab::Settings,
            _ => Tab::Chat,
        })
    }
}

/// State interaksi tab File (M6).
///
/// Dipisah dari [`FilesCache`] karena daftar berkas berasal dari disk
/// (di-cache), sedangkan dialog/rename/preview murni state UI.
pub struct FilesUi {
    /// Folder yang sedang dibuka, relatif terhadap workspace (`""` = akar).
    pub dir: String,
    /// Berkas yang pratinjaunya terbuka.
    pub preview: Option<PreviewState>,
    /// Rename langsung di baris: `(path relatif, teks yang sedang diketik)`.
    pub rename: Option<(String, String)>,
    /// Isi kotak "Folder baru"; `Some` = dialog terbuka.
    pub new_folder: Option<String>,
    /// Konfirmasi sebelum dipindahkan ke sampah.
    pub confirm_trash: Option<FileInfo>,
    /// Folder yang sedang dijelajah di pemilih impor bawaan. `Some` = terbuka.
    ///
    /// Pemilih ini dipakai bila platform tidak punya dialog OS (Linux saat
    /// pengembangan) — dan tetap berguna sebagai uji CI karena bisa diklik.
    pub picker_dir: Option<PathBuf>,
    /// Workspace sesi yang sedang ditampilkan tab File.
    ///
    /// `None` = workspace global. Diisi saat pengguna memilih workspace sesi
    /// tertentu, sehingga satu tab File bisa membuka workspace semua sesi.
    pub session_root: Option<PathBuf>,
}

impl Default for FilesUi {
    fn default() -> Self {
        Self {
            dir: String::new(),
            preview: None,
            rename: None,
            new_folder: None,
            confirm_trash: None,
            picker_dir: None,
            session_root: None,
        }
    }
}

/// State kartu engine OpenCode di tab Setelan/Provider.
///
/// Satu saluran [`crate::ocengine::JobEvent`] dipakai semua pekerjaan latar
/// engine (pasang/start/status/model/login/tes). `running` mencatat
/// pekerjaan yang sedang berjalan supaya tombol yang sama tidak menumpuk
/// thread — pola `NetJob`, tapi untuk banyak jenis pekerjaan sekaligus.
pub struct OcUiState {
    pub status: Option<crate::ocengine::Status>,
    pub latest: Option<crate::ocengine::Latest>,
    pub models: Vec<crate::ocengine::OcModel>,
    pub running: HashSet<crate::ocengine::JobKind>,
    pub progress: Option<(i32, String)>,
    pub tx: std::sync::mpsc::Sender<crate::ocengine::JobEvent>,
    pub rx: std::sync::mpsc::Receiver<crate::ocengine::JobEvent>,
    /// Status login browser terakhir (instruksi server / hasil polling).
    pub oauth_status: String,
    pub oauth_attempt: Option<crate::ocengine::OAuthAttempt>,
    /// Kode manual dari browser (mode OAuth `code`).
    pub oauth_code: String,
    /// Waktu (dtk egui) polling OAuth terakhir.
    pub last_oauth_poll: f64,
    /// Terakhir pengambilan model lokal diminta (throttle auto-fetch
    /// saat dropdown model dibuka).
    pub last_models_try: f64,
    /// Prompt tes chat di kartu Setelan.
    pub test_prompt: String,
    pub test_reply: String,
    pub test_busy: bool,
    /// Status + latest sudah pernah diminta sekali (tanpa itu kartu akan
    /// men-spawn thread baru di setiap frame).
    pub checked: bool,
    /// Waktu (dtk egui) muat-ulang riwayat lokal boleh dicoba lagi
    /// sesudah kegagalan terakhir. Kegagalan muat TIDAK menandai sesi
    /// sebagai "sudah dimuat" (dulu begitu, sehingga riwayat sesi yang
    /// gagal dimuat sekali — mis. karena server sedang di-restart untuk
    /// turn sesi lain — kosong terus sampai sesi dibuka ulang); sebagai
    /// gantinya percobaan diulang terbatas sekali per
    /// [`Self::load_retry_after`] ini supaya UI tidak men-spawn thread
    /// muat baru tiap frame.
    pub load_retry_after: f64,
}

impl Default for OcUiState {
    fn default() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            status: None,
            latest: None,
            models: Vec::new(),
            running: HashSet::new(),
            progress: None,
            tx,
            rx,
            oauth_status: String::new(),
            oauth_attempt: None,
            oauth_code: String::new(),
            last_oauth_poll: 0.0,
            last_models_try: 0.0,
            test_prompt: String::new(),
            test_reply: String::new(),
            test_busy: false,
            checked: false,
            load_retry_after: 0.0,
        }
    }
}

impl OcUiState {
    /// Mesin sedang sibuk dengan pekerjaan yang menonaktifkan tombol kartu.
    pub fn busy(&self) -> bool {
        self.running.iter().any(|k| {
            matches!(
                k,
                crate::ocengine::JobKind::Install
                    | crate::ocengine::JobKind::Update
                    | crate::ocengine::JobKind::Start
                    | crate::ocengine::JobKind::Stop
                    | crate::ocengine::JobKind::OAuthBegin
                    | crate::ocengine::JobKind::OAuthPoll
                    | crate::ocengine::JobKind::OAuthComplete
                    | crate::ocengine::JobKind::OAuthCancel
            )
        })
    }

    pub fn is_running(&self, kind: crate::ocengine::JobKind) -> bool {
        self.running.contains(&kind)
    }
}

pub struct AppState {
    pub tab: Tab,
    pub theme: ThemeMode,
    pub font_scale: FontScale,
    pub lang: Lang,
    pub sidebar_open: bool,

    pub paths: AppPaths,
    pub sessions: Vec<SessionRow>,
    pub active_session: Option<String>,
    /// Isi kotak pesan yang belum dikirim.
    pub draft: String,

    /// Pesan singkat di bawah layar (padanan `SnackbarHostState`).
    pub notice: Option<String>,
    /// Modal yang sedang terbuka (padanan dialog Compose).
    pub modal: Modal,
    /// Cadangan picker saat modal sesi baru dibuka: `(id sesi aktif,
    /// provider_id, model)` pada saat modal dibuka. Pilihan engine di
    /// modal mengubah picker langsung (tanpa persist); cadangan ini
    /// dikembalikan bila modal ditinggalkan tanpa sukses — hanya bila
    /// sesi aktif masih sesi yang sama (lihat
    /// [`Self::restore_new_session_picker`]).
    pub new_session_picker_backup: Option<(Option<String>, String, String)>,
    /// Isi folder kerja, dibaca ulang hanya saat diminta (bukan tiap frame).
    pub files: FilesCache,
    /// Interaksi tab File (folder aktif, pratinjau, dialog).
    pub files_ui: FilesUi,
    /// Hasil deteksi PowerShell, disimpan supaya tab Terminal tidak
    /// menjalankan proses baru di setiap frame.
    pub shell: ShellProbe,
    /// State tab Chat (pesan, streaming, provider, dialog).
    pub chat: ChatState,
    /// State tab Terminal (kotak perintah, riwayat, output, status mesin).
    pub term: TermState,
    /// State tab Provider (daftar, form, pekerjaan jaringan).
    pub provider: ProviderState,
    /// Kegagalan database terakhir; ditampilkan supaya "tidak ada sesi" tidak
    /// terlihat sama dengan "database rusak".
    pub db_error: Option<String>,
    /// Setelan yang tersimpan di tabel `settings` (angka agent, prompt,
    /// notifikasi, background, workspace). Dimuat sekali saat start.
    pub prefs: Prefs,
    /// Salinan `prefs` saat terakhir disimpan. Dipakai tab Setelan untuk
    /// menandai "ada perubahan belum disimpan" — membandingkan `prefs`
    /// terhadap dirinya sendiri di frame yang sama selalu sama, jadi tanpa
    /// snapshot ini indikatornya tidak pernah muncul.
    pub prefs_saved: Prefs,
    /// Statistik mesin (RAM/disk/arsitektur), diambil di thread latar karena
    /// `GetDiskFreeSpaceExW` bisa memblokir beberapa detik pada folder jaringan.
    pub sysinfo: SysInfo,
    /// Saluran hasil pembacaan statistik; `Some` = sedang menunggu thread.
    pub sysinfo_rx: Option<std::sync::mpsc::Receiver<SysInfo>>,
    /// Saluran hasil deteksi PowerShell yang berjalan di thread latar.
    ///
    /// Deteksi **menjalankan proses** (`pwsh -v`, atau `powershell.exe`), jadi
    /// memanggilnya dari `draw` membekukan jendela selama proses itu hidup.
    /// Pola di sini sama dengan pekerjaan lain: thread + saluran + `poll`.
    pub shell_probe_rx: Option<std::sync::mpsc::Receiver<Result<Detected, String>>>,
    /// Ringkasan konteks manual (padanan "Ringkas konteks" di Android).
    pub compact_rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    pub compact_running: bool,
    /// Draf konfigurasi server MCP (JSON) di tab Setelan.
    pub mcp_draft: String,
    /// Hasil simpan/validasi MCP terakhir.
    pub mcp_status: Option<String>,
    /// State engine OpenCode lokal (kartu Setelan/Provider + model lokal).
    pub oc: OcUiState,
}

/// Status mesin yang diambil sekali lewat PowerShell (bukan tiap frame).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum InfoState {
    #[default]
    Unknown,
    Ready(Vec<(String, String)>),
    Missing(String),
}

impl InfoState {
    pub fn get(&self, key: &str) -> Option<&str> {
        match self {
            InfoState::Ready(pairs) => pairs
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str()),
            _ => None,
        }
    }
}

/// Semua state tab Terminal.
///
/// Sengaja dipisah dari [`ChatState`]: `chat.terminal_log` adalah catatan
/// perintah yang dijalankan **agent**, sedangkan output di sini adalah
/// perintah yang **diketik pengguna** dan berjalan di thread terpisah.
#[derive(Default)]
pub struct TermState {
    /// Isi kotak perintah.
    pub input: String,
    pub history: History,
    /// Output perintah manual (terus bertambah selama proses berjalan).
    pub output: String,
    /// Perintah pengguna yang sedang berjalan; `None` = tidak ada.
    pub job: Option<Job>,
    /// Baris exit perintah terakhir.
    pub exit: Option<ExitLine>,
    /// Pengambilan status mesin (versi/OS/arch/policy).
    pub info_job: Option<Job>,
    /// Tombol "Tes shell" yang sedang berjalan.
    pub diag_job: Option<Job>,
    pub info: InfoState,
    /// Info sudah pernah dicoba (berhasil **atau** gagal). Tanpa ini, setiap
    /// frame akan mencoba menjalankan PowerShell lagi.
    pub info_attempted: bool,
    /// Hasil tombol "Tes shell".
    pub diagnostic: Option<String>,
    pub ws: Option<WsStats>,
    pub stats_job: Option<StatsJob>,
    /// Workspace yang sedang dihitung `stats_job`/`ws`. Tanpa ini, statistik
    /// sesi pertama terus ditampilkan saat pindah sesi.
    pub stats_path: Option<PathBuf>,
    pub focus_input: bool,
    /// Dropdown riwayat perintah sedang terbuka.
    pub show_history: bool,
}

impl TermState {
    pub fn running(&self) -> bool {
        self.job.as_ref().is_some_and(Job::running)
    }
}

/// Hasil pemeriksaan PowerShell.
#[derive(Clone, Debug, Default)]
pub enum ShellProbe {
    /// Belum diperiksa sama sekali.
    #[default]
    Unknown,
    /// Pemeriksaan sedang berjalan di thread latar.
    Probing,
    Ready(Detected),
    Missing(String),
}

impl ShellProbe {
    pub fn checked(&self) -> bool {
        // `Probing` sudah "checked": tanpa ini `ensure_shell_probe` akan
        // memulai pemeriksaan baru di setiap frame.
        !matches!(self, ShellProbe::Unknown)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Modal {
    #[default]
    None,
    About,
    ConfirmDelete(String),
    /// Pemilih berkas lampiran (di dalam aplikasi). Hanya dipakai pada
    /// jalur non-Windows (pengembangan Linux); di Windows pemilih memakai
    /// dialog OS, jadi variant ini tidak pernah dibuat.
    #[allow(dead_code)]
    PickFile,
    /// Pilih workspace untuk sesi baru: buat folder baru, atau pakai folder
    /// sesi yang sudah ada.
    NewSessionWorkspace,
}

impl AppState {
    pub fn new(paths: AppPaths, persisted: Persisted) -> Self {
        Self {
            tab: persisted.tab.0,
            theme: persisted.theme,
            font_scale: persisted.font_scale,
            lang: persisted.lang,
            sidebar_open: persisted.sidebar_open,
            paths,
            sessions: Vec::new(),
            active_session: None,
            draft: String::new(),
            notice: None,
            modal: Modal::None,
            new_session_picker_backup: None,
            files: FilesCache::new(),
            files_ui: FilesUi::default(),
            shell: ShellProbe::Unknown,
            chat: ChatState {
                auto_scroll: persisted.auto_scroll,
                ..Default::default()
            },
            term: TermState::default(),
            provider: ProviderState::default(),
            db_error: None,
            prefs: Prefs::load(),
            prefs_saved: Prefs::load(),
            sysinfo: SysInfo::default(),
            sysinfo_rx: None,
            shell_probe_rx: None,
            compact_rx: None,
            compact_running: false,
            mcp_draft: arka_core::mcp::servers_json_pretty(),
            mcp_status: None,
            oc: OcUiState::default(),
        }
    }

    /// Salinan untuk `eframe::Storage`.
    ///
    /// Tema/bahasa/ukuran teks ditulis apa adanya, tapi hanya dipakai sebagai
    /// cadangan kalau tabel `settings` belum punya kunci
    /// `theme`/`language`/`font_size` — lihat [`AppState::restore_display`].
    /// Dengan begitu pilihan yang dibuat di Android tidak ditimpa nilai bawaan
    /// desktop saat database dibuka.
    pub fn persist(&self) -> Persisted {
        Persisted {
            theme: self.theme,
            font_scale: self.font_scale,
            lang: self.lang,
            sidebar_open: self.sidebar_open,
            tab: TabSerde(self.tab),
            auto_scroll: self.chat.auto_scroll,
        }
    }

    /// Pulihkan tema/bahasa/ukuran teks dari tabel `settings` **per kunci**.
    ///
    /// Dipanggil `bootstrap_data` (setelah database terbuka), jadi jendela
    /// tidak pernah berkedip ke tema lain: nilai awal dari `Persisted`, lalu
    /// ditimpa nilai tersimpan sebelum frame pertama digambar.
    ///
    /// Kunci yang belum pernah ditulis tidak menyentuh nilai awal. Itu penting:
    /// `Prefs::load` mengembalikan bawaan untuk kunci kosong, dan memakainya
    /// akan menimpa pilihan pengguna (atau pilihan dari Android) dengan bawaan
    /// desktop hanya karena kuncinya belum ada.
    pub fn restore_display(&mut self) {
        if let Some(v) = arka_core::settings::get("theme") {
            self.theme = match v.trim() {
                "dark" => ThemeMode::Dark,
                "light" => ThemeMode::Light,
                _ => ThemeMode::System,
            };
        }
        if let Some(v) = arka_core::settings::get("font_size") {
            self.font_scale = match v.trim() {
                "small" => FontScale::Small,
                "large" => FontScale::Large,
                _ => FontScale::Medium,
            };
        }
        if let Some(v) = arka_core::settings::get("language") {
            self.lang = Lang::from_key(v.trim());
        }
    }

    pub fn tr(&self, id: &str, en: &str, ja: &str) -> String {
        tr(self.lang, id, en, ja)
    }

    pub fn notify(&mut self, text: impl Into<String>) {
        self.notice = Some(text.into());
    }

    /// Ringkas riwayat sesi aktif lewat provider (padanan Android).
    ///
    /// `compact_now` memanggil provider AI, jadi harus di thread latar supaya
    /// jendela tidak beku saat menunggu jawaban.
    pub fn compact_current(&mut self, ctx: &eframe::egui::Context) {
        if self.compact_running {
            return;
        }
        let Some(sid) = self.active_session.clone() else {
            self.notify(self.tr("Buat sesi baru dulu.", "Create a session first.", "先にセッションを。"));
            return;
        };
        let Ok(s) = arka_core::session::get(&sid) else {
            self.notify("Sesi tidak ditemukan.");
            return;
        };
        // Asal sesi, bukan pid tersimpan saja: sesi lokal lama yang pid-nya
        // tertimpa picker cloud tetap punya peta OpenCode, jadi ringkasan
        // konteksnya tetap milik engine lokal.
        if session_origin_is_local(
            s.provider_id.as_deref(),
            crate::ocengine::mapped_session(&sid).is_some(),
        ) {
            self.notify(self.tr(
                "Ringkas konteks tidak tersedia untuk sesi OpenCode lokal; engine yang mengelola konteksnya.",
                "Context summarization is not available for local OpenCode sessions; the engine manages their context.",
                "ローカル OpenCode セッションではコンテキスト要約は利用できません。エンジンが管理します。",
            ));
            return;
        }
        let p = s
            .provider_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
            .and_then(|id| arka_core::provider::get(id).ok())
            .or_else(|| arka_core::provider::default_provider().ok().flatten());
        let Some(p) = p else {
            self.notify(self.tr(
                "Belum ada provider AI. Tambahkan di tab Provider.",
                "No AI provider yet. Add one in the Provider tab.",
                "AI プロバイダーがありません。",
            ));
            return;
        };
        let model = s
            .model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| p.model.clone());

        let (tx, rx) = std::sync::mpsc::channel();
        self.compact_rx = Some(rx);
        self.compact_running = true;
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let result = arka_core::memory::compact_now(&p, &model, &sid);
            let _ = tx.send(result);
            ctx2.request_repaint();
        });
        self.notify(self.tr("Meringkas konteks…", "Summarizing context…", "コンテキストを要約中…"));
    }

    /// Ambil hasil ringkasan konteks (dipanggil sekali per frame).
    pub fn poll_compact(&mut self) {
        let Some(rx) = &self.compact_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(summary)) => {
                self.compact_rx = None;
                self.compact_running = false;
                if let Some(id) = self.active_session.clone() {
                    self.chat.messages = match arka_core::session::messages(&id) {
                        Ok(v) => {
                            let mut msgs: Vec<MsgView> =
                                v.into_iter().map(MsgView::from_core).collect();
                            fill_quotes(&mut msgs);
                            msgs
                        }
                        Err(e) => {
                            self.db_error = Some(e);
                            Vec::new()
                        }
                    };
                }
                let short: String = summary.chars().take(160).collect();
                let label = self.tr("Konteks diringkas", "Context summarized", "要約しました");
                self.notify(format!("{label}: {short}"));
            }
            Ok(Err(e)) => {
                self.compact_rx = None;
                self.compact_running = false;
                self.notify(e);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.compact_rx = None;
                self.compact_running = false;
                self.notify("Ringkasan berhenti tanpa hasil.");
            }
        }
    }

    /// Deteksi PowerShell sekali saja (mahal: menjalankan proses).
    pub fn ensure_shell_probe(&mut self, ctx: &eframe::egui::Context) {
        // Ambil hasil yang sudah siap lebih dulu.
        if let Some(rx) = &self.shell_probe_rx {
            match rx.try_recv() {
                Ok(Ok(d)) => {
                    self.shell = ShellProbe::Ready(d);
                    self.shell_probe_rx = None;
                }
                Ok(Err(e)) => {
                    self.shell = ShellProbe::Missing(e);
                    self.shell_probe_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    // Thread mati tanpa mengirim hasil (panic). Tanpa ini,
                    // kartu status berhenti di "Memeriksa…" selamanya.
                    self.shell =
                        ShellProbe::Missing("Deteksi shell berhenti tanpa hasil".to_string());
                    self.shell_probe_rx = None;
                }
            }
        }
        if !self.shell.checked() && self.shell_probe_rx.is_none() {
            self.start_shell_probe(ctx.clone());
        }
    }

    /// Deteksi ulang (tombol "Periksa ulang") — tetap di thread latar.
    pub fn refresh_shell_probe(&mut self, ctx: &eframe::egui::Context) {
        self.shell_probe_rx = None;
        self.shell = ShellProbe::Unknown;
        self.start_shell_probe(ctx.clone());
    }

    fn start_shell_probe(&mut self, ctx: eframe::egui::Context) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.shell = ShellProbe::Probing;
        self.shell_probe_rx = Some(rx);
        std::thread::spawn(move || {
            // `detect()` bisa memakan ratusan milidetik (menjalankan proses).
            // Inilah alasan jalur ini tidak boleh dipanggil dari `draw`.
            let _ = tx.send(crate::pwsh::detect());
            ctx.request_repaint();
        });
    }

    /// Folder kerja yang **sedang berlaku**.
    ///
    /// Sumber kebenarannya adalah `paths::workspace_display()`: di situ
    /// pilihan pengguna dari tab Setelan (`core::workspace_path`) diterapkan,
    /// jadi prompt, `run_command`, tab File, dan tab Terminal tidak bisa
    /// memakai folder yang berbeda. `self.paths.workspace` tetap disimpan
    /// sebagai bawaan pabrik (kalau database gagal dibuka).
    pub fn workspace(&self) -> PathBuf {
        let shown = arka_core::paths::workspace_display();
        if !shown.is_empty() {
            PathBuf::from(shown)
        } else {
            self.paths.workspace.clone()
        }
    }

    /// Terapkan `workspace_path` dari setelan ke path global, lalu buat
    /// foldernya. Dipanggil saat start dan setelah tombol Simpan ditekan.
    ///
    /// Idempoten: kalau pilihan pengguna **sama** dengan bawaan `AppPaths`,
    /// override-nya dilepas supaya `paths::workspace()` tetap mengikuti
    /// `AppPaths` — penting untuk test yang menunjuk folder sementara, dan
    /// membuat "kosong = folder bawaan" benar-benar berarti bawaan.
    pub fn apply_workspace(&self) -> Result<PathBuf, String> {
        let raw = self.prefs.workspace_path.trim();
        let dir = if raw.is_empty() {
            arka_core::paths::clear_workspace_override();
            self.paths.workspace.clone()
        } else {
            let dir = PathBuf::from(raw);
            if dir == self.paths.workspace {
                arka_core::paths::clear_workspace_override();
            } else {
                arka_core::paths::override_workspace(dir.clone());
            }
            dir
        };
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Gagal membuat workspace {}: {e}", dir.display()))?;
        Ok(dir)
    }

    /// Ambil statistik mesin sekali di thread latar (tidak pernah dari `draw`).
    pub fn ensure_sysinfo(&mut self, ctx: &eframe::egui::Context) {
        if let Some(rx) = &self.sysinfo_rx {
            match rx.try_recv() {
                Ok(info) => {
                    self.sysinfo = info;
                    self.sysinfo_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.sysinfo_rx = None;
                }
            }
        }
        if !self.sysinfo_rx.is_none() || !self.sysinfo.arch.is_empty() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.sysinfo_rx = Some(rx);
        let ws = self.workspace();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let info = crate::sysinfo::collect(&ws);
            let _ = tx.send(info);
            ctx.request_repaint();
        });
    }

    // ── Terminal ───────────────────────────────────────────────────────────

    /// Batas output perintah manual: lebih besar dari `Limits::default()`
    /// karena pengguna sendiri yang menjalankan `dir /s`, bukan model.
    fn term_limits() -> crate::pump::Limits {
        crate::pump::Limits {
            max_chars: crate::pwsh::RAW_OUTPUT_CAP,
            timeout: crate::pwsh::default_timeout(),
        }
    }

    /// Shell untuk eksekusi manual, atau pesan galat bila tidak ada.
    fn term_shell(
        &mut self,
        ctx: &eframe::egui::Context,
    ) -> Result<crate::pwsh::PwshShell, String> {
        self.ensure_shell_probe(ctx);
        match &self.shell {
            ShellProbe::Ready(d) => {
                // Workspace mungkin belum pernah dibuat (mis. pengguna baru
                // menghapusnya). Tanpa ini PowerShell gagal dengan pesan
                // "directory does not exist" yang membingungkan.
                let ws = self.workspace();
                std::fs::create_dir_all(&ws)
                    .map_err(|e| format!("Gagal membuat workspace {}: {e}", ws.display()))?;
                Ok(crate::pwsh::PwshShell::with(
                    d.program.clone(),
                    ws,
                    Self::term_limits(),
                ))
            }
            ShellProbe::Missing(e) => Err(e.clone()),
            ShellProbe::Probing => Err("Shell masih diperiksa".into()),
            ShellProbe::Unknown => Err("Shell belum diperiksa".into()),
        }
    }

    /// Jalankan isi kotak perintah di thread latar.
    pub fn run_terminal(&mut self, ctx: &eframe::egui::Context) {
        let cmd = self.term.input.trim().to_string();
        if cmd.is_empty() {
            return;
        }
        if self.term.running() {
            self.notify(self.tr(
                "Masih ada perintah berjalan. Tekan Stop dulu.",
                "A command is still running. Press Stop first.",
                "まだ実行中のコマンドがあります。先に Stop を押してください。",
            ));
            return;
        }
        match self.term_shell(ctx) {
            Ok(shell) => {
                // Riwayat dicatat **sebelum** dijalankan: perintah yang gagal
                // spawn pun tetap layak diketik ulang dengan panah ↑.
                self.term.history.push(&cmd);
                self.term.output.clear();
                self.term.exit = None;
                self.term.input.clear();
                self.term.focus_input = true;
                self.term.show_history = false;
                // Perintah manual berjalan di workspace sesi yang sedang
                // dibuka, bukan folder global (padanan terminal Android).
                self.term.job = Some(super::term_job::start_in(
                    TaskKind::Run,
                    cmd,
                    Some(self.session_workspace()),
                    shell,
                    ctx.clone(),
                ));
            }
            Err(e) => {
                self.term.output = format!("! {e}");
                self.term.exit = None;
            }
        }
    }

    /// Minta perintah yang sedang berjalan berhenti (tombol Stop).
    pub fn stop_terminal(&mut self) {
        if let Some(job) = &self.term.job {
            job.cancel();
        }
    }

    /// Ambil status mesin sekali saja (setiap panggilan = satu proses).
    pub fn ensure_term_info(&mut self, ctx: &eframe::egui::Context) {
        if self.term.info_attempted || self.term.info_job.is_some() {
            return;
        }
        // Tanpa shell, tidak ada yang bisa ditanyakan — biarkan `Unknown`
        // supaya UI menampilkan "—" alih-alih pesan galat kedua.
        if !matches!(self.shell, ShellProbe::Ready(_)) {
            return;
        }
        self.term.info_attempted = true;
        match self.term_shell(ctx) {
            Ok(shell) => {
                self.term.info_job = Some(super::term_job::start(
                    TaskKind::Info,
                    String::new(),
                    shell,
                    ctx.clone(),
                ));
            }
            Err(e) => self.term.info = InfoState::Missing(e),
        }
    }

    /// Tombol "Tes shell": satu proses yang hasilnya ditampilkan apa adanya.
    pub fn run_terminal_diagnostic(&mut self, ctx: &eframe::egui::Context) {
        if self.term.diag_job.is_some() {
            return;
        }
        match self.term_shell(ctx) {
            Ok(shell) => {
                self.term.diagnostic = None;
                self.term.diag_job = Some(super::term_job::start(
                    TaskKind::Diagnostic,
                    String::new(),
                    shell,
                    ctx.clone(),
                ));
            }
            Err(e) => self.term.diagnostic = Some(format!("! {e}")),
        }
    }

    /// Hitung isi workspace sekali per sesi (rekursif → thread latar).
    pub fn ensure_workspace_stats(&mut self, ctx: &eframe::egui::Context) {
        let ws = self.session_workspace();
        if self.term.stats_job.is_some() {
            return;
        }
        // `stats_path` kosong = statistik disuntik pemanggil lain (tes);
        // anggap milik workspace saat ini, jangan dihapus.
        if self.term.ws.is_some()
            && (self.term.stats_path.is_none()
                || self.term.stats_path.as_deref() == Some(ws.as_path()))
        {
            return;
        }
        self.term.stats_path = Some(ws.clone());
        self.term.ws = None;
        self.term.stats_job = Some(super::term_job::start_stats(ws, ctx.clone()));
    }

    /// Pindahkan hasil pekerjaan terminal yang sudah selesai ke state tampilan.
    ///
    /// Dipanggil sekali per frame dari layar Terminal. `Job` sendiri yang
    /// mengakumulasi output selama berjalan; setelah selesai isinya dipindah ke
    /// [`TermState::output`] supaya `Job` (dan salurannya) bisa dilepas.
    pub fn poll_terminal(&mut self) {
        // Perintah pengguna.
        let mut finished: Option<(String, JobState, Option<ExitLine>)> = None;
        if let Some(job) = self.term.job.as_mut() {
            job.poll();
            if !job.running() {
                finished = Some((job.output.clone(), job.state.clone(), job.exit));
            }
        }
        if let Some((output, state, exit)) = finished {
            self.term.output = output;
            self.term.exit = exit;
            self.term.job = None;
            if let JobState::Failed(e) = state {
                if !self.term.output.is_empty() {
                    self.term.output.push_str("\n\n");
                }
                self.term.output.push_str(&format!("! {e}"));
                self.term.exit = None;
            }
        }

        // Status mesin.
        let mut info: Option<(Option<Vec<(String, String)>>, JobState)> = None;
        if let Some(job) = self.term.info_job.as_mut() {
            job.poll();
            if !job.running() {
                info = Some((job.info.clone(), job.state.clone()));
            }
        }
        if let Some((pairs, state)) = info {
            self.term.info_job = None;
            self.term.info = match (pairs, state) {
                (Some(v), _) => InfoState::Ready(v),
                (None, JobState::Failed(e)) => InfoState::Missing(e),
                _ => InfoState::Unknown,
            };
        }

        // Diagnostik.
        let mut diag: Option<(Option<String>, JobState)> = None;
        if let Some(job) = self.term.diag_job.as_mut() {
            job.poll();
            if !job.running() {
                diag = Some((job.diagnostic.clone(), job.state.clone()));
            }
        }
        if let Some((text, state)) = diag {
            self.term.diag_job = None;
            self.term.diagnostic = match (text, state) {
                (Some(t), _) => Some(t),
                (None, JobState::Failed(e)) => Some(format!("! {e}")),
                _ => None,
            };
        }

        // Ukuran workspace. Hasil dari sesi yang sudah ditinggalkan dibuang.
        // Path dihitung sebelum pinjaman mutable `stats_job` supaya tidak
        // meminjam `self` dua kali.
        let current_ws = self.session_workspace();
        if let Some(job) = self.term.stats_job.as_mut() {
            if let Some(stats) = job.poll() {
                if self.term.stats_path.as_deref() == Some(current_ws.as_path()) {
                    self.term.ws = Some(stats);
                }
            }
        }
        if self.term.stats_job.as_ref().is_some_and(|j| j.done()) {
            self.term.stats_job = None;
        }
    }

    /// "Bersihkan": buang output & hasil tes, bukan riwayat perintah.
    pub fn clear_terminal(&mut self) {
        self.term.output.clear();
        self.term.exit = None;
        self.term.diagnostic = None;
    }

    // ── Data (arka_core) ────────────────────────────────────────────────────

    /// Baca ulang daftar sesi & provider dari database.
    ///
    /// Kegagalan **tidak** membuat UI panik: pesannya disimpan di
    /// [`AppState::db_error`] supaya terlihat di layar. Ini penting karena
    /// test UI berjalan tanpa database — dan harus tetap bisa menggambar.
    pub fn refresh_sessions(&mut self) {
        match arka_core::session::list() {
            Ok(list) => {
                self.sessions = list
                    .into_iter()
                    .map(|s| SessionRow {
                        subtitle: format!(
                            "{} pesan \u{00B7} {}",
                            s.message_count,
                            s.model.as_deref().unwrap_or("default")
                        ),
                        id: s.id,
                        title: s.title,
                    })
                    .collect();
                self.db_error = None;
            }
            Err(e) => self.db_error = Some(e),
        }
    }

    /// Baca ulang provider + pilih default kalau belum ada yang dipilih.
    pub fn refresh_providers(&mut self) {
        let Ok(list) = arka_core::provider::list() else {
            return;
        };
        self.chat.providers = list
            .iter()
            .map(|p| ProviderRow {
                id: p.id.clone(),
                name: p.name.clone(),
                model: p.model.clone(),
                models: p.models.clone(),
                has_key: !p.api_key.trim().is_empty() || p.key_unreadable,
                is_default: p.is_default,
            })
            .collect();

        // Provider semu OpenCode (lokal): bukan baris database, sama seperti
        // Android. Selalu ada supaya sesi lokal tetap terbuka walau engine
        // belum terpasang; daftar modelnya diisi dari server saat dimuat.
        let local_entries: Vec<String> =
            self.oc.models.iter().map(|m| m.entry()).collect();
        let local_model = local_entries.first().cloned().unwrap_or_default();
        self.chat.providers.push(ProviderRow {
            id: crate::ocengine::LOCAL_PROVIDER_ID.to_string(),
            name: tr(
                self.lang,
                "OpenCode (lokal)",
                "OpenCode (local)",
                "OpenCode（ローカル）",
            )
            .to_string(),
            model: local_model,
            models: local_entries,
            has_key: true,
            is_default: false,
        });

        if self
            .chat
            .providers
            .iter()
            .all(|p| p.id != self.chat.provider_id)
        {
            let def = list.iter().find(|p| p.is_default).or_else(|| list.first());
            match def {
                Some(p) => {
                    self.chat.provider_id = p.id.clone();
                    if self.chat.model.is_empty() {
                        self.chat.model = p.model.clone();
                    }
                }
                None => {
                    self.chat.provider_id.clear();
                }
            }
        }
    }

    /// Buka sesi: muat riwayat, provider, dan model yang dipakai sesi itu.
    pub fn open_session(&mut self, id: String) {
        self.active_session = Some(id.clone());
        // Setiap pembukaan (pertama maupun buka-ulang sesi yang sama)
        // mulai dari bawah: nonce baru memberi ScrollArea pesan state
        // egui yang segar, dan pending memaksa stick satu kali sampai
        // frame pertama terkonfirmasi mendarat di bawah — keduanya
        // berlaku walau `auto_scroll` pengguna mati.
        self.chat.scroll_nonce = self.chat.scroll_nonce.wrapping_add(1);
        self.chat.scroll_to_bottom_pending = true;
        self.chat.streaming.clear();
        self.chat.unread.remove(&id);
        // Pandangan OpenCode mengikuti sesi yang dibuka, tapi kartu form
        // SEMUA sesi tetap antre (termasuk teks jawaban yang sudah
        // diketik): berpindah sesi tidak boleh membuang form sesi lain —
        // sama seperti ApprovalCard/QuestionCard core yang memang
        // dipertahankan lintas sesi.
        self.chat.oc_messages.clear();
        self.chat.oc_loaded_for = None;
        // Buka sesi (termasuk buka-ulang) selalu boleh mencoba muat
        // riwayat lokal segera: kegagalan muat sesi sebelumnya tidak
        // boleh menahan muatan sesi ini sampai tenggat percobaan ulang.
        self.oc.load_retry_after = 0.0;
        // Tab File mengikuti workspace sesi yang baru dibuka, bukan pilihan
        // manual dari sesi sebelumnya.
        self.files_ui.session_root = None;
        self.files_ui.dir.clear();
        self.chat.messages = match arka_core::session::messages(&id) {
            Ok(v) => {
                let mut msgs: Vec<MsgView> = v.into_iter().map(MsgView::from_core).collect();
                fill_quotes(&mut msgs);
                msgs
            }
            Err(e) => {
                self.db_error = Some(e);
                Vec::new()
            }
        };
        self.chat.reply_target = None;
        // Provider & model sesi ini. Sesi lama bisa punya provider yang sudah
        // dihapus atau tidak punya model sama sekali; keduanya dulu membuat
        // header menampilkan pilihan sesi sebelumnya, sehingga pesan dikirim
        // ke provider yang salah tanpa peringatan.
        let stored = arka_core::session::get(&id).ok();
        // Asal engine sesi ini diturunkan dari pid tersimpan MENTAH (sebelum
        // difilter ke daftar provider di bawah) atau peta OpenCode-nya.
        // Peta menutup kasus baris lama yang providernya tertimpa picker
        // cloud sebelum kunci picker ada: riwayat sesi seperti itu tetap
        // di server OpenCode, bukan di database Arka. Asal ini yang
        // menentukan sumber pesan & dispatch kirim selama sesi terbuka.
        self.chat.session_is_local = session_origin_is_local(
            stored.as_ref().and_then(|s| s.provider_id.as_deref()),
            crate::ocengine::mapped_session(&id).is_some(),
        );
        let pid = stored
            .as_ref()
            .and_then(|s| s.provider_id.clone())
            .filter(|pid| self.chat.providers.iter().any(|p| &p.id == pid));
        match pid {
            Some(pid) => self.chat.provider_id = pid,
            // Provider sesi hilang: pakai default supaya chat tetap bisa jalan.
            None => self.select_default_provider(),
        }
        let model = stored
            .as_ref()
            .and_then(|s| s.model.clone())
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        self.chat.model = match model.clone() {
            Some(m) => m,
            // Tanpa model: pakai model utama provider yang baru dipilih, bukan
            // membiarkan model sesi sebelumnya terbawa.
            None => self
                .chat
                .providers
                .iter()
                .find(|p| p.id == self.chat.provider_id)
                .map(|p| p.model.trim().to_string())
                .filter(|m| !m.is_empty())
                .unwrap_or_default(),
        };
        // Selaraskan picker dengan ASAL sesi: baris lama yang pid
        // tersimpannya tertimpa picker engine lain (sebelum kunci picker)
        // memulihkan picker dari pid tersimpan di atas — tanpa langkah
        // ini header menampilkan provider/model engine yang salah untuk
        // sesi ini, walau sumber pesan & dispatch sudah mengikuti asal.
        if self.chat.session_is_local {
            let raw_stored_is_local = stored
                .as_ref()
                .and_then(|s| s.provider_id.as_deref())
                .is_some_and(|p| p.trim() == crate::ocengine::LOCAL_PROVIDER_ID);
            let first_local_entry = self
                .oc
                .models
                .first()
                .map(|m| m.entry())
                .unwrap_or_default();
            self.chat.provider_id = crate::ocengine::LOCAL_PROVIDER_ID.to_string();
            self.chat.model = local_origin_picker_model(
                raw_stored_is_local,
                model.as_deref(),
                &first_local_entry,
            );
        } else if self.chat.provider_id == crate::ocengine::LOCAL_PROVIDER_ID {
            // Sesi core yang pickernya ter-resolve ke pseudo-provider
            // lokal (provider tersimpan hilang -> default lokal):
            // pilih ulang provider non-lokal terbaik, atau kosongkan.
            match best_non_local_provider(&self.chat.providers) {
                Some(p) => {
                    self.chat.provider_id = p.id.clone();
                    self.chat.model = p.model.trim().to_string();
                }
                None => {
                    self.chat.provider_id.clear();
                    self.chat.model.clear();
                }
            }
        }
        self.chat.model_query.clear();
        self.chat.model_input = None;
    }

    /// Pilih provider yang masuk akal saat provider sesi tidak ada lagi.
    ///
    /// Urutannya: default yang punya kunci, default apa pun, provider mana pun
    /// yang punya kunci, lalu yang pertama. Langkah ketiga sengaja ada: kalau
    /// default belum diisi kuncinya tetapi provider lain sudah, memilih
    /// provider berkunci membuat chat langsung bisa dipakai — dan itulah satu-
    /// satunya pilihan yang tidak berakhir di pesan "API key belum diisi".
    ///
    /// Pemilihan ini tanpa syarat: satu-satunya pemanggil adalah
    /// [`Self::open_session`] saat provider tersimpan sesi yang dibuka tidak
    /// ada lagi, dan provider yang sedang terpilih pada saat itu adalah
    /// milik sesi SEBELUMNYA. Mempertahankannya hanya karena masih ada di
    /// daftar akan mewariskan provider yang salah ke sesi ini.
    fn select_default_provider(&mut self) {
        let rows = &self.chat.providers;
        self.chat.provider_id = rows
            .iter()
            .find(|p| p.is_default && p.has_key)
            .or_else(|| rows.iter().find(|p| p.is_default))
            .or_else(|| rows.iter().find(|p| p.has_key))
            .or_else(|| rows.first())
            .map(|p| p.id.clone())
            .unwrap_or_default();
    }

    /// Baca ulang pesan sesi yang sedang dibuka dari database.
    ///
    /// Dipanggil saat agent selesai: teks final sudah disimpan oleh core, dan
    /// buffer streaming hanyalah salinan sementara.
    pub fn reload_messages(&mut self) {
        self.chat.streaming.clear();
        let Some(id) = self.active_session.clone() else {
            return;
        };
        match arka_core::session::messages(&id) {
            Ok(v) => {
                let mut msgs: Vec<MsgView> = v.into_iter().map(MsgView::from_core).collect();
                fill_quotes(&mut msgs);
                self.chat.messages = msgs;
            }
            Err(e) => self.db_error = Some(e),
        }
    }

    /// Buka dialog pemilihan workspace untuk sesi baru.
    ///
    /// Sesi baru tidak langsung dibuat: pengguna memilih dulu mau workspace
    /// baru (kosong, terpisah) atau memakai workspace yang sudah ada. Tanpa
    /// pilihan ini, setiap sesi akan diam-diam berbagi satu folder — persis
    /// yang ingin dihindari.
    pub fn request_new_session(&mut self) {
        // Cadangkan picker sesi aktif SEBELUM modal boleh mengubahnya
        // lewat pilihan engine. Hanya saat membuka modal baru: bila
        // modal sudah terbuka, cadangan asli (picker sebelum dibalik di
        // modal) tidak boleh tertimpa picker yang sudah dibalik.
        if self.modal != Modal::NewSessionWorkspace {
            self.new_session_picker_backup = Some((
                self.active_session.clone(),
                self.chat.provider_id.clone(),
                self.chat.model.clone(),
            ));
        }
        self.modal = Modal::NewSessionWorkspace;
    }

    /// Kembalikan picker dari cadangan modal sesi baru, lalu buang
    /// cadangannya. Hanya bila sesi aktif masih sesi yang dicadangkan:
    /// pengguna bisa berpindah sesi di belakang modal yang tidak
    /// memblokir, dan picker sesi baru itu bukan milik kita untuk
    /// ditimpa — dalam kasus itu cadangan hanya dibuang.
    pub fn restore_new_session_picker(&mut self) {
        let Some((sid, pid, model)) = self.new_session_picker_backup.take() else {
            return;
        };
        if self.active_session == sid {
            self.chat.provider_id = pid;
            self.chat.model = model;
        }
    }

    /// Atur picker untuk sesi yang AKAN dibuat dari modal sesi baru.
    /// Langsung, tanpa persist: sesi aktif tidak berubah, dan persist
    /// apa pun di sini akan menimpa baris sesi aktif dengan engine yang
    /// salah. `create_session_in` membaca picker ini saat pembuatan.
    ///
    /// `local = true` → pseudo-provider OpenCode + entri model lokal
    /// pertama (atau kosong). `local = false` → provider non-lokal
    /// terbaik ([`best_non_local_provider`]) + model utamanya, atau
    /// kosong semua bila tidak ada provider non-lokal.
    pub fn set_creation_engine_picker(&mut self, local: bool) {
        if local {
            self.chat.provider_id = crate::ocengine::LOCAL_PROVIDER_ID.to_string();
            self.chat.model = self
                .oc
                .models
                .first()
                .map(|m| m.entry())
                .unwrap_or_default();
        } else {
            match best_non_local_provider(&self.chat.providers) {
                Some(p) => {
                    self.chat.provider_id = p.id.clone();
                    self.chat.model = p.model.trim().to_string();
                }
                None => {
                    self.chat.provider_id.clear();
                    self.chat.model.clear();
                }
            }
        }
    }

    /// Buat sesi dengan workspace baru di bawah folder induk sesi.
    ///
    /// Nama folder memakai id sesi supaya unik dan tidak bentrok; dibuat lebih
    /// dulu supaya kegagalan pembuatan folder terlihat sebelum sesi tercatat.
    pub fn create_session_with_new_workspace(&mut self) -> bool {
        let dir = self.sessions_root().join(arka_core::session::new_id());
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.notify(format!(
                "{} {}: {e}",
                self.tr("Gagal membuat workspace", "Failed to create workspace", "ワークスペースの作成に失敗しました"),
                dir.display()
            ));
            return false;
        }
        self.create_session_in(&dir.to_string_lossy())
    }

    /// Buat sesi yang memakai folder sesi lain sebagai workspace bersama.
    pub fn create_session_sharing(&mut self, workspace: &str) -> bool {
        self.create_session_in(workspace)
    }

    /// Folder induk semua workspace sesi.
    pub fn sessions_root(&self) -> PathBuf {
        self.paths.data_dir.join("sessions")
    }

    /// Buat sesi dengan workspace baru tanpa dialog — dipakai saat aplikasi
    /// start dengan daftar sesi kosong, ketika tidak ada yang bisa ditanya.
    pub fn create_session(&mut self) {
        let _ = self.create_session_with_new_workspace();
    }

    /// Berhasil = `true`. Pemanggil modal memakai ini untuk memutuskan
    /// mengembalikan picker cadangan ([`Self::restore_new_session_picker`])
    /// pada jalur gagal.
    fn create_session_in(&mut self, workspace: &str) -> bool {
        // Asal sesi baru = picker yang aktif saat pembuatan: picker lokal
        // membuat sesi lokal, picker biasa membuat sesi core. Tanpa sesi
        // aktif picker bebas dipilih (lihat kunci picker di chat.rs).
        let creation_is_local = self.active_is_oc_local();
        let provider = if self.chat.provider_id.is_empty() {
            None
        } else {
            Some(self.chat.provider_id.clone())
        };
        let model = if self.chat.model.is_empty() {
            None
        } else {
            Some(self.chat.model.clone())
        };
        match arka_core::session::create_in(
            &self.tr("Sesi baru", "New session", "新しいセッション"),
            provider.as_deref(),
            model.as_deref(),
            workspace,
        ) {
            Ok(s) => {
                self.refresh_sessions();
                self.open_session(s.id);
                // `open_session` menurunkan asal dari baris tersimpan (yang
                // ditulis dari picker yang sama di atas); penetapan
                // eksplisit ini menjaga asal tetap dari picker pembuatan
                // walau baris tersimpan tidak terbaca saat sesi dibuka.
                self.chat.session_is_local = creation_is_local;
                self.chat.focus_input = true;
                self.modal = Modal::None;
                // Pembuatan sukses: picker sesi baru ini yang berlaku,
                // cadangan modal dibuang tanpa dikembalikan.
                self.new_session_picker_backup = None;
                true
            }
            Err(e) => {
                self.notify(e);
                false
            }
        }
    }

    /// Workspace sesi yang sedang dibuka, atau workspace global kalau sesi
    /// belum punya sendiri (sesi lama).
    pub fn session_workspace(&self) -> PathBuf {
        let Some(id) = self.active_session.as_deref() else {
            return self.workspace();
        };
        match arka_core::session::get(id) {
            Ok(s) if !s.workspace.trim().is_empty() => PathBuf::from(s.workspace),
            _ => self.workspace(),
        }
    }

    /// Workspace semua sesi, untuk tab File dan pilihan workspace bersama.
    ///
    /// Mengembalikan pasangan (judul sesi, path). Duplikat dibuang supaya dua
    /// sesi yang berbagi folder tidak tampil dua kali.
    pub fn all_session_workspaces(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for s in arka_core::session::list().unwrap_or_default() {
            let ws = s.workspace.trim();
            if ws.is_empty() {
                continue;
            }
            if out.iter().any(|(_, p)| p == ws) {
                continue;
            }
            out.push((s.title, ws.to_string()));
        }
        out
    }

    /// Bersihkan semua state runtime milik satu sesi yang sudah dihapus.
    ///
    /// Urutan penting: turn engine sesi dibatalkan DULUAN
    /// (`chat.engine.cancel`) supaya waiter approval/pertanyaan di core
    /// (yang polling flag cancel) dan turn OpenCode berhenti, BARU kartu
    /// serta state per-sesi dibuang. Membuang kartu lebih dulu tanpa
    /// cancel akan meninggalkan thread agent memblok menunggu jawaban
    /// sampai timeout core.
    ///
    /// `cancel` sengaja tinggal di dalam helper (bukan di pemanggil)
    /// supaya urutan cancel-sebelum-purge tidak bisa terlewat oleh
    /// pemanggil mana pun; untuk sesi yang tidak sedang berjalan,
    /// `cancel` tidak melakukan apa-apa. Hapus di database, mapping
    /// sesi OpenCode (`ocengine::clear_mapped_session`, state global di
    /// luar `AppState`), dan `refresh_sessions` tetap tugas
    /// [`Self::delete_session`] — helper ini hanya menyentuh state
    /// `AppState`/`ChatState` supaya bisa diuji tanpa database.
    ///
    /// Sesi juga ditandai mati di `chat.dead_sessions` (id AKAR) supaya
    /// kejadian susulan dari turn yang dibatalkan — yang bisa tiba
    /// sesudah purge — dibuang `handle()` alih-alih menghidupkan lagi
    /// steps/kartu/unread sesi ini. Entri tidak pernah dihapus: id sesi
    /// adalah UUID yang tidak dipakai ulang.
    ///
    /// Apakah sesi ini yang sedang aktif diturunkan dari
    /// `active_session` di sini, bukan parameter pemanggil: hanya bila
    /// sesi aktif label aktivitas global dibersihkan dan pandangan sesi
    /// aktif (active_session/messages/streaming) dikosongkan — label itu
    /// milik sesi aktif/terakhir yang berprogres, jadi menghapus sesi
    /// LATAR tidak boleh memadamkannya.
    pub fn purge_session_runtime(&mut self, id: &str) {
        let was_active = self.active_session.as_deref() == Some(id);
        // 1. Tandai mati (id akar) dulu: kejadian susulan turn ini dari
        //    titik ini dibuang handle(). Tidak pernah dibersihkan
        //    kembali — id sesi adalah UUID yang tidak dipakai ulang.
        self.chat
            .dead_sessions
            .insert(root_session_id(id).to_string());
        // 2. Hentikan turn engine sesi ini (sesi lain tidak terpengaruh).
        self.chat.engine.cancel(id);
        // 3. Langkah aktivitas per sesi, termasuk kunci "#<indeks>" di
        //    open_steps — pola yang sama dengan pembersihan awal turn
        //    di send(). Kunci sub-agent ("<id>:subN") ikut dibuang.
        //    Prefix selalu menyertakan pemisah (`#`/`:sub`) sehingga id
        //    yang menjadi awalan id lain ("a" vs "ab") tidak ikut terhapus.
        self.chat.steps.remove(id);
        let sub_prefix = format!("{id}:sub");
        self.chat.steps.retain(|k, _| !k.starts_with(&sub_prefix));
        let prefix = format!("{id}#");
        self.chat
            .open_steps
            .retain(|k| k != id && !k.starts_with(&prefix) && !k.starts_with(&sub_prefix));
        // 4. Kartu antrean milik sesi ini (termasuk sub-agent-nya) supaya
        //    tidak menggantung di kepala dialog untuk sesi yang mati.
        self.chat.approvals.retain(|c| c.root_session() != id);
        self.chat.questions.retain(|c| c.root_session() != id);
        self.chat.oc_forms.retain(|c| c.session != id);
        // Entri balasan OpenCode yang sedang terbang milik sesi ini ikut
        // dibuang: hasil POST-nya yang susulan nanti hanya menemukan
        // tombstone di apply_oc_reply_result dan tidak menghidupkan apa
        // pun. Kunci adalah sesi akar, jadi sub-agent ikut ter-cover.
        self.chat
            .oc_reply_inflight
            .retain(|(s, _, _)| root_session_id(s) != id);
        // 5. Badge belum-dibaca sesi ini.
        self.chat.unread.remove(id);
        // 6. Pandangan OpenCode lokal hanya dibuang bila menunjuk sesi ini.
        if self.chat.oc_loaded_for.as_deref() == Some(id) {
            self.chat.oc_loaded_for = None;
            self.chat.oc_messages.clear();
        }
        if was_active {
            self.active_session = None;
            // Tanpa sesi aktif tidak ada yang perlu dipaksa ke bawah;
            // pembukaan berikutnya menaikkan nonce + memasang pending
            // lagi lewat `open_session`.
            self.chat.scroll_to_bottom_pending = false;
            // Tanpa sesi aktif tidak ada asal: picker bebas lagi untuk
            // sesi yang akan dibuat berikutnya.
            self.chat.session_is_local = false;
            self.chat.messages.clear();
            self.chat.streaming.clear();
            self.chat.activity.clear();
        }
    }

    /// Daftarkan satu balasan OpenCode sebagai sedang terbang. Mengembalikan
    /// `false` bila `(session, kind, id)` sudah terdaftar — klik duplikat
    /// selama POST pertama masih berjalan ditolak senyap (tombol kartu
    /// juga dimatikan selama itu), supaya server tidak menerima jawaban
    /// ganda dan hasil pertama tidak tertimpa hasil kedua. `kind` ikut
    /// dalam kunci: izin dan form se-id dalam satu sesi tidak
    /// saling memblokir.
    pub fn oc_reply_begin(&mut self, session: &str, kind: OcReplyKind, id: &str) -> bool {
        self.chat
            .oc_reply_inflight
            .insert((session.to_string(), kind, id.to_string()))
    }

    pub fn oc_reply_in_flight(&self, session: &str, kind: OcReplyKind, id: &str) -> bool {
        self.chat
            .oc_reply_inflight
            .contains(&(session.to_string(), kind, id.to_string()))
    }

    /// Terapkan hasil POST balasan OpenCode dari thread latar.
    ///
    /// Kartu SENGAJA tidak dihapus saat klik — hanya di sini:
    /// - `Ok` → kartu dicocokkan dengan `(session, kind, id)` dihapus; notice
    ///   sukses izin baru muncul sekarang (dulu optimistis saat klik,
    ///   jadi kegagalan tidak terlihat). Form tetap tanpa notice sukses,
    ///   sama seperti sebelumnya.
    /// - `Err` → kartu dibiarkan persis apa adanya (ketikan/pilihan
    ///   utuh), entri in-flight dibersihkan supaya bisa dicoba lagi, dan
    ///   kesalahan diberitahukan dengan jelas.
    /// - Sesi mati (tombstone) → hanya entri in-flight dibersihkan; tanpa
    ///   notice dan tanpa menghidupkan lagi kartu sesi yang sudah dihapus
    ///   (kartunya sudah dibuang `purge_session_runtime`).
    ///
    /// Interaksi dedup `run_chat` (`last_perm`/`last_form` di ocengine):
    /// kartu yang dipertahankan saat gagal tetap tampil, jadi dedup yang
    /// menekan emisi ulang id yang sama tidak berbahaya — pengguna masih
    /// punya kartu untuk mencoba lagi. Balasan yang berhasil membersihkan
    /// pending di server, sehingga poll `None` berikutnya me-reset dedup
    /// seperti sebelumnya.
    ///
    /// Notice sukses/gagal hanya muncul bila kartu yang cocok memang
    /// masih tampil: `Finished` bisa saja lebih dulu membuang kartu turn
    /// yang sudah berakhir selagi POST masih terbang, dan hasil susulan
    /// itu tidak perlu memberi tahu apa pun.
    pub fn apply_oc_reply_result(&mut self, outcome: OcReplyOutcome) {
        self.chat
            .oc_reply_inflight
            .remove(&(outcome.session.clone(), outcome.kind, outcome.id.clone()));
        if self.chat.is_dead_session(&outcome.session) {
            return;
        }
        match outcome.result {
            Ok(()) => match outcome.kind {
                OcReplyKind::Permission => {
                    let before = self.chat.approvals.len();
                    self.chat.approvals.retain(|c| {
                        !(c.local && c.session == outcome.session && c.id == outcome.id)
                    });
                    if self.chat.approvals.len() != before {
                        self.notify(match outcome.choice {
                            2 => self.tr(
                                "Diizinkan selalu di OpenCode.",
                                "Always allowed in OpenCode.",
                                "OpenCode で常に許可しました。",
                            ),
                            1 => self.tr(
                                "Diizinkan sekali.",
                                "Allowed once.",
                                "1 回だけ許可しました。",
                            ),
                            _ => self.tr("Ditolak.", "Rejected.", "拒否しました。"),
                        });
                    }
                }
                OcReplyKind::Form => {
                    self.chat
                        .oc_forms
                        .retain(|c| !(c.session == outcome.session && c.form.id == outcome.id));
                }
            },
            Err(e) => {
                let still_shown = match outcome.kind {
                    OcReplyKind::Permission => self.chat.approvals.iter().any(|c| {
                        c.local && c.session == outcome.session && c.id == outcome.id
                    }),
                    OcReplyKind::Form => self.chat.oc_forms.iter().any(|c| {
                        c.session == outcome.session && c.form.id == outcome.id
                    }),
                };
                if still_shown {
                    let msg = self.tr(
                        &format!(
                            "Gagal mengirim jawaban OpenCode ({e}). Kartu tetap terbuka — coba lagi."
                        ),
                        &format!(
                            "Failed to send the OpenCode reply ({e}). The card stays open — try again."
                        ),
                        &format!(
                            "OpenCode の回答を送信できませんでした ({e})。カードは開いたままです — もう一度お試しください。"
                        ),
                    );
                    self.notify(msg);
                }
            }
        }
    }

    /// Keringkan hasil POST balasan OpenCode yang sudah tiba.
    ///
    /// Dipanggil dari `poll_engine` di `gui/mod.rs` setiap frame, di
    /// SEMUA tab — hasil balasan tidak boleh menunggu pengguna membuka
    /// tab tertentu (beda dengan `poll_provider_job` yang hanya hidup di
    /// tab Provider).
    pub fn poll_oc_replies(&mut self) {
        let outcomes: Vec<OcReplyOutcome> = self.chat.oc_reply_rx.try_iter().collect();
        for outcome in outcomes {
            self.apply_oc_reply_result(outcome);
        }
    }

    pub fn delete_session(&mut self, id: &str) {
        if let Err(e) = arka_core::session::delete(id) {
            self.notify(e);
            return;
        }
        self.purge_session_runtime(id);
        crate::ocengine::clear_mapped_session(id);
        self.refresh_sessions();
    }

    pub fn rename_session(&mut self, id: &str, title: &str) {
        let t = title.trim();
        if t.is_empty() {
            return;
        }
        if let Err(e) = arka_core::session::rename(id, t) {
            self.notify(e);
            return;
        }
        self.refresh_sessions();
    }

    /// Judul sesi yang sedang dibuka (untuk header chat).
    pub fn active_title(&self) -> Option<String> {
        let id = self.active_session.as_ref()?;
        self.sessions
            .iter()
            .find(|s| &s.id == id)
            .map(|s| s.title.clone())
    }
}

// ── Tab Provider ───────────────────────────────────────────────────────────

impl AppState {
    /// Baca ulang daftar provider + statistik pemakaian.
    ///
    /// Gagal baca **tidak** dikosongkan diam-diam: pesan disimpan di
    /// [`ProviderState::error`] supaya "belum ada provider" tidak sama dengan
    /// "database rusak".
    pub fn refresh_provider_rows(&mut self) {
        let list = match arka_core::provider::list() {
            Ok(v) => v,
            Err(e) => {
                self.provider.error = Some(e);
                return;
            }
        };
        let stats = arka_core::provider::get_all_stats().unwrap_or_default();
        self.provider.rows = list
            .iter()
            .map(|p| {
                let st = stats
                    .iter()
                    .find(|(id, _)| id == &p.id)
                    .map(|(_, s)| s.clone());
                ProvRow {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    kind: p.kind.clone(),
                    base_url: p.base_url.clone(),
                    model: p.model.clone(),
                    is_default: p.is_default,
                    has_key: !p.api_key.trim().is_empty() || p.key_unreadable,
                    key_unreadable: p.key_unreadable,
                    total_tokens: st.as_ref().map(|s| s.total_tokens).unwrap_or(0),
                    total_requests: st.as_ref().map(|s| s.total_requests).unwrap_or(0),
                }
            })
            .collect();
        self.provider.error = None;
        // Dropdown model di tab Chat memakai daftar yang sama.
        self.refresh_providers();
    }

    /// Simpan provider + model yang sedang dipilih ke sesi aktif.
    ///
    /// Tanpa ini, model yang dipilih di header hanya hidup di state UI:
    /// membuka sesi itu lagi (atau mengirim pesan setelah pindah sesi) akan
    /// kembali ke model lama, dan pengguna melihat pilihannya "hilang".
    pub fn persist_active_model(&mut self) {
        let Some(sid) = self.active_session.clone() else {
            return;
        };
        // Gerbang pusat asal engine: picker lintas-engine tidak pernah
        // ditulis ke baris sesi aktif, dari pemanggil mana pun (arm
        // dropdown sudah digerbang + diberi tahu di chat.rs; gerbang di
        // sini senyap dan hanya pertahanan kedua — pid kosong dihitung
        // non-lokal). Tanpa ini, jalur seperti model manual / isi
        // otomatis bisa menimpa pid tersimpan sesi dengan engine lain,
        // yang efeknya baru terlihat saat sesi dibuka lagi.
        if picker_cross_origin_refused(
            true,
            self.chat.session_is_local,
            self.chat.provider_id == crate::ocengine::LOCAL_PROVIDER_ID,
        ) {
            return;
        }
        let pid = self.chat.provider_id.clone();
        let model = self.chat.model.clone();
        if let Err(e) = arka_core::session::set_model(&sid, &pid, &model) {
            self.notify(e);
        }
    }

    /// Ambil daftar model provider target dari server (thread latar).
    ///
    /// Hasilnya disimpan ke provider di database, jadi dropdown model ikut
    /// terisi tanpa perlu membuka tab Provider lebih dulu.
    ///
    /// Untuk provider target `pid` — tombol ambil per-bagian di dropdown
    /// memakai ini supaya fetch selalu menyasar bagian yang tombolnya
    /// diklik, bukan provider aktif. Fetch tidak pernah mengganti
    /// provider aktif; origin pekerjaan menangkap `pid` target sejak
    /// pekerjaan dimulai.
    ///
    /// Mengembalikan `true` hanya bila pekerjaan benar-benar dimulai.
    /// Bila sudah ada pekerjaan berjalan dan `announce_running` (jalur
    /// klik tombol), pengguna diberi tahu alih-alih diam-diam berhenti;
    /// jalur senyap (auto-fetch lokal saat menu dibuka) tetap tidak
    /// memberitahu apa pun.
    pub fn refresh_chat_models_for(
        &mut self,
        pid: &str,
        ctx: &eframe::egui::Context,
        announce_running: bool,
    ) -> bool {
        let already = |s: &mut Self| {
            if announce_running {
                s.notify(s.tr(
                    "Pengambilan model sedang berjalan. Tunggu sampai selesai, lalu coba lagi.",
                    "A model fetch is already running. Wait for it to finish, then try again.",
                    "モデルの取得はすでに実行中です。完了を待ってから再試行してください。",
                ));
            }
            false
        };
        if self
            .provider
            .job
            .as_ref()
            .map(|j| j.running())
            .unwrap_or(false)
        {
            return already(self); // satu pekerjaan jaringan pada satu waktu
        }
        if pid.trim().is_empty() {
            self.notify(self.tr(
                "Pilih provider dulu.",
                "Choose a provider first.",
                "先にプロバイダーを選択してください。",
            ));
            return false;
        }
        let pid = pid.to_string();
        if pid == crate::ocengine::LOCAL_PROVIDER_ID {
            if self.oc.is_running(crate::ocengine::JobKind::Models) {
                return already(self);
            }
            return self.oc_refresh_models(ctx);
        }
        let p = match self.provider_for_fetch(&pid) {
            Ok(p) => p,
            Err(e) => {
                self.notify(e);
                return false;
            }
        };
        // Tanpa kunci, `GET /models` pasti 401 dan pesan provider hanya
        // membingungkan; sebab yang sebenarnya dikatakan di sini. Pesan
        // menyebut nama provider TARGET (bukan provider aktif).
        if p.api_key.trim().is_empty() {
            let name = p.name.clone();
            self.notify(format!(
                "{} ({name})",
                self.tr(
                    "API key provider ini belum diisi. Isi di tab Provider.",
                    "This provider has no API key yet. Fill it in the Provider tab.",
                    "このプロバイダーのAPIキーが未入力です。プロバイダータブで入力してください。",
                )
            ));
            return false;
        }
        // Origin + pid target tertangkap di pekerjaan itu sendiri; hasil
        // nanti dirutekan dari sini, bukan dari keadaan UI saat tiba.
        self.provider.job = Some(super::jobs::start(
            super::jobs::JobKind::Models,
            p,
            super::jobs::JobOrigin::Chat { pid },
            ctx.clone(),
        ));
        true
    }

    /// Provider target untuk pekerjaan fetch dari dropdown chat.
    ///
    /// Produksi membaca baris database (URL + kunci terdekripsi). Di
    /// bawah `cfg(test)` harness berjalan tanpa database yang
    /// diinisialisasi (sengaja: test lain mengassert jalur gagal-DB),
    /// jadi bila `get` gagal tetapi baris dropdown provider itu ada dan
    /// berkey, seam ini membuat provider tiruan loopback-tak-terjangkau
    /// supaya klik fetch sungguhan bisa diamati originnya di slot job
    /// tanpa jaringan keluar. Cabang ini tidak pernah terkompilasi ke
    /// binary produksi.
    fn provider_for_fetch(&self, pid: &str) -> Result<arka_core::provider::Provider, String> {
        match arka_core::provider::get(pid) {
            Ok(p) => Ok(p),
            Err(e) => {
                #[cfg(test)]
                if let Some(row) = self.chat.providers.iter().find(|r| r.id == pid && r.has_key) {
                    return Ok(arka_core::provider::Provider {
                        id: row.id.clone(),
                        name: row.name.clone(),
                        kind: "openai".to_string(),
                        base_url: "http://127.0.0.1:9/v1".to_string(),
                        api_key: "test-key".to_string(),
                        model: row.model.clone(),
                        models: row.models.clone(),
                        is_default: row.is_default,
                        created_at: 0,
                        key_unreadable: false,
                    });
                }
                #[allow(unreachable_code)]
                Err(e)
            }
        }
    }

    /// Buka form: `None` = provider baru, `Some(id)` = ubah.
    pub fn open_provider_form(&mut self, id: Option<&str>) {
        self.provider.form = Some(match id {
            None => ProviderForm::default(),
            Some(id) => match arka_core::provider::get(id) {
                Ok(p) => {
                    let mut f = ProviderForm::from_provider(&p);
                    f.available = p.models.clone();
                    f
                }
                Err(e) => {
                    self.provider.error = Some(e);
                    return;
                }
            },
        });
    }

    /// Simpan form yang terbuka. `true` = berhasil (form ditutup).
    pub fn save_provider_form(&mut self) -> bool {
        let Some(form) = self.provider.form.clone() else {
            return false;
        };
        if let Some(msg) = form.validate(self.lang) {
            if let Some(f) = self.provider.form.as_mut() {
                f.error = Some(msg);
            }
            return false;
        }
        match arka_core::provider::save(form.to_provider()) {
            Ok(_) => {
                self.provider.form = None;
                self.provider.error = None;
                self.refresh_provider_rows();
                self.notify(self.tr(
                    "Provider disimpan. API key terenkripsi (DPAPI).",
                    "Provider saved. API key encrypted (DPAPI).",
                    "プロバイダーを保存しました。APIキーは DPAPI で暗号化されます。",
                ));
                true
            }
            Err(e) => {
                if let Some(f) = self.provider.form.as_mut() {
                    f.error = Some(e);
                }
                false
            }
        }
    }

    pub fn delete_provider(&mut self, id: &str) {
        self.provider.confirm_delete = None;
        if let Err(e) = arka_core::provider::delete(id) {
            self.provider.error = Some(e);
            return;
        }
        self.refresh_provider_rows();
        self.notify(self.tr(
            "Provider dihapus.",
            "Provider deleted.",
            "プロバイダーを削除しました。",
        ));
    }

    pub fn set_default_provider(&mut self, id: &str) {
        if let Err(e) = arka_core::provider::set_default(id) {
            self.provider.error = Some(e);
            return;
        }
        self.refresh_provider_rows();
    }

    /// Jalankan tes koneksi / ambil daftar model di thread latar.
    ///
    /// Sengaja memakai **isi form** (bukan yang tersimpan) supaya pengguna bisa
    /// mengetes kunci sebelum menyimpannya.
    pub fn start_provider_job(&mut self, kind: super::jobs::JobKind, ctx: &eframe::egui::Context) {
        if self
            .provider
            .job
            .as_ref()
            .map(|j| j.running())
            .unwrap_or(false)
        {
            return; // satu pekerjaan pada satu waktu
        }
        let Some(form) = self.provider.form.clone() else {
            return;
        };
        let mut p = form.to_provider();
        // Provider baru belum punya id; jangan sampai mengirim string kosong.
        // Origin menangkap id form apa adanya ("" untuk draft baru) sebelum
        // penggantian untuk panggilan jaringan ini.
        let origin_pid = p.id.clone();
        if p.id.is_empty() {
            p.id = "draft".into();
        }
        self.provider.job = Some(super::jobs::start(
            kind,
            p,
            super::jobs::JobOrigin::ProviderForm { pid: origin_pid },
            ctx.clone(),
        ));
    }

    /// Periksa hasil pekerjaan jaringan (dipanggil sekali per frame).
    pub fn poll_provider_job(&mut self) {
        let Some(job) = self.provider.job.as_mut() else {
            return;
        };
        let kind = job.kind;
        let origin = job.origin.clone();
        let Some(result) = job.poll() else {
            return;
        };
        self.provider.job = None;
        self.finish_provider_job(origin, kind, result);
    }

    /// Terapkan hasil pekerjaan jaringan menurut origin yang tertangkap
    /// saat pekerjaan dimulai ([`super::jobs::JobOrigin`]) — tidak pernah
    /// menurut form yang sedang terbuka saat hasil tiba.
    fn finish_provider_job(
        &mut self,
        origin: super::jobs::JobOrigin,
        kind: super::jobs::JobKind,
        result: Result<super::jobs::JobDone, String>,
    ) {
        let form_pid = self.provider.form.as_ref().map(|f| f.id.clone());
        let route = super::jobs::route(&origin, kind, form_pid.as_deref());
        // Dispatch dieksposkan atas (rute, origin) sekaligus: pasangan
        // yang dicapai hanya (Chat, Chat) dan (ProviderForm, ProviderForm).
        // Pasangan mustahil ditangani eksplisit di lengan terbawah, dan
        // varian origin/rute baru akan gagal kompilasi di sini — bukan
        // jatuh diam-diam ke jalur yang salah.
        match (route, origin) {
            (super::jobs::JobRoute::Chat, super::jobs::JobOrigin::Chat { pid }) => {
                self.finish_chat_model_job(pid, result);
            }
            (
                super::jobs::JobRoute::ProviderForm,
                super::jobs::JobOrigin::ProviderForm { .. },
            ) => {
                let lang = self.lang;
                let Some(form) = self.provider.form.as_mut() else {
                    return;
                };
                match (kind, result) {
                    (_, Err(e)) => form.test_result = Some(e),
                    (super::jobs::JobKind::Test, Ok(super::jobs::JobDone::Message(m))) => {
                        form.test_result = Some(m)
                    }
                    (super::jobs::JobKind::Models, Ok(super::jobs::JobDone::Models(models))) => {
                        // Model yang sudah dipilih tidak dibuang: daftar server hanya
                        // menambah pilihan.
                        form.available = models;
                        form.test_result = Some(
                            tr(
                                lang,
                                "Daftar model diperbarui dari server.",
                                "Model list refreshed from server.",
                                "モデル一覧をサーバーから更新しました。",
                            )
                            .to_string(),
                        );
                    }
                    (_, Ok(_)) => {}
                }
            }
            // Pekerjaan asal-form yang formnya sudah ditutup/diganti:
            // hasilnya dibuang tanpa disimpan ke provider mana pun.
            // Sengaja tidak ada pemberitahuan — pengguna sudah menutup
            // form itu; yang penting hasil ini tidak pernah jatuh ke
            // jalur chat (menyimpan model provider lain / memakan state
            // chat), termasuk untuk pekerjaan Test.
            (super::jobs::JobRoute::Drop, _) => {}
            // Tidak dicapai oleh `jobs::route` saat ini (rute Chat hanya
            // untuk origin Chat, rute ProviderForm hanya untuk origin
            // form); ditangani eksplisit sebagai buang supaya perubahan
            // `route` di masa depan tidak mengantar hasil ke jalur yang
            // salah secara diam-diam.
            (super::jobs::JobRoute::Chat, super::jobs::JobOrigin::ProviderForm { .. }) => {}
            (super::jobs::JobRoute::ProviderForm, super::jobs::JobOrigin::Chat { .. }) => {}
        }
    }

    /// Terapkan hasil pengambilan model yang dimulai dari header chat.
    /// `pid` adalah provider target yang tertangkap di origin pekerjaan
    /// saat dimulai — bukan provider aktif saat ini.
    fn finish_chat_model_job(&mut self, pid: String, result: Result<super::jobs::JobDone, String>) {
        match result {
            Ok(super::jobs::JobDone::Models(models)) => {
                if let Err(e) = arka_core::provider::save_models(&pid, &models) {
                    self.notify(e);
                    return;
                }
                self.refresh_providers();
                // Provider aktif tanpa model: pakai hasil pertama supaya
                // pengguna tinggal memilihnya di dropdown chat.
                if self.chat.provider_id == pid && self.chat.model.trim().is_empty() {
                    if let Some(first) = models.first() {
                        self.chat.model = first.clone();
                        self.persist_active_model();
                    }
                }
                self.notify(format!(
                    "{} {}",
                    models.len(),
                    self.tr("model tersedia.", "models available.", "モデルが利用できます。"),
                ));
            }
            // Provider tanpa `/models` menjawab 404: itu bukan kegagalan
            // fatal, pengguna masih bisa mengetik nama model sendiri.
            Err(e) => self.notify(format!(
                "{e} — {}",
                self.tr(
                    "ketik nama model secara manual.",
                    "type the model name manually.",
                    "モデル名を手動で入力してください。",
                )
            )),
            Ok(_) => {}
        }
    }
}

// ── Engine OpenCode lokal ───────────────────────────────────────────────────

/// Turunkan asal engine sebuah sesi dari pid tersimpan mentah dan ada/
/// tidaknya peta ke sesi OpenCode (`ocengine::mapped_session`).
///
/// Lokal bila pid tersimpan adalah pseudo-provider lokal ATAU sesi ini
/// punya peta OpenCode. Peta itu penting untuk baris lama: sebelum kunci
/// picker ada, membalik picker ke provider cloud menimpa pid tersimpan
/// sesi lokal dengan pid cloud ([`AppState::persist_active_model`]), tapi
/// riwayatnya tetap di server dan petanya tetap ada — sesi seperti itu
/// tetap lokal. Sebaliknya sesi cloud murni tidak pernah punya peta
/// karena peta hanya dibuat saat pesan pertama dikirim lewat engine
/// lokal ([`crate::ocengine::get_or_create_mapped_session`]).
pub fn session_origin_is_local(stored_pid: Option<&str>, has_oc_mapping: bool) -> bool {
    stored_pid.is_some_and(|p| p.trim() == crate::ocengine::LOCAL_PROVIDER_ID) || has_oc_mapping
}

/// Kunci picker lintas engine: dengan sesi aktif, target picker yang
/// asal enginenya berbeda dari asal sesi ditolak. Tanpa sesi aktif
/// (chat baru yang belum disimpan) pilihan apa pun boleh — asal sesi
/// ditentukan dari picker itu saat pembuatan.
pub fn picker_cross_origin_refused(
    has_active_session: bool,
    session_is_local: bool,
    target_is_local: bool,
) -> bool {
    has_active_session && target_is_local != session_is_local
}

/// Provider non-lokal terbaik dari daftar baris picker, dengan rantai
/// preferensi yang sama seperti [`AppState::select_default_provider`]
/// tetapi tanpa baris pseudo-provider lokal: default berkunci → default
/// apa pun → provider berkunci mana pun → yang pertama. `None` bila
/// tidak ada baris non-lokal sama sekali.
pub fn best_non_local_provider(rows: &[ProviderRow]) -> Option<&ProviderRow> {
    let non_local = |p: &ProviderRow| p.id != crate::ocengine::LOCAL_PROVIDER_ID;
    rows.iter()
        .filter(|p| non_local(p))
        .find(|p| p.is_default && p.has_key)
        .or_else(|| rows.iter().find(|p| non_local(p) && p.is_default))
        .or_else(|| rows.iter().find(|p| non_local(p) && p.has_key))
        .or_else(|| rows.iter().find(|p| non_local(p)))
}

/// Model picker untuk sesi ber-asal lokal: model tersimpan sesi hanya
/// dipakai bila pid tersimpan mentahnya memang lokal (baris lama dengan
/// pid cloud tertimpa tidak boleh mewariskan nama model cloud ke
/// picker lokal). Selain itu entri lokal pertama (`first_local_entry`,
/// kosong bila server belum punya model — auto-select mengisi belakangan).
pub fn local_origin_picker_model(
    raw_stored_is_local: bool,
    stored_model: Option<&str>,
    first_local_entry: &str,
) -> String {
    if raw_stored_is_local {
        if let Some(m) = stored_model
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            return m.to_string();
        }
    }
    first_local_entry.to_string()
}

impl AppState {
    /// Provider yang SEDANG DIPILIH picker header adalah pseudo-provider
    /// OpenCode lokal. Ini konteks picker (label model lokal, isi otomatis
    /// model lokal), BUKAN asal engine sesi — untuk asal sesi pakai
    /// `chat.session_is_local` (lihat [`session_origin_is_local`]). Picker
    /// bisa berbeda dari asal hanya lewat jalur pewarisan lama (provider
    /// tersimpan hilang, `refresh_providers` memilih ulang); sumber pesan,
    /// dispatch kirim, dan penjaga snapshot mengikuti asal sesi.
    pub fn active_is_oc_local(&self) -> bool {
        self.chat.provider_id == crate::ocengine::LOCAL_PROVIDER_ID
    }

    /// Kosongkan pandangan OpenCode lokal: pesan server yang sedang
    /// ditampilkan dan penanda sesi yang sudah dimuat.
    ///
    /// Kartu form OpenCode SENGAJA tidak disentuh: form adalah antrean
    /// menunggu jawaban per sesi (termasuk teks yang sudah diketik
    /// pengguna), sama seperti kartu approval/pertanyaan core — reset
    /// pandangan tidak boleh membuangnya. Form dibersihkan hanya saat
    /// sesinya dihapus ([`Self::purge_session_runtime`]) atau turn-nya
    /// selesai. Catatan: restart server OpenCode dapat membuat form yang
    /// masih antre menjadi basi karena penanti servernya sudah mati;
    /// kartu seperti itu hilang saat dijawab (pengiriman gagal di latar)
    /// atau saat sesinya dihapus/diakhiri — risiko yang sama dengan
    /// kartu approval core yang juga tidak dibersihkan saat restart, dan
    /// tidak diperbaiki di sini.
    pub fn reset_oc_view(&mut self) {
        self.chat.oc_messages.clear();
        self.chat.oc_loaded_for = None;
        self.oc.load_retry_after = 0.0;
    }

    fn oc_msg_view(m: &crate::ocengine::OcMessage) -> MsgView {
        let tool_lines = m
            .tools
            .iter()
            .map(|t| format!("[{t}]"))
            .collect::<Vec<_>>()
            .join("\n");
        let content = if m.text.trim().is_empty() {
            tool_lines
        } else if tool_lines.is_empty() {
            m.text.clone()
        } else {
            format!("{}\n{tool_lines}", m.text)
        };
        MsgView {
            id: m.id.clone(),
            role: if m.kind == "user" {
                "user".to_string()
            } else {
                "assistant".to_string()
            },
            content,
            created_at: 0,
            attachments: Vec::new(),
            reply_to: None,
            quote: None,
            tokens: 0,
        }
    }

    pub fn oc_convert(messages: &[crate::ocengine::OcMessage]) -> Vec<MsgView> {
        let mut out: Vec<MsgView> = messages.iter().map(Self::oc_msg_view).collect();
        fill_quotes(&mut out);
        out
    }

    fn oc_begin(&mut self, kind: crate::ocengine::JobKind) -> bool {
        if self.oc.running.contains(&kind) {
            return false;
        }
        self.oc.running.insert(kind);
        true
    }

    /// Jalankan pekerjaan engine yang hasilnya satu pesan teks (`Finished`).
    fn oc_spawn_finished(
        &mut self,
        kind: crate::ocengine::JobKind,
        ctx: &eframe::egui::Context,
        job: impl FnOnce(crate::ocengine::JobSender) -> Result<String, String> + Send + 'static,
    ) {
        if !self.oc_begin(kind) {
            return;
        }
        let tx = self.oc.tx.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let result = job(tx.clone());
            let _ = tx.send(crate::ocengine::JobEvent::Finished(kind, result));
            ctx2.request_repaint();
        });
    }

    /// Minta status + versi terbaru sekali (atau paksa dengan `force`).
    pub fn oc_refresh(&mut self, ctx: &eframe::egui::Context, force: bool) {
        if !force && self.oc.checked {
            return;
        }
        self.oc.checked = true;
        self.oc_refresh_status(ctx);
        self.oc_refresh_latest(ctx);
    }

    pub fn oc_refresh_status(&mut self, ctx: &eframe::egui::Context) {
        if !self.oc_begin(crate::ocengine::JobKind::Status) {
            return;
        }
        let tx = self.oc.tx.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::ocengine::JobEvent::Status(crate::ocengine::status()));
            ctx2.request_repaint();
        });
    }

    pub fn oc_refresh_latest(&mut self, ctx: &eframe::egui::Context) {
        if !self.oc_begin(crate::ocengine::JobKind::Latest) {
            return;
        }
        let tx = self.oc.tx.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::ocengine::JobEvent::Latest(
                crate::ocengine::latest_status(),
            ));
            ctx2.request_repaint();
        });
    }

    pub fn oc_install(&mut self, ctx: &eframe::egui::Context) {
        self.oc_spawn_finished(crate::ocengine::JobKind::Install, ctx, |tx| {
            let ptx = tx.clone();
            let cancel = std::sync::atomic::AtomicBool::new(false);
            crate::ocengine::install(
                move |pct, label| {
                    let _ = ptx.send(crate::ocengine::JobEvent::Progress(
                        pct,
                        label.to_string(),
                    ));
                },
                &cancel,
            )
        });
    }

    pub fn oc_update(&mut self, ctx: &eframe::egui::Context) {
        self.oc_spawn_finished(crate::ocengine::JobKind::Update, ctx, |tx| {
            let ptx = tx.clone();
            let cancel = std::sync::atomic::AtomicBool::new(false);
            crate::ocengine::update(
                move |pct, label| {
                    let _ = ptx.send(crate::ocengine::JobEvent::Progress(
                        pct,
                        label.to_string(),
                    ));
                },
                &cancel,
            )
        });
    }

    pub fn oc_start_server(&mut self, ctx: &eframe::egui::Context) {
        let ws = self.session_workspace().to_string_lossy().to_string();
        self.oc_spawn_finished(crate::ocengine::JobKind::Start, ctx, move |_| {
            crate::ocengine::start_for_workspace(&ws)
        });
    }

    pub fn oc_stop_server(&mut self, ctx: &eframe::egui::Context) {
        self.oc_spawn_finished(crate::ocengine::JobKind::Stop, ctx, move |_| {
            crate::ocengine::stop()
        });
    }

    /// Ambil daftar model dari server lokal (menyalakan server dulu bila
    /// perlu). Dipakai tombol ambil bagian lokal di dropdown dan
    /// auto-fetch senyap saat menu dibuka. `true` hanya bila pekerjaan
    /// benar-benar dimulai; pemanggil senyap mengabaikan nilainya.
    pub fn oc_refresh_models(&mut self, ctx: &eframe::egui::Context) -> bool {
        if !self.oc_begin(crate::ocengine::JobKind::Models) {
            return false;
        }
        self.oc.last_models_try = ctx.input(|i| i.time);
        let ws = self.session_workspace().to_string_lossy().to_string();
        let tx = self.oc.tx.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| {
                crate::ocengine::start_for_workspace(&ws)?;
                crate::ocengine::fetch_models()
            })();
            let _ = tx.send(crate::ocengine::JobEvent::Models(result));
            ctx2.request_repaint();
        });
        true
    }

    /// Muat pesan sesi OpenCode yang terpetakan ke sesi Arka aktif, sekali
    /// per sesi yang berhasil. Dipanggil dari `poll_oc` tiap frame;
    /// berhenti sendiri setelah sesi termuat supaya UI tidak men-spawn
    /// thread tiap frame. Kegagalan muat tidak menandai sesi sebagai
    /// termuat — percobaan diulang paling cepat 5 detik sesudah
    /// kegagalan terakhir (`oc.load_retry_after`), jadi kegagalan
    /// sesaat (server sedang berpindah workspace untuk sesi lain)
    /// sembuh sendiri tanpa pengguna harus membuka ulang sesi.
    pub fn oc_ensure_local_loaded(&mut self, ctx: &eframe::egui::Context) {
        // Penjaga dari ASAL sesi, bukan picker: picker yang terwarisi
        // cloud (jalur lama) tidak boleh menghentikan pemuatan riwayat
        // sesi lokal ini.
        if !self.chat.session_is_local {
            return;
        }
        let Some(sid) = self.active_session.clone() else {
            return;
        };
        if self.chat.oc_loaded_for.as_deref() == Some(sid.as_str()) {
            return;
        }
        // Kegagalan muat terakhir masih dalam masa jeda percobaan ulang:
        // jangan spawn thread muat baru tiap frame.
        if ctx.input(|i| i.time) < self.oc.load_retry_after {
            return;
        }
        if self.oc.is_running(crate::ocengine::JobKind::Load)
            || self.oc.is_running(crate::ocengine::JobKind::Models)
        {
            return;
        }
        if self.chat.engine.is_running(&sid) {
            return;
        }
        if !self.oc_begin(crate::ocengine::JobKind::Load) {
            return;
        }
        let ws = self.session_workspace().to_string_lossy().to_string();
        let tx = self.oc.tx.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<Vec<crate::ocengine::OcMessage>, String> {
                crate::ocengine::start_for_workspace(&ws)?;
                match crate::ocengine::mapped_session(&sid) {
                    Some(oc_sid) => crate::ocengine::fetch_messages(&oc_sid),
                    None => Ok(Vec::new()),
                }
            })();
            let _ = tx.send(crate::ocengine::JobEvent::Loaded(sid, result));
            ctx2.request_repaint();
        });
    }

    /// Tes chat langsung dari kartu Setelan.
    pub fn oc_test_chat(&mut self, ctx: &eframe::egui::Context) {
        let prompt = self.oc.test_prompt.trim().to_string();
        if prompt.is_empty() || self.oc.test_busy {
            return;
        }
        if !self.oc_begin(crate::ocengine::JobKind::TestChat) {
            return;
        }
        self.oc.test_busy = true;
        self.oc.test_reply.clear();
        let ws = self.session_workspace().to_string_lossy().to_string();
        let tx = self.oc.tx.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let result = crate::ocengine::test_chat(&prompt, &ws);
            let _ = tx.send(crate::ocengine::JobEvent::TestChat(result));
            ctx2.request_repaint();
        });
    }

    /// Mulai login browser OpenCode Console (satu-satunya integrasi yang
    /// ditawarkan untuk provider lokal, sama seperti Android).
    pub fn oc_begin_login(&mut self, ctx: &eframe::egui::Context) {
        if self.oc.oauth_attempt.is_some() {
            return;
        }
        if !self.oc_begin(crate::ocengine::JobKind::OAuthBegin) {
            return;
        }
        self.oc.oauth_status = self.tr(
            "Memulai login browser…",
            "Starting browser login…",
            "ブラウザログインを開始中…",
        );
        let tx = self.oc.tx.clone();
        let ctx2 = ctx.clone();
        let ws = self.session_workspace().to_string_lossy().to_string();
        std::thread::spawn(move || {
            let _ = tx.send(crate::ocengine::JobEvent::OAuthBegin(
                crate::ocengine::begin_oauth_for_workspace(&ws),
            ));
            ctx2.request_repaint();
        });
    }

    pub fn oc_cancel_login(&mut self, ctx: &eframe::egui::Context) {
        // Cancel-vs-poll (T9 round 1, Minor-2): poll OAuth yang sedang
        // berjalan bisa mendarat sesudah attempt dicabut di sini, dan
        // jalur Complete+gagal-restart-nya memasang ulang penanda untuk
        // attempt yang sudah dibuang. Selama poll berjalan, jangan cabut
        // attempt — beri tahu user untuk mengulang cancel sesudah poll
        // mendarat (paling lama satu timeout http).
        if self.oc.oauth_attempt.is_some()
            && self.oc.is_running(crate::ocengine::JobKind::OAuthPoll)
        {
            self.notify(self.tr(
                "Tunggu poll login selesai dulu, lalu batalkan lagi.",
                "Wait for the login poll to finish first, then cancel again.",
                "ログインのポーリングが終わるのを待ってから、もう一度キャンセルしてください。",
            ));
            return;
        }
        let Some(att) = self.oc.oauth_attempt.take() else {
            return;
        };
        self.oc.oauth_code.clear();
        self.oc_spawn_finished(crate::ocengine::JobKind::OAuthCancel, ctx, move |_| {
            crate::ocengine::oauth_cancel(&att)?;
            Ok("Login dibatalkan.".to_string())
        });
    }

    pub fn oc_complete_login(&mut self, ctx: &eframe::egui::Context) {
        let Some(att) = self.oc.oauth_attempt.clone() else {
            return;
        };
        let code = self.oc.oauth_code.clone();
        if code.trim().is_empty() {
            return;
        }
        if !self.oc_begin(crate::ocengine::JobKind::OAuthComplete) {
            return;
        }
        let tx = self.oc.tx.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::ocengine::JobEvent::OAuthComplete(
                crate::ocengine::oauth_complete(&att, &code),
            ));
            ctx2.request_repaint();
        });
    }

    fn oc_poll_oauth_now(&mut self, ctx: &eframe::egui::Context) {
        let Some(att) = self.oc.oauth_attempt.clone() else {
            return;
        };
        if !self.oc_begin(crate::ocengine::JobKind::OAuthPoll) {
            return;
        }
        let ws = self.session_workspace().to_string_lossy().to_string();
        let tx = self.oc.tx.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::ocengine::JobEvent::OAuthPoll(
                crate::ocengine::oauth_poll_and_restart(&att, &ws),
            ));
            ctx2.request_repaint();
        });
    }

    /// Ambil semua kejadian engine sejak frame lalu + polling login berkala.
    /// Dipanggil sekali per frame dari `ArkaGui::poll_engine`.
    pub fn poll_oc(&mut self, ctx: &eframe::egui::Context) {
        let events: Vec<crate::ocengine::JobEvent> = self.oc.rx.try_iter().collect();
        for ev in events {
            match ev {
                crate::ocengine::JobEvent::Progress(pct, label) => {
                    self.oc.progress = Some((pct, label));
                }
                crate::ocengine::JobEvent::Finished(kind, result) => {
                    self.oc.running.remove(&kind);
                    if matches!(
                        kind,
                        crate::ocengine::JobKind::Install | crate::ocengine::JobKind::Update
                    ) {
                        self.oc.progress = None;
                    }
                    match result {
                        Ok(msg) => {
                            let text = match kind {
                                crate::ocengine::JobKind::Install => self.tr(
                                    &format!("Engine OpenCode terpasang (v{msg})."),
                                    &format!("OpenCode engine installed (v{msg})."),
                                    &format!("OpenCode エンジンをインストールしました (v{msg})。"),
                                ),
                                crate::ocengine::JobKind::Update => self.tr(
                                    &format!("Engine OpenCode diperbarui (v{msg})."),
                                    &format!("OpenCode engine updated (v{msg})."),
                                    &format!("OpenCode エンジンを更新しました (v{msg})。"),
                                ),
                                _ => msg,
                            };
                            if !text.is_empty() {
                                self.notify(text);
                            }
                            if matches!(
                                kind,
                                crate::ocengine::JobKind::Install
                                    | crate::ocengine::JobKind::Update
                                    | crate::ocengine::JobKind::Start
                            ) {
                                self.chat.oc_loaded_for = None;
                            }
                            self.refresh_providers();
                            self.oc_refresh_status(ctx);
                        }
                        Err(e) => self.notify(e),
                    }
                }
                crate::ocengine::JobEvent::Status(st) => {
                    self.oc.running.remove(&crate::ocengine::JobKind::Status);
                    self.oc.status = Some(st);
                    self.refresh_providers();
                }
                crate::ocengine::JobEvent::Latest(result) => {
                    self.oc.running.remove(&crate::ocengine::JobKind::Latest);
                    match result {
                        Ok(l) => self.oc.latest = Some(l),
                        Err(e) => self.notify(e),
                    }
                }
                crate::ocengine::JobEvent::Models(result) => {
                    self.oc.running.remove(&crate::ocengine::JobKind::Models);
                    match result {
                        Ok(models) => {
                            self.oc.models = models;
                            self.refresh_providers();
                            // Konteks picker: isi model picker hanya bila
                            // picker-nya sendiri yang lokal.
                            if self.active_is_oc_local()
                                && self.chat.model.trim().is_empty()
                            {
                                if let Some(first) = self.oc.models.first() {
                                    self.chat.model = first.entry();
                                    self.persist_active_model();
                                }
                            }
                            self.notify(format!(
                                "{} {}",
                                self.oc.models.len(),
                                self.tr(
                                    "model dari server OpenCode lokal tersedia.",
                                    "models available from the local OpenCode server.",
                                    "ローカル OpenCode サーバーのモデルが利用できます。",
                                ),
                            ));
                        }
                        Err(e) => self.notify(e),
                    }
                }
                crate::ocengine::JobEvent::Loaded(sid, result) => {
                    self.oc.running.remove(&crate::ocengine::JobKind::Load);
                    if self.active_session.as_deref() != Some(sid.as_str()) {
                        continue;
                    }
                    match result {
                        Ok(msgs) => {
                            self.chat.oc_messages = Self::oc_convert(&msgs);
                            self.chat.oc_loaded_for = Some(sid);
                            self.oc.load_retry_after = 0.0;
                            // Server baru saja dipastikan menyala oleh job
                            // load; sekarang ambil modelnya (fetch saat
                            // warm-up bisa gagal/kosong bila dilakukan
                            // terlalu dini, jadi dipisah dan dicoba di sini).
                            if self.oc.models.is_empty()
                                && !self.oc.is_running(crate::ocengine::JobKind::Models)
                            {
                                self.oc_refresh_models(ctx);
                            }
                        }
                        Err(e) => {
                            // JANGAN tandai sudah dimuat: kegagalan
                            // sesaat (mis. server belum selesai berpindah
                            // workspace untuk turn sesi lain) harus bisa
                            // dicoba lagi. Jeda 5 detik di
                            // `oc_ensure_local_loaded` yang mencegah
                            // spawn thread tiap frame, bukan lencana
                            // "sudah dimuat" ini.
                            self.oc.load_retry_after =
                                ctx.input(|i| i.time) + LOAD_RETRY_SECS;
                            self.notify(e);
                        }
                    }
                }
                crate::ocengine::JobEvent::TestChat(result) => {
                    self.oc.running.remove(&crate::ocengine::JobKind::TestChat);
                    self.oc.test_busy = false;
                    match result {
                        Ok(reply) => self.oc.test_reply = reply,
                        Err(e) => self.oc.test_reply = e,
                    }
                }
                crate::ocengine::JobEvent::OAuthBegin(result) => {
                    self.oc.running.remove(&crate::ocengine::JobKind::OAuthBegin);
                    match result {
                        Ok(att) => {
                            if !att.url.trim().is_empty() {
                                let _ = crate::platform::open_url(&att.url);
                            }
                            self.oc.oauth_status = if att.instructions.trim().is_empty() {
                                self.tr(
                                    "Selesaikan login di browser yang terbuka…",
                                    "Finish the login in the browser that opened…",
                                    "開いたブラウザーでログインを完了してください…",
                                )
                            } else {
                                att.instructions.clone()
                            };
                            self.oc.last_oauth_poll = ctx.input(|i| i.time);
                            self.oc.oauth_attempt = Some(att);
                            self.oc.oauth_code.clear();
                        }
                        Err(e) => {
                            self.oc.oauth_status = e.clone();
                            self.notify(e);
                        }
                    }
                }
                crate::ocengine::JobEvent::OAuthPoll(result) => {
                    self.oc.running.remove(&crate::ocengine::JobKind::OAuthPoll);
                    match result {
                        Ok(crate::ocengine::OAuthPoll::Pending(msg)) => {
                            self.oc.oauth_status = if msg.trim().is_empty() {
                                self.tr(
                                    "Menunggu login di browser…",
                                    "Waiting for browser login…",
                                    "ブラウザログインを待っています…",
                                )
                            } else {
                                msg
                            };
                        }
                        Ok(crate::ocengine::OAuthPoll::Complete) => {
                            self.oc.oauth_attempt = None;
                            self.oc.oauth_code.clear();
                            self.oc.oauth_status = self.tr(
                                "Login OpenCode selesai.",
                                "OpenCode login complete.",
                                "OpenCode ログインが完了しました。",
                            );
                            self.notify(self.oc.oauth_status.clone());
                            self.chat.oc_loaded_for = None;
                            self.oc_refresh_status(ctx);
                            self.oc_refresh_models(ctx);
                        }
                        Ok(crate::ocengine::OAuthPoll::Failed(msg)) => {
                            self.oc.oauth_attempt = None;
                            self.oc.oauth_code.clear();
                            self.oc.oauth_status = msg.clone();
                            self.notify(msg);
                        }
                        Err(e) => {
                            self.oc.oauth_status = e;
                        }
                    }
                }
                crate::ocengine::JobEvent::OAuthComplete(result) => {
                    self.oc
                        .running
                        .remove(&crate::ocengine::JobKind::OAuthComplete);
                    match result {
                        Ok(()) => {
                            self.oc.oauth_status = self.tr(
                                "Kode diterima, menunggu login…",
                                "Code accepted, waiting for login…",
                                "コードを受け付けました。ログインを待っています…",
                            );
                            self.oc.last_oauth_poll = 0.0;
                        }
                        Err(e) => {
                            self.oc.oauth_status = e.clone();
                            self.notify(e);
                        }
                    }
                }
            }
        }

        // Dropdown model sedang dibuka dan daftar model lokal masih
        // kosong: ambil dari server lokal sekarang juga. Tanpa ini,
        // bagian "OpenCode (lokal)" terlihat kosong sampai pengguna
        // sempat mengaktifkan provider lokalnya — dan tombol
        // "Ambil dari server" malah mengambil dari provider biasa
        // yang aktif (kosong kuncinya). Dibatasi throttle supaya
        // kegagalan fetch tidak men-spawn thread tiap frame.
        if self.chat.model_menu_open
            && self.oc.models.is_empty()
            && crate::ocengine::is_installed()
            && !self.oc.is_running(crate::ocengine::JobKind::Models)
            && !self.oc.is_running(crate::ocengine::JobKind::Load)
        {
            let now = ctx.input(|i| i.time);
            if now - self.oc.last_models_try >= 8.0 {
                self.oc_refresh_models(ctx);
            }
        }

        // Muat pesan sesi lokal yang sedang dibuka (sekali per sesi).
        self.oc_ensure_local_loaded(ctx);

        // Polling login browser tiap ~2,5 detik selama attempt berjalan
        // (mode `code` diselesaikan manual lewat kotak kode).
        let due = {
            let now = ctx.input(|i| i.time);
            match &self.oc.oauth_attempt {
                Some(att) if att.mode != "code" => {
                    !self.oc.is_running(crate::ocengine::JobKind::OAuthPoll)
                        && !self.oc.is_running(crate::ocengine::JobKind::OAuthBegin)
                        && now - self.oc.last_oauth_poll >= 2.5
                }
                _ => false,
            }
        };
        if due {
            self.oc.last_oauth_poll = ctx.input(|i| i.time);
            self.oc_poll_oauth_now(ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durasi_diformat_ringkas() {
        assert_eq!(fmt_duration(0.42), "0,4s");
        assert_eq!(fmt_duration(12.0), "12s");
        assert_eq!(fmt_duration(99.0), "1m 39s");
        assert_eq!(fmt_duration(60.0), "1m 0s");
        assert_eq!(fmt_duration(-3.0), "0,0s");
    }

    /// Berkas uji unik per pemanggilan (pola `preview::tests::tmp`):
    /// pid + nanos supaya test paralel tidak berebut path yang sama.
    fn berkas_uji(konten: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "arka-state-readprefix-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("isi.txt");
        std::fs::write(&path, konten).unwrap();
        path
    }

    #[test]
    fn read_text_prefix_ascii_dipotong_tepat_pada_batas() {
        let path = berkas_uji(b"a".repeat(5_000).as_slice());
        let got = read_text_prefix(&path, 100).expect("ascii harus terbaca");
        assert_eq!(got.chars().count(), 100);
        assert!(got.bytes().all(|b| b == b'a'));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn read_text_prefix_multibyte_tepat_dan_benar_isinya() {
        // 'é' = 2 byte; 30.000 karakter > batas 20.000.
        let path = berkas_uji("é".repeat(30_000).as_bytes());
        let got = read_text_prefix(&path, 20_000).expect("utf-8 harus terbaca");
        assert_eq!(got.chars().count(), 20_000);
        assert_eq!(got.len(), 40_000, "20.000 × 'é' (2 byte)");
        assert!(got.chars().all(|c| c == 'é'));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn read_text_prefix_berkas_besar_hanya_prefix_yang_penting() {
        // ~4 MB di disk lebih dari cukup membuktikan hasil benar tanpa
        // mengassert waktu/alokasi: yang dikembalikan hanya prefix yang
        // diminta, benar isinya, dari awal berkas.
        let path = berkas_uji(b"ab".repeat(2_000_000).as_slice());
        let got = read_text_prefix(&path, 20_000).expect("ascii harus terbaca");
        assert_eq!(got.chars().count(), 20_000);
        assert!(got.starts_with("ababab"));
        assert!(got.ends_with("ab"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn read_text_prefix_utf8_invalid_dan_berkas_hilang_gagal() {
        let path = berkas_uji(&[0xFF, 0xFE, b'a', 0x80]);
        assert_eq!(
            read_text_prefix(&path, 100),
            None,
            "byte tidak valid harus dilewati seperti read_to_string lama"
        );
        let _ = std::fs::remove_file(&path);
        assert_eq!(read_text_prefix(&path, 100), None, "berkas hilang -> None");
    }

    /// Round 1 I-2(a): budget memotong karakter multibyte dengan byte
    /// sesudahnya masih ada -> prefix valid sampai batas karakter,
    /// dipotong tepat `limit` karakter. Limit 3 -> budget 16 byte;
    /// konten 'a'×14 + 😀 (4 byte) = 18 byte, budget berhenti di byte
    /// ke-2 emoji sehingga sentinel membuktikan ada lanjutan.
    #[test]
    fn read_text_prefix_potongan_budget_di_tengah_karakter_ada_sentinel() {
        let mut konten = b"a".repeat(14);
        konten.extend_from_slice("😀".as_bytes());
        assert_eq!(konten.len(), 18);
        let path = berkas_uji(&konten);
        let got = read_text_prefix(&path, 3).expect("potongan budget harus tetap Some");
        assert_eq!(got, "aaa");
        assert_eq!(got.chars().count(), 3);
        let _ = std::fs::remove_file(&path);
    }

    /// Round 1 I-2(b): berkas berakhir di tengah karakter jauh di bawah
    /// budget (EOF asli) -> None, sama seperti `read_to_string` lama.
    #[test]
    fn read_text_prefix_eof_di_tengah_karakter_gagal() {
        let path = berkas_uji(&[b'a', 0xC3]);
        assert_eq!(
            read_text_prefix(&path, 100),
            None,
            "EOF di tengah karakter harus None, bukan prefix parsial"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// Round 1 I-2(c): panjang berkas TEPAT budget dan berakhir di tengah
    /// karakter, tanpa byte sesudahnya — kasus ambigu `error_len()==None`
    /// yang diselesaikan byte sentinel: tidak ada lanjutan -> None.
    /// Limit 3 -> budget 16: 'a'×15 + satu byte awal karakter 2-byte.
    #[test]
    fn read_text_prefix_pas_budget_berakhir_di_tengah_karakter_gagal() {
        let mut konten = b"a".repeat(15);
        konten.push(0xC3);
        assert_eq!(konten.len(), 16);
        let path = berkas_uji(&konten);
        assert_eq!(
            read_text_prefix(&path, 3),
            None,
            "pas tepat budget + EOF tengah karakter harus None"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn langkah_berjalan_lalu_selesai_dengan_output() {
        let mut c = ChatState::default();
        c.push_step("s", "run_command ls", 10.0);
        assert!(c.steps_of("s")[0].running);
        c.append_step_output("s", "a.txt\n");
        c.finish_step("s", "run_command ls", "a.txt", 10.5);
        let step = &c.steps_of("s")[0];
        assert!(!step.running);
        assert_eq!(step.output, "a.txt");
        assert_eq!(step.duration(99.0), 0.5);
    }

    #[test]
    fn langkah_tanpa_awal_tetap_tampil_selesai() {
        let mut c = ChatState::default();
        c.finish_step("s", "sub:x", "hasil", 5.0);
        assert_eq!(c.steps_of("s").len(), 1);
        assert!(!c.steps_of("s")[0].running);
    }

    #[test]
    fn langkah_dibatasi_per_sesi() {
        let mut c = ChatState::default();
        for i in 0..(MAX_STEPS + 10) {
            c.push_step("s", &format!("t{i}"), i as f64);
        }
        assert_eq!(c.steps_of("s").len(), MAX_STEPS);
    }

    #[test]
    fn selesai_semua_menutup_langkah_berjalan() {
        let mut c = ChatState::default();
        c.push_step("s", "a", 1.0);
        c.push_step("s", "b", 2.0);
        c.finish_all_steps("s", 4.0);
        assert!(c.steps_of("s").iter().all(|s| !s.running));
        assert_eq!(c.steps_of("s")[1].duration(9.0), 2.0);
    }

    fn state_untuk_provider() -> AppState {
        let base = std::env::temp_dir().join("arka-state-test");
        AppState::new(
            arka_core::paths::AppPaths::windows(base.join("home"), base.join("data")),
            Persisted::default(),
        )
    }

    fn baris_provider(id: &str, is_default: bool, has_key: bool) -> ProviderRow {
        ProviderRow {
            id: id.to_string(),
            name: id.to_string(),
            model: format!("model-{id}"),
            models: Vec::new(),
            has_key,
            is_default,
        }
    }

    #[test]
    fn pilih_default_tidak_mewariskan_provider_sesi_sebelumnya() {
        let mut s = state_untuk_provider();
        // Provider sesi sebelumnya: masih ada di daftar dan punya kunci,
        // tetapi bukan provider default. Seleksi default harus tetap
        // mengalahkannya — bukan mempertahankannya.
        s.chat.providers = vec![
            baris_provider("prev", false, true),
            baris_provider("defkey", true, true),
        ];
        s.chat.provider_id = "prev".to_string();

        s.select_default_provider();

        assert_eq!(s.chat.provider_id, "defkey");
    }

    #[test]
    fn pilih_default_tanpa_provider_mengosongkan_id() {
        let mut s = state_untuk_provider();
        s.chat.providers = Vec::new();
        s.chat.provider_id = "prev".to_string();

        s.select_default_provider();

        assert_eq!(s.chat.provider_id, "");
    }

    #[test]
    fn pilih_default_mendahulukan_default_argapun_daripada_berkunci() {
        let mut s = state_untuk_provider();
        s.chat.providers = vec![
            baris_provider("keyed", false, true),
            baris_provider("def", true, false),
        ];
        s.chat.provider_id = "keyed".to_string();

        s.select_default_provider();

        assert_eq!(s.chat.provider_id, "def");
    }

    // ── T4c: rute hasil pekerjaan jaringan ditentukan origin tertangkap ──

    fn form_provider_terbuka(id: &str) -> ProviderForm {
        ProviderForm {
            id: id.to_string(),
            available: vec!["model-lama".to_string()],
            ..Default::default()
        }
    }

    fn origin_chat(pid: &str) -> super::super::jobs::JobOrigin {
        super::super::jobs::JobOrigin::Chat {
            pid: pid.to_string(),
        }
    }

    fn origin_form(pid: &str) -> super::super::jobs::JobOrigin {
        super::super::jobs::JobOrigin::ProviderForm {
            pid: pid.to_string(),
        }
    }

    /// I-4/M10: pekerjaan asal-chat selesai saat form provider lain
    /// terbuka → tetap jalur chat (pemberitahuan khas jalur chat untuk
    /// hasil gagal), form tidak disentuh sama sekali.
    #[test]
    fn job_chat_gagal_tetap_jalur_chat_saat_form_terbuka() {
        use super::super::jobs::JobKind;
        let mut s = state_untuk_provider();
        s.provider.form = Some(form_provider_terbuka("r"));
        s.chat.provider_id = "p".to_string();
        s.chat.model = String::new();

        s.finish_provider_job(
            origin_chat("p"),
            JobKind::Models,
            Err("server menolak".to_string()),
        );

        let notice = s.notice.clone().expect("jalur chat harus memberitahu");
        assert!(notice.contains("server menolak"), "{notice}");
        assert!(
            notice.contains("ketik nama model secara manual"),
            "{notice}"
        );
        let form = s.provider.form.as_ref().expect("form tetap terbuka");
        assert_eq!(form.available, vec!["model-lama".to_string()]);
        assert_eq!(form.test_result, None);
        assert_eq!(s.chat.model, "");
    }

    /// I-4: pekerjaan Models asal-form selesai setelah form ditutup →
    /// dibuang, TIDAK disimpan lewat jalur chat. Jalur chat akan
    /// memanggil save_models (gagal tanpa DB di binary test) dan
    /// memberitahu; notice kosong membuktikan jalur itu tidak diambil.
    #[test]
    fn job_form_models_tanpa_form_tidak_jatuh_ke_jalur_chat() {
        use super::super::jobs::{JobDone, JobKind};
        let mut s = state_untuk_provider();
        s.provider.form = None;
        s.chat.provider_id = "p".to_string();
        s.chat.model = String::new();

        s.finish_provider_job(
            origin_form("r"),
            JobKind::Models,
            Ok(JobDone::Models(vec!["model-r".to_string()])),
        );

        assert_eq!(s.notice, None);
        assert_eq!(s.chat.model, "");
        assert_eq!(s.chat.provider_id, "p");
    }

    /// I-4: pekerjaan Test asal-form selesai setelah form ditutup →
    /// penanganan form saja (dibuang). Jalur chat akan memberitahu
    /// kegagalan dengan petunjuk ketik manual; tidak ada pemberitahuan
    /// dan state chat utuh membuktikan ia tidak dikonsumsi jalur chat.
    #[test]
    fn job_form_test_setelah_form_tutup_tidak_menyentuh_chat() {
        use super::super::jobs::JobKind;
        let mut s = state_untuk_provider();
        s.provider.form = None;
        s.chat.provider_id = "p".to_string();
        s.chat.model = "model-p".to_string();

        s.finish_provider_job(
            origin_form("r"),
            JobKind::Test,
            Err("jaringan gagal".to_string()),
        );

        assert_eq!(s.notice, None);
        assert_eq!(s.chat.provider_id, "p");
        assert_eq!(s.chat.model, "model-p");
    }

    /// Jalur form normal tetap bekerja: Models asal-form mengisi form
    /// yang sama (available + test_result), state chat tidak berubah.
    #[test]
    fn job_form_models_mengisi_form_yang_sama() {
        use super::super::jobs::{JobDone, JobKind};
        let mut s = state_untuk_provider();
        s.provider.form = Some(form_provider_terbuka("r"));
        s.chat.provider_id = "p".to_string();
        s.chat.model = "model-p".to_string();

        s.finish_provider_job(
            origin_form("r"),
            JobKind::Models,
            Ok(JobDone::Models(vec!["baru-1".to_string()])),
        );

        let form = s.provider.form.as_ref().expect("form tetap terbuka");
        assert_eq!(form.available, vec!["baru-1".to_string()]);
        assert!(form.test_result.is_some());
        assert_eq!(s.notice, None);
        assert_eq!(s.chat.model, "model-p");
    }

    /// Hasil untuk form yang sudah ditutup tidak boleh mendarat di form
    /// provider lain yang dibuka sesudahnya.
    #[test]
    fn job_form_models_form_provider_lain_dibuang() {
        use super::super::jobs::{JobDone, JobKind};
        let mut s = state_untuk_provider();
        s.provider.form = Some(form_provider_terbuka("p"));

        s.finish_provider_job(
            origin_form("r"),
            JobKind::Models,
            Ok(JobDone::Models(vec!["model-r".to_string()])),
        );

        let form = s.provider.form.as_ref().expect("form tetap terbuka");
        assert_eq!(form.available, vec!["model-lama".to_string()]);
        assert_eq!(form.test_result, None);
        assert_eq!(s.notice, None);
    }

    /// Jalur chat dengan hasil Models: tanpa DB (`db::init` tidak pernah
    /// dipanggil di binary test) `save_models` ke pid tertangkap gagal
    /// di lapisan DB yang belum diinisialisasi dan kegagalan itu
    /// diberitahukan — form tak disentuh, model tidak dipilihkan
    /// otomatis. Termasuk pid provider yang sudah dihapus: tetap
    /// gagal-memberitahu ke pid itu, tidak menyimpan/memilih ke
    /// provider aktif lain, tidak panic. (Di produksi DB terinisialisasi,
    /// dan `save_models` untuk id yang hilang kini Err 0-baris — itu
    /// diuji di arka-core. Jalur sukses save_models + auto-select tetap
    /// tidak bisa diasertakan tanpa DB desktop; batas ini disengaja.)
    #[test]
    fn job_chat_models_gagal_simpan_ke_pid_tertangkap() {
        use super::super::jobs::{JobDone, JobKind};
        let mut s = state_untuk_provider();
        s.provider.form = Some(form_provider_terbuka("r"));
        s.chat.provider_id = "p".to_string();
        s.chat.model = String::new();

        s.finish_provider_job(
            origin_chat("p"),
            JobKind::Models,
            Ok(JobDone::Models(vec!["m1".to_string()])),
        );

        assert!(s.notice.is_some(), "kegagalan simpan harus diberitahukan");
        let form = s.provider.form.as_ref().expect("form tetap terbuka");
        assert_eq!(form.available, vec!["model-lama".to_string()]);
        assert_eq!(
            s.chat.model, "",
            "auto-select hanya setelah simpan berhasil"
        );

        // Provider tertangkap sudah dihapus selagi pekerjaan berjalan.
        let mut s2 = state_untuk_provider();
        s2.chat.provider_id = "provider-lain".to_string();
        s2.chat.model = String::new();
        s2.finish_provider_job(
            origin_chat("pid-terhapus"),
            JobKind::Models,
            Ok(JobDone::Models(vec!["m1".to_string()])),
        );
        assert!(s2.notice.is_some());
        assert_eq!(s2.chat.model, "");
        assert_eq!(s2.chat.provider_id, "provider-lain");
    }

    /// Minor-3a: mengemudikan `poll_provider_job` sungguhan — origin
    /// diklon dari NetJob di slot, hasil diambil sekali, slot pekerjaan
    /// dikosongkan, lalu dispatch menurut origin itu. Pekerjaan asal-chat
    /// dengan form provider lain terbuka berakhir di jalur chat
    /// (pemberitahuan khas jalur chat untuk hasil gagal), form utuh.
    /// NetJob palsu datang dari konstruktor cfg(test) di jobs.rs;
    /// tidak ada jaringan yang disentuh.
    #[test]
    fn poll_provider_job_asal_chat_saat_form_terbuka() {
        use super::super::jobs::{JobKind, NetJob};
        let mut s = state_untuk_provider();
        s.provider.form = Some(form_provider_terbuka("r"));
        s.chat.provider_id = "p".to_string();
        s.chat.model = String::new();
        s.provider.job = Some(NetJob::finished_for_test(
            JobKind::Models,
            origin_chat("p"),
            Err("server menolak".to_string()),
        ));
        assert!(
            s.provider.job.as_ref().map(|j| j.running()).unwrap_or(false),
            "pekerjaan palsu mulai sebagai berjalan sampai di-poll"
        );

        s.poll_provider_job();

        assert!(s.provider.job.is_none(), "slot pekerjaan harus dikosongkan");
        let notice = s.notice.clone().expect("jalur chat harus memberitahu");
        assert!(notice.contains("server menolak"), "{notice}");
        assert!(
            notice.contains("ketik nama model secara manual"),
            "{notice}"
        );
        let form = s.provider.form.as_ref().expect("form tetap terbuka");
        assert_eq!(form.available, vec!["model-lama".to_string()]);
        assert_eq!(form.test_result, None);
        assert_eq!(s.chat.model, "");

        // Poll kedua tanpa pekerjaan: no-op, tidak memberitahu ulang.
        s.notice = None;
        s.poll_provider_job();
        assert_eq!(s.notice, None);
    }

    fn kartu_form(session: &str, form_id: &str, typed: &str) -> OcFormCard {
        let mut texts = HashMap::new();
        texts.insert("field-1".to_string(), typed.to_string());
        OcFormCard {
            session: session.to_string(),
            form: crate::ocengine::OcForm {
                id: form_id.to_string(),
                oc_session: format!("oc-{session}"),
                fields: Vec::new(),
            },
            texts,
            selections: HashMap::new(),
        }
    }

    fn pesan_view(id: &str) -> MsgView {
        MsgView {
            id: id.to_string(),
            role: "user".to_string(),
            content: "isi".to_string(),
            created_at: 0,
            attachments: Vec::new(),
            reply_to: None,
            quote: None,
            tokens: 0,
        }
    }

    /// I-3: membuka sesi A tidak boleh membuang form sesi B yang sedang
    /// menunggu — termasuk teks jawaban yang sudah diketik di dalamnya.
    /// Tanpa database, `open_session` menoleransi Err baca dengan
    /// db_error + riwayat kosong; yang diuji di sini adalah antrean form.
    #[test]
    fn buka_sesi_menahan_form_sesi_lain_beserta_ketikannya() {
        let mut s = state_untuk_provider();
        s.chat.oc_forms = vec![
            kartu_form("sesi-a", "form-a", "jawaban a"),
            kartu_form("sesi-b", "form-b", "jawaban b yang sudah diketik"),
        ];
        s.chat.oc_messages = vec![pesan_view("m-oc")];
        s.chat.oc_loaded_for = Some("sesi-b".to_string());

        s.open_session("sesi-a".to_string());

        assert_eq!(s.active_session.as_deref(), Some("sesi-a"));
        // Pandangan OpenCode tetap direset untuk sesi yang dibuka...
        assert!(s.chat.oc_messages.is_empty());
        assert_eq!(s.chat.oc_loaded_for, None);
        // ...tetapi kedua form (dan ketikannya) tetap antre.
        assert_eq!(s.chat.oc_forms.len(), 2);
        assert_eq!(s.chat.oc_forms[0].session, "sesi-a");
        assert_eq!(s.chat.oc_forms[1].session, "sesi-b");
        assert_eq!(
            s.chat.oc_forms[1].texts.get("field-1").map(String::as_str),
            Some("jawaban b yang sudah diketik")
        );
    }

    /// I-3: reset pandangan OpenCode hanya menyentuh pesan server +
    /// penanda muat; form semua sesi harus utuh.
    #[test]
    fn reset_oc_view_tidak_membuang_form() {
        let mut s = state_untuk_provider();
        s.chat.oc_forms = vec![
            kartu_form("sesi-a", "form-a", "ketikan a"),
            kartu_form("sesi-b", "form-b", "ketikan b"),
        ];
        s.chat.oc_messages = vec![pesan_view("m-oc")];
        s.chat.oc_loaded_for = Some("sesi-a".to_string());

        s.reset_oc_view();

        assert!(s.chat.oc_messages.is_empty());
        assert_eq!(s.chat.oc_loaded_for, None);
        assert_eq!(s.chat.oc_forms.len(), 2);
        assert_eq!(
            s.chat.oc_forms[1].texts.get("field-1").map(String::as_str),
            Some("ketikan b")
        );
    }

    // ── T5a: asal engine sesi & kunci picker lintas engine ──

    /// Tabel asal sesi: pid tersimpan lokal selalu lokal; peta OpenCode
    /// membuat sesi lokal walau pid tersimpan cloud/hilang (baris lama
    /// yang pid-nya tertimpa picker cloud); tanpa keduanya sesi core.
    #[test]
    fn asal_sesi_dari_pid_tersimpan_dan_peta() {
        let lokal = crate::ocengine::LOCAL_PROVIDER_ID;
        assert!(session_origin_is_local(Some(lokal), false));
        assert!(session_origin_is_local(Some(lokal), true));
        assert!(session_origin_is_local(Some("provider-cloud"), true));
        assert!(!session_origin_is_local(Some("provider-cloud"), false));
        assert!(!session_origin_is_local(None, false));
        assert!(session_origin_is_local(None, true));
        assert!(!session_origin_is_local(Some(""), false));
    }

    /// Tabel kunci picker: dengan sesi aktif, pindah engine ditolak;
    /// se-origin selalu boleh; tanpa sesi aktif selalu boleh.
    #[test]
    fn kunci_picker_menolak_pindah_engine_lintas_asal() {
        // Sesi aktif.
        assert!(picker_cross_origin_refused(true, true, false));
        assert!(picker_cross_origin_refused(true, false, true));
        assert!(!picker_cross_origin_refused(true, true, true));
        assert!(!picker_cross_origin_refused(true, false, false));
        // Tanpa sesi aktif (chat baru belum disimpan): picker bebas.
        assert!(!picker_cross_origin_refused(false, true, false));
        assert!(!picker_cross_origin_refused(false, false, true));
        assert!(!picker_cross_origin_refused(false, true, true));
        assert!(!picker_cross_origin_refused(false, false, false));
    }

    /// Tanpa database, `session::get` gagal sehingga pid tersimpan
    /// terbaca `None` dan id uji tidak punya peta — asal sesi core.
    /// Kasus pid tersimpan lokal/cloud tidak bisa disuplai DB-less;
    /// itu dicakup tabel murni [`session_origin_is_local`] di atas.
    #[test]
    fn buka_sesi_tanpa_database_asalnya_core() {
        let mut s = state_untuk_provider();
        // Sisa asal sesi lokal sebelumnya tidak boleh terbawa.
        s.chat.session_is_local = true;

        s.open_session("sesi-t5a-tanpa-db".to_string());

        assert_eq!(s.active_session.as_deref(), Some("sesi-t5a-tanpa-db"));
        assert!(!s.chat.session_is_local);
    }

    /// Purge sesi aktif mengosongkan asal: tanpa sesi aktif, picker
    /// bebas lagi untuk sesi berikutnya.
    #[test]
    fn purge_sesi_aktif_mengosongkan_asal_sesi() {
        let mut s = state_untuk_provider();
        s.active_session = Some("hapus-t5a".to_string());
        s.chat.session_is_local = true;

        s.purge_session_runtime("hapus-t5a");

        assert!(s.active_session.is_none());
        assert!(!s.chat.session_is_local);
    }

    // ── Fix round 1 T5a: modal engine choice, sinkron picker, gerbang persist ──

    fn model_lokal_uji() -> crate::ocengine::OcModel {
        crate::ocengine::OcModel {
            id: "model-lokal".to_string(),
            provider_id: "prov-lokal".to_string(),
            name: "Model Lokal".to_string(),
        }
    }

    /// Rantai preferensi provider non-lokal: default berkunci → default
    /// → berkunci → pertama; baris lokal selalu dikecualikan.
    #[test]
    fn provider_nonlokal_terbaik_mengikuti_rantai_preferensi() {
        let lokal = crate::ocengine::LOCAL_PROVIDER_ID;
        let baris = |id: &str, def: bool, key: bool| baris_provider(id, def, key);

        let rows = vec![
            baris(lokal, true, true),
            baris("keyed", false, true),
            baris("def", true, false),
            baris("defkey", true, true),
        ];
        assert_eq!(best_non_local_provider(&rows).map(|p| p.id.as_str()), Some("defkey"));

        let rows = vec![baris(lokal, true, true), baris("keyed", false, true), baris("def", true, false)];
        assert_eq!(best_non_local_provider(&rows).map(|p| p.id.as_str()), Some("def"));

        let rows = vec![baris(lokal, false, true), baris("keyed", false, true), baris("plain", false, false)];
        assert_eq!(best_non_local_provider(&rows).map(|p| p.id.as_str()), Some("keyed"));

        let rows = vec![baris(lokal, false, true), baris("plain", false, false)];
        assert_eq!(best_non_local_provider(&rows).map(|p| p.id.as_str()), Some("plain"));

        let rows = vec![baris(lokal, true, true)];
        assert!(best_non_local_provider(&rows).is_none());
        assert!(best_non_local_provider(&[]).is_none());
    }

    /// Model picker asal lokal: model tersimpan hanya untuk pid mentah
    /// lokal; selain itu entri lokal pertama.
    #[test]
    fn model_picker_asal_lokal_dari_pid_mentah() {
        assert_eq!(local_origin_picker_model(true, Some(" prov/modelku "), "prov/pertama"), "prov/modelku");
        assert_eq!(local_origin_picker_model(true, None, "prov/pertama"), "prov/pertama");
        assert_eq!(local_origin_picker_model(true, Some("   "), "prov/pertama"), "prov/pertama");
        assert_eq!(local_origin_picker_model(false, Some("cloud/model"), "prov/pertama"), "prov/pertama");
        assert_eq!(local_origin_picker_model(false, None, ""), "");
    }

    /// Picker pembuatan modal: lokal → LOCAL + entri pertama; Arka →
    /// provider non-lokal terbaik + modelnya; tanpa non-lokal → kosong.
    #[test]
    fn picker_pembuatan_engine_lokal_dan_arka() {
        let lokal = crate::ocengine::LOCAL_PROVIDER_ID;
        let mut s = state_untuk_provider();
        s.chat.providers = vec![
            baris_provider("keyed", false, true),
            baris_provider("def", true, false),
            baris_provider(lokal, false, true),
        ];
        s.oc.models = vec![model_lokal_uji()];

        s.set_creation_engine_picker(true);
        assert_eq!(s.chat.provider_id, lokal);
        assert_eq!(s.chat.model, "prov-lokal/model-lokal");

        s.set_creation_engine_picker(false);
        assert_eq!(s.chat.provider_id, "def");
        assert_eq!(s.chat.model, "model-def");

        // Server lokal belum punya model: pid tetap lokal, model kosong.
        s.oc.models.clear();
        s.set_creation_engine_picker(true);
        assert_eq!(s.chat.provider_id, lokal);
        assert_eq!(s.chat.model, "");

        // Hanya ada baris lokal: Arka tidak punya tujuan -> kosong semua.
        s.chat.providers = vec![baris_provider(lokal, false, true)];
        s.set_creation_engine_picker(false);
        assert_eq!(s.chat.provider_id, "");
        assert_eq!(s.chat.model, "");
    }

    /// Cadangan modal dikembalikan untuk sesi yang sama — termasuk
    /// tidak tertimpa bila `request_new_session` dipanggil lagi selagi
    /// modal sudah terbuka (picker sudah dibalik di modal).
    #[test]
    fn cadangan_modal_dikembalikan_untuk_sesi_yang_sama() {
        let mut s = state_untuk_provider();
        s.active_session = Some("sesi-a".to_string());
        s.chat.providers = vec![baris_provider("p1", true, true)];
        s.chat.provider_id = "p1".to_string();
        s.chat.model = "model-p1".to_string();
        s.oc.models = vec![model_lokal_uji()];

        s.request_new_session();
        assert_eq!(s.modal, Modal::NewSessionWorkspace);
        assert!(s.new_session_picker_backup.is_some());

        s.set_creation_engine_picker(true);
        assert_eq!(s.chat.provider_id, crate::ocengine::LOCAL_PROVIDER_ID);

        // Panggilan ulang tidak boleh mencadangkan picker yang sudah dibalik.
        s.request_new_session();
        s.restore_new_session_picker();

        assert_eq!(s.chat.provider_id, "p1");
        assert_eq!(s.chat.model, "model-p1");
        assert!(s.new_session_picker_backup.is_none());
    }

    /// Sesi aktif berpindah di belakang modal: cadangan dibuang tanpa
    /// menyentuh picker sesi yang baru.
    #[test]
    fn cadangan_modal_dibuang_saat_sesi_aktif_berpindah() {
        let mut s = state_untuk_provider();
        s.active_session = Some("sesi-a".to_string());
        s.chat.providers = vec![baris_provider("p1", true, true)];
        s.chat.provider_id = "p1".to_string();
        s.chat.model = "model-p1".to_string();
        s.oc.models = vec![model_lokal_uji()];

        s.request_new_session();
        s.set_creation_engine_picker(true);
        // Pengguna berpindah sesi lewat sidebar di belakang modal;
        // sesi baru itu pickernya sendiri (di sini disimulasikan p2).
        s.active_session = Some("sesi-b".to_string());
        s.chat.provider_id = "p2".to_string();
        s.chat.model = "model-p2".to_string();

        s.restore_new_session_picker();

        assert_eq!(s.chat.provider_id, "p2");
        assert_eq!(s.chat.model, "model-p2");
        assert!(s.new_session_picker_backup.is_none());
    }

    /// Sinkron `open_session`: sesi core (DB-less: stored `None`, tanpa
    /// peta) yang picker ter-resolvenya lokal menjadi kosong, bukan lokal.
    #[test]
    fn buka_sesi_core_picker_tidak_pernah_lokal() {
        let mut s = state_untuk_provider();
        s.chat.providers = vec![baris_provider(crate::ocengine::LOCAL_PROVIDER_ID, false, true)];

        s.open_session("sesi-t5a-core".to_string());

        assert!(!s.chat.session_is_local);
        assert_eq!(s.chat.provider_id, "");
        assert_eq!(s.chat.model, "");
    }

    /// Gerbang persist pusat: lintas-engine berhenti SEBELUM DB (notice
    /// tetap kosong); se-origin tembus ke `set_model` yang di harness
    /// DB-less gagal sehingga notice muncul — kontrol pembandingnya.
    #[test]
    fn persist_lintas_engine_diblokir_tanpa_menyentuh_db() {
        let mut s = state_untuk_provider();
        s.active_session = Some("s1".to_string());

        // Core origin, picker lokal -> diblokir senyap.
        s.chat.session_is_local = false;
        s.chat.provider_id = crate::ocengine::LOCAL_PROVIDER_ID.to_string();
        s.chat.model = "prov/model".to_string();
        s.persist_active_model();
        assert!(s.notice.is_none(), "gerbang persist harus senyap: {:?}", s.notice);

        // Kontrol se-origin core: sampai ke DB dan gagal -> notice.
        s.chat.provider_id = "p1".to_string();
        s.persist_active_model();
        assert!(s.notice.is_some(), "persist se-origin harus mencoba DB");

        // Arah sebaliknya: asal lokal, picker cloud -> diblokir senyap.
        s.notice = None;
        s.chat.session_is_local = true;
        s.persist_active_model();
        assert!(s.notice.is_none(), "gerbang persist harus senyap: {:?}", s.notice);
    }

    fn kartu_approval(session: &str, id: &str) -> ApprovalCard {
        ApprovalCard {
            session: session.to_string(),
            id: id.to_string(),
            action: "Jalankan".to_string(),
            target: "ls".to_string(),
            detail: String::new(),
            allow_session: false,
            local: false,
            oc_session: String::new(),
        }
    }

    fn kartu_pertanyaan(session: &str, id: &str) -> QuestionCard {
        QuestionCard {
            session: session.to_string(),
            id: id.to_string(),
            question: "Pilih".to_string(),
            options: vec!["A".to_string()],
            files: Vec::new(),
        }
    }

    /// Isi state runtime dua sesi ("hapus" dan "tetap") untuk uji purge.
    fn state_dua_sesi() -> AppState {
        let mut s = state_untuk_provider();
        for sid in ["hapus", "tetap"] {
            s.chat.push_step(sid, "langkah", 1.0);
            s.chat.open_steps.insert(format!("{sid}#0"));
            s.chat.unread.insert(sid.to_string());
        }
        s.chat.approvals = vec![
            kartu_approval("hapus", "apv-hapus"),
            kartu_approval("hapus:sub1", "apv-sub"),
            kartu_approval("tetap", "apv-tetap"),
        ];
        s.chat.questions = vec![
            kartu_pertanyaan("hapus", "qst-hapus"),
            kartu_pertanyaan("tetap", "qst-tetap"),
        ];
        s.chat.oc_forms = vec![
            kartu_form("hapus", "form-hapus", ""),
            kartu_form("tetap", "form-tetap", "ketikan tetap"),
        ];
        s
    }

    /// I-5: purge sesi aktif membersihkan seluruh runtime sesi itu
    /// (langkah, kartu termasuk sub-agent, form, unread, label
    /// aktivitas, pandangan aktif) tanpa menyentuh sesi lain.
    #[test]
    fn purge_sesi_aktif_membersihkan_runtime_sesinya() {
        let mut s = state_dua_sesi();
        s.active_session = Some("hapus".to_string());
        s.chat.messages = vec![pesan_view("m-hapus")];
        s.chat.streaming = "mengalir".to_string();
        s.chat.activity = "sedang menjalankan ls".to_string();
        s.chat.oc_messages = vec![pesan_view("m-oc")];
        s.chat.oc_loaded_for = Some("hapus".to_string());

        s.purge_session_runtime("hapus");

        // Milik sesi yang dihapus: hilang semua.
        assert_eq!(s.active_session, None);
        assert!(s.chat.messages.is_empty());
        assert!(s.chat.streaming.is_empty());
        assert!(s.chat.activity.is_empty(), "label aktivitas sesi aktif ikut dibersihkan");
        assert!(s.chat.steps_of("hapus").is_empty());
        assert!(!s.chat.open_steps.contains("hapus#0"));
        assert!(s.chat.approvals.iter().all(|c| c.id != "apv-hapus"));
        assert!(s.chat.approvals.iter().all(|c| c.id != "apv-sub"), "kartu sub-agent ikut dibuang");
        assert!(s.chat.questions.iter().all(|c| c.id != "qst-hapus"));
        assert!(s.chat.oc_forms.iter().all(|c| c.session != "hapus"));
        assert!(!s.chat.unread.contains("hapus"));
        assert_eq!(s.chat.oc_loaded_for, None);
        assert!(s.chat.oc_messages.is_empty());
        // Sesi ditandai mati (tombstone) supaya kejadian susulan dari
        // turn yang dibatalkan dibuang handle(), bukan menghidupkan
        // lagi state di atas.
        assert!(s.chat.is_dead_session("hapus"));
        assert!(s.chat.is_dead_session("hapus:sub2"));
        assert!(!s.chat.is_dead_session("tetap"));

        // Milik sesi lain: utuh semua.
        assert_eq!(s.chat.steps_of("tetap").len(), 1);
        assert!(s.chat.open_steps.contains("tetap#0"));
        assert_eq!(s.chat.approvals.len(), 1);
        assert_eq!(s.chat.approvals[0].id, "apv-tetap");
        assert_eq!(s.chat.questions.len(), 1);
        assert_eq!(s.chat.oc_forms.len(), 1);
        assert_eq!(s.chat.oc_forms[0].session, "tetap");
        assert!(s.chat.unread.contains("tetap"));
    }

    /// I-5: purge sesi LATAR tidak boleh memadamkan label aktivitas /
    /// pandangan sesi aktif, dan tidak menyentuh pandangan OpenCode yang
    /// menunjuk sesi lain.
    #[test]
    fn purge_sesi_latar_tidak_membersihkan_sesi_aktif() {
        let mut s = state_dua_sesi();
        s.active_session = Some("tetap".to_string());
        s.chat.messages = vec![pesan_view("m-tetap")];
        s.chat.streaming = "tetap mengalir".to_string();
        s.chat.activity = "label sesi aktif".to_string();
        s.chat.oc_messages = vec![pesan_view("m-oc")];
        s.chat.oc_loaded_for = Some("tetap".to_string());

        s.purge_session_runtime("hapus");

        assert_eq!(s.active_session.as_deref(), Some("tetap"));
        assert_eq!(s.chat.messages.len(), 1);
        assert_eq!(s.chat.streaming, "tetap mengalir");
        assert_eq!(s.chat.activity, "label sesi aktif");
        assert_eq!(s.chat.oc_loaded_for.as_deref(), Some("tetap"));
        assert_eq!(s.chat.oc_messages.len(), 1);

        assert!(s.chat.steps_of("hapus").is_empty());
        assert!(!s.chat.open_steps.contains("hapus#0"));
        assert!(s.chat.approvals.iter().all(|c| c.session != "hapus" && c.root_session() != "hapus"));
        assert!(s.chat.questions.iter().all(|c| c.id != "qst-hapus"));
        assert!(s.chat.oc_forms.iter().all(|c| c.session != "hapus"));
        assert!(!s.chat.unread.contains("hapus"));
        assert!(s.chat.unread.contains("tetap"));
        assert!(s.chat.is_dead_session("hapus"));
        assert!(!s.chat.is_dead_session("tetap"));
    }

    /// Tabrakan awalan: menghapus sesi "a" tidak boleh ikut menghapus
    /// sesi "ab" (termasuk sub-agent-nya), sementara kunci milik "a"
    /// sendiri dan sub-agent-nya ("a:sub1") harus hilang semua.
    #[test]
    fn purge_tidak_tabrakan_awalan_id() {
        let mut s = state_untuk_provider();
        for sid in ["a", "a:sub1", "ab", "ab:sub1"] {
            s.chat.push_step(sid, "langkah", 1.0);
        }
        for key in ["a", "a#0", "a:sub1#0", "ab", "ab#0", "ab:sub1#0"] {
            s.chat.open_steps.insert(key.to_string());
        }
        // "ab" yang aktif: purge "a" harus menurunkan was_active=false.
        s.active_session = Some("ab".to_string());

        s.purge_session_runtime("a");

        // Milik "a" dan sub-agent-nya: hilang.
        assert!(s.chat.steps_of("a").is_empty());
        assert!(s.chat.steps_of("a:sub1").is_empty());
        assert!(!s.chat.open_steps.contains("a"));
        assert!(!s.chat.open_steps.contains("a#0"));
        assert!(!s.chat.open_steps.contains("a:sub1#0"));

        // Milik "ab" dan sub-agent-nya: utuh.
        assert_eq!(s.chat.steps_of("ab").len(), 1);
        assert_eq!(s.chat.steps_of("ab:sub1").len(), 1);
        assert!(s.chat.open_steps.contains("ab"));
        assert!(s.chat.open_steps.contains("ab#0"));
        assert!(s.chat.open_steps.contains("ab:sub1#0"));

        // Tombstone hanya untuk "a" (akar); "ab" tetap hidup.
        assert!(s.chat.is_dead_session("a"));
        assert!(s.chat.is_dead_session("a:sub9"));
        assert!(!s.chat.is_dead_session("ab"));
        assert!(!s.chat.is_dead_session("ab:sub1"));
        assert_eq!(s.active_session.as_deref(), Some("ab"));
    }

    // ── Balasan izin/form OpenCode (T7) ──────────────────────────────
    //
    // Seam jujur: thread POST HTTP sungguhan tidak dijalankan di sini.
    // Uji mengemudikan begin + apply_oc_reply_result/poll_oc_replies
    // (pembagian keputusan yang sama dengan yang dipakai window/dialog),
    // persis pola uji state/dialogs yang sudah ada.

    fn kartu_approval_lokal(session: &str, id: &str) -> ApprovalCard {
        let mut c = kartu_approval(session, id);
        c.local = true;
        c.oc_session = format!("oc-{session}");
        c
    }

    fn hasil_reply(
        session: &str,
        id: &str,
        kind: OcReplyKind,
        choice: i32,
        result: Result<(), String>,
    ) -> OcReplyOutcome {
        OcReplyOutcome {
            session: session.to_string(),
            id: id.to_string(),
            kind,
            choice,
            result,
        }
    }

    /// Ok izin: kartu baru hilang KETIKA hasil diterapkan, dan notice
    /// sukses muncul hanya pada titik itu (tidak optimistis saat klik).
    #[test]
    fn reply_izin_ok_menghapus_kartu_dan_memberi_notice_saat_berhasil() {
        let mut s = state_untuk_provider();
        s.chat.approvals = vec![kartu_approval_lokal("sesi-a", "perm-1")];
        assert!(s.oc_reply_begin("sesi-a", OcReplyKind::Permission, "perm-1"));
        // Begin saja tidak memberi notice apa pun.
        assert_eq!(s.notice, None);
        assert_eq!(s.chat.approvals.len(), 1);

        s.apply_oc_reply_result(hasil_reply(
            "sesi-a",
            "perm-1",
            OcReplyKind::Permission,
            2,
            Ok(()),
        ));

        assert!(s.chat.approvals.is_empty(), "kartu lokal harus hilang saat Ok");
        assert!(!s.oc_reply_in_flight("sesi-a", OcReplyKind::Permission, "perm-1"));
        let notice = s.notice.clone().expect("sukses izin harus memberitahu");
        assert!(notice.contains("selalu"), "{notice}");
    }

    /// Ok form: kartu hilang, in-flight bersih, tanpa notice (seperti
    /// perilaku lama di jalur form).
    #[test]
    fn reply_form_ok_menghapus_kartu_tanpa_notice() {
        let mut s = state_untuk_provider();
        s.chat.oc_forms = vec![kartu_form("sesi-a", "form-1", "ketikan")];
        assert!(s.oc_reply_begin("sesi-a", OcReplyKind::Form, "form-1"));

        s.apply_oc_reply_result(hasil_reply("sesi-a", "form-1", OcReplyKind::Form, 0, Ok(())));

        assert!(s.chat.oc_forms.is_empty());
        assert!(!s.oc_reply_in_flight("sesi-a", OcReplyKind::Form, "form-1"));
        assert_eq!(s.notice, None);
    }

    /// Drain saluran: hasil yang dikirim tx clone diterapkan
    /// poll_oc_replies — jalur yang sama dengan probe tiap frame mod.rs.
    #[test]
    fn poll_oc_replies_menerapkan_hasil_dari_saluran() {
        let mut s = state_untuk_provider();
        s.chat.oc_forms = vec![kartu_form("sesi-a", "form-1", "")];
        assert!(s.oc_reply_begin("sesi-a", OcReplyKind::Form, "form-1"));
        let tx = s.chat.oc_reply_tx.clone();
        tx.send(hasil_reply("sesi-a", "form-1", OcReplyKind::Form, 0, Ok(())))
            .unwrap();

        s.poll_oc_replies();

        assert!(s.chat.oc_forms.is_empty());
        assert!(!s.oc_reply_in_flight("sesi-a", OcReplyKind::Form, "form-1"));
    }

    /// Err izin: kartu TETAP (bisa dicoba lagi), begin kedua selama
    /// in-flight ditolak, kesalahan diberitahukan, lalu begin retry
    /// berhasil dan Ok akhirnya menghapus kartu.
    #[test]
    fn reply_izin_gagal_kartu_tetap_dan_bisa_retry() {
        let mut s = state_untuk_provider();
        s.chat.approvals = vec![kartu_approval_lokal("sesi-a", "perm-1")];
        assert!(s.oc_reply_begin("sesi-a", OcReplyKind::Permission, "perm-1"));
        assert!(!s.oc_reply_begin("sesi-a", OcReplyKind::Permission, "perm-1"), "duplikat selama in-flight ditolak");

        s.apply_oc_reply_result(hasil_reply(
            "sesi-a",
            "perm-1",
            OcReplyKind::Permission,
            1,
            Err("server sibuk 503".to_string()),
        ));

        assert_eq!(s.chat.approvals.len(), 1, "kartu izin harus tetap saat POST gagal");
        assert_eq!(s.chat.approvals[0].id, "perm-1");
        assert!(!s.oc_reply_in_flight("sesi-a", OcReplyKind::Permission, "perm-1"), "in-flight harus dibersihkan");
        let notice = s.notice.clone().expect("gagal harus memberitahu");
        assert!(notice.contains("server sibuk 503"), "{notice}");

        assert!(s.oc_reply_begin("sesi-a", OcReplyKind::Permission, "perm-1"), "retry setelah gagal harus boleh");
        s.apply_oc_reply_result(hasil_reply(
            "sesi-a",
            "perm-1",
            OcReplyKind::Permission,
            1,
            Ok(()),
        ));
        assert!(s.chat.approvals.is_empty());
    }

    /// Err form: kartu beserta ketikan yang sudah diketik utuh, notice
    /// kesalahan muncul, in-flight bersih untuk retry.
    #[test]
    fn reply_form_gagal_kartu_dan_ketikan_intact() {
        let mut s = state_untuk_provider();
        s.chat.oc_forms = vec![kartu_form("sesi-a", "form-1", "jawaban diketik")];
        assert!(s.oc_reply_begin("sesi-a", OcReplyKind::Form, "form-1"));

        s.apply_oc_reply_result(hasil_reply(
            "sesi-a",
            "form-1",
            OcReplyKind::Form,
            0,
            Err("koneksi putus".to_string()),
        ));

        assert_eq!(s.chat.oc_forms.len(), 1, "kartu form harus tetap saat POST gagal");
        assert_eq!(
            s.chat.oc_forms[0].texts.get("field-1").map(String::as_str),
            Some("jawaban diketik"),
            "ketikan tidak boleh hilang saat gagal"
        );
        assert!(!s.oc_reply_in_flight("sesi-a", OcReplyKind::Form, "form-1"));
        assert!(
            s.notice.as_deref().is_some_and(|n| n.contains("koneksi putus")),
            "gagal harus terlihat: {:?}",
            s.notice
        );
        assert!(s.oc_reply_begin("sesi-a", OcReplyKind::Form, "form-1"), "retry form harus boleh");
    }

    /// Hasil untuk sesi tombstone: hanya in-flight dibersihkan — tanpa
    /// notice, tanpa menyentuh/menghidupkan kartu. (Di produksi kartu
    /// sesi mati sudah dibuang purge; di sini tombstone dipasang
    /// langsung agar cabang apply-nya terisolasi.)
    #[test]
    fn hasil_reply_sesi_mati_tanpa_notice_atau_efek_kartu() {
        let mut s = state_untuk_provider();
        s.chat.oc_forms = vec![kartu_form("hapus", "form-1", "x")];
        assert!(s.oc_reply_begin("hapus", OcReplyKind::Form, "form-1"));
        s.chat.dead_sessions.insert("hapus".to_string());

        s.apply_oc_reply_result(hasil_reply(
            "hapus",
            "form-1",
            OcReplyKind::Form,
            0,
            Err("terlambat".to_string()),
        ));

        assert!(!s.oc_reply_in_flight("hapus", OcReplyKind::Form, "form-1"));
        assert_eq!(s.notice, None, "sesi mati tidak boleh memberi notice");
        assert_eq!(s.chat.oc_forms.len(), 1, "apply tidak menyentuh kartu sesi mati");
    }

    /// Urutan produksi tombstone: begin → purge (kartu + in-flight
    /// sesi itu dibuang) → hasil susulan tiba → tidak ada notice dan
    /// tidak ada kartu yang hidup lagi.
    #[test]
    fn hasil_reply_setelah_purge_tidak_menghidupkan_kartu() {
        let mut s = state_untuk_provider();
        s.chat.oc_forms = vec![kartu_form("hapus", "form-1", "x")];
        assert!(s.oc_reply_begin("hapus", OcReplyKind::Form, "form-1"));

        s.purge_session_runtime("hapus");
        s.apply_oc_reply_result(hasil_reply(
            "hapus",
            "form-1",
            OcReplyKind::Form,
            0,
            Ok(()),
        ));

        assert!(s.chat.oc_forms.is_empty());
        assert!(!s.oc_reply_in_flight("hapus", OcReplyKind::Form, "form-1"));
        assert_eq!(s.notice, None);
    }

    /// Purge hanya membersihkan entri in-flight sesi yang dihapus;
    /// sesi lain yang balasan-nya juga sedang terbang tetap terdaftar.
    #[test]
    fn purge_membersihkan_inflight_reply_sesinya_saja() {
        let mut s = state_untuk_provider();
        assert!(s.oc_reply_begin("hapus", OcReplyKind::Form, "form-1"));
        assert!(s.oc_reply_begin("tetap", OcReplyKind::Form, "form-2"));
        assert!(s.oc_reply_begin("tetap", OcReplyKind::Permission, "perm-9"));

        s.purge_session_runtime("hapus");

        assert!(!s.oc_reply_in_flight("hapus", OcReplyKind::Form, "form-1"));
        assert!(s.oc_reply_in_flight("tetap", OcReplyKind::Form, "form-2"));
        assert!(s.oc_reply_in_flight("tetap", OcReplyKind::Permission, "perm-9"));
    }

    // ── Fix round 1 (M-3): cabang still-shown & pencocokan kartu ─────

    /// (a) Izin Ok pada sesi HIDUP yang kartunya sudah dibuang retain
    /// `Finished` selagi POST terbang: in-flight tetap dibersihkan,
    /// tetapi tidak ada notice sukses — kartu sudah tiada.
    #[test]
    fn reply_izin_ok_setelah_finished_purge_tanpa_notice() {
        let mut s = state_untuk_provider();
        s.chat.approvals = vec![kartu_approval_lokal("sesi-a", "perm-1")];
        assert!(s.oc_reply_begin(
            "sesi-a",
            OcReplyKind::Permission,
            "perm-1"
        ));
        // Simulasi retain Finished di mod.rs untuk sesi ini.
        s.chat
            .approvals
            .retain(|c| !(c.local && c.session == "sesi-a"));

        s.apply_oc_reply_result(hasil_reply(
            "sesi-a",
            "perm-1",
            OcReplyKind::Permission,
            1,
            Ok(()),
        ));

        assert!(!s.oc_reply_in_flight(
            "sesi-a",
            OcReplyKind::Permission,
            "perm-1"
        ));
        assert_eq!(s.notice, None);
        assert!(s.chat.approvals.is_empty());
    }

    /// (b) Izin Err setelah Finished-purge (sesi hidup): senyap —
    /// in-flight dibersihkan, tanpa notice kesalahan untuk kartu yang
    /// sudah tiada.
    #[test]
    fn reply_izin_gagal_setelah_finished_purge_tanpa_notice() {
        let mut s = state_untuk_provider();
        s.chat.approvals = vec![kartu_approval_lokal("sesi-a", "perm-1")];
        assert!(s.oc_reply_begin(
            "sesi-a",
            OcReplyKind::Permission,
            "perm-1"
        ));
        s.chat
            .approvals
            .retain(|c| !(c.local && c.session == "sesi-a"));

        s.apply_oc_reply_result(hasil_reply(
            "sesi-a",
            "perm-1",
            OcReplyKind::Permission,
            1,
            Err("terlambat".to_string()),
        ));

        assert!(!s.oc_reply_in_flight(
            "sesi-a",
            OcReplyKind::Permission,
            "perm-1"
        ));
        assert_eq!(s.notice, None);
        assert!(s.chat.approvals.is_empty());
    }

    /// (c) Izin Ok hanya menghapus kartu LOKAL: kartu core
    /// (`local=false`) dengan (session,id) yang sama tetap ada, dan
    /// notice sukses tetap muncul karena memang ada penghapusan.
    #[test]
    fn reply_izin_ok_tidak_menghapus_kartu_core_seid() {
        let mut s = state_untuk_provider();
        s.chat.approvals = vec![
            kartu_approval("sesi-a", "sama"),
            kartu_approval_lokal("sesi-a", "sama"),
        ];
        assert!(s.oc_reply_begin(
            "sesi-a",
            OcReplyKind::Permission,
            "sama"
        ));

        s.apply_oc_reply_result(hasil_reply(
            "sesi-a",
            "sama",
            OcReplyKind::Permission,
            1,
            Ok(()),
        ));

        assert_eq!(s.chat.approvals.len(), 1);
        assert!(!s.chat.approvals[0].local, "kartu core se-id harus tetap");
        assert_eq!(s.chat.approvals[0].id, "sama");
        assert!(!s.oc_reply_in_flight(
            "sesi-a",
            OcReplyKind::Permission,
            "sama"
        ));
        let notice = s.notice.clone().expect("penghapusan terjadi, notice sukses harus muncul");
        assert!(notice.contains("sekali"), "{notice}");
    }

    /// (d) Form Ok dari sesi A tidak menghapus form sesi B yang
    /// ber-id sama — beserta ketikannya.
    #[test]
    fn reply_form_ok_sesi_a_tidak_menghapus_form_sesi_b_seid() {
        let mut s = state_untuk_provider();
        s.chat.oc_forms = vec![
            kartu_form("sesi-a", "form-sama", "ketikan a"),
            kartu_form("sesi-b", "form-sama", "ketikan b tetap"),
        ];
        assert!(s.oc_reply_begin(
            "sesi-a",
            OcReplyKind::Form,
            "form-sama"
        ));

        s.apply_oc_reply_result(hasil_reply(
            "sesi-a",
            "form-sama",
            OcReplyKind::Form,
            0,
            Ok(()),
        ));

        assert_eq!(s.chat.oc_forms.len(), 1);
        assert_eq!(s.chat.oc_forms[0].session, "sesi-b");
        assert_eq!(
            s.chat.oc_forms[0].texts.get("field-1").map(String::as_str),
            Some("ketikan b tetap")
        );
        assert!(!s.oc_reply_in_flight(
            "sesi-a",
            OcReplyKind::Form,
            "form-sama"
        ));
    }
}

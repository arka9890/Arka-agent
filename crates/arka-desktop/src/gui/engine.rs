//! Menjalankan satu sesi chat di **thread latar**, lalu meneruskan kejadiannya
//! ke UI lewat channel.
//!
//! Padanan `ChatEngine.kt` di Android. Bedanya: di sini tidak ada
//! `viewModelScope`, jadi pemiliknya adalah thread OS biasa. UI tidak pernah
//! memblok menunggu jaringan — ia hanya memanggil [`Engine::drain`] sekali per
//! frame.
//!
//! Kenapa `mpsc` dan bukan `Arc<Mutex<...>>`: `agent::chat` memanggil
//! `Events::delta` dari dalam loop streaming yang bisa ratusan kali per detik.
//! Channel membuat penulis tidak pernah menunggu UI, dan `try_iter` di UI
//! mengambil semuanya sekaligus — satu repaint per frame, bukan per token.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use arka_core::agent::{self, ChatRequest};
use arka_core::events::Events;
use eframe::egui::Context;
use serde_json::Value;

/// Satu kejadian dari thread agent ke UI.
#[derive(Clone, Debug)]
pub enum Msg {
    Delta {
        session: String,
        text: String,
    },
    Done {
        session: String,
        text: String,
    },
    Error {
        session: String,
        message: String,
    },
    Tool {
        session: String,
        label: String,
        display: String,
    },
    /// Tool mulai berjalan. Android memakai ini untuk panel aktivitas;
    /// desktop memakainya untuk baris "sedang berjalan" di log terminal.
    ToolStart {
        session: String,
        label: String,
    },
    /// Progres agent (termasuk "Sub agent: …").
    Progress {
        session: String,
        percent: i32,
        label: String,
    },
    /// Output langsung dari perintah/sub agent.
    Output {
        session: String,
        text: String,
    },
    Approval {
        /// Sesi asal permintaan (tool memblok thread sesi ini).
        session: String,
        id: String,
        action: String,
        target: String,
        detail: String,
        /// Tampilkan tombol "Izinkan untuk sesi ini".
        allow_session: bool,
        /// Dari engine OpenCode lokal: jawab lewat HTTP server, bukan core.
        local: bool,
        /// Id sesi di server OpenCode (untuk kartu lokal).
        oc_session: String,
    },
    /// Snapshot pesan sesi OpenCode lokal (hasil polling server).
    OcMessages {
        session: String,
        messages: Vec<crate::ocengine::OcMessage>,
    },
    /// Form pertanyaan OpenCode yang menunggu jawaban.
    OcForm {
        session: String,
        form: crate::ocengine::OcForm,
    },
    Question {
        /// Sesi asal pertanyaan (`ask_user` memblok thread sesi ini saja).
        session: String,
        id: String,
        question: String,
        options: Vec<String>,
        files: Vec<Value>,
    },
    /// Sesi selesai (sukses, gagal, atau dibatalkan). Selalu dikirim terakhir.
    Finished {
        session: String,
    },
}

/// Jembatan `Events` → channel. Satu-satunya bagian yang menyentuh `Msg`.
pub(crate) struct ChanEvents {
    session: String,
    tx: Sender<Msg>,
    ctx: Context,
}

impl ChanEvents {
    pub(crate) fn new(session: String, tx: Sender<Msg>, ctx: Context) -> Self {
        Self { session, tx, ctx }
    }

    fn send(&self, m: Msg) -> bool {
        // Penerima bisa sudah hilang (jendela ditutup) — bukan error untuk
        // kejadian biasa, tapi untuk kartu yang ditunggu jawabannya nilai
        // balik ini penting: pemanggilnya harus langsung Deny/None.
        let ok = self.tx.send(m).is_ok();
        // Bangunkan egui: tanpa ini jawaban hanya muncul saat mouse bergerak.
        self.ctx.request_repaint();
        ok
    }
}

impl Events for ChanEvents {
    fn delta(&self, text: &str) {
        self.send(Msg::Delta {
            session: self.session.clone(),
            text: text.to_string(),
        });
    }
    fn done(&self, text: &str) {
        self.send(Msg::Done {
            session: self.session.clone(),
            text: text.to_string(),
        });
    }
    fn error(&self, message: &str) {
        self.send(Msg::Error {
            session: self.session.clone(),
            message: message.to_string(),
        });
    }
    fn tool_start(&self, label: &str) {
        self.send(Msg::ToolStart {
            session: self.session.clone(),
            label: label.to_string(),
        });
    }
    fn tool(&self, label: &str, display: &str) {
        self.send(Msg::Tool {
            session: self.session.clone(),
            label: label.to_string(),
            display: display.to_string(),
        });
    }
    fn approval(&self, id: &str, action: &str, target: &str, detail: &str) -> bool {
        self.approval_scoped(id, action, target, detail, false)
    }
    fn approval_scoped(
        &self,
        id: &str,
        action: &str,
        target: &str,
        detail: &str,
        allow_session: bool,
    ) -> bool {
        self.send(Msg::Approval {
            session: self.session.clone(),
            id: id.to_string(),
            action: action.to_string(),
            target: target.to_string(),
            detail: detail.to_string(),
            allow_session,
            local: false,
            oc_session: String::new(),
        })
    }
    fn question(&self, id: &str, question: &str, options: &[String], files: &[Value]) -> bool {
        self.send(Msg::Question {
            session: self.session.clone(),
            id: id.to_string(),
            question: question.to_string(),
            options: options.to_vec(),
            files: files.to_vec(),
        })
    }
    fn progress(&self, percent: i32, label: &str) {
        self.send(Msg::Progress {
            session: self.session.clone(),
            percent,
            label: label.to_string(),
        });
    }
    fn output(&self, text: &str) {
        self.send(Msg::Output {
            session: self.session.clone(),
            text: text.to_string(),
        });
    }
}

/// Kunci mutex dengan pemulihan poison: state bookkeeping yang terkontaminasi
/// panic di thread lain tetap bisa dibersihkan/dipakai, bukan diam-diam
/// dilewati (`if let Ok`) yang membuat sesi nyangkut di "running".
fn lock_recover<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Slot flag batal OpenCode milik satu putaran: peta bersama + flag milik
/// putaran ini, supaya cleanup putaran lama tidak menghapus flag putaran
/// berikutnya untuk sesi yang sama.
struct OcCancelSlot {
    map: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    flag: Arc<AtomicBool>,
}

/// Penjaga cleanup terminal tepat satu kali untuk satu putaran chat.
///
/// Ditaruh di awal badan thread dan dibiarkan jatuh di akhir scope thread:
/// jalur normal menjatuhkannya saat closure selesai, jalur panic
/// menjatuhkannya saat unwind melewati scope yang sama. Jadi `Finished`
/// (satu-satunya pemicu `keepawake::end()` di `gui/mod.rs`), pencabutan dari
/// `running`, dan pencabutan flag OpenCode lokal selalu terjadi persis
/// sekali per `keepawake::begin()` — termasuk saat badan thread panic.
/// `Finished` hanya dikirim bila `begin()` sudah dipanggil (`began`): drop
/// sebelum itu (kegagalan di jalur start sebelum begin) tetap mencabut entri
/// state, tetapi tidak mengirim `Finished` yatim yang di `mod.rs` akan
/// memanggil `keepawake::end()` milik hitungan putaran lain.
///
/// Urutan di dalam cleanup (M-9a): `Finished` dikirim *saat memegang* kunci
/// `running` (dan `oc_cancels`), baru entri dicabut, kunci dilepas terakhir.
/// Pengamat tidak bisa melihat keadaan setengah jalan: `is_running`/start
/// berikutnya memblok sebentar di kunci itu, lalu melihat sesi sudah bebas
/// *dengan* `Finished` sudah terantre. Invariant urutannya adalah urutan
/// enqueue channel, bukan waktu drain UI: karena `Finished` putaran N
/// terantre saat kunci `running` masih dipegang, pendaftaran putaran N+1
/// (yang membutuhkan kunci itu) — dan karenanya setiap pesan N+1 — terantre
/// *setelah* `Finished`-N. Channel mpsc mempertahankan urutan FIFO itu saat
/// drain kapan pun UI melakukannya, termasuk bila send N+1 terjadi di
/// tengah frame sebelum poll berikutnya; jadi handler `Finished` di
/// `mod.rs` memproses cleanup N sebelum pesan mana pun dari N+1 dalam
/// urutan channel, dan tidak menimpa state yang terbentuk dari pesan-pesan
/// N+1 itu. Melepas `running` sebelum mengirim `Finished` justru membuka
/// jendela di mana N+1 bisa mulai dan pesannya terantre *sebelum*
/// `Finished`-N yang tertunda.
struct TurnGuard {
    session: String,
    tx: Sender<Msg>,
    ctx: Context,
    running: Arc<Mutex<HashSet<String>>>,
    oc_cancels: Option<OcCancelSlot>,
    done: bool,
    began: bool,
}

impl TurnGuard {
    fn new(
        session: String,
        tx: Sender<Msg>,
        ctx: Context,
        running: Arc<Mutex<HashSet<String>>>,
        oc_cancels: Option<OcCancelSlot>,
    ) -> Self {
        Self {
            session,
            tx,
            ctx,
            running,
            oc_cancels,
            done: false,
            began: false,
        }
    }

    fn cleanup(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        // Jalur panic: beri tahu UI dulu lewat `Msg::Error` yang sudah ada
        // (handler-nya di `mod.rs` menampilkan notice + mengakhiri langkah),
        // lalu `Finished` tetap dikirim supaya keepawake seimbang. Di jalur
        // normal thread ini tidak panic (panic internal yang sudah ditangkap
        // pemanggil membuat `panicking()` false lagi di sini).
        if std::thread::panicking() && self.began {
            let _ = self.tx.send(Msg::Error {
                session: self.session.clone(),
                message:
                    "Putaran chat dihentikan karena kesalahan internal (panic). Silakan kirim lagi."
                        .to_string(),
            });
        }
        {
            // Urutan kunci selalu running → oc_cancels (sama seperti
            // registrasi di `start_local_chat`); `cancel()`/`is_running()`
            // hanya mengambil satu kunci jadi tidak ada inversi.
            let mut running_g = lock_recover(&self.running);
            let mut oc_g = self.oc_cancels.as_ref().map(|slot| lock_recover(&slot.map));
            // Channel-nya unbounded: send tidak memblokir penerima, jadi
            // aman dilakukan sambil memegang kunci (lihat dok. struct).
            // Hanya bila begin() sudah dipanggil: `Finished` adalah pasangan
            // satu-satunya untuk end() keepawake di mod.rs.
            if self.began {
                let _ = self.tx.send(Msg::Finished {
                    session: self.session.clone(),
                });
            }
            running_g.remove(&self.session);
            if let Some(slot) = &self.oc_cancels {
                if let Some(oc_g) = oc_g.as_mut() {
                    // Hanya cabut flag milik putaran ini; flag sesi yang sama
                    // dari putaran berikutnya tidak boleh ikut terhapus.
                    let ours = oc_g
                        .get(&self.session)
                        .map_or(false, |cur| Arc::ptr_eq(cur, &slot.flag));
                    if ours {
                        oc_g.remove(&self.session);
                    }
                }
            }
        }
        self.ctx.request_repaint();
    }
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// Pemilik thread-thread chat.
pub struct Engine {
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    running: Arc<Mutex<HashSet<String>>>,
    /// Flag batal per sesi untuk turn OpenCode lokal (HTTP polling).
    oc_cancels: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            running: Arc::new(Mutex::new(HashSet::new())),
            oc_cancels: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Apakah sesi ini sedang menjawab. Dipakai untuk menonaktifkan tombol
    /// kirim dan menampilkan badge di sidebar.
    pub fn is_running(&self, session: &str) -> bool {
        lock_recover(&self.running).contains(session)
    }

    /// Daftarkan sesi sebagai running bila belum ada (cek + sisip atomik di
    /// satu penguncian). `false` = sesi sudah punya putaran yang berjalan;
    /// pemanggil wajib menolak start kedua sebelum menyentuh keepawake,
    /// `oc_cancels`, atau spawn thread (M-9).
    fn try_insert_running(&self, session: &str) -> bool {
        let mut g = lock_recover(&self.running);
        if g.contains(session) {
            return false;
        }
        g.insert(session.to_string());
        true
    }

    /// Mulai satu sesi chat di thread latar. Kembali seketika.
    pub fn start(&mut self, req: ChatRequest, ctx: Context) {
        let sid = req.session_id.clone();
        // Penjaga duplikat di Engine sendiri (UI juga menjaga, tapi Engine
        // tidak boleh bergantung pada itu): sesi yang sudah berjalan
        // ditolak sebelum keepawake/spawn, jadi tidak ada begin() yatim.
        if !self.try_insert_running(&sid) {
            return;
        }
        // Guard dibuat sebelum begin(): kalau spawn gagal, closure yang
        // gagal dibuat ikut ter-drop dan guard tetap mengirim tepat satu
        // `Finished` — pasangan begin() yang selalu ada.
        let mut guard = TurnGuard::new(
            sid.clone(),
            self.tx.clone(),
            ctx.clone(),
            Arc::clone(&self.running),
            None,
        );
        // Cegah Windows tidur selama balasan mengalir. Reference-counted,
        // jadi beberapa sesi paralel aman; pasangannya ada di `Msg::Finished`
        // yang dikirim `TurnGuard` tepat sekali. `began` disetel tepat
        // sebelum begin() agar guard hanya mengirim Finished sebagai
        // pasangannya.
        guard.began = true;
        crate::keepawake::begin();

        let tx = self.tx.clone();
        let err_session = sid.clone();
        let spawn_result = std::thread::Builder::new()
            .name("arka-chat".into())
            .spawn(move || {
                // Hidup sampai akhir closure: jatuh di sini pada jalur
                // normal, atau saat unwind bila `agent::chat` panic.
                let _guard = guard;
                let ev = ChanEvents::new(sid.clone(), tx.clone(), ctx);
                // Hasil akhir tidak dipakai: semua informasi sudah dikirim
                // lewat `Events` (termasuk pesan error), persis seperti
                // jalur Android. Cleanup terminal bukan di sini, melainkan
                // di Drop `_guard`.
                let _ = agent::chat(req, &ev);
            });
        if let Err(e) = spawn_result {
            // Closure yang tidak sempat berjalan sudah ter-drop di pemanggil
            // sini, jadi guard-nya sudah mengantrekan tepat satu `Finished`
            // (pasangan begin di atas). Error ini terantre setelahnya;
            // handler `Msg::Error` di mod.rs tetap memprosesnya sesudah
            // `Finished` (finish_all_steps + notify/clear bila sesi aktif),
            // sehingga kegagalan spawn tidak tampil sebagai putaran kosong
            // yang diam. Repaint sudah diminta cleanup guard saat drop.
            let _ = self.tx.send(Msg::Error {
                session: err_session,
                message: format!("Putaran chat tidak dapat dimulai: {e}. Silakan coba lagi."),
            });
        }
    }

    /// Mulai satu turn lewat engine OpenCode lokal di thread latar. Kembali
    /// seketika; snapshot pesan, kartu izin, dan form datang lewat `Msg` yang
    /// sama seperti jalur agent biasa supaya UI tidak perlu dua jalur poll.
    pub fn start_local_chat(&mut self, job: crate::ocengine::LocalChatJob, ctx: Context) {
        let sid = job.arka_session.clone();
        // Sama seperti `start`: duplikat ditolak di sini sebelum begin()
        // dan sebelum `oc_cancels` disentuh, supaya flag batal putaran yang
        // sedang berjalan tidak tertimpa (handle batalnya jadi yatim).
        if !self.try_insert_running(&sid) {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        // Guard dibuat sebelum sisip `oc_cancels`/begin() seperti `start`:
        // kegagalan apa pun setelah registrasi running tetap dibersihkan
        // Drop guard. Sisip flag aman sesudah guard karena gate duplikat
        // (`running`) sudah terpasang di atas.
        let mut guard = TurnGuard::new(
            sid.clone(),
            self.tx.clone(),
            ctx.clone(),
            Arc::clone(&self.running),
            Some(OcCancelSlot {
                map: Arc::clone(&self.oc_cancels),
                flag: Arc::clone(&cancel),
            }),
        );
        lock_recover(&self.oc_cancels).insert(sid.clone(), Arc::clone(&cancel));
        // Sama seperti `start`: `began` tepat sebelum begin(), supaya drop
        // guard sebelum titik ini tidak mengirim Finished yatim.
        guard.began = true;
        crate::keepawake::begin();

        let tx = self.tx.clone();
        let err_session = sid.clone();
        let spawn_result = std::thread::Builder::new()
            .name("arka-chat-local".into())
            .spawn(move || {
                // Cleanup terminal (`Finished` + cabut running/oc_cancels)
                // dilakukan Drop guard ini di akhir closure — jalur normal
                // maupun unwind dari `run_chat`. Di sini hanya `Error`
                // hasil `Err` yang tetap dikirim sebelum guard jatuh.
                let _guard = guard;
                let tx2 = tx.clone();
                let ctx2 = ctx.clone();
                let sid2 = sid.clone();
                let mut emit = move |event: crate::ocengine::ChatEvent| {
                    let msg = match event {
                        crate::ocengine::ChatEvent::Messages(messages) => Msg::OcMessages {
                            session: sid2.clone(),
                            messages,
                        },
                        crate::ocengine::ChatEvent::Permission(p) => Msg::Approval {
                            session: sid2.clone(),
                            id: p.id,
                            action: "Izin diminta OpenCode".to_string(),
                            target: p.summary,
                            detail: String::new(),
                            allow_session: true,
                            local: true,
                            oc_session: p.oc_session,
                        },
                        crate::ocengine::ChatEvent::Form(form) => Msg::OcForm {
                            session: sid2.clone(),
                            form,
                        },
                        crate::ocengine::ChatEvent::Progress(label) => Msg::Progress {
                            session: sid2.clone(),
                            percent: 50,
                            label,
                        },
                    };
                    let _ = tx2.send(msg);
                    ctx2.request_repaint();
                };
                let result = crate::ocengine::run_chat(&job, &cancel, &mut emit);
                if let Err(e) = result {
                    let _ = tx.send(Msg::Error {
                        session: sid.clone(),
                        message: e,
                    });
                }
                // `Finished`/pencabutan state: Drop `_guard` tepat setelah ini.
            });
        if let Err(e) = spawn_result {
            // Sama seperti `start`: closure yang gagal spawn sudah ter-drop
            // di pemanggil, guard-nya sudah mengantrekan satu `Finished`;
            // Error berikut terantre setelahnya dan tetap ditampilkan
            // handler `Msg::Error` di mod.rs (notify + clear bila aktif).
            let _ = self.tx.send(Msg::Error {
                session: err_session,
                message: format!("Putaran chat tidak dapat dimulai: {e}. Silakan coba lagi."),
            });
        }
    }

    /// Hanya untuk test: tandai sesi "sedang menjawab" tanpa thread sungguhan,
    /// supaya UI yang bergantung pada status itu bisa diperiksa.
    #[cfg(test)]
    pub fn mark_running(&self, session: &str) {
        lock_recover(&self.running).insert(session.to_string());
    }

    /// Hentikan sesi ini saja. Sesi lain tidak terpengaruh.
    pub fn cancel(&self, session: &str) {
        agent::request_cancel(session);
        let g = lock_recover(&self.oc_cancels);
        if let Some(flag) = g.get(session) {
            flag.store(true, Ordering::SeqCst);
        }
    }

    /// Ambil semua kejadian sejak frame lalu (tidak memblok).
    pub fn drain(&self) -> Vec<Msg> {
        self.rx.try_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_diterjemahkan_menjadi_pesan() {
        let (tx, rx) = mpsc::channel();
        let ev = ChanEvents::new("sesi-1".into(), tx, Context::default());

        ev.delta("hai");
        ev.tool("[A] PS> ls", "a.txt");
        ev.error("jaringan putus");

        let msgs: Vec<Msg> = rx.try_iter().collect();
        assert_eq!(msgs.len(), 3);
        match &msgs[0] {
            Msg::Delta { session, text } => {
                assert_eq!(session, "sesi-1");
                assert_eq!(text, "hai");
            }
            other => panic!("bukan Delta: {other:?}"),
        }
        match &msgs[1] {
            Msg::Tool { label, display, .. } => {
                assert_eq!(label, "[A] PS> ls");
                assert_eq!(display, "a.txt");
            }
            other => panic!("bukan Tool: {other:?}"),
        }
        match &msgs[2] {
            Msg::Error { message, .. } => assert_eq!(message, "jaringan putus"),
            other => panic!("bukan Error: {other:?}"),
        }
    }

    #[test]
    fn drain_mengosongkan_antrean() {
        let (tx, rx) = mpsc::channel();
        let ev = ChanEvents::new("s".into(), tx, Context::default());
        ev.done("selesai");

        let msgs: Vec<Msg> = rx.try_iter().collect();
        assert_eq!(msgs.len(), 1);
        assert_eq!(rx.try_iter().count(), 0);
    }

    #[test]
    fn engine_melacak_sesi_yang_berjalan() {
        let engine = Engine::new();
        assert!(!engine.is_running("a"));
        engine.running.lock().unwrap().insert("a".into());
        assert!(engine.is_running("a"));
        assert!(!engine.is_running("b"));
        assert!(engine.drain().is_empty());
    }

    /// Guard + state bersama untuk sesi "s1" yang sedang berjalan, dengan
    /// flag batal lokal yang sudah terdaftar — tanpa thread agent sungguhan.
    fn buat_guard() -> (
        TurnGuard,
        Receiver<Msg>,
        Arc<Mutex<HashSet<String>>>,
        Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
        Arc<AtomicBool>,
    ) {
        let (tx, rx) = mpsc::channel();
        let running = Arc::new(Mutex::new(HashSet::from(["s1".to_string()])));
        let flag = Arc::new(AtomicBool::new(false));
        let cancels = Arc::new(Mutex::new(HashMap::from([(
            "s1".to_string(),
            Arc::clone(&flag),
        )])));
        let mut guard = TurnGuard::new(
            "s1".into(),
            tx,
            Context::default(),
            Arc::clone(&running),
            Some(OcCancelSlot {
                map: Arc::clone(&cancels),
                flag: Arc::clone(&flag),
            }),
        );
        // Helper mensimulasikan titik setelah keepawake::begin() di jalur
        // start sungguhan, supaya perilaku guard yang sudah mulai sama
        // seperti sebelumnya. Test khusus pre-begin menyetelnya false lagi.
        guard.began = true;
        (guard, rx, running, cancels, flag)
    }

    fn assert_finished_tunggal(msgs: &[Msg]) {
        let finished = msgs
            .iter()
            .filter(|m| matches!(m, Msg::Finished { .. }))
            .count();
        assert_eq!(finished, 1, "Finished harus tepat satu: {msgs:?}");
    }

    #[test]
    fn guard_drop_normal_membersihkan_tepat_satu_kali() {
        let (guard, rx, running, cancels, _flag) = buat_guard();
        drop(guard);

        let msgs: Vec<Msg> = rx.try_iter().collect();
        assert_finished_tunggal(&msgs);
        assert!(
            msgs.iter().all(|m| !matches!(m, Msg::Error { .. })),
            "jalur normal tidak boleh mengirim Error: {msgs:?}"
        );
        assert!(lock_recover(&running).is_empty());
        assert!(lock_recover(&cancels).is_empty());
    }

    #[test]
    fn guard_tanpa_began_mencabut_entri_tanpa_finished_atau_error() {
        let (mut guard, rx, running, cancels, _flag) = buat_guard();
        guard.began = false;
        // Drop saat unwind pula: tanpa began tidak ada putaran yang perlu
        // diberi tahu, dan tidak ada begin() yang perlu dipasangkan.
        let handle = std::thread::spawn(move || {
            let _guard = guard;
            panic!("panic sebelum began");
        });
        assert!(handle.join().is_err(), "thread memang harus panic");

        let msgs: Vec<Msg> = rx.try_iter().collect();
        assert!(
            msgs.is_empty(),
            "pre-begin tidak boleh mengirim Finished/Error yatim: {msgs:?}"
        );
        assert!(lock_recover(&running).is_empty());
        assert!(lock_recover(&cancels).is_empty());
    }

    #[test]
    fn guard_drop_saat_unwind_membersihkan_dan_memberi_error() {
        let (guard, rx, running, cancels, _flag) = buat_guard();
        let handle = std::thread::spawn(move || {
            let _guard = guard;
            panic!("simulasi panic badan thread agent");
        });
        assert!(handle.join().is_err(), "thread memang harus panic");

        let msgs: Vec<Msg> = rx.try_iter().collect();
        assert_finished_tunggal(&msgs);
        match &msgs[0] {
            Msg::Error { session, message } => {
                assert_eq!(session, "s1");
                assert!(
                    message.contains("panic"),
                    "Error jalur panic harus menyebut panic: {message}"
                );
            }
            other => panic!("pesan pertama harus Error, bukan {other:?}"),
        }
        assert!(matches!(
            &msgs[1],
            Msg::Finished { session } if session == "s1"
        ));
        assert!(lock_recover(&running).is_empty());
        assert!(lock_recover(&cancels).is_empty());
    }

    #[test]
    fn guard_tidak_menghapus_flag_oc_putaran_berikutnya() {
        let (guard, rx, _running, cancels, _flag) = buat_guard();
        // Simulasikan putaran berikutnya sudah memasang flag-nya sendiri
        // untuk sesi yang sama sebelum guard lama jatuh.
        let flag_baru = Arc::new(AtomicBool::new(false));
        lock_recover(&cancels).insert("s1".into(), Arc::clone(&flag_baru));

        drop(guard);

        let msgs: Vec<Msg> = rx.try_iter().collect();
        assert_finished_tunggal(&msgs);
        let cur = lock_recover(&cancels).get("s1").cloned();
        assert!(
            cur.map_or(false, |f| Arc::ptr_eq(&f, &flag_baru)),
            "flag putaran berikutnya tidak boleh ikut tercabut"
        );
    }

    #[test]
    fn guard_membersihkan_meski_kunci_teracuni() {
        let (guard, rx, running, cancels, _flag) = buat_guard();
        // Racuni kedua kunci: panic sambil memegangnya.
        let poison = std::thread::spawn({
            let running = Arc::clone(&running);
            let cancels = Arc::clone(&cancels);
            move || {
                let _g1 = running.lock().unwrap();
                let _g2 = cancels.lock().unwrap();
                panic!("racuni kunci");
            }
        });
        assert!(poison.join().is_err());

        drop(guard);

        let msgs: Vec<Msg> = rx.try_iter().collect();
        assert_finished_tunggal(&msgs);
        assert!(
            lock_recover(&running).is_empty(),
            "running harus bersih meski kunci teracuni"
        );
        assert!(
            lock_recover(&cancels).is_empty(),
            "oc_cancels harus bersih meski kunci teracuni"
        );
    }

    #[test]
    fn is_running_dan_insert_pulih_dari_kunci_teracuni() {
        let engine = Engine::new();
        engine.mark_running("a");
        let running = Arc::clone(&engine.running);
        let poison = std::thread::spawn(move || {
            let _g = running.lock().unwrap();
            panic!("racuni kunci running");
        });
        assert!(poison.join().is_err());

        // Dengan `if let Ok` lama, keduanya akan berbohong/gagal diam-diam.
        assert!(engine.is_running("a"));
        assert!(engine.try_insert_running("b"));
        assert!(engine.is_running("b"));
        assert!(!engine.try_insert_running("b"), "duplikat tetap ditolak");
    }

    #[test]
    fn start_duplikat_ditolak_engine_tanpa_spawn_dan_tanpa_timpa_flag() {
        let mut engine = Engine::new();
        assert!(engine.try_insert_running("s1"));
        let sentinel = Arc::new(AtomicBool::new(false));
        lock_recover(&engine.oc_cancels).insert("s1".into(), Arc::clone(&sentinel));

        // Jalur inti: penolakan terjadi sinkron sebelum spawn, jadi antrean
        // harus tetap kosong (tidak ada thread agent yang berjalan).
        let mut req = ChatRequest::default();
        req.session_id = "s1".into();
        engine.start(req, Context::default());
        assert!(engine.is_running("s1"));
        assert!(engine.drain().is_empty());

        // Jalur lokal: flag batal putaran berjalan tidak tertimpa.
        let job = crate::ocengine::LocalChatJob {
            arka_session: "s1".into(),
            workspace: String::new(),
            text: "hai".into(),
            attachments: Vec::new(),
            model_entry: None,
        };
        engine.start_local_chat(job, Context::default());
        assert!(engine.drain().is_empty());
        let cur = lock_recover(&engine.oc_cancels)
            .get("s1")
            .cloned()
            .expect("flag sentinel harus tetap ada");
        assert!(Arc::ptr_eq(&cur, &sentinel));
        assert!(!sentinel.load(Ordering::SeqCst));
    }
}

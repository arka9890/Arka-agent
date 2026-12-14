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

    fn send(&self, m: Msg) {
        // Penerima bisa sudah hilang (jendela ditutup) — bukan error.
        let _ = self.tx.send(m);
        // Bangunkan egui: tanpa ini jawaban hanya muncul saat mouse bergerak.
        self.ctx.request_repaint();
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
    fn approval(&self, id: &str, action: &str, target: &str, detail: &str) {
        self.approval_scoped(id, action, target, detail, false);
    }
    fn approval_scoped(
        &self,
        id: &str,
        action: &str,
        target: &str,
        detail: &str,
        allow_session: bool,
    ) {
        self.send(Msg::Approval {
            session: self.session.clone(),
            id: id.to_string(),
            action: action.to_string(),
            target: target.to_string(),
            detail: detail.to_string(),
            allow_session,
            local: false,
            oc_session: String::new(),
        });
    }
    fn question(&self, id: &str, question: &str, options: &[String], files: &[Value]) {
        self.send(Msg::Question {
            session: self.session.clone(),
            id: id.to_string(),
            question: question.to_string(),
            options: options.to_vec(),
            files: files.to_vec(),
        });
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
        self.running
            .lock()
            .map(|g| g.contains(session))
            .unwrap_or(false)
    }

    /// Mulai satu sesi chat di thread latar. Kembali seketika.
    pub fn start(&mut self, req: ChatRequest, ctx: Context) {
        // Cegah Windows tidur selama balasan mengalir. Reference-counted,
        // jadi beberapa sesi paralel aman; pasangannya ada di `Msg::Finished`.
        crate::keepawake::begin();
        let sid = req.session_id.clone();
        if let Ok(mut g) = self.running.lock() {
            g.insert(sid.clone());
        }

        let tx = self.tx.clone();
        let running = Arc::clone(&self.running);
        std::thread::spawn(move || {
            let ev = ChanEvents::new(sid.clone(), tx.clone(), ctx.clone());
            // Hasil akhir tidak dipakai: semua informasi sudah dikirim lewat
            // `Events` (termasuk pesan error), persis seperti jalur Android.
            let _ = agent::chat(req, &ev);
            let _ = tx.send(Msg::Finished {
                session: sid.clone(),
            });
            if let Ok(mut g) = running.lock() {
                g.remove(&sid);
            }
            ctx.request_repaint();
        });
    }

    /// Mulai satu turn lewat engine OpenCode lokal di thread latar. Kembali
    /// seketika; snapshot pesan, kartu izin, dan form datang lewat `Msg` yang
    /// sama seperti jalur agent biasa supaya UI tidak perlu dua jalur poll.
    pub fn start_local_chat(&mut self, job: crate::ocengine::LocalChatJob, ctx: Context) {
        crate::keepawake::begin();
        let sid = job.arka_session.clone();
        if let Ok(mut g) = self.running.lock() {
            g.insert(sid.clone());
        }
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut g) = self.oc_cancels.lock() {
            g.insert(sid.clone(), Arc::clone(&cancel));
        }

        let tx = self.tx.clone();
        let running = Arc::clone(&self.running);
        let cancels = Arc::clone(&self.oc_cancels);
        std::thread::spawn(move || {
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
            let _ = tx.send(Msg::Finished {
                session: sid.clone(),
            });
            if let Ok(mut g) = running.lock() {
                g.remove(&sid);
            }
            if let Ok(mut g) = cancels.lock() {
                g.remove(&sid);
            }
            ctx.request_repaint();
        });
    }

    /// Hanya untuk test: tandai sesi "sedang menjawab" tanpa thread sungguhan,
    /// supaya UI yang bergantung pada status itu bisa diperiksa.
    #[cfg(test)]
    pub fn mark_running(&self, session: &str) {
        if let Ok(mut g) = self.running.lock() {
            g.insert(session.to_string());
        }
    }

    /// Hentikan sesi ini saja. Sesi lain tidak terpengaruh.
    pub fn cancel(&self, session: &str) {
        agent::request_cancel(session);
        if let Ok(g) = self.oc_cancels.lock() {
            if let Some(flag) = g.get(session) {
                flag.store(true, Ordering::SeqCst);
            }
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
}

//! Jembatan agent loop → UI, tanpa JNI.
//!
//! Dulu `chatStream` memanggil method Kotlin langsung lewat `JNIEnv`, sehingga
//! seluruh logika agent terikat Android. Sekarang agent hanya bicara lewat
//! trait [`Events`]: Android mengimplementasikannya dengan JNI, Windows dengan
//! channel/`egui` context. Crate core tidak lagi tahu soal JNI.

use serde_json::Value;
use std::sync::{mpsc, Arc, Mutex};

/// Kejadian UI yang ditunda, supaya thread sub agent bisa mengirimkannya
/// tanpa memakai `JNIEnv`/state UI dari thread yang salah.
pub enum UiEvent {
    Delta(String),
    Done(String),
    Error(String),
    ToolStart(String),
    Tool(String, String),
    Approval {
        id: String,
        action: String,
        target: String,
        detail: String,
        /// Tampilkan tombol "Izinkan untuk sesi ini".
        allow_session: bool,
    },
    Question {
        id: String,
        question: String,
        options: Vec<String>,
        files: Vec<Value>,
    },
    Progress(i32, String),
    Output(String),
}

/// `Events` yang bisa dikirim ke thread lain. Pemanggil utama menyalurkan
/// isinya kembali ke `Events` asli lewat [`drain`].
#[derive(Clone)]
pub struct ChannelEvents {
    tx: Arc<Mutex<mpsc::Sender<UiEvent>>>,
}

impl ChannelEvents {
    pub fn new() -> (Self, mpsc::Receiver<UiEvent>) {
        let (tx, rx) = mpsc::channel();
        (
            Self {
                tx: Arc::new(Mutex::new(tx)),
            },
            rx,
        )
    }

    fn send(&self, event: UiEvent) -> bool {
        match self.tx.lock() {
            Ok(tx) => tx.send(event).is_ok(),
            Err(_) => false,
        }
    }
}

impl Events for ChannelEvents {
    fn delta(&self, text: &str) {
        self.send(UiEvent::Delta(text.to_string()));
    }
    fn done(&self, text: &str) {
        self.send(UiEvent::Done(text.to_string()));
    }
    fn error(&self, message: &str) {
        self.send(UiEvent::Error(message.to_string()));
    }
    fn tool_start(&self, label: &str) {
        self.send(UiEvent::ToolStart(label.to_string()));
    }
    fn tool(&self, label: &str, display: &str) {
        self.send(UiEvent::Tool(label.to_string(), display.to_string()));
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
        self.send(UiEvent::Approval {
            id: id.to_string(),
            action: action.to_string(),
            target: target.to_string(),
            detail: detail.to_string(),
            allow_session,
        })
    }
    fn question(&self, id: &str, question: &str, options: &[String], files: &[Value]) -> bool {
        self.send(UiEvent::Question {
            id: id.to_string(),
            question: question.to_string(),
            options: options.to_vec(),
            files: files.to_vec(),
        })
    }
    fn progress(&self, percent: i32, label: &str) {
        self.send(UiEvent::Progress(percent, label.to_string()));
    }
    fn output(&self, text: &str) {
        self.send(UiEvent::Output(text.to_string()));
    }
}

/// Salin semua kejadian yang tertunda ke UI asli. Dipanggil di thread utama
/// setelah thread sub agent selesai.
pub fn drain(rx: &mpsc::Receiver<UiEvent>, ev: &dyn Events) {
    while let Ok(event) = rx.try_recv() {
        match event {
            UiEvent::Delta(t) => ev.delta(&t),
            UiEvent::Done(t) => ev.done(&t),
            UiEvent::Error(t) => ev.error(&t),
            UiEvent::ToolStart(l) => ev.tool_start(&l),
            UiEvent::Tool(l, d) => ev.tool(&l, &d),
            UiEvent::Approval {
                id,
                action,
                target,
                detail,
                allow_session,
            } => {
                // Relay sub agent: emit di thread sub agent hanya masuk
                // channel (hasilnya yang dilihat waiter di sana). Emit nyata
                // ke UI terjadi di sini; kalau gagal, waiter yang terdaftar
                // (di thread sub agent) harus langsung Deny, bukan menunggu
                // kartu yang tidak pernah tampil.
                if !ev.approval_scoped(&id, &action, &target, &detail, allow_session) {
                    crate::ui::resolve_approval_choice(&id, 0);
                }
            }
            UiEvent::Question {
                id,
                question,
                options,
                files,
            } => {
                if !ev.question(&id, &question, &options, &files) {
                    crate::ui::answer_question(&id, -1);
                }
            }
            UiEvent::Progress(p, l) => ev.progress(p, &l),
            UiEvent::Output(t) => ev.output(&t),
        }
    }
}

/// Kejadian yang dikirim agent ke UI selama satu sesi chat.
///
/// Semua method `&self` supaya implementasi bisa memakai interior mutability
/// (JNI butuh `&mut JNIEnv`, UI butuh `&mut` state).
pub trait Events {
    /// Potongan teks jawaban (streaming).
    fn delta(&self, text: &str);
    /// Jawaban lengkap selesai dan sudah disimpan.
    fn done(&self, text: &str);
    /// Error yang membuat sesi berhenti.
    fn error(&self, message: &str);
    /// Satu tool **mulai** dijalankan. Dikirim sebelum perintah/aksi berjalan,
    /// supaya UI bisa menampilkan langkah yang sedang aktif (bukan hanya
    /// setelah selesai). Label-nya sama persis dengan yang nanti dikirim ke
    /// [`Events::tool`], jadi UI bisa mencocokkan awal dan akhir langkah.
    fn tool_start(&self, _label: &str) {}
    /// Satu tool selesai: [label] singkat, [display] output untuk terminal.
    fn tool(&self, label: &str, display: &str);
    /// Minta persetujuan pengguna (`id` dipakai untuk menjawab).
    ///
    /// Mengembalikan `true` kalau kartu berhasil diserahkan ke UI.
    /// `false` berarti kartu tidak akan pernah muncul — pemanggil yang
    /// memblokir menunggu jawaban WAJIB langsung membatalkan tungguannya
    /// (lihat `ui::ask_approval_scoped`) alih-alih menggantung sampai timeout.
    fn approval(&self, id: &str, action: &str, target: &str, detail: &str) -> bool;
    /// Sama seperti [`Events::approval`], tetapi boleh menampilkan pilihan
    /// "izinkan untuk sesi ini". Default: teruskan ke versi tanpa pilihan,
    /// sehingga implementasi lama tetap berjalan. Nilai baliknya sama seperti
    /// [`Events::approval`]: diteruskan apa adanya supaya kegagalan emit
    /// terlihat pemanggil yang menunggu.
    fn approval_scoped(
        &self,
        id: &str,
        action: &str,
        target: &str,
        detail: &str,
        _allow_session: bool,
    ) -> bool {
        self.approval(id, action, target, detail)
    }
    /// Pertanyaan pilihan ganda + pratinjau file. Nilai balik: kartu berhasil
    /// diserahkan ke UI (sama seperti [`Events::approval`]).
    fn question(&self, id: &str, question: &str, options: &[String], files: &[Value]) -> bool;
    /// Progres operasi panjang (0–100).
    fn progress(&self, percent: i32, label: &str);
    /// Output streaming terminal/instalasi.
    fn output(&self, text: &str);
}

/// Implementasi kosong: dipakai tes, CLI, dan mode "tanpa UI".
pub struct NoopEvents;

impl Events for NoopEvents {
    fn delta(&self, _: &str) {}
    fn done(&self, _: &str) {}
    fn error(&self, _: &str) {}
    fn tool(&self, _: &str, _: &str) {}
    fn approval(&self, _: &str, _: &str, _: &str, _: &str) -> bool {
        // Tidak ada tempat meng-emit kartu: `false` jujur — waiter langsung
        // Deny/None kalau stub ini pernah di-wire ke chat, alih-alih
        // menggantung 300 dtk menunggu jawaban yang tak mungkin datang.
        false
    }
    fn question(&self, _: &str, _: &str, _: &[String], _: &[Value]) -> bool {
        false
    }
    fn progress(&self, _: i32, _: &str) {}
    fn output(&self, _: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Collector(Mutex<Vec<String>>);

    impl Events for Collector {
        fn delta(&self, _: &str) {}
        fn done(&self, _: &str) {}
        fn error(&self, _: &str) {}
        fn tool(&self, label: &str, _: &str) {
            self.0.lock().unwrap().push(label.to_string());
        }
        fn approval(&self, _: &str, _: &str, _: &str, _: &str) -> bool {
            true
        }
        fn question(&self, _: &str, _: &str, _: &[String], _: &[Value]) -> bool {
            true
        }
        fn progress(&self, _: i32, _: &str) {}
        fn output(&self, _: &str) {}
    }

    #[test]
    fn channel_events_relay_to_main_thread() {
        let (chan, rx) = ChannelEvents::new();
        chan.tool("sub1", "hasil");
        chan.progress(50, "Sub agent: jalan");
        let collector = Collector(Mutex::new(Vec::new()));
        drain(&rx, &collector);
        assert_eq!(collector.0.lock().unwrap().len(), 1);
        assert_eq!(collector.0.lock().unwrap()[0], "sub1");
    }

    /// UI yang selalu gagal menerima kartu (emit nyata di `drain` gagal).
    struct FailingUi;
    impl Events for FailingUi {
        fn delta(&self, _: &str) {}
        fn done(&self, _: &str) {}
        fn error(&self, _: &str) {}
        fn tool(&self, _: &str, _: &str) {}
        fn approval(&self, _: &str, _: &str, _: &str, _: &str) -> bool {
            false
        }
        fn question(&self, _: &str, _: &str, _: &[String], _: &[Value]) -> bool {
            false
        }
        fn progress(&self, _: i32, _: &str) {}
        fn output(&self, _: &str) {}
    }

    #[test]
    fn drain_emit_failure_denies_waiting_subagent_thread() {
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;
        let (chan, rx) = ChannelEvents::new();
        let (tx, result_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let cancel = AtomicBool::new(false);
            let r = crate::ui::ask_approval_scoped(
                &chan,
                "s-drain-fail",
                "aksi",
                "t",
                "d",
                false,
                &cancel,
            );
            let _ = tx.send(r);
        });
        let mut answer = None;
        for _ in 0..200 {
            drain(&rx, &FailingUi);
            match result_rx.recv_timeout(Duration::from_millis(10)) {
                Ok(r) => {
                    answer = Some(r.unwrap());
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        worker.join().unwrap();
        assert_eq!(
            answer,
            Some(crate::ui::Approval::Deny),
            "waiter sub agent harus langsung Deny saat emit relay gagal"
        );
    }
}

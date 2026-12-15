//! Pekerjaan jaringan tab Provider di thread latar.
//!
//! `ai::test_connection` dan `ai::refresh_models` adalah panggilan HTTP
//! **blokir** (reqwest blocking, timeout 30 s). Kalau dipanggil dari `draw`,
//! jendela membeku sampai provider menjawab — atau sampai timeout saat API
//! key salah. Jadi keduanya berjalan di thread sendiri dan UI hanya memeriksa
//! saluran sekali per frame, pola yang sama dengan [`super::engine`].
//!
//! Satu pekerjaan pada satu waktu. Ini disengaja: menekan "Tes" berkali-kali
//! tidak boleh menumpuk permintaan ke provider yang sama.

use std::sync::mpsc::{self, Receiver, TryRecvError};

use arka_core::ai;
use arka_core::provider::Provider;
use eframe::egui::Context;

/// Apa yang sedang dikerjakan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    /// `GET /models` untuk membuktikan kredensial & URL benar.
    Test,
    /// `GET /models` lalu gabungkan dengan model yang sudah dipilih.
    Models,
}

impl JobKind {
    pub fn label(self, lang: Lang3) -> &'static str {
        match (self, lang) {
            (JobKind::Test, Lang3::Id) => "Menguji koneksi\u{2026}",
            (JobKind::Test, Lang3::En) => "Testing connection\u{2026}",
            (JobKind::Test, Lang3::Ja) => {
                "\u{63a5}\u{7d9a}\u{3092}\u{78ba}\u{8a8d}\u{4e2d}\u{2026}"
            }
            (JobKind::Models, Lang3::Id) => "Mengambil daftar model\u{2026}",
            (JobKind::Models, Lang3::En) => "Fetching model list\u{2026}",
            (JobKind::Models, Lang3::Ja) => {
                "\u{30e2}\u{30c7}\u{30eb}\u{4e00}\u{89a7}\u{3092}\u{53d6}\u{5f97}\u{4e2d}\u{2026}"
            }
        }
    }
}

/// Supaya modul ini tidak bergantung pada `i18n::Lang` (dan tetap bisa diuji
/// tanpa state UI), bahasanya diteruskan sebagai enum kecil.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang3 {
    Id,
    En,
    Ja,
}

/// Dari mana pekerjaan jaringan ini dimulai, ditangkap saat pekerjaan
/// dibuat ([`start`]) — bukan disimpulkan nanti dari keadaan UI.
///
/// Inilah yang menentukan ke mana hasil diterapkan di
/// `AppState::poll_provider_job`. Sebelumnya rute ditentukan oleh
/// apakah ada form terbuka *saat hasil tiba* plus field pid terpisah
/// yang bisa basi, sehingga daftar model satu provider bisa tersimpan ke
/// provider lain (atau hilang) kalau form dibuka/ditutup di tengah jalan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobOrigin {
    /// Tombol "ambil model" di dropdown model tab Chat. `pid` adalah
    /// provider targetnya; hasil disimpan ke provider itu di database.
    Chat { pid: String },
    /// Tombol Tes / Cek model di form provider. `pid` adalah id form
    /// saat pekerjaan dimulai (`""` = provider baru yang belum disimpan);
    /// hasil hanya diterapkan ke form itu, tidak pernah disimpan lewat
    /// jalur chat.
    ProviderForm { pid: String },
}

/// Keputusan rute untuk hasil pekerjaan yang selesai.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobRoute {
    /// Jalur chat: simpan ke provider `pid` yang tertangkap di origin.
    Chat,
    /// Jalur form: tulis ke form yang sedang terbuka (tes / daftar model).
    ProviderForm,
    /// Buang tanpa menyimpan ke mana pun: pekerjaan berasal dari form,
    /// tetapi form itu sudah ditutup atau sudah diganti form provider lain.
    Drop,
}

/// Tentukan rute dari origin yang tertangkap di [`NetJob`].
///
/// `kind` sengaja tidak memengaruhi rute — origin yang menentukan.
/// (Pekerjaan chat saat ini selalu `Models`; pekerjaan form bisa `Test`
/// atau `Models`, dan keduanya ditangani jalur form.) `form_pid` adalah
/// id form yang sedang terbuka *saat hasil tiba*, dipakai hanya untuk
/// pekerjaan asal-form: kalau formnya sudah tidak ada atau id-nya beda,
/// hasilnya dibuang ([`JobRoute::Drop`]) — tidak pernah jatuh ke jalur
/// chat dan tidak pernah disimpan ke provider mana pun.
pub fn route(origin: &JobOrigin, _kind: JobKind, form_pid: Option<&str>) -> JobRoute {
    match origin {
        JobOrigin::Chat { .. } => JobRoute::Chat,
        JobOrigin::ProviderForm { pid } => match form_pid {
            Some(cur) if cur == pid.as_str() => JobRoute::ProviderForm,
            _ => JobRoute::Drop,
        },
    }
}

/// Hasil yang dikirim thread ke UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobDone {
    /// Pesan siap tampil (hasil tes koneksi).
    Message(String),
    /// Daftar model dari server.
    Models(Vec<String>),
}

/// Pemegang saluran hasil. Pemiliknya `AppState`.
pub struct NetJob {
    pub kind: JobKind,
    /// Asal-usul pekerjaan, ditetapkan pemanggil saat [`start`]. Dibawa
    /// bersama pekerjaan (bukan state UI terpisah) supaya hasil selalu
    /// dirutekan berdasarkan niat awal pemanggil.
    pub origin: JobOrigin,
    rx: Receiver<Result<JobDone, String>>,
    /// Hasil sudah diambil; panggilan `poll` berikutnya mengembalikan `None`.
    done: bool,
}

impl NetJob {
    /// Ambil hasil kalau sudah ada. `None` = masih berjalan.
    pub fn poll(&mut self) -> Option<Result<JobDone, String>> {
        if self.done {
            return None;
        }
        match self.rx.try_recv() {
            Ok(v) => {
                self.done = true;
                Some(v)
            }
            Err(TryRecvError::Empty) => None,
            // Thread berhenti tanpa mengirim apa pun (panic). Tanpa ini, UI
            // akan menampilkan "Menguji koneksi…" selamanya.
            Err(TryRecvError::Disconnected) => {
                self.done = true;
                Some(Err("Pekerjaan berhenti tanpa hasil".into()))
            }
        }
    }

    pub fn running(&self) -> bool {
        !self.done
    }

    /// Pekerjaan palsu yang hasilnya sudah ada di saluran — hanya untuk
    /// test yang mengemudikan `poll_provider_job` sungguhan tanpa
    /// jaringan. Hasilnya dikirim sinkron (`mpsc::channel` tak terbatas),
    /// jadi `poll` pertama langsung mengembalikan `result`.
    #[cfg(test)]
    pub(crate) fn finished_for_test(
        kind: JobKind,
        origin: JobOrigin,
        result: Result<JobDone, String>,
    ) -> NetJob {
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(result);
        NetJob {
            kind,
            origin,
            rx,
            done: false,
        }
    }
}

/// Jalankan [kind] terhadap [provider] di thread baru.
///
/// `ctx.request_repaint()` dipanggil dari thread itu supaya hasilnya langsung
/// terlihat tanpa menunggu mouse bergerak.
pub fn start(kind: JobKind, provider: Provider, origin: JobOrigin, ctx: Context) -> NetJob {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = match kind {
            JobKind::Test => ai::test_connection(&provider).map(JobDone::Message),
            JobKind::Models => ai::refresh_models(&provider).map(JobDone::Models),
        };
        let _ = tx.send(result);
        ctx.request_repaint();
    });
    NetJob {
        kind,
        origin,
        rx,
        done: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn origin_form() -> JobOrigin {
        JobOrigin::ProviderForm {
            pid: "r".to_string(),
        }
    }

    fn job_selesai(
        kind: JobKind,
        origin: JobOrigin,
        f: impl FnOnce() -> Result<JobDone, String> + Send + 'static,
    ) -> NetJob {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        NetJob {
            kind,
            origin,
            rx,
            done: false,
        }
    }

    #[test]
    fn hasil_diambil_sekali_lalu_selesai() {
        let mut j = job_selesai(JobKind::Test, origin_form(), || {
            Ok(JobDone::Message("ok".into()))
        });
        // Origin yang ditetapkan pemanggil dibawa pekerjaan apa adanya.
        assert_eq!(j.origin, origin_form());
        let mut got = None;
        let deadline = Instant::now() + Duration::from_secs(2);
        while got.is_none() && Instant::now() < deadline {
            got = j.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(got, Some(Ok(JobDone::Message("ok".into()))));
        assert!(
            j.poll().is_none(),
            "hasil yang sama tidak boleh dikirim dua kali"
        );
        assert!(!j.running());
    }

    #[test]
    fn thread_mati_tanpa_hasil_bukan_menunggu_selamanya() {
        // Thread mengirim? Tidak. Sender hilang → poll harus lapor gagal.
        let (tx, rx) = mpsc::channel::<Result<JobDone, String>>();
        drop(tx);
        let mut j = NetJob {
            kind: JobKind::Models,
            origin: JobOrigin::Chat {
                pid: "p".to_string(),
            },
            rx,
            done: false,
        };
        let got = j.poll().expect("harus ada hasil");
        assert!(got.is_err());
        assert!(j.poll().is_none());
    }

    #[test]
    fn pekerjaan_masih_berjalan_tidak_mengembalikan_apa_pun() {
        let (tx, rx) = mpsc::channel::<Result<JobDone, String>>();
        let mut j = NetJob {
            kind: JobKind::Test,
            origin: origin_form(),
            rx,
            done: false,
        };
        assert!(j.running());
        assert!(j.poll().is_none());
        drop(tx);
    }

    /// Tabel rute T4c (temuan I-4/M10): rute ditentukan origin yang
    /// tertangkap saat pekerjaan dimulai + `kind`, dan — khusus
    /// asal-form — apakah form yang sama masih terbuka saat hasil tiba.
    /// Kehadiran form apa pun tidak pernah membajak pekerjaan asal-chat,
    /// dan pekerjaan asal-form tidak pernah jatuh ke jalur chat.
    #[test]
    fn rute_origin_form_dan_kind() {
        use JobKind::{Models, Test};
        use JobOrigin::{Chat, ProviderForm};
        use JobRoute::{Chat as RChat, Drop, ProviderForm as RForm};
        let chat_p = || Chat {
            pid: "p".to_string(),
        };
        let form_r = || ProviderForm {
            pid: "r".to_string(),
        };
        // (origin, kind, id form yang sedang terbuka saat hasil tiba, rute)
        let cases: Vec<(JobOrigin, JobKind, Option<&str>, JobRoute)> = vec![
            // Asal chat selesai saat form (provider lain) sedang terbuka:
            // tetap jalur chat, form tidak disentuh.
            (chat_p(), Models, Some("r"), RChat),
            // Asal chat selesai tanpa form: jalur chat seperti biasa.
            (chat_p(), Models, None, RChat),
            // `kind` tidak membalik rute: Test asal chat tetap jalur chat
            // (tidak terjadi dari pemanggil saat ini; handler chat hanya
            // menerima Models dan membuang Message apa adanya).
            (chat_p(), Test, None, RChat),
            (chat_p(), Test, Some("p"), RChat),
            // Asal form selesai selagi form yang sama masih terbuka.
            (form_r(), Models, Some("r"), RForm),
            (form_r(), Test, Some("r"), RForm),
            // Asal form selesai setelah form ditutup: buang, jangan
            // disimpan ke provider mana pun lewat jalur chat.
            (form_r(), Models, None, Drop),
            // Test asal form setelah form tutup: jalur form saja (dibuang
            // karena tak ada form penerima), tidak dikonsumsi jalur chat.
            (form_r(), Test, None, Drop),
            // Form provider lain yang sedang terbuka tidak menerima hasil
            // yang ditujukan ke form yang sudah ditutup itu.
            (form_r(), Models, Some("p"), Drop),
            (form_r(), Test, Some("p"), Drop),
            // Provider baru: form draft ber-id kosong di kedua sisi cocok.
            (ProviderForm { pid: String::new() }, Models, Some(""), RForm),
            (ProviderForm { pid: String::new() }, Models, None, Drop),
        ];
        for (origin, kind, form_pid, expected) in cases {
            assert_eq!(
                route(&origin, kind, form_pid),
                expected,
                "origin={origin:?} kind={kind:?} form_pid={form_pid:?}"
            );
        }
    }
}

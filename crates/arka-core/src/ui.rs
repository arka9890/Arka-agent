//! Permintaan interaktif dari model ke pengguna: kartu persetujuan, pertanyaan
//! pilihan ganda, dan pratinjau file.
//!
//! Tool di agent loop **memblok** sampai UI menjawab, supaya model tidak
//! pernah mengklaim berhasil sebelum pengguna menyetujui. Jawaban masuk lewat
//! [`resolve_approval`] / [`answer_question`] (dipanggil crate JNI atau UI
//! desktop). Registry-nya di sini, bukan di lapisan JNI, supaya platform lain
//! memakai jalur yang sama.

use crate::events::Events;
use crate::paths::{self, Platform};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Batas menunggu jawaban pengguna. Lewat dari ini dianggap ditolak.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(300);

static SEQ: AtomicU64 = AtomicU64::new(0);
/// Registry tunggu: id kartu → (tag sesi, pengirim jawaban).
///
/// Tag sesi adalah sesi izin yang sudah di-thread pemanggil (`permission_session`
/// di agent loop): sesi induk untuk sub agent, bukan id sintetis
/// `"induk:subN"`. Tag tetap disimpan eksplisit per entri supaya
/// [`cancel_session_waiters`] bisa membatalkan semua tunggu satu sesi saat
/// sesi itu dihapus — id kartu global saja tidak bisa di-address per sesi.
static APPROVALS: OnceLock<Mutex<HashMap<String, (String, mpsc::Sender<i32>)>>> = OnceLock::new();

/// Sesi induk untuk tag bertipe sub agent (`induk:subN` → `induk`).
///
/// Semantiknya sama persis dengan pemisahan di desktop
/// (`ApprovalCard::root_session`/`QuestionCard::root_session` di
/// `gui/state.rs`): potong di `":sub"` pertama. Core belum punya helper
/// root-session bersama, jadi fungsi kecil ini adalah rumahnya di sini;
/// dipakai [`cancel_session_waiters`] supaya menghapus sesi induk juga
/// membatalkan tunggu yang (kalau ada pemanggil yang menandai id sub
/// sintetis) tertag id sub-nya.
fn root_session_id(tag: &str) -> &str {
    tag.split_once(":sub").map(|(r, _)| r).unwrap_or(tag)
}

/// Jawaban kartu persetujuan.
///
/// Dulu hanya `bool`, tapi kartu sekarang menawarkan "izinkan sekali" lawan
/// "izinkan untuk sesi ini". Dua-duanya berarti "lanjutkan", jadi pemanggil
/// lama yang hanya peduli ya/tidak tetap bisa memakai [`ask_approval`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
    Deny,
    /// Hanya untuk satu operasi ini.
    Once,
    /// Berlaku sampai sesi ditutup.
    Session,
}

impl Approval {
    pub fn allowed(self) -> bool {
        !matches!(self, Approval::Deny)
    }

    pub fn from_code(code: i32) -> Self {
        match code {
            2 => Approval::Session,
            1 => Approval::Once,
            _ => Approval::Deny,
        }
    }
}
static QUESTIONS: OnceLock<Mutex<HashMap<String, (String, mpsc::Sender<usize>)>>> = OnceLock::new();

fn next_id(prefix: &str) -> String {
    format!("{}-{}", prefix, SEQ.fetch_add(1, Ordering::SeqCst))
}

/// Tampilkan kartu persetujuan dan tunggu jawaban (timeout → ditolak).
///
/// [session_tag] menandai tunggu ini milik sesi mana (sesi izin pemanggil;
/// untuk sub agent itu sesi induknya) supaya [`cancel_session_waiters`]
/// bisa membatalkannya saat sesi dihapus.
pub fn ask_approval(
    ev: &dyn Events,
    session_tag: &str,
    action: &str,
    target: &str,
    detail: &str,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    ask_approval_scoped(ev, session_tag, action, target, detail, false, cancel).map(|a| a.allowed())
}

/// Kartu persetujuan dengan pilihan tingkat izin.
///
/// [allow_session] `true` menampilkan tombol "Izinkan untuk sesi ini" di
/// samping "Izinkan sekali". Dipakai `run_command`, yang tidak bisa dibatasi
/// per path sehingga pilihan tingkat sesi masuk akal; tool berkas tidak
/// memakainya karena izinnya memang per operasi.
pub fn ask_approval_scoped(
    ev: &dyn Events,
    session_tag: &str,
    action: &str,
    target: &str,
    detail: &str,
    allow_session: bool,
    cancel: &AtomicBool,
) -> Result<Approval, String> {
    let id = next_id("apv");
    let (tx, rx) = mpsc::channel();
    APPROVALS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .map_err(|e| e.to_string())?
        .insert(id.clone(), (session_tag.to_string(), tx));
    // Emit gagal = kartu tidak akan pernah terlihat pengguna. Jangan
    // tinggalkan thread memblokir sampai timeout 300 dtk: cabut waiter-nya
    // dan tolak sekarang (pemanggil menerima Deny yang sama seperti
    // pengguna menekan Tolak). Core tidak punya infra log; hasil seketika
    // ini adalah sinyalnya.
    if !ev.approval_scoped(&id, action, target, detail, allow_session) {
        if let Some(map) = APPROVALS.get() {
            if let Ok(mut guard) = map.lock() {
                guard.remove(&id);
            }
        }
        return Ok(Approval::Deny);
    }
    let answer = wait_choice(&rx, cancel, ANSWER_TIMEOUT);
    if let Some(map) = APPROVALS.get() {
        if let Ok(mut guard) = map.lock() {
            guard.remove(&id);
        }
    }
    answer
}

/// Batalkan semua tunggu (persetujuan & pertanyaan) milik satu sesi.
///
/// Dipanggil `session::delete` sebelum baris sesi dihapus: entri yang tag-nya
/// persis [session_id] ATAU akar-sesinya sama dengan [session_id]
/// ([`root_session_id`], untuk tag id sub agent sintetis) dicabut dari
/// registry dan diselesaikan Deny/`None` — persetujuan dikirimi kode tolak,
/// pertanyaan pengirimnya di-drop sehingga penerima melihat disconnect.
/// Thread yang terblokir bangun ke jalur batal, bukan menggantung sampai
/// timeout. Tunggu sesi lain tidak disentuh. Resolve-by-id sesudah ini
/// adalah no-op aman seperti biasa.
pub fn cancel_session_waiters(session_id: &str) {
    if let Some(map) = APPROVALS.get() {
        if let Ok(mut guard) = map.lock() {
            let mut doomed: Vec<mpsc::Sender<i32>> = Vec::new();
            let ids: Vec<String> = guard
                .iter()
                .filter(|(_, (tag, _))| {
                    tag.as_str() == session_id || root_session_id(tag) == session_id
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in ids {
                if let Some((_, tx)) = guard.remove(&id) {
                    doomed.push(tx);
                }
            }
            for tx in doomed {
                let _ = tx.send(0); // Deny
            }
        }
    }
    if let Some(map) = QUESTIONS.get() {
        if let Ok(mut guard) = map.lock() {
            let ids: Vec<String> = guard
                .iter()
                .filter(|(_, (tag, _))| {
                    tag.as_str() == session_id || root_session_id(tag) == session_id
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in ids {
                guard.remove(&id);
            }
        }
    }
}

fn wait_choice(
    rx: &mpsc::Receiver<i32>,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<Approval, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(v) => return Ok(Approval::from_code(v)),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(Approval::Deny),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if cancel.load(Ordering::SeqCst) || Instant::now() >= deadline {
                    return Ok(Approval::Deny);
                }
            }
        }
    }
}

/// Tampilkan pertanyaan pilihan ganda dan tunggu indeks jawaban.
///
/// `Ok(None)` = pengguna membatalkan atau waktu habis.
pub fn ask_question(
    ev: &dyn Events,
    session_tag: &str,
    question: &str,
    options: &[String],
    files: Vec<Value>,
    cancel: &AtomicBool,
) -> Result<Option<usize>, String> {
    let id = next_id("qst");
    let (tx, rx) = mpsc::channel();
    QUESTIONS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .map_err(|e| e.to_string())?
        .insert(id.clone(), (session_tag.to_string(), tx));
    // Sama seperti persetujuan: kartu yang gagal di-emit tidak akan pernah
    // dijawab siapa pun — cabut waiter dan kembali `None` sekarang.
    if !ev.question(&id, question, options, &files) {
        if let Ok(mut map) = QUESTIONS.get_or_init(|| Mutex::new(HashMap::new())).lock() {
            map.remove(&id);
        }
        return Ok(None);
    }
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    let answer = loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(index) => break Ok(Some(index)),
            Err(mpsc::RecvTimeoutError::Disconnected) => break Ok(None),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if cancel.load(Ordering::SeqCst) || Instant::now() >= deadline {
                    break Ok(None);
                }
            }
        }
    };
    if let Ok(mut map) = QUESTIONS.get_or_init(|| Mutex::new(HashMap::new())).lock() {
        map.remove(&id);
    }
    answer
}

/// Jawaban kartu persetujuan dari UI.
pub fn resolve_approval(id: &str, approved: bool) {
    resolve_approval_choice(id, if approved { 1 } else { 0 });
}

/// Jawaban kartu persetujuan dengan tingkat izin: `0` tolak, `1` sekali,
/// `2` untuk sesi ini. Nilai lain dianggap tolak.
pub fn resolve_approval_choice(id: &str, choice: i32) {
    if let Some(map) = APPROVALS.get() {
        if let Ok(mut guard) = map.lock() {
            if let Some((_, tx)) = guard.remove(id) {
                let _ = tx.send(choice);
            }
        }
    }
}

/// Jawaban pertanyaan dari UI. `choice < 0` = dibatalkan.
pub fn answer_question(id: &str, choice: i32) {
    if let Some(map) = QUESTIONS.get() {
        if let Ok(mut guard) = map.lock() {
            if let Some((_, tx)) = guard.remove(id) {
                if choice >= 0 {
                    let _ = tx.send(choice as usize);
                }
            }
        }
    }
}

/// Petakan path dari model ke path nyata di disk.
///
/// * Android: `/root/storage/...` → `<filesDir>/workspace/...`,
///   `/root/...` → `<rootfs>/root/...` (path guest, karena model melihat
///   filesystem Ubuntu).
/// * Windows: path absolut dipakai apa adanya, path relatif dari workspace.
pub fn host_path(raw: &str) -> Result<PathBuf, String> {
    host_path_in(None, raw)
}

/// [`host_path`] dengan akar workspace eksplisit.
///
/// Path relatif (Windows) dan alias `/root/storage` (Android) dipetakan ke
/// [root] kalau diberikan. Tanpa ini, pratinjau dari sesi ber-workspace sendiri
/// menunjuk folder global dan berkasnya "tidak ada".
pub fn host_path_in(root: Option<&std::path::Path>, raw: &str) -> Result<PathBuf, String> {
    let p = paths::get()?;
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Path kosong".to_string());
    }
    let base = root
        .map(|r| r.to_path_buf())
        .unwrap_or_else(|| p.workspace.clone());
    match p.platform {
        Platform::Android => {
            let guest = if raw.starts_with('/') {
                raw.to_string()
            } else {
                format!("/root/storage/{raw}")
            };
            if let Some(rest) = guest.strip_prefix("/root/storage/") {
                Ok(base.join(rest))
            } else if let Some(rest) = guest.strip_prefix("/root/") {
                Ok(p.rootfs_dir
                    .clone()
                    .unwrap_or_default()
                    .join("root")
                    .join(rest))
            } else {
                Ok(PathBuf::from(guest))
            }
        }
        Platform::Windows => {
            let path = PathBuf::from(raw);
            Ok(if path.is_absolute() {
                path
            } else {
                base.join(raw)
            })
        }
    }
}

/// Bangun pratinjau file untuk kartu `ask_user`.
///
/// Mengembalikan `None` kalau file tidak ada / tidak bisa dipetakan, supaya
/// kartu tetap tampil tanpa pratinjau yang rusak.
pub fn file_preview(raw: &str) -> Option<Value> {
    file_preview_in(None, raw)
}

/// [`file_preview`] dengan akar workspace sesi.
pub fn file_preview_in(root: Option<&std::path::Path>, raw: &str) -> Option<Value> {
    let host = host_path_in(root, raw).ok()?;
    if !host.is_file() {
        return None;
    }
    let name = host.file_name()?.to_string_lossy().to_string();
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    let kind = match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" => "image",
        "mp4" | "webm" | "mkv" | "3gp" | "avi" | "mov" => "video",
        "mp3" | "wav" | "ogg" | "m4a" | "aac" | "flac" => "audio",
        _ => "file",
    };
    Some(json!({
        "path": raw.trim(),
        "hostPath": host.to_string_lossy(),
        "kind": kind,
        "name": name,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_returns_none_for_missing_file() {
        assert!(file_preview("/root/storage/tidak-ada.png").is_none());
    }

    #[test]
    fn answer_without_pending_id_is_noop() {
        resolve_approval("apv-tidak-ada", true);
        answer_question("qst-tidak-ada", 0);
    }

    /// Events palsu yang merekam id kartu yang di-emit dan mengembalikan
    /// hasil emit yang bisa diatur per-test.
    struct Gate {
        emit_ok: bool,
        approval_ids: Mutex<Vec<String>>,
        question_ids: Mutex<Vec<String>>,
    }

    impl Gate {
        fn new(emit_ok: bool) -> Self {
            Self {
                emit_ok,
                approval_ids: Mutex::new(Vec::new()),
                question_ids: Mutex::new(Vec::new()),
            }
        }
        fn wait_id(ids: &Mutex<Vec<String>>) -> String {
            for _ in 0..400 {
                if let Some(id) = ids.lock().unwrap().first() {
                    return id.clone();
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("kartu tidak pernah di-emit");
        }
    }

    impl Events for Gate {
        fn delta(&self, _: &str) {}
        fn done(&self, _: &str) {}
        fn error(&self, _: &str) {}
        fn tool(&self, _: &str, _: &str) {}
        fn approval(&self, id: &str, a: &str, t: &str, d: &str) -> bool {
            self.approval_scoped(id, a, t, d, false)
        }
        fn approval_scoped(&self, id: &str, _: &str, _: &str, _: &str, _: bool) -> bool {
            self.approval_ids.lock().unwrap().push(id.to_string());
            self.emit_ok
        }
        fn question(&self, id: &str, _: &str, _: &[String], _: &[Value]) -> bool {
            self.question_ids.lock().unwrap().push(id.to_string());
            self.emit_ok
        }
        fn progress(&self, _: i32, _: &str) {}
        fn output(&self, _: &str) {}
    }

    #[test]
    fn emit_false_returns_deny_and_none_immediately() {
        let gate = Gate::new(false);
        let cancel = AtomicBool::new(false);
        // Tanpa thread: kalau emit-false tidak short-circuit, panggilan ini
        // memblokir sampai timeout 300 dtk dan test timeout, bukan gagal cepat.
        let a =
            ask_approval_scoped(&gate, "s-emit-false", "aksi", "t", "d", false, &cancel).unwrap();
        assert_eq!(a, Approval::Deny);
        let q = ask_question(
            &gate,
            "s-emit-false",
            "?",
            &["a".into(), "b".into()],
            vec![],
            &cancel,
        )
        .unwrap();
        assert_eq!(q, None);
    }

    #[test]
    fn cancel_session_waiters_bangunkan_deny_dan_none_sesi_itu_saja() {
        let gate = Gate::new(true);
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let (tx_a, rx_a) = mpsc::channel();
            let (tx_b, rx_b) = mpsc::channel();
            let ev = &gate;
            let c = &cancel;
            scope.spawn(move || {
                let r = ask_approval_scoped(ev, "s-cancel-a", "aksi", "t", "d", false, c);
                let _ = tx_a.send(r);
            });
            scope.spawn(move || {
                let r = ask_approval_scoped(ev, "s-cancel-b", "aksi", "t", "d", false, c);
                let _ = tx_b.send(r);
            });
            // Tunggu kedua kartu terdaftar (id muncul di fake).
            let mut deadline_ids = gate.approval_ids.lock().unwrap().clone();
            while deadline_ids.len() < 2 {
                drop(deadline_ids);
                std::thread::sleep(Duration::from_millis(5));
                deadline_ids = gate.approval_ids.lock().unwrap().clone();
            }
            cancel_session_waiters("s-cancel-a");
            let a = rx_a
                .recv_timeout(Duration::from_secs(5))
                .expect("waiter sesi-a harus bangun setelah cancel");
            assert_eq!(a.unwrap(), Approval::Deny);
            // Sesi lain tidak disentuh: waiter-nya masih menunggu, lalu
            // resolve-by-id tetap bekerja untuknya.
            assert!(
                rx_b.recv_timeout(Duration::from_millis(150)).is_err(),
                "waiter sesi lain ikut terbangun oleh cancel sesi-a"
            );
            // Urutan registrasi kedua thread tidak deterministik; id sesi-a
            // sudah dicabut oleh cancel di atas (resolve = no-op), jadi
            // resolve semua yang tertangkap aman dan mencapai sesi-b.
            for id in gate.approval_ids.lock().unwrap().iter() {
                resolve_approval_choice(id, 1);
            }
            let b = rx_b
                .recv_timeout(Duration::from_secs(5))
                .expect("waiter sesi-b harus menjawab lewat resolve-by-id");
            assert_eq!(b.unwrap(), Approval::Once);
        });
    }

    #[test]
    fn cancel_session_waiters_mencocokkan_tag_sub_dengan_akarnya() {
        let gate = Gate::new(true);
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let ev = &gate;
            let c = &cancel;
            scope.spawn(move || {
                let r = ask_question(
                    ev,
                    "s-root-x:sub3",
                    "?",
                    &["a".into(), "b".into()],
                    vec![],
                    c,
                );
                let _ = tx.send(r);
            });
            let _id = Gate::wait_id(&gate.question_ids);
            cancel_session_waiters("s-root-x");
            let r = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("waiter bertag sub harus bangun saat akar dibatalkan");
            assert_eq!(r.unwrap(), None);
        });
    }

    #[test]
    fn resolve_by_id_tetap_bekerja_dengan_tag_sesi() {
        let gate = Gate::new(true);
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let ev = &gate;
            let c = &cancel;
            scope.spawn(move || {
                let r = ask_approval(ev, "s-resolve", "aksi", "t", "d", c);
                let _ = tx.send(r);
            });
            let id = Gate::wait_id(&gate.approval_ids);
            resolve_approval_choice(&id, 2);
            let r = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("waiter harus menjawab lewat resolve-by-id");
            assert!(r.unwrap());
        });
    }
}

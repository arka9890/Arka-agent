//! Engine OpenCode di dalam Arka Agent: binary resmi `opencode serve` yang
//! diunduh (pinned + verifikasi sha512) ke folder engine host, di-bind ke
//! `/opt/arka` di dalam proot Ubuntu, dan dijalankan sebagai server headless
//! di `127.0.0.1:4096` dengan basic auth.
//!
//! Pola yang sama dengan aplikasi Arkacode (frontend Android untuk
//! opencode): Arka tidak mengimplementasikan agent loop OpenCode sendiri —
//! server itulah yang menjalankan chat/tools/MCP, Arka hanya mengunduh,
//! menyalakan, dan berbicara HTTP kepadanya.
//!
//! Binary diambil dari paket npm `@opencode/cli-*` line v2. Untuk rootfs
//! Ubuntu (glibc) kandidat gnu didahulukan; musl adalah fallback.

use crate::proot_manager;
use crate::proot_manager::lock_recover;
use arka_core::{paths, settings};
use serde_json::{json, Value};
use sha2::{Digest, Sha512};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const VERSION: &str = "2.0.31";
pub const PORT: u16 = 4096;
const HOST: &str = "127.0.0.1";

const PKG_GNU: &str = "@opencode/cli-linux-arm64";
const PKG_MUSL: &str = "@opencode/cli-linux-arm64-musl";
// Integritas sha512 dari registry npm untuk VERSION (sama dengan yang
// dipakai Arkacode). Dicocokkan setelah unduh; gagal = arsip dibuang.
const PINNED_GNU: &str =
    "sha512-LGAcODO4N9L+508pfVolMxPapGw+O3VG/Jo+1VlbuLC+RDH7IIX6Hi1bw5ofD4cfsC+zIJuZ/NF7cHPNSvH0mw==";
const PINNED_MUSL: &str =
    "sha512-SgmNyd7wIRpQ42xwJMFsNGk9H9nB3cp5MF5nhg+unnBWTRl9QuM7p+6mFBMvk/2lmyPq9oAt/oqWLvFM3i0GUQ==";

static OPENCODE_CHILD: OnceLock<Mutex<Option<(Child, PathBuf)>>> = OnceLock::new();

fn child_slot() -> &'static Mutex<Option<(Child, PathBuf)>> {
    OPENCODE_CHILD.get_or_init(|| Mutex::new(None))
}

/// Serialisasi start/stop server (B-I1, padanan desktop T1 `START_LOCK`):
/// tanpa kunci ini Stop yang ditekan selama startup bisa dibunuh oleh loop
/// kandidat lalu loop itu menyalakan port berikutnya (Stop tak pernah
/// berlaku), dan dua start bersamaan bisa menimpa slot child — child yang
/// tertimpa hilang dari tracking tanpa dibunuh/di-wait (bocor).
///
/// Invarian pemakaian (audit deadlock): pemegang kunci TIDAK BOLEH
/// memanggil `start*`/`stop` publik mana pun (Mutex std tidak reentrant);
/// `start_inner`/`stop_inner` adalah badan tanpa kunci yang hanya boleh
/// dipanggil dengan kunci sudah dipegang. `update()` sengaja TIDAK
/// memegang kunci ini di badannya — ia memanggil `stop()` lalu
/// `start_for_workspace()` berurutan, masing-masing mengambil kunci
/// sendiri. Entri JNI install (`opencodeInstall`/`opencodeUpdate`) tidak
/// pernah memegang kunci engine. Satu-satunya kunci lain yang diambil
/// sambil memegang kunci ini adalah `TOOL_LOCK` (jalur pkill yatim di
/// `stop_inner`) dan slot child/registry; tidak ada jalur proot yang
/// mengambil kunci ini, jadi urutan tidak pernah terbalik.
static START_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn start_lock() -> &'static Mutex<()> {
    START_LOCK.get_or_init(|| Mutex::new(()))
}

/// Grace menunggu proses mati setelah SIGKILL grup (sesudah itu menyerah;
/// wait tidak pernah tanpa batas, B-M2).
const CHILD_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const CHILD_WAIT_POLL: Duration = Duration::from_millis(50);

// ── Registry turn yang sedang berjalan (B-I2, padanan desktop T6a) ──────────
//
// Satu server dipakai bersama semua sesi lokal, tetapi hanya bisa berada
// di satu workspace. Tanpa registry ini, restart beda-workspace di
// `start_inner` mematikan server di bawah turn sesi lain yang sedang
// berjalan (poll loop-nya di Kotlin, Lane A). Registry diisi JNI
// `opencodeTurnBegin`/`opencodeTurnEnd` (di-wire Kotlin di AND-T6; sampai
// saat itu registry kosong di prod dan perilaku tidak berubah).
// Aturan hanya berlaku di cabang restart beda-workspace:
//  - start di workspace sama dengan server sehat: tidak pernah ditolak.
//  - tidak ada server sehat: tidak pernah ditolak oleh aturan ini.
//  - restart beda workspace: ditolak selama ada turn terdaftar selain
//    milik pemanggil (`restart_blocked_by`).
// Urutan kunci: START_LOCK lebih dulu, registry sesudahnya; registrasi
// JNI tidak pernah menyentuh START_LOCK, jadi tidak ada inversi urutan.
static IN_FLIGHT: OnceLock<Arc<Mutex<HashSet<String>>>> = OnceLock::new();

fn in_flight_registry() -> Arc<Mutex<HashSet<String>>> {
    IN_FLIGHT
        .get_or_init(|| Arc::new(Mutex::new(HashSet::new())))
        .clone()
}

/// Daftarkan satu turn sesi [session_id] sedang berjalan (JNI
/// `opencodeTurnBegin`; wiring Kotlin di AND-T6). Id kosong diabaikan.
pub fn turn_begin(session_id: &str) {
    let id = session_id.trim();
    if !id.is_empty() {
        lock_recover(&in_flight_registry()).insert(id.to_string());
    }
}

/// Cabut registrasi turn [session_id] (JNI `opencodeTurnEnd`).
pub fn turn_end(session_id: &str) {
    lock_recover(&in_flight_registry()).remove(session_id.trim());
}

/// Snapshot registry turn yang sedang berjalan.
fn in_flight_snapshot() -> HashSet<String> {
    lock_recover(&in_flight_registry()).clone()
}

/// Predikat murni (tanpa lock/IO): apakah restart beda workspace harus
/// ditolak karena ada turn terdaftar selain milik pemanggil? `caller`
/// adalah identitas turn pemanggil; `None` (JNI opencodeStart dan pemanggil
/// lain tanpa turn) berarti turn apa pun menghalangi restart.
fn restart_blocked_by(in_flight: &HashSet<String>, caller: Option<&str>) -> bool {
    in_flight.iter().any(|id| caller != Some(id.as_str()))
}

/// Predikat murni: apakah child serve yang masih hidup TIDAK boleh
/// dibunuh loop kandidat start karena sedang melayani turn lain?
/// Probe identitas (`healthy_on`) bisa gagal sesaat — timeout di bawah
/// beban task — sehingga cabang adopsi/restart terlewati dan loop
/// kandidat membunuh child tanpa syarat: server mati di tengah task
/// setiap kali start dipanggil jalur lain (kirim sesi lain, muat
/// riwayat). Turn hanya milik pemanggil sendiri tidak dilindungi:
/// turn-nya sendiri belum prompt (Begin sesudah ensure), jadi respawn
/// di workspace yang sama aman.
fn live_child_protected_by_turns(
    in_flight: &HashSet<String>,
    caller: Option<&str>,
    child_running: bool,
) -> bool {
    child_running && restart_blocked_by(in_flight, caller)
}

/// Pesan penolakan restart beda workspace (bahasa pengguna, sama seperti
/// desktop).
fn restart_refusal_error() -> String {
    "Sesi lokal lain sedang berjalan di workspace berbeda. Server tidak \
     di-restart agar turn itu tidak terputus; coba lagi setelah sesi itu selesai."
        .to_string()
}

/// Folder engine di host (`<filesDir>/engine`). Tidak dibuat di sini —
/// pemanggil yang menulis (install) yang membuat foldernya.
pub fn engine_dir_path() -> Result<PathBuf, String> {
    Ok(paths::data_dir()?.join("engine"))
}

fn binary_path() -> Result<PathBuf, String> {
    Ok(engine_dir_path()?.join("opencode"))
}

fn version_file() -> Result<PathBuf, String> {
    Ok(engine_dir_path()?.join("version.txt"))
}

pub fn is_installed() -> bool {
    binary_path().map(|p| p.is_file()).unwrap_or(false)
}

/// Jendela byte maksimum yang dibaca dari akhir log serve (B-M6). Log
/// tidak pernah dirotasi selama server berjalan, jadi membaca seluruh file
/// di setiap status poll akan menghabiskan memori ponsel yang makin lama
/// makin besar; 64 KB jauh di atas kebutuhan ekor 2000/400 karakter.
const LOG_TAIL_WINDOW_BYTES: u64 = 64 * 1024;

/// Path HOST efektif dari log serve. Redirect spawn bersifat guest-side
/// (`> /tmp/opencode-serve.log` di [`build_serve_command`]); folder guest
/// `/tmp` di-bind dari folder host yang bergantung mode GPU
/// (`proot_argv_in`): saat VirGL aktif, `<virgl_tmp>` di-bind menimpa
/// `/tmp`; selain itu dispensasi rootfs biasa (`<rootfs>/tmp`). Fungsi
/// murni atas (rootfs, virgl_tmp, gpu) supaya bisa diuji tanpa proses.
fn serve_log_host_path(
    rootfs: &std::path::Path,
    virgl_tmp: &std::path::Path,
    gpu_active: bool,
) -> PathBuf {
    if gpu_active {
        virgl_tmp.join("opencode-serve.log")
    } else {
        rootfs.join("tmp/opencode-serve.log")
    }
}

/// Pasangan (path mode-GPU-aktif sekarang, path mode sebaliknya) sebagai
/// fallback silang MINOR-5: mode GPU bisa berubah di antara spawn server
/// dan pembacaan log (atau virgl tmp terikat berbeda), sehingga log nyata
/// bisa berada di path mode lain. Folder virgl dihitung tanpa membuat
/// folder — keberadaan file yang menentukan pilihan.
fn serve_log_paths() -> Option<(PathBuf, PathBuf)> {
    let rootfs = paths::rootfs().ok()?;
    let virgl = paths::data_dir().ok()?.join("virgl").join("tmp");
    let gpu_path = serve_log_host_path(&rootfs, &virgl, true);
    let plain_path = serve_log_host_path(&rootfs, &virgl, false);
    if proot_manager::gpu_active() {
        Some((gpu_path, plain_path))
    } else {
        Some((plain_path, gpu_path))
    }
}

/// State satu kandidat log (MINOR-5/N-2): (ada dan non-empty, mtime).
/// Satu kali metadata per path.
fn log_candidate_state(path: &std::path::Path) -> (bool, Option<SystemTime>) {
    match fs::metadata(path) {
        Ok(m) => (m.is_file() && m.len() > 0, m.modified().ok()),
        Err(_) => (false, None),
    }
}

/// Pilihan murni kandidat log. MINOR-5: satu kandidat non-empty → yang
/// itu. N-2: KEDUA kandidat non-empty → yang mtime-nya PALING BARU
/// menang (tie / mtime tak terbaca → primary): sesudah toggle mode GPU,
/// log basi non-empty di path primary mode baru tidak boleh membayangi
/// log run berjalan di path alternate. Keduanya kosong/hilang → primary
/// (read_log_tail atasnya menghasilkan "" seperti perilaku lama).
fn pick_log_candidate<'a>(
    primary: &'a std::path::Path,
    primary_nonempty: bool,
    primary_mtime: Option<SystemTime>,
    alternate: &'a std::path::Path,
    alternate_nonempty: bool,
    alternate_mtime: Option<SystemTime>,
) -> &'a std::path::Path {
    match (primary_nonempty, alternate_nonempty) {
        (true, true) => match (primary_mtime, alternate_mtime) {
            (Some(p), Some(a)) if a > p => alternate,
            _ => primary,
        },
        (false, true) => alternate,
        _ => primary,
    }
}

/// Baca ekor file [path]: seek ke jendela terakhir
/// [`LOG_TAIL_WINDOW_BYTES`], baca HANYA jendela itu, lalu kembalikan
/// maksimal `max_chars` karakter terakhir (semantik lama `log_tail`).
/// Seek ke tengah urutan UTF-8 ditangani `from_utf8_lossy` (diagnostik
/// ekor, bukan data terstruktur).
fn read_log_tail(path: &std::path::Path, max_chars: usize) -> String {
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return String::new();
    };
    let start = len.saturating_sub(LOG_TAIL_WINDOW_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::with_capacity((len - start) as usize);
    // Read::take membatasi pembacaan tepat jendela walau file tumbuh.
    if file.take(len - start).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let count = text.chars().count();
    if count <= max_chars {
        return text.into_owned();
    }
    text.chars().skip(count - max_chars).collect()
}

fn log_tail(max_chars: usize) -> String {
    // MINOR-5 + N-2: fallback silang mode GPU; bila kedua path berisi,
    // yang paling baru dimodifikasi yang menang.
    match serve_log_paths() {
        Some((primary, alternate)) => {
            let (p_nonempty, p_mtime) = log_candidate_state(&primary);
            let (a_nonempty, a_mtime) = log_candidate_state(&alternate);
            let chosen = pick_log_candidate(
                &primary,
                p_nonempty,
                p_mtime,
                &alternate,
                a_nonempty,
                a_mtime,
            );
            read_log_tail(chosen, max_chars)
        }
        None => String::new(),
    }
}

/// Kunci generasi password (S4): dua thread yang sama-sama kehilangan
/// nilai di settings tidak boleh menghasilkan password berbeda lalu
/// sama-sama menyimpannya (yang terakhir menang di DB, server yang sudah
/// menyala memakai yang kalah → 401 permanen).
static PASSWORD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn password_lock() -> &'static Mutex<()> {
    PASSWORD_LOCK.get_or_init(|| Mutex::new(()))
}

/// Kunci settings password server. Nilainya kini ciphertext Keystore
/// (prefix `enc:v1:` dari `secret::protect`) bila store aktif; plaintext
/// hanya tersisa sebagai fallback bila store tidak tersedia (host test /
/// sebelum nativeInit) — pola yang sama dengan kunci provider.
const SERVER_PASSWORD_KEY: &str = "opencode_server_password";

/// Keputusan murni membaca password tersimpan (B-M3).
#[derive(Debug, PartialEq, Eq)]
enum StoredPw {
    /// Belum ada / kosong / hanya spasi: generate baru.
    Empty,
    /// Nilai plaintext lama (belum dimigrasi): pakai apa adanya, lalu
    /// migrasi sekali ke store bila store benar-benar mengenkripsi.
    Plain(String),
    /// Nilai terproteksi store (`is_protected`): harus di-`unprotect`.
    Protected(String),
}

/// Klasifikasi nilai settings mentah. `protected` adalah hasil
/// `secret::is_protected` atas nilai yang sama (diinjeksi supaya fungsi
/// ini murni dan bisa ditabelkan di test).
fn classify_stored_pw(stored: Option<&str>, protected: bool) -> StoredPw {
    match stored {
        Some(v) if !v.trim().is_empty() => {
            if protected {
                StoredPw::Protected(v.to_string())
            } else {
                StoredPw::Plain(v.to_string())
            }
        }
        _ => StoredPw::Empty,
    }
}

/// Keputusan murni atas hasil `unprotect` nilai terproteksi (MINOR-2):
/// Ok(non-kosong) → password itu; Err atau Ok(kosong) → Err PROPAGASI.
/// Jalur Err TIDAK PERNAH menghasilkan password baru: pemanggil gagal
/// terlihat pada percobaan ini, nilai tersimpan tidak disentuh, dan
/// percobaan berikutnya mencoba `unprotect` lagi — hiccup Keystore
/// sementara pulih sendiri, invalidasi permanen gagal-retryable, bukan
/// rotasi-diam-diam yang membuat server yatim tak terjangkau.
fn resolve_unprotected(result: Result<String, String>) -> Result<String, String> {
    match result {
        Ok(pw) if !pw.trim().is_empty() => Ok(pw),
        Ok(_) => Err("Password server terproteksi terbaca kosong dari SecretStore".to_string()),
        Err(e) => Err(format!("Gagal membuka password server dari SecretStore: {e}")),
    }
}

/// Baca password tersimpan (termasuk migrasi plaintext sekali jalan).
/// `Ok(None)` = belum ada sama sekali → pemanggil generate baru (di bawah
/// PASSWORD_LOCK). `Err` = nilai terproteksi ada tapi tidak terbaca
/// (MINOR-2: propagasi, TANPA overwrite, TANPA generate/rotate).
///
/// Migrasi (B-M3): nilai plaintext lama di-`protect` dulu; HANYA bila
/// protect berhasil DAN hasilnya berbeda dari plaintext (store sungguhan,
/// bukan Noop host) nilai settings ditimpa ciphertext — plaintext lama
/// hilang dari DB hanya sesudah store menerima salinannya. Bila protect
/// gagal / store Noop, plaintext settings tetap dipakai (fallback).
fn read_stored_password() -> Result<Option<String>, String> {
    let stored = settings::get(SERVER_PASSWORD_KEY);
    let protected = stored
        .as_deref()
        .map(arka_core::secret::is_protected)
        .unwrap_or(false);
    match classify_stored_pw(stored.as_deref(), protected) {
        StoredPw::Empty => Ok(None),
        StoredPw::Plain(pw) => {
            if let Ok(enc) = arka_core::secret::protect(&pw) {
                if enc != pw {
                    // Store-first: plaintext di settings hanya ditimpa
                    // ciphertext sesudah protect Ok. Gagal set DB tidak
                    // fatal — migrasi dicoba lagi pada panggilan berikut.
                    let _ = settings::set(SERVER_PASSWORD_KEY, &enc);
                }
            }
            Ok(Some(pw))
        }
        StoredPw::Protected(enc) => {
            let pw = resolve_unprotected(arka_core::secret::unprotect(&enc))?;
            Ok(Some(pw))
        }
    }
}

/// Simpan password baru lewat SecretStore bila store mengenkripsi;
/// fallback plaintext settings bila protect gagal / Noop. Mengembalikan
/// Err hanya bila penyimpanan settings itu sendiri gagal.
fn store_server_password(pw: &str) -> Result<(), String> {
    let stored = match arka_core::secret::protect(pw) {
        Ok(enc) => enc,
        Err(_) => pw.to_string(),
    };
    settings::set(SERVER_PASSWORD_KEY, &stored)
}

/// Password basic-auth server. Dirutekan lewat SecretStore (Keystore di
/// prod) seperti kunci provider (B-M3); settings hanya menyimpan hasil
/// `protect`, dengan fallback plaintext bila store tak tersedia. Server
/// hanya listen di 127.0.0.1, jadi ini pelindung dari proses lokal lain,
/// bukan kredensial jaringan. Entropi dari `generate_server_password`
/// tidak berubah.
fn server_password() -> Result<String, String> {
    // MINOR-2: Err unprotect terpropagasi apa adanya (tanpa generate) —
    // `?` di sini sengaja: attempt ini gagal terlihat, attempt berikutnya
    // mencoba unprotect lagi pada nilai tersimpan yang tidak berubah.
    if let Some(p) = read_stored_password()? {
        return Ok(p);
    }
    let _guard = lock_recover(password_lock());
    // Double-check di bawah kunci: thread lain mungkin sudah mengisi.
    if let Some(p) = read_stored_password()? {
        return Ok(p);
    }
    let pw = generate_server_password();
    store_server_password(&pw)?;
    Ok(pw)
}

/// Hasilkan password baru: campuran entropi `/dev/urandom` (8 byte bila
/// terbaca) dengan waktu^pid lama sebagai fallback/penguat, lalu
/// xorshift64* seperti semula.
fn generate_server_password() -> String {
    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        ^ ((std::process::id() as u128) << 64);
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        let mut buf = [0u8; 8];
        if f.read_exact(&mut buf).is_ok() {
            seed ^= u64::from_le_bytes(buf) as u128;
            seed ^= seed << 1;
        }
    }
    let mut x = seed.max(1);
    let mut pw = String::with_capacity(32);
    while pw.len() < 32 {
        // xorshift64* — cukup untuk password localhost sekali pakai.
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
        pw.push_str(&format!("{v:016x}"));
    }
    pw.truncate(32);
    pw
}

fn b64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(T[(n >> 6) as usize & 63] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(T[n as usize & 63] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn download_url(pkg: &str, version: &str) -> String {
    let base = pkg.rsplit('/').next().unwrap_or(pkg);
    format!("https://registry.npmjs.org/{pkg}/-/{base}-{version}.tgz")
}

/// Unduh satu paket, verifikasi sha512 sambil jalan, kembalikan path arsip.
///
/// B-M5: TANPA timeout total (unduhan lambat yang terus maju tidak boleh
/// dibunuh pada 600 dtk). Stall dibatasi lewat thread pembaca +
/// `recv_timeout` ([`proot_manager::spawn_body_reader`]): reqwest 0.12.28
/// blocking tidak punya `read_timeout`. Hasher sha512 diumpan di loop
/// utama dari chunk yang diterima, persis seperti streaming semula.
///
/// IMPORTANT-2: `send()` (fase header) ikut berjalan di thread pembaca —
/// stall header terikat batas stall yang sama (30 dtk tanpa item sejak
/// thread start), bukan menggantung tanpa batas di thread utama.
///
/// MINOR-8: `expected` WAJIB (non-optional) — pemanggil fail-closed di
/// `install_inner` tidak pernah sampai sini tanpa integritas, dan cek
/// sha512 kini tanpa syarat.
fn download_pkg(
    pkg: &str,
    url: &str,
    expected: &str,
    target: &std::path::Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(i32, &str),
) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("Gagal membuat klien unduh: {e}"))?;
    let url = url.to_string();
    let mut file = fs::File::create(target).map_err(|e| e.to_string())?;
    let rx = proot_manager::spawn_body_reader("Unduhan engine terputus", move || {
        let resp = client
            .get(&url)
            .header("User-Agent", "arka-agent-android")
            .send()
            .map_err(|e| format!("Gagal mengunduh engine: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {} saat mengunduh engine", resp.status()));
        }
        Ok(resp)
    });
    let mut hasher = Sha512::new();
    let mut read: u64 = 0;
    let mut total: Option<u64> = None;
    // last_progress dimulai saat thread di-spawn: item pertama yang
    // diharapkan adalah HeadersOk — fase header ikut terikat stall.
    let mut last_progress = Instant::now();
    let mut stream_err: Option<String> = None;
    loop {
        if cancel.load(Ordering::SeqCst) {
            drop(file);
            drop(rx);
            let _ = fs::remove_file(target);
            return Err("Dibatalkan".to_string());
        }
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(proot_manager::BodyItem::HeadersOk(t)) => {
                total = t;
                last_progress = Instant::now();
            }
            Ok(proot_manager::BodyItem::Chunk(chunk)) => {
                use std::io::Write;
                file.write_all(&chunk).map_err(|e| e.to_string())?;
                hasher.update(&chunk);
                read += chunk.len() as u64;
                last_progress = Instant::now();
                if let Some(t) = total {
                    if t > 0 {
                        progress(
                            ((read * 90) / t) as i32,
                            "Mengunduh engine OpenCode…",
                        );
                    }
                }
            }
            Ok(proot_manager::BodyItem::Err(e)) => {
                stream_err = Some(e);
                break;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if proot_manager::download_stalled(last_progress, Instant::now()) {
                    drop(file);
                    drop(rx);
                    let _ = fs::remove_file(target);
                    return Err(format!(
                        "Unduhan engine berhenti tanpa kemajuan selama {} detik; \
                         periksa koneksi lalu coba lagi.",
                        proot_manager::DOWNLOAD_STALL_TIMEOUT.as_secs()
                    ));
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if let Some(e) = stream_err {
        drop(file);
        let _ = fs::remove_file(target);
        return Err(e);
    }
    let got = format!("sha512-{}", b64_encode(&hasher.finalize()));
    if !got.eq_ignore_ascii_case(expected) {
        let _ = fs::remove_file(target);
        return Err(format!("Checksum {pkg} tidak cocok (unduhan rusak?)"));
    }
    if read < 1_000_000 {
        let _ = fs::remove_file(target);
        return Err("Berkas unduhan terlalu kecil, kemungkinan bukan arsip valid".to_string());
    }
    Ok(())
}

fn extract_binary(archive: &std::path::Path, target: &std::path::Path) -> Result<(), String> {
    let file = fs::File::open(archive).map_err(|e| e.to_string())?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(gz);
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let is_bin = entry
            .path()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .is_some_and(|n| n == "opencode");
        if is_bin {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            entry.unpack(target).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(target, fs::Permissions::from_mode(0o755));
            }
            return Ok(());
        }
    }
    Err("Arsip engine tidak berisi berkas `opencode`".to_string())
}

/// Versi dari output `/opt/arka/opencode --version` di proot (bind engine).
pub fn version() -> Option<String> {
    let cancel = AtomicBool::new(false);
    let (code, out) = proot_manager::run_capture(
        "/opt/arka/opencode --version",
        &cancel,
        &mut |_| {},
        Some(Duration::from_secs(30)),
    )
    .ok()?;
    if code != 0 {
        return None;
    }
    // "opencode v2.0.31" / "2.0.31" — ambil inti semver pertamanya.
    let bytes: Vec<char> = out.chars().collect();
    for i in 0..bytes.len() {
        if bytes[i].is_ascii_digit() {
            let mut j = i;
            while j < bytes.len()
                && (bytes[j].is_ascii_digit() || bytes[j] == '.')
            {
                j += 1;
            }
            let cand: String = bytes[i..j].iter().collect();
            if cand.matches('.').count() >= 2 {
                return Some(cand.trim_end_matches('.').to_string());
            }
        }
    }
    None
}

/// Rilis engine hasil resolusi registry npm (versi + integritas + tarball).
struct ReleaseInfo {
    version: String,
    gnu_integrity: Option<String>,
    gnu_tarball: Option<String>,
    musl_integrity: Option<String>,
    musl_tarball: Option<String>,
}

fn version_core(v: &str) -> Vec<u64> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in v.chars() {
        if c.is_ascii_digit() {
            cur.push(c);
        } else if !cur.is_empty() {
            out.push(cur.parse().unwrap_or(0));
            cur.clear();
        }
    }
    if !cur.is_empty() {
        out.push(cur.parse().unwrap_or(0));
    }
    out
}

fn is_newer(latest: &str, installed: Option<&str>) -> bool {
    let a = version_core(latest);
    if a.is_empty() {
        return false;
    }
    let Some(inst) = installed else {
        return true;
    };
    let b = version_core(inst);
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    false
}

fn fetch_json(url: &str) -> Result<serde_json::Value, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("Gagal membuat klien: {e}"))?;
    let resp = client
        .get(url)
        .header("User-Agent", "arka-agent-android")
        .send()
        .map_err(|e| format!("Gagal menghubungi registry npm: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {} dari registry npm", resp.status()));
    }
    resp.json().map_err(|e| format!("Respons registry tidak valid: {e}"))
}

fn fetch_package_meta(
    pkg: &str,
    version: &str,
) -> (Option<String>, Option<String>) {
    let url = format!("https://registry.npmjs.org/{pkg}/{version}");
    let Ok(v) = fetch_json(&url) else {
        return (None, None);
    };
    (
        v["dist"]["integrity"].as_str().map(str::to_string),
        v["dist"]["tarball"].as_str().map(str::to_string),
    )
}

/// Resolusi rilis terbaru dari registry npm (`@opencode/cli` dist-tag latest).
fn fetch_latest_release() -> Result<ReleaseInfo, String> {
    let meta = fetch_json("https://registry.npmjs.org/@opencode/cli/latest")?;
    let version = meta["version"]
        .as_str()
        .ok_or_else(|| "Registry npm tidak mengembalikan versi".to_string())?
        .to_string();
    let (gnu_integrity, gnu_tarball) = fetch_package_meta(PKG_GNU, &version);
    let (musl_integrity, musl_tarball) = fetch_package_meta(PKG_MUSL, &version);
    Ok(ReleaseInfo {
        version,
        gnu_integrity,
        gnu_tarball,
        musl_integrity,
        musl_tarball,
    })
}

/// Status pembaruan sebagai JSON untuk UI: versi terbaru vs terpasang.
pub fn latest_json() -> Result<String, String> {
    let rel = fetch_latest_release()?;
    let installed = stored_version().or_else(version);
    let update_available = is_newer(&rel.version, installed.as_deref());
    Ok(json!({
        "latest": rel.version,
        "installed": installed,
        "updateAvailable": update_available,
    })
    .to_string())
}

fn install_inner<F: FnMut(i32, &str)>(
    release: &ReleaseInfo,
    mut progress: F,
    cancel: &AtomicBool,
) -> Result<String, String> {
    if !proot_manager::is_installed() {
        return Err("Ubuntu 24 belum dipasang. Pasang dulu lewat tab Terminal/Setelan.".to_string());
    }
    let dir = engine_dir_path()?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let archive = dir.join("opencode.tgz");
    let binary = binary_path()?;

    let pinned_fallback = |pkg: &str| -> Option<&'static str> {
        if release.version == VERSION {
            match pkg {
                PKG_GNU => Some(PINNED_GNU),
                PKG_MUSL => Some(PINNED_MUSL),
                _ => None,
            }
        } else {
            None
        }
    };
    let candidates = [
        (PKG_GNU, &release.gnu_tarball, &release.gnu_integrity),
        (PKG_MUSL, &release.musl_tarball, &release.musl_integrity),
    ];

    let mut last_err: Option<String> = None;
    let mut installed_version: Option<String> = None;
    for (pkg, tarball, integrity) in candidates {
        let url = tarball
            .clone()
            .unwrap_or_else(|| download_url(pkg, &release.version));
        // B-M7 fail-closed: tanpa integritas registry dan tanpa pinned
        // fallback, kandidat ini GAGAL — jangan unduh dengan expected=None
        // (sha512 dilewati = percaya transport saja). Jalur pinned
        // (install() pertama) selalu punya integritas hardcoded dan tidak
        // pernah sampai sini.
        let Some(expected) = integrity.as_deref().or_else(|| pinned_fallback(pkg)) else {
            last_err = Some(format!(
                "Integritas paket {pkg} tidak tersedia dari registry npm; \
                 pemasangan ditolak agar binary tidak dipasang tanpa verifikasi checksum"
            ));
            continue;
        };
        progress(0, "Mengunduh engine OpenCode…");
        if let Err(e) = download_pkg(pkg, &url, expected, &archive, cancel, &mut progress) {
            last_err = Some(e);
            if cancel.load(Ordering::SeqCst) {
                return Err("Dibatalkan".to_string());
            }
            continue;
        }
        // B-M7 + MINOR-4: JANGAN ekstrak menimpa binary yang sedang
        // dijalankan server kita sendiri (entri langsung JNI
        // opencodeInstall). Segmen probe→stop→extract dipegang ATOMIK di
        // bawah START_LOCK: tanpa itu, start lain bisa menyela antara
        // probe dan extract dan binary tertimpa di bawah server yang
        // baru jalan. Unduh/meta di atas SENGAJA di luar kunci (bisa
        // bermenit-menit). Di dalam kunci: probe == Ours → stop_inner()
        // langsung (bukan stop() publik — Mutex std tidak reentrant;
        // stop_inner tidak mengambil START_LOCK, tidak ada deadlock;
        // extract_binary hanya fs, tidak memanggil start engine). Gagal
        // stop → instalasi batal dengan Err (guard lepas saat return).
        // Foreign/Absent → binary file tidak dipakai kita, lanjut.
        // Di jalur update() server sudah distop sebelum install_inner
        // (dan update() tidak memegang kunci ini), probe Absent di sini.
        // N-1: emit progress SEBELUM mengambil START_LOCK — closure
        // progress menyeberang ke Kotlin (JniEvents); handler yang
        // re-enter secara sinkron akan deadlock pada mutex non-reentrant
        // ini, dan handler jinak pun memperpanjang masa pegang kunci.
        // Callback TIDAK BOLEH PERNAH berjalan di bawah START_LOCK.
        progress(95, "Mengekstrak engine…");
        let extract_result = {
            let _guard = lock_recover(start_lock());
            if probe_port(current_port()) == PortProbe::Ours {
                stop_inner().map_err(|e| {
                    format!(
                        "Server OpenCode masih berjalan dan gagal dimatikan sebelum ekstraksi engine: {e}"
                    )
                })?;
            }
            extract_binary(&archive, &binary)
        };
        let _ = fs::remove_file(&archive);
        if let Err(e) = extract_result {
            last_err = Some(e);
            if cancel.load(Ordering::SeqCst) {
                return Err("Dibatalkan".to_string());
            }
            continue;
        }
        // B-M7: verifikasi versi per kandidat — binary yang lolos unduh
        // tapi gagal `--version` (mis. libc tidak cocok) mencatat error
        // lalu LANJUT ke kandidat berikutnya (fallback musl/glibc),
        // bukan membatalkan semua kandidat.
        match version() {
            Some(v) => {
                installed_version = Some(v);
                break;
            }
            None => {
                last_err = Some(
                    "Binary terpasang, tapi verifikasi `--version` gagal di Ubuntu"
                        .to_string(),
                );
                if cancel.load(Ordering::SeqCst) {
                    return Err("Dibatalkan".to_string());
                }
                continue;
            }
        }
    }
    let Some(version) = installed_version else {
        return Err(last_err.unwrap_or_else(|| "Unduhan engine gagal".to_string()));
    };
    if let Ok(vf) = version_file() {
        let _ = fs::write(&vf, &version);
    }
    progress(100, "Engine siap");
    Ok(version)
}

/// Pasang engine versi pinned ([VERSION]) — dipakai instalasi pertama.
pub fn install<F: FnMut(i32, &str)>(
    progress: F,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let release = ReleaseInfo {
        version: VERSION.to_string(),
        gnu_integrity: Some(PINNED_GNU.to_string()),
        gnu_tarball: None,
        musl_integrity: Some(PINNED_MUSL.to_string()),
        musl_tarball: None,
    };
    install_inner(&release, progress, cancel)
}

/// Perbarui engine ke rilis terbaru dari registry npm lalu restart server
/// (di workspace yang terakhir dipakai) agar binary baru yang berjalan.
///
/// Catatan kunci (B-I1): fungsi ini SENGAJA tidak memegang `START_LOCK`
/// di badannya — `stop()` dan `start_for_workspace()` di bawah masing-
/// masing mengambil kunci itu sendiri. Memegangnya di sini lalu memanggil
/// keduanya akan deadlock (Mutex std tidak reentrant). Konsekuensinya
/// start/stop lain bisa menyela di jeda antar-langkah, tetapi tidak ada
/// interleave di dalam satu start/stop.
pub fn update<F: FnMut(i32, &str)>(
    progress: F,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let release = fetch_latest_release()?;
    let current = stored_version().or_else(version);
    if !is_newer(&release.version, current.as_deref()) {
        return Ok(current.unwrap_or_else(|| release.version.clone()));
    }
    // Update mematikan server: jangan lakukan di tengah turn yang
    // sedang berjalan — turn itu akan terputus tanpa peringatan.
    if !in_flight_snapshot().is_empty() {
        return Err(
            "Turn OpenCode sedang berjalan. Tunggu selesai atau hentikan turn itu dulu, baru perbarui engine."
                .to_string(),
        );
    }
    // was_running memakai healthy_on (= probe == Ours, B-C1): server asing
    // yang kebetulan menjawab 200 di port kita tidak lagi membuat update
    // mengira server kita sedang berjalan.
    let was_running = running() || healthy_on(current_port());
    // Tangkap workspace SEBELUM stop (B-M7): restart best-effort sesudah
    // instalasi gagal harus memakai bind yang sama dengan server lama.
    let launched_ws = launched_workspace();
    if was_running {
        stop()?;
    }
    let version = match install_inner(&release, progress, cancel) {
        Ok(v) => v,
        Err(orig) => {
            // B-M7: instalasi gagal tidak boleh meninggalkan engine mati
            // diam-diam — coba nyalakan lagi server lama (binary lama
            // masih utuh bila kegagalan terjadi sebelum ekstraksi; bila
            // ekstraksi kandidat gagal total, start ini yang memutuskan).
            // Error ASLI tetap yang utama; kegagalan restart hanya dicatat
            // sebagai catatan tambahan.
            if was_running {
                if let Err(re) = start_for_workspace(&launched_ws) {
                    return Err(format!(
                        "{orig} (server lama juga gagal dijalankan ulang: {re})"
                    ));
                }
            }
            return Err(orig);
        }
    };
    if was_running {
        start_for_workspace(&launched_ws)?;
    }
    Ok(version)
}

fn stored_version() -> Option<String> {
    let text = fs::read_to_string(version_file().ok()?).ok()?;
    let t = text.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

/// Apakah server masih hidup (proses belum keluar)?
pub fn running() -> bool {
    let mut guard = lock_recover(child_slot());
    let Some((child, _)) = guard.as_mut() else {
        return false;
    };
    match child.try_wait() {
        Ok(None) => true,
        Ok(Some(_)) => {
            *guard = None;
            false
        }
        Err(_) => false,
    }
}

/// Port server yang terakhir berhasil dipakai (tersimpan di settings).
/// Default 4096; naik ke port berikut bila sudah terpakai proses lain
/// (mis. server yatim dari sesi app sebelumnya, atau app Arkacode).
pub fn current_port() -> u16 {
    settings::get("opencode_port")
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|p| (1024..=65535).contains(p))
        .unwrap_or(PORT)
}

fn set_current_port(port: u16) {
    let _ = settings::set("opencode_port", &port.to_string());
}

/// Hasil probe identitas server di satu port (B-C1, padanan desktop T1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PortProbe {
    /// `/api/info` menjawab payload ServerInfo OpenCode yang valid.
    Ours,
    /// Ada layanan HTTP yang menjawab, tapi payload-nya bukan ServerInfo
    /// OpenCode (atau tidak bisa dipastikan): jangan diadopsi, jangan dibunuh.
    Foreign,
    /// Tidak ada yang menjawab di port itu.
    Absent,
}

/// Probe satu port: ambil `/api/info` (dengan auth kita seperti biasa, jalur
/// status-aware [`http_outcome_on_port`]) dan cocokkan identitasnya. Hanya
/// [`PortProbe::Ours`] yang boleh diadopsi atau dimatikan. Non-2xx berarti
/// ada layanan HTTP yang menjawab ([`HttpOutcome::Status`]) → Foreign;
/// gagal transport → Absent.
fn probe_port(port: u16) -> PortProbe {
    match http_outcome_on_port(port, "GET", "/api/info", "", 2) {
        HttpOutcome::Ok(raw) if is_opencode_info_payload(&raw) => PortProbe::Ours,
        HttpOutcome::Ok(_) => PortProbe::Foreign,
        HttpOutcome::Status(_, _) => PortProbe::Foreign,
        HttpOutcome::Transport(_) => PortProbe::Absent,
    }
}

/// Sehat *dan* teridentifikasi sebagai server OpenCode kita. HTTP 200 saja
/// tidak cukup: SPA/dev server yang menjawab 200 untuk path apa pun juga
/// harus ditolak (B-C1 — dulu ini `http_on_port(...).is_ok()`).
fn healthy_on(port: u16) -> bool {
    probe_port(port) == PortProbe::Ours
}

/// Parse JSON dan ambil bagian `data` kalau ada (server v2 membungkus hasil
/// dalam `{data: ...}`; bentuk lama langsung objek). Padanan desktop
/// `data_value` — crate ini sebelumnya belum punya helper ini.
fn data_value(raw: &str) -> Result<Value, String> {
    let v: Value =
        serde_json::from_str(raw).map_err(|e| format!("Respons server tidak valid: {e}"))?;
    if let Some(d) = v.get("data") {
        return Ok(d.clone());
    }
    Ok(v)
}

/// Validasi payload `/api/info` sebagai ServerInfo OpenCode (fungsi murni,
/// tanpa jaringan; port dari desktop). Schema ServerInfo mewajibkan
/// `version` (string non-kosong berisi digit), `pid` (integer >= 0),
/// `urls` (array string), dan `paths.tmp` (string non-kosong); gabungan
/// keempatnya adalah identitas positifnya, jadi JSON asing yang hanya
/// punya salah satunya ditolak. Pembungkus `{data: ...}` diterima lewat
/// [`data_value`].
fn is_opencode_info_payload(raw: &str) -> bool {
    if raw.trim().is_empty() {
        return false;
    }
    let Ok(v) = data_value(raw) else {
        return false;
    };
    let Some(obj) = v.as_object() else {
        return false;
    };
    let version_ok = obj
        .get("version")
        .and_then(Value::as_str)
        .map(|s| {
            let s = s.trim();
            !s.is_empty() && s.chars().any(|c| c.is_ascii_digit())
        })
        .unwrap_or(false);
    let pid_ok = obj.get("pid").and_then(Value::as_u64).is_some();
    let urls_ok = obj
        .get("urls")
        .and_then(Value::as_array)
        .map(|a| a.iter().all(Value::is_string))
        .unwrap_or(false);
    let tmp_ok = obj
        .get("paths")
        .and_then(Value::as_object)
        .and_then(|p| p.get("tmp"))
        .and_then(Value::as_str)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    version_ok && pid_ok && urls_ok && tmp_ok
}

/// Tunggu `child` keluar sampai [timeout], tidak lebih (B-M2). `None` =
/// masih hidup saat tenggat habis.
fn wait_bounded(child: &mut Child, timeout: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) | Err(_) => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(CHILD_WAIT_POLL);
            }
        }
    }
}

/// Bunuh grup proses child lalu tunggu TERBATAS. Mengembalikan `true` bila
/// child terbukti keluar sebelum tenggat.
fn kill_and_wait_bounded(child: &mut Child) -> bool {
    let pid = child.id() as i32;
    // SAFETY: child adalah leader setsid dari spawn_daemon_env
    // (pre_exec setsid) sehingga pgid == pid; child belum di-reap pada
    // semua jalur pemanggilan ini, jadi pid tidak bisa terpakai ulang
    // sebagai pgid lain antara pengambilan pid dan sinyal.
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = child.kill();
    wait_bounded(child, CHILD_WAIT_TIMEOUT).is_some()
}

/// Ambil child tersimpan (kalau ada) dari slot, dengan pemulihan poison.
fn take_child() -> Option<(Child, PathBuf)> {
    lock_recover(child_slot()).take()
}

/// Bunuh child yang tersimpan (kalau ada) dan bersihkan folder tmp-nya.
/// Mengembalikan `true` bila tidak ada child atau child terbukti keluar
/// dalam batas tunggu; `false` bila masih hidup sesudah SIGKILL + batas
/// (pemanggil di jalur stop harus melaporkannya sebagai gagal, B-M1).
fn stop_child_silent() -> bool {
    match take_child() {
        None => true,
        Some((mut child, tmp)) => {
            let gone = kill_and_wait_bounded(&mut child);
            let _ = fs::remove_dir_all(&tmp);
            gone
        }
    }
}

/// Simpan child baru ke slot. Bila slot masih berisi child lama, child
/// lama dibunuh + ditunggu berbatas dulu — tidak ada lagi penimpaan
/// diam-diam yang membocorkan server tak terlacak (B-I1).
/// Kasus patologis yang DITERIMA: child lama yang tak bisa mati sesudah
/// SIGKILL (mis. D-state) tetap ditimpa slot setelah kill dicoba +
/// ditunggu berbatas — dicoba dan dibatasi, bukan digantung selamanya.
fn store_child(child: Child, tmp: PathBuf) {
    let old = take_child();
    if let Some((mut old_child, old_tmp)) = old {
        kill_and_wait_bounded(&mut old_child);
        let _ = fs::remove_dir_all(&old_tmp);
    }
    *lock_recover(child_slot()) = Some((child, tmp));
}

/// Satu permintaan HTTP ke server lokal. Mengembalikan body teks.
pub fn http(method: &str, path: &str, body: &str, timeout_secs: u64) -> Result<String, String> {
    http_on_port(current_port(), method, path, body, timeout_secs)
}

/// Hasil mentah satu permintaan HTTP, sebelum dipetakan ke kontrak
/// `Result<String, String>` lama. Pemisahan ini yang memungkinkan
/// klasifikasi status-aware di `probe_port` (B-C1) tanpa mem-parse awalan
/// `"HTTP "` dari string error dan tanpa mengubah kontrak pemanggil
/// `http`/`http_on_port` yang sudah ada (padanan desktop).
#[derive(Clone, Debug, PartialEq, Eq)]
enum HttpOutcome {
    /// Respons 2xx dengan body teksnya.
    Ok(String),
    /// Server menjawab dengan status non-2xx: `(kode status, cuplikan body)`.
    Status(u16, String),
    /// Gagal sebelum/saat transport (password, pembuatan klien, kirim
    /// permintaan) — string-nya persis pesan lama `http_on_port`.
    Transport(String),
}

/// Format string error status persis seperti kontrak lama `http_on_port`:
/// `"HTTP {status}: {snippet}"` dengan `{status}` tampilan
/// `reqwest::StatusCode` (mis. `404 Not Found`).
fn http_status_error(status: u16, snippet: &str) -> String {
    let label = reqwest::StatusCode::from_u16(status)
        .map(|s| s.to_string())
        .unwrap_or_else(|_| status.to_string());
    format!("HTTP {label}: {snippet}")
}

fn http_outcome_on_port(
    port: u16,
    method: &str,
    path: &str,
    body: &str,
    timeout_secs: u64,
) -> HttpOutcome {
    // B-M13: method tak dikenal ditolak SEBELUM request apa pun (dulu
    // jatuh ke GET diam-diam — typo "DELET" menjadi GET berbody).
    let verb = match parse_http_method(method) {
        Ok(v) => v,
        Err(e) => return HttpOutcome::Transport(e),
    };
    let pw = match server_password() {
        Ok(pw) => pw,
        Err(e) => return HttpOutcome::Transport(e),
    };
    // Path diteruskan apa adanya: percent-encoding segmen dinamis adalah
    // milik pemanggil (Kotlin, AND-T7). Pemanggil Rust-internal hanya
    // memakai literal "/api/info" (probe_port) — tidak ada interpolasi id
    // ke path di crate ini.
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let url = format!("http://{HOST}:{port}{path}");
    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .build()
    {
        Ok(c) => c,
        Err(e) => return HttpOutcome::Transport(format!("Gagal membuat klien HTTP: {e}")),
    };
    let mut req = match verb {
        "POST" => client.post(&url),
        "PUT" => client.put(&url),
        "PATCH" => client.patch(&url),
        "DELETE" => client.delete(&url),
        _ => client.get(&url),
    };
    req = req.basic_auth("opencode", Some(pw.as_str()));
    if !body.trim().is_empty() {
        req = req
            .header("Content-Type", "application/json")
            .body(body.to_string());
    }
    let resp = match req.send() {
        Ok(r) => r,
        Err(e) => {
            return HttpOutcome::Transport(format!(
                "Server OpenCode tidak terjangkau: {e}"
            ))
        }
    };
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    if status.is_success() {
        HttpOutcome::Ok(text)
    } else {
        let snippet: String = text.chars().take(500).collect();
        HttpOutcome::Status(status.as_u16(), snippet)
    }
}

fn http_on_port(
    port: u16,
    method: &str,
    path: &str,
    body: &str,
    timeout_secs: u64,
) -> Result<String, String> {
    match http_outcome_on_port(port, method, path, body, timeout_secs) {
        HttpOutcome::Ok(text) => Ok(text),
        HttpOutcome::Status(status, snippet) => Err(http_status_error(status, &snippet)),
        HttpOutcome::Transport(e) => Err(e),
    }
}

/// Basis slug dari nama bebas: lowercase, non-alphanumeric → `-`,
/// berupa strip `-` di ujung; nama tanpa karakter valid → "custom".
/// Murni tanpa dedup (lihat [`assign_provider_slugs`]).
fn slug_base(name: &str) -> String {
    let mut base = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            base.push(c);
        } else if !base.ends_with('-') {
            base.push('-');
        }
    }
    let base = base.trim_matches('-').to_string();
    if base.is_empty() {
        "custom".to_string()
    } else {
        base
    }
}

/// Nama env untuk slug final (transformasi yang bisa menabrakkan slug
/// yang berbeda hanya oleh kapitalisasi — MINOR-3).
fn env_name_for_slug(slug: &str) -> String {
    format!("ARKA_{}_API_KEY", slug.to_uppercase().replace('-', "_"))
}

/// Penugasan slug murni per provider (S3 + MINOR-3): input `(id, base_slug)`.
/// Urutan dipertimbangkan terurut `(base_slug, provider_id)` sehingga
/// penugasan per-id IDENTIK untuk urutan list apa pun. Dedup memeriksa
/// slug final DAN nama env final (sesudah uppercase): kandidat ditolak
/// bila slug-nya sudah dipakai (builtin yang di-seed di `builtin_slugs`,
/// atau slug run ini) ATAU nama env-nya sudah dipakai run ini — suffix
/// `-2`, `-3`, … sampai keduanya bebas. Dua id yang hanya berbeda tanda
/// baca (basis sama) atau hanya berbeda kapitalisasi (slug beda, env
/// sama) selalu mendapat pasangan slug/env berbeda.
fn assign_provider_slugs(
    items: &[(String, String)],
    builtin_slugs: &HashSet<String>,
) -> HashMap<String, String> {
    let mut sorted: Vec<&(String, String)> = items.iter().collect();
    sorted.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let mut used_slug: HashSet<String> = builtin_slugs.clone();
    let mut used_env: HashSet<String> = HashSet::new();
    let mut out: HashMap<String, String> = HashMap::new();
    for (id, base) in sorted {
        let mut slug = base.clone();
        let mut n = 2;
        while used_slug.contains(&slug) || used_env.contains(&env_name_for_slug(&slug)) {
            slug = format!("{base}-{n}");
            n += 1;
        }
        used_slug.insert(slug.clone());
        used_env.insert(env_name_for_slug(&slug));
        out.insert(id.clone(), slug);
    }
    out
}

/// Basis slug provider dari id Arka: `arka-<alphanumeric id>` bila id punya
/// karakter alphanumerik, selain itu slug dari nama. Dua id yang hanya
/// berbeda tanda baca menghasilkan basis SAMA — dedup di
/// [`assign_provider_slugs`] yang membedakannya (S3).
fn provider_slug_base(id: &str, name: &str) -> String {
    let idchars: String = id.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if idchars.is_empty() {
        slug_base(name)
    } else {
        format!("arka-{idchars}")
    }
}

/// Hash FNV-1a 64-bit atas pasangan env TERURUT (kunci lalu nilai per
/// pasangan, pemisah 0xFF/0x00) — deterministik, tanpa dependensi baru.
/// Urutan input tidak berpengaruh; perubahan kunci/nilai mana pun
/// mengubah hash. Dipakai mendeteksi env basi di jalur adopsi sehat
/// (B-M4): hash spawn terakhir disimpan di settings `opencode_env_hash`.
fn env_pairs_hash(pairs: &[(String, String)]) -> String {
    let mut sorted: Vec<&(String, String)> = pairs.iter().collect();
    sorted.sort();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for (k, v) in sorted {
        feed(k.as_bytes());
        feed(&[0xFF]);
        feed(v.as_bytes());
        feed(&[0x00]);
    }
    format!("{hash:016x}")
}

/// Parse method HTTP (B-M13). Himpunan yang diterima sama persis dengan
/// match lama — GET/POST/PUT/PATCH/DELETE, tidak peka huruf besar/kecil
/// (normalisasi uppercase dipertahankan) — selain itu Err dengan pesan
/// pengguna. Mengembalikan verb kanonis uppercase.
fn parse_http_method(method: &str) -> Result<&'static str, String> {
    match method.to_ascii_uppercase().as_str() {
        "GET" => Ok("GET"),
        "POST" => Ok("POST"),
        "PUT" => Ok("PUT"),
        "PATCH" => Ok("PATCH"),
        "DELETE" => Ok("DELETE"),
        _ => Err(format!("method tidak dikenal: {method}")),
    }
}

/// String perintah serve untuk bash di proot. Hanya berisi port/host —
/// TANPA rahasia apa pun (B-I3): password server dan kunci provider
/// berjalan lewat pasangan env proses (`spawn_daemon_env`), tidak lagi
/// diinterpolasi sebagai `KEY='...' OPENCODE_SERVER_PASSWORD={pw} exec ...`
/// di dalam string yang menjadi elemen argv proot dan terbaca dari
/// `/proc/<proot-pid>/cmdline` oleh tool mana pun di guest. Fungsi murni
/// supaya uji "string perintah bebas rahasia" bisa membuktikannya.
fn build_serve_command(port: u16) -> String {
    format!(
        "exec /opt/arka/opencode serve --port {port} --hostname {HOST} \
         > /tmp/opencode-serve.log 2>&1"
    )
}

/// Pasangan env untuk proses serve: kunci provider tersinkron +
/// `OPENCODE_SERVER_PASSWORD` + `OPENCODE_DISABLE_AUTOUPDATE`, diteruskan
/// lewat `Command.env` pada spawn proot (lihat `spawn_daemon_env`).
/// SISA YANG DITERIMA: env diwarisi semua tool/MCP/LSP yang di-spawn
/// server (kelas desktop M-7) — kanal argv/cmdline yang tertutup adalah
/// yang dilaporkan B-I3.
fn serve_env_pairs(synced: &[(String, String)], pw: &str) -> Vec<(String, String)> {
    let mut envs: Vec<(String, String)> = synced.to_vec();
    envs.push(("OPENCODE_SERVER_PASSWORD".to_string(), pw.to_string()));
    envs.push(("OPENCODE_DISABLE_AUTOUPDATE".to_string(), "1".to_string()));
    envs
}

/// Strip komentar + trailing comma JSONC secara string-aware (IMPORTANT-1,
/// tanpa dependensi baru): pindai char per char dengan state in-string /
/// escape. Di LUAR string: `//…` dibuang sampai newline (newline tetap
/// dipertahankan), `/*…*/` dibuang (termasuk lintas baris), dan koma yang
/// hanya diikuti whitespace/komentar lalu `}`/`]` dibuang. Di DALAM string
/// semuanya verbatim — termasuk `//`, `/*`, dan `\"` yang di-escape.
/// Hasilnya hanya kandidat parse; pemanggil tetap memvalidasi dengan
/// `serde_json` dan hanya menerima objek.
fn strip_jsonc(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        // Di luar string.
        if c == '"' {
            in_string = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            // Komentar baris: buang sampai (tidak termasuk) newline.
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            // Komentar blok: buang sampai `*/` (atau EOF bila tak tertutup).
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }
        if c == ',' {
            // Trailing comma? Lihat char bermakna berikutnya, melewati
            // whitespace dan komentar (tetap string-aware: tanda baca di
            // dalam string tidak pernah jadi penentu di sini karena kita
            // hanya mengintip, tidak mengonsumsi, dan string berikutnya
            // dibaca normal pada iterasi utama).
            let mut j = i + 1;
            let trailing: bool = loop {
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                if j + 1 < chars.len() && chars[j] == '/' && chars[j + 1] == '/' {
                    j += 2;
                    while j < chars.len() && chars[j] != '\n' {
                        j += 1;
                    }
                    continue;
                }
                if j + 1 < chars.len() && chars[j] == '/' && chars[j + 1] == '*' {
                    j += 2;
                    while j + 1 < chars.len() && !(chars[j] == '*' && chars[j + 1] == '/') {
                        j += 1;
                    }
                    j = (j + 2).min(chars.len());
                    continue;
                }
                break j < chars.len() && (chars[j] == '}' || chars[j] == ']');
            };
            if !trailing {
                out.push(c);
            }
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.into_iter().collect()
}

/// Parse config existing: strict dulu, lalu lenient JSONC (IMPORTANT-1).
/// `Some(obj)` = config layak-merge (strict ATAU JSONC); `None` = sungguhan
/// korup/bukan objek → karantina di pemanggil. Merge ke nilai lenient lalu
/// ditulis balik sebagai strict JSON menormalkan file (komentar hilang) —
/// karantina tetap jadi jalur visibilitas untuk yang tidak ter-parse.
fn parse_config_object(raw: &str) -> Option<serde_json::Map<String, Value>> {
    let strict = serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.as_object().cloned());
    if strict.is_some() {
        return strict;
    }
    let stripped = strip_jsonc(raw);
    serde_json::from_str::<Value>(&stripped)
        .ok()
        .and_then(|v| v.as_object().cloned())
}

/// Path cadangan config korup: `opencode.json.corrupt`, lalu
/// `.corrupt-1`, `-2`, … yang belum dipakai (B-M4). `exists` diinjeksi
/// supaya pemilihan nama bisa diuji tanpa filesystem.
fn corrupt_backup_path(
    config: &std::path::Path,
    exists: &dyn Fn(&std::path::Path) -> bool,
) -> PathBuf {
    let first = config.with_extension("json.corrupt");
    if !exists(&first) {
        return first;
    }
    for n in 1.. {
        let cand = config.with_extension(format!("json.corrupt-{n}"));
        if !exists(&cand) {
            return cand;
        }
    }
    unreachable!("counter tak pernah habis")
}

/// Tulis config secara atomik (B-M4): tulis ke file temp di folder yang
/// SAMA, `sync_all`, lalu rename menimpa `opencode.json`. Crash/listrik
/// mati di tengah tulis tidak pernah meninggalkan JSON terpotong di path
/// final — paling buruk file temp yatim.
fn write_config_atomic(config: &std::path::Path, content: &str) -> Result<(), String> {
    use std::io::Write;
    let dir = config
        .parent()
        .ok_or_else(|| "Path opencode.json tidak valid".to_string())?;
    let tmp = dir.join(format!("opencode.json.tmp-{}", std::process::id()));
    let write_result = (|| -> Result<(), String> {
        let mut f = fs::File::create(&tmp).map_err(|e| e.to_string())?;
        f.write_all(content.as_bytes()).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())
    })();
    if let Err(e) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, config).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })
}

/// Kunci settings jejak karantina config terakhir (IMPORTANT-1): path
/// cadangan disimpan saat karantina terjadi agar `status_json` tetap
/// menunjukkannya sesudah restart app; dibersihkan pada sync bersih
/// berikutnya. Kosong = tidak ada karantina terakhir.
const CONFIG_QUARANTINED_KEY: &str = "opencode_config_quarantined";

/// Hasil satu sync provider (IMPORTANT-1): pasangan env untuk spawn,
/// plus path cadangan bila config lama harus dikarantina run ini.
pub struct SyncOutcome {
    pub env_pairs: Vec<(String, String)>,
    pub quarantined: Option<PathBuf>,
}

fn stored_quarantined() -> Option<String> {
    settings::get(CONFIG_QUARANTINED_KEY).filter(|s| !s.trim().is_empty())
}

/// Tulis provider dari tab Provider Arka ke config OpenCode di rootfs.
///
/// Hanya subtree `provider` yang disentuh (merge, bukan timpa). API key
/// tidak ditulis plaintext: config memakai `{env:VAR}` dan nilainya
/// disuntik sebagai env saat serve dimulai — sama seperti Arkacode.
/// Mengembalikan pasangan (env, key) untuk disuntikkan ke proses serve.
///
/// B-M4: penulisan atomik (temp + fsync + rename). IMPORTANT-1: config
/// existing yang valid JSONC (komentar `//`/`/* */`, trailing comma)
/// diterima via parse lenient dan digabung — menulis balik sebagai
/// strict JSON MENORMALKAN file (komentar pengguna hilang; itu harga
/// normalisasi, karantina di bawah adalah jalur visibilitasnya). Hanya
/// bila strict DAN lenient sama-sama gagal: file dipindahkan ke cadangan
/// `opencode.json.corrupt[-N]` PERTAMA (tidak pernah dihapus), path
/// cadangan dicatat di outcome + settings, lalu config baru dari kosong.
/// Error IO/serialize sesungguhnya tetap `Err`.
pub fn sync_providers() -> Result<SyncOutcome, String> {
    if !proot_manager::is_installed() {
        return Err("Ubuntu 24 belum dipasang".to_string());
    }
    let providers = arka_core::provider::list()?;
    let config = paths::rootfs()?.join("root/.config/opencode/opencode.json");
    let mut quarantined: Option<PathBuf> = None;
    let mut root: serde_json::Map<String, serde_json::Value> = match fs::read_to_string(&config) {
        Ok(raw) if !raw.trim().is_empty() => match parse_config_object(&raw) {
            Some(obj) => obj,
            None => {
                // Karantina dulu, baru tulis baru: config pengguna yang
                // tidak ter-parse dengan cara apa pun tidak pernah
                // dihapus diam-diam (B-M4/IMPORTANT-1).
                let backup = corrupt_backup_path(&config, &|p: &std::path::Path| p.exists());
                fs::rename(&config, &backup).map_err(|e| {
                    format!(
                        "opencode.json rusak dan gagal dipindahkan ke cadangan {}: {e}",
                        backup.display()
                    )
                })?;
                let _ = settings::set(CONFIG_QUARANTINED_KEY, &backup.to_string_lossy());
                quarantined = Some(backup);
                serde_json::Map::new()
            }
        },
        _ => serde_json::Map::new(),
    };
    let mut prov_map: serde_json::Map<String, serde_json::Value> = root
        .get("provider")
        .and_then(serde_json::Value::as_object)
        .cloned()
        .unwrap_or_default();
    // S3 + MINOR-3: penugasan slug per provider id terurut (base, id)
    // lewat assign_provider_slugs — bukan kunci prov_map lama (kalau
    // tidak, slug sync ulang drift -2, -3, … setiap start).
    let builtin_slugs: HashSet<String> = [
        "opencode", "openai", "anthropic", "google", "groq", "openrouter", "mistral",
        "deepseek", "xai",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let slug_items: Vec<(String, String)> = providers
        .iter()
        .filter(|p| !p.base_url.trim().is_empty())
        .map(|p| (p.id.clone(), provider_slug_base(&p.id, &p.name)))
        .collect();
    let slug_by_id = assign_provider_slugs(&slug_items, &builtin_slugs);

    let mut env_pairs: Vec<(String, String)> = Vec::new();
    for p in &providers {
        if p.base_url.trim().is_empty() {
            continue;
        }
        let slug = slug_by_id
            .get(&p.id)
            .cloned()
            .unwrap_or_else(|| provider_slug_base(&p.id, &p.name));
        let env_name = env_name_for_slug(&slug);
        let mut models = serde_json::Map::new();
        for m in p.models.iter().chain(std::iter::once(&p.model)) {
            let m = m.trim();
            if !m.is_empty() && !models.contains_key(m) {
                models.insert(m.to_string(), json!({ "name": m }));
            }
        }
        let mut opts = serde_json::Map::new();
        opts.insert("baseURL".to_string(), json!(p.base_url.trim()));
        if !p.api_key.trim().is_empty() {
            opts.insert("apiKey".to_string(), json!(format!("{{env:{env_name}}}")));
            env_pairs.push((env_name, p.api_key.clone()));
        }
        let npm = if p.kind == "anthropic" {
            "@ai-sdk/anthropic"
        } else {
            "@ai-sdk/openai-compatible"
        };
        prov_map.insert(
            slug,
            json!({
                "npm": npm,
                "name": p.name,
                "options": serde_json::Value::Object(opts),
                "models": serde_json::Value::Object(models),
            }),
        );
    }

    root.entry("$schema".to_string())
        .or_insert_with(|| json!("https://opencode.ai/config.json"));
    root.insert("provider".to_string(), serde_json::Value::Object(prov_map));
    if let Some(parent) = config.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let pretty = serde_json::to_string_pretty(&serde_json::Value::Object(root))
        .map_err(|e| e.to_string())?;
    write_config_atomic(&config, &format!("{pretty}\n"))?;
    if quarantined.is_none() {
        // Sync bersih: jejak karantina lama tidak lagi relevan.
        let _ = settings::set(CONFIG_QUARANTINED_KEY, "");
    }
    Ok(SyncOutcome {
        env_pairs,
        quarantined,
    })
}

/// Workspace host yang terakhir dipakai meluncurkan server ("" = global).
/// Disimpan supaya start berikutnya bisa tahu apakah server yatim yang
/// diadopsi berjalan di bind yang benar untuk sesi aktif.
pub fn launched_workspace() -> String {
    settings::get("opencode_workspace").unwrap_or_default()
}

fn set_launched_workspace(ws: &str) {
    let _ = settings::set("opencode_workspace", ws);
}

/// Nyalakan `opencode serve` di workspace global.
pub fn start() -> Result<String, String> {
    let _guard = lock_recover(start_lock());
    start_inner("", None)
}

/// Nyalakan di workspace sesi Arka tertentu ("" = global). Kalau server yang
/// sehat sedang berjalan di workspace lain, ia di-restart dengan bind baru
/// supaya folder yang dilihat OpenCode sama dengan sesi Arka aktif —
/// kecuali restart itu ditolak registry turn (B-I2). Pemanggil luar (JNI
/// `opencodeStart`) tidak punya identitas turn, jadi berjalan dengan
/// `caller = None`: turn apa pun yang terdaftar menghalangi restart-nya.
pub fn start_for_workspace(workspace: &str) -> Result<String, String> {
    start_for_workspace_as(None, workspace)
}

/// Seperti [`start_for_workspace`], tetapi dengan identitas sesi pemanggil
/// (`Some`). JNI `opencodeStart` memakai `None` (lihat di atas); jalur
/// bertanda turn memakai `Some` supaya turn pemanggil sendiri tidak
/// menghalangi start-nya sendiri.
pub fn start_for_workspace_as(caller: Option<&str>, workspace: &str) -> Result<String, String> {
    let _guard = lock_recover(start_lock());
    start_inner(workspace.trim(), caller)
}

/// Tenggat cold-start kandidat pertama (port pilihan). Proot + opencode
/// dingin di perangkat low-end mudah lewat 10 dtk; kandidat pertama yang
/// sehat-tapi-lambat tidak boleh dibunuh lalu dicoba ulang percuma
/// (B-M8). Kandidat berikutnya cukup 10 dtk.
const COLD_START_FIRST_SECS: u64 = 30;
/// Tenggat cold-start kandidat sesudah port pertama (B-M8).
const COLD_START_NEXT_SECS: u64 = 10;

/// Hash env spawn terakhir yang berhasil (B-M4), disimpan di settings.
fn stored_env_hash() -> Option<String> {
    settings::get("opencode_env_hash").filter(|s| !s.trim().is_empty())
}

fn set_stored_env_hash(hash: &str) {
    let _ = settings::set("opencode_env_hash", hash);
}

/// Badan start tanpa pengambilan kunci: pemanggil WAJIB sudah memegang
/// `START_LOCK` (semua entri publik di atas). Dilarang memanggil
/// `start`/`stop` publik dari sini (deadlock) — cabang adopsi memanggil
/// [`stop_inner`] langsung.
///
/// Catatan pembatalan (B-M8): start TIDAK bisa dibatalkan kooperatif —
/// tidak ada token cancel di jalur ini. Stop yang ditekan selama start
/// berserialisasi di belakang `START_LOCK` (AND-T1): ia hanya berlaku
/// sesudah start selesai atau gagal, tidak pernah menyela loop kandidat.
/// Catatan hasil untuk string sukses start bila config lama dikarantina
/// run ini (IMPORTANT-1): kosong bila tidak ada karantina.
fn quarantine_note(q: &Option<PathBuf>) -> String {
    match q {
        Some(p) => format!(
            "; config lama yang tidak terbaca dipindahkan ke {}",
            p.display()
        ),
        None => String::new(),
    }
}

fn start_inner(desired_ws: &str, caller: Option<&str>) -> Result<String, String> {
    let mut prefetched: Option<SyncOutcome> = None;
    // Server dari sesi app sebelumnya bisa masih hidup sebagai proses yatim
    // (spawn_daemon sengaja tanpa --kill-on-exit). Kalau sehat dengan
    // password kita DAN workspace-nya sama, adopsi saja — jangan spawn
    // kedua yang gagal "port in use".
    if healthy_on(current_port()) {
        if desired_ws == launched_workspace() {
            // B-M4: adopsi sehat workspace-sama kini memeriksa env usai.
            // Sync config tetap dijalankan (file ditulis atomik; server
            // yang jalan membaca ulang config per kebutuhan), lalu hash
            // env yang DIINGINKAN dibandingkan dengan hash spawn terakhir.
            // MINOR-1: kegagalan sync di cabang adopsi TIDAK menggagalkan
            // start — server sehat sudah berjalan; adopsi tetap dilakukan,
            // hash tidak diperbarui (dicoba lagi pada start berikutnya),
            // dan kegagalan dilaporkan di string hasil. Jalur spawn di
            // bawah tetap mempropagasikan Err sync.
            let outcome = match sync_providers() {
                Ok(o) => o,
                Err(e) => {
                    return Ok(format!(
                        "Server sudah berjalan di port {} (sinkronisasi provider gagal: \
                         {e}; konfigurasi lama masih dipakai; dicoba lagi pada start berikut)",
                        current_port()
                    ));
                }
            };
            let q_note = quarantine_note(&outcome.quarantined);
            let pw = server_password()?;
            let desired_hash = env_pairs_hash(&serve_env_pairs(&outcome.env_pairs, &pw));
            if stored_env_hash().as_deref() == Some(desired_hash.as_str()) {
                return Ok(format!(
                    "Server sudah berjalan di port {}{q_note}",
                    current_port()
                ));
            }
            // Env basi (kunci/password berubah sejak spawn, atau belum
            // ada hash tersimpan dari spawn sebelum B-M4). Bila restart
            // ditolak registry, adopsi tetap dilakukan dan kebasian
            // dilaporkan di hasil — kunci lama dipakai sampai restart.
            if restart_blocked_by(&in_flight_snapshot(), caller) {
                return Ok(format!(
                    "Server sudah berjalan di port {} (kunci provider berubah; \
                     server masih memakai kunci lama sampai restart){q_note}",
                    current_port()
                ));
            }
            // Diperlakukan sebagai restart mismatch: mesin yang sama
            // dengan cabang beda-workspace (gate registry SUDAH lewat),
            // stop_inner langsung karena START_LOCK sudah dipegang.
            stop_inner()?;
            prefetched = Some(outcome);
        } else {
            // Cabang restart server sehat beda workspace (B-I2): tolak
            // bila ada turn terdaftar selain milik pemanggil, supaya
            // restart tidak mematikan server di bawah turn sesi lain.
            if restart_blocked_by(&in_flight_snapshot(), caller) {
                return Err(restart_refusal_error());
            }
            // Sudah memegang START_LOCK: panggil stop_inner langsung,
            // JANGAN stop() publik (deadlock — Mutex std tidak reentrant).
            stop_inner()?;
        }
    }
    // Probe identitas di atas bisa gagal sesaat (timeout di bawah beban
    // task) padahal child kita masih hidup melayani turn terdaftar.
    // Tanpa penjaga ini loop kandidat di bawah membunuh child tanpa
    // syarat (`stop_child_silent` per kandidat) — server mati di tengah
    // task setiap kali start dipanggil jalur lain (kirim sesi lain).
    // Tolak restart-nya; server yang hidup tidak disentuh.
    if live_child_protected_by_turns(&in_flight_snapshot(), caller, running()) {
        return Err(restart_refusal_error());
    }
    if !is_installed() {
        return Err("Engine belum terpasang. Pasang dulu lewat Setelan → OpenCode.".to_string());
    }
    if !proot_manager::is_installed() {
        return Err("Ubuntu 24 belum dipasang.".to_string());
    }
    // Sinkronkan provider dari tab Provider Arka ke config OpenCode,
    // lalu suntik kuncinya sebagai env ke proses serve. B-M4: error sync
    // kini DIPROPAGASIKAN sebagai Err start (dulu unwrap_or_default —
    // server jalan dengan provider basi tanpa laporan). Config korup
    // sudah dikarantina+ditulis ulang oleh sync_providers sendiri;
    // yang tersisa hanyalah kegagalan IO/serialize sungguhan.
    let outcome = match prefetched {
        Some(o) => o,
        None => sync_providers().map_err(|e| format!("Sinkronisasi provider gagal: {e}"))?,
    };
    let q_note = quarantine_note(&outcome.quarantined);
    let env_pairs = outcome.env_pairs;
    let synced = env_pairs.len();
    // B-I3: kunci + password TIDAK lagi dibangun menjadi string exports
    // di dalam perintah bash; mereka berjalan sebagai pasangan env proses
    // (serve_env_pairs → spawn_daemon_env → Command.env).
    let pw = server_password()?;
    let ws_path: Option<PathBuf> = if desired_ws.is_empty() {
        None
    } else {
        let p = PathBuf::from(desired_ws);
        // B-M8: gagal membuat folder workspace adalah Err dengan konteks
        // path, bukan spawn ke bind yang tidak ada lalu dilaporkan
        // seolah kegagalan port.
        fs::create_dir_all(&p).map_err(|e| {
            format!("Gagal membuat folder workspace {}: {e}", p.display())
        })?;
        Some(p)
    };
    let preferred = current_port();
    let mut candidates: Vec<u16> = vec![preferred];
    for p in [PORT, 4097, 4098, 4099, 4100] {
        if !candidates.contains(&p) {
            candidates.push(p);
        }
    }
    let mut last_log = String::new();
    let mut first_spawn_err: Option<String> = None;
    for (idx, port) in candidates.into_iter().enumerate() {
        stop_child_silent();
        let cmd = build_serve_command(port);
        let envs = serve_env_pairs(&env_pairs, &pw);
        let env_hash = env_pairs_hash(&envs);
        // B-M8: error spawn satu kandidat dicatat lalu LANJUT ke kandidat
        // berikutnya, bukan membatalkan sisa port percobaan.
        let (child, tmp) = match proot_manager::spawn_daemon_env(&cmd, ws_path.as_deref(), &envs) {
            Ok(v) => v,
            Err(e) => {
                if first_spawn_err.is_none() {
                    first_spawn_err = Some(e);
                }
                continue;
            }
        };
        // store_child: child lama (bila ada) dibunuh+ditunggu dulu, tidak
        // pernah ditimpa diam-diam; tidak ada lagi jalur lock-error yang
        // membuang child yang baru saja di-spawn tanpa penyimpanan (B-I1).
        store_child(child, tmp);
        let wait_secs = if idx == 0 {
            COLD_START_FIRST_SECS
        } else {
            COLD_START_NEXT_SECS
        };
        let deadline = Instant::now() + Duration::from_secs(wait_secs);
        loop {
            // Sukses hanya bila sehat TERIDENTIFIKASI (healthy_on) DAN
            // child yang baru di-spawn ini yang masih hidup (running()
            // dicek SETELAH healthy_on, urutan B-C1): server asing di port
            // itu tidak boleh diklaim sebagai server kita di workspace
            // tujuan hanya karena menjawab 200.
            if healthy_on(port) && running() {
                set_current_port(port);
                set_launched_workspace(desired_ws);
                // B-M4: catat hash env spawn sukses untuk deteksi adopsi basi.
                set_stored_env_hash(&env_hash);
                return Ok(format!(
                    "Server berjalan di port {port} ({synced} provider disinkronkan){q_note}"
                ));
            }
            if !running() {
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        last_log = log_tail(400);
        stop_child_silent();
    }
    let mut msg = format!(
        "Server gagal start di semua port percobaan. Log terakhir:\n{last_log}"
    );
    if let Some(e) = first_spawn_err {
        msg.push_str(&format!("\nError spawn pertama: {e}"));
    }
    Err(msg)
}

/// Matikan server (bunuh seluruh grup prosesnya).
///
/// Mengambil `START_LOCK` lebih dulu supaya atomik terhadap `start_inner`
/// (B-I1): Stop yang ditekan selama startup hanya berlaku sesudah start
/// selesai (atau sebelumnya), tidak lagi disela loop kandidat yang lalu
/// menyalakan port berikutnya. Pemanggil internal yang sudah memegang
/// kunci (`start_inner`) memanggil [`stop_inner`] langsung.
pub fn stop() -> Result<String, String> {
    let _guard = lock_recover(start_lock());
    stop_inner()
}

/// Script fallback pembunuhan yatim via scan `/proc` guest (S1): untuk
/// tiap pid, cmdline di-`tr` NUL→spasi dulu (cmdline kernel berformat
/// NUL-separated, jadi pola berspasi "opencode serve --port N" hanya
/// cocok sesudah translasi itu), cocok → `kill <pid>`. Dua pid
/// DIKECUALIKAN (MINOR-6): shell script ini sendiri (`$$`) dan induknya
/// (`$PPID`) — keduanya memuat pola script di cmdline-nya. `$PPID` di
/// bash guest adalah pid proses proot host: `proot_argv_in` mengakhiri
/// argv dengan `/bin/bash -lc <command>` dan `spawn_proot_in` men-spawn
/// proot sebagai child langsung, jadi bash adalah tracee proot dan
/// `$PPID`-nya pid proot di namespace pid yang sama (guest /proc adalah
/// bind /proc host). Tanpa eksklusi PPID, scan akan membunuh proot yang
/// menjalankan scan itu sendiri. Diakhiri `true` agar exit code akhir
/// selalu 0 (hasil per-pid adalah verifikasi probe di pemanggil).
fn proc_scan_kill_script(port: u16) -> String {
    format!(
        "for d in /proc/[0-9]*; do \
           pid=${{d#/proc/}}; \
           if [ \"$pid\" != \"$$\" ] && [ \"$pid\" != \"$PPID\" ] && tr '\\0' ' ' < \"$d/cmdline\" 2>/dev/null | grep -q \"opencode serve --port {port}\"; then \
             kill \"$pid\" 2>/dev/null || true; \
           fi; \
         done; true"
    )
}

/// Badan [`stop`] tanpa pengambilan kunci: pemanggil wajib sudah memegang
/// `START_LOCK` (publik `stop()`, atau `start_inner`).
fn stop_inner() -> Result<String, String> {
    if running() {
        // B-M1: jalur-owned diverifikasi — child harus terbukti
        // keluar dalam batas tunggu berbatas, bukan Ok tanpa syarat.
        let gone = stop_child_silent();
        if !gone || running() {
            return Err(
                "Server masih berjalan setelah dicoba dimatikan".to_string()
            );
        }
        return Ok("Server dimatikan".to_string());
    }
    // Tidak ada child milik proses ini (mis. app baru dibuka): hanya server
    // yatim yang TERIDENTIFIKASI sebagai milik kita (probe == Ours) yang
    // boleh dibunuh lewat guest. Listener asing dibiarkan dan dilaporkan
    // apa adanya (B-C1) — tidak ada lagi pkill membabi-buta atas dasar
    // "ada yang menjawab 200 di port itu".
    let port = current_port();
    match probe_port(port) {
        PortProbe::Ours => {
            let cancel = AtomicBool::new(false);
            // MINOR-6: SATU deadline verifikasi dipersenjatai SEBELUM
            // percobaan pkill — dipakai semua loop verifikasi di cabang
            // ini (tidak ada deadline kedua sesudah scan).
            let deadline = Instant::now() + Duration::from_secs(5);
            let pkill_result = proot_manager::run_capture(
                &format!("pkill -f '[o]pencode serve --port {port}' 2>/dev/null"),
                &cancel,
                &mut |_| {},
                Some(Duration::from_secs(15)),
            );
            // S1: pkill bisa tidak ada di guest (procps tidak dijamin
            // terpasang; exit 127). Hasilnya kini ditangkap apa adanya
            // (tanpa `; true` yang menyembunyikan kegagalan). Non-sukses /
            // Err → fallback scan
            // /proc SEGERA; sukses tapi tak membunuh → fallback dipicu
            // tenggat verifikasi di bawah. Satu deadline verifikasi TOTAL.
            let mut scan_done = false;
            let pkill_failed = !matches!(pkill_result, Ok((0, _)));
            if pkill_failed {
                let _ = proot_manager::run_capture(
                    &proc_scan_kill_script(port),
                    &cancel,
                    &mut |_| {},
                    Some(Duration::from_secs(15)),
                );
                scan_done = true;
            }
            // B-M1: verifikasi sesudah pembunuhan — beri waktu mati, lalu
            // laporkan gagal bila masih teridentifikasi sebagai ours.
            // (deadline sudah dipersenjatai sebelum pkill, MINOR-6.)
            loop {
                if probe_port(port) != PortProbe::Ours {
                    return Ok("Server dimatikan".to_string());
                }
                if Instant::now() >= deadline {
                    if scan_done {
                        return Err(format!(
                            "Server OpenCode di port {port} masih berjalan setelah dicoba dimatikan"
                        ));
                    }
                    // Masih Ours sesudah tenggat verifikasi (pkill exit 0
                    // tapi tak kena): fallback scan, lalu probe ulang
                    // sekali — deadline yang sama, tanpa loop kedua.
                    let _ = proot_manager::run_capture(
                        &proc_scan_kill_script(port),
                        &cancel,
                        &mut |_| {},
                        Some(Duration::from_secs(15)),
                    );
                    scan_done = true;
                    continue;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        PortProbe::Foreign => Err(format!(
            "Port {port} dipakai proses lain (bukan server OpenCode Arka yang teridentifikasi), jadi tidak dimatikan"
        )),
        PortProbe::Absent => Ok("Server memang tidak berjalan".to_string()),
    }
}

/// Status engine sebagai JSON untuk UI.
pub fn status_json() -> String {
    // Sehat dicek walau child tidak tercatat: server yatim dari sesi
    // sebelumnya tetap status "berjalan" selama teridentifikasi sebagai
    // ServerInfo OpenCode kita (probe == Ours via healthy_on, B-C1).
    let healthy = healthy_on(current_port());
    let run = running() || healthy;
    json!({
        "installed": is_installed(),
        "running": run,
        "healthy": healthy,
        "version": stored_version(),
        "port": current_port(),
        "workspace": launched_workspace(),
        // Jejak karantina config terakhir (IMPORTANT-1), persisten
        // lintas restart app sampai sync bersih berikutnya.
        "config_quarantined": stored_quarantined(),
        "logTail": log_tail(2000),
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::{
        assign_provider_slugs, build_serve_command, classify_stored_pw, corrupt_backup_path,
        env_name_for_slug, env_pairs_hash, is_opencode_info_payload, parse_config_object,
        parse_http_method, pick_log_candidate, proc_scan_kill_script, provider_slug_base,
        live_child_protected_by_turns, read_log_tail, resolve_unprotected, restart_blocked_by,
        serve_env_pairs,
        serve_log_host_path, strip_jsonc, StoredPw,
    };
    use std::collections::HashSet;

    #[test]
    fn info_opencode_valid_diterima() {
        // Bentuk ServerInfo /api/info: version + pid + urls + paths.tmp,
        // telanjang maupun dibungkus {data: ...} ala server v2.
        let raw = r#"{"version":"2.0.31","pid":1234,"hostname":"localhost","urls":["http://127.0.0.1:4096"],"paths":{"tmp":"/data/data/x/files/rootfs/tmp"}}"#;
        assert!(is_opencode_info_payload(raw));
        let wrapped = r#"{"data":{"version":"2.0.31","pid":1234,"urls":["http://127.0.0.1:4096"],"paths":{"tmp":"/tmp"}}}"#;
        assert!(is_opencode_info_payload(wrapped));
    }

    #[test]
    fn info_html_ditolak() {
        // SPA/dev server fallback: 200 berbody HTML, walau teksnya menyebut
        // opencode, bukan identitas ServerInfo.
        let raw = "<!DOCTYPE html><html><head><title>opencode</title></head><body><div id=\"root\"></div></body></html>";
        assert!(!is_opencode_info_payload(raw));
    }

    #[test]
    fn info_json_asing_ditolak() {
        // JSON yang tidak lengkap sebagai ServerInfo tidak boleh lolos
        // hanya karena punya satu field yang mirip.
        assert!(!is_opencode_info_payload(r#"{"status":"ok"}"#));
        assert!(!is_opencode_info_payload(r#"{"version":"2.0.31"}"#));
        assert!(!is_opencode_info_payload(
            r#"{"version":"2.0.31","pid":"1234","urls":["http://127.0.0.1:4096"],"paths":{"tmp":"/tmp"}}"#
        ));
        assert!(!is_opencode_info_payload(
            r#"{"version":"2.0.31","pid":1234,"urls":["http://127.0.0.1:4096"],"paths":{"home":"/tmp"}}"#
        ));
    }

    #[test]
    fn info_kosong_ditolak() {
        assert!(!is_opencode_info_payload(""));
        assert!(!is_opencode_info_payload("   "));
        assert!(!is_opencode_info_payload("{}"));
        assert!(!is_opencode_info_payload("[]"));
        assert!(!is_opencode_info_payload("null"));
    }

    #[test]
    fn tabel_predikat_restart() {
        // Tabel keputusan B-I2: restart beda workspace hanya ditolak bila
        // ada turn terdaftar selain milik pemanggil.
        let set = |ids: &[&str]| -> HashSet<String> {
            ids.iter().map(|i| i.to_string()).collect()
        };
        // Registry kosong: tidak pernah ditolak, pemanggil mana pun.
        assert!(!restart_blocked_by(&set(&[]), None));
        assert!(!restart_blocked_by(&set(&[]), Some("sesi-a")));
        // Hanya diri sendiri terdaftar: tidak ditolak.
        assert!(!restart_blocked_by(&set(&["sesi-a"]), Some("sesi-a")));
        // Hanya sesi lain: ditolak.
        assert!(restart_blocked_by(&set(&["sesi-a"]), Some("sesi-b")));
        // Diri sendiri + sesi lain: ditolak (sesi lain yang menentukan).
        assert!(restart_blocked_by(&set(&["sesi-a", "sesi-b"]), Some("sesi-a")));
        assert!(restart_blocked_by(&set(&["sesi-a", "sesi-b"]), Some("sesi-b")));
        // Caller None (JNI opencodeStart): turn apa pun menghalangi.
        assert!(restart_blocked_by(&set(&["sesi-a"]), None));
        assert!(restart_blocked_by(&set(&["sesi-a", "sesi-b"]), None));
    }

    #[test]
    fn child_hidup_dilindungi_turn_lain_saat_probe_gagal() {
        // Regresi: probe identitas yang gagal sesaat membuat start_inner
        // melewati cabang adopsi lalu loop kandidat membunuh child yang
        // sedang melayani task. Child hidup + turn lain terdaftar harus
        // dilindungi (start ditolak, server tidak disentuh).
        let set = |ids: &[&str]| -> HashSet<String> {
            ids.iter().map(|i| i.to_string()).collect()
        };
        // Child hidup, turn sesi lain jalan, pemanggil JNI tanpa turn:
        // dilindungi.
        assert!(live_child_protected_by_turns(&set(&["sesi-a"]), None, true));
        // Child hidup, turn hanya milik pemanggil (Begin sesudah ensure,
        // belum prompt): respawn aman, tidak dilindungi.
        assert!(!live_child_protected_by_turns(
            &set(&["sesi-a"]),
            Some("sesi-a"),
            true
        ));
        // Child mati: tidak ada yang dilindungi (spawn baru jalan terus).
        assert!(!live_child_protected_by_turns(
            &set(&["sesi-a"]),
            None,
            false
        ));
        // Registry kosong: tidak dilindungi.
        assert!(!live_child_protected_by_turns(&set(&[]), None, true));
    }

    #[test]
    fn perintah_serve_tanpa_rahasia() {
        // B-I3: string perintah bash tidak boleh memuat kunci/password
        // dalam bentuk apa pun; keduanya hanya boleh hidup di pasangan env.
        let pw = "rahasia-password-xyz";
        let key = "rahasia-kunci-abc";
        let cmd = build_serve_command(4096);
        assert!(cmd.contains("exec /opt/arka/opencode serve --port 4096"));
        assert!(!cmd.contains(pw));
        assert!(!cmd.contains(key));
        assert!(!cmd.contains("OPENCODE_SERVER_PASSWORD"));
        assert!(!cmd.contains("API_KEY"));

        let pairs = serve_env_pairs(
            &[("ARKA_ANTHROPIC_API_KEY".to_string(), key.to_string())],
            pw,
        );
        assert!(pairs.contains(&("ARKA_ANTHROPIC_API_KEY".to_string(), key.to_string())));
        assert!(pairs.contains(&("OPENCODE_SERVER_PASSWORD".to_string(), pw.to_string())));
        assert!(pairs.contains(&("OPENCODE_DISABLE_AUTOUPDATE".to_string(), "1".to_string())));
    }

    #[test]
    fn slug_tabrakan_tanda_baca_dibedakan() {
        // S3: dua id yang hanya berbeda tanda baca punya basis sama;
        // penugasan memberi slug + env name berbeda. MINOR-3: urutan list
        // input TIDAK berpengaruh pada penugasan per provider id.
        let builtins: HashSet<String> = ["openai".to_string()].into_iter().collect();
        let items = vec![
            ("ab-c".to_string(), provider_slug_base("ab-c", "Provider A")),
            ("ab_c".to_string(), provider_slug_base("ab_c", "Provider B")),
        ];
        let forward = assign_provider_slugs(&items, &builtins);
        let mut reversed = items.clone();
        reversed.reverse();
        let backward = assign_provider_slugs(&reversed, &builtins);
        assert_eq!(forward, backward, "urutan list tidak boleh mengubah penugasan");
        assert_eq!(forward["ab-c"], "arka-abc");
        assert_eq!(forward["ab_c"], "arka-abc-2");
        assert_ne!(
            env_name_for_slug(&forward["ab-c"]),
            env_name_for_slug(&forward["ab_c"])
        );
        // Id tanpa alphanumerik jatuh ke slug nama.
        assert_eq!(provider_slug_base("---", "My Provider!"), "my-provider");
    }

    #[test]
    fn slug_beda_kapital_mendapat_env_berbeda() {
        // MINOR-3: id yang hanya berbeda kapitalisasi menghasilkan slug
        // berbeda TAPI env name sama persis sesudah uppercase — dedup
        // memeriksa env name final sehingga keduanya tetap terpisah.
        let builtins: HashSet<String> = HashSet::new();
        let items = vec![
            ("AbC".to_string(), provider_slug_base("AbC", "Satu")),
            ("abc".to_string(), provider_slug_base("abc", "Dua")),
        ];
        let assigned = assign_provider_slugs(&items, &builtins);
        assert_eq!(assigned["AbC"], "arka-AbC");
        assert_eq!(
            assigned["abc"], "arka-abc-2",
            "env ARKA_ABC_API_KEY sudah dipakai arka-AbC"
        );
        assert_ne!(
            env_name_for_slug(&assigned["AbC"]),
            env_name_for_slug(&assigned["abc"])
        );
    }

    #[test]
    fn env_hash_stabil_dan_sensitif() {
        // B-M4: urutan pasangan tidak berpengaruh (diurutkan internal),
        // perubahan nilai/kunci berpengaruh, himpunan kosong stabil.
        let p = |k: &str, v: &str| (k.to_string(), v.to_string());
        let a = vec![p("B", "2"), p("A", "1")];
        let b = vec![p("A", "1"), p("B", "2")];
        assert_eq!(env_pairs_hash(&a), env_pairs_hash(&b));
        assert_ne!(env_pairs_hash(&a), env_pairs_hash(&[p("A", "1"), p("B", "3")]));
        assert_ne!(env_pairs_hash(&a), env_pairs_hash(&[p("A", "1")]));
        assert_eq!(env_pairs_hash(&[]), env_pairs_hash(&[]));
        assert_ne!(env_pairs_hash(&[]), env_pairs_hash(&a));
    }

    #[test]
    fn log_tail_jendela_terbatas() {
        // B-M6: file >64 KB — hanya ekor yang kembali, kepala file tidak
        // ikut terbaca ke hasil; file kecil kembali utuh.
        let dir = std::env::temp_dir().join(format!("arka-logtail-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("buat folder uji");
        let big = dir.join("big.log");
        let content = format!("HEADMARKER{}", "a".repeat(70_000)) + "TAILXYZ";
        std::fs::write(&big, &content).expect("tulis log uji");
        let tail = read_log_tail(&big, 2000);
        assert_eq!(tail.chars().count(), 2000);
        assert!(tail.ends_with("TAILXYZ"), "ekor harus di akhir: {tail:.40}…");
        assert!(!tail.contains("HEADMARKER"));
        let small = dir.join("small.log");
        std::fs::write(&small, "baris pendek\n").expect("tulis log kecil");
        assert_eq!(read_log_tail(&small, 2000), "baris pendek\n");
        assert_eq!(read_log_tail(&dir.join("tidak-ada.log"), 2000), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_log_serve_guest_tmp_vs_virgl() {
        // B-M6: sesuai bind /tmp di proot_argv_in — VirGL aktif berarti
        // file host ada di folder virgl tmp, bukan rootfs/tmp.
        let rootfs = std::path::Path::new("/data/rootfs");
        let virgl = std::path::Path::new("/data/virgl/tmp");
        assert_eq!(
            serve_log_host_path(rootfs, virgl, true),
            std::path::Path::new("/data/virgl/tmp/opencode-serve.log")
        );
        assert_eq!(
            serve_log_host_path(rootfs, virgl, false),
            std::path::Path::new("/data/rootfs/tmp/opencode-serve.log")
        );
    }

    #[test]
    fn method_tak_dikenal_ditolak() {
        // B-M13: himpunan diterima = verb lama (case-insensitive);
        // sisanya Err "method tidak dikenal", bukan GET diam-diam.
        for (input, expect) in [
            ("GET", "GET"),
            ("get", "GET"),
            ("Post", "POST"),
            ("PUT", "PUT"),
            ("PATCH", "PATCH"),
            ("delete", "DELETE"),
        ] {
            assert_eq!(parse_http_method(input), Ok(expect), "{input}");
        }
        for bad in ["DELET", "", "FETCH", "GETS"] {
            assert_eq!(
                parse_http_method(bad),
                Err(format!("method tidak dikenal: {bad}")),
                "{bad}"
            );
        }
    }

    #[test]
    fn klasifikasi_password_tersimpan() {
        // B-M3: tabel keputusan baca password tanpa store/DB nyata.
        assert_eq!(classify_stored_pw(None, false), StoredPw::Empty);
        assert_eq!(classify_stored_pw(Some(""), false), StoredPw::Empty);
        assert_eq!(classify_stored_pw(Some("   "), true), StoredPw::Empty);
        assert_eq!(
            classify_stored_pw(Some("pw-lama"), false),
            StoredPw::Plain("pw-lama".to_string())
        );
        assert_eq!(
            classify_stored_pw(Some("enc:v1:xyz"), true),
            StoredPw::Protected("enc:v1:xyz".to_string())
        );
        // Flag protected yang otoritatif: tanpa prefix store nilai
        // ciphertext diperlakukan sebagai plaintext lama apa adanya.
        assert_eq!(
            classify_stored_pw(Some("enc:v1:xyz"), false),
            StoredPw::Plain("enc:v1:xyz".to_string())
        );
    }

    #[test]
    fn path_cadangan_config_korup_unik() {
        // B-M4: cadangan pertama .corrupt, berikutnya -1, -2, …
        let config = std::path::Path::new("/cfg/opencode.json");
        let none = corrupt_backup_path(config, &|_| false);
        assert_eq!(none, std::path::Path::new("/cfg/opencode.json.corrupt"));
        let taken: HashSet<std::path::PathBuf> = [std::path::PathBuf::from(
            "/cfg/opencode.json.corrupt",
        )]
        .into_iter()
        .collect();
        let second = corrupt_backup_path(config, &|p| taken.contains(p));
        assert_eq!(second, std::path::Path::new("/cfg/opencode.json.corrupt-1"));
    }

    #[test]
    fn script_scan_proc_mengecualikan_shell_sendiri() {
        // S1: script memindai /proc, mengecualikan $$ (cmdline shell ini
        // sendiri memuat pola), dan membunuh pid yang cocok per port.
        // MINOR-6: $PPID (proot induk) juga dikecualikan.
        let s = proc_scan_kill_script(4097);
        assert!(s.contains("/proc/[0-9]*"), "{s}");
        assert!(s.contains("$$"), "{s}");
        assert!(s.contains("$PPID"), "{s}");
        assert!(s.contains("opencode serve --port 4097"), "{s}");
        assert!(s.contains("kill \"$pid\""), "{s}");
    }

    #[test]
    fn strip_jsonc_string_aware() {
        // IMPORTANT-1: komentar + trailing comma dibuang di luar string;
        // isi string (termasuk //, /*, kutip ter-escape) verbatim.
        let parse = |raw: &str| {
            serde_json::from_str::<serde_json::Value>(&strip_jsonc(raw))
                .expect("hasil strip harus ter-parse")
        };
        // Komentar baris + blok + trailing comma objek & array.
        let v = parse(
            "{\n // komentar baris\n \"a\": 1, /* blok\n lintas baris */ \"b\": [1, 2,],\n}",
        );
        assert_eq!(v["a"], 1);
        assert_eq!(v["b"], serde_json::json!([1, 2]));
        // Penanda komentar di DALAM string tidak disentuh.
        let v = parse(r#"{"url": "http://x // bukan komentar /* juga bukan */", "n": 1}"#);
        assert_eq!(v["url"], "http://x // bukan komentar /* juga bukan */");
        // Kutip ter-escape: string berlanjut, // sesudahnya tetap di dalam.
        let v = parse(r#"{"a": "x\" // tetap string", "b": // komentar asli
            2}"#);
        assert_eq!(v["a"], "x\" // tetap string");
        assert_eq!(v["b"], 2);
        // Trailing comma diikuti komentar lalu } tetap trailing.
        let v = parse("{\"a\": 1, /* jeda */ }");
        assert_eq!(v["a"], 1);
        // Koma non-trailing (diikuti nilai) dipertahankan.
        let v = parse("{\"a\": 1, \"b\": 2}");
        assert_eq!(v["b"], 2);
    }

    #[test]
    fn parse_config_jsonc_tanpa_karantina() {
        // IMPORTANT-1: JSONC valid → Some (merge, TANPA karantina);
        // strict valid → Some; rusak sungguhan/non-objek → None
        // (satu-satunya pemicu karantina di sync_providers).
        let jsonc = "{\n  // provider saya\n  \"provider\": { \"x\": {}, },\n}";
        let obj = parse_config_object(jsonc).expect("JSONC valid harus ter-parse");
        assert!(obj.contains_key("provider"));
        let strict = parse_config_object("{\"theme\": \"gelap\"}").expect("strict valid");
        assert_eq!(strict["theme"], "gelap");
        assert!(parse_config_object("bukan json {{{").is_none());
        assert!(parse_config_object("[1, 2, // komentar\n]").is_none(), "bukan objek → None");
        assert!(parse_config_object("").is_none());
    }

    #[test]
    fn pilih_kandidat_log_fallback_mode() {
        // MINOR-5 + N-2: satu non-empty → yang itu; keduanya non-empty →
        // mtime terbaru menang, tie → primary; keduanya kosong → primary.
        use std::time::{Duration, SystemTime, UNIX_EPOCH};
        let t = |secs: u64| Some(UNIX_EPOCH + Duration::from_secs(secs));
        let p = std::path::Path::new("/primer.log");
        let a = std::path::Path::new("/alt.log");
        let pick = |pe: bool, pm: Option<SystemTime>, ae: bool, am: Option<SystemTime>| {
            pick_log_candidate(p, pe, pm, a, ae, am)
        };
        // Keduanya non-empty: primary lebih baru → primary.
        assert_eq!(pick(true, t(200), true, t(100)), p);
        // Keduanya non-empty: alternate lebih baru (toggle GPU, log run
        // berjalan di path lama) → alternate, bukan primary basi.
        assert_eq!(pick(true, t(100), true, t(200)), a);
        // Tie mtime → primary.
        assert_eq!(pick(true, t(100), true, t(100)), p);
        // mtime tak terbaca salah satu → primary.
        assert_eq!(pick(true, None, true, t(200)), p);
        assert_eq!(pick(true, t(100), true, None), p);
        // Satu kosong (perilaku lama tak berubah).
        assert_eq!(pick(false, t(999), true, t(1)), a);
        assert_eq!(pick(true, t(1), false, t(999)), p);
        // Keduanya kosong/hilang → primary.
        assert_eq!(pick(false, None, false, None), p);
    }

    #[test]
    fn unprotect_gagal_tidak_merotasi_password() {
        // MINOR-2: keputusan murni resolve_unprotected TIDAK PERNAH
        // menghasilkan password baru pada Err/kosong — Err terpropagasi
        // dan jalur ini tidak menulis apa pun (nilai tersimpan utuh,
        // retry berikutnya mencoba unprotect lagi).
        assert_eq!(resolve_unprotected(Ok("pw-asli".to_string())), Ok("pw-asli".to_string()));
        let err = resolve_unprotected(Err("keystore sibuk".to_string()))
            .expect_err("unprotect Err harus propagasi");
        assert!(err.contains("keystore sibuk"), "{err}");
        assert!(resolve_unprotected(Ok(String::new())).is_err());
        assert!(resolve_unprotected(Ok("   ".to_string())).is_err());
    }
}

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
use std::collections::HashSet;
use std::fs;
use std::io::Read;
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

fn log_tail(max_chars: usize) -> String {
    let Ok(rootfs) = paths::rootfs() else {
        return String::new();
    };
    let Ok(text) = fs::read_to_string(rootfs.join("tmp/opencode-serve.log")) else {
        return String::new();
    };
    let count = text.chars().count();
    if count <= max_chars {
        return text;
    }
    text.chars().skip(count - max_chars).collect()
}

/// Kunci generasi password (S4): dua thread yang sama-sama kehilangan
/// nilai di settings tidak boleh menghasilkan password berbeda lalu
/// sama-sama menyimpannya (yang terakhir menang di DB, server yang sudah
/// menyala memakai yang kalah → 401 permanen).
static PASSWORD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn password_lock() -> &'static Mutex<()> {
    PASSWORD_LOCK.get_or_init(|| Mutex::new(()))
}

/// Password basic-auth server. Disimpan di tabel settings; server hanya
/// listen di 127.0.0.1, jadi ini pelindung dari proses lokal lain, bukan
/// kredensial jaringan. SISA YANG DITERIMA: penyimpanan plaintext di
/// settings (tidak lewat SecretStore/Keystore seperti kunci provider) —
/// tidak diubah di task ini; sandbox per-app Android membatasi pembaca DB
/// ke uid yang sama (kelas B-M3 desktop).
fn server_password() -> Result<String, String> {
    if let Some(p) = settings::get("opencode_server_password") {
        if !p.trim().is_empty() {
            return Ok(p);
        }
    }
    let _guard = lock_recover(password_lock());
    // Double-check di bawah kunci: thread lain mungkin sudah mengisi.
    if let Some(p) = settings::get("opencode_server_password") {
        if !p.trim().is_empty() {
            return Ok(p);
        }
    }
    let pw = generate_server_password();
    settings::set("opencode_server_password", &pw)?;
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
fn download_pkg(
    pkg: &str,
    url: &str,
    pinned: Option<&str>,
    target: &std::path::Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(i32, &str),
) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|e| format!("Gagal membuat klien unduh: {e}"))?;
    let mut resp = client
        .get(url)
        .header("User-Agent", "arka-agent-android")
        .send()
        .map_err(|e| format!("Gagal mengunduh engine: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {} saat mengunduh engine", resp.status()));
    }
    let total = resp.content_length();
    let mut file = fs::File::create(target).map_err(|e| e.to_string())?;
    let mut hasher = Sha512::new();
    let mut buf = [0u8; 64 * 1024];
    let mut read: u64 = 0;
    loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = fs::remove_file(target);
            return Err("Dibatalkan".to_string());
        }
        let n = resp
            .read(&mut buf)
            .map_err(|e| format!("Unduhan engine terputus: {e}"))?;
        if n == 0 {
            break;
        }
        use std::io::Write;
        file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        hasher.update(&buf[..n]);
        read += n as u64;
        if let Some(t) = total {
            if t > 0 {
                progress(((read * 90) / t) as i32, "Mengunduh engine OpenCode…");
            }
        }
    }
    let got = format!("sha512-{}", b64_encode(&hasher.finalize()));
    if let Some(pinned) = pinned {
        if !got.eq_ignore_ascii_case(pinned) {
            let _ = fs::remove_file(target);
            return Err(format!("Checksum {pkg} tidak cocok (unduhan rusak?)"));
        }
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
    let mut ok = false;
    for (pkg, tarball, integrity) in candidates {
        let url = tarball
            .clone()
            .unwrap_or_else(|| download_url(pkg, &release.version));
        let expected = integrity.as_deref().or_else(|| pinned_fallback(pkg));
        progress(0, "Mengunduh engine OpenCode…");
        match download_pkg(pkg, &url, expected, &archive, cancel, &mut progress) {
            Ok(()) => {
                ok = true;
                break;
            }
            Err(e) => last_err = Some(e),
        }
        if cancel.load(Ordering::SeqCst) {
            return Err("Dibatalkan".to_string());
        }
    }
    if !ok {
        return Err(last_err.unwrap_or_else(|| "Unduhan engine gagal".to_string()));
    }
    progress(95, "Mengekstrak engine…");
    let result = extract_binary(&archive, &binary);
    let _ = fs::remove_file(&archive);
    result?;
    let version = version().ok_or_else(|| {
        "Binary terpasang, tapi verifikasi `--version` gagal di Ubuntu".to_string()
    })?;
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
    // was_running memakai healthy_on (= probe == Ours, B-C1): server asing
    // yang kebetulan menjawab 200 di port kita tidak lagi membuat update
    // mengira server kita sedang berjalan.
    let was_running = running() || healthy_on(current_port());
    if was_running {
        stop()?;
    }
    let version = install_inner(&release, progress, cancel)?;
    if was_running {
        start_for_workspace(&launched_workspace())?;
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
    let pw = match server_password() {
        Ok(pw) => pw,
        Err(e) => return HttpOutcome::Transport(e),
    };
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
    let mut req = match method.to_ascii_uppercase().as_str() {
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

fn slugify(name: &str, used: &mut HashSet<String>) -> String {
    let mut base = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            base.push(c);
        } else if !base.ends_with('-') {
            base.push('-');
        }
    }
    let base = base.trim_matches('-').to_string();
    let base = if base.is_empty() { "custom".to_string() } else { base };
    let mut slug = base.clone();
    let mut n = 2;
    while used.contains(&slug) {
        slug = format!("{base}-{n}");
        n += 1;
    }
    used.insert(slug.clone());
    slug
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

/// Tulis provider dari tab Provider Arka ke config OpenCode di rootfs.
///
/// Hanya subtree `provider` yang disentuh (merge, bukan timpa). API key
/// tidak ditulis plaintext: config memakai `{env:VAR}` dan nilainya
/// disuntik sebagai env saat serve dimulai — sama seperti Arkacode.
/// Mengembalikan pasangan (env, key) untuk disuntikkan ke proses serve.
/// Gagal di sini tidak fatal: pemanggil melanjutkan tanpa suntikan env.
pub fn sync_providers() -> Result<Vec<(String, String)>, String> {
    if !proot_manager::is_installed() {
        return Err("Ubuntu 24 belum dipasang".to_string());
    }
    let providers = arka_core::provider::list()?;
    let config = paths::rootfs()?.join("root/.config/opencode/opencode.json");
    let mut root: serde_json::Map<String, serde_json::Value> = match fs::read_to_string(&config) {
        Ok(raw) if !raw.trim().is_empty() => {
            let value: serde_json::Value = serde_json::from_str(&raw)
                .map_err(|_| "opencode.json tidak valid, tidak ditimpa".to_string())?;
            value
                .as_object()
                .cloned()
                .ok_or_else(|| "opencode.json bukan objek, tidak ditimpa".to_string())?
        }
        _ => serde_json::Map::new(),
    };
    let mut prov_map: serde_json::Map<String, serde_json::Value> = root
        .get("provider")
        .and_then(serde_json::Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut used: HashSet<String> = prov_map.keys().cloned().collect();
    for b in ["opencode", "openai", "anthropic", "google", "groq", "openrouter", "mistral", "deepseek", "xai"] {
        used.insert(b.to_string());
    }

    let mut env_pairs: Vec<(String, String)> = Vec::new();
    for p in &providers {
        if p.base_url.trim().is_empty() {
            continue;
        }
        // Slug deterministik dari id provider Arka: sync berulang menimpa
        // entri yang sama, bukan menumpuk duplikat baru tiap start.
        let idchars: String = p
            .id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        let slug = if idchars.is_empty() {
            slugify(&p.name, &mut used)
        } else {
            format!("arka-{idchars}")
        };
        let env_name = format!("ARKA_{}_API_KEY", slug.to_uppercase().replace('-', "_"));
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
    fs::write(&config, format!("{pretty}\n")).map_err(|e| e.to_string())?;
    Ok(env_pairs)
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

/// Badan start tanpa pengambilan kunci: pemanggil WAJIB sudah memegang
/// `START_LOCK` (semua entri publik di atas). Dilarang memanggil
/// `start`/`stop` publik dari sini (deadlock) — cabang adopsi memanggil
/// [`stop_inner`] langsung.
fn start_inner(desired_ws: &str, caller: Option<&str>) -> Result<String, String> {
    // Server dari sesi app sebelumnya bisa masih hidup sebagai proses yatim
    // (spawn_daemon sengaja tanpa --kill-on-exit). Kalau sehat dengan
    // password kita DAN workspace-nya sama, adopsi saja — jangan spawn
    // kedua yang gagal "port in use".
    if healthy_on(current_port()) {
        if desired_ws == launched_workspace() {
            return Ok(format!(
                "Server sudah berjalan di port {}",
                current_port()
            ));
        }
        // Cabang satu-satunya yang me-restart server sehat (B-I2): tolak
        // bila ada turn terdaftar selain milik pemanggil, supaya restart
        // beda-workspace tidak mematikan server di bawah turn sesi lain.
        // Cabang workspace-sama di atas dan start pertama/tanpa server
        // sehat tidak pernah sampai sini dan tidak pernah ditolak.
        if restart_blocked_by(&in_flight_snapshot(), caller) {
            return Err(restart_refusal_error());
        }
        // Sudah memegang START_LOCK: panggil stop_inner langsung, JANGAN
        // stop() publik (deadlock — Mutex std tidak reentrant).
        stop_inner()?;
    }
    if !is_installed() {
        return Err("Engine belum terpasang. Pasang dulu lewat Setelan → OpenCode.".to_string());
    }
    if !proot_manager::is_installed() {
        return Err("Ubuntu 24 belum dipasang.".to_string());
    }
    // Sinkronkan provider dari tab Provider Arka ke config OpenCode,
    // lalu suntik kuncinya sebagai env ke proses serve. Best-effort:
    // config yang rusak tidak boleh menggagalkan server yang sudah jalan.
    let env_pairs = sync_providers().unwrap_or_default();
    let synced = env_pairs.len();
    // B-I3: kunci + password TIDAK lagi dibangun menjadi string exports
    // di dalam perintah bash; mereka berjalan sebagai pasangan env proses
    // (serve_env_pairs → spawn_daemon_env → Command.env).
    let pw = server_password()?;
    let ws_path: Option<PathBuf> = if desired_ws.is_empty() {
        None
    } else {
        let p = PathBuf::from(desired_ws);
        let _ = fs::create_dir_all(&p);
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
    for port in candidates {
        stop_child_silent();
        let cmd = build_serve_command(port);
        let envs = serve_env_pairs(&env_pairs, &pw);
        let (child, tmp) =
            proot_manager::spawn_daemon_env(&cmd, ws_path.as_deref(), &envs)?;
        // store_child: child lama (bila ada) dibunuh+ditunggu dulu, tidak
        // pernah ditimpa diam-diam; tidak ada lagi jalur lock-error yang
        // membuang child yang baru saja di-spawn tanpa penyimpanan (B-I1).
        store_child(child, tmp);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            // Sukses hanya bila sehat TERIDENTIFIKASI (healthy_on) DAN
            // child yang baru di-spawn ini yang masih hidup (running()
            // dicek SETELAH healthy_on, urutan B-C1): server asing di port
            // itu tidak boleh diklaim sebagai server kita di workspace
            // tujuan hanya karena menjawab 200.
            if healthy_on(port) && running() {
                set_current_port(port);
                set_launched_workspace(desired_ws);
                return Ok(format!(
                    "Server berjalan di port {port} ({synced} provider disinkronkan)"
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
    Err(format!(
        "Server gagal start di semua port percobaan. Log terakhir:\n{last_log}"
    ))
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
            let _ = proot_manager::run_capture(
                &format!("pkill -f '[o]pencode serve --port {port}' 2>/dev/null; true"),
                &cancel,
                &mut |_| {},
                Some(Duration::from_secs(15)),
            );
            // B-M1: verifikasi sesudah pkill — beri waktu mati, lalu
            // laporkan gagal bila masih teridentifikasi sebagai ours.
            let deadline = Instant::now() + Duration::from_secs(5);
            while probe_port(port) == PortProbe::Ours && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(200));
            }
            if probe_port(port) == PortProbe::Ours {
                return Err(format!(
                    "Server OpenCode di port {port} masih berjalan setelah dicoba dimatikan"
                ));
            }
            Ok("Server dimatikan".to_string())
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
        "logTail": log_tail(2000),
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::{
        build_serve_command, is_opencode_info_payload, restart_blocked_by, serve_env_pairs,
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
}

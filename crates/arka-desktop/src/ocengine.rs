//! Engine OpenCode lokal untuk Windows desktop: binary resmi
//! `@opencode/cli-windows-*` yang diunduh dari registry npm, diverifikasi
//! sha512, lalu dijalankan sebagai `opencode serve` di `127.0.0.1` dengan
//! basic auth.
//!
//! Ini padanan `arka-android/src/opencode_engine.rs`. Perbedaannya hanya
//! lapisan OS: di sini binary `.exe` berjalan langsung sebagai proses Windows
//! (dibungkus Job Object lewat [`crate::sys`]), config ditulis ke
//! `%USERPROFILE%\.config\opencode\opencode.json`, dan server di-spawn dengan
//! cwd = workspace sesi Arka. Protokol HTTP, sinkronisasi provider, adopsi
//! server, fallback port, dan alur chat-nya sama persis dengan Android supaya
//! perilakunya tidak berbeda antar-platform.
//!
//! Arka tidak mengimplementasikan agent loop OpenCode sendiri — server
//! itulah yang menjalankan chat/tools/MCP/permission. Modul ini hanya
//! mengunduh, menyalakan, menyinkronkan provider, dan berbicara HTTP
//! kepadanya.

use crate::sys;
use arka_core::{paths, provider, settings};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha512};
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// ProviderId semu untuk engine OpenCode lokal. Sama dengan Android: bukan
/// baris di tabel providers, disimpan per sesi Arka.
pub const LOCAL_PROVIDER_ID: &str = "__opencode_local__";

pub const PORT: u16 = 4096;
const HOST: &str = "127.0.0.1";

/// Batas total `capture()` (`opencode --version`).
///
/// `--version` pada binary sehat selesai jauh di bawah 1 detik, tetapi
/// pemindaian pertama Defender/antivirus terhadap `.exe` yang baru
/// diekstrak bisa memakan beberapa detik. 20 detik memberi ruang lega
/// untuk kasus itu sambil tetap menjamin thread Status/Latest/Install
/// tidak menggantung selamanya pada binary rusak yang hang.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(20);

/// Batas total `kill_port_owner()` (spawn PowerShell, query TCP, stop).
/// PowerShell dingin + penyimpanan profil bisa memakan detik-detik
/// pertama; 20 detik tetap jauh lebih longgar dari itu, dan terutama
/// menjamin pemegang `START_LOCK` tidak pernah menunggu tanpa batas.
const KILL_PORT_OWNER_TIMEOUT: Duration = Duration::from_secs(20);

/// Grace menunggu proses mati setelah `kill()` (sesudah itu menyerah;
/// Job ditutup lewat drop `Proc` tetap mematikan pohon yang terikat).
/// Setelah job-terminate/taskkill, exit normalnya jauh di bawah 1
/// detik, jadi 5 detik sudah longgar — dan berbatas, itulah intinya.
const CHILD_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const CHILD_WAIT_POLL: Duration = Duration::from_millis(50);

const PKG_X64: &str = "@opencode/cli-windows-x64";
const PKG_X64_BASELINE: &str = "@opencode/cli-windows-x64-baseline";
const PKG_ARM64: &str = "@opencode/cli-windows-arm64";
/// Versi yang integritasnya disematkan sebagai fallback kalau metadata
/// registry tidak terambil. Instalasi pertama mengambil rilis terbaru dari
/// registry (dengan integritas dari registry itu sendiri), jadi pin ini
/// hanya jaring pengaman — bukan versi yang dipasang selamanya.
const PINNED_VERSION: &str = "2.5.1";
const PINNED_X64: &str =
    "sha512-aug/JmAGpDIJHBx/eItDY7rlgP6ZVmxMJV+W0pn7Y7Ham6sHThJWrcLnpKD1D9U6dKt/XeEsQ+eHeGe46QLz+Q==";
const PINNED_X64_BASELINE: &str =
    "sha512-6IUqRq527XAwulrQuq7Y5/jpapSqlxDJhxW6X/6uYUibQnd+f4eg7MvquCs8rRpa7bdgVDrNa5tiWlqarXKMvA==";
const PINNED_ARM64: &str =
    "sha512-jZDxsyRhuBMXEt6j3jkeiVBeqErd/DQoYCh2qDrkb7qfmSdUbnRB6YCyoCjAyzsoPYDoeCxLsXTsCjakEXi8eA==";

static CHILD: OnceLock<Mutex<Option<sys::Proc>>> = OnceLock::new();
/// Serialisasi start server: load pesan, ambil model, dan kirim chat bisa
/// sama-sama meminta server menyala bersamaan. Tanpa lock ini dua thread
/// bisa men-spawn dua server ke port yang sama.
static START_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn child_slot() -> &'static Mutex<Option<sys::Proc>> {
    CHILD.get_or_init(|| Mutex::new(None))
}

fn start_lock() -> &'static Mutex<()> {
    START_LOCK.get_or_init(|| Mutex::new(()))
}

/// Kunci mutex dengan pemulihan poison (pola yang sama seperti
/// `gui::engine::lock_recover`): state bookkeeping yang terkontaminasi
/// panic di thread lain tetap bisa dipakai/dibersihkan, bukan dilewati
/// diam-diam (`if let Ok`) yang membuat registry/kunci nyangkut selamanya.
fn lock_recover<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ── Registry turn lokal yang sedang berjalan ────────────────────────────────
//
// Satu server OpenCode dipakai bersama semua sesi lokal, tetapi server itu
// hanya bisa berada di satu workspace. Tanpa registry ini, `start_inner`
// yang memicu restart karena workspace berbeda (kirim chat di sesi B,
/// load riwayat B, ambil model, mulai OAuth) akan mematikan server di
// bawah turn sesi A yang sedang berjalan — turn A error atau selesai
// diam-diam di tengah jalan (audit C-I1/I-1).
//
// Aturannya hanya berlaku di cabang restart beda-workspace di dalam
// `start_inner` (lihat [`restart_blocked_by`]):
// - start di workspace yang sama dengan server yang sehat: tidak pernah
//   ditolak — turn paralel di workspace sama tetap boleh berjalan.
// - tidak ada server yang sehat (start pertama / sesudah stop eksplisit):
//   tidak pernah ditolak oleh aturan ini.
// - restart beda workspace: ditolak selama ada turn sesi LAIN yang
//   terdaftar. Turn pemanggil sendiri tidak menghalangi (registrasi
//   dilakukan `run_chat` sebelum meminta start, supaya jendela
//   "server sudah berganti workspace tapi turn pemiliknya belum
//   terdaftar" tidak ada).
//
// Urutan kunci: `START_LOCK` lebih dulu, registry sesudahnya. Pembuatan
// penjaga hanya memegang registry sebentar lalu melepasnya sebelum
// pemanggil menyentuh `START_LOCK`, jadi tidak ada inversi urutan.

static IN_FLIGHT: OnceLock<Arc<Mutex<HashSet<String>>>> = OnceLock::new();

fn in_flight_registry() -> Arc<Mutex<HashSet<String>>> {
    IN_FLIGHT
        .get_or_init(|| Arc::new(Mutex::new(HashSet::new())))
        .clone()
}

/// Penjaga registrasi satu turn lokal (`arka_session`).
///
/// Dibuat `run_chat` sebagai item pertama di badannya dan dibiarkan jatuh
/// di akhir scope: jalur normal, early-return (`?`), maupun unwind panic
/// semuanya mencabut registrasi lewat `Drop` — tidak ada jalur keluar
/// `run_chat` yang meninggalkan sesi terdaftar selamanya. `Drop` tidak
/// boleh panic (panic saat unwind = abort): pengunciannya memakai
/// [`lock_recover`].
struct InFlightGuard {
    registry: Arc<Mutex<HashSet<String>>>,
    session: String,
}

impl InFlightGuard {
    fn register(registry: Arc<Mutex<HashSet<String>>>, session: impl Into<String>) -> Self {
        let session = session.into();
        lock_recover(&registry).insert(session.clone());
        Self { registry, session }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        lock_recover(&self.registry).remove(&self.session);
    }
}

/// Snapshot registry turn yang sedang berjalan.
fn in_flight_snapshot() -> HashSet<String> {
    lock_recover(&in_flight_registry()).clone()
}

/// Predikat murni (tanpa lock/IO): apakah restart beda workspace harus
/// ditolak karena ada turn terdaftar selain milik pemanggil?
///
/// `caller` adalah identitas sesi Arka pemanggil start (`run_chat`
/// meneruskan sesinya sendiri); `None` untuk pemanggil tanpa sesi turn
/// (load/model/OAuth/start manual) — turn apa pun yang sedang berjalan
/// menghalangi restart-nya.
fn restart_blocked_by(in_flight: &HashSet<String>, caller: Option<&str>) -> bool {
    in_flight.iter().any(|id| caller != Some(id.as_str()))
}

/// Predikat murni: apakah child serve yang masih hidup TIDAK boleh
/// dibunuh loop kandidat start karena sedang melayani turn lain?
/// Probe identitas (`healthy_on`) bisa gagal sesaat — timeout di bawah
/// beban task — sehingga cabang adopsi/restart terlewati dan loop
/// kandidat membunuh child tanpa syarat: server mati di tengah task
/// setiap kali start dipanggil jalur lain (muat riwayat sesi lain,
/// ambil model, kirim sesi lain). Turn hanya milik pemanggil sendiri
/// tidak dilindungi: turn-nya sendiri belum prompt (registrasi
/// mendahului start), jadi respawn di workspace yang sama aman.
fn live_child_protected_by_turns(
    in_flight: &HashSet<String>,
    caller: Option<&str>,
    child_running: bool,
) -> bool {
    child_running && restart_blocked_by(in_flight, caller)
}

/// Pesan penolakan restart beda workspace (bahasa pengguna; diteruskan
/// apa adanya oleh jalur error tiap pemanggil).
fn restart_refusal_error() -> String {
    "Sesi lokal lain sedang berjalan di workspace berbeda. Server tidak \
     di-restart agar turn itu tidak terputus; coba lagi setelah sesi itu selesai."
        .to_string()
}

/// Batas tunggu turn lain yang masih berjalan sebelum restart ditolak
/// (jalur terakhir sesudah menunggu). Turn lokal punya deadline sendiri
/// 900 dtk di `run_chat`, jadi menunggu sedikit lebih lama dari itu
/// membuat turn yang terdaftar sebelum kita hampir selalu selesai lebih
/// dulu daripada kita menyerah.
const RESTART_WAIT_TIMEOUT: Duration = Duration::from_secs(960);

/// Interval polling registry saat menunggu turn lain selesai.
const RESTART_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Tunggu sampai tidak ada turn terdaftar selain milik `caller`, atau
/// sampai batas waktu habis / turn pemanggil dibatalkan pengguna.
///
/// Dulu cabang restart di `start_inner` langsung menolak turn sesi lain
/// ("ga bisa chat di sesi lain"): pengguna yang baru mengirim pesan di
/// sesi B selagi sesi A masih menjawab langsung mendapat error dan
/// turn-nya mati. Sekarang turn B **mengantre di thread latarnya
/// sendiri**: ia menunggu turn A selesai, baru server di-restart ke
/// workspace B dan prompt dikirim. UI tidak pernah menunggu di sini —
/// semua pemanggil `start_inner` berjalan di thread latar.
///
/// Mengembalikan `true` hanya bila registry sudah bebas dari turn lain.
/// `false` berarti batas waktu habis atau `cancelled` terpasang;
/// pemanggil wajib memeriksa flag batalnya sendiri untuk membedakan
/// keduanya (jalur chat mengubah batal menjadi selesai diam-diam).
/// `snapshot` adalah sumber daftar turn yang sedang berjalan —
/// dipisah sebagai closure supaya predikat tunggunya bisa diuji tanpa
/// registry global dan tanpa thread sungguhan.
fn wait_until_unblocked<F: Fn() -> HashSet<String>>(
    snapshot: F,
    caller: Option<&str>,
    cancelled: Option<&AtomicBool>,
    timeout: Duration,
    poll_interval: Duration,
) -> bool {
    let mulai = Instant::now();
    loop {
        if !restart_blocked_by(&snapshot(), caller) {
            return true;
        }
        if cancelled.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return false;
        }
        if mulai.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(poll_interval);
    }
}

// ── Path ────────────────────────────────────────────────────────────────────

/// Folder engine di data dir (`%APPDATA%\ArkaAgent\engine`). Tidak dibuat di
/// sini — yang menulis (install) yang membuat foldernya.
pub fn engine_dir_path() -> Result<PathBuf, String> {
    Ok(paths::data_dir()?.join("engine"))
}

fn binary_path() -> Result<PathBuf, String> {
    Ok(engine_dir_path()?.join("opencode.exe"))
}

fn version_file() -> Result<PathBuf, String> {
    Ok(engine_dir_path()?.join("version.txt"))
}

fn log_path() -> Result<PathBuf, String> {
    Ok(engine_dir_path()?.join("serve.log"))
}

pub fn is_installed() -> bool {
    binary_path().map(|p| p.is_file()).unwrap_or(false)
}

fn log_tail(max_chars: usize) -> String {
    let Ok(path) = log_path() else {
        return String::new();
    };
    let Ok(text) = fs::read_to_string(path) else {
        return String::new();
    };
    let count = text.chars().count();
    if count <= max_chars {
        return text;
    }
    text.chars().skip(count - max_chars).collect()
}

/// Config OpenCode global pengguna (`~/.config/opencode/opencode.json`),
/// sama seperti yang dibaca OpenCode mandiri di Windows.
fn config_path() -> Result<PathBuf, String> {
    Ok(paths::get()?
        .skills_config_dir
        .join("opencode")
        .join("opencode.json"))
}

// ── Password server ─────────────────────────────────────────────────────────

/// Password basic-auth server. Disimpan di tabel settings; server hanya
/// listen di 127.0.0.1, jadi ini pelindung dari proses lokal lain, bukan
/// kredensial jaringan. Sama seperti Android.
fn server_password() -> Result<String, String> {
    if let Some(p) = settings::get("opencode_server_password") {
        if !p.trim().is_empty() {
            return Ok(p);
        }
    }
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        ^ ((std::process::id() as u128) << 64);
    let mut x = seed.max(1);
    let mut pw = String::with_capacity(32);
    while pw.len() < 32 {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
        pw.push_str(&format!("{v:016x}"));
    }
    pw.truncate(32);
    settings::set("opencode_server_password", &pw)?;
    Ok(pw)
}

// ── Unduhan ─────────────────────────────────────────────────────────────────

fn download_url(pkg: &str, version: &str) -> String {
    let base = pkg.rsplit('/').next().unwrap_or(pkg);
    format!("https://registry.npmjs.org/{pkg}/-/{base}-{version}.tgz")
}

/// Unduh satu paket, verifikasi sha512 sambil jalan.
fn download_pkg(
    pkg: &str,
    url: &str,
    pinned: &str,
    target: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(i32, &str),
) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|e| format!("Gagal membuat klien unduh: {e}"))?;
    let mut resp = client
        .get(url)
        .header("User-Agent", "arka-agent-windows")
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
    let got = format!("sha512-{}", B64.encode(hasher.finalize()));
    if !got.eq_ignore_ascii_case(pinned) {
        let _ = fs::remove_file(target);
        return Err(format!("Checksum {pkg} tidak cocok (unduhan rusak?)"));
    }
    if read < 1_000_000 {
        let _ = fs::remove_file(target);
        return Err("Berkas unduhan terlalu kecil, kemungkinan bukan arsip valid".to_string());
    }
    Ok(())
}

fn extract_binary(archive: &Path, target: &Path) -> Result<(), String> {
    let file = fs::File::open(archive).map_err(|e| e.to_string())?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(gz);
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let is_bin = entry
            .path()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .is_some_and(|n| n == "opencode.exe" || n == "opencode");
        if is_bin {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            entry.unpack(target).map_err(|e| e.to_string())?;
            return Ok(());
        }
    }
    Err("Arsip engine tidak berisi berkas `opencode.exe`".to_string())
}

/// Poll `probe` tiap `poll` sampai mengembalikan `true` atau `timeout`
/// habis. Mengembalikan `false` bila tenggat tercapai lebih dulu.
/// Logika murni (tanpa proses) supaya bisa diuji tanpa spawn apa pun.
fn poll_until<F: FnMut() -> bool>(timeout: Duration, poll: Duration, mut probe: F) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if probe() {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep(poll.min(deadline - now));
    }
}

/// Tunggu proses keluar sampai `timeout`, tidak lebih. `Ok(None)` =
/// masih hidup saat tenggat habis (pemanggil memutuskan: kill lagi
/// atau menyerah). Tidak pernah menunggu tanpa batas dan tidak panic.
fn wait_bounded(
    proc: &mut sys::Proc,
    timeout: Duration,
) -> Result<Option<std::process::ExitStatus>, String> {
    poll_until(timeout, CHILD_WAIT_POLL, || {
        matches!(proc.try_wait(), Ok(Some(_)))
    });
    proc.try_wait()
}

/// Keterikatan Job child yang **dimiliki proses ini**, bila ada yang
/// masih hidup. `None` = tidak ada child milik kita (server diadopsi
/// dari sesi sebelumnya, atau sedang tidak jalan).
fn owned_child_attached() -> Option<bool> {
    let Ok(mut guard) = child_slot().lock() else {
        return None;
    };
    let Some(proc) = guard.as_mut() else {
        return None;
    };
    match proc.try_wait() {
        Ok(Some(_)) => {
            *guard = None;
            None
        }
        // Ok(None) = masih hidup; Err pun diperlakukan sama: laporkan
        // apa adanya, jangan menyembunyikan kegagalan penempelan.
        _ => Some(proc.attached),
    }
}

/// Nilai `job_attached` untuk [`Status`]: tanpa child yang dimiliki
/// (server adopsi / tidak jalan) tidak ada yang bisa bocor dari milik
/// kita, jadi dianggap `true` — peringatan hanya untuk child sendiri
/// yang hidup tapi tidak terikat Job.
fn job_attached_status(owned: Option<bool>) -> bool {
    owned.unwrap_or(true)
}

/// Jalankan proses pendek dan tangkap outputnya (untuk `--version`).
///
/// Kedua pipe dibaca **paralel** lewat [`crate::pump::collect`] (pola
/// yang sama dengan jalur pwsh) dengan batas total [`CAPTURE_TIMEOUT`]:
/// pembacaan sekuensial lama bisa deadlock di pipe-buffer dan hang
/// selamanya bila child mengunci pipe. Saat timeout, child dimatikan
/// (oleh collect, sekali) dan fungsi mengembalikan `Err` — kontrak
/// pemanggilnya (`version()`) memang memperlakukan kegagalan capture
/// sebagai "versi tidak diketahui".
fn capture(program: &Path, args: &[String], cwd: &Path) -> Result<(i32, String), String> {
    let mut proc = sys::spawn_env(program, args, cwd, &[], None)?;
    let pipes = proc.take_pipes();
    let never_cancelled = AtomicBool::new(false);
    let mut limits = crate::pump::Limits::default();
    limits.timeout = Some(CAPTURE_TIMEOUT);
    let collected = crate::pump::collect(
        pipes,
        &never_cancelled,
        limits,
        &mut |_| {},
        &mut || proc.kill(),
    );
    if collected.timed_out {
        let _ = wait_bounded(&mut proc, CHILD_WAIT_TIMEOUT);
        return Err(format!(
            "{} tidak selesai dalam {} detik (dimatikan)",
            program.display(),
            CAPTURE_TIMEOUT.as_secs()
        ));
    }
    // Pipe sudah EOF; proses normalnya segera keluar. Tetap berbatas:
    // proses yang menutup pipe tapi tidak mau mati tidak boleh
    // menggantung pemanggil.
    let status = match wait_bounded(&mut proc, CHILD_WAIT_TIMEOUT)? {
        Some(s) => s,
        None => {
            proc.kill();
            let _ = wait_bounded(&mut proc, CHILD_WAIT_TIMEOUT);
            return Err(format!(
                "{} tidak keluar dalam {} detik setelah output selesai (dimatikan)",
                program.display(),
                CHILD_WAIT_TIMEOUT.as_secs()
            ));
        }
    };
    Ok((status.code().unwrap_or(-1), collected.output))
}

/// Versi dari output `opencode --version` ("opencode v2.5.1" / "2.5.1").
pub fn version() -> Option<String> {
    let bin = binary_path().ok()?;
    if !bin.is_file() {
        return None;
    }
    let cwd = paths::data_dir().ok()?;
    let (code, out) = capture(&bin, &["--version".to_string()], &cwd).ok()?;
    if code != 0 {
        return None;
    }
    parse_version_core(&out)
}

fn parse_version_core(out: &str) -> Option<String> {
    let bytes: Vec<char> = out.chars().collect();
    for i in 0..bytes.len() {
        if bytes[i].is_ascii_digit() {
            let mut j = i;
            while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == '.') {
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

// ── Resolusi rilis & pembaruan ──────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct Latest {
    pub latest: String,
    pub installed: Option<String>,
    pub update_available: bool,
}

struct Candidate {
    pkg: &'static str,
    tarball: Option<String>,
    integrity: Option<String>,
}

struct ReleaseInfo {
    version: String,
    candidates: Vec<Candidate>,
}

fn candidate_pkgs() -> Vec<&'static str> {
    if cfg!(target_arch = "aarch64") {
        vec![PKG_ARM64]
    } else if cfg!(target_arch = "x86_64") {
        vec![PKG_X64, PKG_X64_BASELINE]
    } else {
        vec![PKG_X64, PKG_X64_BASELINE]
    }
}

fn pinned_for(pkg: &str, version: &str) -> Option<&'static str> {
    if version != PINNED_VERSION {
        return None;
    }
    match pkg {
        PKG_X64 => Some(PINNED_X64),
        PKG_X64_BASELINE => Some(PINNED_X64_BASELINE),
        PKG_ARM64 => Some(PINNED_ARM64),
        _ => None,
    }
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

fn fetch_json(url: &str) -> Result<Value, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("Gagal membuat klien: {e}"))?;
    let resp = client
        .get(url)
        .header("User-Agent", "arka-agent-windows")
        .send()
        .map_err(|e| format!("Gagal menghubungi registry npm: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {} dari registry npm", resp.status()));
    }
    resp.json().map_err(|e| format!("Respons registry tidak valid: {e}"))
}

fn fetch_package_meta(pkg: &str, version: &str) -> (Option<String>, Option<String>) {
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
    let mut candidates = Vec::new();
    for pkg in candidate_pkgs() {
        let (integrity, tarball) = fetch_package_meta(pkg, &version);
        candidates.push(Candidate {
            pkg,
            tarball,
            integrity,
        });
    }
    Ok(ReleaseInfo { version, candidates })
}

/// Status pembaruan untuk UI: versi terbaru vs terpasang.
pub fn latest_status() -> Result<Latest, String> {
    let rel = fetch_latest_release()?;
    let installed = stored_version().or_else(version);
    let update_available = is_newer(&rel.version, installed.as_deref());
    Ok(Latest {
        latest: rel.version,
        installed,
        update_available,
    })
}

fn install_inner<F: FnMut(i32, &str)>(
    release: &ReleaseInfo,
    mut progress: F,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let dir = engine_dir_path()?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let archive = dir.join("opencode.tgz");
    let binary = binary_path()?;

    let mut last_err: Option<String> = None;
    let mut ok = false;
    for cand in &release.candidates {
        let expected = cand
            .integrity
            .as_deref()
            .or_else(|| pinned_for(cand.pkg, &release.version))
            .map(str::to_string);
        let Some(expected) = expected else {
            last_err = Some(format!(
                "Registry npm tidak mengembalikan integritas untuk {}",
                cand.pkg
            ));
            continue;
        };
        let url = cand
            .tarball
            .clone()
            .unwrap_or_else(|| download_url(cand.pkg, &release.version));
        progress(0, "Mengunduh engine OpenCode…");
        match download_pkg(cand.pkg, &url, &expected, &archive, cancel, &mut progress) {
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
        "Binary terpasang, tapi verifikasi `--version` gagal".to_string()
    })?;
    if let Ok(vf) = version_file() {
        let _ = fs::write(&vf, &version);
    }
    progress(100, "Engine siap");
    Ok(version)
}

/// Pasang engine rilis terbaru dari registry npm.
pub fn install<F: FnMut(i32, &str)>(
    progress: F,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let release = fetch_latest_release()?;
    install_inner(&release, progress, cancel)
}

/// Perbarui engine ke rilis terbaru lalu restart server (di workspace yang
/// terakhir dipakai) agar binary baru yang berjalan.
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

// ── Proses server ───────────────────────────────────────────────────────────

/// Apakah server masih hidup (proses belum keluar)?
pub fn running() -> bool {
    let Ok(mut guard) = child_slot().lock() else {
        return false;
    };
    let Some(proc) = guard.as_mut() else {
        return false;
    };
    match proc.try_wait() {
        Ok(None) => true,
        Ok(Some(_)) => {
            *guard = None;
            false
        }
        Err(_) => false,
    }
}

/// Port server yang terakhir berhasil dipakai (tersimpan di settings).
/// Default 4096; naik ke port berikut bila terpakai proses lain.
pub fn current_port() -> u16 {
    settings::get("opencode_port")
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|p| (1024..=65535).contains(p))
        .unwrap_or(PORT)
}

fn set_current_port(port: u16) {
    let _ = settings::set("opencode_port", &port.to_string());
}

/// Bunuh child yang tersimpan (kalau ada). Job Object ikut menutup
/// pohonnya; child yang tidak terikat Job dimatikan pohonnya lewat
/// `taskkill /T` di [`sys::Proc::kill`].
///
/// Penungguannya **berbatas** ([`CHILD_WAIT_TIMEOUT`]): dulu `wait()`
/// tanpa batas di sini bisa menggantung pemegang `START_LOCK`
/// selamanya. Setelah tenggat, fungsi menyerah diam-diam (drop `Proc`
/// menutup handle Job bila ada) — tidak pernah panic, tidak pernah hang.
fn stop_child_silent() {
    let taken = child_slot().lock().map(|mut g| g.take()).unwrap_or_default();
    if let Some(mut proc) = taken {
        proc.kill();
        let _ = wait_bounded(&mut proc, CHILD_WAIT_TIMEOUT);
    }
}

// ── HTTP ke server lokal ────────────────────────────────────────────────────

/// Satu permintaan HTTP ke server lokal. Mengembalikan body teks.
pub fn http(method: &str, path: &str, body: &str, timeout_secs: u64) -> Result<String, String> {
    http_on_port(current_port(), method, path, body, timeout_secs)
}

/// Hasil mentah satu permintaan HTTP, sebelum dipetakan ke kontrak
/// `Result<String, String>` lama. Pemisahan ini yang memungkinkan
/// klasifikasi status-aware (mis. `session_exists`, C-I7) tanpa mem-parse
/// awalan `"HTTP "` dari string error dan tanpa mengubah kontrak
/// pemanggil `http`/`http_on_port` yang sudah ada.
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

/// Format string error status persis seperti kontrak lama
/// `http_on_port`: `"HTTP {status}: {snippet}"` dengan `{status}` adalah
/// tampilan `reqwest::StatusCode` (mis. `404 Not Found`). Dipakai bersama
/// oleh jalur lama dan klasifikasi C-I7 supaya keduanya tidak beda bentuk.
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

fn http_outcome(method: &str, path: &str, body: &str, timeout_secs: u64) -> HttpOutcome {
    http_outcome_on_port(current_port(), method, path, body, timeout_secs)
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

/// Hasil probe identitas server di satu port.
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

/// Probe satu port: ambil `/api/info` (dengan auth kita seperti biasa) dan
/// cocokkan identitasnya. Hanya [`PortProbe::Ours`] yang boleh diadopsi atau
/// dimatikan lewat port-owner.
fn probe_port(port: u16) -> PortProbe {
    match http_on_port(port, "GET", "/api/info", "", 2) {
        Ok(raw) if is_opencode_info_payload(&raw) => PortProbe::Ours,
        Ok(_) => PortProbe::Foreign,
        // `http_on_port` membedakan gagal transport ("Server OpenCode tidak
        // terjangkau: ...") dari respons HTTP non-2xx ("HTTP ...: ...");
        // yang kedua berarti ada server HTTP yang menjawab, walau tidak
        // teridentifikasi sebagai milik kita.
        Err(e) if e.starts_with("HTTP ") => PortProbe::Foreign,
        Err(_) => PortProbe::Absent,
    }
}

/// Sehat *dan* teridentifikasi sebagai server OpenCode kita. HTTP 200 saja
/// tidak cukup: SPA/dev server yang menjawab 200 untuk path apa pun juga
/// harus ditolak.
fn healthy_on(port: u16) -> bool {
    probe_port(port) == PortProbe::Ours
}

/// Validasi payload `/api/info` sebagai ServerInfo OpenCode (fungsi murni,
/// tanpa jaringan). Schema ServerInfo mewajibkan `version` (string
/// non-kosong), `pid` (integer >= 0), `urls` (array string), dan
/// `paths.tmp` (string non-kosong); gabungan keempatnya adalah identitas
/// positifnya, jadi JSON asing yang hanya punya salah satunya ditolak.
/// Pembungkus `{data: ...}` (konvensi server v2 di repo ini) diterima
/// lewat [`data_value`].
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

/// Parse JSON dan ambil bagian `data` kalau ada (server v2 membungkus hasil
/// dalam `{data: ...}`, bentuk lama langsung array/objek).
fn parse_value(raw: &str) -> Result<Value, String> {
    serde_json::from_str(raw).map_err(|e| format!("Respons server tidak valid: {e}"))
}

fn data_value(raw: &str) -> Result<Value, String> {
    let v = parse_value(raw)?;
    if let Some(d) = v.get("data") {
        return Ok(d.clone());
    }
    Ok(v)
}

fn data_array(raw: &str) -> Result<Vec<Value>, String> {
    let v = data_value(raw)?;
    v.as_array().cloned().ok_or_else(|| "Respons server bukan daftar".to_string())
}

fn str_of(obj: &Value, key: &str) -> String {
    obj.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ── Sinkronisasi provider ───────────────────────────────────────────────────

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
    let base = if base.is_empty() {
        "custom".to_string()
    } else {
        base
    };
    let mut slug = base.clone();
    let mut n = 2;
    while used.contains(&slug) {
        slug = format!("{base}-{n}");
        n += 1;
    }
    used.insert(slug.clone());
    slug
}

/// Tulis provider dari tab Provider Arka ke `~/.config/opencode/opencode.json`.
///
/// Hanya subtree `provider` yang disentuh (merge, bukan timpa). Entri
/// `arka-*` lama dibersihkan dulu supaya provider yang dihapus di Arka tidak
/// terus tersinkron. API key tidak ditulis plaintext: config memakai
/// `{env:VAR}` dan nilainya disuntik sebagai env saat serve dimulai — sama
/// seperti Android. Mengembalikan pasangan (env, key) untuk disuntikkan ke
/// proses serve. Gagal di sini tidak fatal: pemanggil melanjutkan tanpa
/// suntikan env.
pub fn sync_providers() -> Result<Vec<(String, String)>, String> {
    let providers = provider::list()?;
    let config = config_path()?;
    let mut root: serde_json::Map<String, Value> = match fs::read_to_string(&config) {
        Ok(raw) if !raw.trim().is_empty() => {
            let value: Value = serde_json::from_str(&raw)
                .map_err(|_| "opencode.json tidak valid, tidak ditimpa".to_string())?;
            value
                .as_object()
                .cloned()
                .ok_or_else(|| "opencode.json bukan objek, tidak ditimpa".to_string())?
        }
        _ => serde_json::Map::new(),
    };
    let mut prov_map: serde_json::Map<String, Value> = root
        .get("provider")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    prov_map.retain(|k, _| !k.starts_with("arka-"));
    let mut used: HashSet<String> = prov_map.keys().cloned().collect();
    for b in ["opencode", "openai", "anthropic", "google", "groq", "openrouter", "mistral", "deepseek", "xai"] {
        used.insert(b.to_string());
    }

    let mut env_pairs: Vec<(String, String)> = Vec::new();
    for p in &providers {
        if p.base_url.trim().is_empty() {
            continue;
        }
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
                "options": Value::Object(opts),
                "models": Value::Object(models),
            }),
        );
    }

    root.entry("$schema".to_string())
        .or_insert_with(|| json!("https://opencode.ai/config.json"));
    root.insert("provider".to_string(), Value::Object(prov_map));
    if let Some(parent) = config.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let pretty = serde_json::to_string_pretty(&Value::Object(root)).map_err(|e| e.to_string())?;
    fs::write(&config, format!("{pretty}\n")).map_err(|e| e.to_string())?;
    Ok(env_pairs)
}

// ── Start / stop server ─────────────────────────────────────────────────────

/// Workspace host yang terakhir dipakai meluncurkan server ("" = global).
pub fn launched_workspace() -> String {
    settings::get("opencode_workspace").unwrap_or_default()
}

fn set_launched_workspace(ws: &str) {
    let _ = settings::set("opencode_workspace", ws);
}

/// Nyalakan `opencode serve` di workspace global.
pub fn start() -> Result<String, String> {
    start_for_workspace("")
}

/// Nyalakan di workspace sesi Arka tertentu ("" = workspace global). Kalau
/// server yang sehat sedang berjalan di workspace lain, ia di-restart dengan
/// cwd baru supaya folder yang dilihat OpenCode sama dengan sesi aktif.
/// Bila sesi lokal lain sedang menjalankan turn di workspace berbeda,
/// restart **menunggu** turn itu selesai lebih dulu (C-I1) — bukan
/// menolak pemanggil — dan hanya ditolak bila turn itu tidak selesai
/// juga setelah [`RESTART_WAIT_TIMEOUT`].
///
/// Pemanggil luar (load/model/OAuth/start manual) tidak punya identitas
/// turn, jadi panggilannya berjalan dengan `caller = None`: turn yang
/// sedang berjalan dari sesi mana pun menghalangi restart-nya.
pub fn start_for_workspace(workspace: &str) -> Result<String, String> {
    start_for_workspace_as(None, workspace, None)
}

/// Seperti [`start_for_workspace`], tetapi dengan identitas sesi Arka
/// pemanggilnya (`Some`): turn-nya sendiri sudah terdaftar di registry
/// sebelum meminta start, dan registrasinya tidak boleh menghalangi
/// start-nya sendiri. `cancelled` adalah flag batal turn pemanggil
/// (hanya `run_chat` yang punya): perubahan workspace yang menunggu
/// turn lain selesai bisa dibatalkan pengguna lewat tombol Stop —
/// tanpa flag ini antrean itu hanya berhenti di batas waktu.
///
/// Pemanggil luar ([`start_for_workspace`]) meneruskan `caller = None`
/// dan `cancelled = None`.
fn start_for_workspace_as(
    caller: Option<&str>,
    workspace: &str,
    cancelled: Option<&AtomicBool>,
) -> Result<String, String> {
    let _guard = lock_recover(start_lock());
    start_inner(workspace.trim(), caller, cancelled)
}

fn start_inner(
    desired_ws: &str,
    caller: Option<&str>,
    cancelled: Option<&AtomicBool>,
) -> Result<String, String> {
    // Server dari sesi app sebelumnya bisa masih hidup (mis. app ditutup
    // tanpa mematikan server yatim). Kalau teridentifikasi sebagai server
    // OpenCode kita (auth kita diterima + payload /api/info valid) DAN
    // workspace-nya sama, adopsi saja — jangan spawn kedua yang gagal
    // "port in use". Listener asing/tak teridentifikasi di port itu tidak
    // lolos healthy_on: tidak diadopsi, tidak dibunuh; loop kandidat di
    // bawah mencoba port berikutnya.
    if healthy_on(current_port()) {
        if desired_ws == launched_workspace() {
            return Ok(format!("Server sudah berjalan di port {}", current_port()));
        }
        // Cabang satu-satunya yang merestart server yang sehat: di sinilah
        // turn lokal sesi lain bisa terputus (C-I1). Bila ada turn
        // terdaftar selain milik pemanggil, TUNGGU turn itu selesai
        // (terbatas [`RESTART_WAIT_TIMEOUT`]) alih-alih menolak: inilah
        // yang membuat chat di sesi lain bisa dimulai selagi sesi ini
        // masih menjawab — turn pemanggil mengantre di thread latarnya,
        // lalu berjalan sesudah server berpindah workspace. Cabang
        // workspace-sama di atas tidak pernah sampai sini, dan start
        // pertama/tanpa server sehat tidak masuk cabang ini sama sekali.
        if restart_blocked_by(&in_flight_snapshot(), caller) {
            let bebas = wait_until_unblocked(
                in_flight_snapshot,
                caller,
                cancelled,
                RESTART_WAIT_TIMEOUT,
                RESTART_POLL_INTERVAL,
            );
            if !bebas {
                return Err(restart_refusal_error());
            }
            // Selama menunggu, jalur lain bisa sudah meluncurkan server
            // di workspace tujuan: adopsi, jangan restart sia-sia.
            if desired_ws == launched_workspace() && healthy_on(current_port()) {
                return Ok(format!("Server sudah berjalan di port {}", current_port()));
            }
        }
        // Sudah memegang START_LOCK (dari start_for_workspace_as): panggil
        // stop_inner langsung. stop() publik akan mengambil kunci yang
        // sama dan deadlock (Mutex std tidak reentrant).
        stop_inner()?;
    }
    // Probe identitas di atas bisa gagal sesaat (timeout di bawah beban
    // task) padahal child kita masih hidup melayani turn terdaftar.
    // Tanpa penjaga ini loop kandidat di bawah membunuh child tanpa
    // syarat (`stop_child_silent` per kandidat) — server mati di tengah
    // task setiap kali start dipanggil jalur lain (muat riwayat sesi
    // lain, ambil model, kirim sesi lain). Sama seperti cabang sehat di
    // atas: tunggu turn-turn itu selesai lebih dulu (terbatas), dan
    // hanya gagal bila batas waktu habis — server yang hidup tidak
    // disentuh selama menunggu.
    if live_child_protected_by_turns(&in_flight_snapshot(), caller, running()) {
        let bebas = wait_until_unblocked(
            in_flight_snapshot,
            caller,
            cancelled,
            RESTART_WAIT_TIMEOUT,
            RESTART_POLL_INTERVAL,
        );
        if !bebas {
            return Err(restart_refusal_error());
        }
    }
    if !is_installed() {
        return Err("Engine belum terpasang. Pasang dulu lewat Setelan → OpenCode (engine).".to_string());
    }
    // Sinkronkan provider dari tab Provider Arka ke config OpenCode, lalu
    // suntik kuncinya sebagai env ke proses serve. Best-effort: config yang
    // rusak tidak boleh menggagalkan server yang sudah jalan.
    let env_pairs = sync_providers().unwrap_or_default();
    let synced = env_pairs.len();
    let pw = server_password()?;

    let ws_path: PathBuf = if desired_ws.is_empty() {
        let dir = paths::workspace_current();
        if dir.as_os_str().is_empty() {
            paths::data_dir()?
        } else {
            dir
        }
    } else {
        PathBuf::from(desired_ws)
    };
    let _ = fs::create_dir_all(&ws_path);

    // Env untuk proses serve: password server, kunci provider tersinkron,
    // dan direktori config (`~/.config`) supaya OpenCode membaca
    // opencode.json yang baru ditulis sinkronisasi.
    let mut envs: Vec<(String, String)> = vec![
        ("OPENCODE_DISABLE_AUTOUPDATE".to_string(), "1".to_string()),
        ("OPENCODE_SERVER_PASSWORD".to_string(), pw),
    ];
    envs.extend(env_pairs);
    if let Ok(p) = paths::get() {
        envs.push((
            "XDG_CONFIG_HOME".to_string(),
            p.skills_config_dir.to_string_lossy().to_string(),
        ));
        if let Some(home) = p.skills_config_dir.parent() {
            envs.push(("HOME".to_string(), home.to_string_lossy().to_string()));
        }
    }

    let binary = binary_path()?;
    let log = log_path()?;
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
        let args = [
            "serve".to_string(),
            "--port".to_string(),
            port.to_string(),
            "--hostname".to_string(),
            HOST.to_string(),
        ];
        let proc = match sys::spawn_env(&binary, &args, &ws_path, &envs, Some(&log)) {
            Ok(p) => p,
            Err(e) => {
                last_log = e;
                continue;
            }
        };
        if let Ok(mut guard) = child_slot().lock() {
            *guard = Some(proc);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            // Klaim sukses hanya bila child yang baru kita spawn ini yang
            // menjawab sebagai OpenCode teridentifikasi. Kalau spawn gagal
            // bind karena port sudah dipakai proses lain, child keluar dan
            // running() false — server asing di port itu tidak boleh
            // diklaim sebagai server kita di workspace tujuan.
            // running() dicek **setelah** healthy_on lolos (bukan
            // sebelumnya) supaya klaim sukses tidak dibuat atas child
            // yang keburu keluar di antara dua pemeriksaan itu.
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
            std::thread::sleep(Duration::from_millis(300));
        }
        last_log = log_tail(400);
        stop_child_silent();
    }
    Err(format!(
        "Server gagal start di semua port percobaan. Log terakhir:\n{last_log}"
    ))
}

/// Matikan proses pemilik port listen tertentu (untuk server yatim yang
/// bukan child proses ini). Windows: PowerShell `Stop-Process`.
///
/// Prasyarat pemanggil: listener di port itu sudah teridentifikasi positif
/// sebagai server OpenCode kita ([`PortProbe::Ours`] dari [`probe_port`]).
/// Jangan pernah panggil untuk listener asing/tak teridentifikasi.
#[cfg(windows)]
fn kill_port_owner(port: u16) -> Result<(), String> {
    let script = format!(
        "Get-NetTCPConnection -LocalPort {port} -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty OwningProcess | ForEach-Object {{ Stop-Process -Id $_ -Force -ErrorAction SilentlyContinue }}"
    );
    let data = paths::data_dir()?;
    let args = [
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-Command".to_string(),
        script,
    ];
    let mut proc = sys::spawn_env(Path::new("powershell.exe"), &args, &data, &[], None)?;
    let pipes = proc.take_pipes();
    // Kedua pipe dibaca paralel dengan batas total — pola yang sama
    // dengan capture(). Dulu pembacaan sekuensial + wait() tanpa batas
    // di sini bisa hang di dalam start_inner sambil memegang
    // START_LOCK, membekukan semua start berikutnya selamanya.
    let never_cancelled = AtomicBool::new(false);
    let mut limits = crate::pump::Limits::default();
    limits.timeout = Some(KILL_PORT_OWNER_TIMEOUT);
    let collected = crate::pump::collect(
        pipes,
        &never_cancelled,
        limits,
        &mut |_| {},
        &mut || proc.kill(),
    );
    if collected.timed_out {
        let _ = wait_bounded(&mut proc, CHILD_WAIT_TIMEOUT);
        return Err(format!(
            "PowerShell untuk mematikan server yatim di port {port} melewati batas {} detik",
            KILL_PORT_OWNER_TIMEOUT.as_secs()
        ));
    }
    // Kegagalan kini dilaporkan sebagai Err (dulu selalu Ok apa pun
    // hasil PowerShell). Pemanggilnya (stop_inner(), dipanggil publik
    // lewat stop() maupun start_inner) sudah menangani Err — ini tidak
    // mengubah kontraknya, hanya berhenti berbohong soal keberhasilan.
    let status = match wait_bounded(&mut proc, CHILD_WAIT_TIMEOUT)? {
        Some(s) => s,
        None => {
            proc.kill();
            return Err(format!(
                "PowerShell untuk mematikan server yatim di port {port} tidak selesai dalam {} detik",
                CHILD_WAIT_TIMEOUT.as_secs()
            ));
        }
    };
    if !status.success() {
        let snippet: String = collected.output.trim().chars().take(500).collect();
        return Err(format!(
            "PowerShell gagal mematikan server yatim di port {port} (exit {:?}): {snippet}",
            status.code()
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn kill_port_owner(_port: u16) -> Result<(), String> {
    Err("Tidak bisa mematikan server yatim di platform ini".to_string())
}

/// Matikan server.
///
/// Mengambil `START_LOCK` lebih dulu supaya atomik terhadap
/// `start_inner` (C-I2): Stop yang ditekan selama startup selesai
/// seluruhnya sebelum start (start lalu berjalan sebagai aksi eksplisit
/// berikutnya), atau sesudah start (mematikan server yang baru saja
/// menyala). Tidak ada lagi keadaan "Stop ditekan, server tetap menyala
/// di port cadangan" dari loop kandidat yang menganggap child-nya
/// dibunuh stop() sebagai kegagalan bind lalu mencoba port berikutnya.
///
/// Semantiknya memang membuat `stop()` selama startup yang panjang ikut
/// menunggu sampai start selesai — berbatas, karena semua tunggu di
/// `start_inner` sudah berbatas sejak T2 (loop kandidat per port +
/// tunggu proses berbatas), jadi stop tidak bisa menggantung tanpa
/// batas, hanya tertunda. Itu trade-off yang diterima dibanding flag
/// generasi: flag harus dipolling loop kandidat di tengah spawn/klaim
/// port (keadaan setengah jadi: port sudah diklaim, workspace sudah
/// ditulis) dan tetap butuh kunci untuk menutup celah adopsi; kunci
/// memberi invarian serial sederhana dengan satu titik benar untuk
/// diperiksa. Pemanggil stop() adalah thread latar (tombol Setelan,
/// update, restart OAuth), bukan thread UI, jadi tertundanya tidak
/// membekukan antarmuka.
///
/// Pemanggil internal yang sudah memegang `START_LOCK` (cabang adopsi di
/// `start_inner`) tidak boleh memanggil fungsi ini — ia memanggil
/// [`stop_inner`] langsung. Mutex std tidak reentrant; mengambil kunci
/// yang sama dua kali dari thread yang sama adalah deadlock.
///
/// Fungsi ini sengaja TIDAK digerbang registry turn (`restart_blocked_by`):
/// pemanggilnya adalah aksi eksplisit pengguna/pengelola (tombol Stop
/// Setelan, `update()`), bukan restart otomatis — gerbang hanya berlaku
/// untuk restart otomatis OAuth (T9, lihat [`oauth_poll_and_restart`]).
pub fn stop() -> Result<String, String> {
    let _guard = lock_recover(start_lock());
    stop_inner()
}

/// Badan [`stop`] tanpa pengambilan kunci: pemanggilnya wajib sudah
/// memegang `START_LOCK` (publik `stop()`, atau `start_inner`).
fn stop_inner() -> Result<String, String> {
    if running() {
        stop_child_silent();
        return Ok("Server dimatikan".to_string());
    }
    // Tidak ada child milik proses ini (mis. app baru dibuka): hanya server
    // yatim yang teridentifikasi sebagai milik kita yang boleh dibunuh
    // lewat pemilik portnya. Listener asing/tak teridentifikasi dibiarkan
    // dan dilaporkan apa adanya; server kita yang tetap hidup setelah
    // dicoba dimatikan dilaporkan gagal, bukan sukses.
    let port = current_port();
    match probe_port(port) {
        PortProbe::Ours => {
            kill_port_owner(port)?;
            // Beri waktu proses benar-benar mati sebelum dipanggil "dimatikan".
            let deadline = Instant::now() + Duration::from_secs(3);
            while healthy_on(port) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(200));
            }
            if healthy_on(port) {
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

/// Status engine untuk UI.
#[derive(Clone, Debug)]
pub struct Status {
    pub installed: bool,
    pub running: bool,
    pub healthy: bool,
    /// Apakah child serve milik proses ini terikat Job Object.
    /// `false` hanya bila kita punya child yang hidup tapi pembuatan
    /// job/penempelannya gagal — UI menampilkan peringatan untuk itu
    /// karena turunan proses bisa bertahan setelah Arka ditutup
    /// (stop tetap memakai tree-kill). Tanpa child milik kita
    /// (server adopsi / mati) nilainya `true`: tidak ada yang bocor.
    pub job_attached: bool,
    pub version: Option<String>,
    pub port: u16,
    pub workspace: String,
    pub log_tail: String,
}

pub fn status() -> Status {
    let healthy = healthy_on(current_port());
    let run = running() || healthy;
    Status {
        installed: is_installed(),
        running: run,
        healthy,
        job_attached: job_attached_status(owned_child_attached()),
        version: stored_version().or_else(version),
        port: current_port(),
        workspace: launched_workspace(),
        log_tail: log_tail(2000),
    }
}

// ── Sesi & pesan ────────────────────────────────────────────────────────────

pub fn mapped_session(arka_session: &str) -> Option<String> {
    settings::get(&format!("oc_session_for_{arka_session}")).filter(|v| !v.trim().is_empty())
}

pub fn set_mapped_session(arka_session: &str, oc_session: &str) {
    let _ = settings::set(&format!("oc_session_for_{arka_session}"), oc_session);
}

pub fn clear_mapped_session(arka_session: &str) {
    let _ = settings::set(&format!("oc_session_for_{arka_session}"), "");
}

/// Klasifikasi hasil probe keberadaan sesi (C-I7). Hanya 404 yang berarti
/// "sesi tidak ada"; status lain dan kegagalan transport adalah keadaan
/// sementara/tak diketahui dan WAJIB diteruskan sebagai error — bukan
/// alasan membuang peta sesi yang masih sah.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SessionExistence {
    Exists,
    NotFound,
    Failed(String),
}

/// Fungsi murni (tanpa jaringan): petakan [`HttpOutcome`] probe sesi ke
/// [`SessionExistence`]. 2xx → `Exists`, 404 → `NotFound`, status lain
/// (401/403/5xx/…) atau transport → `Failed` dengan pesan kontrak lama
/// `http_on_port`.
fn classify_session_existence(outcome: &HttpOutcome) -> SessionExistence {
    match outcome {
        HttpOutcome::Ok(_) => SessionExistence::Exists,
        HttpOutcome::Status(404, _) => SessionExistence::NotFound,
        HttpOutcome::Status(status, snippet) => {
            SessionExistence::Failed(http_status_error(*status, snippet))
        }
        HttpOutcome::Transport(e) => SessionExistence::Failed(e.clone()),
    }
}

/// Apakah sesi OpenCode ini masih dikenal server? `Ok(true)` ada,
/// `Ok(false)` pasti tidak ada (404), `Err` = tak diketahui (status lain /
/// transport) — pemanggil tidak boleh menimpa peta sesi pada kasus `Err`.
fn session_exists(oc_session: &str) -> Result<bool, String> {
    let outcome = http_outcome(
        "GET",
        &format!("/api/session/{}", percent_encode(oc_session)),
        "",
        10,
    );
    match classify_session_existence(&outcome) {
        SessionExistence::Exists => Ok(true),
        SessionExistence::NotFound => Ok(false),
        SessionExistence::Failed(e) => Err(e),
    }
}

pub fn create_session() -> Result<String, String> {
    let raw = http("POST", "/api/session", "{}", 30)?;
    let v = data_value(&raw)?;
    let id = str_of(&v, "id");
    if id.is_empty() {
        return Err("Server tidak mengembalikan id sesi".to_string());
    }
    Ok(id)
}

/// Ambil sesi OpenCode yang terpetakan ke sesi Arka ini, buat baru kalau
/// belum ada (atau peta-nya sudah tidak dikenal server).
pub fn get_or_create_mapped_session(arka_session: &str) -> Result<String, String> {
    if let Some(id) = mapped_session(arka_session) {
        // C-I7: error probe (401/5xx/transport) diteruskan apa adanya —
        // peta lama TIDAK ditimpa sesi baru hanya karena server sesaat
        // tak terjangkau. Hanya 404 (`Ok(false)`) yang membuat sesi baru.
        if session_exists(&id)? {
            return Ok(id);
        }
    }
    let id = create_session()?;
    set_mapped_session(arka_session, &id);
    Ok(id)
}

/// Satu pesan dari server OpenCode: user/assistant/note + ringkasan tool.
#[derive(Clone, Debug, PartialEq)]
pub struct OcMessage {
    pub id: String,
    pub kind: String,
    pub text: String,
    pub tools: Vec<String>,
}

fn part_texts(parts: &[Value], ty: &str) -> Vec<String> {
    let mut out = Vec::new();
    for p in parts.iter().filter(|p| str_of(p, "type") == ty) {
        let t = str_of(p, "text");
        if !t.trim().is_empty() {
            out.push(t);
        }
    }
    out
}

fn parse_oc_message(item: &Value) -> Option<OcMessage> {
    let info = item.get("info").unwrap_or(item);
    let id = {
        let a = str_of(info, "id");
        if a.is_empty() {
            str_of(item, "id")
        } else {
            a
        }
    };
    if id.is_empty() {
        return None;
    }
    let kind = {
        let a = str_of(info, "type");
        let b = if a.is_empty() { str_of(info, "role") } else { a };
        if b.is_empty() {
            str_of(item, "type")
        } else {
            b
        }
    };
    let empty: Vec<Value> = Vec::new();
    let parts: &Vec<Value> = item
        .get("parts")
        .and_then(Value::as_array)
        .or_else(|| item.get("content").and_then(Value::as_array))
        .or_else(|| info.get("parts").and_then(Value::as_array))
        .or_else(|| info.get("content").and_then(Value::as_array))
        .unwrap_or(&empty);

    match kind.as_str() {
        "user" => {
            let mut text = str_of(info, "text");
            if text.is_empty() {
                text = str_of(item, "text");
            }
            if text.is_empty() {
                text = part_texts(parts, "text").join("\n");
            }
            if text.trim().is_empty() {
                None
            } else {
                Some(OcMessage {
                    id,
                    kind: "user".to_string(),
                    text,
                    tools: Vec::new(),
                })
            }
        }
        "assistant" => {
            let texts = part_texts(parts, "text");
            let mut tools = Vec::new();
            for p in parts.iter().filter(|p| str_of(p, "type") == "tool") {
                let st = p
                    .get("state")
                    .map(|s| str_of(s, "status"))
                    .unwrap_or_default();
                let nm = {
                    let n = str_of(p, "name");
                    if n.is_empty() {
                        "tool".to_string()
                    } else {
                        n
                    }
                };
                tools.push(if st.is_empty() { nm } else { format!("{nm} ({st})") });
            }
            let err = info
                .get("error")
                .map(|e| str_of(e, "message"))
                .unwrap_or_default();
            let body = texts.join("\n");
            if body.trim().is_empty() && tools.is_empty() {
                if err.trim().is_empty() {
                    None
                } else {
                    Some(OcMessage {
                        id,
                        kind: "assistant".to_string(),
                        text: format!("Error: {err}"),
                        tools,
                    })
                }
            } else {
                Some(OcMessage {
                    id,
                    kind: "assistant".to_string(),
                    text: body,
                    tools,
                })
            }
        }
        "synthetic" | "system" => {
            let mut text = str_of(info, "text");
            if text.is_empty() {
                text = str_of(info, "description");
            }
            if text.is_empty() {
                text = str_of(item, "text");
            }
            if text.trim().is_empty() {
                None
            } else {
                Some(OcMessage {
                    id,
                    kind: "note".to_string(),
                    text,
                    tools: Vec::new(),
                })
            }
        }
        _ => None,
    }
}

/// Ambil pesan satu sesi OpenCode, terlama dulu (server mengembalikan
/// terbaru dulu).
pub fn fetch_messages(oc_session: &str) -> Result<Vec<OcMessage>, String> {
    let raw = http(
        "GET",
        &format!(
            "/api/session/{}/message?limit=200&order=desc",
            percent_encode(oc_session)
        ),
        "",
        30,
    )?;
    let desc = data_array(&raw)?;
    let mut out = Vec::new();
    for item in desc.iter().rev() {
        if let Some(m) = parse_oc_message(item) {
            out.push(m);
        }
    }
    Ok(out)
}

/// Sesi yang sedang aktif di server (untuk tahu turn selesai).
pub fn fetch_active() -> Result<HashSet<String>, String> {
    let raw = http("GET", "/api/session/active", "", 10)?;
    let root = data_value(&raw)?;
    let mut out = HashSet::new();
    match &root {
        Value::Object(map) => {
            for (k, v) in map {
                let ty = str_of(v, "type");
                if ty.is_empty() || ty == "running" || ty == "busy" {
                    out.insert(k.clone());
                }
            }
        }
        Value::Array(arr) => {
            for o in arr {
                let mut id = str_of(o, "id");
                if id.is_empty() {
                    id = str_of(o, "sessionID");
                }
                let mut ty = str_of(o, "type");
                if ty.is_empty() {
                    ty = str_of(o, "status");
                }
                if !id.is_empty() && (ty.is_empty() || ty == "running" || ty == "busy") {
                    out.insert(id);
                }
            }
        }
        _ => {}
    }
    Ok(out)
}

#[derive(Clone, Debug)]
pub struct OcPermission {
    pub id: String,
    pub oc_session: String,
    pub summary: String,
}

/// Permintaan izin generatif pertama yang menunggu, kalau ada.
pub fn fetch_permission(oc_session: &str) -> Result<Option<OcPermission>, String> {
    let raw = http(
        "GET",
        &format!("/api/session/{}/permission", percent_encode(oc_session)),
        "",
        10,
    )?;
    let arr = data_array(&raw)?;
    let Some(o) = arr.first() else {
        return Ok(None);
    };
    let id = str_of(o, "id");
    if id.is_empty() {
        return Ok(None);
    }
    let mut summary = String::new();
    let action = str_of(o, "action");
    if !action.is_empty() {
        summary.push_str(&action);
    }
    let tool = str_of(o, "tool");
    if !tool.is_empty() {
        if !summary.is_empty() {
            summary.push(' ');
        }
        summary.push_str(&tool);
    }
    if let Some(map) = o.as_object() {
        let mut rest = Vec::new();
        for (k, v) in map {
            if k == "id" {
                continue;
            }
            let s = v.to_string();
            if s.chars().count() < 200 {
                rest.push(format!("{k}={s}"));
            }
        }
        if !rest.is_empty() {
            if !summary.is_empty() {
                summary.push_str(" · ");
            }
            summary.push_str(&rest.join(" ").chars().take(280).collect::<String>());
        }
    }
    if summary.trim().is_empty() {
        summary = "Permintaan persetujuan".to_string();
    }
    Ok(Some(OcPermission {
        id,
        oc_session: oc_session.to_string(),
        summary,
    }))
}

pub fn reply_permission(oc_session: &str, permission_id: &str, reply: &str) -> Result<(), String> {
    let body = json!({ "reply": reply }).to_string();
    http(
        "POST",
        &format!(
            "/api/session/{}/permission/{}/reply",
            percent_encode(oc_session),
            percent_encode(permission_id)
        ),
        &body,
        30,
    )?;
    Ok(())
}

// ── Form pertanyaan (question tool v2) ──────────────────────────────────────

#[derive(Clone, Debug)]
pub struct OcOption {
    pub label: String,
    pub value: String,
}

#[derive(Clone, Debug)]
pub struct OcField {
    pub key: String,
    pub title: String,
    pub description: String,
    pub ftype: String,
    pub options: Vec<OcOption>,
    pub required: bool,
}

#[derive(Clone, Debug)]
pub struct OcForm {
    pub id: String,
    pub oc_session: String,
    pub fields: Vec<OcField>,
}

/// Form pertanyaan pertama yang menunggu jawaban, kalau ada.
pub fn fetch_form(oc_session: &str) -> Result<Option<OcForm>, String> {
    let raw = http(
        "GET",
        &format!("/api/session/{}/form", percent_encode(oc_session)),
        "",
        10,
    )?;
    let arr = data_array(&raw)?;
    let Some(o) = arr.first() else {
        return Ok(None);
    };
    let id = str_of(o, "id");
    if id.is_empty() {
        return Ok(None);
    }
    let Some(fields_arr) = o.get("fields").and_then(Value::as_array) else {
        return Ok(None);
    };
    let mut fields = Vec::new();
    for f in fields_arr {
        if f.get("hidden").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let key = str_of(f, "key");
        if key.is_empty() {
            continue;
        }
        let mut options = Vec::new();
        if let Some(opts) = f.get("options").and_then(Value::as_array) {
            for op in opts {
                let v = str_of(op, "value");
                if v.is_empty() {
                    continue;
                }
                let label = {
                    let l = str_of(op, "label");
                    if l.is_empty() { v.clone() } else { l }
                };
                options.push(OcOption { label, value: v });
            }
        }
        let title = {
            let t = str_of(f, "title");
            if t.is_empty() {
                let d = str_of(f, "description");
                if d.is_empty() { key.clone() } else { d }
            } else {
                t
            }
        };
        fields.push(OcField {
            key,
            title,
            description: str_of(f, "description"),
            ftype: {
                let t = str_of(f, "type");
                if t.is_empty() { "string".to_string() } else { t }
            },
            options,
            required: f.get("required").and_then(Value::as_bool).unwrap_or(false),
        });
    }
    if fields.is_empty() {
        return Ok(None);
    }
    Ok(Some(OcForm {
        id,
        oc_session: oc_session.to_string(),
        fields,
    }))
}

pub fn reply_form(oc_session: &str, form_id: &str, answer: &Value) -> Result<(), String> {
    let body = json!({ "answer": answer }).to_string();
    http(
        "POST",
        &format!(
            "/api/session/{}/form/{}/reply",
            percent_encode(oc_session),
            percent_encode(form_id)
        ),
        &body,
        30,
    )?;
    Ok(())
}

// ── Model ───────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OcModel {
    pub id: String,
    pub provider_id: String,
    pub name: String,
}

impl OcModel {
    /// Bentuk entri dropdown: `providerID/modelID`.
    pub fn entry(&self) -> String {
        format!("{}/{}", self.provider_id, self.id)
    }
}

/// Ubah daftar mentah `GET /api/model` menjadi daftar picker.
///
/// Model bawaan server (Console/builtin) didahulukan — sama seperti
/// Android, provider hasil sinkronisasi sendiri (`arka-*`) tidak
/// ditampilkan bila model bawaan ada. Bila model bawaan kosong (mis.
/// belum login Console), model tersinkron dipakai sebagai cadangan supaya
/// picker tidak kosong dan chat tetap bisa memilih model yang memang
/// bisa dijalankan server.
fn parse_models_list(arr: &[Value]) -> Vec<OcModel> {
    let mut builtin: Vec<OcModel> = Vec::new();
    let mut synced: Vec<OcModel> = Vec::new();
    let mut seen_b: HashSet<String> = HashSet::new();
    let mut seen_s: HashSet<String> = HashSet::new();
    for o in arr {
        let mut mid = str_of(o, "modelID");
        if mid.is_empty() {
            mid = str_of(o, "id");
        }
        let pid = str_of(o, "providerID");
        if mid.is_empty() || pid.is_empty() {
            continue;
        }
        let mut m = OcModel {
            id: mid,
            provider_id: pid,
            name: {
                let n = str_of(o, "name");
                if n.is_empty() {
                    str_of(o, "modelID")
                } else {
                    n
                }
            },
        };
        if m.name.is_empty() {
            m.name = m.id.clone();
        }
        if m.provider_id.starts_with("arka-") {
            if seen_s.insert(m.entry()) {
                synced.push(m);
            }
        } else if seen_b.insert(m.entry()) {
            builtin.push(m);
        }
    }
    let mut out = if builtin.is_empty() { synced } else { builtin };
    out.sort_by(|a, b| {
        a.provider_id
            .to_lowercase()
            .cmp(&b.provider_id.to_lowercase())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

/// Ambil daftar model dari server (`GET /api/model`).
pub fn fetch_models() -> Result<Vec<OcModel>, String> {
    let raw = http("GET", "/api/model", "", 30)?;
    let arr = data_array(&raw)?;
    Ok(parse_models_list(&arr))
}

/// Terapkan model sesi di server (bentuk `providerID/modelID`).
///
/// Kontrak no-op lama dipertahankan persis: entri tanpa `/` (termasuk
/// string kosong) langsung `Ok(())` tanpa POST — artinya "pakai model
/// bawaan/last model server". Dari pemanggil satu-satunya sekarang
/// (`run_chat`, yang menerima dari picker di `gui/screens/chat.rs`),
/// kasus itu TIDAK bisa tercapai sebagai `Some(...)`: pemilih hanya
/// menghasilkan `Some` bila string model mengandung `/` apa adanya, atau
/// bila nama/id tanpa `/` ketemu di daftar model lalu dipetakan ke
/// `OcModel::entry()` (selalu berbentuk `providerID/modelID`); string
/// tanpa `/` yang tak ketemu di daftar menjadi `None`, dan model kosong
/// (termasuk picker warisan beda-engine yang dikosongkan) juga `None`.
/// Jadi no-op tanpa `/` hanya hidup sebagai semantik API publik untuk
/// pemanggil programatis, bukan jalur picker. Sebaliknya setiap entri
/// berbentuk `providerID/modelID` yang ditolak server (401/404/5xx/
/// transport) adalah `Err` — pemanggil `run_chat` kini meneruskannya
/// (C-M3) alih-alih diam-diam menjalankan turn dengan model lain.
pub fn apply_model(oc_session: &str, entry: &str) -> Result<(), String> {
    let Some((pid, mid)) = entry.split_once('/') else {
        return Ok(());
    };
    let body = json!({ "model": { "id": mid, "providerID": pid } }).to_string();
    http(
        "POST",
        &format!("/api/session/{}/model", percent_encode(oc_session)),
        &body,
        30,
    )?;
    Ok(())
}

// ── Chat ────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct LocalAttachment {
    pub path: PathBuf,
    pub name: String,
    pub kind: String,
}

#[derive(Clone, Debug)]
pub struct LocalChatJob {
    /// Sesi Arka asal (kunci pemetaan ke sesi OpenCode).
    pub arka_session: String,
    pub workspace: String,
    pub text: String,
    pub attachments: Vec<LocalAttachment>,
    pub model_entry: Option<String>,
}

#[derive(Clone, Debug)]
pub enum ChatEvent {
    Messages(Vec<OcMessage>),
    Permission(OcPermission),
    Form(OcForm),
    Progress(String),
}

fn mime_for(name: &str, kind: &str) -> String {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "pdf" => "application/pdf",
        "txt" | "md" | "json" | "csv" => "text/plain",
        _ => match kind {
            "image" => "image/png",
            "video" => "video/mp4",
            "audio" => "audio/mpeg",
            "text" => "text/plain",
            _ => "application/octet-stream",
        },
    };
    mime.to_string()
}

fn prepare_files(attachments: &[LocalAttachment], emit: &mut dyn FnMut(ChatEvent)) -> Vec<Value> {
    const MAX_BYTES: u64 = 6 * 1024 * 1024;
    let mut out = Vec::new();
    for a in attachments {
        let result = (|| -> Result<String, String> {
            let meta = fs::metadata(&a.path).map_err(|e| e.to_string())?;
            if meta.len() > MAX_BYTES {
                return Err("berkas terlalu besar (>6 MiB)".to_string());
            }
            let bytes = fs::read(&a.path).map_err(|e| e.to_string())?;
            Ok(format!(
                "data:{};base64,{}",
                mime_for(&a.name, &a.kind),
                B64.encode(bytes)
            ))
        })();
        match result {
            Ok(uri) => out.push(json!({ "uri": uri, "name": a.name })),
            Err(e) => emit(ChatEvent::Progress(format!("Lampiran {} dilewati: {e}", a.name))),
        }
    }
    out
}

// ── Keputusan terminal loop polling (C-I5/C-I6) ─────────────────────────────
//
// Sebelum refactor ini loop `run_chat` bisa selesai `Ok` diam-diam pada
// deadline lewat, idle prematur sebelum turn tercatat aktif, dan kegagalan
// fetch pesan yang persisten — UI hanya menerima `Finished` tanpa `Error`
// (engine.rs mengirim Error hanya dari `Err`). Keputusan terminal kini
// satu fungsi murni atas counter/flag loop, dipakai `run_chat` maupun
// `test_chat`, dan diuji sebagai tabel tanpa jaringan/proses.

/// Batas kegagalan fetch beruntun sebelum turn dinyatakan gagal. Empat
/// dipakai untuk `fetch_active` sejak sebelum refactor (dipertahankan);
/// `fetch_messages` kini memakai ambang yang sama supaya kegagalan
/// persistennya tidak lagi ditelan. Counter masing-masing direset oleh
/// fetch sukses pertamanya sendiri.
const POLL_FETCH_FAIL_LIMIT: usize = 4;

/// Poll sukses `fetch_active` yang TIDAK memuat sesi kita, sebelum turn
/// pernah terlihat aktif, yang masih ditoleransi sesudah prompt POST
/// berhasil. Justifikasi angka: siklus poll = sleep 1,5 dtk + waktu
/// request (tipikal sehat di localhost jauh di bawah 1 dtk), jadi 10 poll
/// ≈ 15–20 dtk dinding — lima kali grace lama (2 poll ≈ 3 dtk), jauh di
/// atas registrasi aktif yang seharusnya nyaris seketika setelah POST
/// `Ok`, tetapi jauh di bawah deadline 900 dtk. Jalur fetch yang timeout
/// tidak sampai ke ambang ini: ia berhenti di batas 4 kegagalan beruntun.
const NEVER_ACTIVE_GRACE_POLLS: usize = 10;

/// Idle beruntun sesudah turn pernah aktif yang menandai turn selesai —
/// sama seperti perilaku lama.
const IDLE_COMPLETE_STREAK: usize = 2;

const POLL_DEADLINE_ERROR: &str = "Turn OpenCode melewati batas waktu tanpa selesai dari server.";
const POLL_MESSAGES_ERROR: &str = "Gagal mengambil pesan OpenCode dari server secara beruntun.";
const POLL_ACTIVE_ERROR: &str = "Server OpenCode tidak terjangkau";
const POLL_NEVER_ACTIVE_ERROR: &str =
    "Prompt OpenCode terkirim, tetapi turn tidak pernah mulai di server.";
/// Penjaga invarian (Minor-3 fix round 1): `Continue` seharusnya tidak
/// pernah menjadi keputusan terminal loop. Bila suatu `break` masa depan
/// keliru membawa `Continue` keluar loop, ia wajib gagal keras dengan
/// pesan ini — tidak pernah jatuh ke `Ok` diam-diam.
const POLL_INTERNAL_ERROR: &str = "Keputusan polling tidak terminal (bug internal).";

/// Input murni satu keputusan poll. `polls_since_prompt` adalah jumlah
/// poll `fetch_active` sukses yang tidak memuat sesi ini sebelum sesi
/// pernah terlihat aktif (hanya dihitung sebelum `saw_active`, dan hanya
/// pada poll yang benar-benar memeriksa set aktif — poll yang sedang
/// menunggu kartu izin/form tidak ikut menghitung).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PollInputs {
    cancelled: bool,
    deadline_exceeded: bool,
    messages_fails: usize,
    active_fails: usize,
    saw_active: bool,
    polls_since_prompt: usize,
    idle_streak: usize,
    has_pending: bool,
}

/// Keputusan terminal satu iterasi poll.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PollDecision {
    Continue,
    /// Turn selesai normal (idle sesudah pernah aktif) → `Ok`.
    Complete,
    /// User membatalkan di tengah loop → interrupt + `Ok` diam (semantik
    /// lama dipertahankan: batal oleh user bukan error).
    Cancelled,
    /// Kegagalan → interrupt + `Err`, tidak pernah `Ok` diam.
    Err(String),
}

/// Fungsi murni keputusan terminal loop. Presedensi (sengaja, terdokumentasi
/// di sini dan diuji sebagai tabel):
/// 1. `cancelled` → `Cancelled`, mengalahkan semua counter/deadline —
///    batal oleh user selalu diam dan tidak pernah menjadi error.
/// 2. `deadline_exceeded` → `Err`, bahkan sesudah `saw_active`.
/// 3. Kegagalan fetch beruntun mencapai batas → `Err` (pesan dulu, lalu
///    aktif; keduanya independen).
/// 4. Kartu izin/form tertunda → `Continue` (turn menunggu user; tidak
///    boleh idle-complete maupun never-active di tengah penantian —
///    deadline di atas tetap membatasinya).
/// 5. Belum pernah aktif dan grace poll habis → `Err` (turn tak pernah
///    mulai), BUKAN `Complete` — inilah yang menghilangkan idle-break
///    prematur 2-poll lama.
/// 6. Pernah aktif dan idle beruntun mencapai ambang → `Complete`.
/// 7. Selainnya → `Continue`.
fn poll_decision(input: &PollInputs) -> PollDecision {
    if input.cancelled {
        return PollDecision::Cancelled;
    }
    if input.deadline_exceeded {
        return PollDecision::Err(POLL_DEADLINE_ERROR.to_string());
    }
    if input.messages_fails >= POLL_FETCH_FAIL_LIMIT {
        return PollDecision::Err(POLL_MESSAGES_ERROR.to_string());
    }
    if input.active_fails >= POLL_FETCH_FAIL_LIMIT {
        return PollDecision::Err(POLL_ACTIVE_ERROR.to_string());
    }
    if input.has_pending {
        return PollDecision::Continue;
    }
    if !input.saw_active {
        if input.polls_since_prompt >= NEVER_ACTIVE_GRACE_POLLS {
            return PollDecision::Err(POLL_NEVER_ACTIVE_ERROR.to_string());
        }
        return PollDecision::Continue;
    }
    if input.idle_streak >= IDLE_COMPLETE_STREAK {
        return PollDecision::Complete;
    }
    PollDecision::Continue
}

/// Gerbang batal sebelum prompt (C-I5), sebagai predikat murni supaya
/// titik keputusannya bisa diuji sebagai tabel. `run_chat` memeriksanya
/// dua kali pra-POST: tepat sesudah start kembali, dan tepat sebelum POST
/// prompt. Tunggu `START_LOCK` sendiri tidak bisa disela (diterima sejak
/// T6a) — pemeriksaan kedua inilah yang mencegah prompt yang tak
/// diinginkan terkirim sesudah penantian itu.
fn pre_prompt_cancelled(cancelled: bool) -> bool {
    cancelled
}

/// Minta server menghentikan turn sesi ini; kegagalan diabaikan (server
/// mungkin sudah mati — justru itu penyebab sebagian `Err`).
fn interrupt_session(oc_sid: &str) {
    let _ = http(
        "POST",
        &format!("/api/session/{}/interrupt", percent_encode(oc_sid)),
        "",
        15,
    );
}

/// Apakah snapshot ini memuat teks assistant BARU untuk turn ini
/// (Minor-2 fix round 1)? Murni: `true` hanya bila ada pesan `assistant`
/// berteks non-kosong (sesudah trim) yang id-nya tidak ada di baseline.
/// Baseline adalah himpunan id pesan dari fetch sukses PERTAMA loop
/// `run_chat` — fetch itu sendiri hanya mendefinisikan baseline dan tidak
/// pernah menghasilkan `true` dari helper ini di pemanggilnya, sehingga
/// teks assistant turn-turn sebelumnya pada sesi yang dipakai ulang tidak
/// ikut terhitung. Konsekuensi yang disadari (arah aman, terdokumentasi):
/// bila turn sangat cepat sehingga fetch pertama sudah memuat teks
/// assistant barunya, teks itu masuk baseline, flag tetap `false`, dan
/// bila fetch akhir kemudian gagal jalurnya menjadi `Err` terlihat —
/// bukan `Ok` diam berdasarkan teks yang belum terbukti milik turn ini.
fn turn_has_new_assistant_text(baseline_ids: &HashSet<String>, messages: &[OcMessage]) -> bool {
    messages.iter().any(|m| {
        m.kind == "assistant" && !m.text.trim().is_empty() && !baseline_ids.contains(&m.id)
    })
}

/// Jalankan satu turn chat lewat server OpenCode dan teruskan snapshot pesan
/// + kartu izin/form selagi berjalan. Dipanggil dari thread latar UI.
pub fn run_chat(
    job: &LocalChatJob,
    cancelled: &AtomicBool,
    emit: &mut dyn FnMut(ChatEvent),
) -> Result<(), String> {
    // Daftarkan turn ini SEBELUM meminta start (C-I1), dan biarkan
    // penjaga jatuh di akhir scope: registrasi tercabut pada return
    // normal, early-return `?`, maupun unwind panic — tidak ada jalur
    // keluar yang meninggalkan sesi terdaftar selamanya. Mendaftarkan
    // sebelum start menutup race launch→register: bila dua turn dari
    // workspace berbeda berlomba menyalakan server, yang kalah lock
    // melihat turn pemenang sudah terdaftar saat gilirannya tiba di
    // cabang restart, lalu **menunggu** turn pemenang selesai alih-alih
    // mematikan servernya (dan alih-alih langsung gagal — pengguna bisa
    // chat di sesi lain selagi sesi ini menjawab). Identitas sendiri
    // diteruskan sebagai caller supaya start kita tidak terhalangi
    // pendaftaran sendiri. Flag batal ikut diteruskan supaya tombol
    // Stop bisa membatalkan antrean tunggu ini juga.
    let _in_flight =
        InFlightGuard::register(in_flight_registry(), job.arka_session.clone());
    if let Err(e) = start_for_workspace_as(
        Some(job.arka_session.as_str()),
        &job.workspace,
        Some(cancelled),
    ) {
        // Batal selama menunggu/start tidak boleh tampil sebagai error:
        // semantik lama batal = selesai diam-diam (`Ok`), sama seperti
        // pemeriksaan `pre_prompt_cancelled` tepat di bawah ini.
        if pre_prompt_cancelled(cancelled.load(Ordering::SeqCst)) {
            return Ok(());
        }
        return Err(e);
    }
    // C-I5 (1/2): Stop yang ditekan selama start yang lambat (atau selama
    // menunggu START_LOCK, yang tidak bisa disela) tidak boleh diam-diam
    // berubah menjadi turn yang sungguh berjalan. Belum ada prompt yang
    // terkirim, jadi tidak perlu interrupt — dan tidak ada snapshot yang
    // di-emit. `Ok` diam sama seperti batal di tengah loop.
    if pre_prompt_cancelled(cancelled.load(Ordering::SeqCst)) {
        return Ok(());
    }
    let oc_sid = get_or_create_mapped_session(&job.arka_session)?;
    if let Some(entry) = job.model_entry.as_deref() {
        // C-M3: penolakan model oleh server (401/404/5xx/transport) kini
        // menggugurkan turn SEBELUM prompt, bukan menjalankan model lain
        // secara diam-diam. No-op entri tanpa `/` di dalam `apply_model`
        // dipertahankan (lihat dokumentasinya).
        apply_model(&oc_sid, entry)
            .map_err(|e| format!("Gagal menerapkan model {entry} ke sesi OpenCode: {e}"))?;
    }
    let files = prepare_files(&job.attachments, emit);
    // C-I5 (2/2): periksa lagi tepat sebelum POST prompt — cancel bisa
    // tiba selama get-or-create/apply-model/prepare-files di atas.
    if pre_prompt_cancelled(cancelled.load(Ordering::SeqCst)) {
        return Ok(());
    }
    let mut body = json!({ "text": job.text });
    if !files.is_empty() {
        body["files"] = Value::Array(files);
    }
    http(
        "POST",
        &format!("/api/session/{}/prompt", percent_encode(&oc_sid)),
        &body.to_string(),
        30,
    )?;
    emit(ChatEvent::Progress("OpenCode sedang bekerja…".to_string()));

    let deadline = Instant::now() + Duration::from_secs(900);
    let mut last_perm: Option<String> = None;
    let mut last_form: Option<String> = None;
    let mut idle_streak = 0usize;
    let mut active_fails = 0usize;
    let mut messages_fails = 0usize;
    let mut saw_active = false;
    let mut polls_since_prompt = 0usize;
    // Baseline turn-scoped untuk deteksi teks assistant turn ini
    // (Minor-2): id pesan pada fetch sukses pertama loop ini. Fetch
    // pertama hanya mengisi baseline (bila fetch pertama gagal, baseline
    // tetap `None`/kosong sampai sukses pertama); fetch berikutnya
    // diperiksa terhadapnya lewat `turn_has_new_assistant_text`. Race
    // turn-cepat (fetch pertama sudah memuat balasan baru) membuat flag
    // tetap false — arah aman: fetch akhir yang gagal lalu `Err` terlihat
    // (lihat akhir loop).
    let mut turn_baseline_ids: Option<HashSet<String>> = None;
    let mut emitted_turn_assistant_text = false;
    // Diisi pada setiap jalur `break` di bawah sebelum loop keluar.
    let terminal: PollDecision;
    loop {
        // Batal di awal iterasi: keluar tanpa fetch tambahan, sama seperti
        // perilaku lama. Cancel yang tiba DI TENGAH iterasi ditangkap
        // `poll_decision` di akhir iterasi yang sama.
        if cancelled.load(Ordering::SeqCst) {
            terminal = PollDecision::Cancelled;
            break;
        }
        match fetch_messages(&oc_sid) {
            Ok(msgs) => {
                messages_fails = 0;
                match &turn_baseline_ids {
                    // Fetch sukses pertama turn ini: definisikan baseline
                    // saja, jangan nilai teksnya (bisa milik turn lalu
                    // pada sesi terpakai-ulang, atau race turn-cepat).
                    None => {
                        turn_baseline_ids =
                            Some(msgs.iter().map(|m| m.id.clone()).collect());
                    }
                    Some(baseline) => {
                        if turn_has_new_assistant_text(baseline, &msgs) {
                            emitted_turn_assistant_text = true;
                        }
                    }
                }
                emit(ChatEvent::Messages(msgs));
            }
            // C-I6: kegagalan fetch pesan tidak lagi ditelan diam-diam;
            // ia dihitung dan `poll_decision` menghentikannya pada batas.
            Err(_) => messages_fails += 1,
        }
        // Izin/form: `Err` tetap ditelan per iterasi (keputusan sadar).
        // Satu hiccup fetch kartu tidak boleh membunuh turn yang sehat —
        // poll berikutnya mencoba lagi, dedup kartu tidak berubah pada
        // jalur Err, dan deadline di `poll_decision` tetap menjamin
        // turn yang benar-benar macet karena kartu hilang akhirnya
        // terlihat sebagai `Err` timeout, bukan `Ok` diam. Ketiga fetch
        // ini berbagi server yang sama; bila server mati,
        // `fetch_messages`/`fetch_active` yang menghitung kegagalan.
        match fetch_permission(&oc_sid) {
            Ok(Some(p)) => {
                if last_perm.as_deref() != Some(p.id.as_str()) {
                    last_perm = Some(p.id.clone());
                    emit(ChatEvent::Permission(p));
                }
            }
            Ok(None) => last_perm = None,
            Err(_) => {}
        }
        match fetch_form(&oc_sid) {
            Ok(Some(f)) => {
                if last_form.as_deref() != Some(f.id.as_str()) {
                    last_form = Some(f.id.clone());
                    emit(ChatEvent::Form(f));
                }
            }
            Ok(None) => last_form = None,
            Err(_) => {}
        }
        let has_pending = last_perm.is_some() || last_form.is_some();
        if !has_pending {
            match fetch_active() {
                Ok(active) => {
                    active_fails = 0;
                    if active.contains(&oc_sid) {
                        saw_active = true;
                        idle_streak = 0;
                    } else {
                        idle_streak += 1;
                        if !saw_active {
                            polls_since_prompt += 1;
                        }
                    }
                }
                Err(_) => active_fails += 1,
            }
        } else {
            // Menunggu user menjawab kartu: turn hidup yang tertahan,
            // bukan idle dan bukan "belum pernah mulai" — kedua counter
            // itu dibiarkan, hanya deadline yang membatasinya.
            idle_streak = 0;
        }
        let decision = poll_decision(&PollInputs {
            cancelled: cancelled.load(Ordering::SeqCst),
            deadline_exceeded: Instant::now() >= deadline,
            messages_fails,
            active_fails,
            saw_active,
            polls_since_prompt,
            idle_streak,
            has_pending,
        });
        match decision {
            PollDecision::Continue => {}
            done => {
                terminal = done;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(1500));
    }
    match terminal {
        PollDecision::Cancelled => {
            // Batal oleh user (semantik lama): interrupt + `Ok` diam,
            // fetch akhir tetap dicoba untuk menampilkan keadaan terakhir
            // tapi kegagalannya tidak mengubah hasil diam ini.
            interrupt_session(&oc_sid);
            if let Ok(msgs) = fetch_messages(&oc_sid) {
                emit(ChatEvent::Messages(msgs));
            }
            Ok(())
        }
        PollDecision::Err(message) => {
            // Kegagalan terminal (deadline / fetch beruntun / tak pernah
            // mulai): turn mungkin masih berjalan di server, jadi minta
            // interrupt, coba tampilkan snapshot terakhir apa adanya,
            // lalu kembalikan error utama — fetch akhir yang sukses tidak
            // menutupi penyebab kegagalannya, yang gagal pun tidak.
            interrupt_session(&oc_sid);
            if let Ok(msgs) = fetch_messages(&oc_sid) {
                emit(ChatEvent::Messages(msgs));
            }
            Err(message)
        }
        PollDecision::Complete => {
            // Prinsip fetch akhir: hanya jalur Complete yang nasibnya
            // ditentukan fetch ini. Gagal + belum pernah ada snapshot
            // teks assistant BARU turn ini ter-emit (turn-scoped terhadap
            // baseline fetch pertama, Minor-2) → balasan mungkin hilang
            // → `Err`. Gagal tapi teks assistant baru turn ini sudah
            // pernah tampil → `Ok` (pengguna sudah menerima jawabannya).
            // Sukses → emit + `Ok`.
            match fetch_messages(&oc_sid) {
                Ok(msgs) => {
                    emit(ChatEvent::Messages(msgs));
                    Ok(())
                }
                Err(e) => {
                    if emitted_turn_assistant_text {
                        Ok(())
                    } else {
                        Err(format!(
                            "Turn OpenCode selesai, tetapi balasan akhirnya gagal diambil dari server: {e}"
                        ))
                    }
                }
            }
        }
        // Loop hanya keluar lewat keputusan terminal atau cancel di awal
        // iterasi (yang mengisi `Cancelled`); `Continue` tak tercapai.
        // Minor-3: lengan ini sengaja `Err`, bukan `Ok` — `break` masa
        // depan yang keliru membawa `Continue` keluar loop harus gagal
        // keras dan terlihat, tidak pernah bisa sukses diam-diam.
        PollDecision::Continue => Err(POLL_INTERNAL_ERROR.to_string()),
    }
}

fn last_assistant_text(messages: &[OcMessage]) -> Option<String> {
    messages
        .iter()
        .rev()
        .find(|m| m.kind == "assistant")
        .map(|m| {
            let mut t = m.text.clone();
            if t.trim().is_empty() && !m.tools.is_empty() {
                t = m.tools.join("\n");
            }
            t
        })
        .filter(|t| !t.trim().is_empty())
}

/// Identitas semu tes Setelan di registry turn (T6b/E). Bukan sesi Arka
/// sungguhan; hanya kunci agar restart beda-workspace oleh turn lain
/// ditolak selama tes berjalan, dan start tes sendiri ditolak selama turn
/// nyata lain berjalan — sama seperti `run_chat` untuk sesinya sendiri.
const TEST_CHAT_SESSION_ID: &str = "__test_chat__";

/// Tes chat langsung (kartu Setelan): satu prompt lewat sesi tes khusus.
pub fn test_chat(prompt: &str, workspace: &str) -> Result<String, String> {
    // E (Minor-1 T6a): daftarkan tes ini di registry turn yang sama dengan
    // `run_chat`, SEBELUM meminta start, dan teruskan identitas semu itu
    // sebagai caller supaya start sendiri tidak terhalang pendaftaran
    // sendiri. Trade-off yang disadari: selama tes berjalan, turn nyata
    // lintas-workspace mengantre menunggu tes selesai (bukan membunuh
    // prompt tes di tengah jalan, bukan pula langsung gagal);
    // sebaliknya start tes juga menunggu selama turn nyata
    // lintas-workspace lain berjalan (sudah berlaku sebelumnya lewat
    // `caller = None` pada `start_for_workspace`).
    // Turn se-workspace tidak pernah terpengaruh aturan ini.
    // Tes Setelan tidak punya entri model pilihan pengguna, jadi tidak ada
    // `apply_model` di sini yang perlu diteruskan (C-M3 hanya menyentuh
    // jalur yang benar-benar menerapkan model).
    let _in_flight =
        InFlightGuard::register(in_flight_registry(), TEST_CHAT_SESSION_ID);
    start_for_workspace_as(Some(TEST_CHAT_SESSION_ID), workspace, None)?;
    let oc_sid = match settings::get("oc_test_session").filter(|v| !v.trim().is_empty()) {
        // C-I7: kegagalan probe (status lain/transport) diteruskan —
        // peta `oc_test_session` tidak ditimpa sesi baru karenanya.
        // Hanya 404 (`Ok(false)`) yang membuat sesi tes baru.
        Some(id) if session_exists(&id)? => id,
        _ => {
            let id = create_session()?;
            let _ = settings::set("oc_test_session", &id);
            id
        }
    };
    let body = json!({ "text": prompt }).to_string();
    http(
        "POST",
        &format!("/api/session/{}/prompt", percent_encode(&oc_sid)),
        &body,
        30,
    )?;
    let deadline = Instant::now() + Duration::from_secs(600);
    let mut idle_streak = 0usize;
    let mut active_fails = 0usize;
    let mut saw_active = false;
    let mut polls_since_prompt = 0usize;
    // Diisi pada jalur `break` keputusan terminal di bawah.
    let terminal: PollDecision;
    loop {
        // Semantik terminal sama dengan `run_chat` lewat `poll_decision`
        // yang sama (jalur tes ini tanpa cancel dan tanpa fetch pesan per poll):
        // deadline → Err, fetch aktif beruntun → Err, tak pernah aktif
        // melewati grace → Err, idle sesudah aktif → Complete. Kartu tes
        // karena itu tidak bisa false-succeed pada turn yang mati.
        match fetch_active() {
            Ok(active) => {
                active_fails = 0;
                if active.contains(&oc_sid) {
                    saw_active = true;
                    idle_streak = 0;
                } else {
                    idle_streak += 1;
                    if !saw_active {
                        polls_since_prompt += 1;
                    }
                }
            }
            Err(_) => active_fails += 1,
        }
        let decision = poll_decision(&PollInputs {
            cancelled: false,
            deadline_exceeded: Instant::now() >= deadline,
            messages_fails: 0,
            active_fails,
            saw_active,
            polls_since_prompt,
            idle_streak,
            has_pending: false,
        });
        match decision {
            PollDecision::Continue => {}
            done => {
                terminal = done;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(1500));
    }
    match terminal {
        PollDecision::Err(message) => {
            // Turn tes mungkin masih berjalan di server: minta berhenti,
            // lalu laporkan kegagalannya — jangan lanjut mengambil "balasan"
            // yang bisa jadi sisa prompt tes sebelumnya.
            interrupt_session(&oc_sid);
            return Err(message);
        }
        // Minor-3 (cermin `run_chat`): `Continue` tak tercapai sebagai
        // terminal — loop hanya `break` pada keputusan terminal. Lengan
        // ini dan `Cancelled` (juga tak tercapai di jalur tes: input
        // `cancelled` selalu false) sengaja `Err` internal, bukan jatuh
        // ke fetch akhir/sukses: `break` masa depan yang keliru membawa
        // keputusan non-terminal keluar loop harus gagal keras, tidak
        // pernah sukses diam (apalagi dari balasan sisa turn tes lalu).
        PollDecision::Continue | PollDecision::Cancelled => {
            return Err(POLL_INTERNAL_ERROR.to_string());
        }
        PollDecision::Complete => {}
    }
    // Complete: fetch akhir bersifat menentukan di jalur tes —
    // kegagalannya sudah `?` menjadi `Err`. (Jalur tes tidak punya flag
    // teks-assistant turn-scoped: tidak ada snapshot per-poll yang
    // di-emit di sini, jadi tidak ada yang perlu dibandingkan —
    // fetch akhir yang `?` sudah persis semantik yang benar.)
    let msgs = fetch_messages(&oc_sid)?;
    last_assistant_text(&msgs).ok_or_else(|| "Balasan OpenCode kosong".to_string())
}

// ── Login browser (OpenCode Console saja) ───────────────────────────────────

#[derive(Clone, Debug)]
pub struct Integration {
    pub id: String,
    pub name: String,
    pub connected: bool,
    pub oauth_method: Option<String>,
}

#[derive(Clone, Debug)]
pub struct OAuthAttempt {
    pub attempt_id: String,
    pub url: String,
    pub instructions: String,
    pub mode: String,
    pub integration_id: String,
    /// Workspace yang ditangkap saat begin (T9 fix round 1): poll memakai
    /// workspace ini untuk lookup penanda dan restart, bukan workspace
    /// sesi yang sedang aktif saat poll jalan — sesi bisa berpindah di
    /// belakang attempt yang masih hidup. Kosong hanya pada jalur
    /// constructor lain; poll lalu jatuh ke workspace param-nya.
    pub workspace: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OAuthPoll {
    Pending(String),
    Complete,
    Failed(String),
}

// ── Restart tertunda sesudah login OAuth complete (C-I9/T9) ─────────────────
//
// Login yang complete dan restart server yang memuat kredensial barunya
// adalah dua hasil yang berbeda dan tidak boleh dicampur: dulu, `Complete`
// yang diikuti restart gagal dilaporkan sebagai `Err` (login tampak gagal
// padahal berhasil), lalu poll berikutnya menanyai server yang sudah mati
// dan error selamanya — attempt tidak pernah pulih kecuali user membatalkan
// atau menyalakan server manual. Sekarang, sesudah `Complete` teramati
// sungguhan, kegagalan stop/start dilaporkan sebagai
// `Pending("Login berhasil, tetapi server gagal di-restart: …")` — UI
// mempertahankan attempt pada Pending — dan penanda di bawah membuat poll
// berikutnya langsung mencoba restart lagi TANPA menanyai status auth
// (server bisa sedang mati; menanyainya adalah brick lama). Penanda hanya
// di memori proses: attempt UI juga mati bersama aplikasi, jadi tidak ada
// keadaan yang perlu bertahan lewat restart aplikasi.

/// Penanda "login sudah complete, restart untuk memuat kredensial baru
/// belum berhasil" untuk satu workspace + attempt tertentu.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OAuthPendingRestart {
    workspace: String,
    attempt_id: String,
}

static OAUTH_PENDING_RESTART: OnceLock<Mutex<Option<OAuthPendingRestart>>> = OnceLock::new();

fn oauth_pending_restart_slot() -> &'static Mutex<Option<OAuthPendingRestart>> {
    OAUTH_PENDING_RESTART.get_or_init(|| Mutex::new(None))
}

/// Snapshot penanda untuk workspace ini, bila ada. Workspace dibandingkan
/// sesudah trim, sama seperti normalisasi di `start_inner`.
fn oauth_pending_restart_for(workspace: &str) -> Option<OAuthPendingRestart> {
    let ws = workspace.trim();
    lock_recover(oauth_pending_restart_slot())
        .as_ref()
        .filter(|m| m.workspace == ws)
        .cloned()
}

fn set_oauth_pending_restart(workspace: &str, attempt_id: &str) {
    *lock_recover(oauth_pending_restart_slot()) = Some(OAuthPendingRestart {
        workspace: workspace.trim().to_string(),
        attempt_id: attempt_id.to_string(),
    });
}

/// Cabut penanda tanpa syarat (dipakai jalur begin-login baru).
fn clear_oauth_pending_restart() {
    *lock_recover(oauth_pending_restart_slot()) = None;
}

/// Cabut penanda hanya bila ia milik workspace ini, supaya hasil `false`
/// untuk workspace lain tidak menghapus penanda workspace yang berbeda.
fn clear_oauth_pending_restart_for_workspace(workspace: &str) {
    let ws = workspace.trim();
    let mut slot = lock_recover(oauth_pending_restart_slot());
    if slot.as_ref().is_some_and(|m| m.workspace == ws) {
        *slot = None;
    }
}

/// Cabut penanda hanya bila ia milik attempt yang dibatalkan user —
/// membatalkan attempt lama tidak boleh menghapus penanda attempt lain.
fn clear_oauth_pending_restart_for_attempt(attempt_id: &str) {
    let mut slot = lock_recover(oauth_pending_restart_slot());
    if slot.as_ref().is_some_and(|m| m.attempt_id == attempt_id) {
        *slot = None;
    }
}

/// Workspace efektif satu poll OAuth (T9 fix round 1), sebagai fungsi
/// murni supaya tabelnya bisa diuji: workspace yang ditangkap attempt
/// saat begin selalu menang atas param poll (param UI adalah workspace
/// sesi yang sedang aktif — sesi bisa berpindah di belakang attempt yang
/// hidup, dan restart yang menyasar workspace baru akan gagal engage
/// dengan penanda lama). Param hanya fallback bila attempt tidak membawa
/// workspace (constructor lain). Keduanya di-trim seperti helper penanda;
/// keduanya kosong menghasilkan `""` (workspace global, semantik
/// `start_for_workspace("")`).
fn effective_poll_workspace(attempt_workspace: &str, param_workspace: &str) -> String {
    let attempt_ws = attempt_workspace.trim();
    if !attempt_ws.is_empty() {
        attempt_ws.to_string()
    } else {
        param_workspace.trim().to_string()
    }
}

/// Hasil auth yang relevan untuk keputusan restart OAuth.
///
/// `SkippedForMarker` berarti poll auth tidak ditanya sama sekali karena
/// penanda tertunda sudah ada untuk workspace ini (jalur penanda di
/// `oauth_poll_and_restart`): perlakuannya sama dengan `Complete` untuk
/// restart, tanpa risiko query ke server yang mungkin sedang mati.
#[derive(Clone, Debug, PartialEq, Eq)]
enum OAuthAuthOutcome {
    Complete,
    SkippedForMarker,
    Pending(String),
    Failed(String),
    Err(String),
}

/// Input murni satu keputusan restart OAuth. Sebagian field adalah hasil
/// yang sudah dicatat executor dari panggilan nyata sebelumnya
/// (`stop`/`start`), sebagian snapshot sekali di awal poll (`marker_set`,
/// `blocked`) — supaya urutan keputusan yang sama bisa diuji sebagai tabel
/// tanpa jaringan/proses.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OAuthRestartInputs {
    auth: OAuthAuthOutcome,
    /// Penanda tertunda untuk workspace ini sudah terpasang di awal poll.
    marker_set: bool,
    /// `restart_blocked_by(&in_flight_snapshot(), None)` disnapshot
    /// executor SEKALI sebelum stop apa pun; hanya bermakna selama stop
    /// belum dicoba (sesudah stop berhasil, restart wajib diteruskan).
    blocked: bool,
    /// Hasil `stop()` yang sudah dicatat executor; `None` = belum dicoba.
    stop: Option<Result<(), String>>,
    /// Hasil `start_for_workspace` yang sudah dicatat; `None` = belum
    /// dicoba. Executor hanya mengisinya sesudah stop `Ok`.
    start: Option<Result<(), String>>,
}

/// Langkah berikutnya yang harus dilakukan executor untuk satu keputusan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OAuthRestartStep {
    /// Executor wajib memanggil `stop()` lalu mencatat hasilnya.
    AttemptStop,
    /// Executor wajib memanggil `start_for_workspace(..)` lalu mencatat
    /// hasilnya (hanya sesudah stop `Ok`).
    AttemptStart,
    /// Keputusan selesai: `outcome` adalah hasil poll untuk UI dan
    /// `marker_set_after` adalah transisi penanda yang diterapkan executor.
    Done,
}

/// Keputusan restart OAuth dari [`oauth_restart_decision`].
#[derive(Clone, Debug, PartialEq, Eq)]
struct OAuthRestartDecision {
    step: OAuthRestartStep,
    /// Keadaan penanda untuk workspace ini sesudah keputusan ini.
    /// Bermakna pada langkah `Done`; pada langkah `Attempt*` ia hanya
    /// menggemakan `marker_set` input (belum ada yang berubah) dan
    /// executor tidak menerapkannya.
    marker_set_after: bool,
    /// Hasil poll untuk UI; `Some` hanya pada langkah `Done`.
    outcome: Option<Result<OAuthPoll, String>>,
}

/// Pesan defer gerbang registry (T6a residual): turn lokal sesi lain
/// sedang berjalan, restart ditunda — BUKAN complete (Complete tanpa
/// restart akan menghapus attempt dan melewatkan pemuatan kredensial).
const OAUTH_RESTART_DEFERRED_MESSAGE: &str =
    "Sesi lokal lain sedang berjalan… restart ditunda…";

/// Pesan retry sesudah login teramati complete tetapi restart gagal:
/// login dilaporkan berhasil apa adanya, kegagalan restart terpisah.
fn oauth_restart_retry_message(error: &str) -> String {
    format!("Login berhasil, tetapi server gagal di-restart: {error}. Mencoba lagi…")
}

fn oauth_restart_done(
    marker_set_after: bool,
    outcome: Result<OAuthPoll, String>,
) -> OAuthRestartDecision {
    OAuthRestartDecision {
        step: OAuthRestartStep::Done,
        marker_set_after,
        outcome: Some(outcome),
    }
}

/// Fungsi murni keputusan restart OAuth (C-I9/T9). Presedensi (sengaja,
/// terdokumentasi di sini dan diuji sebagai tabel):
///
/// 1. Auth bukan-`Complete` (dan bukan jalur penanda) → `Done`
///    passthrough persis apa adanya: `Pending`/`Failed` sebagai `Ok`,
///    error transport dari query auth itu sendiri sebagai `Err`.
///    Penanda tidak berubah.
/// 2. `stop` sudah dicatat: `Err` → `Done` `Pending`(retry), penanda
///    dipasang; `Ok` tanpa `start` → `AttemptStart`; `Ok` + `start Ok`
///    → `Done` `Complete`, penanda dicabut; `Ok` + `start Err` → `Done`
///    `Pending`(retry), penanda dipasang. Login yang teramati complete
///    tidak pernah menjadi `Err` hanya karena restart gagal.
/// 3. Belum ada stop dan gerbang registry menolak (`blocked`) → `Done`
///    `Pending`(deferred) SEBELUM stop apa pun: langkahnya `Done`, bukan
///    `AttemptStop`, jadi executor tidak memanggil `stop()` untuk baris
///    ini. Pada jalur auth penanda TIDAK dipasang (server masih hidup;
///    poll berikutnya mengamati `Complete` lagi); pada jalur penanda
///    penanda tetap terpasang.
/// 4. Selainnya → `AttemptStop`.
///
/// Executor ([`oauth_poll_and_restart`]) menerapkan persis langkah ini:
/// ia hanya memanggil `stop()` pada `AttemptStop` dan
/// `start_for_workspace` pada `AttemptStart`, mencatat hasilnya ke input
/// berikutnya, dan pada `Done` menerapkan `marker_set_after` lalu
/// mengembalikan `outcome` apa adanya.
fn oauth_restart_decision(input: &OAuthRestartInputs) -> OAuthRestartDecision {
    match &input.auth {
        OAuthAuthOutcome::Pending(msg) => {
            return oauth_restart_done(
                input.marker_set,
                Ok(OAuthPoll::Pending(msg.clone())),
            );
        }
        OAuthAuthOutcome::Failed(msg) => {
            return oauth_restart_done(
                input.marker_set,
                Ok(OAuthPoll::Failed(msg.clone())),
            );
        }
        OAuthAuthOutcome::Err(e) => {
            return oauth_restart_done(input.marker_set, Err(e.clone()));
        }
        OAuthAuthOutcome::Complete | OAuthAuthOutcome::SkippedForMarker => {}
    }
    if let Some(stop) = &input.stop {
        return match stop {
            Err(e) => oauth_restart_done(
                true,
                Ok(OAuthPoll::Pending(oauth_restart_retry_message(e))),
            ),
            Ok(()) => match &input.start {
                None => OAuthRestartDecision {
                    step: OAuthRestartStep::AttemptStart,
                    marker_set_after: input.marker_set,
                    outcome: None,
                },
                Some(Ok(())) => oauth_restart_done(false, Ok(OAuthPoll::Complete)),
                Some(Err(e)) => oauth_restart_done(
                    true,
                    Ok(OAuthPoll::Pending(oauth_restart_retry_message(e))),
                ),
            },
        };
    }
    if input.blocked {
        return oauth_restart_done(
            input.marker_set,
            Ok(OAuthPoll::Pending(
                OAUTH_RESTART_DEFERRED_MESSAGE.to_string(),
            )),
        );
    }
    OAuthRestartDecision {
        step: OAuthRestartStep::AttemptStop,
        marker_set_after: input.marker_set,
        outcome: None,
    }
}

/// Parse satu `Integration.Info`. Toleran terhadap alias field
/// (`integrationID`/`providerID`, `methodID`) supaya beda bentuk antar
/// versi server tidak membuat daftar terlihat kosong.
fn parse_integration(o: &Value) -> Option<Integration> {
    let mut id = str_of(o, "id");
    if id.is_empty() {
        id = str_of(o, "integrationID");
    }
    if id.is_empty() {
        id = str_of(o, "providerID");
    }
    if id.is_empty() {
        return None;
    }
    let mut oauth_method: Option<String> = None;
    if let Some(methods) = o.get("methods").and_then(Value::as_array) {
        for m in methods {
            if str_of(m, "type") == "oauth" && oauth_method.is_none() {
                let mut mid = str_of(m, "id");
                if mid.is_empty() {
                    mid = str_of(m, "methodID");
                }
                if !mid.is_empty() {
                    oauth_method = Some(mid);
                }
            }
        }
    }
    let connected = match o.get("connections") {
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
        _ => false,
    };
    let name = {
        let n = str_of(o, "name");
        if n.is_empty() {
            let l = str_of(o, "label");
            if l.is_empty() {
                id.clone()
            } else {
                l
            }
        } else {
            n
        }
    };
    Some(Integration {
        id,
        name,
        connected,
        oauth_method,
    })
}

pub fn fetch_integrations() -> Result<Vec<Integration>, String> {
    let raw = http("GET", "/api/integration", "", 30)?;
    let arr = data_array(&raw)?;
    Ok(arr.iter().filter_map(parse_integration).collect())
}

/// Ambil satu integrasi langsung by id — dipakai sebagai jalan cadangan
/// bila daftar integrasi tidak memuat Console (mis. daftar per-lokasi
/// kosong di server Windows, sementara endpoint langsung tetap menjawab).
pub fn fetch_integration(id: &str) -> Result<Integration, String> {
    let raw = http(
        "GET",
        &format!("/api/integration/{}", percent_encode(id)),
        "",
        30,
    )?;
    let v = data_value(&raw)?;
    parse_integration(&v).ok_or_else(|| format!("Integrasi {id} tidak ditemukan di server"))
}

/// Integrasi Console yang ditawarkan: hanya OpenCode Console. Utamakan id
/// persis `opencode` — provider hasil sinkronisasi kita (`arka-*`) juga
/// bernama OpenCode dan tidak punya OAuth.
fn find_console_integration(list: &[Integration]) -> Option<&Integration> {
    list.iter()
        .find(|i| i.id.eq_ignore_ascii_case("opencode"))
        .or_else(|| {
            list.iter().find(|i| {
                !i.id.starts_with("arka-")
                    && (i.name.to_lowercase().contains("console")
                        || i.id.to_lowercase().contains("zen")
                        || i.name.to_lowercase().contains("zen")
                        || i.id.to_lowercase().contains("console"))
            })
        })
        .or_else(|| {
            list.iter().find(|i| {
                !i.id.starts_with("arka-")
                    && (i.name.to_lowercase().contains("opencode")
                        || i.id.to_lowercase().contains("opencode"))
            })
        })
}

fn summarize_integrations(list: &[Integration]) -> String {
    if list.is_empty() {
        return "tidak ada".to_string();
    }
    list.iter()
        .take(12)
        .map(|i| {
            if i.oauth_method.is_some() {
                format!("{} (OAuth)", i.id)
            } else {
                i.id.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Mulai login browser OpenCode Console di server yang sedang berjalan.
///
/// Urutan pencarian: (1) cocokkan di daftar integrasi, (2) probe langsung
/// `GET /api/integration/{id}` untuk id Console yang dikenal — daftar
/// per-lokasi di sebagian server Windows bisa kosong sementara endpoint
/// langsung tetap menjawab.
pub fn begin_oauth() -> Result<OAuthAttempt, String> {
    let list = fetch_integrations().unwrap_or_default();
    let integ = find_console_integration(&list)
        .cloned()
        .or_else(|| -> Option<Integration> {
            for cand in ["opencode", "opencode-console", "opencode-zen", "zen"] {
                if let Ok(info) = fetch_integration(cand) {
                    if info.oauth_method.is_some() {
                        return Some(info);
                    }
                }
            }
            None
        })
        .ok_or_else(|| {
            format!(
                "Integrasi OpenCode Console tidak ditemukan di server ini. Terlihat: {}",
                summarize_integrations(&list)
            )
        })?;
    let method = integ
        .oauth_method
        .ok_or_else(|| "OAuth tidak tersedia untuk integrasi ini".to_string())?;
    let body = json!({ "methodID": method, "answer": {} }).to_string();
    let raw = http(
        "POST",
        &format!(
            "/api/integration/{}/connect/oauth",
            percent_encode(&integ.id)
        ),
        &body,
        30,
    )?;
    let v = data_value(&raw)?;
    let attempt_id = str_of(&v, "attemptID");
    if attempt_id.is_empty() {
        return Err("Server tidak mengembalikan attempt OAuth".to_string());
    }
    let mode = {
        let m = str_of(&v, "mode");
        if m.is_empty() { "auto".to_string() } else { m }
    };
    Ok(OAuthAttempt {
        attempt_id,
        url: str_of(&v, "url"),
        instructions: str_of(&v, "instructions"),
        mode,
        integration_id: integ.id,
        // Diisi `begin_oauth_for_workspace` (satu-satunya pemanggil):
        // begin_oauth tidak tahu workspace pemanggilnya.
        workspace: String::new(),
    })
}

/// Seperti [`begin_oauth`], tapi server dipastikan menyala lebih dulu di
/// workspace sesi aktif supaya lokasi integrasinya benar.
pub fn begin_oauth_for_workspace(workspace: &str) -> Result<OAuthAttempt, String> {
    start_for_workspace(workspace)?;
    let mut attempt = begin_oauth()?;
    // Tangkap workspace attempt sekarang (T9 round 1): poll sesudahnya
    // memakai workspace ini untuk restart, bukan workspace sesi yang
    // kebetulan aktif saat poll jalan. Trim sama seperti helper penanda
    // dan `start_for_workspace_as`.
    attempt.workspace = workspace.trim().to_string();
    // Titik mulai attempt baru (C-I9/T9): sisa restart login sebelumnya
    // yang belum tuntas digantikan attempt ini, yang poll-nya sendiri
    // akan menyelesaikan pemuatan kredensial — penanda lama dicabut di
    // sini, hanya sesudah attempt baru sungguhan lahir.
    clear_oauth_pending_restart();
    Ok(attempt)
}

pub fn oauth_poll(attempt: &OAuthAttempt) -> Result<OAuthPoll, String> {
    let raw = http(
        "GET",
        &format!(
            "/api/integration/{}/connect/oauth/{}",
            percent_encode(&attempt.integration_id),
            percent_encode(&attempt.attempt_id)
        ),
        "",
        15,
    )?;
    let v = data_value(&raw)?;
    let st = str_of(&v, "status");
    let msg = str_of(&v, "message");
    Ok(match st.as_str() {
        "complete" => OAuthPoll::Complete,
        "failed" | "expired" => OAuthPoll::Failed(if msg.is_empty() {
            format!("Login OAuth gagal ({st})")
        } else {
            msg
        }),
        _ => OAuthPoll::Pending(msg),
    })
}

pub fn oauth_complete(attempt: &OAuthAttempt, code: &str) -> Result<(), String> {
    let body = json!({ "code": code.trim() }).to_string();
    http(
        "POST",
        &format!(
            "/api/integration/{}/connect/oauth/{}/complete",
            percent_encode(&attempt.integration_id),
            percent_encode(&attempt.attempt_id)
        ),
        &body,
        30,
    )?;
    Ok(())
}

pub fn oauth_cancel(attempt: &OAuthAttempt) -> Result<(), String> {
    // User membatalkan attempt ini: sisa restart miliknya tidak lagi
    // dikejar (pemanggil UI sudah mencabut attempt lokal sebelum thread
    // ini jalan). Dibersihkan sebelum HTTP supaya tetap bersih walau
    // server sedang mati dan DELETE gagal — justru di keadaan penanda
    // terpasang itulah server sering tidak terjangkau (C-I9/T9).
    clear_oauth_pending_restart_for_attempt(&attempt.attempt_id);
    http(
        "DELETE",
        &format!(
            "/api/integration/{}/connect/oauth/{}",
            percent_encode(&attempt.integration_id),
            percent_encode(&attempt.attempt_id)
        ),
        "",
        15,
    )?;
    Ok(())
}

/// Selesaikan polling login: setelah `complete`, server di-restart agar
/// kredensial baru termuat. Dipakai thread latar UI.
///
/// Login dan restart adalah dua hasil terpisah (C-I9/T9): sesudah
/// `complete` teramati sungguhan, kegagalan stop/start menjadi
/// `Pending("Login berhasil, tetapi server gagal di-restart: …")` dengan
/// penanda tertunda terpasang — tidak pernah `Err` yang menyamar sebagai
/// login gagal. Poll berikutnya dengan penanda terpasang langsung
/// mencoba `stop()` + `start_for_workspace` lagi tanpa menanyai status
/// auth (server bisa sedang mati); stop pada server yang memang mati
/// adalah `Ok` ("Server memang tidak berjalan", [`stop_inner`]), jadi
/// percobaan ulang ini idempoten. `Complete` hanya dikembalikan sesudah
/// urutan stop+start itu sungguh berhasil — tidak pernah dari sekadar
/// adopsi server sehat, karena kredensial baru butuh restart untuk
/// termuat.
///
/// Sebelum stop apa pun, gerbang registry T6a diperiksa dengan pemanggil
/// `None` (residual yang ditunjuk review): bila turn lokal sesi lain
/// sedang berjalan, restart ditunda sebagai `Pending` dan server yang
/// hidup tidak disentuh. Gerbang ini hanya untuk restart otomatis di
/// sini — tombol Stop Setelan dan stop di `update()` adalah aksi
/// eksplisit pengguna dan sengaja tidak digerbang.
pub fn oauth_poll_and_restart(attempt: &OAuthAttempt, workspace: &str) -> Result<OAuthPoll, String> {
    // Workspace efektif (T9 round 1): workspace tertangkap attempt menang
    // atas param. Param yang diteruskan UI adalah workspace sesi yang
    // sedang aktif SAAT poll jalan; tanpa ini, pindah sesi di belakang
    // attempt yang hidup membuat lookup penanda meleset (jalur penanda
    // tidak engage, poll menanyai server mati) dan restart sesudah
    // Complete menyasar workspace yang salah. Semua lookup penanda,
    // set/clear penanda, dan `start_for_workspace` di bawah memakai
    // workspace efektif ini — bukan param mentah.
    let ws_owned = effective_poll_workspace(&attempt.workspace, workspace);
    let ws = ws_owned.as_str();
    let marker_set = oauth_pending_restart_for(ws).is_some();
    let auth = if marker_set {
        // Jalur penanda: JANGAN tanya status auth — server bisa sedang
        // mati justru karena restart terakhir gagal; menanyainya
        // mengembalikan error transport selamanya (brick lama C-I9).
        OAuthAuthOutcome::SkippedForMarker
    } else {
        match oauth_poll(attempt) {
            Ok(OAuthPoll::Complete) => OAuthAuthOutcome::Complete,
            Ok(OAuthPoll::Pending(msg)) => OAuthAuthOutcome::Pending(msg),
            Ok(OAuthPoll::Failed(msg)) => OAuthAuthOutcome::Failed(msg),
            Err(e) => OAuthAuthOutcome::Err(e),
        }
    };
    // Snapshot gerbang registry SEKALI, sebelum stop apa pun, dan hanya
    // bila restart memang mungkin dicoba dari poll ini.
    let blocked = matches!(
        auth,
        OAuthAuthOutcome::Complete | OAuthAuthOutcome::SkippedForMarker
    ) && restart_blocked_by(&in_flight_snapshot(), None);
    let mut stop_result: Option<Result<(), String>> = None;
    let mut start_result: Option<Result<(), String>> = None;
    // Mesin keputusan murni: setiap langkah Attempt* mengisi satu slot
    // hasil yang masih None (lihat `oauth_restart_decision`), jadi loop
    // ini paling banyak tiga putaran dan tidak bisa berputar selamanya.
    // Kunci penanda tidak pernah dipegang melintasi stop/start — helper
    // penanda hanya menguncinya sebentar di awal dan di akhir.
    loop {
        let decision = oauth_restart_decision(&OAuthRestartInputs {
            auth: auth.clone(),
            marker_set,
            blocked,
            stop: stop_result.clone(),
            start: start_result.clone(),
        });
        match decision.step {
            OAuthRestartStep::AttemptStop => {
                stop_result = Some(stop().map(|_| ()));
            }
            OAuthRestartStep::AttemptStart => {
                start_result = Some(start_for_workspace(ws).map(|_| ()));
            }
            OAuthRestartStep::Done => {
                if decision.marker_set_after {
                    set_oauth_pending_restart(ws, &attempt.attempt_id);
                } else {
                    clear_oauth_pending_restart_for_workspace(ws);
                }
                return match decision.outcome {
                    Some(outcome) => outcome,
                    None => Err(
                        "Keputusan restart OAuth tidak membawa hasil (internal)"
                            .to_string(),
                    ),
                };
            }
        }
    }
}

// ── Pekerjaan latar untuk UI ────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JobKind {
    Status,
    Latest,
    Install,
    Update,
    Start,
    Stop,
    Models,
    Load,
    TestChat,
    OAuthBegin,
    OAuthPoll,
    OAuthComplete,
    OAuthCancel,
}

/// Kejadian dari thread engine ke UI.
#[derive(Clone, Debug)]
pub enum JobEvent {
    Progress(i32, String),
    Finished(JobKind, Result<String, String>),
    Status(Status),
    Latest(Result<Latest, String>),
    Models(Result<Vec<OcModel>, String>),
    Loaded(String, Result<Vec<OcMessage>, String>),
    TestChat(Result<String, String>),
    OAuthBegin(Result<OAuthAttempt, String>),
    OAuthPoll(Result<OAuthPoll, String>),
    OAuthComplete(Result<(), String>),
}

pub type JobSender = mpsc::Sender<JobEvent>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_encode_aman_untuk_path() {
        assert_eq!(percent_encode("a b/c"), "a%20b%2Fc");
        assert_eq!(percent_encode("sesi-1_2.3~x"), "sesi-1_2.3~x");
    }

    #[test]
    fn parse_versi_dari_output_binary() {
        assert_eq!(parse_version_core("opencode v2.5.1\n").as_deref(), Some("2.5.1"));
        assert_eq!(parse_version_core("2.0.31").as_deref(), Some("2.0.31"));
        assert_eq!(parse_version_core("tanpa versi"), None);
    }

    #[test]
    fn versi_baru_dikenali() {
        assert!(is_newer("2.5.1", Some("2.0.31")));
        assert!(!is_newer("2.0.31", Some("2.5.1")));
        assert!(!is_newer("2.5.1", Some("2.5.1")));
        assert!(is_newer("2.5.1", None));
    }

    #[test]
    fn pin_hanya_untuk_versi_yang_disematkan() {
        assert_eq!(pinned_for(PKG_X64, PINNED_VERSION), Some(PINNED_X64));
        assert_eq!(pinned_for(PKG_X64, "9.9.9"), None);
        assert_eq!(pinned_for(PKG_ARM64, PINNED_VERSION), Some(PINNED_ARM64));
    }

    #[test]
    fn pesan_diparse_toleran_bentuk() {
        let raw = r#"{"data":[
          {"info":{"id":"m2","type":"assistant"},"parts":[{"type":"text","text":"halo"},{"type":"tool","name":"bash","state":{"status":"completed"}}]},
          {"info":{"id":"m1","type":"user"},"parts":[{"type":"text","text":"hai"}]}
        ]}"#;
        let msgs = {
            // parse lewat helper yang sama dengan fetch_messages, tanpa HTTP.
            let v = data_array(raw).expect("array");
            let mut out = Vec::new();
            for item in v.iter().rev() {
                if let Some(m) = parse_oc_message(item) {
                    out.push(m);
                }
            }
            out
        };
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].kind, "user");
        assert_eq!(msgs[0].text, "hai");
        assert_eq!(msgs[1].kind, "assistant");
        assert_eq!(msgs[1].text, "halo");
        assert_eq!(msgs[1].tools, vec!["bash (completed)".to_string()]);
    }

    #[test]
    fn model_tersaring_dari_provider_sinkron() {
        let raw = r#"{"data":[
          {"id":"gpt-x","providerID":"opencode","name":"GPT X"},
          {"id":"gpt-x","providerID":"arka-abc","name":"arka-abc/gpt-x"},
          {"id":"gpt-x","providerID":"opencode","name":"GPT X"}
        ]}"#;
        let arr = data_array(raw).expect("array");
        let out = parse_models_list(&arr);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].entry(), "opencode/gpt-x");
    }

    #[test]
    fn model_sinkron_dipakai_bila_model_bawaan_kosong() {
        // Tanpa login Console, server bisa hanya mengembalikan model
        // provider tersinkron (`arka-*`). Picker tidak boleh kosong:
        // model itulah cadangan yang bisa dijalankan server.
        let raw = r#"{"data":[
          {"modelID":"gpt-x","providerID":"arka-abc","name":"GPT X"}
        ]}"#;
        let arr = data_array(raw).expect("array");
        let out = parse_models_list(&arr);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].entry(), "arka-abc/gpt-x");
        assert_eq!(out[0].name, "GPT X");
    }

    #[test]
    fn integrasi_diparse_toleran_alias_dan_console_dipilih() {
        let v = json!({
            "integrationID": "opencode",
            "name": "OpenCode Zen",
            "methods": [{ "type": "oauth", "methodID": "oauth-1" }],
            "connections": []
        });
        let i = parse_integration(&v).expect("terparse");
        assert_eq!(i.id, "opencode");
        assert_eq!(i.oauth_method.as_deref(), Some("oauth-1"));
        assert!(!i.connected);

        let arka = Integration {
            id: "arka-abc".to_string(),
            name: "OpenCode".to_string(),
            connected: false,
            oauth_method: None,
        };
        let list = vec![arka, i];
        let chosen = find_console_integration(&list).expect("console terpilih");
        assert_eq!(chosen.id, "opencode");
    }

    #[test]
    fn integrasi_hanya_arka_tidak_dipilih_sebagai_console() {
        let list = vec![Integration {
            id: "arka-abc".to_string(),
            name: "OpenCode".to_string(),
            connected: false,
            oauth_method: None,
        }];
        assert!(find_console_integration(&list).is_none());
        assert_eq!(summarize_integrations(&list), "arka-abc");
        assert_eq!(summarize_integrations(&[]), "tidak ada");
    }

    #[test]
    fn info_opencode_valid_diterima() {
        // Bentuk ServerInfo /api/info: version + pid + urls + paths.tmp,
        // telanjang maupun dibungkus {data: ...} ala server v2.
        let raw = r#"{"version":"2.5.1","pid":1234,"hostname":"PC","urls":["http://127.0.0.1:4096"],"paths":{"tmp":"C:\\Users\\x\\AppData\\Local\\Temp"}}"#;
        assert!(is_opencode_info_payload(raw));
        let wrapped = r#"{"data":{"version":"2.5.1","pid":1234,"urls":["http://127.0.0.1:4096"],"paths":{"tmp":"/tmp"}}}"#;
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
        // JSON lain yang tidak lengkap sebagai ServerInfo tidak boleh lolos
        // hanya karena punya satu field yang mirip.
        assert!(!is_opencode_info_payload(r#"{"status":"ok"}"#));
        assert!(!is_opencode_info_payload(r#"{"version":"2.5.1"}"#));
        assert!(!is_opencode_info_payload(
            r#"{"version":"2.5.1","pid":"1234","urls":["http://127.0.0.1:4096"],"paths":{"tmp":"/tmp"}}"#
        ));
        assert!(!is_opencode_info_payload(
            r#"{"version":"2.5.1","pid":1234,"urls":["http://127.0.0.1:4096"],"paths":{"home":"/tmp"}}"#
        ));
    }

    #[test]
    fn job_attached_status_default_true_tanpa_child() {
        // Tanpa child milik kita (adopsi/mati): tidak ada peringatan.
        assert!(job_attached_status(None));
        assert!(job_attached_status(Some(true)));
        // Child hidup tapi tidak terikat Job: harus terlihat false.
        assert!(!job_attached_status(Some(false)));
    }

    #[test]
    fn poll_until_berhenti_saat_probe_benar() {
        let mut calls = 0;
        let ok = poll_until(Duration::from_secs(5), Duration::from_millis(1), || {
            calls += 1;
            calls >= 3
        });
        assert!(ok);
        assert_eq!(calls, 3);
    }

    #[test]
    fn poll_until_berhenti_saat_timeout() {
        let started = Instant::now();
        let ok = poll_until(
            Duration::from_millis(60),
            Duration::from_millis(10),
            || false,
        );
        assert!(!ok);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "poll_until harus berhenti di tenggatnya sendiri"
        );
    }

    #[test]
    fn batas_proses_selalu_terbatas_dan_masuk_akal() {
        // Pengaman regresi: tidak ada batas proses yang boleh tak
        // terbatas atau menyempit jadi tak berguna.
        for budget in [CAPTURE_TIMEOUT, KILL_PORT_OWNER_TIMEOUT] {
            assert!(
                budget.as_secs() >= 10 && budget.as_secs() <= 60,
                "budget proses di luar rentang wajar: {budget:?}"
            );
        }
        assert!(CHILD_WAIT_TIMEOUT.as_secs() >= 1 && CHILD_WAIT_TIMEOUT.as_secs() <= 30);
        assert!(CHILD_WAIT_POLL < CHILD_WAIT_TIMEOUT);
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
        // Tabel keputusan C-I1: restart beda workspace hanya ditolak bila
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
        // Caller None (load/model/OAuth/start manual): turn apa pun
        // menghalangi.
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
        // Child hidup, turn sesi lain jalan, pemanggil tanpa turn
        // (load/model): dilindungi.
        assert!(live_child_protected_by_turns(&set(&["sesi-a"]), None, true));
        // Child hidup, turn hanya milik pemanggil (belum prompt):
        // respawn aman, tidak dilindungi.
        assert!(!live_child_protected_by_turns(
            &set(&["sesi-a"]),
            Some("sesi-a"),
            true
        ));
        // Child hidup, diri sendiri + sesi lain: dilindungi.
        assert!(live_child_protected_by_turns(
            &set(&["sesi-a", "sesi-b"]),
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
    fn tunggu_turn_lain_bebas_langsung_bila_registry_bersih() {
        // Tidak ada turn lain: tunggu tidak boleh menunggu sama sekali,
        // termasuk bila yang terdaftar hanya milik pemanggil sendiri.
        let bebas = wait_until_unblocked(
            || HashSet::new(),
            Some("sesi-b"),
            None,
            Duration::from_secs(5),
            Duration::from_millis(1),
        );
        assert!(bebas);

        let milik_sendiri = wait_until_unblocked(
            || HashSet::from(["sesi-b".to_string()]),
            Some("sesi-b"),
            None,
            Duration::from_secs(5),
            Duration::from_millis(1),
        );
        assert!(milik_sendiri);
    }

    #[test]
    fn tunggu_turn_lain_menunggu_sampai_turn_itu_selesai() {
        // Inti perbaikan "chat di sesi lain tidak bisa": turn sesi-b
        // yang start-nya terhalang turn sesi-a harus MENUNGGU sesi-a
        // selesai, bukan langsung gagal. Snapshot palsu: sesi-a ada
        // untuk dua poll pertama, lalu hilang (turn-nya selesai).
        use std::sync::atomic::AtomicUsize;
        let calls = AtomicUsize::new(0);
        let bebas = wait_until_unblocked(
            || {
                let n = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n < 2 {
                    HashSet::from(["sesi-a".to_string(), "sesi-b".to_string()])
                } else {
                    HashSet::from(["sesi-b".to_string()])
                }
            },
            Some("sesi-b"),
            None,
            Duration::from_secs(5),
            Duration::from_millis(1),
        );
        assert!(bebas, "turn lain selesai -> pemanggil harus dibebaskan");
        assert!(
            calls.load(std::sync::atomic::Ordering::SeqCst) >= 3,
            "harus benar-benar menunggu beberapa poll, bukan lolos instan"
        );
    }

    #[test]
    fn tunggu_turn_lain_gagal_setelah_batas_waktu() {
        // Turn lain tidak selesai juga: tunggu berhenti di tenggatnya
        // sendiri (bukan menggantung selamanya), dan hasilnya gagal
        // sehingga start_inner menolak restart.
        let started = Instant::now();
        let bebas = wait_until_unblocked(
            || HashSet::from(["sesi-a".to_string()]),
            Some("sesi-b"),
            None,
            Duration::from_millis(50),
            Duration::from_millis(5),
        );
        assert!(!bebas);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "tunggu harus berhenti di tenggatnya sendiri"
        );
        // Batas produksi memang lebih panjang dari deadline turn (900 dtk).
        assert!(
            RESTART_WAIT_TIMEOUT.as_secs() > 900,
            "batas tunggu harus melewati deadline turn: {RESTART_WAIT_TIMEOUT:?}"
        );
    }

    #[test]
    fn tunggu_turn_lain_berhenti_saat_dibatalkan() {
        // Tombol Stop selama antre: tunggu berhenti cepat, hasilnya
        // gagal — `run_chat` mengubahnya menjadi selesai diam-diam
        // lewat pemeriksaan flag batalnya sendiri.
        let cancelled = AtomicBool::new(true);
        let bebas = wait_until_unblocked(
            || HashSet::from(["sesi-a".to_string()]),
            Some("sesi-b"),
            Some(&cancelled),
            Duration::from_secs(60),
            Duration::from_millis(5),
        );
        assert!(!bebas);
    }

    #[test]
    fn penjaga_registrasi_daftar_dan_cabut() {
        let reg = Arc::new(Mutex::new(HashSet::new()));
        let ga = InFlightGuard::register(Arc::clone(&reg), "sesi-a");
        let gb = InFlightGuard::register(Arc::clone(&reg), "sesi-b");
        {
            let g = lock_recover(&reg);
            assert!(g.contains("sesi-a") && g.contains("sesi-b"));
            assert_eq!(g.len(), 2);
        }
        // Menjatuhkan penjaga satu sesi hanya mencabut sesinya sendiri.
        drop(ga);
        {
            let g = lock_recover(&reg);
            assert!(!g.contains("sesi-a"));
            assert!(g.contains("sesi-b"));
        }
        drop(gb);
        assert!(lock_recover(&reg).is_empty());
    }

    #[test]
    fn penjaga_tercabut_saat_unwind_panic() {
        // Meniru pola uji TurnGuard T3: registrasi wajib tercabut saat
        // thread pemiliknya panic (unwind melewati scope penjaga),
        // bukan tertinggal selamanya sampai restart ditolak permanen.
        let reg = Arc::new(Mutex::new(HashSet::new()));
        let reg_thread = Arc::clone(&reg);
        let handle = std::thread::spawn(move || {
            let _guard = InFlightGuard::register(reg_thread, "sesi-panic");
            assert!(lock_recover(&_guard.registry).contains("sesi-panic"));
            panic!("simulasi panic di tengah run_chat");
        });
        assert!(handle.join().is_err(), "thread uji harus benar-benar panic");
        assert!(
            lock_recover(&reg).is_empty(),
            "registrasi harus tercabut oleh Drop saat unwind"
        );
    }

    #[test]
    fn stop_menunggu_start_lock() {
        // C-I2: stop() publik terblokir selama START_LOCK dipegang
        // (startup sedang berjalan) dan selesai setelah kunci dilepas —
        // serialisasi penuh, bukan interleave. Hasil stop() sendiri
        // tidak diasersikan: di binary uji DB tidak diinisialisasi,
        // jadi probe port berakhir Absent ("memang tidak berjalan");
        // yang diuji adalah penahanannya oleh kunci, bukan isinya.
        let _hold = lock_recover(start_lock());
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let _ = tx.send(stop());
        });
        match rx.recv_timeout(Duration::from_millis(300)) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            other => panic!(
                "stop() harus terblokir oleh START_LOCK, tapi selesai duluan: {other:?}"
            ),
        }
        drop(_hold);
        rx.recv_timeout(Duration::from_secs(10))
            .expect("stop() harus selesai setelah START_LOCK dilepas");
        handle.join().expect("thread stop harus selesai");
    }

    /// Input poll sehat sebagai titik awal tabel: turn aktif, tak ada
    /// kegagalan, belum idle/deadline/cancel/kartu tertunda.
    fn poll_inputs() -> PollInputs {
        PollInputs {
            cancelled: false,
            deadline_exceeded: false,
            messages_fails: 0,
            active_fails: 0,
            saw_active: true,
            polls_since_prompt: 0,
            idle_streak: 0,
            has_pending: false,
        }
    }

    #[test]
    fn tabel_keputusan_poll_cancel_menang_atas_semua() {
        // Presedensi 1: cancel oleh user selalu diam (`Cancelled` → Ok),
        // bahkan ketika deadline lewat DAN semua counter kegagalan penuh
        // DAN turn tak pernah mulai — tidak pernah menjadi `Err`.
        let mut i = poll_inputs();
        i.cancelled = true;
        i.deadline_exceeded = true;
        i.messages_fails = 99;
        i.active_fails = 99;
        i.saw_active = false;
        i.polls_since_prompt = 99;
        i.idle_streak = 99;
        assert_eq!(poll_decision(&i), PollDecision::Cancelled);
    }

    #[test]
    fn tabel_keputusan_poll_deadline_jadi_err_bahkan_sesudah_aktif() {
        // Presedensi 2 (C-I6): deadline lewat tidak lagi jatuh ke `Ok`.
        let mut i = poll_inputs();
        i.deadline_exceeded = true;
        assert_eq!(
            poll_decision(&i),
            PollDecision::Err(POLL_DEADLINE_ERROR.to_string())
        );
        // Juga sebelum pernah aktif.
        i.saw_active = false;
        assert_eq!(
            poll_decision(&i),
            PollDecision::Err(POLL_DEADLINE_ERROR.to_string())
        );
        // Dan kartu tertunda tidak menyelamatkannya dari deadline.
        i.has_pending = true;
        assert_eq!(
            poll_decision(&i),
            PollDecision::Err(POLL_DEADLINE_ERROR.to_string())
        );
    }

    #[test]
    fn tabel_keputusan_poll_kegagalan_fetch_beruntun_jadi_err() {
        // C-I6: ambang literal 4 untuk fetch pesan (baru) dan fetch aktif
        // (lama), independen; di bawah ambang tetap lanjut.
        let mut i = poll_inputs();
        i.messages_fails = 3;
        assert_eq!(poll_decision(&i), PollDecision::Continue);
        i.messages_fails = 4;
        assert_eq!(
            poll_decision(&i),
            PollDecision::Err(POLL_MESSAGES_ERROR.to_string())
        );

        let mut i = poll_inputs();
        i.active_fails = 3;
        assert_eq!(poll_decision(&i), PollDecision::Continue);
        i.active_fails = 4;
        assert_eq!(
            poll_decision(&i),
            PollDecision::Err(POLL_ACTIVE_ERROR.to_string())
        );
        // Pesan kegagalan aktif lama dipertahankan persis.
        assert_eq!(POLL_ACTIVE_ERROR, "Server OpenCode tidak terjangkau");
    }

    #[test]
    fn tabel_keputusan_poll_tak_pernah_aktif_grace_lalu_err() {
        // C-I6 grace: idle 2 poll SEBELUM pernah aktif bukan lagi
        // `Complete` (bug lama: silent Ok). Di dalam grace → Continue;
        // grace habis → Err "tidak pernah mulai".
        let mut i = poll_inputs();
        i.saw_active = false;
        i.idle_streak = 2;
        i.polls_since_prompt = 9;
        assert_eq!(poll_decision(&i), PollDecision::Continue);
        i.polls_since_prompt = 10;
        assert_eq!(
            poll_decision(&i),
            PollDecision::Err(POLL_NEVER_ACTIVE_ERROR.to_string())
        );
    }

    #[test]
    fn tabel_keputusan_poll_idle_sesudah_aktif_complete() {
        // Happy path selesai: pernah aktif lalu idle beruntun → Complete.
        let mut i = poll_inputs();
        i.idle_streak = 1;
        assert_eq!(poll_decision(&i), PollDecision::Continue);
        i.idle_streak = 2;
        assert_eq!(poll_decision(&i), PollDecision::Complete);
        // Polls-since-prompt tak relevan lagi sesudah pernah aktif.
        i.polls_since_prompt = 999;
        assert_eq!(poll_decision(&i), PollDecision::Complete);
    }

    #[test]
    fn tabel_keputusan_poll_lanjut_dan_kartu_tertunda() {
        // Turn sehat yang masih aktif: Continue.
        assert_eq!(poll_decision(&poll_inputs()), PollDecision::Continue);
        // Belum pernah aktif tetapi masih dalam grace: Continue.
        let mut i = poll_inputs();
        i.saw_active = false;
        i.polls_since_prompt = 1;
        assert_eq!(poll_decision(&i), PollDecision::Continue);
        // Kartu izin/form tertunda menahan penyelesaian apa pun (turn
        // menunggu jawaban user) — tanpa cancel/deadline/kegagalan.
        let mut i = poll_inputs();
        i.has_pending = true;
        i.idle_streak = 99;
        assert_eq!(poll_decision(&i), PollDecision::Continue);
        let mut i = poll_inputs();
        i.has_pending = true;
        i.saw_active = false;
        i.polls_since_prompt = 999;
        assert_eq!(poll_decision(&i), PollDecision::Continue);
    }

    #[test]
    fn ambang_poll_terpin_literal() {
        // Minor-1 fix round 1: konstanta ambang dipin ke nilai literal
        // yang dijustifikasi di definisinya — perubahan ambang apa pun
        // harus disengaja dan terlihat di sini, bukan bergeser diam-diam
        // lewat konstruksi CONST-1 di tabel keputusan.
        assert_eq!(POLL_FETCH_FAIL_LIMIT, 4);
        assert_eq!(IDLE_COMPLETE_STREAK, 2);
        assert_eq!(NEVER_ACTIVE_GRACE_POLLS, 10);
    }

    #[test]
    fn tabel_keputusan_poll_presedensi_tambahan() {
        // (a) Fetch gagal mencapai ambang mengalahkan kartu tertunda:
        // pending TIDAK menyelamatkan turn dari kegagalan fetch.
        let mut i = poll_inputs();
        i.has_pending = true;
        i.messages_fails = 4;
        assert_eq!(
            poll_decision(&i),
            PollDecision::Err(POLL_MESSAGES_ERROR.to_string())
        );
        let mut i = poll_inputs();
        i.has_pending = true;
        i.active_fails = 4;
        assert_eq!(
            poll_decision(&i),
            PollDecision::Err(POLL_ACTIVE_ERROR.to_string())
        );
        // (b) Kedua counter penuh: pesan error FETCH_PESAN yang menang
        // (identitas pesan diasersikan, bukan sekadar "ada Err").
        let mut i = poll_inputs();
        i.messages_fails = 4;
        i.active_fails = 4;
        let d = poll_decision(&i);
        assert_eq!(d, PollDecision::Err(POLL_MESSAGES_ERROR.to_string()));
        assert_ne!(d, PollDecision::Err(POLL_ACTIVE_ERROR.to_string()));
        // (c) Cancel + kartu tertunda: tetap `Cancelled` (diam), pending
        // tidak mengubah nasib cancel.
        let mut i = poll_inputs();
        i.cancelled = true;
        i.has_pending = true;
        assert_eq!(poll_decision(&i), PollDecision::Cancelled);
    }

    #[test]
    fn tabel_deteksi_teks_assistant_turn_baru() {
        // Minor-2: deteksi turn-scoped murni terhadap baseline id dari
        // fetch sukses pertama `run_chat`.
        fn oc_msg(id: &str, kind: &str, text: &str, tools: &[&str]) -> OcMessage {
            OcMessage {
                id: id.to_string(),
                kind: kind.to_string(),
                text: text.to_string(),
                tools: tools.iter().map(|t| t.to_string()).collect(),
            }
        }
        let baseline: HashSet<String> = ["m1".to_string(), "m2".to_string()]
            .into_iter()
            .collect();
        // Hanya teks baseline (turn lalu di sesi terpakai-ulang): false.
        assert!(!turn_has_new_assistant_text(
            &baseline,
            &[oc_msg("m1", "assistant", "jawaban turn lalu", &[])],
        ));
        // Id baru dengan teks assistant: true.
        assert!(turn_has_new_assistant_text(
            &baseline,
            &[
                oc_msg("m1", "assistant", "jawaban turn lalu", &[]),
                oc_msg("m3", "assistant", "jawaban turn ini", &[]),
            ],
        ));
        // Id baru tool-only (teks kosong/whitespace): false.
        assert!(!turn_has_new_assistant_text(
            &baseline,
            &[
                oc_msg("m1", "assistant", "jawaban turn lalu", &[]),
                oc_msg("m3", "assistant", "   ", &["bash (completed)"]),
            ],
        ));
        // Baseline kosong + teks assistant: true (sesi benar-benar baru).
        assert!(turn_has_new_assistant_text(
            &HashSet::new(),
            &[oc_msg("m9", "assistant", "halo", &[])],
        ));
        // Id baru berjenis user dengan teks: false (bukan assistant).
        assert!(!turn_has_new_assistant_text(
            &baseline,
            &[oc_msg("m3", "user", "pesan user baru", &[])],
        ));
    }

    #[test]
    fn tabel_klasifikasi_session_exists() {
        // C-I7: hanya 2xx dan 404 yang pasti; sisanya gagal-teruskan.
        assert_eq!(
            classify_session_existence(&HttpOutcome::Ok("{}".to_string())),
            SessionExistence::Exists
        );
        assert_eq!(
            classify_session_existence(&HttpOutcome::Status(404, "not found".to_string())),
            SessionExistence::NotFound
        );
        for code in [500u16, 401, 403, 502] {
            assert!(
                matches!(
                    classify_session_existence(&HttpOutcome::Status(code, "x".to_string())),
                    SessionExistence::Failed(_)
                ),
                "status {code} harus Failed, bukan NotFound/Exists"
            );
        }
        // Transport diteruskan verbatim (pesan kontrak lama http_on_port).
        assert_eq!(
            classify_session_existence(&HttpOutcome::Transport(
                "Server OpenCode tidak terjangkau: timeout".to_string()
            )),
            SessionExistence::Failed(
                "Server OpenCode tidak terjangkau: timeout".to_string()
            )
        );
        // Kegagalan status membawa string kontrak lama "HTTP {status}: …".
        match classify_session_existence(&HttpOutcome::Status(500, "boom".to_string())) {
            SessionExistence::Failed(e) => {
                assert!(e.starts_with("HTTP 500"), "pesan status lama: {e}");
                assert!(e.contains("boom"), "cuplikan body ikut terbawa: {e}");
            }
            other => panic!("500 harus Failed, dapat {other:?}"),
        }
    }

    #[test]
    fn format_error_status_mempertahankan_kontrak_lama() {
        // `http_on_port` lama: `HTTP {status}: {snippet}` dengan tampilan
        // reqwest ("404 Not Found"); probe_port bergantung pada awalan ini.
        assert_eq!(
            http_status_error(404, "hilang"),
            "HTTP 404 Not Found: hilang"
        );
        assert!(http_status_error(500, "").starts_with("HTTP 500"));
    }

    #[test]
    fn tabel_gerbang_batal_sebelum_prompt() {
        // C-I5: titik keputusan pra-POST sebagai predikat murni.
        assert!(pre_prompt_cancelled(true));
        assert!(!pre_prompt_cancelled(false));
    }

    #[test]
    fn identitas_tes_chat_sintetis_untuk_registry() {
        // E: id semu tes terdaftar sebagai "sesi lain" bagi turn nyata
        // (restart lintas-workspace turn nyata ditolak selama tes jalan)
        // dan turn nyata terdaftar menghalangi restart tes
        // (restart_blocked_by dengan caller = id semu ini).
        let set = |ids: &[&str]| -> HashSet<String> {
            ids.iter().map(|i| i.to_string()).collect()
        };
        assert_eq!(TEST_CHAT_SESSION_ID, "__test_chat__");
        assert!(restart_blocked_by(
            &set(&[TEST_CHAT_SESSION_ID]),
            Some("sesi-nyata")
        ));
        assert!(restart_blocked_by(
            &set(&["sesi-nyata"]),
            Some(TEST_CHAT_SESSION_ID)
        ));
        assert!(!restart_blocked_by(
            &set(&[TEST_CHAT_SESSION_ID]),
            Some(TEST_CHAT_SESSION_ID)
        ));
    }

    fn oauth_restart_inputs(
        auth: OAuthAuthOutcome,
        marker_set: bool,
        blocked: bool,
        stop: Option<Result<(), String>>,
        start: Option<Result<(), String>>,
    ) -> OAuthRestartInputs {
        OAuthRestartInputs {
            auth,
            marker_set,
            blocked,
            stop,
            start,
        }
    }

    #[test]
    fn tabel_restart_oauth_complete() {
        // C-I9/T9 jalur auth: Complete teramati sungguhan, belum ada penanda.
        let complete = OAuthAuthOutcome::Complete;
        // Complete + tergerbang registry: Pending deferred SEBELUM stop —
        // langkahnya Done (bukan AttemptStop), jadi executor tidak
        // memanggil stop() untuk baris ini; penanda TIDAK dipasang.
        let d = oauth_restart_decision(&oauth_restart_inputs(
            complete.clone(),
            false,
            true,
            None,
            None,
        ));
        assert_eq!(d.step, OAuthRestartStep::Done);
        assert_ne!(d.step, OAuthRestartStep::AttemptStop);
        assert!(!d.marker_set_after);
        assert_eq!(
            d.outcome,
            Some(Ok(OAuthPoll::Pending(
                "Sesi lokal lain sedang berjalan… restart ditunda…".to_string()
            )))
        );
        // Complete + tidak tergerbang, stop belum dicoba: AttemptStop.
        let d = oauth_restart_decision(&oauth_restart_inputs(
            complete.clone(),
            false,
            false,
            None,
            None,
        ));
        assert_eq!(d.step, OAuthRestartStep::AttemptStop);
        assert_eq!(d.outcome, None);
        // Complete + stop Err: login dilaporkan berhasil sebagai Pending
        // retry (bukan Err) dan penanda dipasang; start tidak dicoba.
        let d = oauth_restart_decision(&oauth_restart_inputs(
            complete.clone(),
            false,
            false,
            Some(Err("stop mati total".to_string())),
            None,
        ));
        assert_eq!(d.step, OAuthRestartStep::Done);
        assert!(d.marker_set_after);
        assert_eq!(
            d.outcome,
            Some(Ok(OAuthPoll::Pending(
                "Login berhasil, tetapi server gagal di-restart: stop mati total. Mencoba lagi…"
                    .to_string()
            )))
        );
        // Complete + stop Ok, start belum dicoba: AttemptStart.
        let d = oauth_restart_decision(&oauth_restart_inputs(
            complete.clone(),
            false,
            false,
            Some(Ok(())),
            None,
        ));
        assert_eq!(d.step, OAuthRestartStep::AttemptStart);
        assert_eq!(d.outcome, None);
        // Complete + stop Ok + start Err: Pending retry, penanda dipasang.
        let d = oauth_restart_decision(&oauth_restart_inputs(
            complete.clone(),
            false,
            false,
            Some(Ok(())),
            Some(Err("start gagal".to_string())),
        ));
        assert_eq!(d.step, OAuthRestartStep::Done);
        assert!(d.marker_set_after);
        assert_eq!(
            d.outcome,
            Some(Ok(OAuthPoll::Pending(
                "Login berhasil, tetapi server gagal di-restart: start gagal. Mencoba lagi…"
                    .to_string()
            )))
        );
        // Complete + stop Ok + start Ok: Complete, penanda dicabut.
        let d = oauth_restart_decision(&oauth_restart_inputs(
            complete,
            false,
            false,
            Some(Ok(())),
            Some(Ok(())),
        ));
        assert_eq!(d.step, OAuthRestartStep::Done);
        assert!(!d.marker_set_after);
        assert_eq!(d.outcome, Some(Ok(OAuthPoll::Complete)));
    }

    #[test]
    fn tabel_restart_oauth_jalur_penanda() {
        // C-I9/T9 jalur penanda: auth dilewati (SkippedForMarker),
        // penanda terpasang di awal poll.
        let marker = OAuthAuthOutcome::SkippedForMarker;
        // Penanda + tergerbang: Pending deferred, penanda tetap, tanpa stop.
        let d = oauth_restart_decision(&oauth_restart_inputs(
            marker.clone(),
            true,
            true,
            None,
            None,
        ));
        assert_eq!(d.step, OAuthRestartStep::Done);
        assert_ne!(d.step, OAuthRestartStep::AttemptStop);
        assert!(d.marker_set_after, "penanda jalur penanda harus tetap");
        assert_eq!(
            d.outcome,
            Some(Ok(OAuthPoll::Pending(
                "Sesi lokal lain sedang berjalan… restart ditunda…".to_string()
            )))
        );
        // Penanda + stop Err: Pending retry, penanda tetap.
        let d = oauth_restart_decision(&oauth_restart_inputs(
            marker.clone(),
            true,
            false,
            Some(Err("masih mati".to_string())),
            None,
        ));
        assert_eq!(d.step, OAuthRestartStep::Done);
        assert!(d.marker_set_after);
        assert_eq!(
            d.outcome,
            Some(Ok(OAuthPoll::Pending(
                "Login berhasil, tetapi server gagal di-restart: masih mati. Mencoba lagi…"
                    .to_string()
            )))
        );
        // Penanda + stop Ok + start Err: Pending retry, penanda tetap.
        let d = oauth_restart_decision(&oauth_restart_inputs(
            marker.clone(),
            true,
            false,
            Some(Ok(())),
            Some(Err("port penuh".to_string())),
        ));
        assert_eq!(d.step, OAuthRestartStep::Done);
        assert!(d.marker_set_after);
        assert_eq!(
            d.outcome,
            Some(Ok(OAuthPoll::Pending(
                "Login berhasil, tetapi server gagal di-restart: port penuh. Mencoba lagi…"
                    .to_string()
            )))
        );
        // Penanda + stop Ok + start Ok: Complete, penanda dicabut.
        let d = oauth_restart_decision(&oauth_restart_inputs(
            marker,
            true,
            false,
            Some(Ok(())),
            Some(Ok(())),
        ));
        assert_eq!(d.step, OAuthRestartStep::Done);
        assert!(!d.marker_set_after);
        assert_eq!(d.outcome, Some(Ok(OAuthPoll::Complete)));
    }

    #[test]
    fn tabel_restart_oauth_passthrough_auth() {
        // Tanpa penanda, auth bukan-Complete diteruskan apa adanya dan
        // gerbang registry tidak mengubahnya; penanda tidak berubah.
        for blocked in [false, true] {
            let d = oauth_restart_decision(&oauth_restart_inputs(
                OAuthAuthOutcome::Pending("menunggu browser".to_string()),
                false,
                blocked,
                None,
                None,
            ));
            assert_eq!(d.step, OAuthRestartStep::Done);
            assert!(!d.marker_set_after);
            assert_eq!(
                d.outcome,
                Some(Ok(OAuthPoll::Pending(
                    "menunggu browser".to_string()
                )))
            );
        }
        // Error transport dari query auth itu sendiri: Err passthrough
        // (semantik lama), bukan Pending retry — penanda belum dipasang
        // karena Complete belum pernah teramati.
        let d = oauth_restart_decision(&oauth_restart_inputs(
            OAuthAuthOutcome::Err("transport putus".to_string()),
            false,
            false,
            None,
            None,
        ));
        assert_eq!(d.step, OAuthRestartStep::Done);
        assert!(!d.marker_set_after);
        assert_eq!(
            d.outcome,
            Some(Err("transport putus".to_string()))
        );
        // Failed passthrough apa adanya (UI mencabut attempt untuknya).
        let d = oauth_restart_decision(&oauth_restart_inputs(
            OAuthAuthOutcome::Failed("login gagal".to_string()),
            false,
            false,
            None,
            None,
        ));
        assert_eq!(d.step, OAuthRestartStep::Done);
        assert!(!d.marker_set_after);
        assert_eq!(
            d.outcome,
            Some(Ok(OAuthPoll::Failed("login gagal".to_string())))
        );
    }

    #[test]
    fn penanda_restart_oauth_siklus_hidup() {
        // Penanda hanya diuji di sini; pastikan mulai dan berakhir kosong.
        clear_oauth_pending_restart();
        assert!(oauth_pending_restart_for("ws-a").is_none());
        set_oauth_pending_restart("ws-a", "att-1");
        let m = oauth_pending_restart_for("ws-a").expect("penanda ws-a terpasang");
        assert_eq!(m.attempt_id, "att-1");
        assert_eq!(m.workspace, "ws-a");
        // Workspace lain tidak melihat penanda ws-a, dan trim berlaku.
        assert!(oauth_pending_restart_for("ws-b").is_none());
        assert!(oauth_pending_restart_for("  ws-a  ").is_some());
        // Cabut per-workspace untuk workspace lain: penanda utuh.
        clear_oauth_pending_restart_for_workspace("ws-b");
        assert!(oauth_pending_restart_for("ws-a").is_some());
        // Cabut per-attempt untuk attempt lain: penanda utuh.
        clear_oauth_pending_restart_for_attempt("att-lain");
        assert!(oauth_pending_restart_for("ws-a").is_some());
        // Cabut per-attempt yang cocok (jalur cancel): bersih.
        clear_oauth_pending_restart_for_attempt("att-1");
        assert!(oauth_pending_restart_for("ws-a").is_none());
        // Cabut tanpa syarat (jalur begin baru): bersih.
        set_oauth_pending_restart("ws-a", "att-2");
        clear_oauth_pending_restart();
        assert!(oauth_pending_restart_for("ws-a").is_none());
        // Simulasi poll sesudah pindah sesi (T9 round 1), di level
        // resolver+helper penanda (executor butuh jaringan/proses):
        // param poll adalah workspace sesi aktif sekarang (ws-b),
        // attempt membawa workspace tertangkapnya (ws-a) — jalur penanda
        // harus engage untuk ws-a, bukan ws-b.
        set_oauth_pending_restart("ws-a", "att-3");
        let effective = effective_poll_workspace("ws-a", "ws-b");
        assert_eq!(effective, "ws-a");
        assert!(
            oauth_pending_restart_for(&effective).is_some(),
            "jalur penanda harus engage untuk workspace attempt"
        );
        assert!(oauth_pending_restart_for("ws-b").is_none());
        clear_oauth_pending_restart();
        assert!(oauth_pending_restart_for("ws-a").is_none());
    }

    #[test]
    fn tabel_workspace_poll_efektif() {
        // T9 round 1: workspace attempt menang atas param yang berbeda.
        assert_eq!(effective_poll_workspace("ws-a", "ws-b"), "ws-a");
        assert_eq!(effective_poll_workspace("  ws-a  ", "ws-b"), "ws-a");
        assert_eq!(effective_poll_workspace("ws-a", "ws-a"), "ws-a");
        // Attempt kosong/whitespace: fallback ke param (constructor lain).
        assert_eq!(effective_poll_workspace("", "ws-b"), "ws-b");
        assert_eq!(effective_poll_workspace("   ", "  ws-b "), "ws-b");
        // Keduanya kosong: "" (workspace global di start_for_workspace).
        assert_eq!(effective_poll_workspace("", ""), "");
        assert_eq!(effective_poll_workspace("  ", " "), "");
    }
}

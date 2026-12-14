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
use arka_core::{paths, settings};
use serde_json::json;
use sha2::{Digest, Sha512};
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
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

/// Password basic-auth server. Disimpan di tabel settings; server hanya
/// listen di 127.0.0.1, jadi ini pelindung dari proses lokal lain, bukan
/// kredensial jaringan.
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
        // xorshift64* — cukup untuk password localhost sekali pakai.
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

fn download_url(pkg: &str) -> String {
    let base = pkg.rsplit('/').next().unwrap_or(pkg);
    format!("https://registry.npmjs.org/{pkg}/-/{base}-{VERSION}.tgz")
}

/// Unduh satu paket, verifikasi sha512 sambil jalan, kembalikan path arsip.
fn download_pkg(
    pkg: &str,
    pinned: &str,
    target: &std::path::Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(i32, &str),
) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|e| format!("Gagal membuat klien unduh: {e}"))?;
    let mut resp = client
        .get(download_url(pkg))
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

/// Unduh + verifikasi + ekstrak engine. Mengembalikan versi terpasang.
pub fn install<F: FnMut(i32, &str)>(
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

    let mut last_err: Option<String> = None;
    let mut ok = false;
    for (pkg, pinned) in [(PKG_GNU, PINNED_GNU), (PKG_MUSL, PINNED_MUSL)] {
        progress(0, "Mengunduh engine OpenCode…");
        match download_pkg(pkg, pinned, &archive, cancel, &mut progress) {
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
    let Ok(mut guard) = child_slot().lock() else {
        return false;
    };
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

/// Satu permintaan HTTP ke server lokal. Mengembalikan body teks.
pub fn http(method: &str, path: &str, body: &str, timeout_secs: u64) -> Result<String, String> {
    let pw = server_password()?;
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let url = format!("http://{HOST}:{PORT}{path}");
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .build()
        .map_err(|e| format!("Gagal membuat klien HTTP: {e}"))?;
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
    let resp = req
        .send()
        .map_err(|e| format!("Server OpenCode tidak terjangkau: {e}"))?;
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    if status.is_success() {
        Ok(text)
    } else {
        let snippet: String = text.chars().take(500).collect();
        Err(format!("HTTP {status}: {snippet}"))
    }
}

/// Nyalakan `opencode serve` di proot dan tunggu sehat (`/api/info` 2xx).
pub fn start() -> Result<String, String> {
    if running() {
        return Ok(format!("Server sudah berjalan di port {PORT}"));
    }
    if !is_installed() {
        return Err("Engine belum terpasang. Pasang dulu lewat Setelan → OpenCode.".to_string());
    }
    if !proot_manager::is_installed() {
        return Err("Ubuntu 24 belum dipasang.".to_string());
    }
    let pw = server_password()?;
    let cmd = format!(
        "OPENCODE_DISABLE_AUTOUPDATE=1 OPENCODE_SERVER_PASSWORD={pw} \
         exec /opt/arka/opencode serve --port {PORT} --hostname {HOST} \
         > /tmp/opencode-serve.log 2>&1"
    );
    let (child, tmp) = proot_manager::spawn_daemon(&cmd)?;
    if let Ok(mut guard) = child_slot().lock() {
        *guard = Some((child, tmp));
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if http("GET", "/api/info", "", 3).is_ok() {
            return Ok(format!("Server berjalan di port {PORT}"));
        }
        if !running() {
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let log = log_tail(600);
    Err(format!(
        "Server tidak sehat dalam 30 detik. Log:\n{log}"
    ))
}

/// Matikan server (bunuh seluruh grup prosesnya).
pub fn stop() -> Result<String, String> {
    let taken = child_slot()
        .lock()
        .map(|mut g| g.take())
        .unwrap_or_default();
    if let Some((mut child, tmp)) = taken {
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.wait();
        let _ = fs::remove_dir_all(&tmp);
    }
    Ok("Server dimatikan".to_string())
}

/// Status engine sebagai JSON untuk UI.
pub fn status_json() -> String {
    let run = running();
    let healthy = run && http("GET", "/api/info", "", 2).is_ok();
    json!({
        "installed": is_installed(),
        "running": run,
        "healthy": healthy,
        "version": stored_version(),
        "port": PORT,
        "logTail": log_tail(2000),
    })
    .to_string()
}

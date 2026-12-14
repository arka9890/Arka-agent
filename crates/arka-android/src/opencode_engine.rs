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
use std::collections::HashSet;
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
pub fn update<F: FnMut(i32, &str)>(
    progress: F,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let release = fetch_latest_release()?;
    let current = stored_version().or_else(version);
    if !is_newer(&release.version, current.as_deref()) {
        return Ok(current.unwrap_or_else(|| release.version.clone()));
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

fn healthy_on(port: u16) -> bool {
    http_on_port(port, "GET", "/api/info", "", 2).is_ok()
}

/// Bunuh child yang tersimpan (kalau ada) dan bersihkan folder tmp-nya.
fn stop_child_silent() {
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
}

/// Satu permintaan HTTP ke server lokal. Mengembalikan body teks.
pub fn http(method: &str, path: &str, body: &str, timeout_secs: u64) -> Result<String, String> {
    http_on_port(current_port(), method, path, body, timeout_secs)
}

fn http_on_port(
    port: u16,
    method: &str,
    path: &str,
    body: &str,
    timeout_secs: u64,
) -> Result<String, String> {
    let pw = server_password()?;
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let url = format!("http://{HOST}:{port}{path}");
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

fn shell_quote(v: &str) -> String {
    format!("'{}'", v.replace('\'', "'\\''"))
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
    start_inner(None)
}

/// Nyalakan di workspace sesi Arka tertentu ("" = global). Kalau server yang
/// sehat sedang berjalan di workspace lain, ia di-restart dengan bind baru
/// supaya folder yang dilihat OpenCode sama dengan sesi Arka aktif.
pub fn start_for_workspace(workspace: &str) -> Result<String, String> {
    start_inner(Some(workspace.trim()))
}

fn start_inner(desired: Option<&str>) -> Result<String, String> {
    let desired_ws = desired.unwrap_or("");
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
        stop()?;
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
    let mut exports = String::new();
    for (k, v) in &env_pairs {
        exports.push_str(&format!("{}={} ", k, shell_quote(v)));
    }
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
        let cmd = format!(
            "{exports}OPENCODE_DISABLE_AUTOUPDATE=1 OPENCODE_SERVER_PASSWORD={pw} \
             exec /opt/arka/opencode serve --port {port} --hostname {HOST} \
             > /tmp/opencode-serve.log 2>&1"
        );
        let (child, tmp) = proot_manager::spawn_daemon_in(&cmd, ws_path.as_deref())?;
        if let Ok(mut guard) = child_slot().lock() {
            *guard = Some((child, tmp));
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if healthy_on(port) {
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
pub fn stop() -> Result<String, String> {
    if running() {
        stop_child_silent();
        return Ok("Server dimatikan".to_string());
    }
    // Tidak ada child milik proses ini (mis. app baru dibuka): kalau server
    // yatim milik kita masih sehat di port sekarang, bunuh lewat guest
    // dengan pola bertanda kurung agar shell pembungkusnya tidak ikut kena.
    let port = current_port();
    if healthy_on(port) {
        let cancel = AtomicBool::new(false);
        let _ = proot_manager::run_capture(
            &format!("pkill -f '[o]pencode serve --port {port}' 2>/dev/null; true"),
            &cancel,
            &mut |_| {},
            Some(Duration::from_secs(15)),
        );
        return Ok("Server dimatikan".to_string());
    }
    Ok("Server memang tidak berjalan".to_string())
}

/// Status engine sebagai JSON untuk UI.
pub fn status_json() -> String {
    // Sehat dicek walau child tidak tercatat: server yatim dari sesi
    // sebelumnya tetap status "berjalan" selama password kita cocok.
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

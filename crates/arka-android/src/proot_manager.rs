//! PRoot + Ubuntu 24: unduh rootfs, pasang tools, jalankan perintah.
//!
//! Catatan Android yang menentukan bentuk kode ini:
//!  - Sejak Android 10 file di folder data aplikasi tidak boleh di-exec
//!    (SELinux/W^X). Karena itu binary proot + loader dibundel di APK sebagai
//!    `libproot.so` / `libproot-loader.so` dan diambil dari `nativeLibraryDir`.
//!  - proot ditautkan ke `libtalloc.so.2`, jadi perlu symlink di folder yang
//!    bisa dibaca loader.
//!  - `/dev`, `/proc`, `/sys` harus di-bind, kalau tidak `apt` gagal.

use crate::ctx;
use arka_core::events::Events;
use arka_core::paths;
use arka_core::shell::{ExecOutcome, Shell};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Rootfs resmi Ubuntu 24.04 (ubuntu-base, ±30 MB terkompresi / ±110 MB
/// terpasang). Dipilih daripada proot-distro karena ukurannya jauh lebih kecil
/// dan isinya sudah lengkap untuk apt.
pub const ROOTFS_URL: &str =
    "https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ubuntu-base-24.04.5-base-arm64.tar.gz";
/// SHA-256 resmi dari `SHA256SUMS` di folder yang sama.
pub const ROOTFS_SHA256: &str = "a91d5a93010193712d346d761372b7c9db6dfcf093893161c64ca107f05914f2";

/// Paket yang dipasang otomatis setelah rootfs siap.
pub const TOOLS: &[&str] = &[
    "python3",
    "git",
    "curl",
    "wget",
    "nano",
    "unzip",
    "less",
    "ca-certificates",
];

#[derive(Serialize, Clone, Debug)]
pub struct DistroStatus {
    pub installed: bool,
    pub proot_available: bool,
    pub size_bytes: i64,
    pub rootfs_path: String,
    pub message: String,
}

// --------------------------------------------------------------- status

pub fn is_installed() -> bool {
    rootfs_marker().map(|p| p.is_file()).unwrap_or(false)
}

fn rootfs_marker() -> Result<PathBuf, String> {
    Ok(ctx::rootfs_dir()?.join("etc/os-release"))
}

pub fn status() -> Result<DistroStatus, String> {
    let installed = is_installed();
    let proot_available = ctx::proot_binary()?.is_some() && ctx::loader_binary()?.is_some();
    let size = if installed {
        dir_size(&ctx::rootfs_dir()?)
    } else {
        0
    };
    let message = if !proot_available {
        "Binary proot tidak ada di APK ini, jadi terminal tidak bisa dipakai. \
         Pastikan libproot.so + libproot-loader.so ada di jniLibs saat build."
            .to_string()
    } else if !installed {
        "Ubuntu 24 belum dipasang. Unduh ±30 MB untuk mengaktifkan terminal dan tools.".to_string()
    } else {
        format!("Ubuntu 24 siap ({} MB).", size / (1024 * 1024))
    };
    Ok(DistroStatus {
        installed,
        proot_available,
        size_bytes: size,
        rootfs_path: ctx::rootfs_dir()?.to_string_lossy().to_string(),
        message,
    })
}

fn dir_size(path: &Path) -> i64 {
    let mut total = 0i64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let Ok(meta) = fs::symlink_metadata(e.path()) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(e.path());
            } else if meta.is_file() {
                total += meta.len() as i64;
            }
        }
    }
    total
}

// --------------------------------------------------------------- install

/// Unduh + ekstrak rootfs lalu jalankan `apt-get install` untuk [TOOLS].
///
/// [on_progress] menerima 0..100 dan label tahap. [cancel] di-set true oleh
/// tombol Batal di UI.
pub fn install(ev: &dyn Events, cancel: &AtomicBool) -> Result<(), String> {
    if is_installed() {
        ev.progress(100, "Ubuntu 24 sudah terpasang.");
        return Ok(());
    }
    let files = ctx::files_dir()?;
    let cache_dir = files.join("downloads");
    fs::create_dir_all(&cache_dir).map_err(|e| e.to_string())?;
    let archive = cache_dir.join("ubuntu-24.04-base-arm64.tar.gz");

    if !archive.is_file() || verify_sha256(&archive).unwrap_or(false) == false {
        download(ev, cancel, &archive)?;
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("Dibatalkan".into());
    }

    ev.progress(70, "Membongkar Ubuntu 24…");
    extract_rootfs(&archive)?;

    ev.progress(85, "Menyiapkan environment…");
    post_install()?;

    ev.progress(90, "Memasang tools (python3, git, curl…)…");
    match install_tools(ev, cancel) {
        Ok(()) => ev.progress(100, "Ubuntu 24 siap dipakai."),
        // Tools gagal (mis. offline) tidak membatalkan pemasangan: rootfs tetap
        // berguna dan user bisa `apt install` sendiri dari Terminal.
        Err(e) => ev.progress(
            100,
            &format!("Ubuntu 24 siap, tetapi tools gagal dipasang: {e}"),
        ),
    }
    Ok(())
}

fn verify_sha256(path: &Path) -> Result<bool, String> {
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()) == ROOTFS_SHA256)
}

/// Batas stall unduhan (B-M5): tidak ada byte baru selama ini = unduhan
/// macet, walau koneksi TCP belum putus. Reqwest 0.12.28 blocking TIDAK
/// punya `read_timeout` (hanya `timeout` total + `connect_timeout` di
/// `blocking::ClientBuilder`; `read_timeout` hanya ada di builder async),
/// jadi stall ditangani dengan thread pembaca + `recv_timeout` di loop
/// utama — persis pola stream reader `run_capture`.
pub(crate) const DOWNLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_POLL: Duration = Duration::from_millis(500);

/// Keputusan murni (tanpa jaringan): apakah unduhan macet karena tidak ada
/// kemajuan sejak `last_progress`?
pub(crate) fn download_stalled(last_progress: Instant, now: Instant) -> bool {
    now.duration_since(last_progress) >= DOWNLOAD_STALL_TIMEOUT
}

/// Item dari thread unduhan: fase header (send + status + content-length)
/// termasuk di thread yang sama supaya stall header ikut terikat timeout
/// stall loop utama (IMPORTANT-2) — dulu `send()` terjadi di thread utama
/// tanpa batas baca apa pun.
pub(crate) enum BodyItem {
    /// Header diterima OK; isinya content-length bila server mengirimnya.
    HeadersOk(Option<u64>),
    /// Satu chunk body.
    Chunk(Vec<u8>),
    /// Gagal send/status (dari closure) atau gagal baca di tengah body.
    Err(String),
}

/// Jalankan send() HTTP + streaming body di thread sendiri dan kirim item
/// lewat channel TERBATAS (64). `send` melakukan request apa adanya dan
/// mengembalikan `Err` berformat-pengguna untuk kegagalan send maupun
/// status non-2xx. Baca error di tengah body dikirim sekali sebagai
/// `BodyItem::Err` lalu thread selesai; EOF = channel tertutup.
/// Bila pemanggil menyerah (cancel/stall), receiver di-drop: thread yang
/// sedang macet di `send()`/`read()` socket tertinggal sampai TCP menyerah,
/// tapi tidak pernah memblokir pemanggil (semantik abandon seperti reader
/// `run_capture`); kiriman berikutnya gagal di channel tertutup.
pub(crate) fn spawn_body_reader<F>(
    err_label: &str,
    send: F,
) -> std::sync::mpsc::Receiver<BodyItem>
where
    F: FnOnce() -> Result<reqwest::blocking::Response, String> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::sync_channel::<BodyItem>(64);
    let label = err_label.to_string();
    std::thread::spawn(move || {
        let mut resp = match send() {
            Ok(r) => r,
            Err(e) => {
                let _ = tx.send(BodyItem::Err(e));
                return;
            }
        };
        let total = resp.content_length();
        if tx.send(BodyItem::HeadersOk(total)).is_err() {
            return;
        }
        let mut buf = [0u8; 64 * 1024];
        loop {
            match resp.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(BodyItem::Chunk(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(BodyItem::Err(format!("{label}: {e}")));
                    break;
                }
            }
        }
    });
    rx
}

fn download(ev: &dyn Events, cancel: &AtomicBool, dest: &Path) -> Result<(), String> {
    ev.progress(0, "Mengunduh Ubuntu 24…");
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let part = dest.with_extension("part");
    let mut out = fs::File::create(&part).map_err(|e| e.to_string())?;
    // B-M5 + IMPORTANT-2: send() (header) DAN body berjalan di thread
    // pembaca; loop utama menunggu item dengan recv_timeout dari thread
    // start supaya cancel tetap responsif dan stall header/body sama-sama
    // terdeteksi dalam batas yang sama. Hasher sha256 diumpan dari chunk
    // yang diterima di loop utama, streaming.
    let rx = spawn_body_reader("Unduhan terputus", move || {
        let resp = client
            .get(ROOTFS_URL)
            .send()
            .map_err(|e| format!("Gagal mengunduh rootfs: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "Server rootfs mengembalikan HTTP {}",
                resp.status().as_u16()
            ));
        }
        Ok(resp)
    });
    let mut total: u64 = 0;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    let mut last_pct = -1i32;
    let mut last_progress = Instant::now();
    let mut stream_err: Option<String> = None;
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(out);
            drop(rx);
            let _ = fs::remove_file(&part);
            return Err("Dibatalkan".into());
        }
        match rx.recv_timeout(DOWNLOAD_POLL) {
            Ok(BodyItem::HeadersOk(t)) => {
                total = t.unwrap_or(0);
                last_progress = Instant::now();
            }
            Ok(BodyItem::Chunk(chunk)) => {
                out.write_all(&chunk).map_err(|e| e.to_string())?;
                hasher.update(&chunk);
                written += chunk.len() as u64;
                last_progress = Instant::now();
                if total > 0 {
                    // 0..65% untuk unduhan; sisanya ekstraksi + tools.
                    let pct = ((written as f64 / total as f64) * 65.0) as i32;
                    if pct != last_pct {
                        last_pct = pct;
                        ev.progress(
                            pct,
                            &format!(
                                "Mengunduh Ubuntu 24… {} / {} MB",
                                written / 1024 / 1024,
                                total / 1024 / 1024
                            ),
                        );
                    }
                }
            }
            Ok(BodyItem::Err(e)) => {
                stream_err = Some(e);
                break;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if download_stalled(last_progress, Instant::now()) {
                    drop(out);
                    drop(rx);
                    let _ = fs::remove_file(&part);
                    return Err(format!(
                        "Unduhan rootfs berhenti tanpa kemajuan selama {} detik; \
                         periksa koneksi lalu coba lagi.",
                        DOWNLOAD_STALL_TIMEOUT.as_secs()
                    ));
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if let Some(e) = stream_err {
        drop(out);
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    out.flush().map_err(|e| e.to_string())?;
    drop(out);

    ev.progress(66, "Memeriksa checksum rootfs…");
    if format!("{:x}", hasher.finalize()) != ROOTFS_SHA256 {
        let _ = fs::remove_file(&part);
        return Err("Checksum rootfs tidak cocok — unduhan korup, silakan coba lagi.".into());
    }
    fs::rename(&part, dest).map_err(|e| e.to_string())
}

/// Ekstrak tar.gz ke staging lalu tukar atomik dengan rootfs aktif.
///
/// Ekstraksi langsung ke folder tujuan berbahaya: kalau unduhan/ekstraksi
/// gagal di tengah, rootfs setengah jadi dianggap "terpasang". Staging +
/// rename membuat rootfs hanya terlihat setelah utuh.
fn extract_rootfs(archive: &Path) -> Result<(), String> {
    let rootfs = ctx::rootfs_dir()?;
    let parent = rootfs
        .parent()
        .ok_or("Path rootfs tidak valid")?
        .to_path_buf();
    fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
    let staging = parent.join(".staging-rootfs");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    let file = fs::File::open(archive).map_err(|e| e.to_string())?;
    let gz = flate2::read::GzDecoder::new(BufReader::new(file));
    let mut archive_reader = tar::Archive::new(gz);
    let mut count = 0usize;
    let entries = archive_reader.entries().map_err(|e| e.to_string())?;
    for entry in entries {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?.to_path_buf();
        // Tolak entri yang mencoba keluar folder staging (tarball jahat/korup).
        if path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            continue;
        }
        if entry.header().entry_type().is_hard_link() {
            // Bug di perangkat tertentu: std::fs::hard_link ditolak oleh
            // filesystem /data (EXDEV/EPERM), sehingga unpack gagal di entri
            // seperti usr/bin/perl5.38.2. Hard link di rootfs hanya dipakai
            // untuk menghemat ruang, jadi salin isinya saja — hasilnya sama.
            let Some(link) = entry.link_name().map_err(|e| e.to_string())? else {
                continue;
            };
            let target_rel = link.to_path_buf();
            if target_rel.is_absolute()
                || target_rel
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                continue;
            }
            let target = staging.join(target_rel);
            let dest = staging.join(&path);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            // Timpa file lama (mis. saat ekstraksi diulang) supaya tidak
            // gagal dengan "File exists".
            let _ = fs::remove_file(&dest);
            fs::copy(&target, &dest).map_err(|e| {
                format!(
                    "failed to copy hard link {} → {}: {}",
                    path.display(),
                    target.display(),
                    e
                )
            })?;
            let mode = entry.header().mode().map_err(|e| e.to_string())? & 0o7777;
            fs::set_permissions(&dest, fs::Permissions::from_mode(mode))
                .map_err(|e| e.to_string())?;
            count += 1;
            continue;
        }
        entry.unpack_in(&staging).map_err(|e| e.to_string())?;
        count += 1;
    }
    if count == 0 {
        return Err("Arsip rootfs kosong atau tidak bisa dibaca".into());
    }
    if !staging.join("etc/os-release").is_file() {
        return Err("Arsip bukan rootfs Ubuntu (etc/os-release tidak ditemukan)".into());
    }

    let _ = fs::remove_dir_all(&rootfs);
    fs::rename(&staging, &rootfs).map_err(|e| e.to_string())?;
    Ok(())
}

fn post_install() -> Result<(), String> {
    let rootfs = ctx::rootfs_dir()?;
    fs::create_dir_all(rootfs.join("root/storage")).map_err(|e| e.to_string())?;
    fs::create_dir_all(rootfs.join("tmp")).map_err(|e| e.to_string())?;
    let resolv = "nameserver 1.1.1.1\nnameserver 8.8.8.8\n";
    let hosts = "127.0.0.1 localhost\n::1 localhost\n";
    for etc in [rootfs.join("etc")] {
        fs::create_dir_all(&etc).map_err(|e| e.to_string())?;
        fs::write(etc.join("resolv.conf"), resolv).map_err(|e| e.to_string())?;
        fs::write(etc.join("hosts"), hosts).map_err(|e| e.to_string())?;
    }
    // Ubuntu base tidak membawa /root/.bashrc; buat supaya prompt terminal enak.
    let bashrc = rootfs.join("root/.bashrc");
    if !bashrc.exists() {
        fs::write(
            &bashrc,
            "export HOME=/root\nexport PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\n\
             export TERM=xterm-256color\ncd /root/storage 2>/dev/null || cd /root\n",
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn install_tools(ev: &dyn Events, cancel: &AtomicBool) -> Result<(), String> {
    let pkgs = TOOLS.join(" ");
    let script = format!(
        "export DEBIAN_FRONTEND=noninteractive; \
         apt-get update -qq && apt-get install -y -qq --no-install-recommends {pkgs} && \
         echo ARKA_TOOLS_OK"
    );
    let (code, out) = run_capture(&script, cancel, &mut |chunk| ev.output(chunk), None)?;
    if out.contains("ARKA_TOOLS_OK") {
        Ok(())
    } else {
        Err(format!(
            "apt-get keluar dengan kode {code}: {}",
            tail(&out, 300)
        ))
    }
}

/// N karakter terakhir dari [text] tanpa menyalin seluruh teks ke `Vec<char>`.
fn tail(text: &str, n: usize) -> String {
    let total = text.chars().count();
    if total <= n {
        return text.to_string();
    }
    let start = text
        .char_indices()
        .nth(total - n)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    text[start..].to_string()
}

// ---------------------------------------------------------------- run

/// Pastikan salinan library ada di `proot-libs` dengan nama SONAME yang
/// dicari linker.
///
/// Dulu ini memakai symlink yang dibuat sekali. Setelah aplikasi bisa
/// di-upgrade in-place, `nativeLibraryDir` berubah (path instalasi baru)
/// sehingga symlink lama menggantung dan linker mengeluarkan:
///   CANNOT LINK EXECUTABLE libproot.so: library "libtalloc.so.2" not found
/// Selalu hapus entri lama lalu salin ulang — bukan symlink — supaya path
/// selalu segar setelah update.
fn refresh_lib(src: &Path, dest: &Path) -> Result<(), String> {
    match fs::remove_file(dest) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("Gagal menghapus {} lama: {}", dest.display(), e)),
    }
    fs::copy(src, dest).map_err(|e| {
        format!(
            "Gagal menyiapkan {} dari {}: {}",
            dest.display(),
            src.display(),
            e
        )
    })?;
    // Library tidak perlu executable, tapi izin 0644 membuatnya bisa dibaca
    // linker di semua perangkat.
    fs::set_permissions(dest, fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
    Ok(())
}

/// Siapkan pustaka proot sekali per proses.
///
/// Dulu `refresh_lib` (hapus lalu salin) dipanggil di **setiap** eksekusi
/// perintah. Kalau dua sesi menjalankan tool bersamaan, satu proses bisa
/// menghapus `libtalloc.so.2` yang sedang dimuat proses lain → proot crash
/// dengan error "cannot open shared object". Sekarang persiapan dilakukan
/// sekali (proses dimulai ulang setelah update aplikasi, jadi file tetap
/// segar).
static LIBS_READY: Mutex<Option<Result<(), String>>> = Mutex::new(None);

/// Cache hanya hasil `Ok` (B-M9): kegagalan `prepare_libs` yang bersifat
/// transient (mis. file belum ter-copy saat init) dihitung ulang pada
/// panggilan berikutnya, bukan dikloning selamanya sampai proses mati.
/// Komputasi berjalan di bawah mutex supaya hanya satu thread yang
/// menyiapkan pustaka dalam satu waktu. Logika murni terhadap slot yang
/// diberikan supaya bisa diuji tanpa Android.
fn libs_ready_cached<F: FnOnce() -> Result<(), String>>(
    slot: &Mutex<Option<Result<(), String>>>,
    compute: F,
) -> Result<(), String> {
    let mut guard = lock_recover(slot);
    if let Some(Ok(())) = guard.as_ref() {
        return Ok(());
    }
    let result = compute();
    if result.is_ok() {
        *guard = Some(Ok(()));
    }
    result
}

fn prepare_libs_once() -> Result<(), String> {
    libs_ready_cached(&LIBS_READY, prepare_libs)
}

fn prepare_libs() -> Result<(), String> {
    let libs = ctx::proot_libs_dir()?;
    if let Some(talloc) = ctx::native_lib("libtalloc.so")? {
        // libproot.so membutuhkan SONAME "libtalloc.so.2", bukan "libtalloc.so".
        refresh_lib(&talloc, &libs.join("libtalloc.so.2"))?;
    }
    if let Some(shmem) = ctx::native_lib("libandroid-shmem.so")? {
        refresh_lib(&shmem, &libs.join("libandroid-shmem.so"))?;
    }
    Ok(())
}

/// Folder sementara unik untuk satu eksekusi proot.
///
/// `PROOT_TMP_DIR` dipakai proot untuk file internal. Dua perintah bersamaan
/// yang memakai satu folder berisiko menimpa file yang sama.
static RUN_SEQ: AtomicU64 = AtomicU64::new(0);

fn proot_run_tmp_dir() -> Result<PathBuf, String> {
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = ctx::proot_tmp_dir()?.join(format!("run-{}-{}", std::process::id(), seq));
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// Env untuk proses proot itu sendiri (bukan untuk guest).
///
/// `tmp` WAJIB diset di sini: proot (host) membaca `PROOT_TMP_DIR` untuk
/// membuat direktori glue/f2fs sebelum rootfs dimount. Kalau hanya diset di
/// dalam guest (`env -i ...` di [proot_argv]), host proot memakai path default
/// hasil kompilasi (mis. `/data/data/com.termux/files/usr/tmp`) dan gagal.
fn proot_env(tmp: &Path) -> Result<Vec<(String, String)>, String> {
    prepare_libs_once()?;
    let libs = ctx::proot_libs_dir()?;
    let native_dir = ctx::native_lib_dir()?;
    let ld_path = format!(
        "{}:{}",
        libs.to_string_lossy(),
        native_dir.to_string_lossy()
    );
    let mut env = vec![
        ("LD_LIBRARY_PATH".to_string(), ld_path),
        (
            "PROOT_TMP_DIR".to_string(),
            tmp.to_string_lossy().to_string(),
        ),
    ];
    if let Some(loader) = ctx::loader_binary()? {
        env.push((
            "PROOT_LOADER".to_string(),
            loader.to_string_lossy().to_string(),
        ));
    }
    Ok(env)
}

/// Rangkaian argumen proot untuk menjalankan [command] di dalam Ubuntu.
fn proot_argv(command: &str, tmp: &Path) -> Result<Vec<String>, String> {
    // Jalur daemon (Xvnc/window manager): jangan paksa driver render, supaya
    // desktop tidak hitam saat server VirGL belum siap.
    proot_argv_in(command, tmp, None, false, None)
}

/// Sama seperti [`proot_argv`], tetapi folder kerja bisa ditentukan.
///
/// [workspace] `None` = workspace dari setelan (perilaku lama). Agent mengirim
/// folder sesi supaya tiap sesi punya `/root/storage` sendiri: bind proot
/// dipetakan ke folder sesi itu, dan cwd di dalam Ubuntu tetap
/// `/root/storage` sehingga prompt & path yang dilihat model tidak berubah.
fn proot_argv_in(
    command: &str,
    tmp: &Path,
    workspace: Option<&Path>,
    render_env: bool,
    guest_env: Option<&[(String, String)]>,
) -> Result<Vec<String>, String> {
    let proot = ctx::proot_binary()?.ok_or("Binary proot tidak ada di APK ini")?;
    if !is_installed() {
        return Err("Ubuntu 24 belum dipasang".into());
    }
    let rootfs = ctx::rootfs_dir()?;
    let workspace = match workspace {
        Some(p) => p.to_path_buf(),
        None => ctx::workspace_dir()?,
    };
    let loader = ctx::loader_binary()?.ok_or("Loader proot tidak ada di APK ini")?;

    let mut argv: Vec<String> = vec![
        proot.to_string_lossy().to_string(),
        "--kill-on-exit".into(),
        // SELinux Android menolak link(); proot mengubahnya jadi symlink agar
        // dpkg/apt bisa memasang paket.
        "--link2symlink".into(),
        "-0".into(),
        "-r".into(),
        rootfs.to_string_lossy().to_string(),
        "-w".into(),
        "/root/storage".into(),
        "-b".into(),
        "/dev".into(),
        "-b".into(),
        "/proc".into(),
        "-b".into(),
        "/sys".into(),
        "-b".into(),
        format!("{}:/dev/shm", rootfs.join("tmp").to_string_lossy()),
        "-b".into(),
        format!("{}:/root/storage", workspace.to_string_lossy()),
    ];
    // Saat VirGL aktif, socket /tmp/.virgl_test harus terlihat sama dari
    // host (tempat server render jalan) dan guest (Mesa virpipe).
    if gpu_active() {
        argv.push("-b".into());
        argv.push(format!("{}:/tmp", virgl_tmp_dir()?.to_string_lossy()));
    }
    // Engine OpenCode (kalau sudah terpasang) di-bind selalu, supaya
    // `/opt/arka/opencode` dan perintah `opencode` di terminal bisa jalan
    // tanpa langkah tambahan.
    if let Ok(engine_dir) = crate::opencode_engine::engine_dir_path() {
        if engine_dir.is_dir() {
            argv.push("-b".into());
            argv.push(format!("{}:/opt/arka", engine_dir.to_string_lossy()));
        }
    }
    argv.push("/usr/bin/env".into());
    // Tanpa guest_env: env guest dibersihkan (`-i`) seperti semula. Dengan
    // guest_env (spawn daemon bawa rahasia, B-I3): `-i` DITINGGALKAN supaya
    // pasangan env yang diset lewat `Command.env` pada proses proot host
    // diteruskan ke guest — tetapi spawn itu kini juga memakai
    // `env_clear()` + whitelist eksplisit (lihat spawn_daemon_env), jadi
    // guest mewarisi HANYA pasangan tetap proot + pasangan tamu yang
    // disengaja, bukan env bebas proses induk. Pasangan tetap guest
    // (HOME/PATH/…) tetap ditulis eksplisit di bawah. Nilai rahasia tidak
    // pernah menjadi elemen argv / isi perintah bash.
    if guest_env.is_none() {
        argv.push("-i".into());
    }
    argv.push("HOME=/root".into());
    argv.push("PATH=/opt/arka:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into());
    argv.push("TERM=xterm-256color".into());
    argv.push("LANG=C.UTF-8".into());
    argv.push(format!("PROOT_LOADER={}", loader.to_string_lossy()));
    argv.push(format!("PROOT_TMP_DIR={}", tmp.to_string_lossy()));
    // Belt-and-suspenders khusus jalur env-carrying (di luar jalur `-i`
    // assignment ini tak perlu): host proot mewarisi LD_LIBRARY_PATH
    // host-nya sendiri (folder libs Android untuk libtalloc); timpa untuk
    // guest dengan path pustaka guest agar binary guest tidak menyeret
    // folder pustaka host. Assignment guest ini hanya berlaku untuk
    // proses guest (env dijalankan di dalam proot), tidak mengubah
    // pemuatan proot host itu sendiri.
    if guest_env.is_some() {
        argv.push("LD_LIBRARY_PATH=/usr/lib:/lib".into());
    }
    // Jangan paksa virpipe ke SEMUA proses: Xvnc/window manager harus tetap
    // render dengan software supaya desktop tidak hitam kalau server VirGL
    // belum siap. Virpipe hanya dipasang ke sesi yang sudah diverifikasi.
    if render_env {
        // Perintah terminal/agent yang me-render (glxinfo, browser, aplikasi
        // wgpu) harus langsung bisa membaca GL tanpa export manual:
        // - VirGL aktif  -> virpipe lewat socket host, sama seperti desktop.
        // - VirGL mati   -> llvmpipe software yang eksplisit, jadi deteksi
        //   (`glxinfo -B`, EGL) konsisten dan tidak gagal membuka /dev/dri.
        argv.push("LIBGL_ALWAYS_SOFTWARE=1".into());
        if gpu_active() {
            argv.push("GALLIUM_DRIVER=virpipe".into());
            // Loader EGL/GLX (dipakai ANGLE di Chromium, eglinfo, dll.) membaca
            // variabel ini, bukan GALLIUM_DRIVER saja — tanpa ini renderer
            // bisa jatuh ke llvmpipe walau virpipe sudah dipilih.
            argv.push("MESA_LOADER_DRIVER_OVERRIDE=virpipe".into());
            argv.push("MESA_GLES_VERSION_OVERRIDE=3.1".into());
            argv.push("VTEST_SOCKET_NAME=/tmp/.virgl_test".into());
        }
    }
    argv.push("/bin/bash".into());
    argv.push("-lc".into());
    argv.push(command.to_string());
    Ok(argv)
}

fn spawn_proot_in(
    command: &str,
    tmp: &Path,
    workspace: Option<&Path>,
) -> Result<std::process::Child, String> {
    // Jalur perintah (terminal/agent/diagnostik): env render otomatis.
    let argv = proot_argv_in(command, tmp, workspace, true, None)?;
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    for (k, v) in proot_env(tmp)? {
        cmd.env(k, v);
    }
    // Proses baru jadi leader group-nya sendiri. Saat timeout/Stop kita bisa
    // membunuh SELURUH group (proot + bash + apt/dpkg anaknya) dengan
    // kill(-pid). Tanpa ini, anak guest mewarisi pipe stdout/stderr dan
    // reader.join() menggantung selamanya → TOOL_LOCK macet.
    // SAFETY: closure pre_exec hanya memanggil `setsid()` (async-signal-safe)
    // dan membaca errno lewat `last_os_error()` bila gagal; tidak menyentuh
    // memori tak aman maupun state Rust yang bisa ter-lock di thread induk.
    // Setelah spawn, child adalah leader grupnya sendiri (pgid == pid),
    // invarian yang dipakai semua situs `kill(-pid)` di modul ini.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    cmd.spawn().map_err(|e| {
        format!(
            "Gagal menjalankan proot: {e}. Pastikan libproot.so dan \
             libproot-loader.so ada di jniLibs saat build."
        )
    })
}

/// Batas teks yang **disimpan** dari satu perintah (bukan yang ditampilkan).
///
/// Semua pemanggil `run_capture` akhirnya hanya mengambil ekor output
/// (`tail`, `tail_text`, `tail_chars`) atau mencari penanda di baris terakhir.
/// Menyimpan seluruh output hanya berguna kalau isinya memang dipakai, tapi
/// `apt-get install xfce4` atau `cat file-besar` bisa mengalirkan puluhan MB
/// yang lalu dibuang — di perangkat dengan RAM terbatas itu yang membuat
/// aplikasi dimatikan sistem. Isi penuh tetap **dialirkan** ke `on_chunk`
/// (terminal & panel aktivitas), jadi tidak ada yang hilang dari pengguna.
const MAX_CAPTURE_BYTES: usize = 256 * 1024;

/// Decoder UTF-8 yang menahan byte sisa antar-potongan baca (B-M12;
/// pola yang sama dengan `pump::Utf8Decoder` di desktop). `from_utf8_lossy`
/// per potongan akan merusak karakter multibyte yang terpotong tepat di
/// batas `read(4096)` menjadi `�` — di terminal itu sekadar jelek, tapi
/// output yang diparsing logika agent ikut rusak. Urutan yang belum lengkap
/// di ujung buffer disimpan sampai potongan berikutnya; hanya byte yang
/// definitif tidak valid yang diganti `�`.
#[derive(Default, Debug)]
struct Utf8Decoder {
    carry: Vec<u8>,
}

impl Utf8Decoder {
    /// Umpan byte satu potongan; kembalikan teks yang sudah pasti lengkap.
    fn push(&mut self, bytes: &[u8]) -> String {
        self.carry.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.carry) {
                Ok(s) => {
                    out.push_str(s);
                    self.carry.clear();
                    return out;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if valid > 0 {
                        out.push_str(std::str::from_utf8(&self.carry[..valid]).unwrap_or(""));
                    }
                    match e.error_len() {
                        // Urutan belum lengkap di ujung buffer: simpan, tunggu.
                        None => {
                            self.carry.drain(..valid);
                            return out;
                        }
                        // Byte benar-benar tidak valid: ganti, lewati.
                        Some(bad) => {
                            out.push('\u{FFFD}');
                            self.carry.drain(..valid + bad);
                            if self.carry.is_empty() {
                                return out;
                            }
                        }
                    }
                }
            }
        }
    }

    /// Byte sisa saat pipe EOF (mis. urutan terpotong di ujung): sekali
    /// `from_utf8_lossy` untuk sisa itu saja.
    fn flush(&mut self) -> String {
        let out = String::from_utf8_lossy(&self.carry).to_string();
        self.carry.clear();
        out
    }
}

/// Kirim satu potongan lewat channel terbatas dengan hormat-abandon:
/// `try_send` + jeda singkat saat penuh (SyncSender::send_timeout masih
/// unstable di std), berhenti total bila [abandon] ter-set atau penerima
/// sudah pergi. Mengembalikan `false` pada kedua kasus berhenti itu.
/// Dipakai untuk potongan output MAUPUN tail EOF, supaya tail ≤3 byte
/// tidak hilang hanya karena channel sesaat penuh (fix round 1).
fn send_abandon_aware(
    tx: &std::sync::mpsc::SyncSender<String>,
    chunk: String,
    abandon: &AtomicBool,
) -> bool {
    let mut pending = Some(chunk);
    while let Some(c) = pending.take() {
        if abandon.load(Ordering::Relaxed) {
            return false;
        }
        match tx.try_send(c) {
            Ok(()) => return true,
            Err(std::sync::mpsc::TrySendError::Full(c)) => {
                std::thread::sleep(Duration::from_millis(10));
                pending = Some(c);
            }
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return false,
        }
    }
    true
}

/// Buang bagian depan [buf] kalau melewati batas, dengan tetap menjaga
/// karakter UTF-8 utuh. Dipanggil hanya saat ukuran melewati 2× batas,
/// sehingga biaya salinnya teramortisasi (bukan O(n²) per potongan).
fn trim_capture(buf: &mut String, truncated: &mut bool) {
    if buf.len() <= MAX_CAPTURE_BYTES * 2 {
        return;
    }
    let mut cut = buf.len() - MAX_CAPTURE_BYTES;
    while cut < buf.len() && !buf.is_char_boundary(cut) {
        cut += 1;
    }
    buf.drain(..cut);
    *truncated = true;
}

/// Semua perintah proot memakai rootfs, workspace (`/root/storage`), dan
/// `/dev/shm` yang sama. Dua child yang jalan bersamaan bisa menimpa file
/// (mis. `git checkout`, `apt`, atau `main.py`) dan merusak rootfs. Karena itu
/// eksekusi diserialisasi di seluruh proses: chat tool, terminal manual,
/// diagnostic, dan install_tools antre lewat lock ini.
///
/// Lock dipegang sampai child selesai, bukan cuma saat spawn. Callback tetap
/// milik thread pemanggil (tidak dipindah), jadi aman.
static TOOL_LOCK: Mutex<()> = Mutex::new(());

/// Kunci mutex dengan pemulihan poison (B-M9): satu panic saat kunci
/// dipegang tidak boleh mengunci fitur ini selamanya. State yang
/// terkontaminasi tetap bisa dipakai/dibersihkan lewat `into_inner`.
pub(crate) fn lock_recover<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Bunuh seluruh process group proot. Anak guest (bash/apt/dpkg) mewarisi
/// pipe stdout/stderr; kalau hanya proot yang mati, reader thread tidak pernah
/// melihat EOF dan `TOOL_LOCK` tidak dilepas selamanya.
fn kill_group(child: &mut std::process::Child) {
    let pid = child.id() as i32;
    // SAFETY: `child` adalah leader sesi-nya sendiri (pre_exec `setsid` di
    // semua jalur spawn modul ini) sehingga pgid == pid. Pada semua jalur
    // pemanggilan, child BELUM di-reap (belum ada try_wait/wait sukses) —
    // pid masih tertahan oleh `Child`, jadi tidak bisa terpakai ulang
    // sebagai pgid lain di antara pengambilan pid dan sinyal. Cabang
    // "proot sudah keluar" di run_capture menjaga invarian ini dengan
    // mengintip via WNOWAIT (tanpa reap) lalu MEMBUNUH grup sebelum reap
    // terakhir di wait_child_guarded.
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = child.kill();
}

/// Apakah child [pid] sudah keluar, TANPA me-reap-nya (WNOWAIT)? Membiarkan
/// leader tetap zombie-not-reaped berarti pid/pgid-nya masih milik kita,
/// sehingga `kill(-pid)` sesudahnya aman dari daur-ulang pid (B-M2).
fn child_exited_unreaped(pid: i32) -> bool {
    // SAFETY: waitpid dengan konstanta WNOHANG|WNOWAIT hanya membaca status
    // anak yang diminta; null_mut aman karena opsi-opsi itu tidak menulis
    // status. Mengembalikan pid sendiri hanya bila anak itu keluar.
    let r = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG | libc::WNOWAIT) };
    if r == pid {
        return true;
    }
    if r >= 0 {
        // 0 = masih hidup (WNOHANG tanpa perubahan status).
        return false;
    }
    // r < 0: WNOWAIT tidak didukung kernel/bionic versi ini (EINVAL) atau
    // proteksi lain — fallback baca /proc: zombie ('Z') = sudah keluar tapi
    // belum di-reap, semantik yang sama persis.
    proc_stat_is_zombie(pid)
}

/// Apakah `/proc/<pid>/stat` menunjukkan proses zombie? File tak terbaca
/// (sudah hilang / izin) berarti bukan zombie yang bisa kita buktikan →
/// `false`, sama seperti semantik lama.
fn proc_stat_is_zombie(pid: i32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    proc_stat_state(&stat) == Some(b'Z')
}

/// Field state dari isi `/proc/<pid>/stat`. Kolom comm dalam tanda kurung
/// bisa berisi spasi dan kurung, jadi state diambil sebagai field pertama
/// SETELAH kurung tutup TERAKHIR. `None` bila format tidak dikenali.
fn proc_stat_state(stat: &str) -> Option<u8> {
    let close = stat.rfind(')')?;
    let rest = stat.get(close + 1..)?.trim_start();
    rest.as_bytes().first().copied()
}

/// Tunggu child keluar sampai [timeout], tidak lebih (B-M2). `None` = masih
/// hidup saat tenggat habis; pemanggil yang memutuskan (sudah dikill semua
/// jalurnya). Tidak pernah menunggu tanpa batas.
pub(crate) fn wait_bounded(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) | Err(_) => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// Tunggu child dengan pengaman: `wait()` bisa menggantung kalau proses
/// masih hidup tapi pipe-nya sudah tertutup. Setelah [batas] matikan group
/// supaya tidak ada thread yang terjebak memegang `TOOL_LOCK`.
fn wait_child_guarded(
    child: &mut std::process::Child,
    batas: Duration,
) -> Result<std::process::ExitStatus, String> {
    let mulai = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {
                if mulai.elapsed() >= batas {
                    kill_group(child);
                    // Fallback terakhir TETAP berbatas (B-M2): proses yang
                    // tidak mau mati sesudah SIGKILL grup (mis. D-state)
                    // tidak boleh menggantung pemanggil selamanya. Child
                    // yang menyerah di sini dibuang apa adanya.
                    let _ = wait_bounded(child, Duration::from_secs(5));
                    return Err("Proses proot tidak keluar; dihentikan paksa".into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                kill_group(child);
                let _ = wait_bounded(child, Duration::from_secs(5));
                return Err(e.to_string());
            }
        }
    }
}

/// Apakah sesi desktop memakai VirGL. Dibaca `proot_argv` supaya semua
/// perintah di dalam Ubuntu melihat socket/encode yang sama.
static GPU_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn set_gpu_active(active: bool) {
    GPU_ACTIVE.store(active, Ordering::SeqCst);
}

pub fn gpu_active() -> bool {
    GPU_ACTIVE.load(Ordering::SeqCst)
}

/// Folder host yang dipakai bersama Ubuntu untuk socket VirGL.
pub fn virgl_tmp_dir() -> Result<PathBuf, String> {
    let dir = paths::data_dir()?.join("virgl").join("tmp");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// Jalankan perintah dan kembalikan (exit code, gabungan stdout+stderr).
pub fn run_capture(
    command: &str,
    cancel: &AtomicBool,
    on_chunk: &mut dyn FnMut(&str),
    timeout: Option<Duration>,
) -> Result<(i32, String), String> {
    run_capture_in(command, cancel, None, on_chunk, timeout)
}

/// [`run_capture`] dengan folder kerja sesi.
///
/// [workspace] `None` = workspace global (terminal manual, diagnostik,
/// instalasi). Agent mengirim folder sesi supaya sesi terpisah benar-benar
/// terpisah di tingkat bind proot, bukan hanya di argumen perintah.
pub fn run_capture_in(
    command: &str,
    cancel: &AtomicBool,
    workspace: Option<&Path>,
    on_chunk: &mut dyn FnMut(&str),
    timeout: Option<Duration>,
) -> Result<(i32, String), String> {
    if cancel.load(Ordering::Relaxed) {
        return Ok((-1, String::new()));
    }
    // B-M9: poison dipulihkan, bukan Err selamanya — satu panic saat lock
    // dipegang tidak boleh mematikan semua eksekusi tool seumur proses.
    let _tool_guard = lock_recover(&TOOL_LOCK);
    if cancel.load(Ordering::Relaxed) {
        return Ok((-1, String::new()));
    }
    let deadline = timeout.map(|d| Instant::now() + d);
    // Folder tmp unik per proses → dua tool dari sesi berbeda tidak saling
    // menimpa file internal proot. Dibersihkan setelah child selesai.
    let tmp = proot_run_tmp_dir()?;
    let result = (|| -> Result<(i32, String), String> {
        let mut child = spawn_proot_in(command, &tmp, workspace)?;
        // pgid disimpan saat spawn (setsid leader => pgid == pid) untuk
        // kill-grup SEBELUM reap pada semua jalur keluar loop di bawah.
        let pgid = child.id() as i32;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        // Baca kedua pipe di thread terpisah: kalau hanya satu yang dibaca, proses
        // bisa deadlock ketika pipe yang lain penuh. Channel TERBATAS (64)
        // + flag abandon (B-I5): reader tidak pernah menumpuk output tanpa
        // batas dan tidak pernah memblokir selamanya saat ditinggalkan —
        // cucu yang lolos grup (setsid sendiri) sambil memegang pipe tidak
        // bisa menyandera TOOL_LOCK lewat join() di bawah.
        let (tx, rx) = std::sync::mpsc::sync_channel::<String>(64);
        let abandon = Arc::new(AtomicBool::new(false));
        let mut readers = Vec::new();
        let pipes: Vec<Box<dyn Read + Send>> = [
            stdout.map(|p| Box::new(p) as Box<dyn Read + Send>),
            stderr.map(|p| Box::new(p) as Box<dyn Read + Send>),
        ]
        .into_iter()
        .flatten()
        .collect();
        for pipe in pipes {
            let tx = tx.clone();
            let abandon = Arc::clone(&abandon);
            readers.push(std::thread::spawn(move || {
                let mut reader = BufReader::new(pipe);
                let mut decoder = Utf8Decoder::default();
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            // B-M12: potongan byte mengalir lewat decoder
                            // yang menahan urutan UTF-8 yang terpotong.
                            let text = decoder.push(&buf[..n]);
                            if text.is_empty() {
                                continue;
                            }
                            if !send_abandon_aware(&tx, text, &abandon) {
                                return;
                            }
                        }
                    }
                }
                // EOF: flush sisa byte terpotong lewat jalur kirim yang
                // sama dengan potongan biasa (fix round 1) — tail TIDAK
                // lagi dibuang hanya karena channel sesaat penuh; ia
                // terkirim kecuali abandon/disconnect.
                let tail = decoder.flush();
                if !tail.is_empty() {
                    let _ = send_abandon_aware(&tx, tail, &abandon);
                }
            }));
        }
        drop(tx);

        // Bunuh SELURUH process group (bukan hanya proot): anak guest seperti
        // bash/apt/dpkg mewarisi pipe stdout/stderr. Fungsinya dipindah ke
        // modul supaya pemanggilan di jalur wait juga memakai aturan yang sama.
        let mut collected = String::new();
        let mut truncated_head = false;
        let mut timed_out = false;
        loop {
            if deadline.map(|d| Instant::now() >= d).unwrap_or(false) {
                kill_group(&mut child);
                timed_out = true;
                break;
            }
            match rx.recv_timeout(Duration::from_millis(120)) {
                Ok(chunk) => {
                    collected.push_str(&chunk);
                    // Output penuh tetap diteruskan (terminal butuh semuanya);
                    // yang dibatasi hanya salinan yang disimpan di sini.
                    on_chunk(&chunk);
                    trim_capture(&mut collected, &mut truncated_head);
                    if cancel.load(Ordering::Relaxed) {
                        kill_group(&mut child);
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if cancel.load(Ordering::Relaxed) {
                        kill_group(&mut child);
                        break;
                    }
                    // proot sudah keluar tetapi ada anak yatim yang masih
                    // memegang pipe: tanpa ini loop menunggu selamanya dan
                    // TOOL_LOCK tidak pernah dilepas. Deteksi lewat WNOWAIT
                    // (TANPA reap) lalu bunuh grup berdasarkan pgid yang
                    // disimpan saat spawn — SEBELUM reap terakhir mana pun
                    // (B-M2: urutan lama me-reap leader dulu, baru
                    // kill(-pid) atas nomor pid yang sudah bebas).
                    if child_exited_unreaped(pgid) {
                        kill_group(&mut child);
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        // Reader di-join SEBELUM child di-reap, tapi join-nya TERBATAS
        // (B-I5): abandon diset, lalu satu thread joiner meng-join semua
        // reader dan melapor lewat channel; recv_timeout ~2s. Reader yang
        // masih memblokir di read() atas pipe yang dipegang cucu lolos-grup
        // ditinggalkan (handle thread dibuang; ia keluar sendiri begitu
        // pipe tertutup / abandon terbaca di pengiriman berikutnya) —
        // fungsi tetap kembali dan TOOL_LOCK dilepas. Jalur normal (EOF)
        // join selesai seketika karena reader sudah keluar.
        abandon.store(true, Ordering::Relaxed);
        let (joined_tx, joined_rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            for r in readers {
                let _ = r.join();
            }
            let _ = joined_tx.send(());
        });
        let _ = joined_rx.recv_timeout(Duration::from_secs(2));
        // Drain sisa output setelah pipe tertutup.
        while let Ok(chunk) = rx.try_recv() {
            collected.push_str(&chunk);
            on_chunk(&chunk);
            trim_capture(&mut collected, &mut truncated_head);
        }
        let status = wait_child_guarded(&mut child, Duration::from_secs(10));
        if truncated_head {
            let mut head = format!(
                "(output awal dipotong; hanya {} KB terakhir yang disimpan)\n",
                MAX_CAPTURE_BYTES / 1024
            );
            head.push_str(&collected);
            collected = head;
        }
        let status = status.map_err(|e| e.to_string())?;
        if timed_out {
            return Ok((-2, collected));
        }
        if cancel.load(Ordering::Relaxed) {
            return Ok((-1, collected));
        }
        Ok((status.code().unwrap_or(-1), collected))
    })();
    // Jangan hapus saat child masih hidup: proot bisa membaca file tmp-nya
    // sampai proses benar-benar keluar.
    let _ = fs::remove_dir_all(&tmp);
    result
}

/// Tes cepat: dipakai tombol "Tes distro" di Settings.
pub fn diagnostic() -> Result<String, String> {
    let cancel = AtomicBool::new(false);
    let (code, out) = run_capture(
        "cat /etc/os-release | head -2; uname -m; python3 --version 2>&1; git --version 2>&1; \
         ls -a /root/storage | head; \
         echo '--- GL ---'; echo \"GALLIUM_DRIVER=$GALLIUM_DRIVER MESA_LOADER_DRIVER_OVERRIDE=$MESA_LOADER_DRIVER_OVERRIDE LIBGL_ALWAYS_SOFTWARE=$LIBGL_ALWAYS_SOFTWARE\"; \
         timeout 10 glxinfo -B 2>&1 | grep -iE 'renderer|opengl version|direct rendering' | head -5; \
         EGL_PLATFORM=surfaceless timeout 10 eglinfo -B 2>&1 | grep -iE 'renderer|egl version|device' | head -5; true",
        &cancel,
        &mut |_| {},
        None,
    )?;
    Ok(format!("exit {code}\n{out}"))
}

/// Pastikan binary proot dari APK benar-benar executable.
///
/// File di `nativeLibraryDir` sudah 0755, tapi sebagian perangkat memakai
/// mount noexec untuk folder itu pada APK yang di-install dengan
/// `extractNativeLibs=false`. Cek ini dipanggil saat init supaya pesan
/// errornya jelas, bukan "permission denied" misterius.
pub fn check_executable() -> Result<(), String> {
    let Some(proot) = ctx::proot_binary()? else {
        return Err("Binary proot tidak ditemukan di APK.".into());
    };
    let meta = fs::metadata(&proot).map_err(|e| e.to_string())?;
    if meta.permissions().mode() & 0o111 == 0 {
        fs::set_permissions(&proot, fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

// -------------------------------------------------------- desktop (VNC/XFCE)

/// Proses daemon desktop yang masih harus hidup setelah perintah `start` selesai.
///
/// `run_capture` sengaja TIDAK dipakai untuk daemon: ia memakai
/// `--kill-on-exit`, sehingga anak guest ikut mati begitu bash selesai. Di sini
/// proot dijalankan tanpa flag itu, stdio dibuang ke /dev/null, dan child
/// disimpan supaya grupnya bisa dibunuh lewat `kill(-pid)` saat Stop.
static DESKTOP_CHILDREN: OnceLock<Mutex<Vec<(std::process::Child, PathBuf)>>> = OnceLock::new();

fn desktop_children() -> &'static Mutex<Vec<(std::process::Child, PathBuf)>> {
    DESKTOP_CHILDREN.get_or_init(|| Mutex::new(Vec::new()))
}

/// Status ringkas untuk kartu tab Desktop.
pub fn desktop_status() -> Result<String, String> {
    let installed = is_installed();
    let rootfs = ctx::rootfs_dir()?;
    // Ubuntu 24.04 (noble) mengganti nama biner Xvnc menjadi `Xtigervnc`.
    // Cek keduanya supaya paket yang sudah terpasang tidak dilaporkan "belum".
    let vnc = ["usr/bin/Xtigervnc", "usr/bin/Xvnc"]
        .iter()
        .any(|p| rootfs.join(p).is_file());
    let xfce = rootfs.join("usr/bin/startxfce4").is_file();
    // B-M11: status tidak boleh berbohong selamanya — child yang sudah
    // mati di-reap (try_wait) dan dibuang dari tracking (folder tmp-nya
    // dibersihkan seperti stop_desktop); hanya child yang terbukti masih
    // hidup yang membuat status "running".
    let running = {
        let mut guard = lock_recover(desktop_children());
        let mut alive: Vec<(std::process::Child, PathBuf)> = Vec::new();
        for (child, tmp) in guard.drain(..) {
            let mut child = child;
            match child.try_wait() {
                Ok(None) => alive.push((child, tmp)),
                _ => {
                    let _ = fs::remove_dir_all(&tmp);
                }
            }
        }
        let running = !alive.is_empty();
        *guard = alive;
        running
    };
    Ok(json!({
        "ubuntu": installed,
        "vnc_installed": vnc,
        "xfce_installed": xfce,
        "running": running,
        "host": "127.0.0.1",
        "port": 5901,
        "width": 1024,
        "height": 640,
    })
    .to_string())
}

/// Pasang paket yang dibutuhkan desktop grafis di dalam proot.
pub fn install_desktop(ev: &dyn Events, cancel: &AtomicBool) -> Result<(), String> {
    if !is_installed() {
        return Err("Ubuntu 24 belum dipasang. Pasang dulu lewat tab Setelan.".into());
    }
    let cmd = "apt-get update -qq && \
               DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
               tigervnc-standalone-server xfce4 xterm dbus-x11 xdotool mesa-utils";
    let (code, out) = run_capture(
        cmd,
        cancel,
        &mut |chunk| ev.output(chunk),
        Some(Duration::from_secs(30 * 60)),
    )?;
    if code != 0 {
        return Err(format!(
            "Gagal memasang desktop (exit {code}). {}",
            tail_text(&out, 1_200)
        ));
    }
    Ok(())
}

fn tail_text(s: &str, n: usize) -> String {
    tail(s, n)
}

/// Jalankan satu daemon di proot tanpa `--kill-on-exit`.
pub(crate) fn spawn_daemon(command: &str) -> Result<(std::process::Child, PathBuf), String> {
    spawn_daemon_in(command, None)
}

/// Sama seperti [`spawn_daemon`], dengan workspace sesi tertentu yang
/// di-bind ke `/root/storage` (dipakai server OpenCode agar foldernya sama
/// dengan yang dipakai chat Arka sesi aktif).
pub(crate) fn spawn_daemon_in(
    command: &str,
    workspace: Option<&std::path::Path>,
) -> Result<(std::process::Child, PathBuf), String> {
    spawn_daemon_env(command, workspace, &[])
}

/// Rencana env host spawn daemon (whitelist, fix round 1): basis kosong
/// lalu HANYA pasangan tetap [`proot_env`] + pasangan tamu eksplisit.
/// Fungsi murni supaya inventaris env guest bisa diuji tanpa proses.
fn daemon_env_plan(
    fixed: Vec<(String, String)>,
    env_pairs: &[(String, String)],
) -> Vec<(String, String)> {
    let mut plan = fixed;
    plan.extend(env_pairs.iter().cloned());
    plan
}

/// Sama seperti [`spawn_daemon_in`], dengan pasangan env tamu tambahan.
///
/// Env proses proot host DIMULAI KOSONG (`env_clear()`), lalu hanya
/// whitelist [`daemon_env_plan`] yang diset: pasangan tetap proot
/// (`LD_LIBRARY_PATH`, `PROOT_TMP_DIR`, `PROOT_LOADER` bila ada — proot
/// host tetap bisa launch karena argv[0] absolut dan crate ini tidak
/// membaca `std::env` di jalur ini) + pasangan tamu eksplisit. Guest
/// mewarisi tepat pasangan itu (argv tanpa `env -i` hanya pada jalur
/// berpasangan — lihat [`proot_argv_in`]), ditambah assignment tetap
/// guest (HOME/PATH/TERM/LANG/PROOT_* dan, khusus jalur ini,
/// `LD_LIBRARY_PATH=/usr/lib:/lib`). Nilai-nilai ini TIDAK pernah masuk
/// ke string perintah bash maupun elemen argv mana pun, sehingga kanal
/// `/proc/<proot-pid>/cmdline` yang dulu membocorkan password + kunci API
/// lewat interpolasi `{exports}...PASSWORD={pw}` tertutup (B-I3). Sisa
/// yang diterima: env tetap terlihat proses turunan server (kelas desktop
/// M-7) — sama seperti desktop yang memang menyuntik lewat env proses.
pub(crate) fn spawn_daemon_env(
    command: &str,
    workspace: Option<&std::path::Path>,
    env_pairs: &[(String, String)],
) -> Result<(std::process::Child, PathBuf), String> {
    let tmp = proot_run_tmp_dir()?;
    let guest_env = if env_pairs.is_empty() {
        None
    } else {
        Some(env_pairs)
    };
    let mut argv = proot_argv_in(command, &tmp, workspace, false, guest_env)?;
    argv.retain(|a| a != "--kill-on-exit");
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    cmd.env_clear();
    for (k, v) in daemon_env_plan(proot_env(&tmp)?, env_pairs) {
        cmd.env(k, v);
    }
    cmd.stdout(Stdio::null())
        .stderr(Stdio::null())
        .stdin(Stdio::null());
    // SAFETY: sama seperti spawn_proot_in — closure hanya memanggil
    // setsid() dan membaca errno bila gagal. Child menjadi leader grup
    // sendiri (pgid == pid) untuk kill(-pid) di stop.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn().map_err(|e| format!("Gagal menjalankan desktop: {e}"))?;
    Ok((child, tmp))
}

/// Nyalakan Xvnc (:1, port 5901, tanpa password karena hanya di 127.0.0.1)
/// lalu sesi XFCE di display yang sama.
pub fn start_desktop() -> Result<String, String> {
    stop_desktop()?;
    // noble memakai `Xtigervnc`; rilis lama memakai `Xvnc`. Jangan hardcode:
    // resolve di dalam proot supaya apa pun yang terpasang yang dipakai.
    let vnc_cmd = "mkdir -p /root/.vnc /tmp/.X11-unix; \
                   VNC=$(command -v Xtigervnc || command -v Xvnc || true); \
                   if [ -z \"$VNC\" ]; then \
                     echo 'Biner Xtigervnc/Xvnc tidak ditemukan di Ubuntu' > /tmp/arka-vnc.log; \
                     exit 1; \
                   fi; \
                   exec \"$VNC\" :1 -geometry 1024x640 -depth 24 \
                   -rfbport 5901 -localhost yes -ac -SecurityTypes None -desktop Arka \
                   > /tmp/arka-vnc.log 2>&1";
    let vnc = spawn_daemon(vnc_cmd)?;
    // B-M11: catat child VNC di tracking SEGERA setelah spawn — sebelum
    // probe port / spawn WM — supaya jalur gagal "tidak siap" di bawah
    // (stop_desktop) benar-benar menjangkau proses ini, bukan membocorkan
    // VNC yatim yang menahan port 5901.
    lock_recover(desktop_children()).push(vnc);
    std::thread::sleep(Duration::from_secs(2));

    // Pastikan port benar-benar terbuka sebelum UI mulai menghubungkan viewer.
    let mut ready = false;
    for _ in 0..20 {
        if std::net::TcpStream::connect_timeout(
            &"127.0.0.1:5901"
                .parse::<std::net::SocketAddr>()
                .map_err(|e| e.to_string())?,
            Duration::from_millis(500),
        )
        .is_ok()
        {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !ready {
        stop_desktop()?;
        // Baca log dari host (rootfs adalah folder biasa di /data/data/app)
        // supaya pesan error asli Xvnc ikut tampil di UI, bukan tebakan.
        let log = ctx::rootfs_dir()
            .ok()
            .and_then(|r| std::fs::read_to_string(r.join("tmp/arka-vnc.log")).ok())
            .unwrap_or_default();
        return Err(format!(
            "Server VNC tidak membuka port 5901. {}",
            if log.trim().is_empty() {
                "Coba 'Tes distro' di Setelan.".to_string()
            } else {
                format!("Log: {}", tail_text(&log, 600))
            }
        ));
    }
    // Uji dulu apakah VirGL benar-benar dipakai. Kalau tidak, jangan
    // paksakan virpipe ke window manager (gejalanya: layar hitam + kursor).
    let mut gpu_mode = "software".to_string();
    if gpu_active() {
        let cancel = AtomicBool::new(false);
        let probe = "export DISPLAY=:1; \
                     LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=virpipe \
                     MESA_NO_ERROR=1 timeout 15 glxinfo -B 2>&1 | head -30";
        if let Ok((code, out)) = run_capture(
            probe,
            &cancel,
            &mut |_| {},
            Some(Duration::from_secs(25)),
        ) {
            let low = out.to_lowercase();
            if code == 0 && (low.contains("virgl") || low.contains("virpipe")) {
                gpu_mode = "virgl".to_string();
            }
        }
    }

    let prefix = if gpu_mode == "virgl" {
        "export DISPLAY=:1; export LIBGL_ALWAYS_SOFTWARE=1; \
         export GALLIUM_DRIVER=virpipe; export MESA_NO_ERROR=1; \
         export MESA_GLES_VERSION_OVERRIDE=3.1; \
         export VTEST_SOCKET_NAME=/tmp/.virgl_test; \
         exec /usr/bin/startxfce4 > /tmp/arka-wm.log 2>&1"
    } else {
        "export DISPLAY=:1; exec /usr/bin/startxfce4 > /tmp/arka-wm.log 2>&1"
    };
    // MINOR-7: WM spawn gagal → drain tracking (VNC tercatat sejak spawn)
    // sebelum Err naik, supaya tidak ada VNC yatim penahan port 5901.
    let wm = match spawn_daemon(prefix) {
        Ok(w) => w,
        Err(e) => {
            let _ = stop_desktop();
            return Err(e);
        }
    };
    // VNC sudah tercatat sejak spawn (B-M11); WM menyusul di sini.
    lock_recover(desktop_children()).push(wm);
    Ok(json!({
        "port": 5901,
        "width": 1024,
        "height": 640,
        "gpu": gpu_mode,
    })
    .to_string())
}

/// Matikan seluruh grup proses desktop dan bersihkan folder tmp proot-nya.
pub fn stop_desktop() -> Result<(), String> {
    let taken = lock_recover(desktop_children())
        .drain(..)
        .collect::<Vec<_>>();
    for (mut child, tmp) in taken {
        let pid = child.id() as i32;
        // SAFETY: child adalah leader setsid dari spawn_daemon_env
        // (pgid == pid) dan belum pernah di-reap pada jalur ini, jadi
        // pid-nya tidak bisa terpakai ulang; kill(-pid) menarget tepat
        // grup proses daemon desktop ini.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
        // B-M2: tunggu TERBATAS — anak yang tak mau mati tidak boleh
        // menggantung thread stop selamanya.
        let _ = wait_bounded(&mut child, Duration::from_secs(5));
        let _ = fs::remove_dir_all(&tmp);
    }
    Ok(())
}

/// Implementasi [`Shell`] untuk Android: `bash` di dalam Ubuntu (proot).
///
/// Satu-satunya penghubung antara agent loop (platform-agnostic) dan proot.
/// Di Windows padanannya `PwshShell` di crate desktop.
pub struct ProotShell;

impl Shell for ProotShell {
    fn status(&self) -> Result<serde_json::Value, String> {
        serde_json::to_value(status()?).map_err(|e| e.to_string())
    }

    fn prepare(&self, ev: &dyn Events, cancel: &AtomicBool) -> Result<(), String> {
        install(ev, cancel)
    }

    fn exec(
        &self,
        command: &str,
        cancel: &AtomicBool,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<ExecOutcome, String> {
        // Tool chat: 120 detik. Satu perintah macet tidak boleh menghentikan
        // seluruh antrean TOOL_LOCK dan semua chat lain.
        self.exec_with_timeout(command, cancel, on_chunk, Some(Duration::from_secs(120)))
    }

    fn exec_in(
        &self,
        command: &str,
        cwd: Option<&std::path::Path>,
        cancel: &AtomicBool,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<ExecOutcome, String> {
        // Batas 120 detik sama seperti `exec`: satu perintah macet tidak boleh
        // menghentikan antrean TOOL_LOCK dan semua chat lain.
        if command.trim().is_empty() {
            return Err("Perintah kosong".into());
        }
        let timeout = Some(Duration::from_secs(120));
        let (code, output) = run_capture_in(command, cancel, cwd, on_chunk, timeout)?;
        Ok(ExecOutcome {
            code,
            output,
            timed_out: code == -2,
            canceled: cancel.load(Ordering::Relaxed),
        })
    }

    fn exec_with_timeout(
        &self,
        command: &str,
        cancel: &AtomicBool,
        on_chunk: &mut dyn FnMut(&str),
        timeout: Option<Duration>,
    ) -> Result<ExecOutcome, String> {
        if command.trim().is_empty() {
            return Err("Perintah kosong".into());
        }
        let (code, output) = run_capture(command, cancel, on_chunk, timeout)?;
        Ok(ExecOutcome {
            code,
            output,
            timed_out: code == -2,
            canceled: cancel.load(Ordering::Relaxed),
        })
    }

    fn exec_in_with_timeout(
        &self,
        command: &str,
        cwd: Option<&Path>,
        cancel: &AtomicBool,
        on_chunk: &mut dyn FnMut(&str),
        timeout: Option<Duration>,
    ) -> Result<ExecOutcome, String> {
        if command.trim().is_empty() {
            return Err("Perintah kosong".into());
        }
        let (code, output) = run_capture_in(command, cancel, cwd, on_chunk, timeout)?;
        Ok(ExecOutcome {
            code,
            output,
            timed_out: code == -2,
            canceled: cancel.load(Ordering::Relaxed),
        })
    }

    fn diagnostic(&self) -> Result<String, String> {
        diagnostic()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        daemon_env_plan, download_stalled, libs_ready_cached, proc_stat_state,
        send_abandon_aware, Utf8Decoder, DOWNLOAD_STALL_TIMEOUT,
    };
    use std::sync::Mutex;

    #[test]
    fn decoder_utuh_tanpa_potongan() {
        let mut d = Utf8Decoder::default();
        assert_eq!(d.push("halo dunia".as_bytes()), "halo dunia");
        assert_eq!(d.flush(), "");
    }

    #[test]
    fn decoder_karakter_multibyte_terpotong_di_setiap_offset() {
        // é = 2 byte, €/— = 3 byte, 🚀 = 4 byte: potong input gabungannya
        // di SETIAP offset byte dan pastikan hasil akhirnya persis sama
        // (tidak ada karakter yang rusak jadi � di batas potongan).
        let input = "aé€—🚀z";
        let bytes = input.as_bytes();
        for split in 0..=bytes.len() {
            let mut d = Utf8Decoder::default();
            let mut out = d.push(&bytes[..split]);
            out.push_str(&d.push(&bytes[split..]));
            out.push_str(&d.flush());
            assert_eq!(out, input, "potongan di byte {split} merusak output");
        }
    }

    #[test]
    fn decoder_byte_tidak_valid_jadi_replacement() {
        let mut d = Utf8Decoder::default();
        let out = d.push(&[b'a', 0xFF, b'b']);
        assert_eq!(out, "a\u{FFFD}b");
    }

    #[test]
    fn decoder_flush_urutan_terpotong_di_eof() {
        let mut d = Utf8Decoder::default();
        // Awalan 🚀 (F0 9F 9A 80) tanpa byte terakhir, lalu EOF.
        assert_eq!(d.push(&[0xF0, 0x9F, 0x9A]), "");
        assert_eq!(d.flush(), "\u{FFFD}");
    }

    #[test]
    fn libs_ready_hanya_cache_ok() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let slot: Mutex<Option<Result<(), String>>> = Mutex::new(None);
        let calls = AtomicUsize::new(0);
        // Gagal pertama TIDAK di-cache: panggilan berikutnya menghitung ulang.
        let first = libs_ready_cached(&slot, || {
            calls.fetch_add(1, Ordering::SeqCst);
            Err("sementara".to_string())
        });
        assert!(first.is_err());
        let second = libs_ready_cached(&slot, || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        assert!(second.is_ok());
        // Ok TER-cache: compute tidak dipanggil lagi.
        let third = libs_ready_cached(&slot, || {
            calls.fetch_add(1, Ordering::SeqCst);
            Err("tidak boleh dipanggil".to_string())
        });
        assert!(third.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn daemon_env_plan_hanya_whitelist() {
        // Basis kosong (env_clear di pemanggil) + tepat pasangan tetap dan
        // pasangan tamu, tanpa tambahan apa pun di antaranya.
        let fixed = vec![
            ("LD_LIBRARY_PATH".to_string(), "/libs".to_string()),
            ("PROOT_TMP_DIR".to_string(), "/tmp/x".to_string()),
        ];
        let secrets = vec![
            ("OPENCODE_SERVER_PASSWORD".to_string(), "pw".to_string()),
            ("ARKA_X_API_KEY".to_string(), "key".to_string()),
        ];
        let plan = daemon_env_plan(fixed.clone(), &secrets);
        let mut expected = fixed;
        expected.extend(secrets);
        assert_eq!(plan, expected);
        assert_eq!(daemon_env_plan(vec![], &[]), Vec::<(String, String)>::new());
    }

    #[test]
    fn proc_stat_state_dari_stat_baku() {
        assert_eq!(
            proc_stat_state("1234 (proot) S 1 1234 1234 0 -1 4194304"),
            Some(b'S')
        );
        assert_eq!(
            proc_stat_state("1234 (proot) Z 1 1234 1234 0 -1 4194304"),
            Some(b'Z')
        );
    }

    #[test]
    fn proc_stat_state_comm_berkurung_dan_spasi() {
        // comm berisi spasi dan kurung: state adalah field pertama sesudah
        // kurung TUTUP terakhir.
        assert_eq!(
            proc_stat_state("99 (my proc (x)) R 1 99 99 0 -1 100"),
            Some(b'R')
        );
        assert_eq!(
            proc_stat_state("99 (a)b(c) Z 1 99 99 0 -1 100"),
            Some(b'Z')
        );
    }

    #[test]
    fn proc_stat_state_format_rusak_none() {
        assert_eq!(proc_stat_state(""), None);
        assert_eq!(proc_stat_state("tanpa kurung sama sekali"), None);
        assert_eq!(proc_stat_state("123 (proot)"), None);
    }

    #[test]
    fn stall_unduhan_atas_batas_waktu() {
        use std::time::{Duration, Instant};
        // B-M5: keputusan stall murni — di bawah batas bukan stall, tepat
        // di/se lewat batas adalah stall.
        let now = Instant::now();
        assert!(!download_stalled(now, now));
        assert!(!download_stalled(
            now - (DOWNLOAD_STALL_TIMEOUT - Duration::from_secs(1)),
            now
        ));
        assert!(download_stalled(now - DOWNLOAD_STALL_TIMEOUT, now));
        assert!(download_stalled(
            now - (DOWNLOAD_STALL_TIMEOUT + Duration::from_secs(60)),
            now
        ));
    }

    #[test]
    fn kirim_abandon_aware_menunggu_ruang() {
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;
        let (tx, rx) = std::sync::mpsc::sync_channel::<String>(1);
        tx.try_send("pertama".to_string()).expect("channel kosong");
        let abandon = std::sync::Arc::new(AtomicBool::new(false));
        let abandon2 = std::sync::Arc::clone(&abandon);
        let handle = std::thread::spawn(move || {
            send_abandon_aware(&tx, "kedua".to_string(), &abandon2)
        });
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(rx.recv().expect("pertama"), "pertama");
        assert_eq!(rx.recv().expect("kedua terkirim sesudah ruang bebas"), "kedua");
        assert!(handle.join().expect("thread pengirim"), "kirim harus melaporkan sukses");
    }

    #[test]
    fn kirim_abandon_aware_berhenti_saat_abandon() {
        use std::sync::atomic::AtomicBool;
        let (tx, rx) = std::sync::mpsc::sync_channel::<String>(1);
        tx.try_send("penuh".to_string()).expect("channel kosong");
        let abandon = AtomicBool::new(true);
        assert!(
            !send_abandon_aware(&tx, "tail".to_string(), &abandon),
            "abandon ter-set harus menghentikan pengiriman"
        );
        assert_eq!(rx.try_recv().expect("isi awal"), "penuh");
        assert!(rx.try_recv().is_err(), "tail tidak boleh terkirim saat abandon");
    }
}

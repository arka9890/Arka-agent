//! Tool berkas terstruktur yang dijalankan agent.
//!
//! Bedanya dengan `run_command` ada di **siapa yang menafsirkan path**. Di
//! sini path di-resolve oleh [`crate::sandbox`], bukan oleh shell, sehingga
//! batas workspace benar-benar bisa ditegakkan: `..`, path absolut di luar
//! root, dan symlink yang menunjuk keluar ditolak atau meminta izin, apa pun
//! trik yang dipakai model.
//!
//! Alur izinnya satu arah dan sengaja sederhana: kalau [`Target::scope`]
//! `Outside`, minta persetujuan satu kali untuk (operasi, path). Setelah
//! disetujui, izin itu langsung terpakai dan hangus. Tidak ada jalur lain
//! untuk menyentuh berkas di luar workspace selain lewat `run_command`, yang
//! punya izinnya sendiri.

use crate::events::Events;
use crate::file;
use crate::sandbox::{self, Op, Scope};
use crate::ui;
use serde_json::Value;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// Batas ukuran keluaran yang dikembalikan ke model (karakter).
pub const MAX_OUTPUT_CHARS: usize = 40_000;

/// Konteks satu eksekusi tool.
pub struct Ctx<'a> {
    /// Root workspace sesi ini (path host).
    pub root: &'a Path,
    /// Nama lain root di lingkungan tool (Android: `/root/storage`).
    pub alias: Option<&'a str>,
    pub session: &'a str,
}

fn arg<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(|v| v.as_str()).unwrap_or("")
}

/// Potong keluaran panjang dari depan, sisakan ekornya.
fn tail(s: &str, max: usize) -> String {
    let len = s.chars().count();
    if len <= max {
        return s.to_string();
    }
    let skipped = len - max;
    let kept: String = s.chars().skip(skipped).collect();
    format!("…({skipped} karakter awal dipotong)\n{kept}")
}

/// Pastikan operasi pada [path] diizinkan.
///
/// `Ok(())` kalau di dalam workspace, atau kalau pengguna menyetujui operasi
/// di luar workspace. Izin yang baru diberikan langsung dihabiskan, jadi
/// operasi berikutnya pada path yang sama harus bertanya lagi.
fn ensure_allowed(
    ctx: &Ctx,
    ev: &dyn Events,
    cancel: &AtomicBool,
    op: Op,
    raw: &str,
) -> Result<(), String> {
    let target = sandbox::resolve_with_alias(ctx.root, ctx.alias, raw)?;
    if target.scope == Scope::Inside {
        return Ok(());
    }
    let key = target.key();
    let detail = format!(
        "Path ini berada di luar workspace sesi ini:\n{}\n\n\
         Izin yang kamu berikan berlaku untuk SATU operasi {} pada path itu saja. \
         Operasi berikutnya akan bertanya lagi.",
        target.path.display(),
        op.as_str()
    );
    // Izin tidak boleh dipakai ulang lintas permintaan: `take` menghabiskan
    // jatah tepat saat operasi disetujui.
    if sandbox::has(ctx.session, op, &key) && sandbox::take(ctx.session, op, &key) {
        return Ok(());
    }
    match ui::ask_approval(
        ev,
        ctx.session,
        &format!("Akses di luar workspace ({})", op.as_str()),
        raw,
        &detail,
        cancel,
    )? {
        true => {
            // Kartu sudah disetujui; jatah yang mungkin tersisa dibersihkan
            // supaya tidak terpakai dua kali.
            sandbox::take(ctx.session, op, &key);
            Ok(())
        }
        false => Err("Ditolak pengguna: akses di luar workspace tidak diizinkan.".into()),
    }
}

/// `list_files` — daftar isi satu folder.
pub fn list_files(
    ctx: &Ctx,
    ev: &dyn Events,
    cancel: &AtomicBool,
    args: &Value,
) -> Result<(String, String), String> {
    let raw = arg(args, "path");
    let raw = if raw.trim().is_empty() { "." } else { raw };
    ensure_allowed(ctx, ev, cancel, Op::List, raw)?;
    let target = sandbox::resolve_with_alias(ctx.root, ctx.alias, raw)?;
    if !target.path.is_dir() {
        return Err(format!("Bukan folder: {raw}"));
    }
    let mut entries: Vec<_> = std::fs::read_dir(&target.path)
        .map_err(|e| format!("Gagal membaca folder: {e}"))?
        .flatten()
        .collect();
    entries.sort_by_key(|e| {
        let is_dir = e.path().is_dir();
        (std::cmp::Reverse(is_dir), e.file_name())
    });
    let mut out = String::new();
    for e in entries {
        let meta = e.metadata().ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let name = e.file_name().to_string_lossy().to_string();
        if is_dir {
            out.push_str(&format!("{name}/\n"));
        } else {
            out.push_str(&format!("{name}  {size} B\n"));
        }
    }
    if out.is_empty() {
        out.push_str("(folder kosong)\n");
    }
    Ok((out.clone(), tail(&out, MAX_OUTPUT_CHARS)))
}

/// `read_file` — baca satu berkas sebagai teks.
pub fn read_file(
    ctx: &Ctx,
    ev: &dyn Events,
    cancel: &AtomicBool,
    args: &Value,
) -> Result<(String, String), String> {
    let raw = arg(args, "path");
    if raw.trim().is_empty() {
        return Err("Argumen `path` wajib diisi.".into());
    }
    ensure_allowed(ctx, ev, cancel, Op::Read, raw)?;
    let target = sandbox::resolve_with_alias(ctx.root, ctx.alias, raw)?;
    let meta = std::fs::metadata(&target.path).map_err(|e| format!("Gagal membaca: {e}"))?;
    if meta.is_dir() {
        return Err(format!("{raw} adalah folder, pakai list_files."));
    }
    if meta.len() > file::MAX_TEXT_BYTES {
        return Err(format!(
            "Berkas terlalu besar ({} MB, maksimum 2 MB). Pakai run_command untuk memotongnya.",
            meta.len() / 1024 / 1024
        ));
    }
    let bytes = std::fs::read(&target.path).map_err(|e| format!("Gagal membaca: {e}"))?;
    let text = String::from_utf8_lossy(&bytes).to_string();
    let shown = tail(&text, MAX_OUTPUT_CHARS);
    Ok((text.clone(), shown))
}

/// `write_file` — tulis (atau timpa) satu berkas.
pub fn write_file(
    ctx: &Ctx,
    ev: &dyn Events,
    cancel: &AtomicBool,
    args: &Value,
) -> Result<(String, String), String> {
    let raw = arg(args, "path");
    if raw.trim().is_empty() {
        return Err("Argumen `path` wajib diisi.".into());
    }
    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Argumen `content` wajib diisi.".to_string())?;
    ensure_allowed(ctx, ev, cancel, Op::Write, raw)?;
    let target = sandbox::resolve_with_alias(ctx.root, ctx.alias, raw)?;
    if let Some(parent) = target.path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Gagal membuat folder: {e}"))?;
    }
    std::fs::write(&target.path, content.as_bytes()).map_err(|e| format!("Gagal menulis: {e}"))?;
    let msg = format!(
        "Tersimpan: {} ({} byte).",
        target.path.display(),
        content.len()
    );
    Ok((msg.clone(), msg))
}

/// `delete_path` — hapus satu berkas atau folder.
pub fn delete_path(
    ctx: &Ctx,
    ev: &dyn Events,
    cancel: &AtomicBool,
    args: &Value,
) -> Result<(String, String), String> {
    let raw = arg(args, "path");
    if raw.trim().is_empty() {
        return Err("Argumen `path` wajib diisi.".into());
    }
    let target = sandbox::resolve_with_alias(ctx.root, ctx.alias, raw)?;
    // Akar workspace sendiri tidak boleh dihapus, walau path-nya "di dalam".
    let root_canon = sandbox::canonical_lenient(ctx.root);
    if target.path == root_canon {
        return Err("Folder workspace tidak bisa dihapus.".into());
    }
    ensure_allowed(ctx, ev, cancel, Op::Delete, raw)?;
    let target = sandbox::resolve_with_alias(ctx.root, ctx.alias, raw)?;
    if target.path.is_dir() {
        std::fs::remove_dir_all(&target.path)
            .map_err(|e| format!("Gagal menghapus folder: {e}"))?;
    } else {
        std::fs::remove_file(&target.path).map_err(|e| format!("Gagal menghapus berkas: {e}"))?;
    }
    let msg = format!("Dihapus: {}", target.path.display());
    Ok((msg.clone(), msg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::Events;
    use serde_json::json;
    use std::fs;

    /// Event uji yang langsung menjawab kartu persetujuan.
    ///
    /// `NoopEvents` tidak pernah menjawab, sehingga tool yang meminta izin
    /// akan menunggu sampai batas waktu 5 menit — di dalam test itu berarti
    /// hang, bukan gagal.
    struct Auto {
        answer: i32,
        asked: std::sync::Mutex<Vec<String>>,
    }

    impl Auto {
        fn new(answer: i32) -> Self {
            Self {
                answer,
                asked: std::sync::Mutex::new(Vec::new()),
            }
        }
        fn count(&self) -> usize {
            self.asked.lock().unwrap().len()
        }
    }

    impl Events for Auto {
        fn delta(&self, _: &str) {}
        fn done(&self, _: &str) {}
        fn error(&self, _: &str) {}
        fn tool(&self, _: &str, _: &str) {}
        fn approval(&self, id: &str, action: &str, _: &str, _: &str) -> bool {
            self.asked.lock().unwrap().push(action.to_string());
            crate::ui::resolve_approval_choice(id, self.answer);
            true
        }
        fn question(&self, _: &str, _: &str, _: &[String], _: &[Value]) -> bool {
            true
        }
        fn progress(&self, _: i32, _: &str) {}
        fn output(&self, _: &str) {}
    }
    use std::path::PathBuf;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "arka-tools-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ctx<'a>(root: &'a Path, session: &'a str) -> Ctx<'a> {
        Ctx {
            root,
            alias: None,
            session,
        }
    }

    #[test]
    fn read_and_write_inside_workspace() {
        let root = tmp("rw");
        let ev = Auto::new(0);
        let cancel = AtomicBool::new(false);
        let c = ctx(&root, "uji-tools-rw");

        let w = json!({"path": "catatan.txt", "content": "halo"});
        write_file(&c, &ev, &cancel, &w).unwrap();

        let r = json!({"path": "catatan.txt"});
        let (full, _) = read_file(&c, &ev, &cancel, &r).unwrap();
        assert_eq!(full, "halo");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn list_files_reports_entries() {
        let root = tmp("list");
        fs::write(root.join("a.txt"), "x").unwrap();
        fs::create_dir_all(root.join("sub")).unwrap();
        let ev = Auto::new(0);
        let cancel = AtomicBool::new(false);
        let c = ctx(&root, "uji-tools-list");

        let (out, _) = list_files(&c, &ev, &cancel, &json!({"path": ""})).unwrap();
        assert!(out.contains("sub/"), "folder harus muncul: {out}");
        assert!(out.contains("a.txt"), "berkas harus muncul: {out}");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn outside_read_is_denied_without_approval() {
        let root = tmp("deny");
        let ev = Auto::new(0); // menolak
        let cancel = AtomicBool::new(false);
        let c = ctx(&root, "uji-tools-deny");

        let err = read_file(&c, &ev, &cancel, &json!({"path": "/etc/hosts"})).unwrap_err();
        assert!(err.contains("Ditolak"), "harus ditolak: {err}");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn outside_read_runs_once_after_approval_then_asks_again() {
        let root = tmp("once");
        let outside = tmp("once-out");
        fs::write(outside.join("data.txt"), "rahasia").unwrap();
        let path = outside.join("data.txt").to_string_lossy().to_string();

        let ev = Auto::new(1); // izinkan sekali
        let cancel = AtomicBool::new(false);
        let session = format!("uji-tools-once-{}", std::process::id());
        sandbox::revoke_session(&session);
        let c = ctx(&root, &session);

        let (full, _) = read_file(&c, &ev, &cancel, &json!({ "path": path })).unwrap();
        assert_eq!(full, "rahasia");
        assert_eq!(ev.count(), 1, "kartu muncul sekali");

        // Operasi kedua pada path yang sama harus bertanya lagi.
        let err = {
            let deny = Auto::new(0);
            read_file(&c, &deny, &cancel, &json!({ "path": path })).unwrap_err()
        };
        assert!(
            err.contains("Ditolak"),
            "izin sekali pakai harus habis: {err}"
        );

        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&outside).ok();
    }

    #[test]
    fn workspace_root_itself_cannot_be_deleted() {
        let root = tmp("delroot");
        let ev = Auto::new(0);
        let cancel = AtomicBool::new(false);
        let c = ctx(&root, "uji-tools-delroot");

        let err = delete_path(&c, &ev, &cancel, &json!({"path": "."})).unwrap_err();
        assert!(err.contains("tidak bisa dihapus"), "{err}");
        assert!(root.exists());

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn alias_path_counts_as_inside() {
        let root = tmp("alias");
        fs::write(root.join("a.txt"), "isi").unwrap();
        let ev = Auto::new(0);
        let cancel = AtomicBool::new(false);
        let c = Ctx {
            root: &root,
            alias: Some("/root/storage"),
            session: "uji-tools-alias",
        };

        let (full, _) =
            read_file(&c, &ev, &cancel, &json!({"path": "/root/storage/a.txt"})).unwrap();
        assert_eq!(full, "isi");

        fs::remove_dir_all(&root).ok();
    }
}

//! Path khusus Android untuk proot (rootfs, library native, folder tmp).
//!
//! Path umum (data, workspace, skill) ada di `arka_core::paths`; modul ini
//! hanya menambah hal yang tidak ada di platform lain. Karena itu crate
//! `arka-android` tidak ikut dicompile untuk Windows.

use arka_core::paths;
use std::path::PathBuf;

pub fn files_dir() -> Result<PathBuf, String> {
    paths::data_dir()
}

pub fn rootfs_dir() -> Result<PathBuf, String> {
    paths::rootfs()
}

pub fn workspace_dir() -> Result<PathBuf, String> {
    paths::workspace()
}

/// Akar workspace yang dikirim UI, atau workspace global kalau kosong.
///
/// Sejak workspace dipisah per sesi, tab File dan Terminal mengirim folder
/// sesi yang sedang dibuka. String kosong berarti sesi lama (tanpa workspace
/// sendiri) atau pemanggil yang memang ingin folder global — perilakunya sama
/// seperti sebelum fitur workspace per sesi ada, jadi tidak ada folder yang
/// tiba-tiba berpindah.
///
/// Folder **tidak** dibuat di sini: `file::list_at` dan kawan-kawan sudah
/// menangani akar yang belum ada, dan membuat folder untuk path salah ketik
/// hanya menyembunyikan masalah.
pub fn workspace_root(raw: &str) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        workspace_dir()
    } else {
        Ok(PathBuf::from(raw))
    }
}

/// Sama seperti [`workspace_root`], tetapi folder dipastikan ada.
///
/// Dipakai jalur yang menulis ke workspace (tool berkas, terminal): tanpa
/// folder yang ada, `bash` gagal start dan proot menolak bind.
pub fn workspace_root_created(raw: &str) -> Result<PathBuf, String> {
    let dir = workspace_root(raw)?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

pub fn native_lib_dir() -> Result<PathBuf, String> {
    paths::native_lib_dir()
}

pub fn proot_tmp_dir() -> Result<PathBuf, String> {
    let dir = paths::data_dir()?.join("proot-tmp");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

pub fn proot_libs_dir() -> Result<PathBuf, String> {
    let dir = paths::data_dir()?.join("proot-libs");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// Cari file `lib*.so` hasil ekstraksi APK di nativeLibraryDir.
pub fn native_lib(name: &str) -> Result<Option<PathBuf>, String> {
    let dir = paths::native_lib_dir()?;
    let direct = dir.join(name);
    if direct.exists() {
        return Ok(Some(direct));
    }
    let stem = name.trim_start_matches("lib").trim_end_matches(".so");
    let found = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .find(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.starts_with("lib") && n.contains(stem) && !n.contains("loader")
        })
        .map(|e| e.path());
    Ok(found)
}

pub fn proot_binary() -> Result<Option<PathBuf>, String> {
    native_lib("libproot.so")
}

pub fn loader_binary() -> Result<Option<PathBuf>, String> {
    let dir = paths::native_lib_dir()?;
    let p = dir.join("libproot-loader.so");
    Ok(if p.exists() { Some(p) } else { None })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Folder sesi yang dikirim UI dipakai apa adanya.
    ///
    /// Ini yang membuat tab File & terminal menunjuk folder yang sama dengan
    /// model. Kalau fungsi ini diam-diam mengembalikan workspace global, bug
    /// "file model tidak muncul di tab File" kembali tanpa suara.
    #[test]
    fn workspace_sesi_dipakai_apa_adanya() {
        let root = workspace_root("/data/user/0/com.arka.agent/files/sessions/abc").unwrap();
        assert_eq!(
            root,
            PathBuf::from("/data/user/0/com.arka.agent/files/sessions/abc")
        );

        // Spasi di ujung (mis. sisa salin-tempel) tidak boleh jadi folder lain.
        let berspasi = workspace_root("  /data/sesi  ").unwrap();
        assert_eq!(berspasi, PathBuf::from("/data/sesi"));
    }
}

//! Batas akses berkas per sesi + izin sekali pakai.
//!
//! Kenapa modul ini ada: `run_command` adalah shell bebas. Apa pun yang
//! berjalan di dalamnya bisa `cd /`, memakai path absolut, atau memanggil
//! `bash -c`, sehingga **tidak mungkin** membatasi shell dengan memeriksa
//! string perintahnya. Karena itu keamanan di sini bertumpu pada dua hal yang
//! benar-benar bisa ditegakkan:
//!
//! 1. **Tool berkas terstruktur** ([`crate::file`]) — path di-resolve oleh
//!    kita lewat [`resolve_target`], bukan oleh shell. `..`, symlink keluar
//!    root, dan drive prefix ditolak di sini, jadi "di dalam workspace" pada
//!    tool ini adalah jaminan, bukan imbauan.
//! 2. **Shell butuh izin eksplisit** — `run_command` tidak berjalan sebelum
//!    pengguna menyetujui, dan izinnya berhenti berlaku setelah dipakai
//!    (kecuali pengguna menaikkannya ke tingkat sesi).
//!
//! Izin disimpan per sesi, bukan global: dua sesi yang berjalan bersamaan
//! tidak boleh saling mewarisi persetujuan.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Operasi berkas yang bisa diizinkan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Op {
    Read,
    Write,
    List,
    Delete,
}

impl Op {
    pub fn as_str(self) -> &'static str {
        match self {
            Op::Read => "baca",
            Op::Write => "tulis",
            Op::List => "daftar",
            Op::Delete => "hapus",
        }
    }
}

/// Letak sebuah path terhadap root sesi.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Di dalam root sesi — tidak perlu izin.
    Inside,
    /// Di luar root sesi — butuh persetujuan sekali pakai.
    Outside,
}

/// Path yang sudah diterjemahkan, beserta letaknya terhadap root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub path: PathBuf,
    pub scope: Scope,
}

impl Target {
    /// Bentuk yang dipakai sebagai kunci izin. Disimpan sebagai teks supaya
    /// perbandingan tidak bergantung pada normalisasi path platform.
    pub fn key(&self) -> String {
        self.path.to_string_lossy().to_string()
    }
}

/// Kedalaman maksimum rantai symlink yang diikuti sebelum menyerah.
const MAX_SYMLINK_DEPTH: u32 = 40;

/// Canonicalize kalau ada; kalau belum ada, canonicalize induk terdekat lalu
/// sambungkan sisa komponennya.
///
/// Tanpa ini, berkas yang **belum dibuat** (`write_file` ke nama baru) tidak
/// bisa diperiksa: `canonicalize` gagal untuk path yang tidak ada, dan
/// menyerah di situ berarti penulisan ke luar root lolos tanpa pemeriksaan.
///
/// Symlink di-resolve **sendiri**, bukan hanya lewat `canonicalize`, karena
/// symlink yang **rusak** (targetnya belum ada) membuat `canonicalize` gagal.
/// Dulu kegagalan itu diterjemahkan jadi "pakai path apa adanya", sehingga
/// symlink rusak yang menunjuk keluar root terlihat "di dalam" — padahal
/// kernel tetap mengikuti symlink itu saat berkas ditulis.
pub fn canonical_lenient(path: &Path) -> PathBuf {
    canonical_lenient_depth(path, 0)
}

fn canonical_lenient_depth(path: &Path, depth: u32) -> PathBuf {
    if depth > MAX_SYMLINK_DEPTH {
        return path.to_path_buf();
    }
    if let Ok(c) = path.canonicalize() {
        return c;
    }

    // Belum ada (atau symlink rusak): bangun hasilnya komponen demi komponen.
    //
    // Tidak bisa memakai `file_name()` untuk memisahkan ujung path: fungsi itu
    // mengembalikan `None` kalau path berakhir dengan `..`, sehingga
    // `ws/sub/../../etc/passwd` dulu dikembalikan apa adanya — berisi `..`
    // mentah yang lolos pemeriksaan `starts_with` di pemanggil padahal kernel
    // membacanya sebagai `/etc/passwd`.
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            // Naik satu tingkat di atas hasil yang sudah kanonik, jadi `..`
            // tidak pernah tersisa di keluaran.
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::Normal(name) => {
                out.push(name);
                // Symlink di tengah path harus diikuti di sini juga: ia yang
                // menentukan ke mana komponen berikutnya sebenarnya menunjuk.
                if let Ok(meta) = std::fs::symlink_metadata(&out) {
                    if meta.file_type().is_symlink() {
                        if let Ok(target) = std::fs::read_link(&out) {
                            let abs = if target.is_absolute() {
                                target
                            } else {
                                out.parent().map(|d| d.join(&target)).unwrap_or(target)
                            };
                            out = canonical_lenient_depth(&abs, depth + 1);
                        }
                    }
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Terjemahkan [raw] menjadi [`Target`] relatif terhadap [root].
///
/// Path relatif selalu di dalam root. Path absolut (termasuk `C:\…`, `/…`,
/// dan `~`) diperiksa terhadap root setelah symlink di-resolve, sehingga
/// symlink di dalam workspace yang menunjuk keluar **tetap** terdeteksi
/// sebagai di luar.
pub fn resolve_target(root: &Path, raw: &str) -> Result<Target, String> {
    resolve_with_alias(root, None, raw)
}

/// Sama seperti [`resolve_target`], tetapi mengenali [alias] sebagai nama lain
/// dari [root].
///
/// Di Android tool berjalan di dalam proot, jadi workspace yang sama terlihat
/// sebagai `/root/storage` sementara di host letaknya `/data/user/0/…`.
/// Tanpa alias, model yang menulis path benar sesuai prompt akan dianggap
/// keluar workspace dan diminta izin terus — atau lebih buruk, tiap bacaan
/// tampak mencurigakan sehingga pengguna berhenti mempercayai kartu izin.
pub fn resolve_with_alias(root: &Path, alias: Option<&str>, raw: &str) -> Result<Target, String> {
    let raw = raw.trim();
    let root_canon = canonical_lenient(root);

    // Path yang memakai nama alias dipetakan ke root host lebih dulu.
    if let Some(alias) = alias {
        let alias = alias.trim_end_matches(['/', '\\']);
        if !alias.is_empty() {
            let is_alias = raw == alias
                || raw.starts_with(&format!("{alias}/"))
                || raw.starts_with(&format!("{alias}\\"));
            if is_alias {
                let rest = raw[alias.len()..].trim_start_matches(['/', '\\']);
                let candidate = if rest.is_empty() {
                    root_canon.clone()
                } else {
                    root_canon.join(rest)
                };
                let canon = canonical_lenient(&candidate);
                let scope = if canon.starts_with(&root_canon) {
                    Scope::Inside
                } else {
                    Scope::Outside
                };
                return Ok(Target { path: canon, scope });
            }
        }
    }

    if raw.is_empty() || raw == "." || raw == "./" {
        return Ok(Target {
            path: root_canon,
            scope: Scope::Inside,
        });
    }

    // `~` adalah jalur keluar yang paling mudah dipakai model, jadi
    // diterjemahkan ke home pengguna supaya pemeriksaannya benar (bukan
    // dibiarkan jatuh ke `root.join("~")` yang terlihat "di dalam" padahal
    // shell akan menafsirkannya lain).
    let expanded = if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .ok_or_else(|| "Folder home tidak diketahui".to_string())?;
        if raw.len() > 1 {
            home.join(&raw[2..])
        } else {
            home
        }
    } else {
        PathBuf::from(raw)
    };

    let candidate = if expanded.is_absolute() {
        expanded
    } else {
        root_canon.join(expanded)
    };
    let canon = canonical_lenient(&candidate);
    let scope = if canon.starts_with(&root_canon) {
        Scope::Inside
    } else {
        Scope::Outside
    };
    Ok(Target { path: canon, scope })
}

struct Grant {
    op: Op,
    /// Path absolut yang disetujui, sebagai teks.
    target: String,
    /// Sisa pemakaian. Selalu 1 untuk izin sekali pakai.
    uses: u32,
}

fn grants() -> &'static Mutex<HashMap<String, Vec<Grant>>> {
    static G: OnceLock<Mutex<HashMap<String, Vec<Grant>>>> = OnceLock::new();
    G.get_or_init(|| Mutex::new(HashMap::new()))
}

fn shells() -> &'static Mutex<HashSet<String>> {
    static S: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Beri izin **satu kali** untuk satu operasi pada satu path.
pub fn grant_once(session: &str, op: Op, target: &str) {
    if let Ok(mut g) = grants().lock() {
        g.entry(session.to_string()).or_default().push(Grant {
            op,
            target: target.to_string(),
            uses: 1,
        });
    }
}

/// Pakai izin yang cocok. `true` kalau izin ada dan habis terpakai sekarang.
///
/// Izin dihapus di saat yang sama dengan pemakaiannya, jadi permintaan
/// berikutnya untuk path yang sama harus minta lagi.
pub fn take(session: &str, op: Op, target: &str) -> bool {
    let Ok(mut g) = grants().lock() else {
        return false;
    };
    let Some(list) = g.get_mut(session) else {
        return false;
    };
    let Some(pos) = list
        .iter()
        .position(|x| x.op == op && x.target == target && x.uses > 0)
    else {
        return false;
    };
    list[pos].uses -= 1;
    let empty = list[pos].uses == 0;
    if empty {
        list.remove(pos);
    }
    true
}

/// Apakah izin untuk operasi+path ini sedang ada (tanpa memakainya).
///
/// Dipakai hanya untuk menampilkan status; eksekusi wajib lewat [`take`]
/// supaya izin benar-benar sekali pakai.
pub fn has(session: &str, op: Op, target: &str) -> bool {
    let Ok(g) = grants().lock() else {
        return false;
    };
    g.get(session)
        .map(|l| l.iter().any(|x| x.op == op && x.target == target && x.uses > 0))
        .unwrap_or(false)
}

/// Izinkan shell sesi ini sampai sesi ditutup.
pub fn grant_session_shell(session: &str) {
    if let Ok(mut s) = shells().lock() {
        s.insert(session.to_string());
    }
}

pub fn session_shell_allowed(session: &str) -> bool {
    shells()
        .lock()
        .map(|s| s.contains(session))
        .unwrap_or(false)
}

/// Cabut semua izin sebuah sesi (dipanggil saat sesi ditutup/dihapus).
pub fn revoke_session(session: &str) {
    if let Ok(mut g) = grants().lock() {
        g.remove(session);
    }
    if let Ok(mut s) = shells().lock() {
        s.remove(session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "arka-sandbox-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn relative_path_stays_inside() {
        let root = tmp("rel");
        let t = resolve_target(&root, "catatan/a.txt").unwrap();
        assert_eq!(t.scope, Scope::Inside);
        assert!(t.path.starts_with(root.canonicalize().unwrap()));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn parent_traversal_outside_is_detected() {
        let root = tmp("dotdot");
        // Path relatif dengan `..` keluar dari root harus ketahuan sebagai
        // di luar, bukan dipaksa masuk.
        let t = resolve_target(&root, "../rahasia.txt").unwrap();
        assert_eq!(t.scope, Scope::Outside);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn absolute_path_outside_is_detected() {
        let root = tmp("abs");
        let t = resolve_target(&root, "/etc/hosts").unwrap();
        assert_eq!(t.scope, Scope::Outside);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn new_file_inside_is_still_inside() {
        let root = tmp("newfile");
        // Berkas belum ada: canonicalize gagal, tapi letaknya tetap harus
        // dihitung benar supaya `write_file` tidak lolos tanpa pemeriksaan.
        let t = resolve_target(&root, "sub/baru.txt").unwrap();
        assert_eq!(t.scope, Scope::Inside);
        fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_is_detected() {
        let root = tmp("symlink-root");
        let outside = tmp("symlink-out");
        fs::write(outside.join("rahasia.txt"), "x").unwrap();
        let link = root.join("pintu");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        let t = resolve_target(&root, "pintu/rahasia.txt").unwrap();
        assert_eq!(
            t.scope,
            Scope::Outside,
            "symlink keluar workspace harus terdeteksi"
        );
        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&outside).ok();
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_for_new_file_is_detected() {
        // Berkas tujuannya belum ada, jadi `canonicalize()` gagal — dulu
        // kegagalan itu membuat symlink dianggap "di dalam".
        let root = tmp("symlink-baru");
        let outside = tmp("symlink-baru-out");
        std::os::unix::fs::symlink(&outside, root.join("pintu")).unwrap();

        let t = resolve_target(&root, "pintu/baru.txt").unwrap();
        assert_eq!(t.scope, Scope::Outside, "symlink keluar harus terdeteksi");
        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&outside).ok();
    }

    #[cfg(unix)]
    #[test]
    fn dangling_symlink_escape_is_detected() {
        // Symlink yang targetnya belum ada: `canonicalize()` gagal, dan
        // kernel tetap mengikutinya saat berkas ditulis.
        let root = tmp("symlink-rusak");
        let outside = tmp("symlink-rusak-out");
        std::os::unix::fs::symlink(outside.join("evil.txt"), root.join("rusak")).unwrap();

        let t = resolve_target(&root, "rusak").unwrap();
        assert_eq!(
            t.scope,
            Scope::Outside,
            "symlink rusak yang menunjuk keluar harus terdeteksi"
        );
        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&outside).ok();
    }

    #[test]
    fn grant_is_single_use() {
        let session = format!("uji-sekali-{}", std::process::id());
        revoke_session(&session);
        grant_once(&session, Op::Read, "/etc/hosts");

        assert!(has(&session, Op::Read, "/etc/hosts"));
        assert!(take(&session, Op::Read, "/etc/hosts"), "pemakaian pertama");
        assert!(
            !take(&session, Op::Read, "/etc/hosts"),
            "izin harus habis setelah sekali pakai"
        );
        assert!(!has(&session, Op::Read, "/etc/hosts"));
    }

    #[test]
    fn grant_is_bound_to_operation_and_path() {
        let session = format!("uji-cakupan-{}", std::process::id());
        revoke_session(&session);
        grant_once(&session, Op::Read, "/etc/hosts");

        assert!(!take(&session, Op::Write, "/etc/hosts"), "beda operasi");
        assert!(!take(&session, Op::Read, "/etc/passwd"), "beda path");
        assert!(take(&session, Op::Read, "/etc/hosts"), "yang benar tetap ada");
    }

    #[test]
    fn grants_do_not_leak_between_sessions() {
        let a = format!("uji-sesi-a-{}", std::process::id());
        let b = format!("uji-sesi-b-{}", std::process::id());
        revoke_session(&a);
        revoke_session(&b);
        grant_once(&a, Op::Read, "/etc/hosts");

        assert!(
            !take(&b, Op::Read, "/etc/hosts"),
            "izin sesi A tidak boleh berlaku di sesi B"
        );
        assert!(take(&a, Op::Read, "/etc/hosts"));
    }

    #[test]
    fn session_shell_is_per_session_and_revocable() {
        let a = format!("uji-shell-a-{}", std::process::id());
        let b = format!("uji-shell-b-{}", std::process::id());
        revoke_session(&a);
        revoke_session(&b);

        grant_session_shell(&a);
        assert!(session_shell_allowed(&a));
        assert!(!session_shell_allowed(&b));

        revoke_session(&a);
        assert!(
            !session_shell_allowed(&a),
            "izin shell harus mati bersama sesinya"
        );
    }
}

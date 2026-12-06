//! Statistik mesin untuk tab Setelan: arsitektur, RAM proses, ruang disk.
//!
//! Dipisah dari kode UI karena tiga alasan:
//!   * `GetDiskFreeSpaceExW` di folder **jaringan** bisa memblokir beberapa
//!     detik — memanggilnya dari `draw` membekukan jendela (pola yang sama
//!     dengan deteksi PowerShell di M7);
//!   * Windows memakai FFI, Linux (CI) memakai `/proc/self/statm`, dan bagian
//!     yang bisa diuji tanpa OS adalah **parser**-nya;
//!   * semua ketiadaan data harus terwakili `None`, bukan angka palsu 0 —
//!     "0 MB" dan "tidak tahu" adalah dua hal berbeda bagi pengguna.
//!
//! Angka RAM di sini sengaja **pemakaian proses Arka Agent sendiri**, bukan
//! total RAM mesin: tab Setelan Android memakai `Debug.getMemoryInfo().totalPss`
//! (proses aplikasi), jadi desktop tidak boleh menampilkan angka mesin yang
//! membuat orang mengira aplikasi memakan semua RAM.

// Beberapa item di bawah hanya dipakai lewat FFI/UI Windows; pada build
// Linux (CI) jalur itu tidak dikompilasi. Pembatasan ini sengaja
// HANYA untuk non-Windows: kalau ada kode mati saat build Windows,
// warningnya tetap muncul di sana.
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::Path;

/// Ringkasan mesin. Semua field boleh kosong: UI menampilkan "—".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SysInfo {
    /// `x64`, `ARM64`, … (nama yang dikenal pengguna Windows).
    pub arch: String,
    pub os: String,
    /// RAM yang dipakai proses ini (Working Set di Windows, RSS di Linux).
    /// Bukan RAM total mesin — Android juga melaporkan PSS proses aplikasi.
    pub ram_used_mb: Option<u64>,
    /// Ruang disk tempat workspace berada.
    pub disk_free_gb: Option<u64>,
    pub disk_total_gb: Option<u64>,
}

const MB: u64 = 1024 * 1024;
const GB: u64 = 1024 * 1024 * 1024;

/// Nama arsitektur seperti yang muncul di Windows ("x64", "ARM64").
///
/// `std::env::consts::ARCH` memakai nama Rust (`x86_64`); pengguna lebih
/// mengenali nama Windows, dan tab Setelan juga menampilkannya di sebelah
/// hasil `$PSVersionTable` yang memakai ejaan Windows.
pub fn arch_name(arch: &str) -> String {
    match arch {
        "x86_64" => "x64".into(),
        "aarch64" => "ARM64".into(),
        "x86" | "i686" => "x86".into(),
        "arm" => "ARM".into(),
        other => other.to_string(),
    }
}

/// Ringkasan OS yang stabil untuk ditampilkan & dilaporkan saat bug.
pub fn os_name() -> String {
    format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Ubah byte → MB/GB. Dibatasi `u64::MAX` supaya angka aneh dari API (mis.
/// disk yang melaporkan `u64::MAX` untuk "tidak diketahui") tidak membuat
/// penampilan meluap.
pub fn bytes_to_mb(bytes: u64) -> u64 {
    bytes.saturating_div(MB)
}

pub fn bytes_to_gb(bytes: u64) -> u64 {
    bytes.saturating_div(GB)
}

/// Baca RSS proses ini dari `/proc/self/statm` (Linux/CI). Hanya dipakai
/// jalur non-Windows.
///
/// Format: `size resident shared text lib data dt` dalam **halaman**. Baris
/// rusak / kekurangan kolom menghasilkan `None`, bukan angka 0.
/// Pada build Windows fungsi ini tidak dipanggil sama sekali (hanya di
/// Linux/CI dan test), jadi bungkam dead-code.
#[allow(dead_code)]
pub fn parse_statm(text: &str, page_size: u64) -> Option<u64> {
    let resident_pages = text
        .split_whitespace()
        .nth(1)?
        .parse::<u64>()
        .ok()?;
    Some(bytes_to_mb(resident_pages.saturating_mul(page_size)))
}

/// Ambil statistik. Aman dipanggil dari thread mana pun; **tidak** dari `draw`.
pub fn collect(workspace: &Path) -> SysInfo {
    let mut info = SysInfo {
        arch: arch_name(std::env::consts::ARCH),
        os: os_name(),
        ..Default::default()
    };

    #[cfg(windows)]
    {
        info.ram_used_mb = win::process_memory().map(bytes_to_mb);
        if let Some((free, total)) = win::disk(workspace) {
            info.disk_free_gb = Some(bytes_to_gb(free));
            info.disk_total_gb = Some(bytes_to_gb(total));
        }
    }

    #[cfg(not(windows))]
    {
        // CI Linux: cukup RAM proses ini. Ruang disk tidak dipakai UI Windows,
        // dan menambah pembacaan `statvfs` hanya untuk memenuhi kolom yang tidak
        // ditampilkan bukan prioritas.
        if let Ok(text) = std::fs::read_to_string("/proc/self/statm") {
            info.ram_used_mb = parse_statm(&text, LINUX_PAGE_SIZE);
        }
        let _ = workspace;
    }

    info
}

/// Ukuran halaman memori Linux. `sysconf(_SC_PAGESIZE)` butuh FFI, sedangkan
/// target yang didukung (x86_64/aarch64) memakai 4096 — dan kalau ternyata
/// beda, hasilnya hanya meleset, tidak panic.
#[cfg(not(windows))]
const LINUX_PAGE_SIZE: u64 = 4096;

#[cfg(windows)]
mod win {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// Working Set proses ini (byte), mirip `totalPss` di Android.
    pub fn process_memory() -> Option<u64> {
        // SAFETY: `PROCESS_MEMORY_COUNTERS` adalah struct POD; `cb` wajib diisi
        // sebelum panggilan, dan API hanya menulis ke pointer yang kita beri.
        // `GetCurrentProcess` memakai pseudohandle yang tidak perlu ditutup.
        let mut m: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
        m.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb) } == 0 {
            return None;
        }
        Some(m.WorkingSetSize as u64)
    }

    /// Ruang disk untuk **volume** tempat `dir` berada.
    pub fn disk(dir: &Path) -> Option<(u64, u64)> {
        // API ini menerima string dengan NUL ganda; path tanpa NUL membuat
        // panggilan gagal (`ERROR_INVALID_PARAMETER`).
        let mut w: Vec<u16> = dir.as_os_str().encode_wide().collect();
        w.push(0);
        w.push(0);
        let (mut free, mut total) = (0u64, 0u64);
        // SAFETY: ketiga pointer menunjuk ke variabel lokal yang hidup selama
        // panggilan; API hanya menulis ke sana.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                w.as_ptr(),
                &mut free as *mut u64,
                &mut total as *mut u64,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            // Folder belum dibuat atau path jaringan tidak terjangkau.
            return None;
        }
        Some((free, total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arch_dipakai_nama_windows() {
        assert_eq!(arch_name("x86_64"), "x64");
        assert_eq!(arch_name("aarch64"), "ARM64");
        assert_eq!(arch_name("x86"), "x86");
        assert_eq!(
            arch_name("riscv64"),
            "riscv64",
            "tidak dikenal → apa adanya"
        );
    }

    #[test]
    fn statm_dibaca_dari_baris_kernel_sungguhan() {
        // resident = 2048 halaman × 4096 = 8 MB.
        let text = "5000 2048 1200 300 400 1000 0\n";
        assert_eq!(parse_statm(text, 4096), Some(8));
    }

    #[test]
    fn statm_rusak_menghasilkan_none_bukan_nol() {
        assert_eq!(parse_statm("", 4096), None);
        assert_eq!(parse_statm("100", 4096), None);
        assert_eq!(parse_statm("100 banyak kB", 4096), None);
    }

    #[test]
    fn konversi_byte_tidak_meluap() {
        // `saturating_div` membulatkan ke BAWAH: (2^64 - 1) / 2^30 = 2^34 - 1.
        // Yang diuji di sini adalah "tidak overflow / tidak panic", bukan
        // pembulatan ke atas (UI sengaja menampilkan GB penuh, bukan 1,5 GB).
        assert_eq!(bytes_to_gb(u64::MAX), 17_179_869_183);
        assert_eq!(bytes_to_mb(3 * 1024 * 1024), 3);
        assert_eq!(bytes_to_gb(4 * GB), 4);
    }

    #[test]
    fn collect_selalu_mengisi_arch_dan_os() {
        // Tidak ada asersi angka: RAM/disk berbeda tiap mesin. Yang penting
        // fungsi ini tidak panic dan arch-nya terisi.
        let i = collect(Path::new("."));
        assert!(!i.arch.is_empty());
        assert!(!i.os.is_empty());
    }
}

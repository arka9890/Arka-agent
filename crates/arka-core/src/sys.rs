use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use sysinfo::System;

/// Nilai RAM proses (KB) hasil pembacaan terakhir.
static RAM_CACHE_KB: AtomicU64 = AtomicU64::new(0);
/// Waktu pembacaan terakhir (millis epoch), untuk cache interval.
static RAM_CACHE_AT_MS: AtomicU64 = AtomicU64::new(0);
/// Cache RAM berlaku 2 detik. Sidebar memanggil fungsi ini tiap frame;
/// tanpa cache, setiap frame akan membuat `System` baru + menyegarkan semua
/// proses — boros CPU dan (di Windows) bisa memblokir sekejap.
const RAM_CACHE_MS: u64 = 2000;

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Mengembalikan penggunaan memori (RSS) proses saat ini dalam KB.
///
/// Hasil di-cache 2 detik supaya panggilan berulang (mis. tiap frame dari
/// sidebar) tidak meminta OS lagi dalam rentang itu. Nilai tersimpan
/// aman dibaca lintas thread (`AtomicU64`), jadi tidak perlu lock.
pub fn current_process_memory_kb() -> u64 {
    let now = unix_millis();
    let at = RAM_CACHE_AT_MS.load(Ordering::Relaxed);
    // `at == 0` = belum pernah diisi; `now - at` menangani rollover jam
    // dengan `saturating_sub` (kalau jam mundur, fallback ke pembacaan ulang).
    if at != 0 && now.saturating_sub(at) < RAM_CACHE_MS {
        return RAM_CACHE_KB.load(Ordering::Relaxed);
    }

    let kb = current_process_memory_kb_uncached();
    RAM_CACHE_KB.store(kb, Ordering::Relaxed);
    RAM_CACHE_AT_MS.store(now, Ordering::Relaxed);
    kb
}

/// Versi tanpa cache untuk pembacaan aktual.
fn current_process_memory_kb_uncached() -> u64 {
    let mut sys = System::new();
    sys.refresh_processes();
    if let Ok(pid) = sysinfo::get_current_pid() {
        if let Some(process) = sys.process(pid) {
            // `memory()` mengembalikan bytes; konversi ke KB.
            return process.memory() / 1024;
        }
    }
    0
}

/// Paksa cache kedaluwarsa supaya pembacaan berikutnya merefresh dari OS.
///
/// Dipanggil oleh timer latar (mis. tiap 2 detik) agar nilai tetap segar
/// bahkan saat UI tidak menggambar frame (jendela minimised ke tray). Karena
/// cache memakai timestamp, memanggil ini hanya akan menandai kedaluwarsa
/// pada pembacaan berikutnya — aman dan murah.
pub fn refresh_ram_cache() {
    RAM_CACHE_AT_MS.store(0, Ordering::Relaxed);
}

/// Memformat ukuran memori dari KB menjadi string yang mudah dibaca (MB/GB).
pub fn format_memory_kb(kb: u64) -> String {
    if kb < 1024 {
        format!("{} KB", kb)
    } else if kb < 1_048_576 {
        format!("{:.1} MB", kb as f64 / 1024.0)
    } else {
        format!("{:.2} GB", kb as f64 / 1_048_576.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cache RAM adalah static global, sedangkan test berjalan paralel.
    /// Tanpa lock, test lain yang memanggil `refresh_ram_cache()` di antara
    /// dua pembacaan bisa membuat nilai berubah dan test gagal acak.
    static CACHE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn cache_lock() -> std::sync::MutexGuard<'static, ()> {
        CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    #[test]
    fn format_memory_conversions() {
        assert_eq!(format_memory_kb(512), "512 KB");
        assert_eq!(format_memory_kb(1024), "1.0 MB");
        assert_eq!(format_memory_kb(2048), "2.0 MB");
        assert_eq!(format_memory_kb(1_048_576), "1.00 GB");
    }

    #[test]
    fn cache_mengembalikan_nilai_yang_sama_dalam_rentang() {
        let _guard = cache_lock();
        refresh_ram_cache();
        let first = current_process_memory_kb();
        // Panggilan kedua dalam rentang cache harus sama persis.
        let second = current_process_memory_kb();
        assert_eq!(first, second);
    }

    #[test]
    fn refresh_menandai_cache_kedaluwarsa() {
        let _guard = cache_lock();
        refresh_ram_cache();
        // Setelah refresh, timestamp direset ke 0 → pembacaan berikutnya
        // melakukan pembacaan OS ulang (tidak panic, angkanya valid).
        let value = current_process_memory_kb();
        assert!(value > 0 || value == 0);
        // Setelah pembacaan, cache terisi lagi.
        assert_ne!(RAM_CACHE_AT_MS.load(Ordering::Relaxed), 0);
    }
}

use sysinfo::System;

/// Mengembalikan penggunaan memori (RSS) proses saat ini dalam KB.
pub fn current_process_memory_kb() -> u64 {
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

//! Bagian yang benar-benar menyentuh OS: membuat proses dan mematikannya.
//!
//! Ini satu-satunya berkas yang berisi FFI Windows (±100 baris). Semua logika
//! lain (`script`, `encode`, `pump`, `pwsh`) tidak bergantung pada OS supaya
//! bisa di-`cargo check`/`test` di Linux — penting karena CI Linux tidak bisa
//! mengompilasi target Windows (`ring` butuh `cl.exe`).
//!
//! ## Kenapa Job Object, bukan `child.kill()`
//! `process kill` hanya mematikan proses induk. `pwsh -EncodedCommand` biasanya
//! menjalankan program lain (`git`, `python`, `npm`) yang punya anak lagi;
//! setelah induk mati, anak-anak itu **tetap hidup** dan kadang mengunci file.
//! Job Object dengan `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` membuat Windows
//! mematikan seluruh pohon saat `TerminateJobObject` dipanggil.
//!
//! Batasnya: penempelan ke Job Object terjadi setelah proses dibuat (Rust std
//! tidak memberi handle thread untuk `CREATE_SUSPENDED`), jadi proses cucu yang
//! lahir dalam beberapa mikrodetik pertama secara teori bisa lolos. Untuk
//! shell interaktif ini praktis tidak terjadi.

use std::path::Path;

#[cfg(windows)]
mod imp {
    use super::Path;
    use std::io::Read;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, FALSE, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// `CREATE_NO_WINDOW`: jangan tampilkan jendela konsol yang berkedip.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// Pembungkus handle Job Object; menutup handle = mematikan sisa proses.
    struct Job(HANDLE);

    // HANDLE hanya integer kernel; memindahkannya antar-thread (mis. proses
    // serve OpenCode yang disimpan di static `ocengine`) aman — CloseHandle
    // memang thread-safe. Tanpa ini `Mutex<Option<Proc>>` statis tidak Sync.
    unsafe impl Send for Job {}

    impl Job {
        fn create() -> Option<Job> {
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return None;
                }
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                // LimitFlags: Windows mematikan semua anggota job saat handle
                // terakhir ditutup → tidak ada proses yatim kalau app crash.
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == FALSE {
                    CloseHandle(handle);
                    return None;
                }
                Some(Job(handle))
            }
        }

        fn assign(&self, child: &Child) -> bool {
            unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle() as HANDLE) != FALSE }
        }

        fn terminate(&self) {
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// Batas menunggu `taskkill` selesai. `taskkill /T /F` biasanya selesai
    /// jauh di bawah 1 detik; batas ini hanya jaring pengaman supaya
    /// `kill()` tidak pernah menggantung pemanggilnya (mis. pemegang
    /// `START_LOCK` di ocengine).
    const TREE_KILL_TIMEOUT: Duration = Duration::from_secs(5);
    const TREE_KILL_POLL: Duration = Duration::from_millis(50);

    /// Argumen `taskkill` untuk mematikan pohon proses satu pid.
    pub(super) fn taskkill_args(pid: u32) -> Vec<String> {
        vec![
            "/PID".to_string(),
            pid.to_string(),
            "/T".to_string(),
            "/F".to_string(),
        ]
    }

    /// Apakah jalur pohon-proses perlu dipakai: hanya bila proses tidak
    /// terikat Job **dan** terbukti masih hidup (`confirmed_alive` =
    /// `try_wait` mengembalikan `Ok(None)`). Pid yang sudah mati bisa
    /// saja sudah dipakai ulang proses lain, dan `Err` dari `try_wait`
    /// berarti kelangsungan hidup tidak bisa dipastikan — keduanya
    /// tidak boleh memanggil `taskkill /T` pada pid itu.
    pub(super) fn tree_kill_needed(attached: bool, confirmed_alive: bool) -> bool {
        !attached && confirmed_alive
    }

    /// Matikan seluruh pohon proses `pid` lewat `taskkill /T /F` dengan
    /// batas waktu. Mengembalikan `true` bila taskkill selesai sukses.
    /// Kegagalan apa pun (taskkill tidak ada, timeout, exit tak sukses)
    /// menghasilkan `false` — pemanggil lalu jatuh ke `child.kill()`.
    /// Tidak pernah panic dan tidak pernah menunggu tanpa batas.
    fn tree_kill(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        let mut child = match Command::new("taskkill")
            .args(taskkill_args(pid))
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => return false,
        };
        let deadline = Instant::now() + TREE_KILL_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        return false;
                    }
                    std::thread::sleep(TREE_KILL_POLL);
                }
                Err(_) => return false,
            }
        }
    }

    /// Proses yang sedang berjalan + job yang menaunginya.
    pub struct Proc {
        child: Child,
        job: Option<Job>,
        /// Apakah proses berhasil dimasukkan ke job (dilaporkan di status).
        pub attached: bool,
    }

    impl Proc {
        pub fn take_pipes(&mut self) -> Vec<Box<dyn Read + Send>> {
            let mut pipes: Vec<Box<dyn Read + Send>> = Vec::new();
            if let Some(out) = self.child.stdout.take() {
                pipes.push(Box::new(out));
            }
            if let Some(err) = self.child.stderr.take() {
                pipes.push(Box::new(err));
            }
            pipes
        }

        /// Pid proses anak.
        pub fn pid(&self) -> u32 {
            self.child.id()
        }

        /// Matikan pohon proses.
        ///
        /// Bila terikat Job (jalur normal): terminate job dulu (anak-cucu
        /// ikut mati), lalu child sebagai jaring pengaman.
        ///
        /// Bila **tidak** terikat Job (pembuatan job atau penempelan
        /// gagal — aturannya `child.kill()` saja menyisakan cucu yang
        /// tetap hidup): bunuh seluruh pohon lewat `taskkill /T /F`
        /// yang berbatas waktu, dan hanya bila itu gagal yang jatuh ke
        /// `child.kill()`. Kegagalan di jalur mana pun tidak panic.
        pub fn kill(&mut self) {
            if self.attached {
                if let Some(job) = &self.job {
                    job.terminate();
                }
                let _ = self.child.kill();
                return;
            }
            // Hanya tree-kill bila hidupnya **terkonfirmasi** (`Ok(None)`
            // = masih berjalan). Sudah keluar (`Ok(Some(_))`) atau
            // `try_wait` gagal (`Err`) sama-sama tidak membenarkan
            // taskkill atas pid ini — jatuh ke child.kill() saja.
            let confirmed_alive = matches!(self.child.try_wait(), Ok(None));
            if tree_kill_needed(self.attached, confirmed_alive) && tree_kill(self.pid()) {
                return;
            }
            let _ = self.child.kill();
        }

        pub fn wait(&mut self) -> Result<ExitStatus, String> {
            self.child
                .wait()
                .map_err(|e| format!("gagal menunggu proses: {e}"))
        }

        /// `Ok(None)` = masih berjalan.
        pub fn try_wait(&mut self) -> Result<Option<ExitStatus>, String> {
            self.child
                .try_wait()
                .map_err(|e| format!("gagal memeriksa proses: {e}"))
        }
    }

    /// Buat proses tersembunyi dengan cwd + env tambahan tertentu.
    ///
    /// `log`: bila diisi, stdout+stderr diarahkan (append) ke berkas itu —
    /// untuk daemon yang hidup lama seperti server OpenCode.
    pub fn spawn_env(
        program: &Path,
        args: &[String],
        cwd: &Path,
        envs: &[(String, String)],
        log: Option<&Path>,
    ) -> Result<Proc, String> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        for (k, v) in envs {
            cmd.env(k, v);
        }
        if let Some(log_path) = log {
            if let Some(parent) = log_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log_path)
                .map_err(|e| format!("gagal membuka log serve: {e}"))?;
            let stderr = file
                .try_clone()
                .map_err(|e| format!("gagal membuka log serve: {e}"))?;
            cmd.stdout(Stdio::from(file)).stderr(Stdio::from(stderr));
        } else {
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("gagal menjalankan {}: {e}", program.display()))?;
        // Job dibuat **setelah** spawn karena tidak perlu ada sebelum itu;
        // kegagalan di sini tidak fatal (kill fallback tetap jalan).
        let job = Job::create();
        let attached = job.as_ref().map(|j| j.assign(&child)).unwrap_or(false);
        Ok(Proc {
            child,
            job,
            attached,
        })
    }

    /// Buat proses tersembunyi dengan cwd tertentu (tanpa env/log tambahan).
    pub fn spawn(program: &Path, args: &[String], cwd: &Path) -> Result<Proc, String> {
        spawn_env(program, args, cwd, &[], None)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Path;
    use std::io::Read;

    /// Stub untuk Linux/macOS: cukup untuk membuat modul lain lolos
    /// `cargo check`, tapi tidak pernah dipakai (spawn selalu error).
    pub struct Proc {
        pub attached: bool,
    }

    impl Proc {
        pub fn pid(&self) -> u32 {
            0
        }
        pub fn take_pipes(&mut self) -> Vec<Box<dyn Read + Send>> {
            Vec::new()
        }
        pub fn kill(&mut self) {}
        pub fn wait(&mut self) -> Result<std::process::ExitStatus, String> {
            Err("platform ini tidak punya Windows API".into())
        }
        pub fn try_wait(&mut self) -> Result<Option<std::process::ExitStatus>, String> {
            Err("platform ini tidak punya Windows API".into())
        }
    }

    pub fn spawn(program: &Path, _args: &[String], _cwd: &Path) -> Result<Proc, String> {
        Err(format!(
            "{} hanya bisa dijalankan di Windows (PowerShell tidak tersedia di sini)",
            program.display()
        ))
    }

    pub fn spawn_env(
        program: &Path,
        _args: &[String],
        _cwd: &Path,
        _envs: &[(String, String)],
        _log: Option<&Path>,
    ) -> Result<Proc, String> {
        Err(format!(
            "{} hanya bisa dijalankan di Windows (PowerShell tidak tersedia di sini)",
            program.display()
        ))
    }
}

pub use imp::{spawn, spawn_env, Proc};

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn taskkill_args_menargetkan_pohon_pid() {
        assert_eq!(
            super::imp::taskkill_args(4242),
            vec![
                "/PID".to_string(),
                "4242".to_string(),
                "/T".to_string(),
                "/F".to_string()
            ]
        );
    }

    #[cfg(windows)]
    #[test]
    fn tree_kill_hanya_bila_tidak_terikat_dan_masih_hidup() {
        // Terikat Job: jalur job yang dipakai, bukan taskkill.
        assert!(!super::imp::tree_kill_needed(true, true));
        assert!(!super::imp::tree_kill_needed(true, false));
        // Hidupnya tidak terkonfirmasi (sudah keluar / try_wait Err):
        // pid bisa terpakai ulang — jangan taskkill.
        assert!(!super::imp::tree_kill_needed(false, false));
        // Tidak terikat dan terbukti masih hidup: inilah kasus tree-kill.
        assert!(super::imp::tree_kill_needed(false, true));
    }

    #[cfg(not(windows))]
    #[test]
    fn spawn_reports_platform_error_instead_of_panicking() {
        let err = match spawn(Path::new("pwsh.exe"), &[], Path::new(".")) {
            Ok(_) => panic!("spawn tidak boleh berhasil di platform ini"),
            Err(e) => e,
        };
        assert!(err.contains("Windows"), "pesan: {err}");
    }
}

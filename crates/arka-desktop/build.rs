//! Suntikkan hash commit ke binary untuk tab "Tentang" & laporan bug.
//!
//! CI boleh mengisi `ARKA_GIT_COMMIT` sendiri; kalau tidak ada, build.rs
//! membacanya dari repo git lokal. Tidak ada git (mis. source tarball) →
//! string kosong, dan `build_commit()` menampilkan "tidak diketahui".
//!
//! Saat dikompilasi DI Windows, build script juga menjalankan `winres` untuk
//! menyuntikkan ikon, metadata versi, dan manifest ke arka-agent.exe (M9).
//! Build script berjalan di host, jadi blok `#[cfg(windows)]` ini hanya aktif
//! ketika host-nya Windows (runner `windows-latest`). Cross-compile dari
//! Linux tidak mencoba memuat winres.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=ARKA_GIT_COMMIT");

    let dari_env = std::env::var("ARKA_GIT_COMMIT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let commit = dari_env
        .or_else(|| {
            std::process::Command::new("git")
                .args(["rev-parse", "--short", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();

    println!("cargo:rustc-env=ARKA_GIT_COMMIT={commit}");

    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();

        // Ikon aplikasi (multi-size ICO) — dipakai Explorer, taskbar, tray.
        res.set_icon("assets/icon.ico");

        // Metadata versi & nama produk (Properties dialog Windows).
        res.set("FileDescription", "Arka Agent");
        res.set("ProductName", "Arka Agent");
        res.set("LegalCopyright", "Copyright (c) Arka Agent Team");
        res.set("OriginalFilename", "arka-agent.exe");
        // 0.1.0 → versi file 4 komponen.
        res.set("FileVersion", env!("CARGO_PKG_VERSION"));
        res.set("ProductVersion", env!("CARGO_PKG_VERSION"));
        res.set_version_info(winres::VersionInfo::PRODUCTVERSION, 0x0001_0000_0000_0000);
        res.set_version_info(winres::VersionInfo::FILEVERSION, 0x0001_0000_0000_0000);

        // Manifest: deklarasi DPI-awareness agar UI egui tajam di layar
        // high-DPI, dan requestedExecutionLevel asInvoker (tidak butuh admin).
        res.set_manifest(
            r#"
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10/11 -->
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}" />
    </application>
  </compatibility>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false" />
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>
"#,
        );

        res.compile().expect("winres gagal menyuntikkan resource ke arka-agent.exe");
    }
}

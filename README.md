# Arka Agent

**Status Build:** ✅ [![CI Build](https://github.com/[OWNER]/Arka-agent/actions/workflows/build.yml/badge.svg?branch=main)](https://github.com/[OWNER]/Arka-agent/actions)
**Latest Commit:** [`7b8cdf7`](https://github.com/[OWNER]/Arka-agent/commit/7b8cdf7) (Fix: Output truncation, GitHub rate limit, cleanup)
**Last Updated:** 23 November 2026

---

## ⬇️ Download
Build terbaru tersedia di **[GitHub Releases](https://github.com/arka9890/Arka-agent/releases)**:

| Platform | File |
|---|---|
| Android (arm64-v8a, 7.0+) | `arka-agent-android-arm64.apk` |
| Windows (10/11, x64) | `arka-agent-windows-x64.exe` |

APK adalah build debug bertanda tangan keystore CI. Exe adalah build release; selama belum ada sertifikat code-signing, Windows SmartScreen bisa menampilkan peringatan "Unknown publisher" (More info → Run anyway).

Rilis baru dibuat otomatis dengan push tag: `git tag v0.1.1 && git push origin v0.1.1`.

### Code signing exe (opsional)
Tanpa sertifikat, exe tetap berjalan tetapi tidak dipercaya SmartScreen. Untuk menandatanganinya, tambahkan dua secret di GitHub (Settings → Secrets and variables → Actions):
- `WINDOWS_SIGN_PFX` — isi file `.pfx` dalam base64 (`base64 -w0 cert.pfx`)
- `WINDOWS_SIGN_PASSWORD` — password `.pfx`

CI akan menandatangani exe dengan Authenticode + timestamp sebelum diunggah. Sertifikat code-signing harus diperoleh sendiri (mis. dari CA komersial atau sertifikat internal organisasi); sertifikat self-signed hanya menghilangkan peringatan di mesin yang mempercayainya.

---

## 📌 Tentang
Arka Agent adalah asisten AI di perangkat Android yang menjalankan **workspace Ubuntu 24.04** asli via **proot**.
Fitur utama:
- Eksekusi perintah Bash langsung di workspace Ubuntu
- Manajemen skill (Claude Code format) dengan approval UI
- Dukungan multi-provider AI (OpenAI, Anthropic)

---

## 🛠 Fitur Terbaru
| Fitur | Status | Commit |
|---|---|---|
| Skill Management (proot) | ✅ Aktif | `5129db5` |
| Approval UI (User Confirmation) | ✅ Aktif | `5129db5` |
| Fix: Hapus file `.backup` dari git | ✅ Done | `9e8b577` |
| Fix: Deteksi rate limit GitHub | ✅ Done | `6fc4e15` |
| Fix: Output truncation marker | ✅ Done | `7b8cdf7` |

---
## 📦 Build
- **CI Status:** ✅ Sukses (GitHub Actions - `assembleDebug`)
- **Cara Build Lokal:**
  ```bash
  cd /root/storage/Arka-agent
  ./crates/arka-core/build-android.sh arm64
  cd android && ./gradlew assembleDebug
  ```
- **Artifact:** `android/app/build/outputs/apk/debug/app-debug.apk`

---

## 📂 Struktur Proyek
```
Arka-agent/
├── android/          # Android App (Kotlin + Jetpack Compose)
├── crates/           # Cargo workspace (Rust)
│   └── arka-core/    # Logika inti + JNI untuk Android
├── Cargo.toml        # Root workspace
├── docs/             # Dokumentasi (PRD, TODO, AUDIT)
├── windows/          # Rencana & dokumen build Windows
├── .github/workflows/ # GitHub Actions (CI)
└── README.md
```

---

## 🤝 Kontribusi
1. Fork repo
2. Buat branch (`git checkout -b fitur-baru`)
3. Commit (`git commit -m "feat: deskripsi"`)
4. Push & buka PR

---

## 📜 Lisensi
MIT

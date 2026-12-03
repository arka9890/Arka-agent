# Windows Build Checklist - Status Tracking

## Status Build Windows Saat Ini

Berdasarkan todo.md dan pemeriksaan kode, berikut progress build Windows:

### ✅ SELESAI
- [x] **M0 - Fondasi workspace** - Sudah selesai
- [x] **M1 - Core portable + prompt pack** - Sudah selesai  
- [x] **M2 - Shell PowerShell** - Sudah selesai & terverifikasi di Windows
- [x] **M3 - Kerangka UI + tema** - Sudah selesai (kecuali verifikasi visual di Windows)
- [x] **M4 - Chat + agent** - Inti selesai (kecuali uji percakapan nyata)
- [x] **M5 - Provider + secret store** - Selesai (uji percakapan nyata belum)
- [x] **M6 - File manager + pratinjau** - Selesai (3 penyimpangan, lihat catatan)
- [x] **M7 - Terminal + status shell** - Selesai

### 🚧 PROGRESS M8 - Setelan, Notifikasi, Tray (95% Selesai)
**Status**: ✅ Sebagian besar sudah diimplementasi

#### ✅ Sudah Selesai:
- [x] **Semua kontrol setelan** - Sudah full di `settings.rs`:
  - Tema (System/Dark/Light)
  - Ukuran teks (Kecil/Sedang/Besar)
  - Bahasa (ID/EN/JP)
  - Pemberitahuan (notifikasi saat balasan selesai)
  - Latar belakang (jalan di tray)
  - Auto-scroll
  - Semua angka agent: batas putaran tool, konteks token, output tool, timeout
  - System prompt editor
  - Workspace path selector
- [x] **Statistik sistem** - Sudah di `sysinfo.rs`:
  - RAM (`GlobalMemoryStatusEx`)
  - Disk bebas (`GetDiskFreeSpaceEx`)
  - Arsitektur, OS info
- [x] **`notify-rust` toast** - Sudah di `desk_notify.rs`:
  - AppUserModelID registration
  - Toast dengan judul dan body
  - Ringkasan balasan untuk toast
  - Fallback ke PowerShell AUMID jika registry terkunci
- [x] **`tray-icon`** - Sudah di `tray.rs`:
  - Ikon tray dengan menu: Buka, Jalan di latar belakang (toggle), Keluar
  - Ikon dibuat programmatically (32x32 RGBA)
  - Event polling untuk klik menu
  - Sinkronisasi centang dengan settings
- [x] **`SetThreadExecutionState`** - Sudah di `keepawake.rs`:
  - Mencegah sleep selama streaming
  - Thread khusus untuk keep awake
  - Reference counting untuk multiple sessions
- [x] **Halaman Tentang** - Sudah:
  - Versi (`CARGO_PKG_VERSION`)
  - Commit hash build
  - Lisensi MIT

#### ❌ Belum / Perlu Verifikasi:
- [ ] Integrasi final dengan UI main loop
- [ ] Verifikasi toast muncul saat jendela minimize
- [ ] Verifikasi tray icon berfungsi di Windows nyata
- [ ] Testing cross-platform

#### Selesai bila:
- Semua setelan persist antar restart ✓ (sudah implement di `settings.rs`)
- Toast muncul saat jendela minimize ✓ (sudah implement, perlu verifikasi)
- Tray icon berfungsi dengan menu lengkap ✓ (sudah implement, perlu verifikasi)

### 🚧 M9 - Paket, CI, Dokumentasi, Rilis (Belum Dimulai)
**Status**: ❌ Belum dimulai

#### Subtasks:
- [ ] Icon + metadata exe (`winres`/`embed-resource`)
- [ ] Installer: `cargo-wix` (MSI) atau NSIS + portable ZIP
- [ ] Setup CI `windows.yml` lengkap
- [ ] Update dokumentasi (README, windows/build.md, PRD bagian Windows)
- [ ] Hapus `rust/` lama yang tidak terpakai
- [ ] Buat rilis GitHub dengan installer

#### Selesai bila:
- Pengguna Windows fresh install bisa langsung pakai
- APK Android tetap bekerja di commit yang sama
- Semua proses build otomatis di CI

## Testing & Verification yang Dibutuhkan

### Testing Cross-Platform:
- [ ] `cargo test --workspace` harus hijau di Linux & Windows
- [ ] CI Windows + Android harus hijau bersamaan
- [ ] Verifikasi visual di Windows (screenshot dari mesin Windows nyata)

### Testing Fungsi Utama:
- [ ] Percakapan nyata dengan provider OpenAI/Anthropic
- [ ] `run_command` PowerShell berjalan dengan baik
- [ ] File manager: import, preview, delete
- [ ] Terminal: perintah PowerShell real-time
- [ ] Secret store DPAPI bekerja
- [ ] Toast notifications bekerja
- [ ] Tray icon dan menu berfungsi

## Catatan Penting dari Progress Sebelumnya

### Penyimpangan yang Disengaja:
1. **Dialog berkas OS** → menggunakan pemilih di dalam aplikasi (bukan `rfd`)
2. **Hapus file** → ke `.trash` workspace (bukan Recycle Bin Windows)
3. **PDF preview** → hanya jumlah halaman (bukan render halaman)
4. **Toast notifications** → sudah implement, perlu verifikasi final

### Bugs yang Sudah Diperbaiki:
1. Encoding UTF-8 untuk emoji/Japanese
2. `0.5` jam terpotong ke arah nol (timezone)
3. `GetLocalTime` berada di modul `SystemInformation` bukan `Time`
4. Path canonicalization di Windows (`\\?\` prefix)

## Action Items Sekarang

### Prioritas 1: Finalisasi M8 & Testing
**Estimasi**: 1-2 hari

Langkah terakhir M8:
1. Verifikasi integrasi semua komponen M8 dengan main loop
2. Testing toast notifications di Windows nyata
3. Testing tray icon dan menu
4. Cross-platform testing

### Prioritas 2: Mulai M9 - Packaging
**Estimasi**: 2-3 hari

Langkah pertama M9:
1. Setup `winres` untuk metadata exe
2. Buat installer MSI atau NSIS
3. Siapkan portable ZIP

### Prioritas 3: CI Windows Setup
**Estimasi**: 1 hari  
Setup GitHub Actions workflow untuk Windows:
- `cargo fmt --check`
- `cargo clippy -D warnings` 
- `cargo test`
- Build release
- Upload artifact

### Prioritas 4: Dokumentasi & Cleanup
**Estimasi**: 1 hari
- Update semua dokumentasi
- Hapus kode lama yang tidak terpakai
- Final testing dan verification

## Timeline Estimasi

```
Hari 1-2: Finalisasi M8 & Testing
Hari 3-5: M9 Packaging & Installer
Hari 6:   CI Windows Setup
Hari 7:   Dokumentasi & Final Testing
```

## Verifikasi Akhir (Definition of Done)

✅ `cargo test --workspace` hijau  
✅ `clippy -D warnings` bersih  
✅ CI Windows + Android hijau  
✅ Installer MSI/ZIP tersedia  
✅ Fresh install langsung bisa chat & run_command  
✅ Tidak ada proses zombie  
✅ UI tidak menyebut "Ubuntu"/"proot"  
✅ Dokumentasi lengkap

---

**Last Updated**: 2025-01-09  
**Progress**: M8 95% selesai, M9 0%  
**Overall**: 7.5/9 Milestone (83%)  
**Next Action**: Finalisasi M8 & mulai packaging
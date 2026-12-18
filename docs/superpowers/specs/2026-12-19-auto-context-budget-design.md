# Desain: Anggaran konteks otomatis mengikuti model

Tanggal: 2026-12-19
Status: Disetujui pengguna (pilihan 1)

## Maksud

Hapus batas konteks buatan aplikasi. Anggaran token yang dikirim per request
selalu mengikuti jendela konteks model AI yang sedang digunakan, di Android
dan di Windows/desktop.

## Kondisi sekarang

- Satu core Rust (`crates/arka-core`) dipakai Android dan desktop Windows,
  jadi perubahan anggaran cukup di core.
- `effective_context_budget` sudah mendeteksi jendela model dari endpoint
  `/models`, sufiks pada nama model, dan tabel keluarga model, lalu memakai
  60%-nya — tetapi hasilnya dijepit ke maksimal 128.000 token.
- Kalau pengguna pernah mengubah "Batas konteks" dari default 24.000,
  mode otomatis mati dan angka manual yang dipakai.
- Kalau model tidak terdeteksi, anggaran jatuh ke 24.000.
- Android punya toggle "Sesuaikan konteks otomatis" + dialog angka
  4.000–128.000. Windows desktop hanya punya kolom angka manual
  (default 24.000, rentang 4.000–128.000), tanpa toggle otomatis.

## Keputusan

1. **Hapus setelan manual.** Kunci `context_budget` dan `context_auto`
   tidak lagi menentukan anggaran. UI Android: toggle "Sesuaikan konteks
   otomatis", baris "Batas konteks", dan dialog angkanya dihapus. UI
   Windows: kolom angka "Batas konteks (token)" dihapus.
2. **Anggaran selalu otomatis.** `context_budget` efektif =
   60% jendela konteks model yang terdeteksi, tanpa cap 128.000.
   Batas bawah tetap 4.000 supaya model kecil tidak menerima anggaran
   mustahil. Nilai deteksi dari API tetap divalidasi 1.000–10.000.000.
3. **Fallback.** Model yang jendelanya tidak terdeteksi memakai
   128.000 token (bukan 24.000 lagi) — aman untuk model kecil yang
   tidak dikenal, jauh lebih longgar untuk model besar.
4. **Pengaman yang dipertahankan.** Toggle "Ringkas otomatis" tetap
   mengendalikan pemadatan riwayat (`memory::prepare`), dan retry saat
   provider menolak karena konteks penuh tetap memotong anggaran
   menjadi separuhnya (lantai 4.000, maks 5 kali).

## Cakupan file

- `crates/arka-core/src/settings.rs` — konstanta default/max/fallback,
  kunci default, `context_budget()`/`context_auto()` (dilepas atau
  dibiarkan tak terpakai dengan aman untuk data lama).
- `crates/arka-core/src/agent.rs` — `effective_context_budget` selalu
  dari deteksi; tidak lagi membaca setelan manual.
- `crates/arka-core/src/ai.rs` — komentar batas 128k disesuaikan;
  tabel keluarga dan deteksi tidak berubah.
- `android/.../ui/screens/SettingsScreen.kt` — hapus toggle auto,
  baris batas konteks, dialog anggaran, dan state draft terkait.
- `crates/arka-desktop/src/gui/prefs.rs` — `NumSpec::CONTEXT` dan
  kolom `context_budget` dihapus dari `Prefs` (load/save/reset/test).
- `crates/arka-desktop/src/gui/screens/settings.rs` — kolom angka
  "Batas konteks (token)" dihapus.

Kunci `context_budget`/`context_auto` yang sudah tersimpan di database
pengguna lama dibiarkan (diabaikan). Tidak ada migrasi yang menghapusnya.

## Pengujian

- Unit test core: jendela 1.000.000 menghasilkan anggaran 600.000
  (bukan 128.000); jendela tak terdeteksi menghasilkan fallback 128.000;
  setelan manual lama tidak memengaruhi hasil.
- Unit test desktop: `Prefs` tanpa kolom konteks tetap lolos
  load/save/reset default.
- `cargo test` untuk `arka-core` dan `arka-desktop` hijau.
- Build Android (`:app:assembleDebug`) bila toolchain tersedia.

# Desain: Redesign tampilan Arka Agent (Android + Windows)

Tanggal: 2026-12-19
Status: Disetujui pengguna (pendekatan 2)

## Maksud

Tampilan lebih user-friendly dan mudah dimengerti di Android dan Windows:
palet biru pastel untuk mode terang, biru malam pastel untuk mode gelap,
ikon untuk detail di menu/setelan/aksi, tanpa mengubah struktur navigasi
atau fungsi apa pun.

## Kondisi sekarang

- Tema claymorphism ungu, satu palet `ClayColors` (13 field, menjadi 14 dengan `onUserBubble` di redesign ini) di
  `android/.../ui/theme/Theme.kt`, diport 1:1 ke
  `crates/arka-desktop/src/gui/theme.rs` dan dijaga test
  `palet_sama_dengan_kotlin` — palet di dua sisi wajib identik.
- Android: Material Icons Extended sudah jadi dependensi; baris angka di
  Setelan sudah berikon, baris toggle dan judul kartu belum.
- Windows (egui): helper `toggle`/`num`/`label_icon` sudah menerima
  parameter ikon string, tetapi pemanggil mengirim `""`. Font bundel
  DejaVu Sans menyediakan glyph ⚙ ✎ ◐ ✓ ⚠ → ●.

Catatan proses: pencarian database skill ui-ux-pro-max tidak tersedia di
instalasi lokal (script `search.py` tidak ada); panduan memakai aturan
bawaan skill (kontras teks ≥4,5:1, target sentuh ≥44dp, token semantik,
ikon vektor bukan emoji) + palet yang diminta pengguna.

## Palet baru

Terang — biru pastel:

| Field | Nilai |
|---|---|
| background | `#EAF3FC` |
| surface | `#F8FCFF` |
| surfaceRaised | `#FFFFFF` |
| accent | `#2273B8` |
| accentSoft | `#D9ECFA` |
| onSurface | `#173750` |
| muted | `#55748F` |
| shadowDark | `#BDD6EE` |
| shadowLight | `#FFFFFF` |
| success | `#16A34A` (tetap) |
| danger | `#DC2626` (tetap) |
| userBubble | `#2273B8` |
| onUserBubble | `#FFFFFF` |
| aiBubble | `#FFFFFF` |

Gelap — biru malam pastel (pilihan implementer, disetujui dalam pendekatan):

| Field | Nilai |
|---|---|
| background | `#0B1826` |
| surface | `#122A3F` |
| surfaceRaised | `#1B3A56` |
| accent | `#79B4E8` |
| accentSoft | `#1E4066` |
| onSurface | `#E8F3FC` |
| muted | `#93AFCC` |
| shadowDark | `#050B12` |
| shadowLight | `#24435F` |
| success | `#4ADE80` (tetap) |
| danger | `#F87171` (tetap) |
| userBubble | `#79B4E8` |
| onUserBubble | `#0B1826` |
| aiBubble | `#1B3A56` |

### onPrimary / teks di atas aksen

Aksen gelap pastel (`#79B4E8`) membuat teks putih tidak kontras. Karena itu
teks di atas aksen memakai navy gelap `#0B1826` pada palet gelap, dan tetap
putih pada palet terang (`#2273B8`). Berlaku di:
- Android: `onPrimary` pada `darkColorScheme` memakai `clay.background`,
  `lightColorScheme` tetap `Color.White`. Bubble user memakai aksen;
  teks bubble mengikuti onPrimary yang sama (cek pemakaian userBubble —
  bila teksnya di-hardcode putih, sesuaikan ke warna yang kontras).
- Windows: `widgets.active.fg_stroke` memakai `c.background` pada tema
  gelap dan `Color32::WHITE` pada tema terang.

## Cakupan implementasi

1. **Palet** — `Theme.kt` (`DarkClay`/`LightClay`) dan `theme.rs`
   (`DARK`/`LIGHT`) diubah ke nilai di atas, field per field identik.
   Test `palet_sama_dengan_kotlin` adalah penegaknya.
2. **Android — ikon detail:**
   - `ToggleRow` menerima ikon opsional; 4 toggle di Setelan diberi ikon:
     gulir otomatis `SwapVert`, notifikasi `Notifications`,
     ringkas otomatis `Compress`, jalan latar `BatteryChargingFull`.
   - `SettingCard` menerima ikon opsional untuk judul kartunya
     (Tampilan `Palette`, Agent `SmartToy`, Workspace `Folder`,
     Tentang `Info` — sesuaikan dengan kartu yang benar-benar ada).
   - Ikon dekoratif penting: `contentDescription = null` seperti pola lama.
3. **Windows — ikon detail:** isi parameter ikon yang saat ini `""` pada
   `toggle(...)`/`num(...)`/`label_icon(...)` di `screens/settings.rs`
   dengan glyph DejaVu yang aman (⚙ ✎ ◐ ✓ ⚠ → ●), dipilih semantik:
   misalnya seksi Agent ⚙, Tampilan ◐, system prompt ✎, workflow validasi ✓.
   Hanya pemanggil yang argumen ikonnya memang kosong; tidak mengubah
   signature helper.
4. **Tidak berubah:** struktur navigasi, fungsi, tipografi skala font,
   radius widget, logika apa pun di luar daftar di atas.

## Verifikasi

- `cargo test` desktop+core hijau (termasuk `palet_sama_dengan_kotlin`).
- `:app:assembleDebug` sukses.
- Grep: tidak ada hex palet lama (`6C5CE7`, `8B7CF6`, `E4E0FF`, `2A2547`)
  yang tersisa di dua file tema.

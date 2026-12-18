# Anggaran Konteks Otomatis Mengikuti Model — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Hapus batas konteks manual (default 24.000, cap 128.000) di Android dan Windows; anggaran token selalu 60% dari jendela konteks model yang terdeteksi, fallback 128.000 bila tidak terdeteksi.

**Architecture:** Satu perubahan di core Rust bersama (`arka-core`) menentukan perilaku kedua platform karena Android dan desktop Windows sama-sama menjalankan agent loop yang sama. UI di kedua platform hanya kehilangan kontrol setelan manualnya; tidak ada jalur anggaran kedua di Kotlin.

**Tech Stack:** Rust (`arka-core`, `arka-desktop`/egui), Kotlin/Jetpack Compose (Android), SQLite tabel `settings`.

**Spec:** `docs/superpowers/specs/2026-12-19-auto-context-budget-design.md`

## Global Constraints

- Anggaran efektif = `(jendela * 6 / 10)` dengan lantai `CONTEXT_BUDGET_MIN` (4.000), tanpa cap atas.
- Jendela tak terdeteksi → fallback 128.000 token.
- Kunci lama `context_budget`/`context_auto` di DB pengguna dibiarkan ada dan diabaikan; tidak ada migrasi penghapusan.
- Toggle "Ringkas otomatis" (`auto_summary`) dan retry pemotongan konteks (paruh anggaran, lantai 4.000, maks 5×) **tidak berubah**.
- Deteksi jendela di `ai.rs` (endpoint `/models`, sufiks `k`/`m` pada nama, tabel keluarga) **tidak berubah**, termasuk validasi 1.000–10.000.000 pada `value_to_window`.

## Review Focus

- Model berkonteks 1 juta (Gemini): anggaran harus 600.000, bukan mentok 128.000 — ditest di Task 1.
- Model tak dikenal tanpa data `/models`: anggaran fallback 128.000, bukan 24.000 — ditest di Task 1.
- Pengguna lama yang nilai `context_budget`-nya pernah diubah manual dari 24.000: nilai itu tidak lagi mematikan otomatis — ditest di Task 1 (setelan manual diabaikan).
- Model kecil (8k): anggaran tetap di atas lantai 4.000 dan pemadatan tetap jalan lewat `auto_summary` — perilaku lama, ditutup `memory::prepare`; test lantai ada di Task 1.
- DB lama berisi kunci `context_budget`/`context_auto`: aplikasi tetap start normal, kunci diabaikan — semua test Task 1 berjalan tanpa DB (`get` → `None`), dan tidak ada kode yang menghapus baris.

---

### Task 1: Core — anggaran selalu otomatis, tanpa cap

**Files:**
- Modify: `crates/arka-core/src/settings.rs:25-30,97-100,159-174,288-316`
- Modify: `crates/arka-core/src/agent.rs:1692-1703` (+ test modul yang sama bila ada)
- Modify: `crates/arka-core/src/ai.rs:1063-1067` (komentar tabel keluarga menyebut cap 128k)

**Interfaces:**
- Consumes: `ai::context_window(p: &Provider, model: &str) -> Option<usize>` (tidak berubah); `Provider` di `provider.rs:12-37` (field lengkap, tidak ada `Default` — test wajib mengisi semua field, `api_key: String::new()` supaya deteksi lokal tanpa jaringan).
- Produces: `settings::CONTEXT_BUDGET_MIN: usize = 4_000` (tetap), `settings::CONTEXT_BUDGET_FALLBACK: usize = 128_000` (baru); `DEFAULT_CONTEXT_BUDGET` dan `CONTEXT_BUDGET_MAX` **dihapus** (Task 3 bergantung pada penghapusan ini di `prefs.rs`); `effective_context_budget(p: &AiProvider, model: &str) -> usize` di `agent.rs` tidak lagi membaca `settings::context_budget()`/`context_auto()`.

- [ ] **Step 1: Tulis test yang gagal untuk perilaku baru**

Di modul test `agent.rs` (atau test baru di file yang sama), dengan helper yang membuat `AiProvider` ber-`api_key` kosong dan `base_url` unik per test (cache `CTX_CACHE` per proses):

```rust
#[test]
fn budget_follows_detected_window_without_cap() {
    let p = test_provider("https://test.invalid/gemini");
    // Keluarga gemini-2 → jendela 1.000.000; 60% = 600.000, bukan 128.000.
    assert_eq!(effective_context_budget(&p, "gemini-2.0-flash"), 600_000);
}

#[test]
fn budget_unknown_model_falls_back_to_128k() {
    let p = test_provider("https://test.invalid/unknown");
    assert_eq!(
        effective_context_budget(&p, "model-asing-tanpa-ket"),
        settings::CONTEXT_BUDGET_FALLBACK
    );
    assert_eq!(settings::CONTEXT_BUDGET_FALLBACK, 128_000);
}
```

- [ ] **Step 2: Jalankan test, pastikan gagal**

Run: `cargo test -p arka-core budget_follows budget_unknown`
Expected: FAIL — `CONTEXT_BUDGET_FALLBACK` belum ada / anggaran gemini masih 128.000 karena clamp.

- [ ] **Step 3: Ubah `settings.rs`**

- Hapus `DEFAULT_CONTEXT_BUDGET` dan `CONTEXT_BUDGET_MAX`; tambah `pub const CONTEXT_BUDGET_FALLBACK: usize = 128_000;` dengan komentar baru (fallback model tak terdeteksi; bukan cap).
- Hapus entri default `("context_budget", "24000")` dan `("context_auto", "true")` dari `defaults()`.
- Hapus fungsi `context_budget()` dan `context_auto()` beserta doc comment-nya.
- Perbarui test `defaults_contain_agent_keys` dan `context_settings_fall_back_to_defaults`: kunci konteks tidak ada di defaults; `auto_summary()` tetap fallback `true`.

- [ ] **Step 4: Ubah `effective_context_budget` di `agent.rs`**

```rust
fn effective_context_budget(p: &AiProvider, model: &str) -> usize {
    match ai::context_window(p, model) {
        Some(window) => (window * 6 / 10).max(settings::CONTEXT_BUDGET_MIN),
        None => settings::CONTEXT_BUDGET_FALLBACK,
    }
}
```

Doc comment fungsi diperbarui: anggaran selalu mengikuti jendela model; setelan manual lama diabaikan. `CONTEXT_BUDGET_MIN` tetap dipakai retry pemotongan di loop chat — jangan sentuh jalur itu.

- [ ] **Step 5: Sesuaikan komentar di `ai.rs`**

Baris ±1065: ganti "(≈60% dari sini, maksimum 128k)" menjadi "(60% dari sini, tanpa cap atas; retry konteks menanganinya bila tebakan meleset)".

- [ ] **Step 6: Jalankan test core, pastikan hijau**

Run: `cargo test -p arka-core`
Expected: PASS semua (termasuk dua test baru).

- [ ] **Step 7: Commit**

```bash
git add crates/arka-core/src/settings.rs crates/arka-core/src/agent.rs crates/arka-core/src/ai.rs
git commit -m "feat(core): anggaran konteks selalu mengikuti jendela model, tanpa cap 128k (fallback 128k)"
```

---

### Task 2: Android — hapus kontrol batas konteks manual

**Files:**
- Modify: `android/app/src/main/java/com/arka/agent/ui/screens/SettingsScreen.kt` (toggle ±260-277, baris anggaran ±279-305, dialog ±869-910, state ±106)

**Interfaces:**
- Consumes: kunci setelan `context_auto`/`context_budget` tidak lagi dibaca UI; `vm.updateSetting` untuk kunci lain tidak berubah.
- Produces: tidak ada API baru. `showBudgetDialog` dan `budgetDraft` hilang; tidak ada pemakai lain di file itu.

- [ ] **Step 1: Hapus dialog anggaran dan state-nya**

Hapus blok dialog `if (showBudgetDialog) { ... }`, deklarasi `showBudgetDialog`/`budgetDraft`, dan import yang hanya dipakai dialog itu bila ada.

- [ ] **Step 2: Hapus toggle auto + baris "Batas konteks"**

Hapus `ToggleRow` "Sesuaikan konteks otomatis" beserta teks penjelasnya, dan `Row` "Batas konteks" (nilai, ikon, tombol) beserta spacer pemisahnya.

- [ ] **Step 3: Ganti teks ringkasan konteks seperlunya**

Teks di bawah toggle "Ringkas otomatis konteks lama" tetap. Tidak ada teks yang menyebut rentang 4.000–128.000 atau default 24.000 yang tersisa (cek grep).

- [ ] **Step 4: Verifikasi tidak ada sisa referensi**

Run: `rg "context_budget|context_auto|showBudgetDialog|budgetDraft" android/app/src/main`
Expected: tidak ada hasil.

- [ ] **Step 5: Build Android**

Run: `gradlew :app:assembleDebug` dari `android/` (dengan `ANDROID_HOME` terpasang)
Expected: BUILD SUCCESSFUL.

- [ ] **Step 6: Commit**

```bash
git add android/app/src/main/java/com/arka/agent/ui/screens/SettingsScreen.kt
git commit -m "feat(android): hapus setelan batas konteks manual, anggaran mengikuti model"
```

---

### Task 3: Windows/desktop — hapus kolom batas konteks dari Prefs dan layar setelan

**Files:**
- Modify: `crates/arka-desktop/src/gui/prefs.rs:39-43,134,154,201,235,291,306`
- Modify: `crates/arka-desktop/src/gui/screens/settings.rs:786-796`

**Interfaces:**
- Consumes: Task 1 — `core::CONTEXT_BUDGET_MAX` dan `core::DEFAULT_CONTEXT_BUDGET` sudah dihapus, jadi `NumSpec::CONTEXT` tidak bisa dipertahankan.
- Produces: `Prefs` tanpa field `context_budget`; `save()` tidak lagi menulis kunci `context_budget`; `reset()` tidak menyentuhnya.

- [ ] **Step 1: Perbarui test dulu**

Di `prefs.rs` test mod: hapus assertion `NumSpec::CONTEXT.parse("128001")` dan `NumSpec::CONTEXT.parse(&p.context_budget)`; test `tanpa_database_bawaan_tetap_masuk_akal` tetap memeriksa kunci lain. Tambah assertion: `core::defaults()` tidak lagi mengandung `context_budget` (core sudah tidak menulisnya; field desktop yang membaca kunci lama harus hilang).

- [ ] **Step 2: Jalankan test, pastikan gagal kompilasi**

Run: `cargo test -p arka-desktop prefs`
Expected: FAIL (field/spec masih ada atau referensi menggantung).

- [ ] **Step 3: Hapus dari `prefs.rs`**

- Hapus `NumSpec::CONTEXT`.
- Hapus field `context_budget` dari struct `Prefs`, dari `Default::default()`, dari daftar tulis di `save()`, dan dari `reset()`.
- Kunci `context_budget` lama di DB dibiarkan; tidak ada kode yang menghapus/menulisnya.

- [ ] **Step 4: Hapus dari layar setelan desktop**

Hapus panggilan `num(...)` "Batas konteks (token)" di `settings.rs` (sekitar baris 786-796) beserta nilai `NumSpec::CONTEXT` yang dirujuk.

- [ ] **Step 5: Jalankan test desktop + core, pastikan hijau**

Run: `cargo test -p arka-desktop -p arka-core`
Expected: PASS semua.

- [ ] **Step 6: Commit**

```bash
git add crates/arka-desktop/src/gui/prefs.rs crates/arka-desktop/src/gui/screens/settings.rs
git commit -m "feat(desktop): hapus kolom batas konteks manual, anggaran mengikuti model"
```

---

### Task 4: Verifikasi akhir

**Files:** tidak ada perubahan kode; hanya verifikasi + update dokumen status bila repo memang melacak perilaku ini di `docs/TODO.md` (cek dulu, skip bila tidak ada entri relevan).

- [ ] **Step 1: Grep sisa batas lama di seluruh repo**

Run: `rg "CONTEXT_BUDGET_MAX|DEFAULT_CONTEXT_BUDGET|context_auto\(\)|128_000" crates android/app/src/main/java`
Expected: `128_000` hanya muncul sebagai `CONTEXT_BUDGET_FALLBACK` (dan nilai-nilai tak terkait yang memang sah, mis. tabel keluarga model); tidak ada clamp/manual yang tersisa.

- [ ] **Step 2: Test penuh**

Run: `cargo test -p arka-core -p arka-desktop` dan `:app:assembleDebug`
Expected: hijau semua.

- [ ] **Step 3: Commit penutup (hanya bila ada perubahan dokumen dari Step 0)**

```bash
git commit -m "docs: catat anggaran konteks otomatis mengikuti model"
```

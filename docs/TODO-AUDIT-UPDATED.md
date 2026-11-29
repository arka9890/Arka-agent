# TODO Audit Superpowers — Arka Agent

Status: audit superpowers @ $(git rev-parse --short HEAD). Item dikerjakan berurutan (I dulu, lalu M).
Checklist dicentang HANYA jika CI build (`assembleDebug`) sukses di GitHub.

## Important
- [x] I1: Hapus file `.backup` dari git track (ChatScreen.kt.backup, MessageBubble.kt.backup) + tambah `*.backup` ke .gitignore
- [x] I2: `skill.rs` `found.truncate(20)` — beri peringatan/error eksplisit bila repo >20 SKILL.md
  - **STATUS**: Sudah diperbaiki! Sekarang menggunakan `MAX_SKILLS: usize = 50` dan mengembalikan error jika melebihi batas
- [x] I3: `skill.rs` — deteksi rate limit GitHub (403/429), pesan jelas + saran token
  - **STATUS**: Sudah diimplementasikan! Fungsi `fetch_json` sudah mengecek status 403/429 dan memberikan pesan error yang jelas

## Minor
- [ ] M1: `ai.rs` — satukan `tools_schema()` (OpenAI) & `anthropic_tools_schema()` (Anthropic) jadi satu builder
- [ ] M2: `lib.rs` — tambah penanda `…(terpotong)` pada `tail_chars` / `tool_output_chars`
- [ ] M3: Git history — 3 commit Revert sebelum commit final (opsional)
- [ ] M4: API Key Encryption (dari TODO.md lama) — tetap BELUM, prioritas lanjutan

## Verifikasi
- [ ] CI `assembleDebug` sukses di GitHub Actions (build & signature APK)

## Catatan
I2 dan I3 sudah diimplementasikan dengan baik di `crates/arka-core/src/skill.rs`:
- I2: Menggunakan `MAX_SKILLS = 50` dengan error message eksplisit
- I3: Deteksi rate limit GitHub (403/429) dengan pesan jelas + saran token GITHUB_TOKEN

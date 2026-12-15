//! Provider AI: penyimpanan kredensial + definisi protokol API.
//!
//! Hanya dua bentuk protokol yang didukung karena keduanya menaungi semua
//! provider di PRD: `openai` (OpenAI, Mistral, Google Gemini lewat endpoint
//! kompatibel, dan semua provider custom) dan `anthropic`.

use crate::db;
use rusqlite::params;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Provider {
    pub id: String,
    pub name: String,
    /// `openai` | `anthropic`
    pub kind: String,
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub model: String,
    /// Semua model yang dipilih pengguna di tab Provider (JSON array di DB).
    /// [model] tetap dipakai sebagai model utama saat chat.
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub created_at: i64,
    /// Kunci tersimpan tetapi tidak bisa dibuka (mis. DPAPI milik pengguna
    /// lain / mesin lain). Hanya mungkin terjadi di Windows.
    ///
    /// Field ini **tidak** dikirim ke Kotlin saat `false` (normal), jadi bentuk
    /// JSON untuk Android tidak berubah sama sekali.
    #[serde(default, skip_serializing_if = "is_false")]
    pub key_unreadable: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Provider yang dibuat saat database masih kosong, supaya tab Provider tidak
/// kosong melompong di peluncuran pertama. API key sengaja kosong.
const SEEDS: &[(&str, &str, &str, &str)] = &[
    (
        "OpenAI",
        "openai",
        "https://api.openai.com/v1",
        "gpt-4o-mini",
    ),
    (
        "Mistral",
        "openai",
        "https://api.mistral.ai/v1",
        "mistral-small-latest",
    ),
    (
        "Anthropic",
        "anthropic",
        "https://api.anthropic.com",
        "claude-3-5-sonnet-latest",
    ),
    (
        "Google",
        "openai",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "gemini-2.0-flash",
    ),
];

pub fn seed_if_empty() -> Result<(), String> {
    let seeded = db::with(|c| {
        let count: i64 = c
            .query_row("SELECT COUNT(*) FROM providers", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if count > 0 {
            return Ok(());
        }
        // Semua seed dalam satu transaksi: mati di tengah loop tidak boleh
        // meninggalkan seed parsial permanen (count > 0 lalu menyegelnya).
        let tx = c.unchecked_transaction().map_err(|e| e.to_string())?;
        for (i, (name, kind, base, model)) in SEEDS.iter().enumerate() {
            tx.execute(
                "INSERT INTO providers (id, name, kind, base_url, api_key, model, models, is_default, created_at)
                 VALUES (?1, ?2, ?3, ?4, '', ?5, '[]', ?6, ?7)",
                params![
                    uuid::Uuid::new_v4().to_string(),
                    name,
                    kind,
                    base,
                    model,
                    if i == 0 { 1 } else { 0 },
                    db::now_ms()
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())
    });
    seeded?;
    // Di luar `db::with` di atas: seed ini membaca & menulis tabel yang sama,
    // dan lock database tidak boleh dipinjam dua kali.
    seed_opencode_once()
}

/// Tambahkan provider OpenCode sekali saja.
///
/// Flag di tabel `settings` membuat provider yang dihapus pengguna tidak
/// muncul lagi setiap start. Base URL-nya endpoint OpenAI-compatible resmi
/// (`https://opencode.ai/inference/openai/v1`); API key dibuat di
/// <https://opencode.ai/console>.
///
/// Model bawaannya model **berbayar** yang bisa dipakai dari klien lain:
/// model free-tier OpenCode (`*-free`, Big Pickle) hanya bisa dipakai dari
/// aplikasi OpenCode sendiri sehingga dari Arka selalu dibalas 429.
pub fn seed_opencode_once() -> Result<(), String> {
    if crate::settings::get("opencode_seeded").is_some() {
        return Ok(());
    }
    let sudah = list()?
        .iter()
        .any(|p| p.name.eq_ignore_ascii_case("opencode"));
    if !sudah {
        save(Provider {
            id: String::new(),
            name: "OpenCode".into(),
            kind: "openai".into(),
            base_url: "https://opencode.ai/inference/openai/v1".into(),
            api_key: String::new(),
            model: "deepseek-v4.1-flash".into(),
            models: Vec::new(),
            is_default: false,
            created_at: 0,
            key_unreadable: false,
        })?;
    }
    crate::settings::set("opencode_seeded", "1")
}

fn row_to_provider(r: &rusqlite::Row) -> rusqlite::Result<Provider> {
    Ok(Provider {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: r.get(2)?,
        base_url: r.get(3)?,
        api_key: r.get(4)?,
        model: r.get(5)?,
        models: parse_models(&r.get::<_, String>(8)?),
        is_default: r.get::<_, i64>(6)? != 0,
        created_at: r.get(7)?,
        key_unreadable: false,
    })
}

pub fn list() -> Result<Vec<Provider>, String> {
    // Kumpulkan baris mentah di dalam kunci DB, lalu `reveal_key` SETELAH
    // kunci dilepas — sama seperti [`get`]. Reveal bisa berupa panggilan
    // JNI ke keystore Kotlin (Android), dan kunci DB global tidak boleh
    // ditahan selama N operasi lintas-bahasa itu.
    let mut list = db::with(|c| {
        let mut stmt = c
            .prepare(
                "SELECT id, name, kind, base_url, api_key, model, is_default, created_at, models
                 FROM providers ORDER BY is_default DESC, created_at ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], row_to_provider)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    })?;
    for p in &mut list {
        reveal_key(p);
    }
    Ok(list)
}

pub fn get(id: &str) -> Result<Provider, String> {
    let mut p = db::with(|c| {
        c.query_row(
            "SELECT id, name, kind, base_url, api_key, model, is_default, created_at, models
             FROM providers WHERE id = ?1",
            params![id],
            row_to_provider,
        )
        .map_err(|_| "Provider tidak ditemukan".to_string())
    })?;
    reveal_key(&mut p);
    Ok(p)
}

/// Buka API key yang tersimpan (lihat [`crate::secret`]).
///
/// Android: nilai sudah didekripsi Kotlin, store Noop → tidak berubah.
/// Windows: nilai berprefix `dpapi:` dibuka DPAPI; data plaintext lama
/// dikembalikan apa adanya (migrasi dilakukan saat disimpan lagi).
fn reveal_key(p: &mut Provider) {
    if p.api_key.is_empty() {
        return;
    }
    match crate::secret::unprotect(&p.api_key) {
        Ok(plain) => p.api_key = plain,
        Err(_) => {
            // Jangan tampilkan ciphertext sebagai "kunci": UI akan
            // menampilkannya sebagai tidak terbaca dan **tidak menimpanya**
            // saat disimpan (lihat `save`).
            p.api_key.clear();
            p.key_unreadable = true;
        }
    }
}

/// Enkripsi sekali nilai API key yang masih plaintext (data dari versi lama
/// atau dari Android sebelum enkripsi ada).
///
/// Tanpa store yang mengenkripsi (Android: `NoopSecretStore`), fungsi ini
/// tidak mengubah apa pun — nilai tetap seperti semula. Aman dipanggil tiap
/// start: query-nya hanya menyentuh baris yang belum berprefix platform.
pub fn migrate_plaintext_keys() -> Result<usize, String> {
    migrate_with(crate::secret::active())
}

/// Inti [`migrate_plaintext_keys`] dengan store eksplisit, supaya bisa diuji
/// tanpa mendaftarkan store ke registry global.
fn migrate_with(store: &dyn crate::secret::SecretStore) -> Result<usize, String> {
    let rows = db::with(|c| {
        let mut stmt = c
            .prepare("SELECT id, api_key FROM providers WHERE api_key <> ''")
            .map_err(|e| e.to_string())?;
        let it = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        it.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    })?;

    let mut changed = 0;
    for (id, stored) in rows {
        if store.owns(&stored) {
            continue;
        }
        let protected = store.protect(&stored)?;
        if protected == stored {
            continue; // store Noop → tidak ada gunanya menulis ulang
        }
        db::with(|c| {
            c.execute(
                "UPDATE providers SET api_key = ?2 WHERE id = ?1",
                params![id, protected],
            )
            .map_err(|e| e.to_string())
            .map(|_| ())
        })?;
        changed += 1;
    }
    Ok(changed)
}

/// Normalisasi daftar model yang satu-satunya dipakai semua jalur masuk:
/// trim tiap entri, buang yang kosong, lalu dedup dengan urutan pertama
/// dipertahankan (bukan sort — urutan pilihan pengguna/DB tidak diubah).
fn normalize_models<I: IntoIterator<Item = String>>(models: I) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for m in models {
        let t = m.trim().to_string();
        if t.is_empty() || seen.contains(&t) {
            continue;
        }
        seen.push(t.clone());
        out.push(t);
    }
    out
}

fn parse_models(raw: &str) -> Vec<String> {
    normalize_models(serde_json::from_str::<Vec<String>>(raw).unwrap_or_default())
}

/// Provider default; kalau tidak ada yang ditandai, ambil yang pertama.
pub fn default_provider() -> Result<Option<Provider>, String> {
    let all = list()?;
    Ok(all
        .iter()
        .find(|p| p.is_default)
        .cloned()
        .or_else(|| all.first().cloned()))
}

/// Inti murni pemilihan model untuk [`resolve_provider_model`].
///
/// Model dari pemanggil dipakai apa adanya (termasuk nama manual bebas)
/// **kecuali** satu pola warisan berbahaya: model itu persis model yang
/// tersimpan di sesi, padahal provider yang terpilih bukan provider
/// tersimpan sesi. Pasangan seperti itu hampir selalu sisa sesi lama yang
/// providernya sudah dihapus/diganti — memakai model provider mati melawan
/// provider default. Dalam kasus itu (dan saat model yang diminta kosong)
/// model utama provider terpilih yang dipakai.
fn resolve_model_pure(
    stored_pid: Option<&str>,
    stored_model: Option<&str>,
    resolved_is_stored: bool,
    requested_model: &str,
    resolved_primary: &str,
) -> String {
    let requested = requested_model.trim();
    let has_stored_pid = stored_pid.map_or(false, |v| !v.trim().is_empty());
    let stored = stored_model.unwrap_or("").trim();
    let carried_over =
        has_stored_pid && !resolved_is_stored && !stored.is_empty() && requested == stored;
    if !requested.is_empty() && !carried_over {
        return requested.to_string();
    }
    resolved_primary.trim().to_string()
}

/// Pasangkan provider + model yang **valid satu sama lain** untuk sebuah sesi.
///
/// Dipakai `agent::prepare` untuk semua chat, dan terbuka untuk pemanggil
/// JNI seperti `compactSession` (task T3b akan mengganti logika fallback-nya
/// sendiri dengan resolver ini; pemanggilan dengan pasangan tersimpan sesi
/// apa adanya sudah benar: provider tersimpan yang masih ada memakai model
/// tersimpannya, provider yang hilang jatuh ke default **dengan model utama
/// default**, bukan model provider mati).
///
/// Urutan provider: id yang diminta (trimmed, tidak kosong) → provider
/// tersimpan sesi bila masih ada → [`default_provider`]. Model mengikuti
/// [`resolve_model_pure`]. Sesi yang tidak ditemukan (termasuk id sub agent
/// yang disintetis) diperlakukan sebagai "tidak ada data tersimpan".
pub fn resolve_provider_model(
    session_id: &str,
    requested_pid: &str,
    requested_model: &str,
) -> Result<(Provider, String), String> {
    let stored = if session_id.trim().is_empty() {
        None
    } else {
        crate::session::get(session_id).ok()
    };
    let stored_pid = stored
        .as_ref()
        .and_then(|s| s.provider_id.as_deref())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    let stored_model = stored
        .as_ref()
        .and_then(|s| s.model.as_deref())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string);

    let no_provider = || "Belum ada provider AI. Tambahkan di tab Provider.".to_string();
    let requested_pid = requested_pid.trim();
    let resolved = if !requested_pid.is_empty() {
        get(requested_pid)?
    } else if let Some(pid) = stored_pid.as_deref() {
        // Provider tersimpan yang sudah dihapus tidak boleh gagal keras di
        // sini: sesi lama tetap harus bisa chat lewat provider default.
        match get(pid) {
            Ok(p) => p,
            Err(_) => default_provider()?.ok_or_else(no_provider)?,
        }
    } else {
        default_provider()?.ok_or_else(no_provider)?
    };
    let resolved_is_stored = stored_pid
        .as_deref()
        .map_or(false, |pid| pid == resolved.id);
    let model = resolve_model_pure(
        stored_pid.as_deref(),
        stored_model.as_deref(),
        resolved_is_stored,
        requested_model,
        &resolved.model,
    );
    Ok((resolved, model))
}

/// Simpan (insert kalau `id` kosong, update kalau sudah ada).
pub fn save(mut p: Provider) -> Result<Provider, String> {
    if p.name.trim().is_empty() {
        return Err("Nama provider wajib diisi".into());
    }
    if p.base_url.trim().is_empty() {
        return Err("Base URL wajib diisi".into());
    }
    p.base_url = p.base_url.trim().trim_end_matches('/').to_string();
    if p.kind != "anthropic" {
        p.kind = "openai".into();
    }
    if p.id.trim().is_empty() {
        p.id = uuid::Uuid::new_v4().to_string();
        p.created_at = db::now_ms();
    } else {
        let old = get(&p.id).ok();
        p.created_at = old
            .as_ref()
            .map(|o| o.created_at)
            .unwrap_or_else(|| db::now_ms());
        // Keputusan preserve-default TIDAK diambil dari snapshot luar ini:
        // ia dihitung ulang di dalam closure upsert (lihat di bawah) supaya
        // `set_default` bersamaan di antara baca-snapshot dan upsert tidak
        // bisa menghasilkan nol default. `old` di sini hanya untuk
        // `created_at`.
    }
    // Model utama selalu ikut masuk daftar supaya dropdown chat tidak pernah
    // kosong walaupun endpoint /models provider gagal/ tidak tersedia.
    // Daftar dinormalisasi penuh (trim + filter kosong + dedup) di sini.
    let mut models: Vec<String> = normalize_models(p.models.iter().cloned());
    if !p.model.trim().is_empty() && !models.contains(&p.model.trim().to_string()) {
        models.insert(0, p.model.trim().to_string());
    }
    let models_json = serde_json::to_string(&models).unwrap_or_else(|_| "[]".into());
    // Kembalikan bentuk yang benar-benar tersimpan: tanpa ini pemanggil menerima
    // `models` lama (model utama belum ikut) — UI lalu menampilkan daftar yang
    // tidak cocok dengan database.
    p.models = models;
    // Android: Noop (Kotlin sudah mengenkripsi). Windows: DPAPI.
    //
    // Kalau kunci tersimpan tidak bisa dibuka (DPAPI mesin lain), kolom di DB
    // masih berisi ciphertext dan form menampilkannya kosong. Menyimpan form
    // seperti itu tidak boleh menghapus kuncinya — jadi nilai lama dipakai.
    let stored_key = if p.key_unreadable && p.api_key.trim().is_empty() {
        db::with(|c| {
            c.query_row(
                "SELECT api_key FROM providers WHERE id = ?1",
                params![p.id],
                |r| r.get::<_, String>(0),
            )
            .map_err(|e| e.to_string())
        })
        .unwrap_or_default()
    } else {
        crate::secret::protect(p.api_key.trim())?
    };
    // Keputusan is_default efektif di dalam closure upsert yang sama:
    // baca ulang `is_default` baris tersimpan saat ini di bawah kunci DB
    // yang sama dengan upsert, dan pertahankan `true` kalau baris ini
    // sedang menjadi default (edit tidak boleh meng-unset satu-satunya
    // default; mengganti default adalah pekerjaan `set_default`). Snapshot
    // luar bisa basi oleh `set_default` bersamaan — bacaan dalam-closure
    // tidak bisa, karena kunci DB menahan interleave sampai upsert selesai.
    let effective_is_default = db::with(|c| {
        let currently_default: bool = c
            .query_row(
                "SELECT is_default FROM providers WHERE id = ?1",
                params![p.id],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| v != 0)
            .unwrap_or(false);
        let effective = p.is_default || currently_default;
        c.execute(
            "INSERT INTO providers (id, name, kind, base_url, api_key, model, models, is_default, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET name=?2, kind=?3, base_url=?4, api_key=?5,
                model=?6, models=?7, is_default=?8",
            params![
                p.id,
                p.name.trim(),
                p.kind,
                p.base_url,
                stored_key,
                p.model.trim(),
                models_json,
                if effective { 1 } else { 0 },
                p.created_at
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(effective)
    })?;
    p.is_default = effective_is_default;
    if effective_is_default {
        set_default(&p.id)?;
    }
    Ok(p)
}

/// Simpan daftar model hasil refresh manual ke DB.
///
/// Provider yang id-nya tidak ada (mis. sudah dihapus selagi refresh
/// berjalan) adalah kegagalan, bukan sukses diam-diam: UPDATE yang
/// mengenai 0 baris mengembalikan Err supaya pemanggil tidak melaporkan
/// daftar model "tersimpan" padahal tidak ada yang berubah.
pub fn save_models(id: &str, models: &[String]) -> Result<(), String> {
    // Simpan bentuk kanoniknya: normalisasi yang sama seperti jalur lain
    // (trim, buang kosong, dedup urutan-pertama) sebelum serialisasi,
    // supaya DB tidak bisa menampung varian whitespace duplikat.
    let normalized = normalize_models(models.iter().cloned());
    let json = serde_json::to_string(&normalized).map_err(|e| e.to_string())?;
    db::with(|c| {
        let n = c
            .execute(
                "UPDATE providers SET models = ?2 WHERE id = ?1",
                params![id, json],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(format!(
                "Provider {id} tidak ditemukan; daftar model tidak disimpan"
            ));
        }
        Ok(())
    })
}

pub fn set_default(id: &str) -> Result<(), String> {
    // Satu transaksi, satu `db::with`: cek keberadaan DULU di dalam tx yang
    // sama, baru kedua UPDATE. Id yang hilang adalah Err sebelum default
    // mana pun dibersihkan — bukan Ok dengan semua default terhapus.
    db::with(|c| {
        let tx = c.unchecked_transaction().map_err(|e| e.to_string())?;
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM providers WHERE id = ?1)",
                params![id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !exists {
            return Err(format!("Provider tidak ditemukan: {id}"));
        }
        tx.execute("UPDATE providers SET is_default = 0", [])
            .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE providers SET is_default = 1 WHERE id = ?1",
            params![id],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    })
}

pub fn delete(id: &str) -> Result<(), String> {
    db::with(|c| {
        let n = c
            .execute("DELETE FROM providers WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(format!("Provider tidak ditemukan: {id}"));
        }
        Ok(())
    })
}

// ------------------------------------------------------------ provider stats

use crate::db::{now_ms, with};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ProviderStats {
    pub total_tokens: i64,
    pub total_requests: i64,
    pub last_used_at: Option<i64>,
}

/// Catat penggunaan provider (tokens & request). Dipanggil setelah chat selesai.
pub fn record_usage(provider_id: &str, tokens: i64, requests: i64) -> Result<(), String> {
    with(|c| {
        c.execute(
            "INSERT OR IGNORE INTO provider_stats (provider_id, total_tokens, total_requests)
             VALUES (?1, 0, 0)",
            rusqlite::params![provider_id],
        )
        .map_err(|e| e.to_string())?;

        c.execute(
            "UPDATE provider_stats
             SET total_tokens = total_tokens + ?1,
                 total_requests = total_requests + ?2,
                 last_used_at = ?3
             WHERE provider_id = ?4",
            rusqlite::params![tokens, requests, now_ms(), provider_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
}

/// Ambil statistik provider.
#[allow(dead_code)]
pub fn get_stats(provider_id: &str) -> Result<ProviderStats, String> {
    with(|c| {
        c.query_row(
            "SELECT total_tokens, total_requests, last_used_at FROM provider_stats WHERE provider_id = ?1",
            rusqlite::params![provider_id],
            |row| Ok(ProviderStats {
                total_tokens: row.get(0)?,
                total_requests: row.get(1)?,
                last_used_at: row.get::<_, Option<i64>>(2)?,
            }),
        ).map_err(|_| format!("Stats not found for provider {}", provider_id))
    })
}

/// Ambil statistik semua provider (join dengan providers untuk urutan).
pub fn get_all_stats() -> Result<Vec<(String, ProviderStats)>, String> {
    with(|c| {
        let mut stmt = c.prepare(
            "SELECT p.id, COALESCE(ps.total_tokens, 0), COALESCE(ps.total_requests, 0), ps.last_used_at
             FROM providers p
             LEFT JOIN provider_stats ps ON p.id = ps.provider_id
             ORDER BY p.is_default DESC, p.created_at ASC",
        ).map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    ProviderStats {
                        total_tokens: row.get(1)?,
                        total_requests: row.get(2)?,
                        last_used_at: row.get::<_, Option<i64>>(3)?,
                    },
                ))
            })
            .map_err(|e| e.to_string())?;

        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret::{SecretStore, DPAPI_PREFIX};

    /// Store berprefix, meniru DPAPI tanpa memanggil Windows.
    struct PrefixStore;

    impl SecretStore for PrefixStore {
        fn protect(&self, plain: &str) -> Result<String, String> {
            Ok(format!("{DPAPI_PREFIX}{plain}")) // cukup untuk membuktikan jalur
        }
        fn unprotect(&self, stored: &str) -> Result<String, String> {
            Ok(stored
                .strip_prefix(DPAPI_PREFIX)
                .unwrap_or(stored)
                .to_string())
        }
        fn owns(&self, stored: &str) -> bool {
            stored.starts_with(DPAPI_PREFIX)
        }
    }

    /// Koneksi SQLite bersifat global (OnceLock), jadi test modul ini memakai
    /// database yang sama dengan test lain di binary ini. Dua hal menutup
    /// masalahnya: kunci ini (berjalan bergiliran) dan tabel yang dikosongkan
    /// di awal tiap test.
    static DB_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Database uji bersih. Kembalikan penjaga kunci supaya test tidak saling
    /// menimpa.
    fn init_db() -> std::sync::MutexGuard<'static, ()> {
        let guard = DB_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("arka-provider-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        db::init(&dir.join("provider.db").to_string_lossy()).unwrap();
        db::with(|c| {
            c.execute("DELETE FROM providers", [])
                .map_err(|e| e.to_string())
                .map(|_| ())
        })
        .unwrap();
        guard
    }

    /// Sisipkan baris provider langsung dengan kunci apa adanya.
    fn seed_row(id: &str, api_key: &str) {
        db::with(|c| {
            c.execute(
                "INSERT OR REPLACE INTO providers
                 (id, name, kind, base_url, api_key, model, models, is_default, created_at)
                 VALUES (?1, ?2, 'openai', 'https://contoh/v1', ?3, 'm', '[]', 0, 1)",
                params![id, format!("Uji {id}"), api_key],
            )
            .map_err(|e| e.to_string())
            .map(|_| ())
        })
        .unwrap();
    }

    fn stored_key(id: &str) -> String {
        db::with(|c| {
            c.query_row(
                "SELECT api_key FROM providers WHERE id = ?1",
                params![id],
                |r| r.get::<_, String>(0),
            )
            .map_err(|e| e.to_string())
        })
        .unwrap()
    }

    /// Inti M5: kunci plaintext lama dienkripsi **sekali**, dan kunci yang sudah
    /// terlindungi tidak dienkripsi ulang (kalau dienkripsi ulang terus, DPAPI
    /// akan menghasilkan ciphertext baru setiap start — pemborosan + menyulitkan
    /// audit).
    #[test]
    fn migrasi_plaintext_sekali_saja_dan_aman_diulang() {
        let _guard = init_db();
        seed_row("mig-1", "sk-plaintext-lama");
        seed_row("mig-2", "dpapi:sudah-terlindungi");

        let n = migrate_with(&PrefixStore).unwrap();
        assert_eq!(n, 1, "hanya satu baris plaintext yang diubah");

        assert_eq!(
            stored_key("mig-1"),
            format!("{DPAPI_PREFIX}sk-plaintext-lama")
        );
        assert_eq!(
            stored_key("mig-2"),
            "dpapi:sudah-terlindungi",
            "nilai yang sudah terlindungi tidak boleh disentuh"
        );

        // Dipanggil lagi: tidak ada yang berubah.
        assert_eq!(migrate_with(&PrefixStore).unwrap(), 0);
    }

    /// Kunci kosong bukan plaintext — jangan diberi prefix (kolom kosong harus
    /// tetap kosong supaya UI bisa membedakan "belum diisi" dari "terisi").
    #[test]
    fn migrasi_tidak_menyentuh_kunci_kosong() {
        let _guard = init_db();
        seed_row("mig-kosong", "");
        assert_eq!(migrate_with(&PrefixStore).unwrap(), 0);
        assert_eq!(stored_key("mig-kosong"), "");
    }

    /// Store Noop (Android) tidak mengubah apa pun — enkripsi di sana dilakukan
    /// Kotlin, jadi Rust tidak boleh menulis ulang kolomnya.
    #[test]
    fn migrasi_dengan_noop_tidak_mengubah_apa_pun() {
        let _guard = init_db();
        seed_row("mig-noop", "sk-tetap");
        assert_eq!(migrate_with(&crate::secret::NoopSecretStore).unwrap(), 0);
        assert_eq!(stored_key("mig-noop"), "sk-tetap");
    }

    /// Kasus yang paling mudah salah: database dibawa dari mesin lain sehingga
    /// DPAPI tidak bisa membuka kuncinya. Menyimpan form (yang kuncinya tampil
    /// kosong) **tidak boleh** menghapus kunci lama — kalau tidak, pengguna
    /// kehilangan kunci hanya karena membuka lalu menekan Simpan.
    #[test]
    fn simpan_dengan_kunci_tak_terbaca_mempertahankan_kunci_lama() {
        let _guard = init_db();
        seed_row("tak-terbaca", "dpapi:milik-mesin-lain");

        let mut p = get("tak-terbaca").unwrap();
        p.api_key.clear(); // apa yang dilihat pengguna saat DPAPI gagal
        p.key_unreadable = true;
        p.name = "Nama baru".into();
        save(p).unwrap();

        assert_eq!(
            stored_key("tak-terbaca"),
            "dpapi:milik-mesin-lain",
            "kunci lama terhapus oleh penyimpanan form"
        );
        assert_eq!(get("tak-terbaca").unwrap().name, "Nama baru");
    }

    /// Kebalikannya: kalau pengguna **mengisi** kunci baru, kunci itu yang
    /// dipakai — jangan kembali ke nilai lama.
    #[test]
    fn simpan_dengan_kunci_baru_menimpa_kunci_tak_terbaca() {
        let _guard = init_db();
        seed_row("ganti-kunci", "dpapi:lama");

        let mut p = get("ganti-kunci").unwrap();
        p.api_key = "sk-baru".into();
        p.key_unreadable = true;
        save(p).unwrap();

        assert_eq!(stored_key("ganti-kunci"), "sk-baru"); // store Noop di tes
    }

    /// `save` selalu menaruh model utama di daftar model, supaya dropdown chat
    /// tidak pernah kosong walaupun endpoint /models gagal.
    #[test]
    fn simpan_menambahkan_model_utama_ke_daftar() {
        let _guard = init_db();
        let mut p = Provider {
            id: "model-uji".into(),
            name: "Uji".into(),
            kind: "openai".into(),
            base_url: "https://contoh/v1/".into(), // garis miring di akhir
            api_key: "k".into(),
            model: "gpt-x".into(),
            models: vec!["a".into()],
            is_default: false,
            created_at: 0,
            key_unreadable: false,
        };
        p = save(p).unwrap();
        assert_eq!(p.models, vec!["gpt-x".to_string(), "a".to_string()]);
        assert_eq!(
            p.base_url, "https://contoh/v1",
            "garis miring akhir dibuang"
        );
    }

    /// Statistik ikut tercatat & terbaca ulang.
    #[test]
    fn statistik_token_terakumulasi() {
        let _guard = init_db();
        seed_row("stat-uji", "");
        record_usage("stat-uji", 100, 1).unwrap();
        record_usage("stat-uji", 250, 2).unwrap();
        let s = get_stats("stat-uji").unwrap();
        assert_eq!(s.total_tokens, 350);
        assert_eq!(s.total_requests, 3);
        assert!(s.last_used_at.is_some());
    }

    /// `save_models` ke provider yang ada memperbarui daftar modelnya;
    /// ke id yang tidak ada (mis. sudah dihapus) harus Err — bukan Ok
    /// diam-diam — supaya UI tidak melaporkan sukses palsu.
    #[test]
    fn save_models_provider_hilang_adalah_error() {
        let _guard = init_db();
        seed_row("ada", "");

        save_models("ada", &["m1".to_string(), "m2".to_string()]).unwrap();
        assert_eq!(
            get("ada").unwrap().models,
            vec!["m1".to_string(), "m2".to_string()]
        );

        let err = save_models("provider-yang-hilang", &["m1".to_string()])
            .expect_err("0 baris ter-update harus Err");
        assert!(
            err.contains("provider-yang-hilang"),
            "pesan error harus menyebut id-nya: {err}"
        );
    }

    #[test]
    fn set_default_hilang_adalah_error_tanpa_membersihkan_default() {
        let _guard = init_db();
        seed_provider_full("def-tetap", "m-def", true);
        seed_provider_full("bukan-def", "m-lain", false);

        let err = set_default("provider-hilang-xyz").expect_err("id hilang harus Err");
        assert!(err.contains("provider-hilang-xyz"), "{err}");
        assert!(
            get("def-tetap").unwrap().is_default,
            "default lama tidak boleh terhapus oleh set_default pada id hilang"
        );

        // Happy path: tepat satu default, pindah ke yang baru.
        set_default("bukan-def").unwrap();
        let all = list().unwrap();
        let defaults: Vec<_> = all.iter().filter(|p| p.is_default).collect();
        assert_eq!(defaults.len(), 1, "harus tepat satu default: {all:?}");
        assert_eq!(defaults[0].id, "bukan-def");

        // delete: hilang = Err gaya yang sama; ada = Ok.
        let err = delete("provider-hilang-xyz").expect_err("delete id hilang harus Err");
        assert!(err.contains("provider-hilang-xyz"), "{err}");
        delete("bukan-def").unwrap();
        assert!(get("bukan-def").is_err());
    }

    #[test]
    fn save_tidak_meng_unset_default_terakhir() {
        let _guard = init_db();
        seed_provider_full("def-edit", "m-def", true);

        let mut p = get("def-edit").unwrap();
        assert!(p.is_default);
        p.is_default = false; // form edit mengirim false untuk default aktif
        p.name = "Nama hasil edit".into();
        save(p).unwrap();

        let after = get("def-edit").unwrap();
        assert!(
            after.is_default,
            "save(edit) tidak boleh meng-unset satu-satunya default"
        );
        assert_eq!(after.name, "Nama hasil edit");
    }

    #[test]
    fn normalisasi_model_trim_dedup() {
        let parsed = parse_models(r#"[" a ","a","  ","b"," a ",""]"#);
        assert_eq!(parsed, vec!["a".to_string(), "b".to_string()]);

        let norm = normalize_models(vec![
            " x ".to_string(),
            "x".to_string(),
            "".to_string(),
            "y".to_string(),
        ]);
        assert_eq!(norm, vec!["x".to_string(), "y".to_string()]);
    }

    #[test]
    fn save_models_menyimpan_json_ternormalisasi() {
        let _guard = init_db();
        seed_row("norm-uji", "");
        save_models(
            "norm-uji",
            &[
                " m1 ".to_string(),
                "m1".to_string(),
                "  ".to_string(),
                "m2".to_string(),
                " m2".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(
            get("norm-uji").unwrap().models,
            vec!["m1".to_string(), "m2".to_string()]
        );
        let raw: String = db::with(|c| {
            c.query_row(
                "SELECT models FROM providers WHERE id = 'norm-uji'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())
        })
        .unwrap();
        assert_eq!(raw, r#"["m1","m2"]"#, "JSON tersimpan harus kanonik");
    }

    #[test]
    fn save_mendedup_daftar_model() {
        let _guard = init_db();
        let p = save(Provider {
            id: "dedup-uji".into(),
            name: "Dedup".into(),
            kind: "openai".into(),
            base_url: "https://contoh/v1".into(),
            api_key: "k".into(),
            model: "a".into(),
            models: vec!["a".into(), " a ".into(), "b".into(), "a".into()],
            is_default: false,
            created_at: 0,
            key_unreadable: false,
        })
        .unwrap();
        assert_eq!(p.models, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn resolve_model_pure_table() {
        // Legacy cloud-pid-overwritten: model tersimpan terbawa ke provider
        // default → model utama provider terpilih, bukan model provider mati.
        assert_eq!(
            resolve_model_pure(
                Some("cloud-old"),
                Some("model-x"),
                false,
                "model-x",
                "model-default"
            ),
            "model-default"
        );
        // Model manual berbeda dari model tersimpan dipercaya apa adanya,
        // walau providernya berbeda.
        assert_eq!(
            resolve_model_pure(
                Some("cloud-old"),
                Some("model-x"),
                false,
                "model-manual",
                "model-default"
            ),
            "model-manual"
        );
        // Model kosong → model utama provider terpilih.
        assert_eq!(
            resolve_model_pure(
                Some("cloud-old"),
                Some("model-x"),
                false,
                "",
                "model-default"
            ),
            "model-default"
        );
        assert_eq!(
            resolve_model_pure(
                Some("cloud-old"),
                Some("model-x"),
                true,
                "  ",
                "model-default"
            ),
            "model-default"
        );
        // Provider terpilih == provider tersimpan: model yang diminta utuh.
        assert_eq!(
            resolve_model_pure(
                Some("prov-a"),
                Some("model-x"),
                true,
                "model-x",
                "model-utama-a"
            ),
            "model-x"
        );
        assert_eq!(
            resolve_model_pure(
                Some("prov-a"),
                Some("model-x"),
                true,
                "model-lain-a",
                "model-utama-a"
            ),
            "model-lain-a"
        );
        // Tanpa data tersimpan: pasangan eksplisit dipercaya.
        assert_eq!(
            resolve_model_pure(None, None, false, "model-bebas", "model-default"),
            "model-bebas"
        );
        // Pinggir: tidak ada pid tersimpan, jadi tidak ada provider tersimpan
        // untuk "berbeda" — model yang diminta tetap dipakai.
        assert_eq!(
            resolve_model_pure(None, Some("model-x"), false, "model-x", "model-default"),
            "model-x"
        );
    }

    fn seed_provider_full(id: &str, model: &str, is_default: bool) {
        db::with(|c| {
            c.execute(
                "INSERT OR REPLACE INTO providers
                 (id, name, kind, base_url, api_key, model, models, is_default, created_at)
                 VALUES (?1, ?2, 'openai', 'https://contoh/v1', '', ?3, '[]', ?4, 1)",
                params![
                    id,
                    format!("Uji {id}"),
                    model,
                    if is_default { 1 } else { 0 }
                ],
            )
            .map_err(|e| e.to_string())
            .map(|_| ())
        })
        .unwrap();
    }

    fn seed_session_row(id: &str, provider_id: &str, model: &str) {
        db::with(|c| {
            c.execute(
                "INSERT OR REPLACE INTO sessions (id, title, provider_id, model, created_at, updated_at)
                 VALUES (?1, 'Uji', ?2, ?3, 1, 1)",
                params![id, provider_id, model],
            )
            .map_err(|e| e.to_string())
            .map(|_| ())
        })
        .unwrap();
    }

    /// Seperti [`resolve_provider_model`] dengan baris sesi yang baru
    /// disisipkan, diulang sampai resolver melihat pasangan yang diharapkan.
    ///
    /// Test modul `session` berjalan paralel di binary yang sama dan
    /// `init_db`-nya menghapus **seluruh** tabel sessions (DB global bersama,
    /// kunci test terpisah per modul), jadi baris yang baru disisipkan bisa
    /// hilang di antara seed dan resolve. Mengulang seed memberi modul itu
    /// selesai; tetap gagal keras kalau resolver tidak pernah cocok.
    fn resolve_expecting_pairing(
        session_id: &str,
        stored_pid: &str,
        stored_model: &str,
        requested_pid: &str,
        requested_model: &str,
        expected_pid: &str,
        expected_model: &str,
    ) -> (Provider, String) {
        for _ in 0..100 {
            seed_session_row(session_id, stored_pid, stored_model);
            let (p, m) =
                resolve_provider_model(session_id, requested_pid, requested_model).unwrap();
            if p.id == expected_pid && m == expected_model {
                return (p, m);
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!(
            "resolver tidak pernah memasangkan {expected_pid}/{expected_model} \
             untuk sesi tersimpan {stored_pid}/{stored_model}"
        );
    }

    #[test]
    fn resolve_provider_model_legacy_dead_provider_pairing() {
        let _guard = init_db();
        seed_provider_full("def-uji", "model-default", true);
        seed_provider_full("lain-uji", "model-lain", false);
        // Sesi lama: provider tersimpan sudah dihapus, modelnya tertinggal.
        // Model provider mati tidak boleh terbawa ke provider default.
        let (p, m) = resolve_expecting_pairing(
            "s-resolver",
            "cloud-old",
            "model-x",
            "def-uji",
            "model-x",
            "def-uji",
            "model-default",
        );
        assert_eq!(p.id, "def-uji");
        assert_eq!(m, "model-default");

        // Provider tersimpan hilang → default dengan model utamanya.
        let (p, m) = resolve_expecting_pairing(
            "s-resolver",
            "cloud-old",
            "model-x",
            "",
            "",
            "def-uji",
            "model-default",
        );
        assert_eq!(p.id, "def-uji", "provider tersimpan hilang → default");
        assert_eq!(m, "model-default");

        let (p, m) = resolve_expecting_pairing(
            "s-resolver",
            "cloud-old",
            "model-x",
            "lain-uji",
            "model-manual",
            "lain-uji",
            "model-manual",
        );
        assert_eq!(p.id, "lain-uji");
        assert_eq!(m, "model-manual");

        // Provider tersimpan masih ada: model tersimpan tetap sah dipakai.
        let (p, m) = resolve_expecting_pairing(
            "s-resolver",
            "lain-uji",
            "model-x",
            "",
            "model-x",
            "lain-uji",
            "model-x",
        );
        assert_eq!(p.id, "lain-uji");
        assert_eq!(m, "model-x");
        let (_, m) = resolve_expecting_pairing(
            "s-resolver",
            "lain-uji",
            "model-x",
            "",
            "",
            "lain-uji",
            "model-lain",
        );
        assert_eq!(m, "model-lain");

        // Id provider eksplisit yang hilang tetap Err seperti sebelumnya.
        let err = resolve_provider_model("s-resolver", "provider-hilang", "x").unwrap_err();
        assert!(err.contains("Provider tidak ditemukan"), "{err}");

        db::with(|c| {
            c.execute("DELETE FROM sessions WHERE id = 's-resolver'", [])
                .map_err(|e| e.to_string())
                .map(|_| ())
        })
        .unwrap();
    }
}

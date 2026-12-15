//! Satu koneksi SQLite yang dipakai bersama semua modul.
//!
//! Kenapa satu koneksi? Semua operasi berasal dari thread UI (lewat JNI) dan
//! jumlahnya kecil; satu koneksi yang dilindungi `Mutex` menghindari
//! `SQLITE_BUSY` antar-koneksi tanpa perlu WAL tuning.
//!
//! Semua waktu disimpan sebagai milidetik epoch (INTEGER) supaya sorting
//! konsisten tanpa parsing tanggal.

use rusqlite::Connection;
use std::sync::{Mutex, OnceLock};

static DB: OnceLock<Mutex<Connection>> = OnceLock::new();

/// Buka (atau buat) database di [path] lalu siapkan skema.
///
/// Aman dipanggil berkali-kali: kalau sudah terbuka, path baru diabaikan.
pub fn init(path: &str) -> Result<(), String> {
    if DB.get().is_some() {
        return Ok(());
    }
    if let Some(parent) = std::path::Path::new(path).parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let conn = Connection::open(path).map_err(|e| e.to_string())?;
    // FK hanya berlaku per-koneksi. `with()` selalu memakai koneksi tunggal
    // di balik OnceLock ini (satu-satunya `Connection::open` di workspace),
    // jadi pragma sekali di sini cukup untuk membuat
    // `ON DELETE CASCADE` / penolakan insert yatim benar-benar hidup.
    conn.execute_batch("PRAGMA foreign_keys = ON;")
        .map_err(|e| e.to_string())?;
    conn.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
    // Migrasi ringan: tabel providers dari versi lama belum punya kolom
    // `models`. CREATE TABLE IF NOT EXISTS tidak menambah kolom, jadi tambahkan
    // di sini. Hanya error "duplicate column" yang ditoleransi (kolom sudah
    // ada di skema baru); error lain (locked/kotor/penuh) dipropagasi agar
    // init tidak melaporkan Ok lalu semua tulis berikutnya gagal misterius.
    alter_if_missing(
        &conn,
        "ALTER TABLE providers ADD COLUMN models TEXT NOT NULL DEFAULT '[]'",
    )?;
    // Ringkasan konteks per sesi (dipakai `memory::prepare`). Kolom ditambah
    // lewat ALTER supaya database lama tetap bisa dibuka tanpa reset.
    alter_if_missing(
        &conn,
        "ALTER TABLE sessions ADD COLUMN summary TEXT NOT NULL DEFAULT ''",
    )?;
    alter_if_missing(
        &conn,
        "ALTER TABLE sessions ADD COLUMN summary_upto INTEGER NOT NULL DEFAULT 0",
    )?;
    // Batas ringkasan berbasis URUTAN pesan, bukan waktu. `created_at`
    // beresolusi milidetik, jadi dua pesan yang dibuat di ms yang sama bisa
    // tertukar / ikut terbuang saat ringkasan disimpan — itu bikin model
    // mendadak lupa kalimat terakhir. Kolom ini menghitung pesan tersimpan
    // yang sudah masuk ringkasan.
    alter_if_missing(
        &conn,
        "ALTER TABLE sessions ADD COLUMN summary_count INTEGER NOT NULL DEFAULT 0",
    )?;
    // Workspace per sesi. Kosong = sesi memakai workspace global (perilaku
    // lama), jadi database yang sudah ada tetap jalan tanpa migrasi data.
    alter_if_missing(
        &conn,
        "ALTER TABLE sessions ADD COLUMN workspace TEXT NOT NULL DEFAULT ''",
    )?;
    // Kolom reply_to untuk fitur reply seperti WhatsApp
    alter_if_missing(
        &conn,
        "ALTER TABLE messages ADD COLUMN reply_to TEXT DEFAULT NULL",
    )?;
    // Token yang dipakai provider untuk menghasilkan pesan ini. Pesan lama
    // bernilai 0 = "tidak diketahui", bukan "gratis": UI menyembunyikan
    // angkanya kalau 0 supaya riwayat lama tidak menampilkan "0 token".
    alter_if_missing(
        &conn,
        "ALTER TABLE messages ADD COLUMN tokens INTEGER NOT NULL DEFAULT 0",
    )?;
    // Kegagalan memasang koneksi (race dua init pertama) dipropagasi, bukan
    // dibuang: pemanggil harus tahu koneksi yang dipakai bukan miliknya.
    // Panggilan berulang yang normal sudah ditangani early-return di atas.
    DB.set(Mutex::new(conn))
        .map_err(|_| "Database sudah diinisialisasi koneksi lain".to_string())?;
    Ok(())
}

/// Jalankan satu ALTER migrasi: sukses, atau sudah ada kolomnya
/// ("duplicate column" dari SQLite) dianggap sukses; semua error lain
/// dipropagasi sebagai kegagalan init.
fn alter_if_missing(conn: &Connection, sql: &str) -> Result<(), String> {
    match conn.execute(sql, []) {
        Ok(_) => Ok(()),
        Err(e) if e.to_string().to_lowercase().contains("duplicate column") => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Apakah database sudah terbuka.
///
/// UI memakai ini untuk membedakan dua hal yang tampak sama: "belum siap"
/// (unit test UI berjalan tanpa database, jadi **tidak** ada yang perlu
/// dilaporkan) dan "gagal menyimpan" (database ada, penyimpanan gagal — itu
/// harus terlihat oleh pengguna).
pub fn available() -> bool {
    DB.get().is_some()
}

/// Jalankan [f] dengan koneksi. Error kalau [init] belum dipanggil.
pub fn with<T>(f: impl FnOnce(&Connection) -> Result<T, String>) -> Result<T, String> {
    let cell = DB
        .get()
        .ok_or_else(|| "Database belum diinisialisasi".to_string())?;
    let conn = cell.lock().map_err(|e| e.to_string())?;
    f(&conn)
}

pub fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS sessions (
    id          TEXT PRIMARY KEY,
    title       TEXT NOT NULL,
    provider_id TEXT,
    model       TEXT,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    summary       TEXT NOT NULL DEFAULT '',
    summary_upto  INTEGER NOT NULL DEFAULT 0,
    summary_count INTEGER NOT NULL DEFAULT 0,
    workspace     TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS messages (
    id         TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    role       TEXT NOT NULL,
    content    TEXT NOT NULL,
    attachments TEXT NOT NULL DEFAULT '[]',
    created_at INTEGER NOT NULL,
    reply_to   TEXT DEFAULT NULL,
    tokens     INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id, created_at);

CREATE TABLE IF NOT EXISTS providers (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    kind       TEXT NOT NULL,
    base_url   TEXT NOT NULL,
    api_key    TEXT NOT NULL,
    model      TEXT NOT NULL,
    models     TEXT NOT NULL DEFAULT '[]',
    is_default INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS terminal_history (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    command    TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS provider_stats (
    provider_id TEXT PRIMARY KEY,
    total_tokens INTEGER NOT NULL DEFAULT 0,
    total_requests INTEGER NOT NULL DEFAULT 0,
    last_used_at INTEGER,
    FOREIGN KEY (provider_id) REFERENCES providers(id) ON DELETE CASCADE
);
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// Diskriminasi migrasi diuji langsung pada koneksi in-memory: init
    /// global (OnceLock) tidak bisa dijalankan dua kali dalam satu proses,
    /// jadi seam inilah yang membuktikan toleransi "duplicate column"
    /// tanpa menyentuh DB global.
    #[test]
    fn alter_if_missing_toleransi_duplicate_dan_error_lain_dipropagasi() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute("CREATE TABLE t (id TEXT)", []).unwrap();
        alter_if_missing(&conn, "ALTER TABLE t ADD COLUMN c TEXT").unwrap();
        // Kolom sudah ada: duplicate column ditoleransi (idempoten).
        alter_if_missing(&conn, "ALTER TABLE t ADD COLUMN c TEXT").unwrap();
        // Error lain (tabel tidak ada) harus dipropagasi, bukan ditelan.
        let err = alter_if_missing(&conn, "ALTER TABLE tidak_ada ADD COLUMN c TEXT")
            .expect_err("error selain duplicate harus Err");
        assert!(!err.is_empty());
    }
}

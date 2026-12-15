//! Sesi chat + pesan.
//!
//! Sesi menyimpan provider & model yang dipakai saat itu, sehingga mengganti
//! provider default tidak mengubah riwayat sesi lama.

use crate::db;
use rusqlite::params;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Session {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    /// Root workspace sesi ini. Kosong = sesi lama yang belum punya workspace
    /// sendiri; pemanggil memakai `paths::workspace()` untuk itu.
    ///
    /// Disimpan per sesi, bukan global, supaya dua sesi yang berjalan
    /// bersamaan tidak saling menimpa folder kerja.
    #[serde(default)]
    pub workspace: String,
    /// Jumlah pesan; diisi hanya oleh [list].
    #[serde(default)]
    pub message_count: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Message {
    pub id: String,
    pub session_id: String,
    /// `user` | `assistant` | `system`
    pub role: String,
    pub content: String,
    /// JSON array `[{path, kind}]` — file workspace yang dilampirkan.
    #[serde(default)]
    pub attachments: String,
    pub created_at: i64,
    /// Id pesan yang dibalas (fitur reply seperti WhatsApp).
    ///
    /// `None` = pesan biasa. Disimpan sebagai id, bukan salinan teks, supaya
    /// kutipan selalu mengikuti isi aslinya (dan pesan yang dihapus tidak
    /// meninggalkan teks lama yang menyesatkan).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// Token yang dipakai provider untuk menghasilkan pesan ini.
    ///
    /// 0 = tidak diketahui (pesan lama, atau provider yang tidak mengirim
    /// metadata `usage`). UI menyembunyikannya alih-alih menulis "0 token".
    #[serde(default)]
    pub tokens: i64,
}

/// Semua sesi, terbaru dulu.
pub fn list() -> Result<Vec<Session>, String> {
    db::with(|c| {
        let mut stmt = c
            .prepare(
                "SELECT s.id, s.title, s.provider_id, s.model, s.created_at, s.updated_at,
                        s.workspace,
                        (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id)
                 FROM sessions s ORDER BY s.updated_at DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok(Session {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    provider_id: r.get(2)?,
                    model: r.get(3)?,
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                    workspace: r.get(6)?,
                    message_count: r.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    })
}

/// Satu sesi berdasarkan id.
pub fn get(id: &str) -> Result<Session, String> {
    db::with(|c| {
        c.query_row(
            "SELECT id, title, provider_id, model, created_at, updated_at, workspace
             FROM sessions WHERE id = ?1",
            params![id],
            |r| {
                Ok(Session {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    provider_id: r.get(2)?,
                    model: r.get(3)?,
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                    workspace: r.get(6)?,
                    message_count: 0,
                })
            },
        )
        .map_err(|e| e.to_string())
    })
}

/// Id sesi baru (UUID v4).
///
/// Dipakai UI untuk menamai folder workspace sesi **sebelum** sesi dibuat,
/// sehingga id folder sama dengan id sesi dan tidak perlu kolom tambahan.
pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Buat sesi baru yang memakai workspace global (perilaku lama).
///
/// Dipertahankan untuk pemanggil yang belum memilih folder; UI baru sebaiknya
/// memakai [`create_in`] supaya sesi punya workspace sendiri.
pub fn create(
    title: &str,
    provider_id: Option<&str>,
    model: Option<&str>,
) -> Result<Session, String> {
    create_in(title, provider_id, model, "")
}

/// Buat sesi baru dengan root workspace tertentu.
///
/// [workspace] kosong berarti sesi mengikuti workspace global, sama seperti
/// [`create`]. Path absolut dipakai apa adanya; pemanggil yang bertugas
/// membuat foldernya (UI) supaya kegagalan pembuatan folder terlihat pengguna
/// sebelum sesi tercatat.
pub fn create_in(
    title: &str,
    provider_id: Option<&str>,
    model: Option<&str>,
    workspace: &str,
) -> Result<Session, String> {
    let now = db::now_ms();
    let s = Session {
        id: new_id(),
        title: if title.trim().is_empty() {
            "Sesi baru".to_string()
        } else {
            title.trim().to_string()
        },
        provider_id: provider_id.map(|v| v.to_string()),
        model: model.map(|v| v.to_string()),
        created_at: now,
        updated_at: now,
        workspace: workspace.trim().to_string(),
        message_count: 0,
    };
    db::with(|c| {
        c.execute(
            "INSERT INTO sessions (id, title, provider_id, model, created_at, updated_at, workspace)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                s.id,
                s.title,
                s.provider_id,
                s.model,
                s.created_at,
                s.updated_at,
                s.workspace
            ],
        )
        .map_err(|e| e.to_string())
    })?;
    Ok(s)
}

/// Pindahkan sesi ke root workspace lain (dipakai saat pengguna mengganti
/// folder kerja sesi yang sedang dibuka).
pub fn set_workspace(session_id: &str, workspace: &str) -> Result<(), String> {
    db::with(|c| {
        c.execute(
            "UPDATE sessions SET workspace = ?2, updated_at = ?3 WHERE id = ?1",
            params![session_id, workspace.trim(), db::now_ms()],
        )
        .map_err(|e| e.to_string())
        .and_then(|n| {
            if n == 0 {
                Err("Sesi tidak ditemukan".into())
            } else {
                Ok(())
            }
        })
    })
}

pub fn rename(id: &str, title: &str) -> Result<(), String> {
    db::with(|c| {
        c.execute(
            "UPDATE sessions SET title = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, title.trim(), db::now_ms()],
        )
        .map_err(|e| e.to_string())
        .and_then(|n| {
            if n == 0 {
                Err("Sesi tidak ditemukan".into())
            } else {
                Ok(())
            }
        })
    })
}

pub fn delete(id: &str) -> Result<(), String> {
    // Urutan lifecycle (C-I3): batalkan turn yang sedang jalan DULU, lalu
    // bangunkan waiter persetujuan/pertanyaan sesi ini. Sub agent berbagi
    // flag induk, jadi `request_cancel` induk juga menghentikan mereka;
    // waiter sub agent tertag sesi izin induk (atau, untuk tag id sub
    // sintetis, dicocokkan lewat akar `":sub"`) sehingga ikut terbangun.
    crate::agent::request_cancel(id);
    crate::ui::cancel_session_waiters(id);
    // Izin shell/berkas milik sesi ini tidak boleh hidup lebih lama dari
    // sesinya. Id sesi berupa UUID sehingga tidak akan dipakai ulang, tapi
    // membiarkan entri izin menumpuk hanya membuang memori dan membuat
    // pemeriksaan `has` melihat data yang sudah tidak relevan. Revoke tidak
    // berinteraksi dengan turn yang berjalan (hanya mengosongkan registry
    // izin), jadi posisinya dipertahankan sebelum DELETE DB, setelah cancel.
    crate::sandbox::revoke_session(id);
    // Kedua DELETE dalam satu transaksi: kegagalan di tengah tidak boleh
    // meninggalkan sesi hidup berkosong pesan sementara pemanggil melihat Err.
    let result = db::with(|c| {
        let tx = c.unchecked_transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM messages WHERE session_id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM sessions WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    });
    // `forget_chat_cancel` SENGAJA setelah tx, tanpa syarat (sukses/gagal):
    // selama entri cancel masih ada (flag hidup atau tombstone `true`),
    // run mana pun yang mendaftar di celah ini mengadopsi flag batal itu
    // dan keluar batal — tidak ada jendela lolos dengan flag segar `false`.
    // Setelah tx GAGAL, sesi masih ada dan forget hanya membersihkan entri
    // batal itu; run berikutnya mendaftar flag segar (benar, karena hapus
    // gagal). Setelah tx SUKSES, baris sudah hilang dan persist-guard/FK
    // adalah pengaman tambahan. Run lama yang memegang `Arc` lokalnya
    // melihat `true` dan guard drop-nya hanya menghapus entri bila map
    // masih memegang Arc yang sama (`ptr_eq`), jadi drop itu no-op aman.
    crate::agent::forget_chat_cancel(id);
    result
}

/// Pesan satu sesi, terlama dulu.
pub fn messages(session_id: &str) -> Result<Vec<Message>, String> {
    db::with(|c| {
        let mut stmt = c
            .prepare(
                "SELECT id, session_id, role, content, attachments, created_at, reply_to, tokens
                 FROM messages WHERE session_id = ?1 ORDER BY created_at ASC, rowid ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![session_id], |r| {
                Ok(Message {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    role: r.get(2)?,
                    content: r.get(3)?,
                    attachments: r.get(4)?,
                    created_at: r.get(5)?,
                    reply_to: r.get(6)?,
                    tokens: r.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    })
}

pub fn add_message(
    session_id: &str,
    role: &str,
    content: &str,
    attachments: &str,
) -> Result<Message, String> {
    add_message_reply(session_id, role, content, attachments, None)
}

/// Satu pesan berdasarkan id, atau `None` kalau sudah tidak ada (mis. pesan
/// lama yang dihapus). Dipakai UI untuk menampilkan kutipan reply.
pub fn message(id: &str) -> Result<Option<Message>, String> {
    db::with(|c| {
        let mut stmt = c
            .prepare(
                "SELECT id, session_id, role, content, attachments, created_at, reply_to, tokens
                 FROM messages WHERE id = ?1",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map(params![id], |r| {
                Ok(Message {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    role: r.get(2)?,
                    content: r.get(3)?,
                    attachments: r.get(4)?,
                    created_at: r.get(5)?,
                    reply_to: r.get(6)?,
                    tokens: r.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(m) => m.map(Some).map_err(|e| e.to_string()),
            None => Ok(None),
        }
    })
}

/// Sama seperti [`add_message`], tetapi menyimpan id pesan yang dibalas.
///
/// Dipisah (bukan menambah parameter di `add_message`) supaya pemanggil lama
/// — desktop, sub agent, dan JNI versi lama — tetap berjalan tanpa perubahan.
pub fn add_message_reply(
    session_id: &str,
    role: &str,
    content: &str,
    attachments: &str,
    reply_to: Option<&str>,
) -> Result<Message, String> {
    add_message_full(session_id, role, content, attachments, reply_to, 0)
}

/// Semua kolom pesan sekaligus: balasan + jumlah token yang dipakai.
///
/// Dipisah lagi (bukan menambah parameter di `add_message_reply`) dengan
/// alasan yang sama: JNI versi lama dan sub agent tidak mengirim token, dan
/// memaksa mereka mengisi angka palsu justru menampilkan statistik bohong.
pub fn add_message_full(
    session_id: &str,
    role: &str,
    content: &str,
    attachments: &str,
    reply_to: Option<&str>,
    tokens: i64,
) -> Result<Message, String> {
    let m = Message {
        id: uuid::Uuid::new_v4().to_string(),
        session_id: session_id.to_string(),
        role: role.to_string(),
        content: content.to_string(),
        attachments: if attachments.is_empty() {
            "[]".into()
        } else {
            attachments.to_string()
        },
        created_at: db::now_ms(),
        reply_to: reply_to
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
        tokens: tokens.max(0),
    };
    // INSERT + UPDATE sesi dalam satu transaksi: kalau UPDATE gagal,
    // INSERT ikut rollback, jadi Err dari fungsi ini benar-benar berarti
    // "tidak tersimpan" (pemanggil yang mengulang kirim tidak membuat pesan
    // duplikat dari kegagalan semu). Dengan FK menyala, insert ke sesi yang
    // sudah tidak ada juga Err langsung di sini, bukan orphan.
    db::with(|c| {
        let tx = c.unchecked_transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO messages (id, session_id, role, content, attachments, created_at, reply_to, tokens)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                m.id,
                m.session_id,
                m.role,
                m.content,
                m.attachments,
                m.created_at,
                m.reply_to,
                m.tokens
            ],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
            params![session_id, m.created_at],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    })?;
    Ok(m)
}

/// Perbarui konten + token pesan yang sudah ada (streaming live: baris
/// assistant placeholder dibuat saat delta teks pertama, kontennya di-update
/// berkala selama turn berjalan, dan token final ditulis pada update
/// terminal). `tokens` dijepit >= 0 seperti `add_message_full`; update
/// berkala selama streaming mengisi 0 karena total token baru diketahui di
/// akhir turn. Kalau pesan tidak ditemukan, hasilkan error.
pub fn update_message_content(message_id: &str, content: &str, tokens: i64) -> Result<(), String> {
    db::with(|c| {
        c.execute(
            "UPDATE messages SET content = ?2, tokens = ?3 WHERE id = ?1",
            params![message_id, content, tokens.max(0)],
        )
        .map_err(|e| e.to_string())
        .and_then(|n| {
            if n == 0 {
                Err("Pesan tidak ditemukan".into())
            } else {
                Ok(())
            }
        })
    })
}

/// Hapus satu pesan (dipakai membatalkan pesan assistant yang dibuat saat
/// stream tapi gagal di tengah dan belum sempat tersimpan utuh).
pub fn delete_message(message_id: &str) -> Result<(), String> {
    db::with(|c| {
        c.execute("DELETE FROM messages WHERE id = ?1", params![message_id])
            .map_err(|e| e.to_string())
            .and_then(|n| {
                if n == 0 {
                    Err("Pesan tidak ditemukan".into())
                } else {
                    Ok(())
                }
            })
    })
}

/// Ubah judul sesi otomatis dari pesan user pertama (dipotong 60 karakter).
pub fn autotitle(session_id: &str, text: &str) -> Result<(), String> {
    let title: String = text
        .trim()
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(60)
        .collect();
    if title.is_empty() {
        return Ok(());
    }
    db::with(|c| {
        c.execute(
            "UPDATE sessions SET title = ?2 WHERE id = ?1 AND (title = 'Sesi baru' OR title = '')",
            params![session_id, title],
        )
        .map_err(|e| e.to_string())
        .map(|_| ())
    })
}

/// Ganti provider/model yang dipakai sesi (dipilih dari dropdown di chat).
pub fn set_model(session_id: &str, provider_id: &str, model: &str) -> Result<(), String> {
    db::with(|c| {
        c.execute(
            "UPDATE sessions SET provider_id = ?2, model = ?3, updated_at = ?4 WHERE id = ?1",
            params![
                session_id,
                if provider_id.trim().is_empty() {
                    None
                } else {
                    Some(provider_id)
                },
                if model.trim().is_empty() {
                    None
                } else {
                    Some(model)
                },
                db::now_ms()
            ],
        )
        .map_err(|e| e.to_string())
        .and_then(|n| {
            if n == 0 {
                Err("Sesi tidak ditemukan".into())
            } else {
                Ok(())
            }
        })
    })
}

// ------------------------------------------------------- ringkasan konteks

/// Ringkasan percakapan yang tersimpan + batas pesan yang sudah diringkas.
///
/// `upto` (ms epoch) dipertahankan untuk kompatibilitas, tapi penentu utamanya
/// `count`: jumlah pesan tersimpan paling awal yang sudah masuk ringkasan.
/// Urutan dipakai karena `created_at` punya resolusi milidetik — dua pesan
/// dalam ms yang sama tidak bisa dibedakan hanya dari waktunya.
pub fn memory(session_id: &str) -> Result<(String, i64, i64), String> {
    db::with(|c| {
        c.query_row(
            "SELECT summary, summary_upto, summary_count FROM sessions WHERE id = ?1",
            params![session_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .map_err(|e| e.to_string())
    })
}

/// Simpan ringkasan baru. `count` = jumlah pesan tersimpan paling awal yang
/// sudah diringkas; `upto` hanya penanda waktu untuk diagnostik/DB lama.
pub fn set_memory(session_id: &str, summary: &str, upto: i64, count: i64) -> Result<(), String> {
    db::with(|c| {
        c.execute(
            "UPDATE sessions SET summary = ?2, summary_upto = ?3, summary_count = ?4
             WHERE id = ?1",
            params![session_id, summary, upto, count],
        )
        .map_err(|e| e.to_string())
        .map(|_| ())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Database uji bersama + kunci, supaya test tidak saling menimpa.
    ///
    /// `db::init` hanya berlaku sekali per proses, jadi semua test di sini
    /// memakai database yang sama dan membersihkan barisnya sendiri.
    fn db_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("arka-session-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        db::init(&dir.join("session.db").to_string_lossy()).unwrap();
        db::with(|c| {
            c.execute("DELETE FROM sessions", [])
                .map_err(|e| e.to_string())
                .map(|_| ())
        })
        .unwrap();
        guard
    }

    #[test]
    fn sesi_menyimpan_workspace_sendiri() {
        let _g = db_guard();
        let s = create_in("Satu", None, None, "/tmp/ws-satu").unwrap();
        assert_eq!(s.workspace, "/tmp/ws-satu");

        // Dibaca ulang dari database, bukan hanya dari nilai balik `create`.
        let lagi = get(&s.id).unwrap();
        assert_eq!(lagi.workspace, "/tmp/ws-satu");

        // Dan muncul di daftar, yang dipakai UI untuk memilih workspace bersama.
        let daftar = list().unwrap();
        assert_eq!(daftar[0].workspace, "/tmp/ws-satu");
    }

    #[test]
    fn sesi_tanpa_workspace_tetap_kosong() {
        let _g = db_guard();
        // Sesi lama (atau pemanggil yang belum memilih folder) harus tetap
        // bisa dibuat tanpa workspace; pemanggil memakai workspace global.
        let s = create("Dua", None, None).unwrap();
        assert_eq!(s.workspace, "");
        assert_eq!(get(&s.id).unwrap().workspace, "");
    }

    #[test]
    fn workspace_sesi_bisa_diganti() {
        let _g = db_guard();
        let s = create_in("Tiga", None, None, "/tmp/ws-lama").unwrap();
        set_workspace(&s.id, "/tmp/ws-baru").unwrap();
        assert_eq!(get(&s.id).unwrap().workspace, "/tmp/ws-baru");
    }

    #[test]
    fn delete_menghapus_pesan_dan_sesi_dalam_satu_jalan() {
        let _g = db_guard();
        let s = create("Hapus", None, None).unwrap();
        add_message_full(&s.id, "user", "halo", "[]", None, 0).unwrap();
        add_message_full(&s.id, "assistant", "hai", "[]", None, 3).unwrap();
        assert_eq!(messages(&s.id).unwrap().len(), 2);

        delete(&s.id).unwrap();

        assert!(get(&s.id).is_err(), "sesi terhapus harus tidak terbaca");
        assert!(
            messages(&s.id).unwrap().is_empty(),
            "pesan sesi terhapus harus hilang bersama sesinya"
        );
        assert!(!list().unwrap().iter().any(|x| x.id == s.id));
    }

    #[test]
    fn tambah_pesan_ke_sesi_hilang_ditolak_fk() {
        let _g = db_guard();
        // FK menyala (PRAGMA di db::init): insert ke sesi yang tidak ada
        // adalah Err, bukan orphan.
        let err = add_message_full("sesi-bogus-t3b", "assistant", "yatim", "[]", None, 0)
            .expect_err("insert ke sesi hilang harus Err");
        assert!(!err.is_empty());
        assert!(
            messages("sesi-bogus-t3b").unwrap().is_empty(),
            "tidak boleh ada orphan dari insert yang gagal"
        );
    }

    #[test]
    fn update_message_content_mengubah_konten_dan_token_lalu_delete_menghapus() {
        // Round-trip placeholder streaming (C-M10): insert parsial (tokens 0)
        // → update berkala/terminal (konten + token final) → delete.
        let _g = db_guard();
        let s = create("Streaming", None, None).unwrap();
        let m = add_message_full(&s.id, "assistant", "parsial", "[]", None, 0).unwrap();
        assert_eq!(m.tokens, 0);

        update_message_content(&m.id, "jawaban lengkap", 42).unwrap();
        let after = messages(&s.id).unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].content, "jawaban lengkap");
        assert_eq!(after[0].tokens, 42);

        // Token negatif dijepit ke 0 seperti add_message_full.
        update_message_content(&m.id, "lagi", -5).unwrap();
        assert_eq!(messages(&s.id).unwrap()[0].tokens, 0);

        delete_message(&m.id).unwrap();
        assert!(messages(&s.id).unwrap().is_empty(), "baris terhapus harus hilang");

        // Kontrak lama dipertahankan: id yang tak ada = Err.
        assert!(update_message_content(&m.id, "x", 1).is_err());
        assert!(delete_message(&m.id).is_err());
    }

    #[test]
    fn dua_sesi_punya_workspace_berbeda() {
        let _g = db_guard();
        let a = create_in("A", None, None, "/tmp/ws-a").unwrap();
        let b = create_in("B", None, None, "/tmp/ws-b").unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(get(&a.id).unwrap().workspace, "/tmp/ws-a");
        assert_eq!(get(&b.id).unwrap().workspace, "/tmp/ws-b");
    }
}

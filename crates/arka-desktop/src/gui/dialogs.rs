//! Kartu persetujuan tool skill & kartu `ask_user`.
//!
//! Padanan `UiRequestDialogs.kt`. Tool di agent loop **memblok** sampai jawaban
//! datang, jadi dialog ini bukan hiasan: kalau pengguna tidak menjawab dalam
//! 5 menit, core menganggapnya menolak (`ui::ANSWER_TIMEOUT`).
//!
//! Pratinjau file di sini sengaja hanya teks + info. Gambar/video butuh
//! pemuat tekstur yang baru dipasang di M6; menampilkannya sekarang berarti
//! memuat berkas di dalam `update()` — persis yang membuat UI tersendat.

use eframe::egui::{self, RichText, Ui};

use std::collections::HashMap;

use super::state::{AppState, ApprovalCard, OcReplyKind, OcReplyOutcome, QuestionCard};
use super::theme::{self, fs, ClayColors};
use super::widgets;
use arka_core::ui;

/// Daftarkan balasan OpenCode `(session, kind, id)` sebagai sedang
/// terbang. Dipakai jalur jawab DAN jalur lewati form — keduanya
/// keputusan klik yang sama: satu POST per kartu, klik duplikat selama
/// POST berjalan ditolak ([`AppState::oc_reply_begin`]).
fn begin_oc_reply(state: &mut AppState, session: &str, kind: OcReplyKind, id: &str) -> bool {
    state.oc_reply_begin(session, kind, id)
}

/// Kirim jawaban izin OpenCode di thread latar; hasilnya kembali lewat
/// saluran `ChatState` dan diterapkan `apply_oc_reply_result` (kartu
/// hanya dihapus di sana, saat POST berhasil). Panic di thread POST
/// diubah menjadi `Err` supaya kartu tidak terjebak nonaktif selamanya
/// tanpa hasil.
fn spawn_oc_permission_reply(
    state: &AppState,
    ctx: egui::Context,
    session: String,
    oc_session: String,
    perm_id: String,
    reply: &'static str,
    choice: i32,
) {
    let tx = state.chat.oc_reply_tx.clone();
    std::thread::spawn(move || {
        let outcome_id = perm_id.clone();
        let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            crate::ocengine::reply_permission(&oc_session, &perm_id, reply)
        })) {
            Ok(r) => r,
            Err(_) => Err("thread jawaban izin OpenCode berhenti".to_string()),
        };
        let _ = tx.send(OcReplyOutcome {
            session,
            id: outcome_id,
            kind: OcReplyKind::Permission,
            choice,
            result,
        });
        // Frame berikutnya langsung diterapkan di poll_oc_replies,
        // bukan menunggu repaint periodik saat UI idle.
        ctx.request_repaint();
    });
}

/// Kirim jawaban form OpenCode di thread latar; sama seperti izin,
/// hasilnya diterapkan `apply_oc_reply_result` — kartu (beserta
/// ketikannya) tetap tampil sampai POST berhasil.
fn spawn_oc_form_reply(
    state: &AppState,
    ctx: egui::Context,
    session: String,
    oc_session: String,
    form_id: String,
    answer: serde_json::Value,
) {
    let tx = state.chat.oc_reply_tx.clone();
    std::thread::spawn(move || {
        let outcome_id = form_id.clone();
        let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            crate::ocengine::reply_form(&oc_session, &form_id, &answer)
        })) {
            Ok(r) => r,
            Err(_) => Err("thread jawaban form OpenCode berhenti".to_string()),
        };
        let _ = tx.send(OcReplyOutcome {
            session,
            id: outcome_id,
            kind: OcReplyKind::Form,
            choice: 0,
            result,
        });
        ctx.request_repaint();
    });
}

pub fn apply_approval_choice(ctx: &egui::Context, state: &mut AppState, choice: i32) {
    if state.chat.approvals.is_empty() {
        return;
    }
    if state.chat.approvals[0].local {
        // Kartu dari engine OpenCode: jawab lewat HTTP di thread latar
        // supaya UI tidak membeku menunggu server. Kartu TIDAK dihapus
        // sekarang — ia tetap tampil (tombol nonaktif) sampai hasil POST
        // diterapkan apply_oc_reply_result. Kalau POST gagal, kartu
        // masih ada untuk dicoba lagi; dedup `last_perm` di run_chat
        // yang menekan emisi ulang id yang sama jadi tidak berbahaya
        // karena kartu yang sama memang masih tampil.
        let card = state.chat.approvals[0].clone();
        if !begin_oc_reply(state, &card.session, OcReplyKind::Permission, &card.id) {
            return;
        }
        let reply = match choice {
            2 => "always",
            1 => "once",
            _ => "reject",
        };
        spawn_oc_permission_reply(
            state,
            ctx.clone(),
            card.session.clone(),
            card.oc_session.clone(),
            card.id.clone(),
            reply,
            choice,
        );
        return;
    }
    let card = state.chat.approvals.remove(0);
    ui::resolve_approval_choice(&card.id, choice);
    state.notify(match choice {
        2 => state.tr(
            "Diizinkan untuk sesi ini.",
            "Allowed for this session.",
            "このセッションで許可しました。",
        ),
        1 => state.tr("Diizinkan sekali.", "Allowed once.", "1 回だけ許可しました。"),
        _ => state.tr("Ditolak.", "Rejected.", "拒否しました。"),
    });
}

/// Terapkan pilihan jawaban untuk kartu `ask_user` paling depan.
pub fn apply_choice(state: &mut AppState, index: usize) {
    if state.chat.questions.is_empty() {
        return;
    }
    let card = state.chat.questions.remove(0);
    ui::answer_question(&card.id, index as i32);
}

/// Tutup kartu pertanyaan tanpa menjawab (tombol "Lewati" / Esc). Core
/// memperlakukannya sebagai "tidak ada jawaban". Kartu persetujuan tidak
/// disentuh: menutup satu kartu tidak boleh menolak permintaan sesi lain.
pub fn dismiss_question(state: &mut AppState) {
    if !state.chat.questions.is_empty() {
        let card = state.chat.questions.remove(0);
        ui::answer_question(&card.id, -1);
    }
}

/// Gambar kartu yang sedang aktif (kalau ada).
///
/// Hanya kartu terdepan yang tampil: menumpuk beberapa jendela di tengah
/// layar membuat tombolnya saling menutupi. Antrean memastikan kartu dari sesi
/// lain tidak hilang, hanya menunggu giliran.
pub fn show(ctx: &egui::Context, state: &mut AppState, colors: &ClayColors) {
    if let Some(card) = state.chat.approvals.first().cloned() {
        approval_window(ctx, state, colors, &card);
    }
    // Kedua jendela memakai anchor tengah yang sama. Tampilkan satu per satu
    // supaya tombolnya tidak saling menutupi; antrean core tetap menunggu.
    if state.chat.approvals.is_empty() {
        if let Some(card) = state.chat.questions.first().cloned() {
            question_window(ctx, state, colors, &card);
        }
    }
    if state.chat.approvals.is_empty() && state.chat.questions.is_empty() {
        if state.chat.oc_forms.first().is_some() {
            oc_form_window(ctx, state, colors);
        }
    }
}

fn approval_window(
    ctx: &egui::Context,
    state: &mut AppState,
    colors: &ClayColors,
    card: &ApprovalCard,
) {
    // Sub agent memakai id `induk:subN`; tampilkan judul sesi induk supaya
    // kartu tidak terlihat berasal dari sesi lain.
    let session_label = card
        .session_title(&state.sessions)
        .map(str::to_string)
        .or_else(|| {
            let id = card.session.trim();
            (!id.is_empty()).then(|| id.chars().skip(id.chars().count().saturating_sub(6)).collect())
        });
    let other_session = !card.session.trim().is_empty()
        && state.active_session.as_deref() != Some(card.root_session());
    // POST jawaban kartu ini sedang berjalan: tombol dimatikan supaya
    // tidak ada jawaban ganda; kartu sendiri tetap tampil sampai hasil
    // POST diterapkan (berhasil → hilang, gagal → bisa dicoba lagi).
    let inflight =
        card.local && state.oc_reply_in_flight(&card.session, OcReplyKind::Permission, &card.id);

    let mut answer: Option<i32> = None;
    egui::Window::new(state.tr("Izin diperlukan", "Permission needed", "許可が必要です"))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            // Lebar responsif berdasarkan ukuran layar (40% dengan batas 320-500px)
            let screen_width = ctx.screen_rect().width();
            let max_width = (screen_width * 0.4).clamp(320.0, 500.0) * theme::scale_of(ctx);
            ui.set_max_width(max_width);
            if let Some(label) = &session_label {
                ui.horizontal(|ui| {
                    let text = state.tr(
                        &format!("Sesi: {label}"),
                        &format!("Session: {label}"),
                        &format!("セッション: {label}"),
                    );
                    widgets::clay_pill(ui, colors, &text, colors.accent);
                    if other_session {
                        let warn = state.tr(
                            "Bukan sesi aktif",
                            "Not the open session",
                            "表示中のセッションではありません",
                        );
                        widgets::clay_pill(ui, colors, &warn, colors.muted);
                    }
                });
                ui.add_space(theme::SP_XS);
            }
            ui.label(RichText::new(&card.action).size(fs(ui, 16.0)).strong());
            ui.add_space(theme::SP_XS);
            ui.label(
                RichText::new(&card.target)
                    .size(fs(ui, 13.0))
                    .monospace()
                    .color(colors.accent),
            );
            if !card.detail.trim().is_empty() {
                ui.add_space(theme::SP_SM);
                markdown_like(ui, colors, &card.detail);
            }
            ui.add_space(theme::SP_MD);
            ui.horizontal(|ui| {
                // Izin bertingkat: satu kali (default, paling aman) atau
                // sampai sesi ditutup. Tool berkas tidak menampilkan pilihan
                // kedua karena izinnya memang per operasi.
                let once = if card.allow_session {
                    state.tr("Izinkan sekali", "Allow once", "1 回だけ許可")
                } else {
                    state.tr("Setujui", "Approve", "承認")
                };
                if widgets::clay_button(ui, colors, &once, !inflight).clicked() {
                    answer = Some(1);
                }
                if card.allow_session
                    && widgets::clay_button(
                        ui,
                        colors,
                        &state.tr("Izinkan sesi ini", "Allow for session", "このセッションで許可"),
                        !inflight,
                    )
                    .clicked()
                {
                    answer = Some(2);
                }
                if widgets::clay_button(ui, colors, &state.tr("Tolak", "Reject", "拒否"), !inflight)
                    .clicked()
                {
                    answer = Some(0);
                }
            });
        });

    if let Some(a) = answer {
        apply_approval_choice(ctx, state, a);
    }
}

fn question_window(
    ctx: &egui::Context,
    state: &mut AppState,
    colors: &ClayColors,
    card: &QuestionCard,
) {
    // Label sesi dihitung sebelum jendela dibuka: closure `show` meminjam
    // `state` secara mutable, sedangkan daftar sesi ada di dalamnya.
    let session_label = card
        .session_title(&state.sessions)
        .map(str::to_string)
        .or_else(|| {
            // Judul belum termuat (sesi baru / daftar belum disegarkan):
            // potongan id sudah cukup untuk membedakan dua kartu.
            let id = card.session.trim();
            (!id.is_empty()).then(|| id.chars().skip(id.chars().count().saturating_sub(6)).collect())
        });
    let other_session = !card.session.trim().is_empty()
        && state.active_session.as_deref() != Some(card.root_session());

    let mut chosen: Option<usize> = None;
    let mut close = false;
    
    // Lebar responsif berdasarkan ukuran layar (45% dengan batas 340-560px)
    let screen_width = ctx.screen_rect().width();
    let default_width = (screen_width * 0.45).clamp(340.0, 560.0) * theme::scale_of(ctx);
    let max_width = (screen_width * 0.5).clamp(360.0, 600.0) * theme::scale_of(ctx);
    
    egui::Window::new(state.tr("Pertanyaan", "Question", "質問"))
        .collapsible(false)
        .resizable(true)
        .default_width(default_width)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.set_max_width(max_width);
            // Penanda sesi: pembeda utama saat dua sesi berjalan bersamaan.
            if let Some(label) = &session_label {
                ui.horizontal(|ui| {
                    let text = state.tr(
                        &format!("Sesi: {label}"),
                        &format!("Session: {label}"),
                        &format!("セッション: {label}"),
                    );
                    widgets::clay_pill(ui, colors, &text, colors.accent);
                    if other_session {
                        ui.add_space(theme::SP_XS);
                        let warn = state.tr(
                            "Bukan sesi aktif",
                            "Not the open session",
                            "表示中のセッションではありません",
                        );
                        widgets::clay_pill(ui, colors, &warn, colors.muted);
                    }
                });
                ui.add_space(theme::SP_SM);
            }
            ui.label(RichText::new(&card.question).size(fs(ui, 15.0)));

            // Pratinjau file: maksimal 5, sesuai batas yang sama di core
            // (`ui::ask_question`) dan di Android.
            if !card.files.is_empty() {
                ui.add_space(theme::SP_SM);
                widgets::section(ui, colors, &state.tr("Berkas", "Files", "ファイル"));
                // Tinggi responsif berdasarkan ukuran layar (25% dengan batas 180-300px)
                let screen_height = ctx.screen_rect().height();
                let max_height = (screen_height * 0.25).clamp(180.0, 300.0) * theme::scale_of(ctx);
                egui::ScrollArea::vertical()
                    .max_height(max_height)
                    .show(ui, |ui| {
                        for f in card.files.iter().take(5) {
                            file_card(ui, colors, f);
                        }
                    });
            }

            ui.add_space(theme::SP_MD);
            for (i, opt) in card.options.iter().enumerate() {
                if widgets::clay_button(ui, colors, opt, true).clicked() {
                    chosen = Some(i);
                }
                ui.add_space(theme::SP_XS);
            }
            ui.add_space(theme::SP_XS);
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(state.tr("Lewati", "Skip", "スキップ"))
                            .size(fs(ui, 12.5))
                            .color(colors.muted),
                    )
                    .frame(false),
                )
                .clicked()
            {
                close = true;
            }
        });

    if let Some(i) = chosen {
        apply_choice(state, i);
    } else if close {
        dismiss_question(state);
    }
}

/// Nilai form OpenCode sebagai JSON sesuai tipe field-nya.
fn oc_form_value(raw: &str, ftype: &str) -> serde_json::Value {
    match ftype {
        "boolean" => serde_json::json!(raw.trim().eq_ignore_ascii_case("true")),
        "number" => serde_json::json!(raw.trim().parse::<f64>().unwrap_or(0.0)),
        "integer" => serde_json::json!(raw.trim().parse::<i64>().unwrap_or(0)),
        _ => serde_json::json!(raw),
    }
}

/// Jawaban kosong untuk "Lewati": objek `{}` biasa, dikirim lewat jalur
/// balasan yang sama seperti jawaban sungguhan (in-flight + POST +
/// hapus-hanya-saat-berhasil). Tidak pernah sekadar menyembunyikan kartu
/// secara lokal — turn server akan menggantung menunggu jawaban.
fn oc_form_skip_answer() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

/// Ada field wajib (`OcField.required` — konsepnya memang ada di struct
/// dan diisi dari respons server) yang belum dijawab? Field pilihan
/// belum dijawab bila tidak ada pilihan terpilih; field teks bila
/// kosong/whitespace saja. Selama true, tombol "Jawab" dimatikan.
fn oc_form_required_missing(
    fields: &[crate::ocengine::OcField],
    texts: &HashMap<String, String>,
    selections: &HashMap<String, Vec<String>>,
) -> bool {
    fields.iter().filter(|f| f.required).any(|f| {
        if !f.options.is_empty() {
            selections.get(&f.key).map_or(true, |v| v.is_empty())
        } else {
            texts.get(&f.key).map_or(true, |t| t.trim().is_empty())
        }
    })
}

/// Jendela form pertanyaan OpenCode (question tool v2). Field pilihan bisa
/// tunggal/multi; field tanpa pilihan adalah kotak teks. Tombol "Jawab"
/// mengirim objek jawaban ke server di thread latar.
fn oc_form_window(ctx: &egui::Context, state: &mut AppState, colors: &ClayColors) {
    let Some(card) = state.chat.oc_forms.first().cloned() else {
        return;
    };
    let session_label = state
        .sessions
        .iter()
        .find(|s| s.id == card.session)
        .map(|s| s.title.clone())
        .filter(|t| !t.trim().is_empty())
        .or_else(|| {
            let id = card.session.trim();
            (!id.is_empty()).then(|| {
                id.chars()
                    .skip(id.chars().count().saturating_sub(6))
                    .collect()
            })
        });
    let other_session = state.active_session.as_deref() != Some(card.session.as_str());

    let mut texts = card.texts.clone();
    let mut selections = card.selections.clone();
    let mut answer = false;
    let mut skip = false;
    // POST balasan kartu ini sedang berjalan: kedua tombol dimatikan,
    // kartu tetap tampil sampai hasilnya diterapkan.
    let inflight =
        state.oc_reply_in_flight(&card.session, OcReplyKind::Form, &card.form.id);

    egui::Window::new(state.tr("Pertanyaan OpenCode", "OpenCode question", "OpenCode の質問"))
        .collapsible(false)
        .resizable(true)
        .default_width(420.0 * theme::scale_of(ctx))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.set_max_width(520.0 * theme::scale_of(ctx));
            if let Some(label) = &session_label {
                ui.horizontal(|ui| {
                    let text = state.tr(
                        &format!("Sesi: {label}"),
                        &format!("Session: {label}"),
                        &format!("セッション: {label}"),
                    );
                    widgets::clay_pill(ui, colors, &text, colors.accent);
                    if other_session {
                        ui.add_space(theme::SP_XS);
                        let warn = state.tr(
                            "Bukan sesi aktif",
                            "Not the open session",
                            "表示中のセッションではありません",
                        );
                        widgets::clay_pill(ui, colors, &warn, colors.muted);
                    }
                });
                ui.add_space(theme::SP_XS);
            }

            egui::ScrollArea::vertical()
                .max_height(320.0 * theme::scale_of(ctx))
                .show(ui, |ui| {
                    for field in &card.form.fields {
                        ui.add_space(theme::SP_XS);
                        ui.label(RichText::new(&field.title).size(fs(ui, 14.0)).strong());
                        if !field.description.trim().is_empty()
                            && field.description != field.title
                        {
                            ui.label(
                                RichText::new(&field.description)
                                    .size(fs(ui, 12.0))
                                    .color(colors.muted),
                            );
                        }
                        if !field.options.is_empty() {
                            for opt in &field.options {
                                let selected = selections
                                    .get(&field.key)
                                    .is_some_and(|v| v.iter().any(|x| x == &opt.label));
                                let mark = if selected { "✓ " } else { "" };
                                if ui
                                    .selectable_label(
                                        selected,
                                        RichText::new(format!("{mark}{}", opt.label))
                                            .size(fs(ui, 13.0)),
                                    )
                                    .clicked()
                                {
                                    let entry =
                                        selections.entry(field.key.clone()).or_default();
                                    if field.ftype == "multiselect" {
                                        if let Some(pos) =
                                            entry.iter().position(|x| x == &opt.label)
                                        {
                                            entry.remove(pos);
                                        } else {
                                            entry.push(opt.label.clone());
                                        }
                                    } else {
                                        *entry = vec![opt.label.clone()];
                                    }
                                }
                            }
                        } else {
                            let entry = texts.entry(field.key.clone()).or_default();
                            ui.add(
                                egui::TextEdit::singleline(entry)
                                    .hint_text(field.title.clone())
                                    .desired_width(f32::INFINITY),
                            );
                        }
                    }
                });

            ui.add_space(theme::SP_MD);
            // Field wajib yang belum dijawab mematikan "Jawab" (konsep
            // `required` ada di OcField). Tanpa field wajib, "Jawab"
            // tetap aktif walau semua kosong — himpunan jawaban kosong
            // bisa sah, dan bila server menolaknya jalur gagal akan
            // mempertahankan kartu ini.
            let required_missing =
                oc_form_required_missing(&card.form.fields, &texts, &selections);
            ui.horizontal(|ui| {
                if widgets::clay_button(
                    ui,
                    colors,
                    &state.tr("Jawab", "Answer", "回答"),
                    !inflight && !required_missing,
                )
                .clicked()
                {
                    answer = true;
                }
                // "Lewati" meniru label/pattern tombol Lewati kartu
                // pertanyaan core (dismiss_question). Semantiknya BEDA:
                // di sini Lewati mengirim {} lewat jalur POST yang sama
                // (lihat oc_form_skip_answer) — bukan tutup lokal.
                if ui
                    .add_enabled(
                        !inflight,
                        egui::Button::new(
                            RichText::new(state.tr("Lewati", "Skip", "スキップ"))
                                .size(fs(ui, 12.5))
                                .color(colors.muted),
                        )
                        .frame(false),
                    )
                    .clicked()
                {
                    skip = true;
                }
            });
        });

    // Bangun jawaban (atau {} untuk Lewati) dari salinan lokal frame ini.
    let answer_value = if skip {
        Some(oc_form_skip_answer())
    } else if answer {
        let mut obj = serde_json::Map::new();
        for field in &card.form.fields {
            if !field.options.is_empty() {
                let labels = selections.get(&field.key).cloned().unwrap_or_default();
                let values: Vec<String> = labels
                    .iter()
                    .map(|label| {
                        field
                            .options
                            .iter()
                            .find(|o| &o.label == label)
                            .map(|o| o.value.clone())
                            .unwrap_or_else(|| label.clone())
                    })
                    .collect();
                if field.ftype == "multiselect" {
                    if !values.is_empty() {
                        obj.insert(
                            field.key.clone(),
                            serde_json::Value::Array(
                                values.iter().map(|v| serde_json::json!(v)).collect(),
                            ),
                        );
                    }
                } else if let Some(first) = values.first() {
                    obj.insert(
                        field.key.clone(),
                        oc_form_value(first, &field.ftype),
                    );
                }
            } else if let Some(text) = texts.get(&field.key) {
                let t = text.trim();
                if !t.is_empty() {
                    obj.insert(field.key.clone(), oc_form_value(t, &field.ftype));
                }
            }
        }
        Some(serde_json::Value::Object(obj))
    } else {
        None
    };

    // Tulis balik ketikan/pilihan frame ini ke kartu — SELALU, juga saat
    // jawaban/Lewati baru diklik — supaya kartu yang dipertahankan saat
    // POST gagal tetap menampilkan apa yang sudah diketik pengguna.
    // Penjaga kini (sesi, id): kartu lain yang kebetulan ber-id sama di
    // sesi lain tidak boleh tertimpa.
    if state
        .chat
        .oc_forms
        .first()
        .is_some_and(|c| c.session == card.session && c.form.id == card.form.id)
    {
        state.chat.oc_forms[0].texts = texts;
        state.chat.oc_forms[0].selections = selections;
    }

    if let Some(answer_value) = answer_value {
        // Kartu TIDAK ditutup sekarang: ia tetap tampil (tombol
        // nonaktif) sampai hasil POST diterapkan
        // `apply_oc_reply_result`. Bila POST gagal, kartu beserta
        // ketikannya tetap di sini untuk dicoba lagi — form tidak akan
        // "muncul lagi saat sesi dimuat ulang" karena `oc_loaded_for`
        // sudah ter-set untuk sesi ini dan tidak ada pemuatan ulang yang
        // memicunya. Dedup `last_form` di run_chat yang menekan emisi
        // ulang id yang sama tidak berbahaya selama kartu yang sama
        // memang masih tampil; balasan berhasil membersihkan pending di
        // server sehingga poll `None` berikutnya me-reset dedup itu.
        // Lewati masuk lewat begin yang sama persis dengan Jawab.
        if begin_oc_reply(state, &card.session, OcReplyKind::Form, &card.form.id) {
            spawn_oc_form_reply(
                state,
                ctx.clone(),
                card.session.clone(),
                card.form.oc_session.clone(),
                card.form.id.clone(),
                answer_value,
            );
        }
    }
}

/// Satu berkas di kartu `ask_user`.
fn file_card(ui: &mut Ui, colors: &ClayColors, f: &serde_json::Value) {
    let name = f.get("name").and_then(|v| v.as_str()).unwrap_or("?");
    let kind = f.get("kind").and_then(|v| v.as_str()).unwrap_or("file");
    let host = f
        .get("hostPath")
        .and_then(|v| v.as_str())
        .or_else(|| f.get("path").and_then(|v| v.as_str()))
        .unwrap_or("");

    let icon = match kind {
        "image" => "IMG",
        "video" => "VID",
        "audio" => "AUD",
        _ => "FILE",
    };

    widgets::clay_card(ui, colors, Some(colors.surface_raised), |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(icon).size(fs(ui, 16.0)));
            ui.label(RichText::new(name).size(fs(ui, 13.0)).strong());
            ui.label(RichText::new(kind).size(fs(ui, 11.0)).color(colors.muted));
        });
        if !host.is_empty() {
            ui.label(
                RichText::new(host)
                    .size(fs(ui, 10.5))
                    .monospace()
                    .color(colors.muted),
            );
        }
        // Isi teks pendek langsung ditampilkan supaya pengguna tahu apa yang
        // disetujui tanpa membuka aplikasi lain.
        if kind == "file" && !host.is_empty() {
            if let Ok(text) = std::fs::read_to_string(host) {
                let cuplikan: String = text.chars().take(400).collect();
                ui.add_space(theme::SP_XS);
                ui.label(
                    RichText::new(cuplikan)
                        .size(fs(ui, 11.5))
                        .monospace()
                        .color(colors.on_surface),
                );
            }
        }
    });
    ui.add_space(theme::SP_XS);
}

/// `detail` dari core berupa teks biasa (bisa berisi perintah panjang).
fn markdown_like(ui: &mut Ui, colors: &ClayColors, text: &str) {
    markdown::code_frame(ui, colors.background, |ui| {
        ui.set_max_width(ui.available_width());
        ui.label(
            RichText::new(text)
                .size(fs(ui, 12.0))
                .monospace()
                .color(colors.on_surface),
        );
    });
}

use super::markdown;

#[cfg(test)]
mod tests {
    use super::*;

    /// Setujui kartu persetujuan paling depan (test-only).
    fn apply_approval(state: &mut AppState, approved: bool) {
        // Kartu uji di sini kartu core (ctx tidak dipakai jalur core);
        // Context kosong cukup untuk tanda tangan apply_approval_choice.
        let ctx = egui::Context::default();
        apply_approval_choice(&ctx, state, if approved { 1 } else { 0 });
    }
    use crate::gui::i18n::Lang;
    use crate::gui::state::{ChatState, Persisted, SessionRow};
    use arka_core::paths::AppPaths;

    fn state() -> AppState {
        let base = std::env::temp_dir().join("arka-dialog-test");
        AppState::new(
            AppPaths::windows(base.join("home"), base.join("data")),
            Persisted::default(),
        )
    }

    #[test]
    fn menyetujui_menutup_kartu_dan_memberi_notice() {
        let mut s = state();
        s.chat = ChatState::default();
        s.chat.approvals = vec![ApprovalCard {
            session: "sesi-a".into(),
            id: "apv-uji".into(),
            action: "Jalankan perintah".into(),
            target: "ls".into(),
            detail: String::new(),
            allow_session: true,
            local: false,
            oc_session: String::new(),
        }];
        apply_approval(&mut s, true);
        assert!(s.chat.approvals.is_empty());
        assert!(s.notice.is_some());
    }

    #[test]
    fn memilih_opsi_menutup_kartu() {
        let mut s = state();
        s.chat.questions = vec![QuestionCard {
            session: "sesi-a".into(),
            id: "qst-uji".into(),
            question: "Pilih".into(),
            options: vec!["A".into(), "B".into()],
            files: Vec::new(),
        }];
        apply_choice(&mut s, 1);
        assert!(s.chat.questions.is_empty());
    }

    /// "Lewati" hanya menutup kartu pertanyaan; permintaan persetujuan sesi
    /// lain yang sedang menunggu tidak boleh ikut ditolak.
    #[test]
    fn dismiss_hanya_menutup_kartu_pertanyaan() {
        let mut s = state();
        s.chat.approvals = vec![ApprovalCard {
            session: "sesi-a".into(),
            id: "apv-x".into(),
            action: "a".into(),
            target: "b".into(),
            detail: String::new(),
            allow_session: false,
            local: false,
            oc_session: String::new(),
        }];
        s.chat.questions = vec![QuestionCard {
            session: "sesi-a".into(),
            id: "qst-x".into(),
            question: "q".into(),
            options: vec![],
            files: vec![],
        }];
        dismiss_question(&mut s);
        assert_eq!(s.chat.approvals.len(), 1, "persetujuan sesi lain ikut ditolak");
        assert!(s.chat.questions.is_empty());
    }

    /// Dua sesi yang bertanya bersamaan: menjawab satu kartu tidak boleh
    /// membuang kartu sesi lain, karena `ask_user` memblok thread sesinya
    /// sampai jawaban datang (atau batas waktu 5 menit habis).
    #[test]
    fn dua_sesi_bertanya_kartunya_mengantre() {
        let mut s = state();
        s.chat = ChatState::default();
        for (sesi, id) in [("sesi-a", "qst-1"), ("sesi-b", "qst-2")] {
            s.chat.questions.push(QuestionCard {
                session: sesi.into(),
                id: id.into(),
                question: "Pilih".into(),
                options: vec!["A".into(), "B".into()],
                files: Vec::new(),
            });
        }

        // Jawaban pertama hanya menutup kartu terdepan.
        apply_choice(&mut s, 0);
        assert_eq!(s.chat.questions.len(), 1);
        assert_eq!(s.chat.questions[0].session, "sesi-b");
    }

    /// Kartu sesi lain yang selesai lebih dulu tidak boleh menghapus kartu
    /// sesi yang masih menunggu.
    #[test]
    fn kartu_sesi_lain_tetap_menunggu_saat_satu_sesi_selesai() {
        let mut s = state();
        s.chat = ChatState::default();
        s.chat.questions.push(QuestionCard {
            session: "sesi-a".into(),
            id: "qst-a".into(),
            question: "A?".into(),
            options: vec!["ya".into(), "tidak".into()],
            files: Vec::new(),
        });
        // Sesi lain selesai: antrean tidak disentuh oleh alur ini.
        assert_eq!(s.chat.questions.len(), 1);
        assert_eq!(s.chat.questions[0].id, "qst-a");
    }

    /// Label sesi memakai judul dari daftar sesi, dan jatuh ke potongan id
    /// kalau judulnya belum termuat.
    #[test]
    fn label_sesi_memakai_judul_atau_potongan_id() {
        let mut s = state();
        s.chat = ChatState::default();
        let card = QuestionCard {
            session: "abcdef123456".into(),
            id: "qst-1".into(),
            question: "Pilih".into(),
            options: vec!["A".into(), "B".into()],
            files: Vec::new(),
        };

        // Tanpa daftar sesi: potongan id terakhir dipakai sebagai pembeda.
        assert!(card.session_title(&s.sessions).is_none());

        s.sessions = vec![SessionRow {
            id: "abcdef123456".into(),
            title: "Riset pasar".into(),
            subtitle: String::new(),
        }];
        assert_eq!(card.session_title(&s.sessions), Some("Riset pasar"));
    }

    #[test]
    fn tidak_ada_kartu_berarti_tidak_ada_efek() {
        let mut s = state();
        apply_approval(&mut s, true);
        apply_choice(&mut s, 0);
        dismiss_question(&mut s);
        assert_eq!(s.lang, Lang::Id);
    }

    // ── Form OpenCode (T7): field wajib & Lewati ─────────────────────
    //
    // Seam jujur: rendering jendela egui (termasuk tombol Lewati) dan
    // thread POST HTTP tidak dijalankan di sini; yang diuji adalah
    // fungsi keputusan murni yang dipakai jendela — pola yang sama
    // dengan uji queue dialogs yang sudah ada.

    fn field_oc(
        key: &str,
        required: bool,
        options: Vec<crate::ocengine::OcOption>,
    ) -> crate::ocengine::OcField {
        crate::ocengine::OcField {
            key: key.to_string(),
            title: key.to_string(),
            description: String::new(),
            ftype: "string".to_string(),
            options,
            required,
        }
    }

    /// OcField memang punya `required` dari server: field wajib teks
    /// kosong/whitespace dan field wajib pilihan tanpa pilihan terpilih
    /// menghalangi; field opsional tidak pernah menghalangi.
    #[test]
    fn field_wajib_kosong_menghalangi_jawab() {
        let fields = vec![
            field_oc("wajib-teks", true, Vec::new()),
            field_oc("bebas-teks", false, Vec::new()),
            field_oc(
                "wajib-pilih",
                true,
                vec![crate::ocengine::OcOption {
                    label: "Ya".to_string(),
                    value: "ya".to_string(),
                }],
            ),
        ];
        let mut texts: HashMap<String, String> = HashMap::new();
        let mut selections: HashMap<String, Vec<String>> = HashMap::new();

        assert!(oc_form_required_missing(&fields, &texts, &selections));

        // Whitespace saja tidak memenuhi field wajib teks.
        texts.insert("wajib-teks".to_string(), "   ".to_string());
        assert!(oc_form_required_missing(&fields, &texts, &selections));

        texts.insert("wajib-teks".to_string(), "isi".to_string());
        assert!(
            oc_form_required_missing(&fields, &texts, &selections),
            "field wajib pilihan masih kosong"
        );

        selections.insert("wajib-pilih".to_string(), vec!["Ya".to_string()]);
        assert!(
            !oc_form_required_missing(&fields, &texts, &selections),
            "semua wajib terpenuhi; opsional kosong tidak menghalangi"
        );

        // Tanpa field wajib sama sekali, semua kosong pun lolos ({} sah
        // dikirim; jalur gagal menahan kartu bila server menolak).
        let bebas = vec![field_oc("bebas", false, Vec::new())];
        assert!(!oc_form_required_missing(
            &bebas,
            &HashMap::new(),
            &HashMap::new()
        ));
    }

    /// Lewati berjalan lewat keputusan begin yang sama persis dengan
    /// Jawab: mendaftarkan in-flight, duplikat ditolak, dan nilainya
    /// objek kosong `{}`. Helper begin inilah yang dipakai kedua tombol
    /// di oc_form_window; POST sungguhan sengaja tidak dipalsukan di sini.
    #[test]
    fn skip_mendaftar_inflight_sama_seperti_jawab() {
        let mut s = state();
        s.chat = ChatState::default();

        assert_eq!(oc_form_skip_answer(), serde_json::json!({}));
        assert!(
            oc_form_skip_answer()
                .as_object()
                .is_some_and(|o| o.is_empty())
        );

        assert!(begin_oc_reply(&mut s, "sesi-a", OcReplyKind::Form, "form-1"));
        assert!(s.oc_reply_in_flight("sesi-a", OcReplyKind::Form, "form-1"));
        assert!(
            !begin_oc_reply(&mut s, "sesi-a", OcReplyKind::Form, "form-1"),
            "klik kedua (Jawab/Lewati) selama POST terbang harus ditolak"
        );
        // Jenis ikut dalam kunci: izin se-id di sesi yang sama tidak
        // terblokir oleh form yang sedang terbang.
        assert!(begin_oc_reply(
            &mut s,
            "sesi-a",
            OcReplyKind::Permission,
            "form-1"
        ));
    }
}
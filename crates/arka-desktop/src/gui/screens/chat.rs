//! Tab Chat: riwayat sungguhan dari SQLite, streaming, dan kotak pesan.
//!
//! Alur satu pesan (padanan `MainViewModel.send`):
//! 1. pesan pengguna **disimpan dulu** ke database, baru dikirim ke model;
//! 2. riwayat dibaca ulang dari database — bukan dari state UI, supaya sesi
//!    yang baru dipindah tidak mengirim percakapan yang salah;
//! 3. `Engine::start` menjalankan agent di thread latar, UI tetap 60 fps.

use eframe::egui::{self, RichText, Ui};

use arka_core::agent::ChatRequest;

use crate::gui::bubble;
use crate::gui::state::{AppState, Attachment, MsgView};
use crate::gui::theme::{self, fs, ClayColors};
use crate::gui::widgets;

/// Aksi yang dikumpulkan selama menggambar, lalu dijalankan setelah closure
/// selesai — supaya tidak meminjam `state` dua kali.
enum Action {
    None,
    Send,
    Stop,
    NewSession,
    SetModel(String),
    /// Ganti provider aktif; model ikut diselaraskan dengan milik provider itu.
    SetProvider(String),
    /// Buka dialog "ketik nama model".
    ManualModel,
    /// Pakai isi kotak manual sebagai model aktif.
    ApplyManualModel,
    /// Tutup dialog model manual.
    CloseManualModel,
    /// Ambil daftar model dari server provider aktif (thread latar).
    RefreshModels,
    /// Lampirkan berkas lewat dialog Explorer Windows.
    AttachViaDialog,
    ToggleAutoScroll,
    RemoveAttachment(usize),
}

pub fn show(ui: &mut Ui, state: &mut AppState, colors: &ClayColors) {
    let mut action = Action::None;

    header(ui, state, colors, &mut action);
    ui.add_space(theme::SP_MD);

    messages(ui, state, colors);

    ui.add_space(theme::SP_SM);
    input_bar(ui, state, colors, &mut action);

    match action {
        Action::None => {}
        Action::Send => send(state, ui.ctx()),
        Action::Stop => {
            if let Some(sid) = state.active_session.clone() {
                state.chat.engine.cancel(&sid);
                state.notify(state.tr("Dihentikan.", "Stopped.", "停止しました。"));
            }
        }
        Action::NewSession => state.request_new_session(),
        Action::AttachViaDialog => attach_via_dialog(state),
        Action::SetModel(m) => {
            state.chat.model = m.trim().to_string();
            state.persist_active_model();
        }
        Action::SetProvider(pid) => {
            state.chat.provider_id = pid;
            
            // Jangan selalu kosongkan model saat ganti provider
            // Hanya kosongkan jika model lama tidak tersedia di provider baru
            let new_provider = state
                .chat
                .providers
                .iter()
                .find(|p| p.id == state.chat.provider_id)
                .cloned();
            
            // Cek apakah model saat ini tersedia di provider baru
            let current_model = state.chat.model.trim().to_string();
            let model_available_in_new_provider = new_provider.as_ref()
                .map(|p| {
                    p.models.contains(&current_model) || 
                    p.model.trim() == current_model
                })
                .unwrap_or(false);
            
            // Jika model tidak tersedia di provider baru, kosongkan
            if !model_available_in_new_provider && !current_model.is_empty() {
                state.chat.model.clear();
                state.chat.model_query.clear();
            }
            
            if let Some(p) = new_provider {
                if !p.model.trim().is_empty() && state.chat.model.trim().is_empty() {
                    state.chat.model = p.model.trim().to_string();
                } else if state.chat.model.trim().is_empty() {
                    if let Some(first) = p.models.first() {
                        state.chat.model = first.clone();
                    }
                }
            }
            state.persist_active_model();
        }
        Action::ManualModel => {
            state.chat.model_input = Some(state.chat.model.clone());
        }
        Action::ApplyManualModel => {
            let typed = state
                .chat
                .model_input
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_string();
            if !typed.is_empty() {
                state.chat.model = typed;
                state.persist_active_model();
                state.chat.model_input = None;
            }
        }
        Action::CloseManualModel => state.chat.model_input = None,
        Action::RefreshModels => state.refresh_chat_models(ui.ctx()),
        Action::ToggleAutoScroll => state.chat.auto_scroll = !state.chat.auto_scroll,
        Action::RemoveAttachment(i) => {
            if i < state.chat.attachments.len() {
                state.chat.attachments.remove(i);
            }
        }
    }
}

fn running(state: &AppState) -> bool {
    state
        .active_session
        .as_deref()
        .map(|sid| state.chat.engine.is_running(sid))
        .unwrap_or(false)
}

fn header(ui: &mut Ui, state: &mut AppState, colors: &ClayColors, action: &mut Action) {
    ui.horizontal(|ui| {
        let title = state
            .active_title()
            .unwrap_or_else(|| state.tr("Chat", "Chat", "チャット"));
        ui.label(RichText::new(title).size(fs(ui, 22.0)).strong());

        if running(state) {
            ui.add_space(theme::SP_SM);
            widgets::clay_pill(
                ui,
                colors,
                &state.tr("menjawab…", "answering…", "応答中…"),
                colors.accent,
            );
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(120));
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::clay_pill_button(
                ui,
                colors,
                &state.tr("+ Sesi baru", "+ New session", "+ 新しいセッション"),
                colors.accent,
            )
            .clicked()
            {
                *action = Action::NewSession;
            }
            // Provider dipilih di header, bukan hanya di tab Provider: tanpa
            // ini pengguna terkunci pada provider default yang kuncinya belum
            // diisi, dan dropdown model tampak kosong tanpa sebab yang jelas.
            provider_picker(ui, state, colors, action);
            model_picker(ui, state, colors, action);
        });
    });
}

/// Dropdown provider aktif. Daftarnya state yang sama dengan tab Provider, jadi
/// provider yang baru ditambahkan langsung terlihat di sini.
///
/// Penanda "kunci belum diisi" penting: kalau pengguna memilih provider tanpa
/// API key, chat akan menolak dengan pesan yang menyebut tab Provider — lebih
/// baik sebabnya terlihat sebelum pesan dikirim.
fn provider_picker(ui: &mut Ui, state: &mut AppState, colors: &ClayColors, action: &mut Action) {
    let active = state
        .chat
        .providers
        .iter()
        .find(|p| p.id == state.chat.provider_id)
        .cloned();

    let label = match &active {
        Some(p) if p.has_key => p.name.clone(),
        // Tanpa kunci: beri tanda seru supaya bedanya terlihat, bukan warna
        // saja (buta warna).
        Some(p) => format!("{} \u{26A0}", p.name),
        None => state.tr("provider", "provider", "プロバイダー"),
    };
    let hint = match &active {
        Some(p) if p.has_key => state.tr(
            "Provider aktif.",
            "Active provider.",
            "使用中のプロバイダーです。",
        ),
        Some(p) => format!(
            "{} (API key {})",
            p.name,
            state.tr(
                "belum diisi — isi di tab Provider",
                "missing — fill it in the Provider tab",
                "未入力 — プロバイダータブで入力",
            )
        ),
        None => state.tr(
            "Pilih provider untuk chat.",
            "Choose a provider to chat.",
            "チャットするプロバイダーを選んでください。",
        ),
    };
    let name_color = if active.as_ref().is_some_and(|p| p.has_key) {
        colors.accent
    } else {
        colors.danger
    };

    // Daftar provider disalin dulu: closure meminjam `state` immutable,
    // sedangkan `action` mutable — menyalin menghindori pinjam ganda.
    let rows = state.chat.providers.clone();
    let current_pid = state.chat.provider_id.clone();

    let resp = egui::ComboBox::from_id_salt("provider-picker")
        .width(150.0 * theme::scale_of(ui.ctx()))
        .selected_text(RichText::new(label).size(fs(ui, 12.5)).color(name_color))
        .show_ui(ui, |ui| {
            if rows.is_empty() {
                ui.label(
                    RichText::new(state.tr(
                        "Belum ada provider. Tambahkan di tab Provider.",
                        "No providers yet. Add one in the Provider tab.",
                        "プロバイダーがありません。プロバイダータブで追加してください。",
                    ))
                    .size(fs(ui, 12.0))
                    .color(colors.muted),
                );
                return;
            }
            let kosong = state.tr("kunci kosong", "no key", "キーなし");
            for p in &rows {
                let text = if p.has_key {
                    RichText::new(p.name.clone()).size(fs(ui, 13.0))
                } else {
                    RichText::new(format!("{} \u{26A0} {kosong}", p.name))
                        .size(fs(ui, 13.0))
                        .color(colors.danger)
                };
                if ui.selectable_label(p.id == current_pid, text).clicked() {
                    *action = Action::SetProvider(p.id.clone());
                }
            }
        });

    resp.response.on_hover_text(hint);
}

/// Dropdown model: cari, pilih dari daftar provider, ketik manual, atau ambil
/// ulang daftar dari server.
///
/// Kotak isian **tidak** ditaruh di dalam popup: egui menutup popup pada klik
/// pertama (`CloseOnClick`), sehingga kotak di dalamnya tidak pernah bisa
/// dipakai mengetik. "Ketik model…" karena itu membuka dialog tersendiri.
fn model_picker(ui: &mut Ui, state: &mut AppState, colors: &ClayColors, action: &mut Action) {
    let current = if state.chat.model.trim().is_empty() {
        state.tr("model", "model", "モデル")
    } else {
        state.chat.model.clone()
    };

    let models = chat_models(state);

    egui::ComboBox::from_id_salt("model-picker")
        .width(190.0 * theme::scale_of(ui.ctx()))
        .selected_text(RichText::new(current).size(fs(ui, 13.0)))
        .show_ui(ui, |ui| {
            let cari = state.tr("Cari model…", "Search model…", "モデルを検索…");
            ui.add(
                egui::TextEdit::singleline(&mut state.chat.model_query)
                    .hint_text(cari)
                    .desired_width(f32::INFINITY),
            );
            ui.separator();

            let q = state.chat.model_query.to_lowercase();
            let selected = state.chat.model.clone();
            let mut shown = 0usize;
            egui::ScrollArea::vertical()
                .id_salt("model-list")
                .max_height(240.0)
                .show(ui, |ui| {
                    for m in &models {
                        if !q.is_empty() && !m.to_lowercase().contains(&q) {
                            continue;
                        }
                        shown += 1;
                        if ui
                            .selectable_label(selected == *m, RichText::new(m).size(fs(ui, 13.0)))
                            .clicked()
                        {
                            *action = Action::SetModel(m.clone());
                        }
                    }
                });
            if shown == 0 {
                let text = if q.is_empty() {
                    state.tr(
                        "Provider ini belum punya daftar model. Ambil dari server atau ketik manual.",
                        "This provider has no models yet. Fetch them or type one manually.",
                        "このプロバイダーにはモデルがありません。取得するか手動で入力してください。",
                    )
                } else {
                    state.tr(
                        "Tidak ada model yang cocok.",
                        "No matching model.",
                        "一致するモデルがありません。",
                    )
                };
                ui.label(RichText::new(text).size(fs(ui, 12.0)).color(colors.muted));
            }

            ui.separator();
            ui.horizontal(|ui| {
                if widgets::clay_pill_button(
                    ui,
                    colors,
                    &state.tr(
                        "\u{1F504} Ambil dari server",
                        "\u{1F504} Fetch from server",
                        "\u{1F504} サーバーから取得",
                    ),
                    colors.muted,
                )
                .clicked()
                {
                    *action = Action::RefreshModels;
                }
                if widgets::clay_pill_button(
                    ui,
                    colors,
                    &state.tr(
                        "\u{270E} Ketik model…",
                        "\u{270E} Type a model…",
                        "\u{270E} モデルを入力…",
                    ),
                    colors.accent,
                )
                .clicked()
                {
                    *action = Action::ManualModel;
                }
            });
        });

    // Dialog manual digambar di luar popup, jadi bisa diketik.
    manual_model_dialog(ui.ctx(), state, colors, action);
}

/// Daftar model dari semua provider untuk dropdown model.
///
/// Ini mengambil semua model dari semua provider yang ada, bukan hanya provider aktif,
/// sehingga dropdown selalu memiliki pilihan bahkan jika provider aktif tidak memiliki model.
fn chat_models(state: &AppState) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    
    // Ambil semua model dari semua provider
    for p in &state.chat.providers {
        // Tambahkan semua model dari daftar models
        for m in &p.models {
            let trimmed = m.trim().to_string();
            if !trimmed.is_empty() && !v.contains(&trimmed) {
                v.push(trimmed);
            }
        }
        
        // Tambahkan model utama jika ada
        let model_trimmed = p.model.trim().to_string();
        if !model_trimmed.is_empty() && !v.contains(&model_trimmed) {
            v.push(model_trimmed);
        }
    }
    
    // Model yang sedang dipakai selalu muncul, walaupun tidak tersimpan di
    // daftar provider — kalau tidak, pilihannya sendiri hilang dari dropdown.
    let cur = state.chat.model.trim().to_string();
    if !cur.is_empty() && !v.contains(&cur) {
        v.push(cur);
    }
    v.sort();
    v
}

/// Dialog "ketik nama model". Enter memakai, Esc membatalkan.
fn manual_model_dialog(
    ctx: &egui::Context,
    state: &mut AppState,
    colors: &ClayColors,
    action: &mut Action,
) {
    let Some(mut buf) = state.chat.model_input.clone() else {
        return;
    };

    let mut close = false;
    let mut apply = false;
    egui::Window::new(state.tr("Ketik nama model", "Type a model name", "モデル名を入力"))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.set_max_width(420.0 * theme::scale_of(ctx));
            ui.label(
                RichText::new(state.tr(
                    "Nama model persis seperti yang dipakai provider, mis. gpt-4o-mini.",
                    "The model name exactly as the provider uses it, e.g. gpt-4o-mini.",
                    "プロバイダーが使うとおりのモデル名（例: gpt-4o-mini）。",
                ))
                .size(fs(ui, 12.0))
                .color(colors.muted),
            );
            ui.add_space(theme::SP_XS);

            let resp = ui.add(
                egui::TextEdit::singleline(&mut buf)
                    .hint_text("model-id")
                    .desired_width(f32::INFINITY),
            );
            resp.request_focus();

            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
            let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
            if enter {
                apply = true;
            } else if esc {
                close = true;
            }

            ui.add_space(theme::SP_SM);
            ui.horizontal(|ui| {
                if widgets::clay_button(
                    ui,
                    colors,
                    &state.tr("Pakai", "Use", "使用"),
                    !buf.trim().is_empty(),
                )
                .clicked()
                {
                    apply = true;
                }
                if widgets::clay_pill_button(
                    ui,
                    colors,
                    &state.tr("Batal", "Cancel", "キャンセル"),
                    colors.muted,
                )
                .clicked()
                {
                    close = true;
                }
            });
        });

    // Tulis balik apa yang diketik supaya hurufnya tidak hilang di frame ini.
    if state.chat.model_input.is_some() {
        state.chat.model_input = Some(buf);
    }
    if apply {
        *action = Action::ApplyManualModel;
    } else if close {
        *action = Action::CloseManualModel;
    }
}

fn messages(ui: &mut Ui, state: &mut AppState, colors: &ClayColors) {
    let footer_h = 120.0 * theme::scale_of(ui.ctx());
    let avail = (ui.available_height() - footer_h).max(140.0);
    let stick = state.chat.auto_scroll;

    egui::ScrollArea::vertical()
        .max_height(avail)
        .auto_shrink([false, false])
        .stick_to_bottom(stick)
        .show(ui, |ui| {
            if state.chat.messages.is_empty() && !running(state) {
                empty_state(ui, state, colors);
                return;
            }

            // Salinan ringan supaya `state` tidak dipinjam dua kali di closure.
            let msgs = state.chat.messages.clone();
            let mut reply_to: Option<String> = None;
            for m in &msgs {
                bubble::show(ui, colors, m, &mut reply_to);
            }
            if let Some(id) = reply_to {
                state.chat.reply_target = Some(id);
            }

            if running(state) {
                let text = state.chat.streaming.clone();
                bubble::streaming(ui, colors, &text);
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(120));
            }
        });

    if let Some(e) = &state.db_error {
        ui.label(RichText::new(e).size(fs(ui, 11.0)).color(colors.danger));
    }
}

fn input_bar(ui: &mut Ui, state: &mut AppState, colors: &ClayColors, action: &mut Action) {
    // Pill "membalas pesan …", sama seperti kutipan di Android. Klik silang
    // membatalkan reply sebelum pesan dikirim.
    if let Some(target) = state.chat.reply_target.clone() {
        let excerpt = state
            .chat
            .messages
            .iter()
            .find(|m| m.id == target)
            .and_then(|m| arka_core::agent::reply_excerpt(&m.content));
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("↩ {}", excerpt.unwrap_or_else(|| target.clone())))
                    .size(fs(ui, 11.0))
                    .color(colors.accent),
            );
            if ui.small_button("×").clicked() {
                state.chat.reply_target = None;
            }
        });
    }

    // Saran skill: sama seperti Android, ketik `/` di kotak pesan untuk
    // menyisipkan nama skill yang terpasang tanpa harus mengingatnya.
    let skill_query = state
        .draft
        .split_whitespace()
        .next_back()
        .filter(|w| w.starts_with('/'))
        .map(|w| w[1..].to_lowercase());
    if let Some(q) = skill_query {
        let mut picked: Option<String> = None;
        let mut matches: Vec<String> = arka_core::skill::list_names()
            .into_iter()
            .filter(|n| n.to_lowercase().contains(&q))
            .take(12)
            .collect();
        matches.sort();
        if !matches.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Skill:").size(fs(ui, 11.0)).color(colors.muted));
                for name in &matches {
                    if widgets::clay_pill_button(ui, colors, name, colors.accent).clicked() {
                        picked = Some(name.clone());
                    }
                }
            });
        }
        if let Some(name) = picked {
            let mut words: Vec<String> = state
                .draft
                .split_whitespace()
                .map(str::to_string)
                .collect();
            if let Some(last) = words.last_mut() {
                if last.starts_with('/') {
                    *last = format!("/{name}");
                }
            }
            state.draft = format!("{} ", words.join(" "));
            state.chat.focus_input = true;
        }
    }

    // Langkah agent/sub agent yang sedang berjalan. Android menampilkannya
    // di panel aktivitas; desktop cukup satu baris ringkas di atas input.
    if running(state) && !state.chat.activity.is_empty() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(
                RichText::new(&state.chat.activity)
                    .size(fs(ui, 11.0))
                    .color(colors.muted),
            );
        });
    }

    // Lampiran yang menempel.
    if !state.chat.attachments.is_empty() {
        let mut remove: Option<usize> = None;
        ui.horizontal_wrapped(|ui| {
            for (i, a) in state.chat.attachments.iter().enumerate() {
                if widgets::clay_pill_button(
                    ui,
                    colors,
                    &format!("\u{1F4C4} {} \u{00D7}", a.name),
                    colors.accent_soft,
                )
                .clicked()
                {
                    remove = Some(i);
                }
            }
        });
        if let Some(i) = remove {
            *action = Action::RemoveAttachment(i);
        }
        ui.add_space(theme::SP_XS);
    }

    widgets::clay_card(ui, colors, Some(colors.surface_raised), |ui| {
        ui.horizontal(|ui| {
            let busy = running(state);
            let button_w = 96.0 * theme::scale_of(ui.ctx());
            let attach_w = 40.0 * theme::scale_of(ui.ctx());
            let w = (ui.available_width() - button_w - attach_w - theme::SP_MD * 2.0).max(120.0);

            if ui
                .add(
                    egui::Button::new(RichText::new("\u{1F4CE}").size(fs(ui, 15.0)))
                        .fill(colors.surface)
                        .min_size(egui::Vec2::new(attach_w, 36.0 * theme::scale_of(ui.ctx()))),
                )
                .on_hover_text(state.tr(
                    "Lampirkan berkas untuk dikirim ke model",
                    "Attach a file to send to the model",
                    "モデルに送るファイルを添付",
                ))
                .clicked()
            {
                *action = Action::AttachViaDialog;
            }

            let hint = state.tr(
                "Tulis pesan… (Enter kirim, Shift+Enter baris baru)",
                "Type a message… (Enter sends, Shift+Enter adds a line)",
                "メッセージを入力… (Enter で送信、Shift+Enter で改行)",
            );
            let resp = ui.add_sized(
                [w, 40.0 * theme::scale_of(ui.ctx())],
                egui::TextEdit::multiline(&mut state.draft)
                    .hint_text(hint)
                    .desired_rows(1)
                    .desired_width(w),
            );

            if state.chat.focus_input {
                resp.request_focus();
                state.chat.focus_input = false;
            }

            // Enter mengirim, Shift+Enter menambah baris. `consume_key` dipakai
            // supaya newline-nya tidak ikut masuk ke teks.
            let enter = ui.input(|i| {
                i.key_pressed(egui::Key::Enter) && !i.modifiers.shift && !i.modifiers.command
            });
            if resp.has_focus() && enter && !busy {
                ui.input_mut(|i| {
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
                });
                *action = Action::Send;
            }

            let label = if busy {
                state.tr("Stop", "Stop", "停止")
            } else {
                state.tr("Kirim", "Send", "送信")
            };
            if widgets::clay_button(ui, colors, &label, true).clicked() {
                *action = if busy { Action::Stop } else { Action::Send };
            }
        });

        ui.add_space(theme::SP_XS);
        ui.horizontal(|ui| {
            let mut auto = state.chat.auto_scroll;
            if ui
                .checkbox(
                    &mut auto,
                    RichText::new(state.tr("Ikuti bawah", "Auto-scroll", "自動スクロール"))
                        .size(fs(ui, 11.5)),
                )
                .changed()
            {
                *action = Action::ToggleAutoScroll;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !state.chat.provider_id.is_empty() {
                    let name = state
                        .chat
                        .providers
                        .iter()
                        .find(|p| p.id == state.chat.provider_id)
                        .map(|p| p.name.clone())
                        .unwrap_or_default();
                    ui.label(RichText::new(name).size(fs(ui, 11.0)).color(colors.muted));
                }
            });
        });
    });
}

fn empty_state(ui: &mut Ui, state: &mut AppState, colors: &ClayColors) {
    ui.add_space(theme::SP_XL);
    widgets::clay_card(ui, colors, None, |ui| {
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("\u{1F44B}").size(fs(ui, 40.0)));
            ui.add_space(theme::SP_SM);
            ui.label(
                RichText::new(state.tr("Halo, aku Arka", "Hi, I'm Arka", "こんにちは、Arka です"))
                    .size(fs(ui, 20.0))
                    .strong(),
            );
            ui.add_space(theme::SP_XS);
            ui.label(
                RichText::new(state.tr(
                    "Aku bisa menjalankan perintah PowerShell di PC ini.",
                    "I can run PowerShell commands on this PC.",
                    "この PC で PowerShell コマンドを実行できます。",
                ))
                .size(fs(ui, 14.0))
                .color(colors.muted),
            );
            ui.add_space(theme::SP_LG);
        });

        let samples = [
            state.tr(
                "Cek versi Python",
                "Check Python version",
                "Python のバージョンを確認",
            ),
            state.tr(
                "Daftar isi folder kerja",
                "List workspace files",
                "ワークスペースの一覧",
            ),
            state.tr(
                "Lihat penggunaan disk",
                "Show disk usage",
                "ディスク使用量を表示",
            ),
        ];
        ui.horizontal_wrapped(|ui| {
            for s in samples {
                if widgets::clay_pill_button(ui, colors, &s, colors.accent).clicked() {
                    state.draft = s;
                    state.chat.focus_input = true;
                }
            }
        });
    });
}

// ── Pengiriman ──────────────────────────────────────────────────────────────

/// Kirim isi kotak pesan. Menyimpan pesan pengguna dulu, baru memanggil model.
pub fn send(state: &mut AppState, ctx: &egui::Context) {
    let Some(sid) = state.active_session.clone() else {
        state.notify(state.tr(
            "Buat sesi baru dulu.",
            "Create a session first.",
            "先にセッションを作成してください。",
        ));
        return;
    };
    if state.chat.engine.is_running(&sid) {
        return;
    }

    let body = state.draft.trim().to_string();
    let attachments = std::mem::take(&mut state.chat.attachments);
    let reply_target = state.chat.reply_target.take();
    if body.is_empty() && attachments.is_empty() {
        state.chat.reply_target = reply_target;
        return;
    }

    let att_json =
        serde_json::Value::Array(attachments.iter().map(Attachment::to_json).collect()).to_string();

    let user_msg = match arka_core::session::add_message_reply(
        &sid,
        "user",
        &body,
        &att_json,
        reply_target.as_deref(),
    ) {
        Ok(m) => m,
        Err(e) => {
            state.chat.attachments = attachments;
            state.chat.reply_target = reply_target;
            state.notify(e);
            return;
        }
    };
    if state.active_session.as_deref() == Some(sid.as_str()) {
        let mut view = MsgView::from_core(user_msg);
        if let Some(target) = &reply_target {
            view.quote = state
                .chat
                .messages
                .iter()
                .find(|m| &m.id == target)
                .and_then(|m| arka_core::agent::reply_excerpt(&m.content));
        }
        state.chat.messages.push(view);
    }
    state.draft.clear();
    let _ = arka_core::session::autotitle(&sid, &body);
    state.refresh_sessions();

    // Riwayat dari database, bukan dari `state.chat.messages`: state UI bisa
    // masih berisi pesan sesi lain kalau pengguna baru pindah lalu langsung
    // mengirim.
    let mut history = arka_core::session::messages(&sid).unwrap_or_default();

    // Konteks berkas teks: model "melihat" isinya tanpa tool tambahan.
    let mut file_ctx = String::new();
    for a in &attachments {
        if a.kind != "text" {
            continue;
        }
        if let Ok(content) = std::fs::read_to_string(&a.path) {
            let cuplikan: String = content.chars().take(20_000).collect();
            file_ctx.push_str(&format!(
                "\n\nIsi file `{}`:\n```\n{}\n```",
                a.name, cuplikan
            ));
        }
    }
    if !file_ctx.is_empty() {
        if let Some(last) = history.last_mut() {
            if last.role == "user" {
                last.content.push_str(&file_ctx);
            }
        }
    }

    let messages_json = serde_json::to_string(&history).unwrap_or_else(|_| "[]".to_string());

    // Model yang dipakai dicatat ke sesi supaya riwayat menampilkan model yang
    // benar saat dibuka lagi.
    let provider_id = state.chat.provider_id.clone();
    let model = state.chat.model.clone();
    let _ = arka_core::session::set_model(&sid, &provider_id, &model);

    state.chat.streaming.clear();
    state.chat.activity.clear();
    state.chat.unread.remove(&sid);

    // Workspace sesi ini, bukan workspace global: dua sesi bisa berjalan
    // bersamaan dengan folder berbeda, jadi nilainya harus ikut permintaan.
    let workspace = state
        .session_workspace()
        .to_string_lossy()
        .to_string();
    let req = ChatRequest {
        session_id: sid,
        provider_id,
        model,
        messages_json,
        workspace,
    };
    state.chat.engine.start(req, ctx.clone());
}

// ── Lampiran berkas ─────────────────────────────────────────────────────────

/// Lampirkan berkas lewat dialog Windows (Explorer).
///
/// Berkas di sini **dikirim ke model**, bukan diimpor ke workspace — jadi yang
/// benar adalah dialog "buka berkas" bawaan OS, bukan pemilih folder kerja.
/// Pemilih di dalam aplikasi hanya dipakai kalau platform tidak punya dialog
/// OS (pengembangan di Linux), supaya UI tetap bisa diuji tanpa GTK.
fn attach_via_dialog(state: &mut AppState) {
    // Selalu gunakan dialog OS di Windows, jangan fallback ke pemilih internal
    #[cfg(windows)]
    {
        // `None` = pengguna menutup dialog: bukan error, jangan beri notice.
        let Some(paths) = crate::platform::pick_files() else {
            return;
        };
        for p in paths {
            // Berkas yang sama dua kali hanya membengkakkan prompt tanpa menambah
            // informasi apa pun.
            if state
                .chat
                .attachments
                .iter()
                .any(|a| std::path::Path::new(&a.path) == p)
            {
                continue;
            }
            state.chat.attachments.push(attachment_from(&p));
        }
        state.chat.focus_input = true;
        return;
    }
    
    // Fallback untuk non-Windows (Linux development)
    #[cfg(not(windows))]
    {
        state.chat.pick_dir = state.workspace();
        state.modal = crate::gui::state::Modal::PickFile;
    }
}

// ── Pemilih berkas ──────────────────────────────────────────────────────────

/// Tebak jenis berkas dari ekstensi (sama seperti `ui::file_preview` di core).
fn kind_of(path: &std::path::Path) -> &'static str {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" => "image",
        "mp4" | "webm" | "mkv" | "3gp" | "avi" | "mov" => "video",
        "mp3" | "wav" | "ogg" | "m4a" | "aac" | "flac" => "audio",
        "txt" | "md" | "rs" | "py" | "js" | "ts" | "json" | "toml" | "yaml" | "yml" | "kt"
        | "java" | "c" | "h" | "cpp" | "cs" | "go" | "sh" | "ps1" | "css" | "html" => "text",
        _ => "file",
    }
}

/// Bentuk [`Attachment`] dari path di disk — dipakai pemilih berkas.
pub fn attachment_from(path: &std::path::Path) -> Attachment {
    Attachment {
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string()),
        kind: kind_of(path).to_string(),
        path: path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jenis_berkas_ditebak_dari_ekstensi() {
        assert_eq!(kind_of(std::path::Path::new("a.PNG")), "image");
        assert_eq!(kind_of(std::path::Path::new("a.mp4")), "video");
        assert_eq!(kind_of(std::path::Path::new("a.rs")), "text");
        assert_eq!(kind_of(std::path::Path::new("a.bin")), "file");
        assert_eq!(kind_of(std::path::Path::new("tanpa-ekstensi")), "file");
    }

    #[test]
    fn lampiran_json_sama_bentuknya_dengan_android() {
        let a = Attachment {
            path: "C:\\x\\a.txt".into(),
            name: "a.txt".into(),
            kind: "text".into(),
        };
        let v = a.to_json();
        assert_eq!(v["path"], "C:\\x\\a.txt");
        assert_eq!(v["kind"], "text");
        assert_eq!(v["name"], "a.txt");
    }
}
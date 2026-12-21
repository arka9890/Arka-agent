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
use crate::gui::state::{fmt_duration, read_text_prefix, AppState, Attachment, MsgView};
use crate::gui::theme::{self, fs, ClayColors};
use crate::gui::widgets;

/// Aksi yang dikumpulkan selama menggambar, lalu dijalankan setelah closure
/// selesai — supaya tidak meminjam `state` dua kali.
enum Action {
    None,
    Send,
    Stop,
    NewSession,
    /// Pilih model sekaligus provider pemiliknya (satu dropdown).
    SetProviderModel(String, String),
    /// Ganti provider aktif; model ikut diselaraskan dengan milik provider itu.
    SetProvider(String),
    /// Buka dialog "ketik nama model".
    ManualModel,
    /// Pakai isi kotak manual sebagai model aktif.
    ApplyManualModel,
    /// Tutup dialog model manual.
    CloseManualModel,
    /// Ambil daftar model dari server provider target (thread latar).
    /// Pid adalah bagian yang tombolnya diklik — bukan provider aktif.
    RefreshModels(String),
    /// Lampirkan berkas lewat dialog Explorer Windows.
    AttachViaDialog,
    ToggleAutoScroll,
    RemoveAttachment(usize),
}

pub fn show(ui: &mut Ui, state: &mut AppState, colors: &ClayColors) {
    let mut action = Action::None;

    header(ui, state, colors, &mut action);
    ui.add_space(theme::SP_MD);

    // Komposer sebagai panel bawah: ruangnya dihitung egui, jadi kotak chat
    // tidak bisa lagi "ngambang"/terdorong saat panel aktivitas terbuka.
    // `min_height` menutup kelemahan panel dua-pass HANYA untuk frame
    // pertama (egui belum tahu tinggi isi) — perkiraan ini bukan jaminan
    // anti-klip. Jaminan Kirim/Stop tetap tergambar adalah ScrollArea
    // tengah di `input_bar`: isi yang bertumbuh bergulir di sana, strip
    // aksi selalu terpaku di dalam panel. Basis 100 menutup isi minimum
    // tata letak sekarang, ditelusur per konstanta (s = skala teks;
    // SP_SM = 8 tak berskala dipakai apa adanya oleh `add_space`,
    // theme.rs:21; item_spacing vertikal = SP_SM·s = 8·s, theme.rs:381):
    // SP_SM atas 8 + baris kotak teks 40·s di wilayah gulir (tombol
    // lampir 36·s di baris yang sama, jadi baris = max(40·s, 36·s))
    // + strip terpaku (spacing sesudah ScrollArea 8·s + SP_XS 4 +
    // baris 36·s = 44·s+4, lihat `input_bar`) ≈ 84·s+12. Cadangan
    // minimum = (basis 100 + basis `composer_extra_height` 8)·s =
    // 108·s, lebih besar dari isi minimum itu di semua FontScale
    // 0,85–1,15 (selisih 24·s−12 ≥ 8,4 pada s=0,85) supaya panel
    // langsung stabil di tinggi ini sejak frame pertama dan daftar
    // pesan tidak bergeser sesudahnya.
    let reserve = (100.0 + composer_extra_height(ui, state)) * theme::scale_of(ui.ctx());
    egui::TopBottomPanel::bottom("chat-composer")
        .frame(egui::Frame::new())
        .min_height(reserve)
        .max_height(ui.available_height() * 0.7)
        .show_inside(ui, |ui| {
            ui.add_space(theme::SP_SM);
            input_bar(ui, state, colors, &mut action);
        });

    messages(ui, state, colors);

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
        Action::SetProviderModel(pid, m) => {
            // Kunci asal engine: dengan sesi aktif, picker tidak boleh
            // pindah ke engine lain — riwayat sesi ini hanya ada di satu
            // sumber (server OpenCode atau database Arka), jadi pindah
            // engine di tengah sesi membelah percakapan jadi dua.
            if picker_cross_origin_refused(&state, &pid) {
                notify_engine_locked(state);
            } else {
                let to_local = pid == crate::ocengine::LOCAL_PROVIDER_ID
                    && state.chat.provider_id != crate::ocengine::LOCAL_PROVIDER_ID;
                state.chat.provider_id = pid;
                state.chat.model = m.trim().to_string();
                // Pilihan sudah dipakai: kosongkan pencarian supaya dropdown
                // berikutnya menampilkan daftar penuh.
                state.chat.model_query.clear();
                state.persist_active_model();
                state.chat.model_menu_open = false;
                if to_local {
                    state.reset_oc_view();
                }
            }
        }
        Action::SetProvider(pid) => {
            if picker_cross_origin_refused(&state, &pid) {
                notify_engine_locked(state);
            } else {
                let to_local = pid == crate::ocengine::LOCAL_PROVIDER_ID
                    && state.chat.provider_id != crate::ocengine::LOCAL_PROVIDER_ID;
                state.chat.provider_id = pid;
                if to_local {
                    state.reset_oc_view();
                }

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
                let model_available_in_new_provider = new_provider
                    .as_ref()
                    .map(|p| {
                        p.models.contains(&current_model)
                            || p.model.trim() == current_model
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
        // Klik fetch tidak menutup menu dan tidak mengganti provider:
        // keduanya memang tidak disentuh di sini; target berjalan hanya
        // lewat origin pekerjaan yang tertangkap di dalam refresh.
        Action::RefreshModels(pid) => {
            state.refresh_chat_models_for(&pid, ui.ctx(), true);
        }
        Action::ToggleAutoScroll => state.chat.auto_scroll = !state.chat.auto_scroll,
        Action::RemoveAttachment(i) => {
            if i < state.chat.attachments.len() {
                state.chat.attachments.remove(i);
            }
        }
    }
}

/// Target picker ini asal enginenya berbeda dari asal sesi aktif, jadi
/// pilihan ditolak: tanpa perubahan provider/model, tanpa persist, tanpa
/// reset pandangan OpenCode. Tanpa sesi aktif (chat baru belum disimpan)
/// tidak ada yang ditolak — asal sesi ditentukan saat pembuatan.
fn picker_cross_origin_refused(state: &AppState, target_pid: &str) -> bool {
    crate::gui::state::picker_cross_origin_refused(
        state.active_session.is_some(),
        state.chat.session_is_local,
        target_pid == crate::ocengine::LOCAL_PROVIDER_ID,
    )
}

/// Beri tahu pengguna mengapa pilihan picker ditolak, dan jalan keluarnya:
/// engine hanya bisa diganti lewat sesi baru, bukan di tengah sesi.
fn notify_engine_locked(state: &mut AppState) {
    state.notify(state.tr(
        "Engine sesi ini terkunci ke asal sesinya. Buat sesi baru untuk pindah engine.",
        "This session's engine is locked to its origin. Create a new session to switch engines.",
        "このセッションのエンジンは元のエンジンに固定されています。エンジンを切り替えるには新しいセッションを作成してください。",
    ));
}

fn running(state: &AppState) -> bool {
    state
        .active_session
        .as_deref()
        .map(|sid| state.chat.engine.is_running(sid))
        .unwrap_or(false)
}

fn header(ui: &mut Ui, state: &mut AppState, colors: &ClayColors, action: &mut Action) {
    // Responsif: di lebar content compact, picker model dan tombol
    // sesi baru turun ke baris sendiri di bawah judul — sebaris penuh
    // akan terpotong keluar tepi kanan di jendela kecil. Di lebar
    // normal susunannya persis seperti sebelumnya.
    let compact = theme::is_compact_width(ui.available_width());
    ui.horizontal(|ui| {
        let title = state
            .active_title()
            .unwrap_or_else(|| state.tr("Chat", "Chat", "チャット"));
        ui.label(RichText::new(title).size(fs(ui, 22.0)).strong());

        if running(state) {
            ui.add_space(theme::SP_SM);
            // Denyut halus supaya jelas agent masih hidup, bukan macet.
            let t = ui.ctx().input(|i| i.time) as f32;
            let pulse = 0.6 + 0.4 * ((t * 2.5).sin() * 0.5 + 0.5);
            widgets::clay_pill(
                ui,
                colors,
                &state.tr("menjawab…", "answering…", "応答中…"),
                theme::with_alpha(colors.accent, pulse),
            );
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(120));
        }

        if !compact {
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
                // Satu dropdown saja: model dikelompokkan per provider, jadi
                // memilih model sekaligus memilih provider-nya.
                model_picker(ui, state, colors, action);
            });
        }
    });

    if compact {
        ui.add_space(theme::SP_SM);
        ui.horizontal(|ui| {
            model_picker(ui, state, colors, action);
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
        });
    }
}

/// Dropdown model gabungan: provider dan model dalam satu pilihan.
///
/// Model dikelompokkan per provider, jadi memilih model sekaligus memilih
/// provider-nya. Nama provider tetap bisa diklik untuk mengaktifkannya tanpa
/// memilih model (mis. provider yang daftar modelnya belum diambil).
///
/// Popupnya **manual** (`Area`), bukan `ComboBox`: popup ComboBox menutup
/// diri pada klik pertama, sehingga kotak cari di dalamnya tidak bisa diketik
/// sama sekali. Di sini popup hanya tertutup lewat pilihan model, tombol
/// "Ketik", Esc, atau klik di luar. Tombol ambil per-bagian TIDAK menutup
/// popup. "Ketik model…" tetap dialog tersendiri supaya bisa difokuskan
/// dengan andal.
fn model_picker(ui: &mut Ui, state: &mut AppState, colors: &ClayColors, action: &mut Action) {
    let current = if state.chat.model.trim().is_empty() {
        state.tr("model", "model", "モデル")
    } else if state.chat.provider_id == crate::ocengine::LOCAL_PROVIDER_ID {
        // Model lokal tersimpan sebagai entri `providerID/modelID`; tampilkan
        // nama terbacanya dari server, bukan id mentahnya.
        let entry = state.chat.model.trim().to_string();
        state
            .oc
            .models
            .iter()
            .find(|m| m.entry() == entry)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| {
                entry
                    .rsplit('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(entry.as_str())
                    .to_string()
            })
    } else {
        state.chat.model.clone()
    };
    // Provider aktif ditampilkan di tooltip, bukan menambah panjang label.
    let active_name = state
        .chat
        .providers
        .iter()
        .find(|p| p.id == state.chat.provider_id)
        .map(|p| p.name.clone())
        .unwrap_or_default();

    let rows = state.chat.providers.clone();
    let cur_pid = state.chat.provider_id.clone();
    let cur_model = state.chat.model.trim().to_string();

    let scale = theme::scale_of(ui.ctx());
    if state.chat.model_menu_open && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        state.chat.model_menu_open = false;
        state.chat.model_popup_rect = None;
    }

    let trigger = ui.add_sized(
        [230.0 * scale, 36.0 * scale],
        egui::Button::new(RichText::new(current).size(fs(ui, 13.0))),
    );
    if trigger.clicked() {
        state.chat.model_menu_open = !state.chat.model_menu_open;
        if state.chat.model_menu_open {
            state.chat.model_menu_focus = true;
            state.chat.model_query.clear();
        }
    }
    let hint = if active_name.is_empty() {
        state.tr(
            "Pilih model untuk chat.",
            "Pick a model to chat.",
            "チャットするモデルを選んでください。",
        )
    } else {
        format!("provider: {active_name}")
    };
    let trigger_rect = trigger.rect;
    trigger.on_hover_text(hint);

    if state.chat.model_menu_open {
        let popup_rect_prev = state.chat.model_popup_rect;
        let screen = ui.ctx().screen_rect();
        // Responsif: popup tidak boleh lebih lebar dari jendela —
        // di jendela kecil 340px selebar layar penuh.
        let popup_w =
            (340.0 * scale).min((screen.max.x - screen.min.x - 16.0).max(160.0));
        let max_x = (screen.max.x - popup_w - 8.0).max(screen.min.x + 8.0);
        let popup_x = (trigger_rect.right() - popup_w).clamp(screen.min.x + 8.0, max_x);
        let area_resp = egui::Area::new(egui::Id::new("model-picker-popup"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(popup_x, trigger_rect.bottom() + 4.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(colors.surface_raised)
                    .corner_radius(egui::CornerRadius::same(12))
                    .stroke(egui::Stroke::new(1.0f32, colors.shadow_light))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(popup_w);
                        let cari = state.tr(
                            "Cari model atau provider…",
                            "Search model or provider…",
                            "モデルまたはプロバイダーを検索…",
                        );
                        let search_resp = ui.add(
                            egui::TextEdit::singleline(&mut state.chat.model_query)
                                .hint_text(cari)
                                .desired_width(f32::INFINITY),
                        );
                        if state.chat.model_menu_focus {
                            search_resp.request_focus();
                            state.chat.model_menu_focus = false;
                        }
                        ui.separator();

            let q = state.chat.model_query.to_lowercase();
            let mut shown = 0usize;
            egui::ScrollArea::vertical()
                .id_salt("model-list")
                .max_height(300.0)
                .show(ui, |ui| {
                    for p in &rows {
                        // Model unik per provider: daftar + model utama.
                        let mut models: Vec<String> = Vec::new();
                        for m in p.models.iter().chain(std::iter::once(&p.model)) {
                            let m = m.trim();
                            if !m.is_empty() && !models.iter().any(|x| x.as_str() == m) {
                                models.push(m.to_string());
                            }
                        }
                        // Model yang sedang dipakai selalu muncul di provider
                        // aktif, walau server tidak lagi mencantumkannya.
                        if p.id == cur_pid
                            && !cur_model.is_empty()
                            && !models.iter().any(|x| x.as_str() == cur_model)
                        {
                            models.insert(0, cur_model.clone());
                        }
                        // Provider yang cocok menampilkan semua modelnya;
                        // selain itu hanya model yang cocok.
                        let nama_cocok =
                            !q.is_empty() && p.name.to_lowercase().contains(&q);
                        if !q.is_empty() && !nama_cocok {
                            models.retain(|m| m.to_lowercase().contains(&q));
                        }
                        if !q.is_empty() && !nama_cocok && models.is_empty() {
                            continue;
                        }

                        ui.horizontal(|ui| {
                            let label = if p.has_key {
                                RichText::new(&p.name).size(fs(ui, 13.0)).strong()
                            } else {
                                RichText::new(format!("{} \u{26A0}", p.name))
                                    .size(fs(ui, 13.0))
                                    .strong()
                                    .color(colors.danger)
                            };
                            if ui.selectable_label(p.id == cur_pid, label).clicked() {
                                *action = Action::SetProvider(p.id.clone());
                            }
                            // Tombol ambil PER BAGIAN: menyasar provider
                            // bagian ini (termasuk lokal), tidak mengganti
                            // provider aktif, dan tidak menutup menu —
                            // hanya pilihan model yang menutup menu.
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if widgets::clay_pill_button(
                                        ui,
                                        colors,
                                        &state.tr(
                                            "Ambil dari server",
                                            "Fetch from server",
                                            "サーバーから取得",
                                        ),
                                        colors.muted,
                                    )
                                    .clicked()
                                    {
                                        *action = Action::RefreshModels(p.id.clone());
                                    }
                                },
                            );
                        });
                        if models.is_empty() {
                            ui.label(
                                RichText::new(state.tr(
                                    "  belum ada model — ambil dari server",
                                    "  no models yet — fetch from server",
                                    "  モデルなし — サーバーから取得",
                                ))
                                .size(fs(ui, 11.5))
                                .color(colors.muted),
                            );
                        }
                        for m in models {
                            shown += 1;
                            let selected = p.id == cur_pid && m == cur_model;
                            let label_text =
                                if p.id == crate::ocengine::LOCAL_PROVIDER_ID {
                                    state
                                        .oc
                                        .models
                                        .iter()
                                        .find(|mm| mm.entry() == m)
                                        .map(|mm| mm.name.clone())
                                        .unwrap_or_else(|| {
                                            m.rsplit('/')
                                                .next()
                                                .filter(|s| !s.is_empty())
                                                .unwrap_or(m.as_str())
                                                .to_string()
                                        })
                                } else {
                                    m.clone()
                                };
                            if ui
                                .selectable_label(
                                    selected,
                                    RichText::new(format!("   {label_text}")).size(fs(ui, 13.0)),
                                )
                                .clicked()
                            {
                                // Popup ditutup di eksekusi aksi yang
                                // DIIZINKAN (lihat arm SetProviderModel):
                                // klik lintas-engine yang ditolak harus
                                // membiarkan popup terbuka.
                                *action = Action::SetProviderModel(p.id.clone(), m.clone());
                            }
                        }
                    }
                });
            if shown == 0 {
                let text = if rows.is_empty() {
                    state.tr(
                        "Belum ada provider. Tambahkan di tab Provider.",
                        "No providers yet. Add one in the Provider tab.",
                        "プロバイダーがありません。プロバイダータブで追加してください。",
                    )
                } else if q.is_empty() {
                    state.tr(
                        "Belum ada model. Ambil dari server atau ketik manual.",
                        "No models yet. Fetch them or type one manually.",
                        "モデルがありません。取得するか手動で入力してください。",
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
                        "\u{270E} Ketik model…",
                        "\u{270E} Type a model…",
                        "\u{270E} モデルを入力…",
                    ),
                    colors.accent,
                )
                .clicked()
                {
                    *action = Action::ManualModel;
                    state.chat.model_menu_open = false;
                }
            });
                        })
                    });
        state.chat.model_popup_rect = Some(area_resp.response.rect);

        // Klik di luar popup dan trigger menutup popup. Origin klik
        // dibandingkan dengan rect frame sebelumnya supaya klik yang membuka
        // popup (di trigger) dan klik di dalam popup tidak ikut menutupnya.
        let pressed_outside = ui.input(|i| {
            i.pointer.any_pressed()
                && i.pointer.press_origin().is_some_and(|p| {
                    !trigger_rect.contains(p)
                        && !popup_rect_prev.is_some_and(|r| r.contains(p))
                })
        });
        if pressed_outside {
            state.chat.model_menu_open = false;
            state.chat.model_popup_rect = None;
        }
    }

    // Dialog manual digambar di luar popup, jadi bisa diketik.
    manual_model_dialog(ui.ctx(), state, colors, action);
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

/// Perkiraan tinggi komposer di bawah daftar pesan (logical px, sebelum
/// skala teks): input + baris bantu + panel aktivitas + lampiran/reply.
///
/// Daftar pesan dan komposer berbagi satu kolom vertikal, jadi ruang ini harus
/// disisihkan. Tanpa itu panel aktivitas yang terbuka mendorong kotak chat
/// keluar layar. Angka-angka datar di sini (lampiran/saran skill selalu
/// satu baris perkiraan, padahal bisa membungkus) hanya PERKIRAAN frame
/// pertama untuk `min_height` panel — bukan jaminan anti-klip. Jaminan
/// tombol Kirim/Stop selalu tergambar adalah ScrollArea tengah di
/// `input_bar`, yang membuat isi bertumbuh bergulir internal berapa pun
/// perkiraan ini meleset.
fn composer_extra_height(ui: &Ui, state: &AppState) -> f32 {
    let scale = theme::scale_of(ui.ctx());
    let mut extra = 8.0;
    if state.chat.reply_target.is_some() {
        extra += 22.0;
    }
    if !state.chat.attachments.is_empty() {
        extra += 34.0;
    }
    // Saran skill muncul saat kata terakhir diawali '/'.
    if state
        .draft
        .split_whitespace()
        .next_back()
        .is_some_and(|w| w.starts_with('/'))
    {
        extra += 34.0;
    }
    if let Some(sid) = state.active_session.as_deref() {
        if !state.chat.steps_of(sid).is_empty() {
            extra += 56.0;
            if state.chat.steps_open {
                // Sama dengan batas ScrollArea di `activity_panel`, tapi
                // dikembalikan dalam satuan logical (dikali skala nanti).
                extra += 8.0
                    + (ui.ctx().screen_rect().height() * 0.22 / scale.max(0.01))
                        .clamp(80.0, 220.0);
            }
        }
    }
    extra
}

fn messages(ui: &mut Ui, state: &mut AppState, colors: &ClayColors) {
    // Komposer sudah mengambil ruangnya sebagai panel bawah.
    let avail = ui.available_height().max(0.0);
    // Pembukaan sesi selalu mendarat di bawah (syarat pengguna),
    // terlepas dari preferensi `auto_scroll`; preferensi itu tetap
    // yang mengatur stickiness selama sesi berjalan sesudahnya.
    let stick = state.chat.auto_scroll || state.chat.scroll_to_bottom_pending;
    let was_pending = state.chat.scroll_to_bottom_pending;
    // Salt per-pembukaan: sesi A yang ter-gulir ke atas tidak boleh
    // mewariskan offset/stuck-nya ke sesi B (atau ke pembukaan ulang
    // sesi yang sama). State egui untuk id yang baru ini segar —
    // `scroll_stuck_to_end = true` bawaan (egui 0.32.3
    // `scroll_area.rs` `State::default`), jadi stick di frame
    // pembuka menggeser offset ke bawah saat `end()` frame itu juga.
    let scroll_salt = (
        "chat-messages",
        state.active_session.clone().unwrap_or_default(),
        state.chat.scroll_nonce,
    );
    // Sumber pesan dari ASAL sesi, bukan picker: membalik picker tidak
    // boleh menukar riwayat yang terlihat (sesi lokal menampilkan pesan
    // server, sesi core menampilkan database Arka).
    let is_local = state.chat.session_is_local;
    if is_local {
        state.oc_ensure_local_loaded(ui.ctx());
    }

    let scroll_out = egui::ScrollArea::vertical()
        .max_height(avail)
        .auto_shrink([false, false])
        .id_salt(scroll_salt)
        .stick_to_bottom(stick)
        .show(ui, |ui| {
            // Sesi lokal menampilkan pesan server OpenCode; sesi biasa
            // menampilkan riwayat database Arka.
            let msgs = if is_local {
                state.chat.oc_messages.clone()
            } else {
                state.chat.messages.clone()
            };
            if msgs.is_empty() && !running(state) {
                if is_local {
                    oc_empty_state(ui, state, colors);
                } else {
                    empty_state(ui, state, colors);
                }
                return;
            }
            let mut reply_to: Option<String> = None;
            for m in &msgs {
                bubble::show(ui, colors, m, &mut reply_to);
            }
            if reply_to.is_some() {
                state.chat.reply_target = reply_to;
            }

            // Bubble streaming hanya untuk jalur core: jawaban lokal
            // parsial sudah tiba lewat snapshot `oc_messages`, sedangkan
            // buffer `streaming` jalur lokal selalu kosong — bubble ini
            // akan tampil sebagai indikator mengetik kosong di bawah
            // jawaban parsial. Jalur core tetap butuh indikator ini
            // sebelum token pertama tiba.
            if running(state) && !is_local {
                let text = state.chat.streaming.clone();
                bubble::streaming(ui, colors, &text);
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(120));
            }
        });

    // One-shot: pending hanya dibuang setelah frame ini terbukti
    // mendarat di bawah (offset akhir menyentuh max_offset, atau
    // konten lebih pendek dari viewport sehingga max_offset = 0).
    // Frame pembuka egui melukis dari offset lama (0 untuk state
    // segar) karena tinggi konten baru diketahui di `end()` —
    // pendaratan visualnya terlihat mulai frame berikutnya, dan
    // pemeriksaan ini memastikan tidak ada frame terbuang yang
    // menganggap sudah selesai. Sesudah bersih, gulir-usai-pengguna
    // tidak pernah ditarik paksa kembali ke bawah oleh pending.
    //
    // Pengecualian sesi lokal yang masih memuat: `open_session`
    // mengosongkan `oc_messages`/`oc_loaded_for`, jadi frame awal
    // hanya placeholder kosong dengan max_offset 0 — tanpa
    // penjaga ini pending luruh di frame pertama dan riwayat asli
    // yang tiba async lewat `Loaded` mendarat di atas (saat
    // `auto_scroll` mati). Penjaga hanya menahan pembersihan;
    // pemicu muat tetap jalan tiap frame di atas
    // (`oc_ensure_local_loaded`), dan handler `Loaded` — sukses
    // maupun gagal — sama-sama memasang
    // `oc_loaded_for = Some(sid)`, jadi sesi lokal yang memang
    // kosong/rusak tetap bersih pending-nya begitu selesai memuat.
    let lokal_masih_muat =
        state.chat.session_is_local && state.chat.oc_loaded_for != state.active_session;
    if state.chat.scroll_to_bottom_pending && !lokal_masih_muat {
        let max_offset = (scroll_out.content_size.y - scroll_out.inner_rect.height()).max(0.0);
        if scroll_out.state.offset.y >= max_offset - 0.5 {
            state.chat.scroll_to_bottom_pending = false;
        }
    }

    // Frame pembuka dengan salt segar melukis dari offset 0; koreksi
    // stick_to_bottom di `end()` baru terlihat di frame berikutnya.
    // Minta frame itu sekarang — bukan menunggu gerak mouse atau timer
    // 2 detik di `draw` — supaya pembukaan langsung mendarat di bawah.
    // Sesi lokal yang masih memuat tidak perlu: isinya placeholder.
    if was_pending && !lokal_masih_muat {
        ui.ctx().request_repaint();
    }

    if let Some(e) = &state.db_error {
        ui.label(RichText::new(e).size(fs(ui, 11.0)).color(colors.danger));
    }
}

/// Satu baris ringkas untuk label langkah yang panjang.
fn one_line(text: &str, max: usize) -> String {
    let joined: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if joined.chars().count() <= max {
        joined
    } else {
        let mut s: String = joined.chars().take(max).collect();
        s.push('…');
        s
    }
}

/// Panel aktivitas agent: daftar langkah, status, durasi, dan output yang bisa
/// dibuka. Padanan `ActivityPanel.kt` di Android.
fn activity_panel(ui: &mut Ui, state: &mut AppState, colors: &ClayColors) {
    let Some(sid) = state.active_session.clone() else {
        return;
    };
    let steps = state.chat.steps_of(&sid).to_vec();
    if steps.is_empty() {
        return;
    }
    let now = ui.ctx().input(|i| i.time);
    let running = steps.iter().any(|s| s.running);
    if running {
        // Durasi langkah berjalan harus tetap bertambah walau tidak ada
        // event baru dari agent.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    }
    let total = match (steps.first(), steps.last()) {
        (Some(first), Some(last)) => last.ended.unwrap_or(now) - first.started,
        _ => 0.0,
    };
    let open = state.chat.steps_open;
    let mut toggle_panel = false;
    let mut toggle_step: Option<usize> = None;

    widgets::clay_card(ui, colors, Some(colors.surface_raised), |ui| {
        ui.horizontal(|ui| {
            if running {
                ui.spinner();
            } else {
                ui.label(RichText::new("\u{2713}").size(fs(ui, 13.0)).color(colors.success));
            }
            let title = if running {
                state.tr("Mengerjakan…", "Working…", "作業中…")
            } else {
                state.tr("Selesai", "Done", "完了")
            };
            ui.label(
                RichText::new(title)
                    .size(fs(ui, 13.0))
                    .strong()
                    .color(if running { colors.accent } else { colors.on_surface }),
            );
            widgets::clay_pill(
                ui,
                colors,
                &format!(
                    "{} {} \u{00B7} {}",
                    steps.len(),
                    state.tr("langkah", "steps", "ステップ"),
                    fmt_duration(total)
                ),
                colors.muted,
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let arrow = if open { "\u{2303}" } else { "\u{2304}" };
                if ui
                    .add(
                        egui::Button::new(RichText::new(arrow).size(fs(ui, 13.0)))
                            .frame(false),
                    )
                    .clicked()
                {
                    toggle_panel = true;
                }
            });
        });

        if !open {
            return;
        }
        ui.add_space(theme::SP_XS);
        // Batasi juga terhadap tinggi jendela: di layar kecil panel tidak
        // boleh memakan seluruh komposer.
        let cap = (ui.ctx().screen_rect().height() * 0.22)
            .clamp(80.0, 220.0 * theme::scale_of(ui.ctx()));
        egui::ScrollArea::vertical()
            .id_salt("activity-steps")
            .max_height(cap)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (i, s) in steps.iter().enumerate() {
                    let key = format!("{sid}#{i}");
                    let dibuka = state.chat.open_steps.contains(&key);
                    let bisa_dibuka = !s.output.trim().is_empty();
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(if s.running { "\u{25D0}" } else { "\u{2713}" })
                                .size(fs(ui, 12.0))
                                .color(if s.running { colors.accent } else { colors.success }),
                        );
                        let text = RichText::new(one_line(&s.label, 70))
                            .size(fs(ui, 12.0))
                            .monospace()
                            .color(if s.running {
                                colors.on_surface
                            } else {
                                colors.muted
                            });
                        if ui
                            .add(egui::Button::new(text).frame(false))
                            .clicked()
                            && bisa_dibuka
                        {
                            toggle_step = Some(i);
                        }
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                ui.label(
                                    RichText::new(fmt_duration(s.duration(now)))
                                        .size(fs(ui, 11.0))
                                        .color(colors.muted),
                                );
                                if bisa_dibuka {
                                    let arrow = if dibuka { "\u{2303}" } else { "\u{2304}" };
                                    ui.label(
                                        RichText::new(arrow)
                                            .size(fs(ui, 10.0))
                                            .color(colors.muted),
                                    );
                                }
                            },
                        );
                    });
                    if dibuka && bisa_dibuka {
                        egui::Frame::new()
                            .fill(colors.background)
                            .corner_radius(egui::CornerRadius::same(8))
                            .inner_margin(egui::Margin::same(8))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(&s.output)
                                        .size(fs(ui, 11.0))
                                        .monospace()
                                        .color(colors.muted),
                                );
                            });
                    }
                    ui.add_space(theme::SP_XS);
                }
            });
    });

    if toggle_panel {
        state.chat.steps_open = !open;
    }
    if let Some(i) = toggle_step {
        let key = format!("{sid}#{i}");
        if !state.chat.open_steps.remove(&key) {
            state.chat.open_steps.insert(key);
        }
    }
    ui.add_space(theme::SP_XS);
}

fn input_bar(ui: &mut Ui, state: &mut AppState, colors: &ClayColors, action: &mut Action) {
    // Struktur komposer: satu unit visual. Bagian tengah yang bisa
    // BERTUMBUH (strip reply, saran skill, panel aktivitas, lampiran,
    // lalu baris kotak teks dengan tombol lampir "+" di kiri kotak
    // teks) bergulir di dalam ScrollArea sendiri, sedangkan strip aksi
    // ramping (centang auto-scroll + nama provider + Kirim/Stop dalam
    // SATU baris) selalu terpaku di bawahnya di dalam panel, tanpa
    // kartu pembungkus. Jadi sebesar apa pun gabungan isi tengah,
    // tombol Kirim tidak pernah terpotong keluar panel — ScrollArea
    // yang mengalah, bukan estimasi `composer_extra_height`.
    // Konsekuensinya tombol lampir ikut tergulir bersama baris kotak
    // teks di wilayah tengah: pada plafon panel ia bisa berada di
    // luar viewport gulir dan harus digulir terlihat, sedangkan
    // Kirim/Stop dan centang tidak pernah.
    //
    // Tinggi maksimum scroll = tinggi panel yang tersedia saat layout
    // dikurangi cadangan strip terpaku, difloor 48·s. Floor itu tetap
    // diturunkan dari baris kotak teks: baris itu memuat lampir 36·s
    // dan kotak teks 40·s berdampingan, jadi tingginya tetap
    // max(40·s, 36·s) = 40·s, plus margin 8·s = 48·s. Floor hanya
    // mengikat bila avail < cadangan+48·s; di bawah itu viewport
    // gulir tetap 48·s dan strip di bawahnya (44·s+4) dapat meluap
    // melewati clip panel — panel degeneratif yang plafonnya lebih
    // pendek dari 8 + 48·s + (44·s+4) memang tidak muat semuanya,
    // bukan tombolnya yang dikorbankan di tata letak normal.
    // `TextEdit` multiline di egui 0.32 memang mengalokasikan tinggi
    // seluruh isinya (`desired_inner_size.y = galley.size().y.max(desired_height)`
    // di builder.rs), tetapi di dalam ScrollArea alokasi itu adalah isi
    // guliran: ScrollArea sendiri tidak pernah melebihi `max_height`,
    // sisanya tergulir.
    let scale = theme::scale_of(ui.ctx());
    // Cadangan strip terpaku di bawah ScrollArea, ditelusur dari
    // tata letaknya (s = scale; SP_XS = 4 tak berskala, theme.rs:20;
    // item_spacing vertikal = SP_SM·s = 8·s, theme.rs:381): spacing
    // 8·s (sesudah ScrollArea) + add_space SP_XS 4 + tinggi baris
    // strip 36·s = 44·s + 4 persis — hanya SATU spacing. Baris strip
    // adalah SATU baris horizontal: tingginya max(tombol Kirim/Stop
    // 36·s, widgets.rs:143; centang interact_size.y 32·s,
    // theme.rs:383; label nama provider teks 11·s) = 36·s, jadi
    // centang dan Kirim sebaris dan sama-sama terpaku di luar
    // ScrollArea. Tanpa margin kartu, sinilah seluruh cadangan itu:
    // tidak ada kontributor lain di bawah ScrollArea. Angka inilah
    // yang menjaga SELURUH strip tetap di dalam panel.
    let action_reserve = 44.0 * scale + 4.0;
    let scroll_max = (ui.available_height() - action_reserve).max(48.0 * scale);
    let busy = running(state);
    let mut enter_send = false;

    egui::ScrollArea::vertical()
        .id_salt("composer-scroll")
        .max_height(scroll_max)
        .auto_shrink([false, true])
        .show(ui, |ui| {
    // Pill "membalas pesan …", sama seperti kutipan di Android. Klik silang
    // membatalkan reply sebelum pesan dikirim.
    if let Some(target) = state.chat.reply_target.clone() {
        let excerpt = state
            .chat
            .oc_messages
            .iter()
            .chain(state.chat.messages.iter())
            .find(|m| m.id == target)
            .map(|m| arka_core::agent::reply_excerpt(&m.content));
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

    activity_panel(ui, state, colors);

    // Lampiran yang menempel.
    if !state.chat.attachments.is_empty() {
        let mut remove: Option<usize> = None;
        ui.horizontal_wrapped(|ui| {
            for (i, a) in state.chat.attachments.iter().enumerate() {
                if widgets::clay_pill_button(
                    ui,
                    colors,
                    &format!("{} \u{00D7}", a.name),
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

    // Baris kotak teks: bagian terakhir wilayah gulir. Tombol lampir
    // "+" duduk di baris yang sama, di kiri kotak teks (tata letak
    // messenger klasik), jadi teks dan lampir terbaca sebagai satu
    // unit. Kirim/Stop TIDAK di baris ini — ia terpaku di strip bawah.
    let hint = state.tr(
        "Tulis pesan… (Enter kirim, Shift+Enter baris baru)",
        "Type a message… (Enter sends, Shift+Enter adds a line)",
        "メッセージを入力… (Enter で送信、Shift+Enter で改行)",
    );
    let resp = ui
        .horizontal(|ui| {
            let attach_w = 40.0 * scale;
            // Lebar kotak teks = lebar baris − lampir − spacing antar
            // widget (item_spacing.x = SP_SM·s = 8·s, theme.rs:381).
            // Dihitung dari lebar baris penuh SEBELUM lampir digambar,
            // supaya sisa lebar yang sudah dikurangi egui sesudah
            // lampir tidak terpotong dua kali.
            // Lantai lebar kotak teks diturunkan ke 72 supaya di
            // jendela sangat kecil baris lampir+teks tidak meluap
            // keluar panel; di lebar normal sisa ruangnya jauh di
            // atas lantai ini sehingga tidak berubah apa pun.
            let text_w =
                (ui.available_width() - attach_w - theme::SP_SM * scale).max(72.0);
            if ui
                .add(
                    egui::Button::new(RichText::new("+").size(fs(ui, 15.0)))
                        .fill(colors.surface)
                        .min_size(egui::Vec2::new(attach_w, 36.0 * scale)),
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
            ui.add_sized(
                [text_w, 40.0 * scale],
                egui::TextEdit::multiline(&mut state.draft)
                    .hint_text(hint)
                    .desired_rows(1)
                    .desired_width(text_w),
            )
        })
        .inner;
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
        enter_send = true;
    }
        });

    if enter_send {
        *action = Action::Send;
    }

    // Strip aksi ramping TERPAKU di luar ScrollArea, tanpa kartu
    // pembungkus: SATU baris horizontal — centang auto-scroll dan
    // nama provider di kiri, Kirim/Stop rata kanan. Karena strip ini
    // di luar ScrollArea, ia selalu tergambar di dalam panel selama
    // ScrollArea di atas tidak pernah mengambil ruang cadangannya.
    ui.add_space(theme::SP_XS);
    // Responsif: nama provider di strip hanya ditampilkan bila lebar
    // strip cukup — di jendela sempit label itu yang pertama
    // mengorbankan tombol Kirim/Stop ke luar panel.
    let strip_w = ui.available_width();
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
        if strip_w >= theme::NARROW_WIDTH && !state.chat.provider_id.is_empty() {
            let name = state
                .chat
                .providers
                .iter()
                .find(|p| p.id == state.chat.provider_id)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            ui.label(RichText::new(name).size(fs(ui, 11.0)).color(colors.muted));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let label = if busy {
                state.tr("Stop", "Stop", "停止")
            } else {
                state.tr("Kirim", "Send", "送信")
            };
            if widgets::clay_button(ui, colors, &label, true).clicked() {
                *action = if busy { Action::Stop } else { Action::Send };
            }
        });
    });
}

fn oc_empty_state(ui: &mut Ui, state: &mut AppState, colors: &ClayColors) {
    widgets::clay_card(ui, colors, None, |ui| {
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(state.tr("OpenCode (lokal)", "OpenCode (local)", "OpenCode（ローカル）"))
                    .size(fs(ui, 18.0))
                    .strong(),
            );
            ui.add_space(theme::SP_XS);
            ui.label(
                RichText::new(state.tr(
                    "Kirim pesan untuk memulai sesi OpenCode. Server menyala otomatis; pasang engine dulu di Setelan → OpenCode (engine) kalau belum.",
                    "Send a message to start an OpenCode session. The server starts automatically; install the engine first in Settings → OpenCode (engine) if needed.",
                    "メッセージを送ると OpenCode セッションが始まります。サーバーは自動で起動します。未インストールなら設定 → OpenCode（エンジン）でインストールしてください。",
                ))
                .size(fs(ui, 13.0))
                .color(colors.muted),
            );
        });
    });
}

fn empty_state(ui: &mut Ui, state: &mut AppState, colors: &ClayColors) {
    ui.add_space(theme::SP_XL);
    widgets::clay_card(ui, colors, None, |ui| {
        ui.vertical_centered(|ui| {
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

    // Provider lokal OpenCode: tidak lewat loop Arka dan tidak disimpan ke
    // riwayat database — server-nya sendiri yang menyimpan percakapan.
    // Sesi Arka ini dipetakan ke satu sesi OpenCode (lihat `ocengine`).
    // Dispatch mengikuti ASAL sesi (`session_is_local`), bukan picker:
    // sesi aktif selalu punya asal (ditetapkan saat dibuka/dibuat), dan
    // kunci picker di atas menjaga picker tetap seasal — cabang ini
    // adalah pengaman kedua bila picker terwarisi lain dari asal.
    if state.chat.session_is_local {
        if body.is_empty() && state.chat.attachments.is_empty() {
            return;
        }
        let attachments = std::mem::take(&mut state.chat.attachments);
        let reply_target = state.chat.reply_target.take();
        // Pengaman picker: sesi ber-asal lokal tetapi picker bukan lokal
        // (warisan) — nama model picker adalah nama model cloud, bukan
        // entri lokal; kosongkan supaya server memakai model bawaannya
        // (`model_entry` di bawah menjadi `None`).
        let model_now = if state.active_is_oc_local() {
            state.chat.model.clone()
        } else {
            String::new()
        };
        let _ = arka_core::session::set_model(
            &sid,
            crate::ocengine::LOCAL_PROVIDER_ID,
            &model_now,
        );

        let quote_excerpt: Option<String> = reply_target.as_ref().and_then(|target| {
            state
                .chat
                .oc_messages
                .iter()
                .chain(state.chat.messages.iter())
                .find(|m| &m.id == target)
                .map(|m| arka_core::agent::reply_excerpt(&m.content))
                .filter(|s| !s.trim().is_empty())
        });
        let prompt_body = if body.is_empty() {
            "Lihat lampiran berikut.".to_string()
        } else {
            body.clone()
        };
        let mut final_text = if let Some(q) = &quote_excerpt {
            let joined: String = q.split_whitespace().collect::<Vec<_>>().join(" ");
            let snippet: String = joined.chars().take(200).collect();
            format!("> Kutipan pesan sebelumnya:\n> {snippet}\n\n{prompt_body}")
        } else {
            prompt_body
        };
        // Isi berkas teks ikut di prompt (bukan sebagai data URI), sama
        // seperti jalur Arka biasa.
        for a in &attachments {
            if a.kind != "text" {
                continue;
            }
            if let Some(cuplikan) = read_text_prefix(std::path::Path::new(&a.path), 20_000) {
                final_text.push_str(&format!(
                    "\n\nIsi file `{}`:\n```\n{}\n```",
                    a.name, cuplikan
                ));
            }
        }

        // Bubble optimistis dari server; snapshot polling akan menimpanya
        // dengan pesan asli server (termasuk bubble ini).
        let att_names: Vec<String> = attachments.iter().map(|a| a.name.clone()).collect();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        state.chat.oc_messages.push(MsgView {
            id: format!("local-user-{nanos}"),
            role: "user".to_string(),
            content: body.clone(),
            created_at: 0,
            attachments: att_names,
            reply_to: reply_target.clone(),
            quote: quote_excerpt.clone(),
            tokens: 0,
        });

        state.draft.clear();
        let _ = arka_core::session::autotitle(&sid, &body);
        state.refresh_sessions();
        state.chat.streaming.clear();
        state.chat.activity.clear();
        state.chat.steps.remove(&sid);
        state
            .chat
            .open_steps
            .retain(|k| !k.starts_with(&format!("{sid}#")));
        state.chat.unread.remove(&sid);

        let model_entry = if model_now.contains('/') {
            Some(model_now.clone())
        } else if !model_now.trim().is_empty() {
            state
                .oc
                .models
                .iter()
                .find(|m| m.id == model_now || m.name == model_now)
                .map(|m| m.entry())
        } else {
            None
        };
        let local_atts: Vec<crate::ocengine::LocalAttachment> = attachments
            .iter()
            .filter(|a| a.kind != "text")
            .map(|a| crate::ocengine::LocalAttachment {
                path: std::path::PathBuf::from(&a.path),
                name: a.name.clone(),
                kind: a.kind.clone(),
            })
            .collect();
        let job = crate::ocengine::LocalChatJob {
            arka_session: sid.clone(),
            workspace: state.session_workspace().to_string_lossy().to_string(),
            text: final_text,
            attachments: local_atts,
            model_entry,
        };
        state.chat.engine.start_local_chat(job, ctx.clone());
        return;
    }

    let attachments = std::mem::take(&mut state.chat.attachments);
    let reply_target = state.chat.reply_target.take();
    if body.is_empty() && attachments.is_empty() {
        state.chat.reply_target = reply_target;
        return;
    }

    // Pengaman picker: sesi ber-asal core tetapi picker memilih
    // pseudo-provider lokal (warisan) — mengirim dengan pid lokal ke
    // engine core pasti gagal di tempat yang salah dan model lokal
    // tidak ada di jalur ini. Batalkan SEBELUM apa pun disimpan,
    // kembalikan lampiran/target balasan utuh seperti jalur gagal baca
    // riwayat di bawah; draf belum disentuh.
    if state.active_is_oc_local() {
        state.chat.attachments = attachments;
        state.chat.reply_target = reply_target;
        state.notify(state.tr(
            "Pesan tidak terkirim: provider lokal aktif untuk sesi core. Pilih provider cloud dulu.",
            "Message not sent: the local provider is active for a core session. Pick a cloud provider first.",
            "メッセージは送信されませんでした：コアセッションでローカルプロバイダーが有効です。先にクラウドプロバイダーを選択してください。",
        ));
        return;
    }

    // Riwayat dari database, bukan dari `state.chat.messages`: state UI bisa
    // masih berisi pesan sesi lain kalau pengguna baru pindah lalu langsung
    // mengirim. Riwayat dibaca SEBELUM pesan pengguna disimpan supaya
    // kegagalan baca membatalkan pengiriman saat belum ada yang tersimpan —
    // draft belum dibersihkan dan lampiran/target balasan dikembalikan utuh,
    // sama seperti jalur gagal `add_message_reply` di bawah. Pesan yang baru
    // disimpan kemudian ditambahkan dari nilai balikan `add_message_reply`:
    // bentuk `Message` yang sama dengan yang dibaca `session::messages` dari
    // baris yang sama, jadi tidak perlu pembacaan kedua. Pembacaan kedua yang
    // lama memakai `unwrap_or_default()` — gagal baca berarti riwayat kosong
    // tetap dikirim ke model.
    let mut history = match arka_core::session::messages(&sid) {
        Ok(v) => v,
        Err(e) => {
            state.chat.attachments = attachments;
            state.chat.reply_target = reply_target;
            state.db_error = Some(e.clone());
            state.notify(format!(
                "{}: {e}",
                state.tr(
                    "Pesan tidak terkirim karena riwayat sesi gagal dibaca",
                    "Message not sent because the session history could not be read",
                    "セッション履歴を読めなかったため、メッセージは送信されませんでした",
                )
            ));
            return;
        }
    };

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
        let mut view = MsgView::from_core(user_msg.clone());
        if let Some(target) = &reply_target {
            view.quote = state
                .chat
                .messages
                .iter()
                .find(|m| &m.id == target)
                .map(|m| arka_core::agent::reply_excerpt(&m.content));
        }
        state.chat.messages.push(view);
    }
    history.push(user_msg);
    state.draft.clear();
    let _ = arka_core::session::autotitle(&sid, &body);
    state.refresh_sessions();

    // Konteks berkas teks: model "melihat" isinya tanpa tool tambahan.
    let mut file_ctx = String::new();
    for a in &attachments {
        if a.kind != "text" {
            continue;
        }
        if let Some(cuplikan) = read_text_prefix(std::path::Path::new(&a.path), 20_000) {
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
    // Panel aktivitas mulai dari nol untuk turn baru; langkah lama tidak
    // boleh tercampur dengan yang sedang berjalan.
    state.chat.steps.remove(&sid);
    state
        .chat
        .open_steps
        .retain(|k| !k.starts_with(&format!("{sid}#")));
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
        state.chat.pick_dir = state.session_workspace();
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
//! Tab Setelan — M8.
//!
//! Tiga kelompok setelan sengaja dipisah sumbernya:
//!   * **Tampilan** (tema/font/bahasa) → `Persisted` (eframe Storage), karena
//!     dipakai sebelum database sempat dibuka;
//!   * **Agent & pemberitahuan** → [`Prefs`] di tabel `settings` (`arka_core`),
//!     supaya angka yang dipakai agent loop dan yang terlihat di UI sama;
//!   * **Lingkungan** → `AppPaths` + [`crate::sysinfo`] (dibaca di thread latar).
//!
//! Semua helper menerima `Lang` (Copy), bukan `&mut AppState`: kalau helper
//! memegang seluruh state sementara pemanggil juga meminjam `&mut state.prefs`,
//! Rust menolaknya. Memisahkan borrow per field juga membuat jelas setelan
//! mana yang sedang diubah.
//!
//! Semua teks wajib tiga bahasa lewat `tr`, termasuk pesan validasi.

use eframe::egui::{self, RichText, Ui};

use crate::gui::i18n::{tr, Lang};
use crate::gui::prefs::{NumError, NumSpec};
use crate::gui::state::{AppState, Modal};
use crate::gui::theme::{self, fs, ClayColors, FontScale, ThemeMode};
use crate::gui::widgets;
use crate::sysinfo::SysInfo;

pub fn show(ui: &mut Ui, state: &mut AppState, colors: &ClayColors) {
    let lang = state.lang;
    ui.label(
        RichText::new(tr(lang, "Setelan", "Settings", "設定"))
            .size(fs(ui, 22.0))
            .strong(),
    );
    ui.add_space(theme::SP_XS);
    ui.label(
        RichText::new(tr(
            lang,
            "Perubahan tersimpan saat Anda menekan Simpan.",
            "Changes are saved when you press Save.",
            "「保存」を押すと設定が保存されます。",
        ))
        .size(fs(ui, 12.0))
        .color(colors.muted),
    );
    ui.add_space(theme::SP_MD);

    state.ensure_sysinfo(ui.ctx());

    // Isi tab dibungkus ScrollArea vertikal supaya bagian bawah (tombol
    // Simpan, Workspace, Lingkungan, Tentang) tetap bisa dijangkau di
    // jendela yang pendek. Tanpa ini tab Setelan terpotong dan tidak bisa
    // digulir — sama seperti tab Chat/Provider/File/Terminal.
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            tampilan(ui, state, lang, colors);
            pemberitahuan(ui, state, lang, colors);
            agent(ui, state, lang, colors);
            mcp(ui, state, lang, colors);
            opencode_engine(ui, state, lang, colors);
            workspace(ui, state, lang, colors);
            lingkungan(ui, state, lang, colors);
            tentang(ui, state, lang, colors);

            ui.add_space(theme::SP_XL);
        });
}

// ── MCP ───────────────────────────────────────────────────────────────────

/// Server MCP yang dijalankan saat chat dimulai (tool-nya ikut ditawarkan ke
/// model). Disimpan di tabel `settings` sebagai JSON, sama dengan Android.
fn mcp(ui: &mut Ui, state: &mut AppState, lang: Lang, colors: &ClayColors) {
    ui.label(egui::RichText::new("MCP").size(fs(ui, 18.0)).strong());
    widgets::clay_card(ui, colors, None, |ui| {
        ui.label(
            RichText::new(tr(
                lang,
                "Server MCP dijalankan saat chat dimulai dan tool-nya ikut tersedia untuk model. Format: JSON array berisi name, command, args, env, enabled.",
                "MCP servers are started when a chat begins and their tools are offered to the model. Format: a JSON array of name, command, args, env, enabled.",
                "MCP サーバーはチャット開始時に起動され、そのツールがモデルに提供されます。形式: name, command, args, env, enabled の JSON 配列。",
            ))
            .size(fs(ui, 12.0))
            .color(colors.muted),
        );
        ui.add_space(theme::SP_XS);

        let mut text = state.mcp_draft.clone();
        let resp = ui.add(
            egui::TextEdit::multiline(&mut text)
                .code_editor()
                .desired_rows(8)
                .desired_width(f32::INFINITY)
                .hint_text(r#"[{"name":"rustudio","command":"rustudio","args":["mcp"],"enabled":true}]"#),
        );
        if resp.changed() {
            state.mcp_draft = text;
        }

        ui.add_space(theme::SP_XS);
        ui.horizontal(|ui| {
            if widgets::clay_button(
                ui,
                colors,
                &tr(lang, "Simpan MCP", "Save MCP", "MCPを保存"),
                true,
            )
            .clicked()
            {
                match serde_json::from_str::<Vec<arka_core::mcp::ServerConfig>>(&state.mcp_draft) {
                    Ok(list) => match arka_core::mcp::save_servers(&list) {
                        Ok(()) => {
                            state.mcp_draft = arka_core::mcp::servers_json_pretty();
                            state.mcp_status = Some(tr(
                                lang,
                                "Tersimpan. Berlaku untuk chat berikutnya.",
                                "Saved. Applies to the next chat.",
                                "保存しました。次のチャットから適用されます。",
                            ).to_string());
                        }
                        Err(e) => state.mcp_status = Some(e),
                    },
                    Err(e) => state.mcp_status = Some(format!("JSON tidak valid: {e}")),
                }
            }
            if widgets::clay_pill_button(
                ui,
                colors,
                &tr(lang, "Contoh rustudio", "rustudio example", "rustudio の例"),
                colors.accent,
            )
            .clicked()
            {
                let contoh = vec![arka_core::mcp::ServerConfig {
                    id: String::new(),
                    name: "rustudio".into(),
                    command: "rustudio".into(),
                    args: vec!["mcp".into()],
                    env: Vec::new(),
                    enabled: true,
                }];
                state.mcp_draft = serde_json::to_string_pretty(&contoh).unwrap_or_default();
            }
        });
        if let Some(status) = &state.mcp_status {
            ui.add_space(theme::SP_XS);
            ui.label(
                RichText::new(status)
                    .size(fs(ui, 12.0))
                    .color(colors.accent),
            );
        }
    });
}

// ── OpenCode (engine) ───────────────────────────────────────────────────────

/// Kartu engine OpenCode lokal: pasang/mulai/mati/perbarui server, tes chat,
/// dan login browser OpenCode Console. Padanan kartu yang sama di Android.
fn opencode_engine(ui: &mut Ui, state: &mut AppState, lang: Lang, colors: &ClayColors) {
    ui.add_space(theme::SP_MD);
    ui.label(
        egui::RichText::new(tr(lang, "OpenCode (engine)", "OpenCode (engine)", "OpenCode（エンジン）"))
            .size(fs(ui, 18.0))
            .strong(),
    );
    state.oc_refresh(ui.ctx(), false);

    let st = state.oc.status.clone();
    let installed = st.as_ref().is_some_and(|s| s.installed);
    let running = st.as_ref().is_some_and(|s| s.running);
    let healthy = st.as_ref().is_some_and(|s| s.healthy);
    let busy = state.oc.busy() || state.oc.test_busy;
    let latest = state.oc.latest.clone();
    let update_available = latest.as_ref().is_some_and(|l| l.update_available);

    widgets::clay_card(ui, colors, None, |ui| {
        let installed_text = match &st {
            None => tr(lang, "Memeriksa engine…", "Checking engine…", "エンジンを確認中…").to_string(),
            Some(s) if s.installed => tr(
                lang,
                &format!("Terpasang: v{}", s.version.as_deref().unwrap_or("?")),
                &format!("Installed: v{}", s.version.as_deref().unwrap_or("?")),
                &format!("インストール済み: v{}", s.version.as_deref().unwrap_or("?")),
            ),
            Some(_) => tr(
                lang,
                "Belum terpasang (unduhan engine besar dari registry npm).",
                "Not installed (a large engine download from the npm registry).",
                "未インストール（npm レジストリから大きなエンジンをダウンロードします）。",
            )
            .to_string(),
        };
        ui.label(RichText::new(installed_text).size(fs(ui, 13.5)).strong());

        let server_text = match &st {
            None => String::new(),
            Some(s) if !s.running => {
                tr(lang, "Server: mati", "Server: stopped", "サーバー: 停止中").to_string()
            }
            Some(s) if s.healthy => tr(
                lang,
                &format!("Server: berjalan & sehat di port {}", s.port),
                &format!("Server: running & healthy on port {}", s.port),
                &format!("サーバー: ポート {} で実行中", s.port),
            ),
            Some(s) => tr(
                lang,
                &format!("Server: proses hidup, belum sehat di port {}", s.port),
                &format!("Server: process alive, not healthy yet on port {}", s.port),
                &format!("サーバー: プロセスは実行中ですが未応答です（ポート {}）", s.port),
            ),
        };
        if !server_text.is_empty() {
            ui.label(RichText::new(server_text).size(fs(ui, 12.0)).color(colors.muted));
        }
        // Child serve kita hidup tapi tidak terikat Job Object (C-2):
        // tanpa peringatan ini kegagalan penempelan job tak terlihat,
        // padahal proses turunannya bisa bertahan setelah Arka tutup.
        // Stop tetap aman — pohonnya dimatikan lewat taskkill.
        if let Some(s) = &st {
            if s.running && !s.job_attached {
                ui.label(
                    RichText::new(tr(
                        lang,
                        "Peringatan: proses server tidak terikat Job Object; proses turunannya bisa bertahan setelah Arka ditutup. Mematikan server memakai taskkill pohon proses.",
                        "Warning: the server process is not attached to a Job Object; its child processes may survive after Arka closes. Stopping uses a process-tree taskkill.",
                        "警告: サーバープロセスが Job Object にアタッチされていません。子プロセスが Arka 終了後も残る可能性があります。停止時はプロセスツリーを taskkill で終了します。",
                    ))
                    .size(fs(ui, 12.0))
                    .color(colors.danger),
                );
            }
        }
        ui.label(
            RichText::new(tr(
                lang,
                "Provider dari tab Provider disinkronkan otomatis ke OpenCode saat server dimulai.",
                "Providers from the Provider tab are synced to OpenCode automatically at server start.",
                "プロバイダータブのプロバイダーはサーバー起動時に自動で OpenCode に同期されます。",
            ))
            .size(fs(ui, 12.0))
            .color(colors.muted),
        );

        if let Some(l) = &latest {
            let text = if l.update_available {
                tr(
                    lang,
                    &format!("Pembaruan tersedia: v{}", l.latest),
                    &format!("Update available: v{}", l.latest),
                    &format!("更新あり: v{}", l.latest),
                )
            } else {
                tr(
                    lang,
                    &format!("Engine sudah versi terbaru (v{})", l.latest),
                    &format!("Engine is up to date (v{})", l.latest),
                    &format!("エンジンは最新です（v{}）", l.latest),
                )
            };
            ui.label(
                RichText::new(text)
                    .size(fs(ui, 12.0))
                    .color(if l.update_available {
                        colors.accent
                    } else {
                        colors.muted
                    }),
            );
        }

        if let Some((pct, label)) = &state.oc.progress {
            ui.add_space(theme::SP_XS);
            ui.add(
                egui::ProgressBar::new((*pct as f32 / 100.0).clamp(0.0, 1.0))
                    .text(format!("{label} ({pct}%)")),
            );
        }

        ui.add_space(theme::SP_SM);
        // horizontal_wrapped: tombol tidak boleh berdesakan sampai teksnya
        // patah per huruf di jendela sempit (bug yang sama di Android).
        ui.horizontal_wrapped(|ui| {
            if widgets::clay_button(
                ui,
                colors,
                &tr(lang, "Pasang engine", "Install engine", "エンジンをインストール"),
                !busy && !installed,
            )
            .clicked()
            {
                state.oc_install(ui.ctx());
            }
            if running {
                if widgets::clay_button(
                    ui,
                    colors,
                    &tr(lang, "Matikan server", "Stop server", "サーバーを停止"),
                    !busy,
                )
                .clicked()
                {
                    state.oc_stop_server(ui.ctx());
                }
            } else if widgets::clay_button(
                ui,
                colors,
                &tr(lang, "Mulai server", "Start server", "サーバーを開始"),
                !busy && installed,
            )
            .clicked()
            {
                state.oc_start_server(ui.ctx());
            }
            if widgets::clay_button(
                ui,
                colors,
                &tr(lang, "Segarkan", "Refresh", "更新"),
                !busy,
            )
            .clicked()
            {
                state.oc_refresh(ui.ctx(), true);
            }
        });
        // Baris sendiri untuk perbarui, sama seperti perbaikan di Android.
        ui.horizontal_wrapped(|ui| {
            if widgets::clay_button(
                ui,
                colors,
                &tr(lang, "Perbarui engine", "Update engine", "エンジンを更新"),
                !busy && update_available,
            )
            .clicked()
            {
                state.oc_update(ui.ctx());
            }
            if update_available {
                ui.label(
                    RichText::new(tr(
                        lang,
                        "Unduh versi terbaru dari registry npm.",
                        "Download the latest version from the npm registry.",
                        "npm レジストリから最新版をダウンロードします。",
                    ))
                    .size(fs(ui, 11.5))
                    .color(colors.muted),
                );
            }
        });

        if let Some(s) = &st {
            if !s.log_tail.trim().is_empty() {
                ui.add_space(theme::SP_XS);
                egui::ScrollArea::vertical()
                    .id_salt("opencode-serve-log")
                    .max_height(110.0 * theme::scale_of(ui.ctx()))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(s.log_tail.trim())
                                .size(fs(ui, 10.5))
                                .monospace()
                                .color(colors.muted),
                        );
                    });
            }
        }

        ui.add_space(theme::SP_MD);
        ui.label(
            RichText::new(tr(
                lang,
                "Tes chat langsung ke OpenCode:",
                "Test chat directly to OpenCode:",
                "OpenCode への直接チャットテスト:",
            ))
            .size(fs(ui, 13.5))
            .strong(),
        );
        ui.add_space(theme::SP_XS);
        ui.add(
            egui::TextEdit::singleline(&mut state.oc.test_prompt)
                .hint_text(tr(lang, "Tulis pesan tes…", "Type a test prompt…", "テストメッセージを入力…"))
                .desired_width(f32::INFINITY),
        );
        ui.horizontal_wrapped(|ui| {
            let test_label = if state.oc.test_busy {
                tr(lang, "Menunggu…", "Waiting…", "待機中…").to_string()
            } else {
                tr(lang, "Kirim ke OpenCode", "Send to OpenCode", "OpenCode に送信").to_string()
            };
            if widgets::clay_button(
                ui,
                colors,
                &test_label,
                !busy && healthy && !state.oc.test_prompt.trim().is_empty(),
            )
            .clicked()
            {
                state.oc_test_chat(ui.ctx());
            }
            if !healthy {
                ui.label(
                    RichText::new(tr(
                        lang,
                        "Nyalakan server dulu untuk tes chat.",
                        "Start the server first to test chat.",
                        "チャットテストには先にサーバーを起動してください。",
                    ))
                    .size(fs(ui, 11.5))
                    .color(colors.muted),
                );
            }
        });
        if !state.oc.test_reply.trim().is_empty() {
            ui.add_space(theme::SP_XS);
            egui::ScrollArea::vertical()
                .id_salt("opencode-test-reply")
                .max_height(110.0 * theme::scale_of(ui.ctx()))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(state.oc.test_reply.trim())
                            .size(fs(ui, 12.0))
                            .color(colors.on_surface),
                    );
                });
        }

        ui.add_space(theme::SP_MD);
        ui.label(
            RichText::new(tr(
                lang,
                "Login OpenCode Console:",
                "OpenCode Console login:",
                "OpenCode コンソールログイン:",
            ))
            .size(fs(ui, 13.5))
            .strong(),
        );
        ui.add_space(theme::SP_XS);
        if state.oc.oauth_attempt.is_none() {
            if widgets::clay_button(
                ui,
                colors,
                &tr(
                    lang,
                    "Login OpenCode Console",
                    "OpenCode Console login",
                    "OpenCode コンソールにログイン",
                ),
                healthy && !busy,
            )
            .clicked()
            {
                state.oc_begin_login(ui.ctx());
            }
            if !healthy {
                ui.label(
                    RichText::new(tr(
                        lang,
                        "Login butuh server berjalan.",
                        "Login needs the server running.",
                        "ログインにはサーバーの起動が必要です。",
                    ))
                    .size(fs(ui, 11.5))
                    .color(colors.muted),
                );
            }
            if !state.oc.oauth_status.trim().is_empty() {
                ui.label(
                    RichText::new(state.oc.oauth_status.clone())
                        .size(fs(ui, 12.0))
                        .color(colors.accent),
                );
            }
        } else {
            if !state.oc.oauth_status.trim().is_empty() {
                ui.label(
                    RichText::new(state.oc.oauth_status.clone())
                        .size(fs(ui, 12.0))
                        .color(colors.accent),
                );
            }
            let is_code_mode = state
                .oc
                .oauth_attempt
                .as_ref()
                .is_some_and(|a| a.mode == "code");
            if is_code_mode {
                ui.add(
                    egui::TextEdit::singleline(&mut state.oc.oauth_code)
                        .hint_text(tr(
                            lang,
                            "Kode dari browser",
                            "Code from the browser",
                            "ブラウザのコード",
                        ))
                        .desired_width(f32::INFINITY),
                );
                ui.horizontal_wrapped(|ui| {
                    if widgets::clay_button(
                        ui,
                        colors,
                        &tr(lang, "Selesaikan login", "Finish login", "ログインを完了"),
                        !state.oc.oauth_code.trim().is_empty(),
                    )
                    .clicked()
                    {
                        state.oc_complete_login(ui.ctx());
                    }
                    if widgets::clay_pill_button(
                        ui,
                        colors,
                        &tr(lang, "Batal", "Cancel", "キャンセル"),
                        colors.muted,
                    )
                    .clicked()
                    {
                        state.oc_cancel_login(ui.ctx());
                    }
                });
            } else if widgets::clay_pill_button(
                ui,
                colors,
                &tr(lang, "Batal", "Cancel", "キャンセル"),
                colors.muted,
            )
            .clicked()
            {
                state.oc_cancel_login(ui.ctx());
            }
        }
    });
}

// ── Tampilan ──────────────────────────────────────────────────────────────

fn tampilan(ui: &mut Ui, state: &mut AppState, lang: Lang, colors: &ClayColors) {
    ui.label(egui::RichText::new("◐  Tampilan").size(fs(ui, 18.0)).strong());
    widgets::clay_card(ui, colors, None, |ui| {
        label_icon(ui, lang, "Tema", "Theme", "テーマ", "◐");
        choice_row(
            ui,
            lang,
            colors,
            ThemeMode::ALL,
            |m, l| match m {
                ThemeMode::System => tr(l, "Ikuti sistem", "Follow system", "システムに従う"),
                ThemeMode::Dark => tr(l, "Gelap", "Dark", "ダーク"),
                ThemeMode::Light => tr(l, "Terang", "Light", "ライト"),
            },
            &mut state.theme,
            |_, _| None,
            // Tema ikut disimpan ke database (kunci `theme`) supaya versi
            // Android membaca pilihan yang sama; `apply_prefs` menuliskannya.
            |m, _| state.prefs.theme = theme_key(m).to_string(),
        );

        ui.add_space(theme::SP_MD);
        label_icon(ui, lang, "Ukuran teks", "Text size", "文字サイズ", "✎");
        choice_row(
            ui,
            lang,
            colors,
            FontScale::ALL,
            |m, l| match m {
                FontScale::Small => tr(l, "Kecil", "Small", "小"),
                FontScale::Medium => tr(l, "Sedang", "Medium", "中"),
                FontScale::Large => tr(l, "Besar", "Large", "大"),
            },
            &mut state.font_scale,
            |_, _| None,
            |m, _| state.prefs.font_size = font_key(m).to_string(),
        );
        ui.label(
            RichText::new(format!("{}x", state.font_scale.factor()))
                .size(fs(ui, 12.0))
                .color(colors.muted),
        );

        ui.add_space(theme::SP_MD);
        label_icon(ui, lang, "Bahasa", "Language", "言語", "Aa");
        choice_row(
            ui,
            lang,
            colors,
            Lang::ALL,
            |l, _| l.native().to_string(),
            &mut state.lang,
            |_, _| None,
            |l, _| state.prefs.language = l.key().to_string(),
        );
    });
}

/// Kunci database untuk satu tema (dipakai bersama `apply_prefs`).
pub fn theme_key(m: ThemeMode) -> &'static str {
    match m {
        ThemeMode::System => "system",
        ThemeMode::Dark => "dark",
        ThemeMode::Light => "light",
    }
}

pub fn font_key(f: FontScale) -> &'static str {
    match f {
        FontScale::Small => "small",
        FontScale::Medium => "medium",
        FontScale::Large => "large",
    }
}

fn label(ui: &mut Ui, lang: Lang, id: &str, en: &str, ja: &str) {
    label_icon(ui, lang, id, en, ja, "");
}

fn label_icon(ui: &mut Ui, lang: Lang, id: &str, en: &str, ja: &str, icon: &str) {
    ui.horizontal(|ui| {
        if !icon.is_empty() {
            ui.label(RichText::new(icon).size(fs(ui, 14.0)));
        }
        ui.label(
            RichText::new(tr(lang, id, en, ja))
                .size(fs(ui, 14.0))
                .strong(),
        );
    });
    ui.add_space(theme::SP_XS);
}

/// Satu baris tombol pilihan (eksklusif) + pesan validasi di bawahnya.
///
/// `valid` menerima nilai **calon** pilihan, bukan nilai yang sedang aktif:
/// tombol yang diklik harus langsung memberi tahu kalau pilihannya tidak
/// bisa dipakai (mis. folder yang tidak bisa dibuat), tanpa menunggu Simpan.
#[allow(clippy::too_many_arguments)] // 6 parameter teks/ Borrow dipisah; lihat toggle.
fn choice_row<T: Copy + PartialEq>(
    ui: &mut Ui,
    lang: Lang,
    colors: &ClayColors,
    all: impl IntoIterator<Item = T>,
    text: impl Fn(T, Lang) -> String,
    current: &mut T,
    valid: impl Fn(T, Lang) -> Option<String>,
    mut on_pick: impl FnMut(T, Lang),
) {
    let mut error: Option<String> = None;
    ui.horizontal(|ui| {
        for item in all {
            let active = item == *current;
            let label = text(item, lang);
            let btn = egui::Button::new(RichText::new(label).size(fs(ui, 13.0)).color(if active {
                colors.accent
            } else {
                colors.on_surface
            }))
            .fill(if active {
                colors.accent_soft
            } else {
                colors.surface_raised
            });
            if ui.add(btn).clicked() {
                if let Some(e) = valid(item, lang) {
                    error = Some(e);
                } else {
                    *current = item;
                    on_pick(item, lang);
                }
            }
        }
    });
    if let Some(e) = error {
        ui.add_space(theme::SP_XS);
        ui.label(RichText::new(e).size(fs(ui, 11.5)).color(colors.danger));
    }
}

// ── Pemberitahuan & latar belakang ─────────────────────────────────────────

fn pemberitahuan(ui: &mut Ui, state: &mut AppState, lang: Lang, colors: &ClayColors) {
    ui.add_space(theme::SP_MD);
    widgets::section(
        ui,
        colors,
        &tr(lang, "Pemberitahuan", "Notifications", "通知"),
    );
    widgets::clay_card(ui, colors, None, |ui| {
        toggle(
            ui,
            lang,
            colors,
            &mut state.prefs.notifications,
            "Notifikasi saat balasan selesai",
            "Notify when a reply finishes",
            "応答完了時に通知",
            "Muncul hanya bila jendela tidak sedang fokus.",
            "Only shown when the window is not focused.",
            "ウィンドウにフォーカスがない時のみ表示します。",
            "✓",
        );
        toggle(
            ui,
            lang,
            colors,
            &mut state.prefs.background_run,
            "Jalan di latar belakang",
            "Run in background",
            "バックグラウンドで実行",
            "Tombol X menyembunyikan jendela ke tray, aplikasi tetap hidup.",
            "The X button hides the window to the tray; the app keeps running.",
            "× ボタンでトレイに隠し、アプリは実行を続けます。",
            "◐",
        );
        toggle(
            ui,
            lang,
            colors,
            &mut state.chat.auto_scroll,
            "Gulir otomatis ke pesan terbaru",
            "Auto-scroll to the latest message",
            "最新メッセージへ自動スクロール",
            "",
            "",
            "",
            "→",
        );
    });
}

#[allow(clippy::too_many_arguments)]
fn toggle(
    ui: &mut Ui,
    lang: Lang,
    colors: &ClayColors,
    value: &mut bool,
    id: &str,
    en: &str,
    ja: &str,
    hint_id: &str,
    hint_en: &str,
    hint_ja: &str,
    icon: &str,
) {
    let label = tr(lang, id, en, ja);
    ui.horizontal(|ui| {
        if !icon.is_empty() {
            ui.label(
                RichText::new(icon)
                    .size(fs(ui, 14.0))
                    .color(colors.accent),
            );
        }
        ui.checkbox(
            value,
            RichText::new(label)
                .size(fs(ui, 14.0))
                .color(colors.on_surface),
        );
    });
    if !hint_id.is_empty() {
        ui.add_space(theme::SP_XS);
        ui.label(
            RichText::new(tr(lang, hint_id, hint_en, hint_ja))
                .size(fs(ui, 11.5))
                .color(colors.muted),
        );
    }
    ui.add_space(theme::SP_SM);
}

// ── Angka agent & system prompt ────────────────────────────────────────────

fn agent(ui: &mut Ui, state: &mut AppState, lang: Lang, colors: &ClayColors) {
    ui.add_space(theme::SP_MD);
    ui.label(egui::RichText::new("⚙  Agent").size(fs(ui, 18.0)).strong());
    // Bandingkan terhadap snapshot **saat terakhir disimpan** (`prefs_saved`),
    // bukan clone yang diambil di frame yang sama — clone lalu dibandingkan
    // dengan dirinya sendiri selalu sama, jadi label "belum simpan" tidak
    // pernah muncul. Snapshot diperbarui di `simpan_sekarang` dan `reset`.
    let dirty = state.prefs_saved != state.prefs;

    widgets::clay_card(ui, colors, None, |ui| {
        num(
            ui,
            lang,
            colors,
            "Batas putaran tool",
            "Tool round limit",
            "ツール実行回数の上限",
            &mut state.prefs.max_tool_rounds,
            NumSpec::ROUNDS,
            "⚙",
        );
        num(
            ui,
            lang,
            colors,
            "Batas output tool (karakter)",
            "Tool output limit (characters)",
            "ツール出力上限 (文字)",
            &mut state.prefs.tool_output_chars,
            NumSpec::OUTPUT,
            "≡",
        );
        num(
            ui,
            lang,
            colors,
            "Batas waktu balasan (detik)",
            "Reply timeout (seconds)",
            "応答タイムアウト (秒)",
            &mut state.prefs.chat_timeout_secs,
            NumSpec::TIMEOUT,
            "●",
        );
        num(
            ui,
            lang,
            colors,
            "Batas waktu perintah (detik)",
            "Command timeout (seconds)",
            "コマンドのタイムアウト (秒)",
            &mut state.prefs.tool_timeout_secs,
            NumSpec::TOOL_TIMEOUT,
            "■",
        );

        ui.add_space(theme::SP_MD);
        toggle(
            ui,
            lang,
            colors,
            &mut state.prefs.auto_summary,
            "Ringkas riwayat otomatis",
            "Auto-summarize history",
            "履歴を自動要約",
            "",
            "",
            "",
            "✎",
        );

        ui.add_space(theme::SP_SM);
        label_icon(
            ui,
            lang,
            "System prompt",
            "System prompt",
            "システムプロンプト",
            "→",
        );
        ui.label(
            RichText::new(tr(
                lang,
                "Kosong = pakai prompt bawaan platform.",
                "Leave empty to use the platform default prompt.",
                "空欄の場合は既定のプロンプトを使用します。",
            ))
            .size(fs(ui, 11.5))
            .color(colors.muted),
        );
        ui.add_space(theme::SP_XS);
        let hint = tr(
            lang,
            " Instruksi khusus untuk agent…",
            " Custom agent instructions…",
            " エージェントへの指示…",
        );
        ui.add_sized(
            [ui.available_width(), 110.0 * theme::scale_of(ui.ctx())],
            egui::TextEdit::multiline(&mut state.prefs.system_prompt)
                .hint_text(hint)
                .font(egui::TextStyle::Monospace),
        );

        ui.add_space(theme::SP_MD);
        ui.horizontal(|ui| {
            if widgets::clay_button(ui, colors, &tr(lang, "Simpan", "Save", "保存"), true).clicked()
            {
                simpan_sekarang(state);
            }
            if widgets::clay_button(
                ui,
                colors,
                &tr(
                    lang,
                    "Kembalikan ke bawaan",
                    "Reset to defaults",
                    "既定に戻す",
                ),
                true,
            )
            .clicked()
            {
                state.prefs.reset();
                state.prefs_saved = state.prefs.clone();
            }
            if dirty {
                ui.label(
                    RichText::new(tr(
                        lang,
                        "Ada perubahan belum disimpan",
                        "Unsaved changes",
                        "未保存の変更があります",
                    ))
                    .size(fs(ui, 11.5))
                    .color(colors.danger),
                );
            }
        });
    });
}

#[allow(clippy::too_many_arguments)] // id/en/ja dipisah supaya wajib tiga bahasa.
fn num(
    ui: &mut Ui,
    lang: Lang,
    colors: &ClayColors,
    id: &str,
    en: &str,
    ja: &str,
    raw: &mut String,
    spec: NumSpec,
    icon: &str,
) {
    let parsed = spec.parse(raw);
    ui.horizontal(|ui| {
        if !icon.is_empty() {
            ui.label(
                RichText::new(icon)
                    .size(fs(ui, 14.0))
                    .color(colors.accent),
            );
        }
        ui.label(
            RichText::new(tr(lang, id, en, ja))
                .size(fs(ui, 13.5))
                .color(colors.on_surface),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let w = 120.0 * theme::scale_of(ui.ctx());
            ui.add_sized(
                [w, 28.0 * theme::scale_of(ui.ctx())],
                egui::TextEdit::singleline(raw),
            );
        });
    });
    let text = match parsed {
        Ok(n) => tr(
            lang,
            &format!("Rentang {}–{}. Dipakai: {n}.", spec.min, spec.max),
            &format!("Range {}–{}. Effective: {n}.", spec.min, spec.max),
            &format!("範囲 {}～{}。有効値: {n}。", spec.min, spec.max),
        ),
        Err(e) => num_error(lang, spec, e),
    };
    ui.label(
        RichText::new(text)
            .size(fs(ui, 11.0))
            .color(if parsed.is_err() {
                colors.danger
            } else {
                colors.muted
            }),
    );
    ui.add_space(theme::SP_XS);
}

fn num_error(lang: Lang, spec: NumSpec, e: NumError) -> String {
    let (id, en, ja) = match e {
        NumError::Empty => (
            format!("Kosong — dipakai bawaan {}.", spec.default),
            format!("Empty — using default {}.", spec.default),
            format!("空欄 — 既定値 {} を使用。", spec.default),
        ),
        NumError::NotNumber => (
            format!("Harus angka {}–{}.", spec.min, spec.max),
            format!("Must be a number {}–{}.", spec.min, spec.max),
            format!("{}～{} の数値を入力してください。", spec.min, spec.max),
        ),
        NumError::TooSmall => (
            format!("Terlalu kecil (min {}).", spec.min),
            format!("Too small (min {}).", spec.min),
            format!("小さすぎます (最小 {})。", spec.min),
        ),
        NumError::TooLarge => (
            format!("Terlalu besar (maks {}).", spec.max),
            format!("Too large (max {}).", spec.max),
            format!("大きすぎます (最大 {})。", spec.max),
        ),
    };
    tr(lang, &id, &en, &ja)
}

/// Tulis `Prefs` ke DB, lalu terapkan efek yang tidak boleh menunggu restart:
/// folder kerja, auto-scroll, dan centang menu tray (lewat `apply_prefs`).
pub fn simpan_sekarang(state: &mut AppState) {
    if let Err(e) = state.prefs.save() {
        state.notice = Some(e);
        return;
    }
    state.prefs_saved = state.prefs.clone();
    // Auto-scroll tidak ada di `Prefs` (sumbernya `Persisted`), jadi tulis
    // sendiri supaya start berikutnya membaca nilai yang sama.
    arka_core::settings::set(
        "auto_scroll",
        if state.chat.auto_scroll {
            "true"
        } else {
            "false"
        },
    )
    .ok();
    match state.apply_workspace() {
        Ok(dir) => {
            state.files.invalidate();
            state.chat.pick_dir = dir.clone();
            state.notice = Some(state.tr(
                &format!("Setelan tersimpan. Folder kerja: {}", dir.display()),
                &format!("Settings saved. Workspace: {}", dir.display()),
                &format!("設定を保存しました。ワークスペース: {}", dir.display()),
            ));
        }
        Err(e) => state.notice = Some(e),
    }
    super::super::apply_prefs(state);
}

// ── Workspace ──────────────────────────────────────────────────────────────

fn workspace(ui: &mut Ui, state: &mut AppState, lang: Lang, colors: &ClayColors) {
    ui.add_space(theme::SP_MD);
    widgets::section(
        ui,
        colors,
        &tr(lang, "Folder kerja", "Workspace", "ワークスペース"),
    );
    let hint = state.workspace().display().to_string();
    widgets::clay_card(ui, colors, Some(colors.surface_raised), |ui| {
        ui.label(
            RichText::new(tr(
                lang,
                "Path Windows. Kosong = folder bawaan.",
                "A Windows path. Leave empty for the default folder.",
                "Windows のパス。空欄なら既定フォルダー。",
            ))
            .size(fs(ui, 11.5))
            .color(colors.muted),
        );
        ui.add_space(theme::SP_XS);
        ui.add_sized(
            [ui.available_width(), 30.0 * theme::scale_of(ui.ctx())],
            egui::TextEdit::singleline(&mut state.prefs.workspace_path).hint_text(hint),
        );
        ui.add_space(theme::SP_SM);
        ui.horizontal(|ui| {
            if widgets::clay_button(
                ui,
                colors,
                &tr(
                    lang,
                    "Buka di Explorer",
                    "Open in Explorer",
                    "エクスプローラーで開く",
                ),
                true,
            )
            .clicked()
            {
                let p = state.workspace();
                if let Err(e) = crate::platform::open_path(&p) {
                    state.notify(e);
                }
            }
            if widgets::clay_button(
                ui,
                colors,
                &tr(lang, "Simpan folder", "Save folder", "フォルダーを保存"),
                true,
            )
            .clicked()
            {
                simpan_sekarang(state);
            }
        });
        widgets::kv(
            ui,
            colors,
            &tr(lang, "Sedang dipakai", "Currently active", "現在使用中"),
            // Yang dipakai model & tool untuk sesi aktif — bisa berbeda dari
            // folder global di atas kalau sesi punya workspace sendiri.
            &state.session_workspace().display().to_string(),
        );
    });
}

// ── Lingkungan / statistik sistem ──────────────────────────────────────────

fn lingkungan(ui: &mut Ui, state: &AppState, lang: Lang, colors: &ClayColors) {
    ui.add_space(theme::SP_MD);
    ui.label(egui::RichText::new("Lingkungan").size(fs(ui, 18.0)).strong());
    widgets::clay_card(ui, colors, Some(colors.surface_raised), |ui| {
        widgets::kv(
            ui,
            colors,
            &tr(lang, "Folder skill", "Skills folder", "スキルフォルダー"),
            &state.paths.skills_dir.display().to_string(),
        );
        widgets::kv(
            ui,
            colors,
            &tr(lang, "Platform", "Platform", "プラットフォーム"),
            &format!("{:?}", state.paths.platform),
        );
        ui.separator();
        let i = state.sysinfo.clone();
        widgets::kv(
            ui,
            colors,
            &tr(lang, "Arsitektur", "Architecture", "アーキテクチャ"),
            &dash(lang, &i.arch),
        );
        widgets::kv(
            ui,
            colors,
            &tr(lang, "Sistem", "System", "システム"),
            &dash(lang, &i.os),
        );
        widgets::kv(
            ui,
            colors,
            &tr(lang, "RAM aplikasi", "App RAM", "アプリRAM"),
            &ram_text(lang, &i),
        );
        widgets::kv(
            ui,
            colors,
            &tr(lang, "Disk bebas", "Free disk", "空きディスク"),
            &disk_text(lang, &i),
        );
    });
}

fn dash(lang: Lang, value: &str) -> String {
    if value.is_empty() {
        tr(lang, "—", "—", "—")
    } else {
        value.to_string()
    }
}

fn ram_text(lang: Lang, i: &SysInfo) -> String {
    match i.ram_used_mb {
        Some(u) => format!("{u} MB"),
        None => tr(lang, "—", "—", "—"),
    }
}

fn disk_text(lang: Lang, i: &SysInfo) -> String {
    match (i.disk_free_gb, i.disk_total_gb) {
        (Some(f), Some(t)) => format!("{f} / {t} GB"),
        _ => tr(lang, "—", "—", "—"),
    }
}

// ── Tentang ────────────────────────────────────────────────────────────────

fn tentang(ui: &mut Ui, state: &mut AppState, lang: Lang, colors: &ClayColors) {
    ui.add_space(theme::SP_MD);
    ui.label(egui::RichText::new("Tentang").size(fs(ui, 18.0)).strong());
    widgets::clay_card(ui, colors, None, |ui| {
        let resp = ui.add_sized(
            [220.0 * theme::scale_of(ui.ctx()), 34.0],
            egui::Button::new(
                RichText::new(tr(
                    lang,
                    "Tentang Arka Agent",
                    "About Arka Agent",
                    "Arka Agent について",
                ))
                .size(fs(ui, 14.0)),
            )
            .fill(colors.surface_raised),
        );
        if resp.clicked() {
            state.modal = Modal::About;
        }
        ui.add_space(theme::SP_SM);
        ui.label(
            RichText::new(format!(
                "v{} · 100% Rust · egui · MIT",
                env!("CARGO_PKG_VERSION")
            ))
            .size(fs(ui, 12.0))
            .color(colors.muted),
        );
        ui.label(
            RichText::new(format!("commit {}", crate::build_commit()))
                .size(fs(ui, 11.0))
                .color(colors.muted),
        );
    });
}

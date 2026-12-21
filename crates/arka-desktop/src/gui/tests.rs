//! Test UI tanpa jendela dan tanpa GPU.
//!
//! `egui::Context` menghitung tata letak di CPU, jadi seluruh kerangka UI bisa
//! dijalankan di CI Linux — termasuk **klik sungguhan** pada koordinat hasil
//! tata letak. Ini bukan test "tidak panic": tiap test di bawah menuntut
//! perilaku yang terlihat (tab berpindah, warna latar berganti, tinggi teks
//! naik, snackbar hilang, isi folder terbaca).
//!
//! Yang tidak dibuktikan di sini: rupa akhir di layar (butuh GPU/jendela).
//! Itu diperiksa manual di Windows; lihat `windows/todo.md` M3.

use std::fs;

use eframe::egui::epaint::ClippedShape;
use eframe::egui::{
    self, Color32, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, Vec2,
};

use arka_core::paths::AppPaths;

use crate::gui::engine::Msg;
use crate::gui::i18n::Lang;
use crate::gui::state::{
    AppState, ApprovalCard, Attachment, Modal, MsgView, Persisted, ProvRow, ProviderForm,
    SessionRow, Tab,
};
use crate::gui::theme::{self, FontScale, ThemeMode};
use crate::gui::ArkaGui;

/// Path palsu. Test tidak memakai `paths::init` global, kecuali test tab File
/// yang menunjuk folder sementara sendiri.
fn paths() -> AppPaths {
    let base = std::env::temp_dir().join("arka-gui-test");
    AppPaths::windows(base.join("home"), base.join("data"))
}

fn tempdir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("arka-gui-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct Harness {
    ctx: egui::Context,
    gui: ArkaGui,
    time: f64,
    screen: Rect,
    /// Kirim `ViewportEvent::Close` pada frame berikutnya (tombol X).
    close_requested: bool,
    /// `CancelClose` dari frame terakhir (bukti permintaan tutup ditolak).
    last_cancel_close: bool,
}

impl Harness {
    fn new(state: AppState) -> Self {
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        Self {
            ctx,
            gui: ArkaGui::from_state(state),
            time: 0.0,
            screen: Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 880.0)),
            close_requested: false,
            last_cancel_close: false,
        }
    }

    fn with_default_state() -> Self {
        Self::new(AppState::new(paths(), Persisted::default()))
    }

    fn state(&self) -> &AppState {
        self.gui.state()
    }

    fn state_mut(&mut self) -> &mut AppState {
        self.gui.state_mut()
    }

    fn advance(&mut self, secs: f64) {
        self.time += secs;
    }

    fn frame_with(&mut self, events: Vec<Event>) -> Vec<Shape> {
        flatten(&self.frame_clipped_with(events))
    }

    /// Seperti `frame_with`, tapi mempertahankan `clip_rect` tiap
    /// bentuk — uji posisi gulir butuh tepi viewport ScrollArea
    /// yang sebenarnya, bukan tepi layar.
    fn frame_clipped_with(&mut self, events: Vec<Event>) -> Vec<ClippedShape> {
        self.time += 1.0 / 60.0;
        // `RawInput::default()` sudah memuat ROOT; menimpa peta dengan peta
        // kosong membuat egui panik ("Failed to find current viewport").
        let mut viewports = egui::ViewportIdMap::default();
        viewports.insert(egui::ViewportId::ROOT, egui::ViewportInfo::default());
        if std::mem::take(&mut self.close_requested) {
            viewports.insert(
                egui::ViewportId::ROOT,
                egui::ViewportInfo {
                    events: vec![egui::ViewportEvent::Close],
                    ..Default::default()
                },
            );
        }
        let input = RawInput {
            screen_rect: Some(self.screen),
            time: Some(self.time),
            events,
            viewports,
            ..Default::default()
        };
        let ctx = self.ctx.clone();
        let gui = &mut self.gui;
        let out = ctx.run(input, |c| gui.draw(c));
        self.last_cancel_close = out.viewport_output.values().any(|v| {
            v.commands
                .iter()
                .any(|c| matches!(c, egui::ViewportCommand::CancelClose))
        });
        out.shapes
    }

    /// Frame dengan permintaan tutup jendela (tombol X).
    ///
    /// `ViewportEvent::Close` adalah satu-satunya cara egui menandainya, dan
    /// `handle_close` membacanya dari `input(|i| i.viewport().close_requested())`.
    /// Balasan `CancelClose` diperiksa dari output — itu bukti aplikasi benar-
    /// benar menolak ditutup, bukan hanya mengubah state sendiri.
    fn frame_closing(&mut self) -> (Vec<Shape>, bool) {
        self.frame();
        self.close_requested = true;
        self.time += 1.0 / 60.0;
        let input = RawInput {
            screen_rect: Some(self.screen),
            time: Some(self.time),
            viewports: std::iter::once((
                egui::ViewportId::ROOT,
                egui::ViewportInfo {
                    events: vec![egui::ViewportEvent::Close],
                    ..Default::default()
                },
            ))
            .collect(),
            ..Default::default()
        };
        let ctx = self.ctx.clone();
        let gui = &mut self.gui;
        let out = ctx.run(input, |c| gui.step(c));
        let canceled = out.viewport_output.values().any(|v| {
            v.commands
                .iter()
                .any(|c| matches!(c, egui::ViewportCommand::CancelClose))
        });
        (flatten(&out.shapes), canceled)
    }

    fn frame(&mut self) -> Vec<Shape> {
        self.frame_with(Vec::new())
    }

    fn frame_clipped(&mut self) -> Vec<ClippedShape> {
        self.frame_clipped_with(Vec::new())
    }

    /// Klik kiri pada satu titik: tekan di satu frame, lepas di frame berikut.
    fn click(&mut self, pos: Pos2) -> Vec<Shape> {
        let modifiers = Modifiers::default();
        self.frame_with(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers,
            },
        ]);
        self.frame_with(vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers,
        }])
    }
}

fn flatten(shapes: &[ClippedShape]) -> Vec<Shape> {
    fn walk(s: &Shape, out: &mut Vec<Shape>) {
        match s {
            Shape::Vec(v) => {
                for s in v {
                    walk(s, out);
                }
            }
            other => out.push(other.clone()),
        }
    }
    let mut out = Vec::new();
    for c in shapes {
        walk(&c.shape, &mut out);
    }
    out
}

/// Semua teks yang benar-benar tergambar, beserta kotaknya di layar.
fn texts(shapes: &[Shape]) -> Vec<(Rect, String)> {
    shapes
        .iter()
        .filter_map(|s| match s {
            Shape::Text(t) => Some((
                Rect::from_min_size(t.pos, t.galley.size()),
                t.galley.job.text.clone(),
            )),
            _ => None,
        })
        .collect()
}

/// Kotak teks yang isinya persis `needle`. Gagal bila tidak ada atau ganda —
/// kegandaan biasanya berarti tata letak berubah dan test perlu ditinjau.
fn find_text(shapes: &[Shape], needle: &str) -> Rect {
    let all = texts(shapes);
    let hits: Vec<Rect> = all
        .iter()
        .filter(|(_, t)| t == needle)
        .map(|(r, _)| *r)
        .collect();
    assert!(
        !hits.is_empty(),
        "teks {needle:?} tidak tergambar. Yang ada: {:?}",
        all.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>()
    );
    assert_eq!(hits.len(), 1, "teks {needle:?} muncul {} kali", hits.len());
    hits[0]
}

/// Warna teks yang benar-benar dilukis untuk `needle`.
fn shape_color(shapes: &[Shape], needle: &str) -> Color32 {
    shapes
        .iter()
        .find_map(|s| match s {
            Shape::Text(t) if t.galley.job.text == needle => Some(t.fallback_color),
            _ => None,
        })
        .unwrap_or_else(|| panic!("teks {needle:?} tidak ditemukan"))
}

fn height_of(shapes: &[Shape], needle: &str) -> f32 {
    find_text(shapes, needle).height()
}

fn fill_count(shapes: &[Shape], color: Color32) -> usize {
    shapes
        .iter()
        .filter(|s| matches!(s, Shape::Rect(r) if r.fill == color))
        .count()
}

// ── Kriteria "selesai bila" M3 ──────────────────────────────────────────────

/// "5 tab bisa diklik" — dibuktikan dengan klik nyata pada koordinat label.
#[test]
fn lima_tab_bisa_diklik() {
    for target in Tab::ALL {
        let mut h = Harness::with_default_state();
        // Mulai dari tab lain supaya klik pada Chat pun benar-benar diuji.
        h.state_mut().tab = if target == Tab::Chat {
            Tab::Settings
        } else {
            Tab::Chat
        };
        let shapes = h.frame();

        let label = if target.glyph().is_empty() {
            target.label(Lang::Id)
        } else {
            format!("{} {}", target.glyph(), target.label(Lang::Id))
        };
        let rect = find_text(&shapes, &label);
        h.click(rect.center());
        h.frame();

        assert_eq!(h.state().tab, target, "klik {label:?} tidak berpindah tab");
    }
}

/// "Tema gelap/terang bisa diganti dan langsung terlihat" — diperiksa dari
/// warna yang benar-benar dilukis, bukan dari nilai setelan.
#[test]
fn tema_gelap_dan_terang_mengubah_warna_latar() {
    let mut h = Harness::with_default_state();

    h.state_mut().theme = ThemeMode::Light;
    let shapes = h.frame();
    assert!(
        fill_count(&shapes, theme::LIGHT.background) > 0,
        "latar terang tidak dilukis"
    );
    assert_eq!(fill_count(&shapes, theme::DARK.background), 0);

    h.state_mut().theme = ThemeMode::Dark;
    let shapes = h.frame();
    assert!(
        fill_count(&shapes, theme::DARK.background) > 0,
        "latar gelap tidak dilukis"
    );
    assert_eq!(fill_count(&shapes, theme::LIGHT.background), 0);
}

/// "Ukuran font bisa diganti dan langsung terlihat".
///
/// Ini menjaga bug yang pernah terjadi di versi Android: setelan ukuran teks
/// tersimpan, tetapi ukuran di layar tidak berubah karena semua `.size(...)`
/// ditulis mentah. Di sini teks harus benar-benar membesar.
#[test]
fn ukuran_teks_benar_benar_membesar() {
    let measure = |scale: FontScale| {
        let mut h = Harness::with_default_state();
        h.state_mut().font_scale = scale;
        height_of(&h.frame(), "Arka Agent")
    };

    let small = measure(FontScale::Small);
    let medium = measure(FontScale::Medium);
    let large = measure(FontScale::Large);

    assert!(
        small < medium,
        "Kecil ({small}) harus lebih kecil dari Sedang ({medium})"
    );
    assert!(
        medium < large,
        "Besar ({large}) harus lebih besar dari Sedang ({medium})"
    );

    let ratio = large / small;
    let want = FontScale::Large.factor() / FontScale::Small.factor();
    assert!(
        (ratio - want).abs() < 0.05,
        "rasio tinggi teks {ratio:.3}, seharusnya {want:.3}"
    );
}

// ── Interaksi lewat layar ───────────────────────────────────────────────────

#[test]
fn setelan_tema_bisa_diklik() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Settings;
    h.state_mut().theme = ThemeMode::Light;

    let shapes = h.frame();
    let rect = find_text(&shapes, "Gelap");
    h.click(rect.center());
    h.frame();

    assert_eq!(h.state().theme, ThemeMode::Dark);

    // Dan hasilnya terlihat: frame berikutnya berlatar gelap.
    let shapes = h.frame();
    assert!(fill_count(&shapes, theme::DARK.background) > 0);
}

#[test]
fn snackbar_hilang_sendiri() {
    let mut h = Harness::with_default_state();
    h.state_mut().notify("halo dunia");

    let shapes = h.frame();
    assert!(
        texts(&shapes).iter().any(|(_, t)| t == "halo dunia"),
        "snackbar tidak tampil"
    );

    h.advance(5.0); // NOTICE_SECS = 4
    let shapes = h.frame();
    assert!(
        !texts(&shapes).iter().any(|(_, t)| t == "halo dunia"),
        "snackbar masih tampil setelah 5 detik"
    );
    assert!(h.state().notice.is_none());
}

#[test]
fn dialog_tentang_bisa_ditutup() {
    let mut h = Harness::with_default_state();
    h.state_mut().modal = Modal::About;

    // egui butuh satu frame untuk mengukur jendela baru (ukurannya belum
    // diketahui pada frame pertama); di aplikasi nyata ini tidak terasa.
    h.frame();
    let shapes = h.frame();
    let rect = find_text(&shapes, "Tutup");
    h.click(rect.center());
    h.frame();

    assert_eq!(h.state().modal, Modal::None);
}

/// Tab File membaca disk sungguhan, dan **tidak** membacanya tiap frame.
#[test]
fn tab_file_membaca_folder_dan_memakai_cache() {
    let dir = tempdir("files");
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::write(dir.join("catatan.txt"), b"halo").unwrap();

    let mut p = paths();
    p.workspace = dir.clone();
    // `AppState::workspace()` membaca workspace global (`paths`), bukan hanya
    // `AppPaths` milik state — arahkan keduanya ke folder sementara, lalu
    // kembalikan supaya test lain yang berjalan paralel tidak terpengaruh.
    arka_core::paths::override_workspace(dir.clone());
    let mut h = Harness::new(AppState::new(p, Persisted::default()));
    h.state_mut().tab = Tab::File;

    let shapes = h.frame();
    assert!(h.state().files.loaded);
    let names: Vec<String> = h
        .state()
        .files
        .entries
        .iter()
        .map(|e| e.name.clone())
        .collect();
    assert_eq!(names, ["sub", "catatan.txt"], "folder dulu, lalu nama");
    assert!(
        texts(&shapes).iter().any(|(_, t)| t == "catatan.txt"),
        "nama berkas tidak tergambar"
    );

    // Berkas baru muncul di disk, tetapi frame berikutnya tidak membacanya
    // ulang: itulah gunanya cache.
    fs::write(dir.join("baru.txt"), b"x").unwrap();
    let shapes = h.frame();
    assert_eq!(
        h.state().files.entries.len(),
        2,
        "cache membaca ulang tiap frame"
    );
    assert!(!texts(&shapes).iter().any(|(_, t)| t == "baru.txt"));

    // Tombol "Muat ulang" memaksa baca.
    let rect = find_text(&shapes, "Muat ulang");
    h.click(rect.center());
    h.frame();
    assert_eq!(h.state().files.entries.len(), 3);
    assert!(h.state().files.entries.iter().any(|e| e.name == "baru.txt"));

    arka_core::paths::clear_workspace_override();
    let _ = fs::remove_dir_all(&dir);
}

// ── Ketahanan ───────────────────────────────────────────────────────────────

/// Setiap layar × setiap bahasa harus tergambar tanpa panic, dan menghasilkan
/// teks (bukan kartu kosong).
#[test]
fn semua_tab_semua_bahasa_tergambar() {
    for lang in Lang::ALL {
        for tab in Tab::ALL {
            let mut h = Harness::with_default_state();
            h.state_mut().lang = lang;
            h.state_mut().tab = tab;
            let shapes = h.frame();
            assert!(
                !texts(&shapes).is_empty(),
                "tab {tab:?} bahasa {lang:?} tidak menghasilkan teks"
            );
            assert!(
                shapes.iter().any(|s| matches!(s, Shape::Rect(_))),
                "tab {tab:?} bahasa {lang:?} tidak melukis apa pun"
            );
        }
    }
}

/// Setelan harus bertahan setelah aplikasi ditutup: serialisasi → deserialisasi.
#[test]
fn setelan_bertahan_setelah_dibuka_ulang() {
    let mut a = AppState::new(paths(), Persisted::default());
    a.theme = ThemeMode::Dark;
    a.font_scale = FontScale::Large;
    a.lang = Lang::Ja;
    a.tab = Tab::Terminal;
    a.sidebar_open = false;

    let json = serde_json::to_string(&a.persist()).unwrap();
    let loaded: Persisted = serde_json::from_str(&json).unwrap();
    let b = AppState::new(paths(), loaded);

    assert_eq!(b.theme, ThemeMode::Dark);
    assert_eq!(b.font_scale, FontScale::Large);
    assert_eq!(b.lang, Lang::Ja);
    assert_eq!(b.tab, Tab::Terminal);
    assert!(!b.sidebar_open);
}

// ── Kriteria "selesai bila" M4 ──────────────────────────────────────────────

fn pesan(id: &str, role: &str, content: &str) -> MsgView {
    MsgView {
        id: id.into(),
        role: role.into(),
        content: content.into(),
        created_at: 0,
        attachments: Vec::new(),
        reply_to: None,
        quote: None,
        tokens: 0,
    }
}

fn baris(id: &str, title: &str) -> SessionRow {
    SessionRow {
        id: id.into(),
        title: title.into(),
        subtitle: "0 pesan".into(),
    }
}

/// "Bubble user/AI warna beda" — diperiksa dari warna yang benar-benar
/// dilukis, bukan dari nama variabel.
#[test]
fn chat_menampilkan_bubble_user_dan_ai_dengan_warna_beda() {
    let mut h = Harness::with_default_state();
    h.state_mut().theme = ThemeMode::Dark;
    h.state_mut().chat.messages = vec![
        pesan("1", "user", "Halo arka"),
        pesan("2", "assistant", "Hai juga"),
    ];

    let shapes = h.frame();
    find_text(&shapes, "Halo arka");
    find_text(&shapes, "Hai juga");

    assert!(
        fill_count(&shapes, theme::DARK.user_bubble) >= 1,
        "bubble user tidak memakai warna user_bubble"
    );
    assert!(
        fill_count(&shapes, theme::DARK.ai_bubble) >= 1,
        "bubble AI tidak memakai warna ai_bubble"
    );
}

/// Blok kode harus tampil terpisah dari teks, lengkap dengan label bahasanya.
#[test]
fn chat_merender_blok_kode_terpisah() {
    let mut h = Harness::with_default_state();
    h.state_mut().chat.messages = vec![pesan(
        "1",
        "assistant",
        "Contoh:\n```rust\nfn main() {}\n```",
    )];

    let shapes = h.frame();
    find_text(&shapes, "rust");
    find_text(&shapes, "fn main() {}");
}

/// Indikator "sedang berpikir" muncul sebelum token pertama tiba.
#[test]
fn indikator_mengetik_muncul_sebelum_token() {
    let mut h = Harness::with_default_state();
    h.state_mut().active_session = Some("s1".into());
    h.state().chat.engine.mark_running("s1");

    let shapes = h.frame();
    find_text(&shapes, "AI sedang berpikir");
}

/// T5a/A-I1: sesi lokal yang sedang menjawab tidak boleh menampilkan
/// bubble "AI sedang berpikir" kosong di bawah jawaban parsial dari
/// snapshot server — buffer streaming jalur lokal memang selalu kosong.
/// Pasangannya (sesi core tetap menampilkan indikator itu) adalah
/// `indikator_mengetik_muncul_sebelum_token` di atas.
#[test]
fn sesi_lokal_tidak_menampilkan_bubble_mengetik() {
    let mut h = Harness::with_default_state();
    h.state_mut().active_session = Some("s1".into());
    h.state_mut().chat.session_is_local = true;
    h.state_mut().chat.oc_messages =
        vec![pesan("1", "assistant", "jawaban parsial lokal")];
    h.state().chat.engine.mark_running("s1");

    let shapes = h.frame();

    find_text(&shapes, "jawaban parsial lokal");
    assert!(
        !texts(&shapes).iter().any(|(_, t)| t == "AI sedang berpikir"),
        "bubble mengetik kosong tampil di sesi lokal: {:?}",
        texts(&shapes).iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>()
    );
}

/// T5a/A-I2: sumber pesan mengikuti asal sesi, bukan picker. Sesi lokal
/// dengan picker yang terwarisi cloud tetap menampilkan pesan server;
/// sebaliknya sesi core dengan picker lokal warisan tetap menampilkan
/// riwayat database.
#[test]
fn sumber_pesan_mengikuti_asal_sesi_bukan_picker() {
    // Arah lokal: asal lokal, picker cloud, riwayat database terisi.
    let mut h = Harness::with_default_state();
    h.state_mut().active_session = Some("s1".into());
    h.state_mut().chat.session_is_local = true;
    h.state_mut().chat.provider_id = "provider-cloud".into();
    h.state_mut().chat.messages = vec![pesan("db1", "assistant", "pesan database arka")];
    h.state_mut().chat.oc_messages = vec![pesan("oc1", "assistant", "pesan server lokal")];
    // Penanda termuat menghindari spawn thread muat lokal di harness.
    h.state_mut().chat.oc_loaded_for = Some("s1".into());

    let shapes = h.frame();
    find_text(&shapes, "pesan server lokal");
    assert!(
        !texts(&shapes).iter().any(|(_, t)| t == "pesan database arka"),
        "riwayat database tampil di sesi lokal: {:?}",
        texts(&shapes).iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>()
    );

    // Arah core: asal core, picker lokal, pesan server terisi.
    let mut h = Harness::with_default_state();
    h.state_mut().active_session = Some("s1".into());
    h.state_mut().chat.session_is_local = false;
    h.state_mut().chat.provider_id = crate::ocengine::LOCAL_PROVIDER_ID.into();
    h.state_mut().chat.messages = vec![pesan("db1", "assistant", "pesan database arka")];
    h.state_mut().chat.oc_messages = vec![pesan("oc1", "assistant", "pesan server lokal")];

    let shapes = h.frame();
    find_text(&shapes, "pesan database arka");
    assert!(
        !texts(&shapes).iter().any(|(_, t)| t == "pesan server lokal"),
        "pesan server tampil di sesi core: {:?}",
        texts(&shapes).iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>()
    );
}

/// T5b: posisi teks terakhir beserta clip_rect bentuknya. Clip
/// konten ScrollArea pesan = viewport gulir sebenarnya (tepi dalam
/// plus margin clip egui), jadi "mendarat di bawah" bisa dibuktikan
/// sebagai: bawah teks terakhir menempel ke tepi bawah clip (selisih
/// hanya chrome di bawah teks bubble terakhir — baris footer
/// Salin/Balas, padding bawah panel, spasi antar-bubble, margin clip
/// — terukur ~78px di harness, jadi epsilon 100px; tetap jauh di
/// bawah carry-over 280px dan overflow konten ribuan px). Itu
/// setara dengan `offset >= max_offset - epsilon` untuk konten yang
/// lebih tinggi dari viewport, tanpa perlu menebus Id internal
/// ScrollArea. (Teks pertama tidak bisa dipakai sebagai bukti
/// sebaliknya: egui membuang bentuk yang sepenuhnya di luar clip,
/// jadi pesan pertama memang tidak muncul sama sekali di bawah.)
fn teks_dan_clip(shapes: &[ClippedShape], needle: &str) -> (Rect, Rect) {
    fn walk(s: &Shape, clip: Rect, needle: &str, out: &mut Option<(Rect, Rect)>) {
        match s {
            Shape::Vec(v) => {
                for x in v {
                    walk(x, clip, needle, out);
                }
            }
            Shape::Text(t) if t.galley.job.text == needle => {
                *out = Some((Rect::from_min_size(t.pos, t.galley.size()), clip));
            }
            _ => {}
        }
    }
    let mut out = None;
    for c in shapes {
        walk(&c.shape, c.clip_rect, needle, &mut out);
    }
    out.unwrap_or_else(|| panic!("teks {needle:?} tidak ditemukan"))
}

fn teks_tergambar(shapes: &[ClippedShape], needle: &str) -> bool {
    fn walk(s: &Shape, needle: &str) -> bool {
        match s {
            Shape::Vec(v) => v.iter().any(|x| walk(x, needle)),
            Shape::Text(t) => t.galley.job.text == needle,
            _ => false,
        }
    }
    shapes.iter().any(|c| walk(&c.shape, needle))
}

fn seed_pesan(prefix: &str, n: usize) -> Vec<MsgView> {
    (0..n)
        .map(|i| pesan(&i.to_string(), "assistant", &format!("{prefix}{i}")))
        .collect()
}

/// Buka sesi lewat jalur produksi (`open_session`: nonce naik +
/// pending terpasang), lalu isi riwayat lewat field state — pola
/// seed DB-less yang sama dengan test harness lain. Seed dilakukan
/// sebelum frame pertama, jadi konten sudah ada di frame pembuka
/// persis seperti sesi sungguhan yang dimuat sinkron oleh
/// `open_session` dari database.
fn buka_sesi_core(h: &mut Harness, id: &str, prefix: &str, n: usize) {
    h.state_mut().open_session(id.to_string());
    h.state_mut().chat.messages = seed_pesan(prefix, n);
}

/// Jalankan frame-frame pembuka lalu tuntut posisi "di bawah":
/// teks terakhir menempel ke tepi bawah viewport gulir. Mengembalikan
/// rect teks terakhir (baseline untuk uji gulir-ke-atas sesudahnya).
fn assert_mendarat_di_bawah(h: &mut Harness, terakhir: &str) -> Rect {
    let mut shapes = h.frame_clipped();
    for _ in 0..3 {
        shapes = h.frame_clipped();
    }
    let (rect_terakhir, clip) = teks_dan_clip(&shapes, terakhir);
    assert!(
        rect_terakhir.max.y <= clip.max.y + 1.0 && rect_terakhir.max.y >= clip.max.y - 100.0,
        "teks terakhir {terakhir:?} tidak menempel di bawah viewport: rect={rect_terakhir:?} clip={clip:?}"
    );
    rect_terakhir
}

/// T5b (M3): membuka sesi mendarat di bawah TERLEPAS dari
/// `auto_scroll`, gulir-ke-atas di tengah sesi tidak ditarik balik,
/// dan posisi gulir sesi A tidak terbawa ke sesi B maupun ke
/// pembukaan ulang A.
#[test]
fn sesi_dibuka_mendarat_di_bawah_dan_tidak_terbawa_antar_sesi() {
    let mut h = Harness::with_default_state();
    // Sengaja: preferensi mati — pendaratan di bawah adalah syarat
    // pembukaan, bukan turunan auto_scroll.
    h.state_mut().chat.auto_scroll = false;

    buka_sesi_core(&mut h, "sesi-a", "pesanA", 60);
    assert_eq!(h.state().chat.scroll_nonce, 1);
    assert!(h.state().chat.scroll_to_bottom_pending);
    let bawah_a = assert_mendarat_di_bawah(&mut h, "pesanA59");
    assert!(
        !h.state().chat.scroll_to_bottom_pending,
        "pending harus bersih setelah mendarat"
    );

    // Bukti pendaratan itu TEPAT di max_offset, bukan sekadar dekat:
    // roda mouse ke bawah tidak boleh menggeser konten sama sekali
    // (egui hanya menerapkan gulir-bawah bila offset < max_offset).
    h.frame_with(vec![Event::PointerMoved(Pos2::new(800.0, 300.0))]);
    for _ in 0..10 {
        h.frame_with(vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::new(0.0, -7.0),
            modifiers: Modifiers::default(),
        }]);
    }
    let shapes = h.frame_clipped();
    let (rect_terakhir, _) = teks_dan_clip(&shapes, "pesanA59");
    assert!(
        (rect_terakhir.max.y - bawah_a.max.y).abs() < 2.0,
        "sudah di bawah tapi roda-bawah masih menggeser: rect={rect_terakhir:?} baseline={bawah_a:?}"
    );

    // Gulir ke atas di tengah sesi (roda mouse sungguhan di atas
    // area pesan): konten bergerak turun dan bertahan — pending
    // yang sudah bersih tidak boleh menariknya kembali ke bawah.
    h.frame_with(vec![Event::PointerMoved(Pos2::new(800.0, 300.0))]);
    for _ in 0..40 {
        h.frame_with(vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::new(0.0, 7.0),
            modifiers: Modifiers::default(),
        }]);
    }
    // Setelah ~280px gulir ke atas, teks terakhir sudah di bawah
    // viewport (egui membuang bentuk di luar clip, jadi ia ABSEN)
    // dan pesan beberapa baris sebelumnya tetap di dalam viewport.
    // Pasangan absen/hadir ini mustahil terjadi bila pending
    // menarik posisi kembali ke bawah (atau bila roda mouse sama
    // sekali tidak diterapkan).
    let shapes = h.frame_clipped();
    let (rect_50, clip) = teks_dan_clip(&shapes, "pesanA55");
    assert!(
        rect_50.min.y >= clip.min.y - 1.0 && rect_50.max.y <= clip.max.y + 1.0,
        "pesanA55 tidak di dalam viewport sesudah gulir ke atas: rect={rect_50:?} clip={clip:?}"
    );
    assert!(
        !teks_tergambar(&shapes, "pesanA59"),
        "pesan terakhir masih tergambar sesudah gulir ke atas: tertarik balik ke bawah"
    );
    assert!(!h.state().chat.scroll_to_bottom_pending);
    assert!(!h.state().chat.auto_scroll);

    // Sesi B: posisi "ke atas" sesi A tidak boleh terbawa.
    buka_sesi_core(&mut h, "sesi-b", "pesanB", 60);
    assert_eq!(h.state().chat.scroll_nonce, 2);
    assert!(h.state().chat.scroll_to_bottom_pending);
    assert_mendarat_di_bawah(&mut h, "pesanB59");

    // Buka ulang A: tetap mendarat di bawah (per-open, bukan
    // posisi terakhir yang diingat per sesi).
    buka_sesi_core(&mut h, "sesi-a", "pesanA", 60);
    assert_eq!(h.state().chat.scroll_nonce, 3);
    assert_mendarat_di_bawah(&mut h, "pesanA59");
}

/// T5b: jalur lokal memakai ScrollArea yang sama — sesi OpenCode
/// yang dibuka juga mendarat di bawah; chat tanpa sesi aktif
/// (kosong) tetap bisa digambar; konten pendek tidak mengikat
/// pending selamanya.
#[test]
fn sesi_lokal_dibuka_di_bawah_dan_konten_pendek_aman() {
    // Tanpa sesi aktif: frame kosong biasa, tanpa panic.
    let mut h = Harness::with_default_state();
    h.frame();
    h.frame();

    h.state_mut().chat.auto_scroll = false;
    h.state_mut().open_session("sesi-lokal".to_string());
    h.state_mut().chat.session_is_local = true;
    // Penanda termuat menghindari spawn thread muat lokal di harness.
    h.state_mut().chat.oc_loaded_for = Some("sesi-lokal".to_string());
    h.state_mut().chat.oc_messages = seed_pesan("pesanL", 60);
    assert_mendarat_di_bawah(&mut h, "pesanL59");
    assert!(!h.state().chat.scroll_to_bottom_pending);

    // Konten lebih pendek dari viewport: max_offset = 0, pending
    // harus bersih oleh frame-frame awal dan kedua pesan terlihat.
    let mut h = Harness::with_default_state();
    h.state_mut().chat.auto_scroll = false;
    buka_sesi_core(&mut h, "sesi-pendek", "pesanP", 2);
    let mut shapes = h.frame();
    for _ in 0..3 {
        shapes = h.frame();
    }
    find_text(&shapes, "pesanP0");
    find_text(&shapes, "pesanP1");
    assert!(
        !h.state().chat.scroll_to_bottom_pending,
        "pending konten pendek harus bersih"
    );
}

/// T5b/F1: sesi lokal yang riwayatnya masih tiba async tidak boleh
/// kehilangan pending di frame placeholder kosong — hanya
/// kedatangan `Loaded` (di sini disimulasikan persis seperti
/// keadaan yang ditinggalkan handler suksesnya) yang boleh
/// membersihkannya, dan saat itulah pandangan mendarat di bawah.
#[test]
fn sesi_lokal_pending_tahan_sampai_riwayat_tiba() {
    let mut h = Harness::with_default_state();
    h.state_mut().chat.auto_scroll = false;
    h.state_mut().open_session("sesi-lokal-async".to_string());
    h.state_mut().chat.session_is_local = true;
    // Keadaan realistis sesudah `open_session`: riwayat lokal
    // dikosongkan dan penanda termuat dicabut, TIDAK di-seed.
    assert!(h.state().chat.oc_messages.is_empty());
    assert_eq!(h.state().chat.oc_loaded_for, None);
    assert!(h.state().chat.scroll_to_bottom_pending);
    // Simulasikan job muat async yang sedang berjalan: dengan
    // `Load` di `oc.running`, `oc_ensure_local_loaded` kembali
    // lebih awal tiap frame (state.rs penjaga is_running) tanpa
    // men-spawn thread server sungguhan — deterministik, dan
    // persis jendela antara buka sesi dan kejadian `Loaded`.
    h.state_mut()
        .oc
        .running
        .insert(crate::ocengine::JobKind::Load);

    h.frame();
    h.frame();
    assert!(
        h.state().chat.scroll_to_bottom_pending,
        "pending luruh di frame placeholder kosong sebelum riwayat lokal tiba"
    );
    assert_eq!(h.state().chat.oc_loaded_for, None);

    // Kedatangan `Loaded` sukses: keadaan persis yang ditinggalkan
    // handler-nya (oc.running dibersihkan, oc_messages terisi,
    // oc_loaded_for = Some(sid)).
    h.state_mut().oc.running.remove(&crate::ocengine::JobKind::Load);
    h.state_mut().chat.oc_messages = seed_pesan("pesanAS", 60);
    h.state_mut().chat.oc_loaded_for = Some("sesi-lokal-async".to_string());

    let bawah = assert_mendarat_di_bawah(&mut h, "pesanAS59");
    assert!(
        !h.state().chat.scroll_to_bottom_pending,
        "pending tidak bersih sesudah riwayat lokal tiba dan mendarat"
    );

    // Sekali lagi buktikan pendaratan itu tepat di max_offset:
    // roda mouse ke bawah tidak boleh menggeser konten sama sekali.
    h.frame_with(vec![Event::PointerMoved(Pos2::new(800.0, 300.0))]);
    for _ in 0..10 {
        h.frame_with(vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::new(0.0, -7.0),
            modifiers: Modifiers::default(),
        }]);
    }
    let shapes = h.frame_clipped();
    let (rect_terakhir, _) = teks_dan_clip(&shapes, "pesanAS59");
    assert!(
        (rect_terakhir.max.y - bawah.max.y).abs() < 2.0,
        "sudah di bawah tapi roda-bawah masih menggeser: rect={rect_terakhir:?} baseline={bawah:?}"
    );
}

/// T5b: purge sesi aktif membersihkan pending gulir; pembukaan
/// berikutnya (nonce berikutnya) yang memasangnya lagi.
#[test]
fn purge_sesi_aktif_membersihkan_pending_scroll() {
    let mut h = Harness::with_default_state();
    h.state_mut().open_session("sesi-purge".to_string());
    assert!(h.state().chat.scroll_to_bottom_pending);

    h.state_mut().purge_session_runtime("sesi-purge");
    assert!(!h.state().chat.scroll_to_bottom_pending);
    assert!(h.state().active_session.is_none());

    // Chat kosong tanpa sesi tetap tergambar setelah purge.
    h.frame();
    h.frame();
}

fn baris_picker_uji() -> Vec<crate::gui::state::ProviderRow> {
    use crate::gui::state::ProviderRow;
    vec![
        ProviderRow {
            id: "p1".into(),
            name: "OpenAI".into(),
            model: "gpt-utama".into(),
            models: vec!["gpt-utama".into()],
            has_key: true,
            is_default: true,
        },
        ProviderRow {
            id: crate::ocengine::LOCAL_PROVIDER_ID.into(),
            name: "OpenCode (lokal)".into(),
            model: "prov/model-lokal".into(),
            models: vec!["prov/model-lokal".into()],
            has_key: true,
            is_default: false,
        },
    ]
}

fn seed_model_lokal(h: &mut Harness) {
    h.state_mut().oc.models = vec![crate::ocengine::OcModel {
        id: "model-lokal".into(),
        provider_id: "prov".into(),
        name: "Model Lokal".into(),
    }];
}

/// Fix round 1 T5a: klik baris model cloud di sesi ber-asal lokal
/// ditolak — provider/model tidak berubah, popup TETAP terbuka (M-2),
/// dan notice kunci engine tampil.
#[test]
fn klik_model_cloud_di_sesi_lokal_ditolak() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Chat;
    h.state_mut().active_session = Some("s1".into());
    h.state_mut().chat.session_is_local = true;
    h.state_mut().chat.oc_loaded_for = Some("s1".into());
    h.state_mut().chat.providers = baris_picker_uji();
    h.state_mut().chat.provider_id = crate::ocengine::LOCAL_PROVIDER_ID.into();
    h.state_mut().chat.model = "prov/model-lokal".into();
    seed_model_lokal(&mut h);

    let shapes = h.frame();
    let trigger = find_text(&shapes, "Model Lokal");
    h.click(trigger.center());
    assert!(h.state().chat.model_menu_open, "popup model harus terbuka");

    let shapes = h.frame();
    let (rect, _) = texts(&shapes)
        .into_iter()
        .find(|(_, t)| t.contains("gpt-utama"))
        .expect("baris model cloud");
    h.click(rect.center());

    assert_eq!(
        h.state().chat.provider_id,
        crate::ocengine::LOCAL_PROVIDER_ID,
        "provider tidak boleh berubah saat klik ditolak"
    );
    assert_eq!(h.state().chat.model, "prov/model-lokal");
    assert!(
        h.state().chat.model_menu_open,
        "popup harus tetap terbuka setelah klik ditolak"
    );
    let notice = h.state().notice.clone().unwrap_or_default();
    assert!(notice.contains("terkunci"), "notice kunci hilang: {notice:?}");
}

/// Fix round 1 T5a: klik baris model lokal di sesi ber-asal core
/// ditolak — provider/model tidak berubah, popup tetap terbuka, notice tampil.
#[test]
fn klik_model_lokal_di_sesi_core_ditolak() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Chat;
    h.state_mut().active_session = Some("s1".into());
    h.state_mut().chat.session_is_local = false;
    h.state_mut().chat.providers = baris_picker_uji();
    h.state_mut().chat.provider_id = "p1".into();
    h.state_mut().chat.model = "gpt-utama".into();
    seed_model_lokal(&mut h);

    let shapes = h.frame();
    let trigger = find_text(&shapes, "gpt-utama");
    h.click(trigger.center());
    assert!(h.state().chat.model_menu_open, "popup model harus terbuka");

    let shapes = h.frame();
    let (rect, _) = texts(&shapes)
        .into_iter()
        .find(|(_, t)| t.contains("Model Lokal"))
        .expect("baris model lokal");
    h.click(rect.center());

    assert_eq!(h.state().chat.provider_id, "p1");
    assert_eq!(h.state().chat.model, "gpt-utama");
    assert!(
        h.state().chat.model_menu_open,
        "popup harus tetap terbuka setelah klik ditolak"
    );
    let notice = h.state().notice.clone().unwrap_or_default();
    assert!(notice.contains("terkunci"), "notice kunci hilang: {notice:?}");
}

/// Tombol kirim tanpa sesi memberi tahu, bukan diam saja.
#[test]
fn kirim_tanpa_sesi_memberi_notice() {
    let mut h = Harness::with_default_state();
    h.state_mut().draft = "halo".into();

    let shapes = h.frame();
    let rect = find_text(&shapes, "Kirim");
    h.click(rect.center());
    h.frame();

    let notice = h.state().notice.clone().unwrap_or_default();
    assert!(
        notice.contains("Buat sesi"),
        "notice tak sesuai: {notice:?}"
    );
    // Draf tidak boleh hilang saat pengiriman gagal.
    assert_eq!(h.state().draft, "halo");
}

/// Responsif: di jendela compact (640×500, minimum jendela baru) semua
/// tab tetap sebaris, tergambar utuh, dan bisa diklik; baris sesi di
/// sidebar yang menyusut tetap bisa diklik untuk pindah sesi; dan
/// tombol Kirim di sesi tujuan tetap tergambar serta menjalankan jalur
/// kirimnya — tidak ada yang terpotong keluar layar.
#[test]
fn jendela_sempit_tab_sesi_dan_kirim_tetap_bisa_diklik() {
    let mut h = Harness::with_default_state();
    h.screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(640.0, 500.0));
    h.state_mut().sessions = vec![baris("a", "Sesi A"), baris("b", "Sesi B")];
    h.state_mut().active_session = Some("a".into());
    h.state_mut().draft = "halo".into();

    let shapes = h.frame();
    // Label tab tergambar utuh (find_text gagal bila terpotong hilang)
    // dan kliknya benar-benar berpindah tab pada susunan compact.
    let rect = find_text(&shapes, "Setelan");
    h.click(rect.center());
    h.frame();
    assert_eq!(h.state().tab, Tab::Settings);

    let shapes = h.frame();
    let rect = find_text(&shapes, "Chat");
    h.click(rect.center());
    h.frame();
    assert_eq!(h.state().tab, Tab::Chat);

    // Pindah sesi lewat sidebar yang menyusut.
    let shapes = h.frame();
    let rect = find_text(&shapes, "Sesi B");
    h.click(rect.center());
    h.frame();
    assert_eq!(h.state().active_session.as_deref(), Some("b"));

    // Kirim di sesi B: klik sampai ke `send` sesi B — tanpa database
    // riwayat gagal dibaca, jadi notice "tidak terkirim" muncul dan
    // draf dipertahankan (bukti tombolnya tidak hilang/terpotong).
    let shapes = h.frame();
    let rect = find_text(&shapes, "Kirim");
    h.click(rect.center());
    h.frame();
    let notice = h.state().notice.clone().unwrap_or_default();
    assert!(
        notice.contains("tidak terkirim"),
        "klik Kirim di sesi B tidak sampai ke jalur kirim: {notice:?}"
    );
    assert_eq!(h.state().draft, "halo");
}

/// Muat riwayat lokal yang gagal tidak boleh terkunci sebagai "sudah
/// dimuat" (dulu begitu: riwayat kosong terus sampai sesi dibuka
/// ulang). Kegagalan menjadwalkan percobaan ulang 5 detik, dan muat
/// berikutnya yang berhasil menandai sesi seperti biasa.
#[test]
fn muat_lokal_gagal_tidak_terkunci_dan_dijadwalkan_ulang() {
    let mut h = Harness::with_default_state();
    h.state_mut().active_session = Some("s1".into());
    h.state_mut().chat.session_is_local = true;
    seed_model_lokal(&mut h);
    // Muat sedang berjalan (dijaga di `oc.running` supaya
    // `oc_ensure_local_loaded` tidak men-spawn thread server sungguhan
    // selama test), lalu hasilnya datang sebagai kegagalan.
    h.state_mut()
        .oc
        .running
        .insert(crate::ocengine::JobKind::Load);
    let tx = h.state().oc.tx.clone();
    tx.send(crate::ocengine::JobEvent::Loaded(
        "s1".into(),
        Err("server belum siap".into()),
    ))
    .unwrap();

    h.frame();
    assert_eq!(
        h.state().chat.oc_loaded_for,
        None,
        "gagal muat tidak boleh terkunci sebagai termuat"
    );
    assert!(
        h.state().oc.load_retry_after > h.time,
        "percobaan ulang harus terjadwal ke depan: retry_after={} time={}",
        h.state().oc.load_retry_after,
        h.time
    );
    let notice = h.state().notice.clone().unwrap_or_default();
    assert!(
        notice.contains("server belum siap"),
        "kegagalan muat harus terlihat: {notice:?}"
    );

    // Lewat jeda retries: muat berikutnya berjalan dan berhasil —
    // sesi ditandai termuat seperti jalur sukses biasa.
    h.advance(6.0);
    h.state_mut()
        .oc
        .running
        .insert(crate::ocengine::JobKind::Load);
    tx.send(crate::ocengine::JobEvent::Loaded("s1".into(), Ok(Vec::new())))
        .unwrap();
    h.frame();
    assert_eq!(
        h.state().chat.oc_loaded_for.as_deref(),
        Some("s1"),
        "muat ulang yang berhasil harus menandai sesi termuat"
    );
}

/// Drawer sesi: klik baris membuka sesi itu.
#[test]
fn sidebar_membuka_sesi_yang_diklik() {
    let mut h = Harness::with_default_state();
    h.state_mut().sessions = vec![baris("a", "Sesi A"), baris("b", "Sesi B")];

    let shapes = h.frame();
    let rect = find_text(&shapes, "Sesi A");
    h.click(rect.center());
    h.frame();

    assert_eq!(h.state().active_session.as_deref(), Some("a"));
}

/// Kartu persetujuan menggantung di atas layar dan tombolnya menjawab.
#[test]
fn kartu_persetujuan_bisa_disetujui() {
    let mut h = Harness::with_default_state();
    h.state_mut().chat.approvals = vec![ApprovalCard {
        session: "sesi-a".into(),
        id: "apv-uji".into(),
        action: "Jalankan perintah".into(),
        target: "ls -la".into(),
        detail: "menampilkan isi folder".into(),
        allow_session: false,
        local: false,
        oc_session: String::new(),
    }];

    // Satu frame untuk mengukur jendela (sama seperti dialog Tentang).
    h.frame();
    let shapes = h.frame();
    find_text(&shapes, "Jalankan perintah");
    let rect = find_text(&shapes, "Setujui");
    h.click(rect.center());
    h.frame();

    assert!(h.state().chat.approvals.is_empty(), "kartu tidak tertutup");
}

/// Kejadian dari thread agent benar-benar masuk ke state tampilan.
#[test]
fn kejadian_agent_mengalir_ke_state_chat() {
    let mut h = Harness::with_default_state();
    h.state_mut().active_session = Some("s1".into());
    let ctx = h.ctx.clone();

    h.gui.handle(
        Msg::Delta {
            session: "s1".into(),
            text: "ha".into(),
        },
        &ctx,
    );
    h.gui.handle(
        Msg::Delta {
            session: "s1".into(),
            text: "i".into(),
        },
        &ctx,
    );
    assert_eq!(h.state().chat.streaming, "hai");

    // Token dari sesi lain tidak boleh bocor ke sesi yang sedang dibuka.
    h.gui.handle(
        Msg::Delta {
            session: "s2".into(),
            text: "BOCO R".into(),
        },
        &ctx,
    );
    assert_eq!(h.state().chat.streaming, "hai");

    h.gui.handle(
        Msg::Tool {
            session: "s1".into(),
            label: "[Sesi A] PS>".into(),
            display: "Get-ChildItem".into(),
        },
        &ctx,
    );
    assert!(h.state().chat.terminal_log.contains("Get-ChildItem"));

    h.gui.handle(
        Msg::Approval {
            session: "s1".into(),
            id: "apv-1".into(),
            action: "Jalankan".into(),
            target: "ls".into(),
            detail: String::new(),
            allow_session: true,
            local: false,
            oc_session: String::new(),
        },
        &ctx,
    );
    assert_eq!(h.state().chat.approvals.len(), 1);

    h.gui.handle(
        Msg::Finished {
            session: "s1".into(),
        },
        &ctx,
    );
    assert!(h.state().chat.streaming.is_empty());
}

/// Kejadian susulan untuk sesi yang sudah dihapus (tombstone) tidak boleh
/// menghidupkan lagi state runtime-nya (steps/kartu/unread) atau mengganggu
/// sesi aktif. Finished sesi mati tetap memanggil `keepawake::end()`
/// (pasangan `begin()` — dipastikan secara konstruksi karena `end()`
/// dipanggil sebelum gate tombstone di arm Finished); hitungan keepawake
/// yang proses-global sengaja TIDAK ditegaskan di sini karena test
/// berjalan paralel.
#[test]
fn kejadian_sesi_mati_tidak_menghidupkan_state() {
    let mut h = Harness::with_default_state();
    h.state_mut().active_session = Some("s1".into());
    h.state_mut().chat.activity = "label s1".to_string();
    h.state_mut().purge_session_runtime("s2");
    let ctx = h.ctx.clone();
    let log_awal = h.state().chat.terminal_log.clone();

    // ToolStart/Tool sesi mati (akar + sub-agent): tidak ada langkah yang
    // dibuat ulang, tidak ada tulisan terminal baru.
    h.gui.handle(
        Msg::ToolStart {
            session: "s2".into(),
            label: "ls".into(),
        },
        &ctx,
    );
    h.gui.handle(
        Msg::Tool {
            session: "s2:sub1".into(),
            label: "ls".into(),
            display: "a.txt".into(),
        },
        &ctx,
    );
    assert!(h.state().chat.steps_of("s2").is_empty());
    assert!(h.state().chat.steps_of("s2:sub1").is_empty());
    assert_eq!(h.state().chat.terminal_log, log_awal);

    // Kartu dari sesi mati tidak masuk antrean dialog.
    h.gui.handle(
        Msg::Approval {
            session: "s2".into(),
            id: "apv-mati".into(),
            action: "Jalankan".into(),
            target: "ls".into(),
            detail: String::new(),
            allow_session: false,
            local: false,
            oc_session: String::new(),
        },
        &ctx,
    );
    h.gui.handle(
        Msg::Question {
            session: "s2".into(),
            id: "qst-mati".into(),
            question: "?".into(),
            options: vec!["A".into()],
            files: Vec::new(),
        },
        &ctx,
    );
    h.gui.handle(
        Msg::OcForm {
            session: "s2".into(),
            form: crate::ocengine::OcForm {
                id: "form-mati".into(),
                oc_session: "oc-s2".into(),
                fields: Vec::new(),
            },
        },
        &ctx,
    );
    assert!(h.state().chat.approvals.is_empty());
    assert!(h.state().chat.questions.is_empty());
    assert!(h.state().chat.oc_forms.is_empty());

    // Finished sesi mati: tidak ada unread, label sesi aktif utuh.
    h.gui.handle(
        Msg::Finished {
            session: "s2".into(),
        },
        &ctx,
    );
    assert!(!h.state().chat.unread.contains("s2"));
    assert_eq!(h.state().chat.activity, "label s1");

    // Sesi latar yang HIDUP selesai: unread ditambahkan, label sesi
    // aktif tetap tidak tersentuh (B-M1).
    h.gui.handle(
        Msg::Finished {
            session: "s3".into(),
        },
        &ctx,
    );
    assert!(h.state().chat.unread.contains("s3"));
    assert_eq!(h.state().chat.activity, "label s1");

    // Sesi aktif selesai: label dibersihkan.
    h.gui.handle(
        Msg::Finished {
            session: "s1".into(),
        },
        &ctx,
    );
    assert!(h.state().chat.activity.is_empty());
}

// ── Kriteria "selesai bila" M5 (tab Provider) ───────────────────────────────

fn baris_provider(id: &str, nama: &str, has_key: bool, unreadable: bool) -> ProvRow {
    // Statistik sengaja berbeda per baris: kalau sama, teksnya tergambar
    // berkali-kali dan test tidak bisa membuktikan baris mana yang benar.
    let (tokens, requests) = match id {
        "p1" => (12_345, 3),
        "p3" => (999, 1),
        _ => (0, 0),
    };
    ProvRow {
        id: id.into(),
        name: nama.into(),
        kind: "openai".into(),
        base_url: "https://api.contoh/v1".into(),
        model: "gpt-uji".into(),
        is_default: id == "p1",
        has_key,
        key_unreadable: unreadable,
        total_tokens: tokens,
        total_requests: requests,
    }
}

/// Daftar menampilkan yang penting tanpa membocorkan kunci: status "key terisi"
/// (bukan nilainya), jenis, model, dan statistik token yang sudah diringkas.
#[test]
fn provider_daftar_menampilkan_status_kunci_dan_statistik() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Provider;
    h.state_mut().provider.rows = vec![
        baris_provider("p1", "OpenAI", true, false),
        baris_provider("p2", "Kosong", false, false),
        baris_provider("p3", "Mesin lain", true, true),
    ];

    let shapes = h.frame();
    find_text(&shapes, "OpenAI");
    find_text(&shapes, "key terisi");
    find_text(&shapes, "key kosong");
    find_text(&shapes, "kunci tak terbaca");
    // Statistik: 12.345 token → "12.3K", bukan angka mentah.
    find_text(&shapes, "12.3K tokens \u{00B7} 3 req");
    // Di bawah seribu tetap apa adanya; nol tidak ditampilkan sama sekali.
    find_text(&shapes, "999 tokens \u{00B7} 1 req");
    assert!(
        texts(&shapes)
            .iter()
            .all(|(_, t)| !t.contains("tokens") || !t.starts_with("0 tokens")),
        "baris tanpa pemakaian tidak boleh menampilkan statistik nol"
    );
    assert!(
        texts(&shapes).iter().all(|(_, t)| !t.contains("sk-")),
        "nilai API key tidak boleh tergambar di daftar"
    );
}

/// "Tambah" membuka form; seluruh field yang wajib ada ikut tergambar.
#[test]
fn provider_tambah_membuka_form() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Provider;
    let shapes = h.frame();
    let rect = find_text(&shapes, "+ Tambah");
    h.click(rect.center());
    let shapes = h.frame();

    assert!(h.state().provider.form.is_some(), "form tidak terbuka");
    find_text(&shapes, "Tambah provider");
    find_text(&shapes, "Nama");
    find_text(&shapes, "Base URL");
    find_text(&shapes, "API key");
    find_text(&shapes, "Model utama");
}

/// Provider baru tanpa nama: tombol Simpan tidak boleh menyimpan apa pun
/// (dan form tetap terbuka supaya pengguna bisa memperbaiki).
#[test]
fn provider_simpan_tanpa_nama_tidak_menutup_form() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Provider;
    h.state_mut().open_provider_form(None);
    let shapes = h.frame();
    let rect = find_text(&shapes, "Simpan");
    h.click(rect.center());
    h.frame();

    assert!(
        h.state().provider.form.is_some(),
        "form tertutup tanpa nama"
    );
    assert!(
        h.state().provider.error.is_none(),
        "tombol mati seharusnya tidak menyentuh database: {:?}",
        h.state().provider.error
    );
}

/// Batal menutup form tanpa menyimpan.
#[test]
fn provider_batal_menutup_form() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Provider;
    h.state_mut().open_provider_form(None);
    let shapes = h.frame();
    let rect = find_text(&shapes, "Batal");
    h.click(rect.center());
    h.frame();

    assert!(h.state().provider.form.is_none(), "form tidak tertutup");
}

/// Hapus harus minta konfirmasi dulu, dan Batal membatalkannya.
#[test]
fn provider_hapus_meminta_konfirmasi() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Provider;
    h.state_mut().provider.rows = vec![baris_provider("p1", "OpenAI", true, false)];

    let shapes = h.frame();
    let rect = find_text(&shapes, "Hapus");
    h.click(rect.center());
    let shapes = h.frame();

    assert_eq!(
        h.state()
            .provider
            .confirm_delete
            .as_ref()
            .map(|(id, _)| id.clone()),
        Some("p1".to_string())
    );
    find_text(&shapes, "Hapus OpenAI?");

    let rect = find_text(&shapes, "Batal");
    h.click(rect.center());
    h.frame();
    assert!(
        h.state().provider.confirm_delete.is_none(),
        "konfirmasi tidak batal"
    );
}

/// Kunci yang tidak bisa dibuka DPAPI di mesin ini diberi peringatan eksplisit
/// di form — bukan ditampilkan sebagai kunci kosong biasa yang bisa terhapus
/// tanpa sadar.
#[test]
fn provider_form_memberi_peringatan_kunci_tak_terbaca() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Provider;
    h.state_mut().provider.form = Some(ProviderForm {
        id: "p1".into(),
        name: "Dari mesin lain".into(),
        key_unreadable: true,
        ..Default::default()
    });

    let shapes = h.frame();
    find_text(&shapes, "Ubah provider");
    assert!(
        texts(&shapes)
            .iter()
            .any(|(_, t)| t.contains("tidak bisa dibuka di mesin ini")),
        "peringatan DPAPI tidak tergambar. Yang ada: {:?}",
        texts(&shapes)
            .iter()
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
    );
}

/// Mengetik nama mengaktifkan Simpan; tanpa nama tombolnya mati.
#[test]
fn provider_tombol_simpan_mati_tanpa_nama() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Provider;
    h.state_mut().provider.form = Some(ProviderForm {
        id: String::new(),
        name: "Ada nama".into(),
        ..Default::default()
    });

    let shapes = h.frame();
    let rect = find_text(&shapes, "Simpan");
    // Dengan nama terisi, klik harus benar-benar mencoba menyimpan. Tanpa
    // database, kegagalannya muncul sebagai pesan di form — bukti tombol aktif.
    h.click(rect.center());
    let shapes = h.frame();
    assert!(
        h.state()
            .provider
            .form
            .as_ref()
            .and_then(|f| f.error.clone())
            .is_some(),
        "klik Simpan tidak melakukan apa pun. Tergambar: {:?}",
        texts(&shapes)
            .iter()
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
    );
}

// ── M7: Terminal ────────────────────────────────────────────────────────────

fn key(k: egui::Key) -> Event {
    Event::Key {
        key: k,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

/// Tab Terminal menampilkan kotak perintah sungguhan dan contoh perintah
/// **PowerShell** (bukan bash) yang bisa diklik.
#[test]
fn terminal_punya_kotak_perintah_dan_contoh_powershell() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Terminal;
    h.screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 1800.0));
    let shapes = h.frame();

    // Judul seksi dilukis huruf besar oleh `widgets::section`.
    find_text(&shapes, "KOTAK PERINTAH");
    find_text(&shapes, "CONTOH PERINTAH");
    find_text(&shapes, "Jalankan");
    // Hint dari daftar PowerShell; `ls -la` akan langsung gagal di Windows.
    find_text(&shapes, "git status");
    assert!(
        texts(&shapes)
            .iter()
            .any(|(_, t)| t.contains("Get-ChildItem")),
        "contoh perintah PowerShell tidak tergambar"
    );
}

/// ↑ mengisi kotak perintah dari riwayat, ↓ kembali. Ini jalur yang paling
/// sering dipakai saat mengulang perintah panjang.
#[test]
fn panah_atas_dan_bawah_menelusuri_riwayat() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Terminal;
    h.screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 1800.0));
    h.state_mut().term.history.push("git status");
    h.state_mut().term.history.push("Get-ChildItem");
    h.state_mut().term.focus_input = true;
    h.frame(); // permintaan fokus diproses di frame ini
    h.frame(); // kotak perintah kini benar-benar punya fokus

    h.frame_with(vec![key(egui::Key::ArrowUp)]);
    assert_eq!(h.state().term.input, "Get-ChildItem", "↑ pertama = terbaru");

    h.frame_with(vec![key(egui::Key::ArrowUp)]);
    assert_eq!(h.state().term.input, "git status");

    h.frame_with(vec![key(egui::Key::ArrowDown)]);
    assert_eq!(h.state().term.input, "Get-ChildItem");

    h.frame_with(vec![key(egui::Key::ArrowDown)]);
    assert!(
        h.state().term.input.is_empty(),
        "melewati yang terbaru = kembali ke draft"
    );
    assert!(!h.state().term.history.is_navigating());
}

/// Saat perintah berjalan, yang tampil adalah Stop — bukan dua tombol yang
/// bisa ditekan bersamaan.
#[test]
fn tombol_stop_menggantikan_jalankan_saat_berjalan() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Terminal;
    h.screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 1800.0));
    h.state_mut().term.job = Some(crate::gui::term_job::Job::running_stub(
        crate::gui::term_job::TaskKind::Run,
        "git clone https://contoh/repo.git",
    ));
    let shapes = h.frame();

    find_text(&shapes, "Stop");
    assert!(
        !texts(&shapes).iter().any(|(_, t)| t == "Jalankan"),
        "tombol Jalankan harus hilang selama perintah berjalan"
    );
    // Perintah yang sedang berjalan ditampilkan sebagai gema `PS>`.
    assert!(texts(&shapes).iter().any(|(_, t)| t.contains("git clone")));
    // Output yang sudah keluar tetap terlihat selama berjalan.
    assert!(texts(&shapes).iter().any(|(_, t)| t == "setengah jalan"));
}

/// Exit code ditampilkan; yang bukan nol berwarna bahaya, yang nol berwarna
/// sukses. Warna dibuktikan dari bentuk yang dilukis.
#[test]
fn exit_code_ditampilkan_dengan_warna_yang_benar() {
    use crate::gui::term_job::ExitLine;

    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Terminal;
    h.screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 1800.0));
    h.state_mut().term.output = "fatal: not a git repository".into();
    // Tema dipatok eksplisit: `System` mengikuti tema OS, sehingga warna yang
    // dilukis bergantung pada mesin yang menjalankan test. Percobaan pertama
    // membandingkan dengan `DARK` tanpa mematok tema dan **gagal di Linux**
    // (di sana OS dianggap terang). Yang ingin dibuktikan bukan "warnanya
    // kebetulan sama", melainkan "warna keluar yang dilukis = warna bahaya /
    // sukses dari tema yang sedang aktif".
    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        h.state_mut().theme = mode;
        let palette = mode.colors(false);

        h.state_mut().term.exit = Some(ExitLine::new(128, false, false));
        let shapes = h.frame();
        find_text(&shapes, "exit 128");
        assert_eq!(
            shape_color(&shapes, "exit 128"),
            palette.danger,
            "exit bukan nol harus berwarna bahaya pada tema {mode:?}"
        );

        h.state_mut().term.exit = Some(ExitLine::new(0, false, false));
        let shapes = h.frame();
        find_text(&shapes, "exit 0");
        assert_eq!(
            shape_color(&shapes, "exit 0"),
            palette.success,
            "exit nol harus berwarna sukses pada tema {mode:?}"
        );
    }
    h.state_mut().theme = ThemeMode::Dark;

    h.state_mut().term.exit = Some(ExitLine::new(-1, true, false));
    let shapes = h.frame();
    find_text(&shapes, "exit -1 · dihentikan pengguna");
}

/// "Bersihkan output" benar-benar mengosongkan panel — dan tidak menyentuh
/// riwayat perintah (itu tombol lain).
#[test]
fn bersihkan_output_tidak_menghapus_riwayat() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Terminal;
    h.screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 1800.0));
    h.state_mut().term.output = "hasil lama".into();
    h.state_mut().term.history.push("git status");
    let shapes = h.frame();

    h.click(find_text(&shapes, "Bersihkan output").center());
    h.frame();

    assert!(h.state().term.output.is_empty());
    assert_eq!(
        h.state().term.history.len(),
        1,
        "riwayat tidak boleh ikut terhapus"
    );
}

/// Dropdown riwayat: perintah terbaru tampil paling atas dan bisa diklik
/// untuk dimasukkan ke kotak perintah.
#[test]
fn riwayat_bisa_dibuka_dan_dipilih() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Terminal;
    h.screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 1800.0));
    h.state_mut().term.history.push("git status");
    h.state_mut().term.history.push("npm install");
    let shapes = h.frame();

    h.click(find_text(&shapes, "Riwayat (2)").center());
    let shapes = h.frame();
    let item = find_text(&shapes, "npm install");
    h.click(item.center());
    h.frame();

    assert_eq!(h.state().term.input, "npm install");
    assert!(
        !h.state().term.show_history,
        "dropdown menutup setelah dipilih"
    );
}

/// Statistik workspace tampil setelah dihitung (di thread latar).
#[test]
fn isi_workspace_ditampilkan_setelah_dihitung() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Terminal;
    h.screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 1800.0));
    h.state_mut().term.ws = Some(crate::gui::term_job::WsStats {
        files: 3,
        bytes: 2048,
    });

    let shapes = h.frame();
    assert!(
        texts(&shapes)
            .iter()
            .any(|(_, t)| t.contains("berkas") && t.contains("2,0 KB")),
        "statistik workspace tidak tergambar: {:?}",
        texts(&shapes)
            .iter()
            .map(|(_, t)| t.as_str())
            .filter(|t| t.contains("KB") || t.contains("berkas"))
            .collect::<Vec<_>>()
    );
}

/// Kartu status menampilkan nilai PowerShell yang sudah diambil, bukan "—".
/// Datanya diisi langsung supaya test tidak menjalankan proses apa pun.
#[test]
fn kartu_status_menampilkan_versi_powershell() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Terminal;
    h.screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 1800.0));
    h.state_mut().term.info = crate::gui::state::InfoState::Ready(vec![
        ("PSVersion".into(), "7.4.6".to_string()),
        ("PSEdition".into(), "Core".to_string()),
        ("Arch".into(), "X64".to_string()),
    ]);

    let shapes = h.frame();
    for nilai in ["7.4.6", "Core", "X64"] {
        find_text(&shapes, nilai);
    }
    // Tombol "Buka di Explorer" hanya ada di kartu ini.
    find_text(&shapes, "Buka di Explorer");
}

/// Tombol "Tes shell" menampilkan hasil diagnostik apa adanya — termasuk saat
/// shell belum terdeteksi, yang harus muncul sebagai pesan, bukan diam saja.
#[test]
fn tes_shell_menampilkan_hasil_diagnostik() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Terminal;
    h.screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 1800.0));
    // Shell dipatok ke keadaan "tidak ditemukan" supaya tata letak **tidak
    // bergeser** saat deteksi latar selesai. Percobaan pertama membiarkannya
    // `Unknown`: deteksi selesai di antara dua frame, kartu status tumbuh
    // (pesan galat panjang), dan klik pada koordinat lama jadi meleset.
    h.state_mut().shell =
        crate::gui::state::ShellProbe::Missing("powershell.exe tidak ada (uji)".to_string());

    let shapes = h.frame();
    h.click(find_text(&shapes, "Tes shell").center());
    let shapes = h.frame();

    // Judul bagian digambar oleh `widgets::section` dalam huruf besar.
    find_text(&shapes, "HASIL TES SHELL");
    let teks = texts(&shapes);
    // Di Linux `powershell.exe` tidak ada, jadi hasil tesnya pesan galat —
    // yang penting pesan itu **sampai ke layar** dengan penanda `!`, bukan
    // gagal diam-diam seperti percobaan pertama.
    assert!(
        teks.iter().any(|(_, t)| t.starts_with("! ")),
        "pesan galat diagnostik tidak tergambar: {:?}",
        teks.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>()
    );

    // Kartu bisa ditutup dan tidak muncul lagi.
    h.click(find_text(&shapes, "Tutup").center());
    let shapes = h.frame();
    assert!(
        !texts(&shapes).iter().any(|(_, t)| t == "HASIL TES SHELL"),
        "kartu diagnostik harus hilang setelah ditutup"
    );
}

/// Tombol "Ulangi" mengisi kotak dengan Perintah terakhir yang dijalankan.
/// Percobaan pertama memakai potongan *output* sebagai label, sementara
/// klik-nya mengulang perintah dari riwayat — label dan perbuatan berbeda.
#[test]
fn tombol_ulangi_mengisi_perintah_terakhir() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Terminal;
    h.screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 1800.0));
    h.state_mut().term.history.push("git status");
    h.state_mut().term.output = "On branch main".into();

    let shapes = h.frame();
    let tombol = texts(&shapes)
        .into_iter()
        .find(|(_, t)| t.starts_with("Ulangi:"))
        .unwrap_or_else(|| panic!("tombol Ulangi tidak ada: {:?}", texts(&shapes)));
    assert!(
        tombol.1.contains("git status"),
        "label harus perintah terakhir, bukan output: {}",
        tombol.1
    );

    h.click(tombol.0.center());
    assert_eq!(h.state().term.input, "git status");
}

/// Tombol X → tray hanya berlaku kalau setelan "jalan di latar belakang" aktif.
#[test]
fn jendela_disembunyikan_ke_tray_hanya_bila_diminta() {
    let mut h = Harness::with_default_state();

    h.state_mut().prefs.background_run = false;
    let (_, canceled) = h.frame_closing();
    assert!(
        !canceled && !h.gui.hidden_for_test(),
        "tanpa setelan background, X harus menutup aplikasi"
    );

    h.state_mut().prefs.background_run = true;
    let (_, canceled) = h.frame_closing();
    assert!(canceled, "X harus dibatalkan saat jalan di latar belakang");
    assert!(
        h.gui.hidden_for_test(),
        "jendela harus ditandai tersembunyi"
    );

    let ctx = h.ctx.clone();
    h.gui.show_window_for_test(&ctx);
    assert!(
        !h.gui.hidden_for_test(),
        "tray Show harus memunculkan jendela"
    );
}

/// Panel aktivitas yang terbuka tidak boleh mendorong kotak chat keluar layar.
#[test]
fn panel_aktivitas_tidak_menutupi_kotak_chat() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Chat;
    h.state_mut().active_session = Some("uji".into());
    h.state_mut().chat.push_step("uji", "run_command ls", 1.0);
    h.state_mut().chat.steps_open = true;

    let shapes = h.frame();
    let kirim = find_text(&shapes, "Kirim");
    assert!(
        kirim.max.y <= h.screen.max.y,
        "tombol Kirim keluar layar: {kirim:?} vs layar {:?}",
        h.screen
    );
    find_text(&shapes, "Mengerjakan…");
}

/// Kotak cari di dropdown model harus bisa diketik: popup tidak boleh
/// menutup diri pada klik pertama (bug lama `ComboBox`).
#[test]
fn pencarian_dropdown_model_bisa_diketik_dan_memilih() {
    use crate::gui::state::ProviderRow;

    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Chat;
    h.state_mut().active_session = Some("uji".into());
    h.state_mut().chat.providers = vec![ProviderRow {
        id: "p1".into(),
        name: "OpenAI".into(),
        model: "gpt-utama".into(),
        models: vec!["gpt-utama".into(), "claude-sonet".into()],
        has_key: true,
        is_default: true,
    }];
    h.state_mut().chat.provider_id = "p1".into();
    h.state_mut().chat.model = "gpt-utama".into();

    // Buka dropdown lewat tombol modelnya.
    let shapes = h.frame();
    let trigger = find_text(&shapes, "gpt-utama");
    let shapes = h.click(trigger.center());
    assert!(h.state().chat.model_menu_open, "popup model harus terbuka");
    // Daftar provider/model tergambar di popup. Hint kotak cari tidak
    // diassert: egui tidak menggambar placeholder saat field terfokus.
    assert!(
        texts(&shapes).iter().any(|(_, t)| t == "OpenAI"),
        "isi popup (provider) tidak tergambar"
    );

    // Ketik di kotak cari: popup harus tetap terbuka dan daftar terfilter.
    let shapes = h.frame_with(vec![Event::Text("claude".into())]);
    assert_eq!(h.state().chat.model_query, "claude");
    assert!(h.state().chat.model_menu_open, "popup menutup saat mengetik");
    assert!(
        texts(&shapes).iter().any(|(_, t)| t.contains("claude-sonet")),
        "model hasilfilter tidak tergambar"
    );

    // Klik modelnya: pilihan diterapkan dan popup tertutup.
    let item = texts(&shapes)
        .into_iter()
        .find(|(_, t)| t.contains("claude-sonet") && !t.contains("gpt-utama"))
        .expect("baris claude-sonet");
    h.click(item.0.center());
    assert_eq!(h.state().chat.model, "claude-sonet");
    assert!(!h.state().chat.model_menu_open, "popup harus tertutup setelah memilih");
}

/// T8 (A-I4): komposer penuh sesak di jendela pendek — panel aktivitas
/// terbuka, reply terpasang, saran skill diminta, dan banyak lampiran
/// ber-nama panjang membungkus — tombol Kirim harus tetap tergambar DI
/// DALAM clip panel/layar (di kode BASE ia terpotong keluar panel,
/// bentuk teksnya dibuang egui/di luar clip), dan kotak teks bisa
/// dicapai dengan menggulir wilayah tengah komposer.
#[test]
fn komposer_panjang_tombol_kirim_tetap_di_layar() {
    let mut h = Harness::with_default_state();
    h.screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 400.0));
    let s = h.state_mut();
    s.tab = Tab::Chat;
    s.active_session = Some("uji".into());
    s.chat.push_step("uji", "run_command ls", 1.0);
    s.chat.steps_open = true;
    s.chat.reply_target = Some("target-pesan".into());
    s.draft = "/a".to_string();
    for i in 0..8 {
        s.chat.attachments.push(Attachment {
            path: format!("C:\\uji\\lampiran-{i}.txt"),
            name: format!("nama-berkas-sangat-panjang-nomor-{i}-sekali.txt"),
            kind: "text".to_string(),
        });
    }

    // Biarkan panel dua-pass menetap beberapa frame.
    let mut shapes = h.frame_clipped();
    for _ in 0..4 {
        shapes = h.frame_clipped();
    }
    let (kirim, clip) = teks_dan_clip(&shapes, "Kirim");
    assert!(
        kirim.min.x >= clip.min.x - 1.0
            && kirim.max.x <= clip.max.x + 1.0
            && kirim.min.y >= clip.min.y - 1.0
            && kirim.max.y <= clip.max.y + 1.0,
        "tombol Kirim terpotong clip panel: rect={kirim:?} clip={clip:?}"
    );
    assert!(
        clip.min.x >= h.screen.min.x - 1.0
            && clip.max.x <= h.screen.max.x + 1.0
            && clip.min.y >= h.screen.min.y - 1.0
            && clip.max.y <= h.screen.max.y + 1.0,
        "clip tombol Kirim keluar layar: clip={clip:?} layar={:?}",
        h.screen
    );
    assert!(
        kirim.max.y <= h.screen.max.y,
        "tombol Kirim keluar layar: {kirim:?} vs layar {:?}",
        h.screen
    );

    // SELURUH strip aksi terpaku harus muat, bukan hanya Kirim —
    // label centang juga di dalam clip panel dan di dalam layar.
    // Strip ini SATU baris ramping tanpa kartu pembungkus (centang +
    // nama provider di kiri, Kirim rata kanan), dan cadangannya
    // dihitung persis dari tingginya (spacing + SP_XS + baris 36·s);
    // cadangan yang terlalu kecil membuat dasar strip meluap
    // melewati clip panel di skenario cap 0,7×400px ini walau Kirim
    // masih terlihat.
    let (centang, clip_centang) = teks_dan_clip(&shapes, "Ikuti bawah");
    assert!(
        centang.min.x >= clip_centang.min.x - 1.0
            && centang.max.x <= clip_centang.max.x + 1.0
            && centang.min.y >= clip_centang.min.y - 1.0
            && centang.max.y <= clip_centang.max.y + 1.0,
        "baris centang strip aksi terpotong clip panel: rect={centang:?} clip={clip_centang:?}"
    );
    assert!(
        centang.max.y <= h.screen.max.y
            && centang.max.x <= h.screen.max.x
            && clip_centang.max.y <= h.screen.max.y + 1.0,
        "baris centang strip aksi keluar layar: rect={centang:?} clip={clip_centang:?} layar={:?}",
        h.screen
    );
    // Prasyarat tata letak baru: centang dan Kirim SEBARIS dalam strip
    // yang sama — pita vertikalnya tumpang tindih dan centang di kiri
    // Kirim. (Di tata letak lama label centang berada di baris bawah
    // kartu, di bawah Kirim; prasyarat itu diganti, bukan dilemahkan:
    // tumpang tindih + urutan kiri−kanan membuktikan satu baris.)
    assert!(
        centang.min.y < kirim.max.y && kirim.min.y < centang.max.y,
        "prasyarat uji: centang dan Kirim harus sebaris (pita vertikal tumpang tindih): centang={centang:?} kirim={kirim:?}"
    );
    assert!(
        centang.max.x < kirim.min.x,
        "prasyarat uji: centang harus di kiri Kirim dalam strip: centang={centang:?} kirim={kirim:?}"
    );
    // Bentuk PALING BAWAH di clip panel yang sama dengan Kirim (rect
    // strip terpaku) juga harus di dalam layar — label centang saja
    // tidak cukup karena dasar strip bisa meluap melewati clip panel
    // walau labelnya masih terlihat bila cadangannya terlalu kecil.
    // Filter clip yang sama dengan Kirim membuang bentuk isi
    // ScrollArea tengah yang memang sengaja tergambar melewati
    // viewport gulirnya.
    // Hanya fill opak yang dihitung: rect bayangan (alpha < 255,
    // ter-offset dari bentuknya) sengaja melewati dasar bentuknya
    // beberapa px dan bukan bagian tata letak yang harus dimuat panel.
    fn bawah_terdalam(s: &Shape, m: &mut f32) {
        match s {
            Shape::Vec(v) => {
                for x in v {
                    bawah_terdalam(x, m);
                }
            }
            Shape::Rect(r) if r.fill.a() == 255 => *m = m.max(r.rect.max.y),
            Shape::Text(t) => *m = m.max(t.pos.y + t.galley.size().y),
            _ => {}
        }
    }
    let mut bawah = 0.0f32;
    for c in &shapes {
        if c.clip_rect == clip {
            bawah_terdalam(&c.shape, &mut bawah);
        }
    }
    assert!(
        bawah <= h.screen.max.y + 1.0,
        "bentuk terbawah (dasar strip aksi) meluap keluar layar: bawah={bawah} layar={:?}",
        h.screen
    );

    // Kotak teks adalah bagian terakhir wilayah gulir tengah: gulir
    // roda mouse di atas komposer membawanya ke dalam viewport.
    h.frame_with(vec![Event::PointerMoved(Pos2::new(640.0, 220.0))]);
    for _ in 0..40 {
        h.frame_with(vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::new(0.0, -10.0),
            modifiers: Modifiers::default(),
        }]);
    }
    let shapes = h.frame_clipped();
    assert!(
        teks_tergambar(&shapes, "/a"),
        "isi kotak teks harus tampak sesudah tengah komposer digulir"
    );
    // Tombol lampir "+" sebaris dengan kotak teks di wilayah gulir
    // yang sama, jadi ia ikut terlihat begitu baris itu tergulir masuk.
    assert!(
        teks_tergambar(&shapes, "+"),
        "tombol lampir harus tampak sesudah tengah komposer digulir (sebaris kotak teks)"
    );
}

/// COMPOSER-VISUAL: tata letak minimal terbaca sebagai satu unit —
/// tombol lampir "+" sebaris di kiri kotak teks (pita vertikalnya
/// tumpang tindih dengan hint kotak teks), dan strip terpaku di
/// bawahnya SATU baris ramping (centang sebaris dengan Kirim, di
/// kirinya), bukan kartu terpisah dengan Kirim dan centang di dua
/// baris berlawanan.
#[test]
fn komposer_minimal_lampir_sebaris_kotak_teks() {
    let mut h = Harness::with_default_state();
    h.state_mut().tab = Tab::Chat;
    h.state_mut().active_session = Some("uji".into());

    let mut shapes = h.frame();
    for _ in 0..3 {
        shapes = h.frame();
    }

    let lampir = find_text(&shapes, "+");
    let hint = find_text(
        &shapes,
        "Tulis pesan… (Enter kirim, Shift+Enter baris baru)",
    );
    assert!(
        lampir.min.y < hint.max.y && hint.min.y < lampir.max.y,
        "tombol lampir harus sebaris dengan kotak teks (pita vertikal tumpang tindih): lampir={lampir:?} hint={hint:?}"
    );
    assert!(
        lampir.max.x <= hint.min.x + 1.0,
        "tombol lampir harus di kiri kotak teks: lampir={lampir:?} hint={hint:?}"
    );

    let kirim = find_text(&shapes, "Kirim");
    let centang = find_text(&shapes, "Ikuti bawah");
    assert!(
        centang.min.y < kirim.max.y && kirim.min.y < centang.max.y,
        "centang dan Kirim harus sebaris dalam strip yang sama: centang={centang:?} kirim={kirim:?}"
    );
    assert!(
        centang.max.x < kirim.min.x,
        "centang harus di kiri Kirim dalam strip: centang={centang:?} kirim={kirim:?}"
    );
    assert!(
        kirim.center().y > hint.center().y,
        "strip terpaku harus di bawah baris kotak teks: kirim={kirim:?} hint={hint:?}"
    );
}

/// Seed dropdown tiga bagian untuk uji T8 (A-I3): dua provider cloud
/// (p1 aktif) + bagian lokal OpenCode.
fn seed_dropdown_tiga_bagian(h: &mut Harness) {
    use crate::gui::state::ProviderRow;
    let s = h.state_mut();
    s.tab = Tab::Chat;
    s.active_session = Some("s1".into());
    s.chat.providers = vec![
        ProviderRow {
            id: "p1".into(),
            name: "OpenAI".into(),
            model: "gpt-utama".into(),
            models: vec!["gpt-utama".into()],
            has_key: true,
            is_default: true,
        },
        ProviderRow {
            id: "p2".into(),
            name: "Mistral".into(),
            model: "mistral-utama".into(),
            models: vec!["mistral-utama".into()],
            has_key: true,
            is_default: false,
        },
        ProviderRow {
            id: crate::ocengine::LOCAL_PROVIDER_ID.into(),
            name: "OpenCode (lokal)".into(),
            model: "prov/model-lokal".into(),
            models: vec!["prov/model-lokal".into()],
            has_key: true,
            is_default: false,
        },
    ];
    s.chat.provider_id = "p1".into();
    s.chat.model = "gpt-utama".into();
    seed_model_lokal(h);
}

fn buka_dropdown(h: &mut Harness) -> Vec<Shape> {
    let shapes = h.frame();
    let trigger = find_text(&shapes, "gpt-utama");
    h.click(trigger.center());
    assert!(h.state().chat.model_menu_open, "popup model harus terbuka");
    h.frame()
}

/// Rect tombol "Ambil dari server" ke-`idx` (urut atas ke bawah).
fn rect_tombol_ambil(shapes: &[Shape], idx: usize) -> Rect {
    let mut rects: Vec<Rect> = texts(shapes)
        .into_iter()
        .filter(|(_, t)| t == "Ambil dari server")
        .map(|(r, _)| r)
        .collect();
    rects.sort_by(|a, b| a.min.y.partial_cmp(&b.min.y).unwrap());
    rects[idx]
}

/// T8 (A-I3): tiap bagian provider (termasuk lokal) punya tombol ambil
/// sendiri, dan tidak ada tombol global duplikat di footer.
#[test]
fn tombol_ambil_per_bagian_tanpa_global() {
    let mut h = Harness::with_default_state();
    seed_dropdown_tiga_bagian(&mut h);
    let shapes = buka_dropdown(&mut h);

    let count = texts(&shapes)
        .iter()
        .filter(|(_, t)| t == "Ambil dari server")
        .count();
    assert_eq!(
        count, 3,
        "tepat satu tombol ambil per bagian (2 cloud + lokal), tanpa global"
    );
}

/// T8 (A-I3): klik ambil di bagian NON-aktif memulai pekerjaan untuk
/// provider bagian itu (origin tertangkap Chat{pid bagian}), provider
/// aktif tidak berubah, dan menu tetap terbuka. Seam cfg(test) di
/// `provider_for_fetch` memasok Provider tiruan loopback karena harness
/// DB-less; origin job diamati dari slot sebelum poll Provider mana pun.
#[test]
fn klik_ambil_bagian_nonaktif_origin_ke_bagian_itu() {
    use crate::gui::jobs::JobOrigin;

    let mut h = Harness::with_default_state();
    seed_dropdown_tiga_bagian(&mut h);
    let shapes = buka_dropdown(&mut h);
    let tombol_p2 = rect_tombol_ambil(&shapes, 1);
    h.click(tombol_p2.center());

    assert_eq!(
        h.state().provider.job.as_ref().map(|j| j.origin.clone()),
        Some(JobOrigin::Chat {
            pid: "p2".to_string()
        }),
        "origin pekerjaan harus Chat{{p2}} (bagian yang diklik)"
    );
    assert_eq!(
        h.state().chat.provider_id, "p1",
        "fetch tidak boleh mengganti provider aktif"
    );
    assert!(
        h.state().chat.model_menu_open,
        "menu harus tetap terbuka sesudah klik ambil"
    );
}

/// T8 (A-I3): pekerjaan sedang berjalan (seed seam cfg(test)) membuat
/// klik ambil bagian lain jujur memberitahu, tidak memulai yang baru.
#[test]
fn klik_ambil_saat_pekerjaan_berjalan_memberitahu() {
    use crate::gui::jobs::{JobKind as NetJobKind, JobOrigin, NetJob};

    let mut h = Harness::with_default_state();
    seed_dropdown_tiga_bagian(&mut h);
    let shapes = buka_dropdown(&mut h);
    h.state_mut().provider.job = Some(NetJob::finished_for_test(
        NetJobKind::Models,
        JobOrigin::Chat {
            pid: "p1".to_string(),
        },
        Err("belum selesai".to_string()),
    ));
    let tombol_p2 = rect_tombol_ambil(&shapes, 1);
    h.click(tombol_p2.center());

    let notice = h.state().notice.clone().unwrap_or_default();
    assert!(
        notice.contains("sedang berjalan"),
        "notice sudah-berjalan harus tampil: {notice:?}"
    );
    assert_eq!(
        h.state().provider.job.as_ref().map(|j| j.origin.clone()),
        Some(JobOrigin::Chat {
            pid: "p1".to_string()
        }),
        "tidak boleh ada pekerjaan baru; slot lama utuh"
    );
    assert_eq!(h.state().chat.provider_id, "p1");
    assert!(h.state().chat.model_menu_open, "menu harus tetap terbuka");
}

/// T8 (A-I3): klik ambil bagian LOKAL saat pekerjaan model lokal
/// sedang berjalan juga jujur memberitahu dan tidak memulai apa pun.
/// (Klik lokal saat tidak berjalan tidak didorong di harness: ia akan
/// men-spawn thread start-server sungguhan; jalur mulai-untuk-lokal
/// adalah `oc_refresh_models` yang sama dengan auto-fetch menu.)
#[test]
fn klik_ambil_lokal_saat_berjalan_memberitahu() {
    let mut h = Harness::with_default_state();
    seed_dropdown_tiga_bagian(&mut h);
    let shapes = buka_dropdown(&mut h);
    h.state_mut()
        .oc
        .running
        .insert(crate::ocengine::JobKind::Models);
    let tombol_lokal = rect_tombol_ambil(&shapes, 2);
    h.click(tombol_lokal.center());

    let notice = h.state().notice.clone().unwrap_or_default();
    assert!(
        notice.contains("sedang berjalan"),
        "notice sudah-berjalan harus tampil: {notice:?}"
    );
    assert!(
        h.state().provider.job.is_none(),
        "pekerjaan jaringan cloud tidak boleh dimulai"
    );
    assert_eq!(h.state().chat.provider_id, "p1");
    assert!(h.state().chat.model_menu_open, "menu harus tetap terbuka");
}

/// T8 (A-I3): jalur senyap (announce_running=false, dipakai auto-fetch
/// lokal/throttle) untuk target lokal yang sedang berjalan tidak
/// memberitahu apa pun dan tidak memulai pekerjaan.
#[test]
fn refresh_lokal_senyap_tetap_senyap_saat_berjalan() {
    let mut h = Harness::with_default_state();
    seed_dropdown_tiga_bagian(&mut h);
    h.state_mut()
        .oc
        .running
        .insert(crate::ocengine::JobKind::Models);
    let ctx = h.ctx.clone();

    let started = h.state_mut().refresh_chat_models_for(
        crate::ocengine::LOCAL_PROVIDER_ID,
        &ctx,
        false,
    );

    assert!(!started);
    assert_eq!(
        h.state().notice, None,
        "jalur senyap tidak boleh memberitahu saat sudah berjalan"
    );
}

/// Gagal membaca riwayat membatalkan pengiriman SEBELUM pesan disimpan:
/// draft, lampiran, dan target balasan utuh, tidak ada bubble, engine
/// tidak jalan, dan kegagalan tampil ke pengguna. Harness berjalan tanpa
/// database (`db::init` tidak pernah dipanggil di binary test ini), jadi
/// `session::messages` selalu gagal — persis jalur yang dulu diteruskan
/// sebagai riwayat kosong ke engine lewat `unwrap_or_default()`.
#[test]
fn kirim_dibatalkan_kalau_riwayat_gagal_dibaca() {
    let mut h = Harness::with_default_state();
    let ctx = h.ctx.clone();
    let s = h.state_mut();
    s.active_session = Some("s1".to_string());
    s.draft = "halo".to_string();
    s.chat.provider_id = "p1".to_string();
    s.chat.model = "m1".to_string();
    s.chat.attachments.push(Attachment {
        path: "x.txt".to_string(),
        name: "x.txt".to_string(),
        kind: "file".to_string(),
    });
    s.chat.reply_target = Some("m-target".to_string());

    crate::gui::screens::chat::send(s, &ctx);

    assert_eq!(
        s.draft, "halo",
        "draft harus utuh supaya bisa dikirim ulang"
    );
    assert_eq!(s.chat.attachments.len(), 1, "lampiran harus dikembalikan");
    assert_eq!(s.chat.reply_target.as_deref(), Some("m-target"));
    assert!(s.chat.messages.is_empty(), "tidak boleh ada bubble pesan");
    assert!(s.db_error.is_some(), "kegagalan DB harus tampil");
    assert!(s.notice.is_some(), "pengguna harus diberitahu");
    assert!(!s.chat.engine.is_running("s1"), "engine tidak boleh jalan");
}

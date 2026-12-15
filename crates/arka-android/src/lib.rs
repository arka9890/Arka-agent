//! Shim JNI untuk aplikasi Android.
//!
//! Crate ini **hanya** berisi:
//!  * semua fungsi `external fun` di `com.arka.agent.core.Arka`;
//!  * `JniEvents` (penerus kejadian ke Kotlin);
//!  * `proot_manager` + `ProotShell` (bagian yang butuh Linux/proot).
//!
//! Semua logika (AI, DB, agent loop, skill, file, setting) ada di
//! `arka_core`, sehingga bisa dipakai versi Windows tanpa JNI.

mod ctx;
mod events;
mod jni_util;
mod opencode_engine;
mod proot_manager;

use arka_core::{
    agent, ai, db, file, memory, paths, provider, session, settings, shell, terminal, ui, Events,
};
use events::JniEvents;
use jni_util as ju;
use serde_json::json;

use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jint, jlong};
use jni::{JNIEnv, JavaVM};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

// Permintaan batal instalasi & eksekusi terminal (global: hanya satu yang
// boleh berjalan sekaligus).
static EXEC_CANCEL: OnceLock<AtomicBool> = OnceLock::new();
static INSTALL_CANCEL: OnceLock<AtomicBool> = OnceLock::new();

fn exec_cancel() -> &'static AtomicBool {
    EXEC_CANCEL.get_or_init(|| AtomicBool::new(false))
}
fn install_cancel() -> &'static AtomicBool {
    INSTALL_CANCEL.get_or_init(|| AtomicBool::new(false))
}

/// Teruskan permintaan batal dari UI ke operasi yang sedang berjalan.
fn cancel_token(source: &'static AtomicBool) -> std::sync::Arc<AtomicBool> {
    let token = std::sync::Arc::new(AtomicBool::new(false));
    let token2 = token.clone();
    std::thread::spawn(move || {
        while !token2.load(Ordering::SeqCst) {
            if source.load(Ordering::SeqCst) {
                token2.store(true, Ordering::SeqCst);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    });
    token
}

// ------------------------------------------------- enkripsi API key
//
// Master key ada di Android Keystore, jadi enkripsi/dekripsi tetap di Kotlin
// (`ApiKeyEncryption`). Rust memanggilnya lewat `SecretStore`, supaya semua
// jalur (chat, tes koneksi, refresh model, daftar provider) otomatis memakai
// kunci yang sudah didekripsi tanpa perubahan di core.

static JAVA_VM: OnceLock<JavaVM> = OnceLock::new();
static SECRET_OBJ: OnceLock<GlobalRef> = OnceLock::new();

struct JniSecretStore;

/// Panggil `ApiKeyEncryption.<method>(value)` di Kotlin.
///
/// Thread yang sudah menempel ke JVM (mis. thread Kotlin saat init) dipakai
/// langsung; thread Rust baru di-attach lalu dilepas lagi. Tanpa pemisahan
/// ini, `AttachGuard` bisa melepas thread utama aplikasi dari JVM.
fn call_secret(method: &str, value: &str) -> Result<String, String> {
    let vm = JAVA_VM.get().ok_or("JNI belum siap")?;
    let obj = SECRET_OBJ.get().ok_or("JNI belum siap")?;
    match vm.get_env() {
        Ok(mut env) => call_secret_env(&mut env, obj, method, value),
        Err(_) => {
            let mut guard = vm
                .attach_current_thread()
                .map_err(|e| format!("Gagal attach ke JVM: {e}"))?;
            call_secret_env(&mut guard, obj, method, value)
        }
    }
}

fn call_secret_env(
    env: &mut JNIEnv,
    obj: &GlobalRef,
    method: &str,
    value: &str,
) -> Result<String, String> {
    let input = env
        .new_string(value)
        .map_err(|e| format!("Gagal membuat string JNI: {e}"))?;
    let result = match env.call_method(
        obj.as_obj(),
        method,
        "(Ljava/lang/String;)Ljava/lang/String;",
        &[JValue::Object(&input)],
    ) {
        Ok(v) => v,
        Err(e) => {
            // Exception Kotlin harus dibersihkan, kalau tidak semua panggilan
            // JNI berikutnya ikut gagal.
            let _ = env.exception_clear();
            return Err(format!("{method} gagal: {e}"));
        }
    };
    let obj = result
        .l()
        .map_err(|_| format!("{method} tidak mengembalikan String"))?;
    let s = JString::from(obj);
    env.get_string(&s)
        .map(|v| v.into())
        .map_err(|e| format!("Gagal membaca hasil {method}: {e}"))
}

impl arka_core::secret::SecretStore for JniSecretStore {
    fn protect(&self, plain: &str) -> Result<String, String> {
        // Kotlin mengembalikan nilai apa adanya kalau sudah berprefix.
        call_secret("encrypt", plain)
    }

    fn unprotect(&self, stored: &str) -> Result<String, String> {
        call_secret("decrypt", stored)
    }

    fn owns(&self, stored: &str) -> bool {
        stored.starts_with("enc:v1:")
    }
}

/// Simpan VM + objek Kotlin sekali, lalu daftarkan store.
fn init_secret_store(env: &mut JNIEnv) -> Result<(), String> {
    let vm = env.get_java_vm().map_err(|e| e.to_string())?;
    let _ = JAVA_VM.set(vm);
    let class = env
        .find_class("com/arka/agent/core/ApiKeyEncryption")
        .map_err(|e| format!("ApiKeyEncryption tidak ditemukan: {e}"))?;
    let instance = env
        .get_static_field(&class, "INSTANCE", "Lcom/arka/agent/core/ApiKeyEncryption;")
        .map_err(|e| format!("INSTANCE tidak ditemukan: {e}"))?;
    let obj = instance
        .l()
        .map_err(|_| "INSTANCE bukan objek".to_string())?;
    let global = env.new_global_ref(obj).map_err(|e| e.to_string())?;
    let _ = SECRET_OBJ.set(global);
    arka_core::secret::init(Box::new(JniSecretStore));
    Ok(())
}

fn tail_str(s: &str, n: usize) -> String {
    let v: Vec<char> = s.chars().collect();
    if v.len() <= n {
        return s.to_string();
    }
    v[v.len() - n..].iter().collect()
}

fn fail(env: &mut JNIEnv, msg: impl AsRef<str>) {
    let _ = env.throw_new("java/lang/RuntimeException", msg.as_ref());
}

fn json_str<'a>(env: &mut JNIEnv<'a>, value: &str) -> JString<'a> {
    match env.new_string(value) {
        Ok(s) => s,
        Err(_) => JString::default(),
    }
}

/// Jalankan [f] dengan penangkap panic (B-I4): panic yang lolos dari
/// `extern "system"` adalah UB / abort proses; di sini panic diubah
/// menjadi `Err(payload)` supaya pemanggil bisa melempar
/// `RuntimeException` (atau bentuk error khasnya sendiri) alih-alih app
/// mati tanpa exception. Payload panic di-downcast apa adanya:
/// `&str`/`String` tampil apa adanya, tipe lain menjadi generik.
fn catch_jni<F: FnOnce() -> T, T>(f: F) -> Result<T, String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(v) => Ok(v),
        Err(e) => {
            let msg = if let Some(s) = e.downcast_ref::<&str>() {
                s.to_string()
            } else if let Some(s) = e.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_string()
            };
            Err(msg)
        }
    }
}

/// Jalankan [f]; kalau gagal, lempar exception dan kembalikan string kosong.
/// Panic di dalam [f] juga menjadi exception (lewat [`catch_jni`]) —
/// inilah penampung utama batas JNI untuk semua entri yang memakai helper
/// ini.
fn json_result<'a>(
    env: &mut JNIEnv<'a>,
    f: impl FnOnce() -> Result<String, String>,
) -> JString<'a> {
    match catch_jni(f) {
        Ok(Ok(s)) => json_str(env, &s),
        Ok(Err(e)) => {
            fail(env, e);
            JString::default()
        }
        Err(p) => {
            fail(env, format!("internal panic: {p}"));
            JString::default()
        }
    }
}

fn unit_result(env: &mut JNIEnv, f: impl FnOnce() -> Result<(), String>) {
    match catch_jni(f) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            fail(env, e);
        }
        Err(p) => {
            fail(env, format!("internal panic: {p}"));
        }
    }
}

// ------------------------------------------------------------------ init

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_nativeInit<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    files_dir: JString<'local>,
    native_lib_dir: JString<'local>,
) {
    let files = ju::arg_str(&mut env, &files_dir);
    let libs = ju::arg_str(&mut env, &native_lib_dir);
    let result = catch_jni(|| -> Result<(), String> {
        paths::init(paths::AppPaths::android(files.clone().into(), libs.into()))?;
        db::init(&format!("{files}/arka.db"))?;
        // Enkripsi API key ada di Kotlin (Keystore); Rust memanggilnya lewat
        // JNI. Harus sebelum provider dibaca/ditulis.
        init_secret_store(&mut env)?;
        provider::seed_if_empty()?;
        // Enkripsi plaintext lama sekali; kegagalan (mis. Keystore rusak)
        // tidak boleh membuat aplikasi gagal start.
        let _ = provider::migrate_plaintext_keys();
        // Satu-satunya implementasi Shell di platform ini.
        shell::init(Box::new(proot_manager::ProotShell));
        proot_manager::check_executable()
    });
    match result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            fail(&mut env, e);
        }
        Err(p) => {
            fail(&mut env, format!("internal panic: {p}"));
        }
    }
}

// -------------------------------------------------------------- sessions

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_sessionsJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    json_result(&mut env, || {
        serde_json::to_string(&session::list()?).map_err(|e| e.to_string())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_createSession<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    title: JString<'local>,
    provider_id: JString<'local>,
    model: JString<'local>,
    workspace: JString<'local>,
) -> JString<'local> {
    let title = ju::arg_str(&mut env, &title);
    let provider_id = ju::arg_str(&mut env, &provider_id);
    let model = ju::arg_str(&mut env, &model);
    let workspace = ju::arg_str(&mut env, &workspace);
    json_result(&mut env, || {
        let p = if provider_id.trim().is_empty() {
            None
        } else {
            Some(provider_id.as_str())
        };
        let m = if model.trim().is_empty() {
            None
        } else {
            Some(model.as_str())
        };
        let s = session::create_in(&title, p, m, &workspace)?;
        serde_json::to_string(&s).map_err(|e| e.to_string())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_renameSession<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    id: JString<'local>,
    title: JString<'local>,
) {
    let id = ju::arg_str(&mut env, &id);
    let title = ju::arg_str(&mut env, &title);
    unit_result(&mut env, || session::rename(&id, &title));
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_deleteSession<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    id: JString<'local>,
) {
    let id = ju::arg_str(&mut env, &id);
    unit_result(&mut env, || session::delete(&id));
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_messagesJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    session_id: JString<'local>,
) -> JString<'local> {
    let session_id = ju::arg_str(&mut env, &session_id);
    json_result(&mut env, || {
        serde_json::to_string(&session::messages(&session_id)?).map_err(|e| e.to_string())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_addMessageReply<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    session_id: JString<'local>,
    role: JString<'local>,
    content: JString<'local>,
    attachments: JString<'local>,
    reply_to: JString<'local>,
) -> JString<'local> {
    let session_id = ju::arg_str(&mut env, &session_id);
    let role = ju::arg_str(&mut env, &role);
    let content = ju::arg_str(&mut env, &content);
    let attachments = ju::arg_str(&mut env, &attachments);
    let reply_to = ju::arg_str(&mut env, &reply_to);
    json_result(&mut env, || {
        let m = session::add_message_reply(
            &session_id,
            &role,
            &content,
            &attachments,
            if reply_to.is_empty() {
                None
            } else {
                Some(&reply_to)
            },
        )?;
        serde_json::to_string(&m).map_err(|e| e.to_string())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_messageJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    id: JString<'local>,
) -> JString<'local> {
    let id = ju::arg_str(&mut env, &id);
    json_result(&mut env, || match session::message(&id)? {
        Some(m) => serde_json::to_string(&m).map_err(|e| e.to_string()),
        None => Ok("null".into()),
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_addMessage<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    session_id: JString<'local>,
    role: JString<'local>,
    content: JString<'local>,
    attachments: JString<'local>,
) -> JString<'local> {
    let session_id = ju::arg_str(&mut env, &session_id);
    let role = ju::arg_str(&mut env, &role);
    let content = ju::arg_str(&mut env, &content);
    let attachments = ju::arg_str(&mut env, &attachments);
    json_result(&mut env, || {
        let m = session::add_message(&session_id, &role, &content, &attachments)?;
        serde_json::to_string(&m).map_err(|e| e.to_string())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_autotitleSession<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    session_id: JString<'local>,
    text: JString<'local>,
) {
    let session_id = ju::arg_str(&mut env, &session_id);
    let text = ju::arg_str(&mut env, &text);
    unit_result(&mut env, || session::autotitle(&session_id, &text));
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_setSessionModel<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    session_id: JString<'local>,
    provider_id: JString<'local>,
    model: JString<'local>,
) {
    let session_id = ju::arg_str(&mut env, &session_id);
    let provider_id = ju::arg_str(&mut env, &provider_id);
    let model = ju::arg_str(&mut env, &model);
    unit_result(&mut env, || {
        session::set_model(&session_id, &provider_id, &model)
    });
}

/// Ringkas riwayat sesi sekarang (manual, dari menu sesi di UI).
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_compactSession<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    session_id: JString<'local>,
) -> JString<'local> {
    let session_id = ju::arg_str(&mut env, &session_id);
    json_result(&mut env, || {
        // Sesi yang hilang seluruhnya tetap error seperti sebelumnya
        // (resolver memperlakukan sesi hilang sebagai "tanpa data tersimpan",
        // yang akan mengubah perilaku ini).
        let s = session::get(&session_id)?;
        // Pasangan provider+model lewat resolver bersama: provider tersimpan
        // yang masih hidup mempertahankan model tersimpannya; provider
        // tersimpan yang mati jatuh ke default DENGAN model utama default,
        // bukan model provider mati (C-I4).
        let stored_model = s.model.as_deref().unwrap_or("");
        let (p, model) = provider::resolve_provider_model(&session_id, "", stored_model)?;
        let summary = memory::compact_now(&p, &model, &session_id)?;
        Ok(json!({ "summary": summary }).to_string())
    })
}

// ------------------------------------------------------------- providers

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_providersJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    json_result(&mut env, || {
        serde_json::to_string(&provider::list()?).map_err(|e| e.to_string())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_saveProvider<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    json: JString<'local>,
) -> JString<'local> {
    let json = ju::arg_str(&mut env, &json);
    json_result(&mut env, || {
        let p: provider::Provider =
            serde_json::from_str(&json).map_err(|e| format!("Data provider tidak valid: {e}"))?;
        let saved = provider::save(p)?;
        serde_json::to_string(&saved).map_err(|e| e.to_string())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_deleteProvider<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    id: JString<'local>,
) {
    let id = ju::arg_str(&mut env, &id);
    unit_result(&mut env, || provider::delete(&id));
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_setDefaultProvider<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    id: JString<'local>,
) {
    let id = ju::arg_str(&mut env, &id);
    unit_result(&mut env, || provider::set_default(&id));
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_testProvider<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    json: JString<'local>,
) -> JString<'local> {
    let json = ju::arg_str(&mut env, &json);
    json_result(&mut env, || {
        let p: provider::Provider =
            serde_json::from_str(&json).map_err(|e| format!("Data provider tidak valid: {e}"))?;
        ai::test_connection(&p)
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_modelsJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    provider_id: JString<'local>,
) -> JString<'local> {
    let provider_id = ju::arg_str(&mut env, &provider_id);
    json_result(&mut env, || {
        let p = provider::get(&provider_id)?;
        let models = ai::list_models(&p)?;
        serde_json::to_string(&models).map_err(|e| e.to_string())
    })
}

/// Cek daftar model dari server secara manual (tombol refresh di UI).
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_refreshModels<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    provider_id: JString<'local>,
) -> JString<'local> {
    let provider_id = ju::arg_str(&mut env, &provider_id);
    json_result(&mut env, || {
        let p = provider::get(&provider_id)?;
        let models = ai::refresh_models(&p)?;
        provider::save_models(&provider_id, &models)?;
        serde_json::to_string(&models).map_err(|e| e.to_string())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_recordProviderUsage<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    provider_id: JString<'local>,
    tokens: jlong,
    requests: jlong,
) {
    let provider_id = ju::arg_str(&mut env, &provider_id);
    unit_result(&mut env, || {
        provider::record_usage(&provider_id, tokens, requests)
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_providerStatsJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    json_result(&mut env, || {
        let stats = provider::get_all_stats().map(|v| {
            v.into_iter()
                .map(|(id, s)| {
                    json!({
                        "id": id,
                        "total_tokens": s.total_tokens,
                        "total_requests": s.total_requests,
                        "last_used_at": s.last_used_at
                    })
                })
                .collect::<Vec<_>>()
        })?;
        serde_json::to_string(&stats).map_err(|e| e.to_string())
    })
}

// -------------------------------------------------------------------- AI

/// Kirim percakapan dan alirkan jawaban ke `cb.onDelta(text)`.
///
/// Blocking: panggil dari `Dispatchers.IO`. Semua kejadian (delta, tool,
/// persetujuan, selesai) lewat [`JniEvents`]; logikanya di
/// `arka_core::agent`.
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_chatStream<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    session_id: JString<'local>,
    provider_id: JString<'local>,
    model: JString<'local>,
    messages_json: JString<'local>,
    workspace: JString<'local>,
    cb: JObject<'local>,
) -> JString<'local> {
    // Argumen dibaca lebih dulu karena `env` kemudian dimiliki JniEvents.
    let req = agent::ChatRequest {
        session_id: ju::arg_str(&mut env, &session_id),
        provider_id: ju::arg_str(&mut env, &provider_id),
        model: ju::arg_str(&mut env, &model),
        messages_json: ju::arg_str(&mut env, &messages_json),
        workspace: ju::arg_str(&mut env, &workspace),
    };

    let events = JniEvents::new(env, cb);
    // B-I4: panic di core agent tidak boleh menyeberangi batas JNI.
    // JniEvents masih bisa dipakai sesudah unwind (borrow RefCell lepas
    // saat guard-nya jatuh selama unwind), jadi panic disampaikan lewat
    // events.error seperti jalur Err biasa, dan fungsi kembali "".
    let caught = catch_jni(|| run_chat(req, &events));
    match caught {
        Ok(Ok(id)) => {
            // Kembalikan JNIEnv supaya id pesan bisa dibuat sebagai JString.
            let mut env = events.into_env();
            json_str(&mut env, &id)
        }
        // Pesan error sudah dikirim lewat events.error().
        Ok(Err(_)) => JString::default(),
        Err(p) => {
            events.error(&format!("internal panic: {p}"));
            JString::default()
        }
    }
}

/// Badan chat yang dipanggil `chatStream` di bawah [`catch_jni`].
fn run_chat(req: agent::ChatRequest, events: &JniEvents<'_>) -> Result<String, String> {
    agent::chat(req, events)
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_cancelChat<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    session_id: JString<'local>,
) {
    let session_id = ju::arg_str(&mut env, &session_id);
    if let Err(p) = catch_jni(|| agent::request_cancel(&session_id)) {
        fail(&mut env, format!("internal panic: {p}"));
    }
}

/// Jawaban kartu persetujuan dari UI (Izinkan / Tolak).
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_resolveApproval<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    id: JString<'local>,
    approved: jboolean,
) {
    let id = ju::arg_str(&mut env, &id);
    if let Err(p) = catch_jni(|| ui::resolve_approval(&id, approved != 0)) {
        fail(&mut env, format!("internal panic: {p}"));
    }
}

/// Jawaban kartu persetujuan dengan tingkat izin: 0 tolak, 1 sekali,
/// 2 untuk sesi ini.
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_resolveApprovalChoice<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    id: JString<'local>,
    choice: jint,
) {
    let id = ju::arg_str(&mut env, &id);
    if let Err(p) = catch_jni(|| ui::resolve_approval_choice(&id, choice)) {
        fail(&mut env, format!("internal panic: {p}"));
    }
}

/// Jawaban pertanyaan pilihan ganda dari UI (indeks pilihan, < 0 = batal).
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_answerQuestion<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    id: JString<'local>,
    choice: jint,
) {
    let id = ju::arg_str(&mut env, &id);
    if let Err(p) = catch_jni(|| ui::answer_question(&id, choice)) {
        fail(&mut env, format!("internal panic: {p}"));
    }
}

// ----------------------------------------------------------------- files

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_filesJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    workspace: JString<'local>,
    path: JString<'local>,
) -> JString<'local> {
    let workspace = ju::arg_str(&mut env, &workspace);
    let path = ju::arg_str(&mut env, &path);
    json_result(&mut env, || {
        let root = ctx::workspace_root(&workspace)?;
        serde_json::to_string(&file::list_at(&root, &path)?).map_err(|e| e.to_string())
    })
}

/// Batas prefiks pratinjau teks native (AND-T7 / S-4): semua pemanggil
/// Kotlin `readText` bersifat tampil/konteks model (pratinjau file,
/// konteks lampiran teks yang dipotong lagi 20.000 karakter), jadi JNI
/// mengembalikan maksimal 1 MiB pertama. `read_text_at` di core tetap
/// menolak file > 2 MiB sebelum membaca; pemotongan di sini mengubah
/// rentang 1–2 MiB dari utuh menjadi prefiks terpotong di batas char.
const READ_TEXT_PREVIEW_MAX_BYTES: usize = 1024 * 1024;

fn truncate_to_max_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_readText<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    workspace: JString<'local>,
    path: JString<'local>,
) -> JString<'local> {
    let workspace = ju::arg_str(&mut env, &workspace);
    let path = ju::arg_str(&mut env, &path);
    json_result(&mut env, || {
        let root = ctx::workspace_root(&workspace)?;
        file::read_text_at(&root, &path)
            .map(|text| truncate_to_max_bytes(&text, READ_TEXT_PREVIEW_MAX_BYTES))
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_fileStat<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    workspace: JString<'local>,
    path: JString<'local>,
) -> JString<'local> {
    let workspace = ju::arg_str(&mut env, &workspace);
    let path = ju::arg_str(&mut env, &path);
    json_result(&mut env, || {
        let root = ctx::workspace_root(&workspace)?;
        serde_json::to_string(&file::stat_at(&root, &path)?).map_err(|e| e.to_string())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_deleteFile<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    workspace: JString<'local>,
    path: JString<'local>,
) {
    let workspace = ju::arg_str(&mut env, &workspace);
    let path = ju::arg_str(&mut env, &path);
    unit_result(&mut env, || {
        let root = ctx::workspace_root(&workspace)?;
        file::delete_at(&root, &path)
    });
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_mkdir<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    workspace: JString<'local>,
    path: JString<'local>,
) {
    let workspace = ju::arg_str(&mut env, &workspace);
    let path = ju::arg_str(&mut env, &path);
    unit_result(&mut env, || {
        let root = ctx::workspace_root(&workspace)?;
        file::mkdir_at(&root, &path)
    });
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_renameFile<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    workspace: JString<'local>,
    from: JString<'local>,
    to: JString<'local>,
) {
    let workspace = ju::arg_str(&mut env, &workspace);
    let from = ju::arg_str(&mut env, &from);
    let to = ju::arg_str(&mut env, &to);
    unit_result(&mut env, || {
        let root = ctx::workspace_root(&workspace)?;
        file::rename_at(&root, &from, &to)
    });
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_writeBytes<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    workspace: JString<'local>,
    path: JString<'local>,
    data: JByteArray<'local>,
) -> JString<'local> {
    let workspace = ju::arg_str(&mut env, &workspace);
    let path = ju::arg_str(&mut env, &path);
    let bytes = match env.convert_byte_array(&data) {
        Ok(b) => b,
        Err(_) => {
            fail(&mut env, "Data file tidak bisa dibaca");
            return JString::default();
        }
    };
    json_result(&mut env, || {
        let root = ctx::workspace_root(&workspace)?;
        let info = file::write_bytes_at(&root, &path, &bytes)?;
        serde_json::to_string(&info).map_err(|e| e.to_string())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_workspaceSize<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    workspace: JString<'local>,
) -> jlong {
    let workspace = ju::arg_str(&mut env, &workspace);
    let result = catch_jni(|| -> Result<i64, String> {
        let root = ctx::workspace_root(&workspace)?;
        file::workspace_size_at(&root)
    });
    match result {
        Ok(Ok(n)) => n,
        Ok(Err(e)) => {
            fail(&mut env, e);
            0
        }
        Err(p) => {
            fail(&mut env, format!("internal panic: {p}"));
            0
        }
    }
}

// -------------------------------------------------------- distro / shell

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_distroStatusJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    json_result(&mut env, || {
        let status = shell::active()?.status()?;
        serde_json::to_string(&status).map_err(|e| e.to_string())
    })
}

/// Unduh + pasang Ubuntu 24; progres lewat `cb.onProgress(percent, label)`.
///
/// Blocking (unduhan + apt): panggil dari `Dispatchers.IO`.
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_installUbuntu<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
    cb: JObject<'local>,
) {
    install_cancel().store(false, Ordering::SeqCst);
    let token = cancel_token(install_cancel());
    let events = JniEvents::new(env, cb);
    let caught = catch_jni(|| shell::active().and_then(|s| s.prepare(&events, token.as_ref())));
    token.store(true, Ordering::SeqCst);
    let result = match caught {
        Ok(r) => r,
        Err(p) => Err(format!("internal panic: {p}")),
    };
    if let Err(e) = result {
        events.error(&e);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_cancelInstall<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) {
    if let Err(p) = catch_jni(|| install_cancel().store(true, Ordering::SeqCst)) {
        fail(&mut env, format!("internal panic: {p}"));
    }
}

/// Jalankan perintah Linux di dalam Ubuntu; output streaming ke `cb.onOutput`.
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_execCommand<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    command: JString<'local>,
    workspace: JString<'local>,
    cb: JObject<'local>,
) -> jint {
    let command = ju::arg_str(&mut env, &command);
    let workspace = ju::arg_str(&mut env, &workspace);

    exec_cancel().store(false, Ordering::SeqCst);
    let token = cancel_token(exec_cancel());
    let events = JniEvents::new(env, cb);
    // Terminal mengikuti workspace sesi yang sedang dibuka, sama seperti tab
    // File. Tanpa ini perintah `touch x` di terminal mendarat di folder global
    // sementara tab File menampilkan folder sesi, dan pengguna melihat file
    // yang "hilang".
    let root = ctx::workspace_root_created(&workspace);
    // B-I4: panic masuk sebagai Err "internal panic: ..." dan jatuh ke
    // jalur Err lama di bawah (output + exit -1).
    let caught = catch_jni(|| -> Result<arka_core::shell::ExecOutcome, String> {
        match root {
            Err(e) => Err(e),
            Ok(root) => shell::active().and_then(|s| {
                // Terminal manual boleh jalan lama (`pip install`, build). Beda
                // dengan tool chat yang dibatasi 120 detik.
                s.exec_in_with_timeout(
                    &command,
                    Some(&root),
                    token.as_ref(),
                    &mut |chunk| events.output(chunk),
                    Some(std::time::Duration::from_secs(600)),
                )
            }),
        }
    });
    token.store(true, Ordering::SeqCst);
    let result = match caught {
        Ok(r) => r,
        Err(p) => Err(format!("internal panic: {p}")),
    };
    match result {
        Ok(outcome) => {
            // Beri penutup yang jelas: terminal tidak boleh terlihat "menggantung"
            // ketika perintah tidak menghasilkan output.
            if outcome.canceled {
                events.output("\n^C dihentikan\n");
            } else if outcome.timed_out {
                // Tanpa penanda ini, perintah panjang (apt/build) terpotong di
                // tengah output dan terlihat seperti terminal "macet".
                events.output(&format!(
                    "\n(timeout — perintah dihentikan karena melewati batas waktu, exit {})\n",
                    outcome.code
                ));
            } else if outcome.output.trim().is_empty() && outcome.code >= 0 {
                events.output(&format!("(perintah selesai, exit {})\n", outcome.code));
            } else if outcome.code > 0 {
                events.output(&format!("\n(exit {})\n", outcome.code));
            }
            outcome.code
        }
        Err(e) => {
            events.output(&format!("{e}\n"));
            -1
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_cancelExec<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) {
    if let Err(p) = catch_jni(|| exec_cancel().store(true, Ordering::SeqCst)) {
        fail(&mut env, format!("internal panic: {p}"));
    }
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_diagnostic<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    json_result(&mut env, || shell::active()?.diagnostic())
}

// ---------------------------------------------------------- desktop / VNC

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_desktopStatusJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    json_result(&mut env, proot_manager::desktop_status)
}

/// Pasang Xvnc + XFCE di dalam Ubuntu. Blocking; panggil dari `Dispatchers.IO`.
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_installDesktop<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
    cb: JObject<'local>,
) {
    // B-M10: reset flag batal seperti empat titik masuk install lain —
    // tanpa ini, desktop install yang menyusul pembatalan sebelumnya
    // langsung abort di pemeriksaan cancel pertama run_capture.
    install_cancel().store(false, Ordering::SeqCst);
    let cancel = cancel_token(install_cancel());
    let events = JniEvents::new(env, cb);
    let caught = catch_jni(|| proot_manager::install_desktop(&events, &cancel))
        .unwrap_or_else(|p| Err(format!("internal panic: {p}")));
    if let Err(e) = caught {
        events.error(&e);
    }
    cancel.store(true, Ordering::SeqCst);
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_startDesktop<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    json_result(&mut env, proot_manager::start_desktop)
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_stopDesktop<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) {
    unit_result(&mut env, proot_manager::stop_desktop)
}

/// Jalankan satu perintah xdotool di sesi X dengan batas waktu singkat.
fn xdotool(cmd: &str) -> i32 {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    match proot_manager::run_capture(
        cmd,
        &cancel,
        &mut |_| {},
        Some(std::time::Duration::from_secs(20)),
    ) {
        Ok((code, _)) => code,
        Err(_) => -1,
    }
}

/// Input mouse cadangan: jalankan xdotool langsung di sesi X (:1).
///
/// Dipakai kalau PointerEvent RFB tidak menggerakkan kursor. xdotool memakai
/// XTEST di server X, jadi tidak bergantung pada encoding/viewer VNC.
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_desktopMouse<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    x: jint,
    y: jint,
    click: jboolean,
) -> jint {
    let cmd = if click != 0 {
        format!("DISPLAY=:1 xdotool mousemove {x} {y} click 1")
    } else {
        format!("DISPLAY=:1 xdotool mousemove {x} {y}")
    };
    // B-I4: bentuk error lama fungsi ini adalah kode -1 (tanpa exception).
    match catch_jni(|| xdotool(&cmd)) {
        Ok(code) => code,
        Err(_) => -1,
    }
}

/// Tombol khusus. Hanya nama yang ada di whitelist yang diteruskan ke shell.
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_desktopKey<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    key: JString<'local>,
) -> jint {
    let name = ju::arg_str(&mut env, &key);
    let aman = matches!(
        name.as_str(),
        "Return" | "Escape" | "BackSpace" | "Tab" | "Left" | "Right" | "Up" | "Down"
    );
    if !aman {
        return -1;
    }
    match catch_jni(|| xdotool(&format!("DISPLAY=:1 xdotool key --clearmodifiers {name}"))) {
        Ok(code) => code,
        Err(p) => {
            fail(&mut env, format!("internal panic: {p}"));
            -1
        }
    }
}

/// Ketik teks ke desktop. Tanda kutip tunggal di-escape supaya aman di shell.
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_desktopType<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    text: JString<'local>,
) -> jint {
    let isi = ju::arg_str(&mut env, &text);
    let escaped = isi.replace('\'', "'\\''");
    match catch_jni(|| {
        xdotool(&format!(
            "DISPLAY=:1 xdotool type --clearmodifiers --delay 12 -- '{escaped}'"
        ))
    }) {
        Ok(code) => code,
        Err(p) => {
            fail(&mut env, format!("internal panic: {p}"));
            -1
        }
    }
}

// ------------------------------------------------------------- VirGL (GPU)

static VIRGL_CHILD: OnceLock<Mutex<Option<Child>>> = OnceLock::new();

fn virgl_child() -> &'static Mutex<Option<Child>> {
    VIRGL_CHILD.get_or_init(|| Mutex::new(None))
}

/// Siapkan server VirGL Android + pustaka ANGLE, lalu nyalakan.
///
/// Server harus berjalan DI HOST (Android), bukan di proot, karena ia memakai
/// EGL/GLES Android. Proot Ubuntu disambung lewat socket /tmp/.virgl_test.
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_gpuEnableText<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    json_result(&mut env, || {
        use std::fs;
        use std::time::Duration;

        let base = paths::data_dir()?.join("virgl");
        let lib = base.join("lib");
        let tmp = base.join("tmp");
        fs::create_dir_all(&lib).map_err(|e| e.to_string())?;
        fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;

        let workspace = paths::workspace()?;
        let setup = workspace.join(".virgl-setup");
        fs::create_dir_all(&setup).map_err(|e| e.to_string())?;
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(180))
            .build()
            .map_err(|e| e.to_string())?;
        for (name, url) in [
            (
                "virgl.deb",
                "https://github.com/ar37-rs/virgl-angle/releases/download/latest/virglrenderer_1.1.1-latest_aarch64.deb",
            ),
            (
                "angle.deb",
                "https://github.com/ar37-rs/virgl-angle/releases/download/latest/angle-android_2.1.24570_minimal.deb",
            ),
        ] {
            let bytes = client
                .get(url)
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.bytes())
                .map_err(|e| format!("Gagal mengunduh {name}: {e}"))?;
            fs::write(setup.join(name), bytes).map_err(|e| e.to_string())?;
        }

        // Ekstrak memakai dpkg-deb di dalam Ubuntu (host tidak punya dpkg-deb).
        let extract = "mkdir -p /root/storage/.virgl-root; \
                       dpkg-deb -x /root/storage/.virgl-setup/angle.deb /root/storage/.virgl-root; \
                       dpkg-deb -x /root/storage/.virgl-setup/virgl.deb /root/storage/.virgl-root";
        let cancel = AtomicBool::new(false);
        let (code, out) = proot_manager::run_capture(
            extract,
            &cancel,
            &mut |_| {},
            Some(Duration::from_secs(300)),
        )?;
        if code != 0 {
            return Err(format!(
                "Gagal mengekstrak VirGL (exit {code}): {}",
                tail_str(&out, 500)
            ));
        }

        let prefix = workspace.join(".virgl-root/data/data/com.termux/files/usr");
        let angle = prefix.join("opt/angle-android/gl");
        let renderer = prefix.join("lib");
        for (from, to) in [
            (angle.join("libEGL_angle.so"), "libEGL.so.1"),
            (angle.join("libGLESv2_angle.so"), "libGLESv2.so.2"),
            (angle.join("libGLESv1_CM_angle.so"), "libGLESv1_CM.so.1"),
            (
                angle.join("libfeature_support_angle.so"),
                "libfeature_support_angle.so",
            ),
            (
                renderer.join("libvirglrenderer.so.1.9.1"),
                "libvirglrenderer.so.1",
            ),
        ] {
            if from.is_file() {
                fs::copy(&from, lib.join(to)).map_err(|e| e.to_string())?;
            }
        }

        let server = paths::native_lib_dir()?.join("libvirgl_test_server.so");
        if !server.is_file() {
            return Err("Biner server VirGL tidak ada di APK (arm64-v8a).".to_string());
        }
        let sock = tmp.join(".virgl_test");
        let mut cmd = Command::new(&server);
        cmd.arg("--use-egl-surfaceless")
            .arg("--use-gles")
            .env("LD_LIBRARY_PATH", lib.to_string_lossy().to_string())
            .env("TMPDIR", tmp.to_string_lossy().to_string())
            .env("VTEST_SOCKET_NAME", sock.to_string_lossy().to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .stdin(Stdio::null());
        // SAFETY: closure pre_exec hanya memanggil setsid() dan membaca
        // errno bila gagal; child menjadi leader grup sendiri
        // (pgid == pid) untuk kill(-pid) di bawah / gpuDisable.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let old = proot_manager::lock_recover(virgl_child()).take();
        if let Some(mut old) = old {
            // SAFETY: old adalah leader setsid (pre_exec di atas) dan
            // belum di-reap — pid tertahan Child, tidak terpakai ulang.
            unsafe { libc::kill(-(old.id() as i32), libc::SIGKILL) };
            let _ = proot_manager::wait_bounded(&mut old, Duration::from_secs(5));
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("Gagal menjalankan server VirGL: {e}"))?;
        *proot_manager::lock_recover(virgl_child()) = Some(child);
        proot_manager::set_gpu_active(true);
        std::thread::sleep(Duration::from_secs(2));
        Ok(format!(
            "Server VirGL aktif. Socket: {} ({})",
            sock.display(),
            if sock.exists() { "ada" } else { "belum ada" }
        ))
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_gpuDisable<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) {
    unit_result(&mut env, || {
        proot_manager::set_gpu_active(false);
        let taken = proot_manager::lock_recover(virgl_child()).take();
        if let Some(mut child) = taken {
            // SAFETY: child adalah leader setsid (pre_exec gpuEnableText)
            // dan belum di-reap — pgid == pid dan tidak terpakai ulang.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = proot_manager::wait_bounded(&mut child, std::time::Duration::from_secs(5));
        }
        Ok(())
    })
}

// ------------------------------------------------------------- OpenCode engine

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_opencodeStatusJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    match catch_jni(|| opencode_engine::status_json()) {
        Ok(s) => json_str(&mut env, &s),
        Err(p) => {
            fail(&mut env, format!("internal panic: {p}"));
            JString::default()
        }
    }
}

/// Unduh + pasang engine OpenCode (pinned). Progres lewat InstallCallback;
/// batal lewat `cancelInstall` yang sama seperti instalasi Ubuntu.
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_opencodeInstall<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
    cb: JObject<'local>,
) {
    install_cancel().store(false, Ordering::SeqCst);
    let token = cancel_token(install_cancel());
    let events = JniEvents::new(env, cb);
    let caught = catch_jni(|| {
        opencode_engine::install(
            |percent, label| events.progress(percent, label),
            token.as_ref(),
        )
    });
    token.store(true, Ordering::SeqCst);
    let result = match caught {
        Ok(r) => r,
        Err(p) => Err(format!("internal panic: {p}")),
    };
    if let Err(e) = result {
        events.error(&e);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_opencodeStart<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    workspace: JString<'local>,
) -> JString<'local> {
    let workspace = ju::arg_str(&mut env, &workspace);
    json_result(&mut env, || {
        opencode_engine::start_for_workspace(&workspace)
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_opencodeStop<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    json_result(&mut env, || opencode_engine::stop())
}

/// Daftarkan turn sesi lokal sedang berjalan (B-I2). WIRING KOTLIN ADA DI
/// AND-T6: Kotlin harus memanggil ini sebelum prompt lokal pertama dan
/// `opencodeTurnEnd` sesudah turn selesai (semua jalur keluar). Sampai
/// saat itu registry kosong di prod dan restart beda-workspace tidak
/// pernah ditolak — benar secara perilaku, hanya belum protektif.
/// Nama JNI persis: `opencodeTurnBegin(sessionId: String)` /
/// `opencodeTurnEnd(sessionId: String)` (external fun di `Arka`).
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_opencodeTurnBegin<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    session_id: JString<'local>,
) {
    let session_id = ju::arg_str(&mut env, &session_id);
    if let Err(p) = catch_jni(|| opencode_engine::turn_begin(&session_id)) {
        fail(&mut env, format!("internal panic: {p}"));
    }
}

/// Cabut registrasi turn sesi lokal (B-I2; pasangan `opencodeTurnBegin`).
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_opencodeTurnEnd<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    session_id: JString<'local>,
) {
    let session_id = ju::arg_str(&mut env, &session_id);
    if let Err(p) = catch_jni(|| opencode_engine::turn_end(&session_id)) {
        fail(&mut env, format!("internal panic: {p}"));
    }
}

/// Batas atas timeout HTTP JNI (B-M13): 900 dtk = maksimum tunggu
/// server-side milik askOpenCode di Kotlin; pemanggil yang mau lebih
/// cepat mengirim nilai lebih kecil. Tanpa clamp, thread IO Kotlin bisa
/// terblokir tanpa batas dari Rust.
const OPENCODE_HTTP_TIMEOUT_MAX_SECS: u64 = 900;

/// Satu permintaan HTTP ke server OpenCode lokal (basic auth ditambahkan
/// di Rust). Mengembalikan body apa adanya; error HTTP menjadi exception
/// berisi status + cuplikan body dari server.
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_opencodeHttp<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    method: JString<'local>,
    path: JString<'local>,
    body: JString<'local>,
    timeout_secs: jint,
) -> JString<'local> {
    let method = ju::arg_str(&mut env, &method);
    let path = ju::arg_str(&mut env, &path);
    let body = ju::arg_str(&mut env, &body);
    json_result(&mut env, || {
        opencode_engine::http(
            &method,
            &path,
            &body,
            (timeout_secs.max(1) as u64).min(OPENCODE_HTTP_TIMEOUT_MAX_SECS),
        )
    })
}

/// Cek versi engine terbaru dari registry npm: {latest, installed, updateAvailable}.
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_opencodeLatestJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    json_result(&mut env, || opencode_engine::latest_json())
}

/// Perbarui engine ke rilis terbaru lalu restart server bila sedang jalan.
/// Progres lewat InstallCallback; batal lewat `cancelInstall`.
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_opencodeUpdate<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
    cb: JObject<'local>,
) {
    install_cancel().store(false, Ordering::SeqCst);
    let token = cancel_token(install_cancel());
    let events = JniEvents::new(env, cb);
    let caught = catch_jni(|| {
        opencode_engine::update(
            |percent, label| events.progress(percent, label),
            token.as_ref(),
        )
    });
    token.store(true, Ordering::SeqCst);
    let result = match caught {
        Ok(r) => r,
        Err(p) => Err(format!("internal panic: {p}")),
    };
    if let Err(e) = result {
        events.error(&e);
    }
}

/// Pustaka GL vendor yang menandakan GPU mana yang dipakai perangkat.
const VENDOR_GL_LIBS: &[&str] = &[
    "/vendor/lib64/egl/libGLES_mali.so",
    "/vendor/lib64/libGLESv2_mali.so",
    "/vendor/lib64/egl/libGLESv2_adreno.so",
    "/vendor/lib64/egl/libEGL_adreno.so",
    "/vendor/lib64/egl/libEGL.so",
    "/system/lib64/libEGL.so",
    "/system/lib64/libvulkan.so",
];

/// Kesimpulan probe GPU. Dipisah dari `gpuProbeText` supaya bisa diuji di CI
/// (Linux) tanpa Android.
#[derive(Debug, PartialEq, Eq)]
enum GpuVerdict {
    /// Aplikasi tidak melihat /dev/dri sama sekali.
    NoDri,
    /// Hanya `cardN`, tanpa `renderD*`. Mesa butuh render node.
    NoRenderNode,
    /// `renderD*` ada tapi aplikasi tidak boleh membukanya.
    RenderNodeLocked,
    /// `renderD*` ada dan bisa dibuka: Mesa bisa memakai GPU langsung.
    RenderNodeOk,
}

fn gpu_verdict(dri_present: bool, render_nodes: usize, render_openable: bool) -> GpuVerdict {
    if !dri_present {
        GpuVerdict::NoDri
    } else if render_nodes == 0 {
        GpuVerdict::NoRenderNode
    } else if !render_openable {
        GpuVerdict::RenderNodeLocked
    } else {
        GpuVerdict::RenderNodeOk
    }
}

fn gpu_verdict_text(v: &GpuVerdict) -> &'static str {
    match v {
        GpuVerdict::NoDri => {
            "KESIMPULAN: aplikasi tidak melihat /dev/dri. Akselerasi GPU langsung \
             tidak mungkin; satu-satunya jalur adalah VirGL (server render di host \
             + socket /tmp/.virgl_test).\n"
        }
        GpuVerdict::NoRenderNode => {
            "KESIMPULAN: hanya cardN, TIDAK ada renderD*. Mesa (panfrost/lima/kgsl) \
             butuh render node; /dev/mali0 adalah driver kbase proprietary yang \
             tidak dipakai Mesa. Akselerasi langsung tidak mungkin — pakai VirGL.\n"
        }
        GpuVerdict::RenderNodeLocked => {
            "KESIMPULAN: renderD* ada tapi aplikasi tidak boleh membukanya (izin/SELinux). \
             Bandingkan gid node dengan grup aplikasi sebelum menyalahkan driver.\n"
        }
        GpuVerdict::RenderNodeOk => {
            "KESIMPULAN: renderD* ada dan bisa dibuka. Mesa berpotensi memakai GPU \
             langsung; uji dengan glxinfo/eglinfo sebelum mengaktifkan VirGL.\n"
        }
    }
}

/// Periksa apakah perangkat mengekspos GPU ke aplikasi dan apakah proot
/// melihat perangkat yang sama. Hasilnya teks siap baca di UI.
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_gpuProbeText<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    json_result(&mut env, || {
        /// Hasil pembacaan folder. Android membatasi /sys, jadi "tidak bisa
        /// dibaca" HARUS dibedakan dari "tidak ada" — dulu keduanya dilaporkan
        /// sebagai "TIDAK ADA" sehingga probe berbohong.
        enum DirListing {
            Missing,
            Denied(String),
            Found(Vec<String>),
        }

        impl DirListing {
            fn names(&self) -> &[String] {
                match self {
                    DirListing::Found(v) => v,
                    _ => &[],
                }
            }

            fn describe(&self) -> String {
                match self {
                    DirListing::Missing => "TIDAK ADA".to_string(),
                    DirListing::Denied(e) => format!("ADA (tidak bisa dibaca: {e})"),
                    DirListing::Found(v) if v.is_empty() => "ADA (kosong)".to_string(),
                    DirListing::Found(v) => v.join(", "),
                }
            }
        }

        fn entries(path: &str) -> DirListing {
            match std::fs::read_dir(path) {
                Ok(rd) => {
                    let mut v: Vec<String> = rd
                        .filter_map(|e| e.ok())
                        .map(|x| x.file_name().to_string_lossy().to_string())
                        .collect();
                    v.sort();
                    DirListing::Found(v)
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => DirListing::Missing,
                Err(e) => DirListing::Denied(e.to_string()),
            }
        }

        /// Node DRM yang benar-benar bisa dibuka aplikasi. `exists()` saja tidak
        /// cukup: /dev/dri/card0 sering ada tapi ditolak SELinux/izin grup.
        fn bisa_dibuka(path: &str) -> bool {
            use std::fs::OpenOptions;
            OpenOptions::new().read(true).write(true).open(path).is_ok()
                || OpenOptions::new().read(true).open(path).is_ok()
        }

        fn prop(key: &str) -> String {
            std::process::Command::new("getprop")
                .arg(key)
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "-".to_string())
        }

        let dri = entries("/dev/dri");
        let drm = entries("/sys/class/drm");
        let dri_present = !matches!(dri, DirListing::Missing);
        let dri_names = dri.names().to_vec();
        let render_nodes: Vec<String> = dri_names
            .iter()
            .filter(|n| n.starts_with("renderD"))
            .cloned()
            .collect();
        let render_openable = render_nodes
            .iter()
            .any(|n| bisa_dibuka(&format!("/dev/dri/{n}")));

        let mut out = String::new();
        out.push_str("=== PERANGKAT ANDROID ===\n");
        out.push_str(&format!("Model      : {}\n", prop("ro.product.model")));
        out.push_str(&format!("Chipset    : {}\n", prop("ro.board.platform")));
        out.push_str(&format!("Hardware   : {}\n", prop("ro.hardware")));
        out.push_str(&format!(
            "Android    : {}\n",
            prop("ro.build.version.release")
        ));
        out.push_str(&format!("/dev/dri   : {}\n", dri.describe()));
        out.push_str(&format!("/sys/class/drm : {}\n", drm.describe()));
        out.push_str(&format!(
            "renderD*   : {}\n",
            if render_nodes.is_empty() {
                "TIDAK ADA (Mesa tidak bisa memakai GPU langsung)".to_string()
            } else {
                format!(
                    "{} (bisa dibuka: {render_openable})",
                    render_nodes.join(", ")
                )
            }
        ));
        for dev in ["/dev/kgsl-3d0", "/dev/mali0", "/dev/nvidia0"] {
            let ada = std::path::Path::new(dev).exists();
            out.push_str(&format!(
                "{dev:<15}: {ada} (bisa dibuka: {})\n",
                ada && bisa_dibuka(dev)
            ));
        }
        out.push_str("Pustaka GL vendor:\n");
        for lib in VENDOR_GL_LIBS {
            out.push_str(&format!(
                "  {lib:<46}: {}\n",
                std::path::Path::new(lib).exists()
            ));
        }

        out.push_str("\n=== DALAM UBUNTU (proot) ===\n");
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let cmd = "echo '/dev/dri:'; ls -l /dev/dri 2>&1 | head -20; \
                   echo 'renderD:'; ls /dev/dri/renderD* 2>&1 | head -5; \
                   echo 'glxinfo:'; command -v glxinfo 2>/dev/null || echo '(tidak ada)'; \
                   echo 'mesa/GL:'; dpkg -l 2>/dev/null | grep -iE 'mesa|libgl1' | head -10 || true";
        let (code, guest) = proot_manager::run_capture(
            cmd,
            &cancel,
            &mut |_| {},
            Some(std::time::Duration::from_secs(30)),
        )
        .unwrap_or((-1, "Gagal menjalankan pemeriksaan di Ubuntu".to_string()));
        out.push_str(&guest);
        out.push_str(&format!("\n(exit {code})\n"));

        out.push_str("\n=== VIRGL (host) ===\n");
        match paths::data_dir() {
            Ok(dir) => {
                let sock = dir.join("virgl").join("tmp").join(".virgl_test");
                out.push_str(&format!(
                    "socket {}: {}\n",
                    sock.display(),
                    if sock.exists() { "ada" } else { "belum ada" }
                ));
            }
            Err(e) => out.push_str(&format!("folder data: gagal ({e})\n")),
        }
        out.push_str(&format!("server aktif: {}\n", proot_manager::gpu_active()));

        out.push('\n');
        out.push_str(gpu_verdict_text(&gpu_verdict(
            dri_present,
            render_nodes.len(),
            render_openable,
        )));
        Ok(out)
    })
}

// -------------------------------------------------------------- settings

/// Prompt sistem bawaan (isi awal editor prompt di Setelan).
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_defaultSystemPrompt<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    match catch_jni(|| agent::default_system_prompt()) {
        Ok(s) => json_str(&mut env, &s),
        Err(p) => {
            fail(&mut env, format!("internal panic: {p}"));
            JString::default()
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_settingsJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    json_result(&mut env, settings::all_json)
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_setSetting<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    key: JString<'local>,
    value: JString<'local>,
) {
    let key = ju::arg_str(&mut env, &key);
    let value = ju::arg_str(&mut env, &value);
    unit_result(&mut env, || settings::set(&key, &value));
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_terminalHistoryJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    json_result(&mut env, || {
        serde_json::to_string(&terminal::list()?).map_err(|e| e.to_string())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_pushTerminalHistory<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    command: JString<'local>,
) -> JString<'local> {
    let command = ju::arg_str(&mut env, &command);
    json_result(&mut env, || {
        serde_json::to_string(&terminal::push(&command)?).map_err(|e| e.to_string())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_clearTerminalHistory<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) {
    unit_result(&mut env, terminal::clear);
}

#[cfg(test)]
mod tests {
    /// Pastikan crate ini tetap kompilasi & nama modul tidak berubah.
    #[test]
    fn shell_registry_is_shared_with_core() {
        // Tidak menginisialisasi apa pun (butuh Android); hanya memastikan
        // tipe trait terlihat dari crate ini.
        let _: fn() -> Result<&'static dyn arka_core::Shell, String> = arka_core::shell::active;
    }

    use super::{gpu_verdict, gpu_verdict_text, GpuVerdict};

    #[test]
    fn verdict_tanpa_dri() {
        assert_eq!(gpu_verdict(false, 0, false), GpuVerdict::NoDri);
    }

    #[test]
    fn verdict_hanya_card_tanpa_render_node() {
        // Kasus device Mali: /dev/dri/card0 ada, renderD* tidak ada.
        assert_eq!(gpu_verdict(true, 0, false), GpuVerdict::NoRenderNode);
    }

    #[test]
    fn verdict_render_node_terkunci_izin() {
        assert_eq!(gpu_verdict(true, 1, false), GpuVerdict::RenderNodeLocked);
    }

    #[test]
    fn verdict_render_node_siap_pakai() {
        assert_eq!(gpu_verdict(true, 1, true), GpuVerdict::RenderNodeOk);
    }

    #[test]
    fn setiap_kesimpulan_punya_teks() {
        for v in [
            GpuVerdict::NoDri,
            GpuVerdict::NoRenderNode,
            GpuVerdict::RenderNodeLocked,
            GpuVerdict::RenderNodeOk,
        ] {
            let teks = gpu_verdict_text(&v);
            assert!(
                teks.starts_with("KESIMPULAN:"),
                "teks {v:?} tidak diawali KESIMPULAN"
            );
            assert!(teks.ends_with('\n'), "teks {v:?} tidak diakhiri newline");
        }
    }

    #[test]
    fn catch_jni_panic_str_jadi_err_berisi_payload() {
        let r: Result<i32, String> = super::catch_jni(|| -> i32 { panic!("boom-str") });
        let e = r.expect_err("panic &str harus jadi Err");
        assert!(e.contains("boom-str"), "payload panic hilang: {e}");
    }

    #[test]
    fn catch_jni_panic_string_jadi_err_berisi_payload() {
        let r: Result<i32, String> =
            super::catch_jni(|| -> i32 { std::panic::panic_any("boom-string".to_string()) });
        let e = r.expect_err("panic String harus jadi Err");
        assert!(e.contains("boom-string"), "payload panic hilang: {e}");
    }

    #[test]
    fn truncate_teks_pendek_tidak_berubah() {
        assert_eq!(super::truncate_to_max_bytes("halo", 1024), "halo");
        assert_eq!(super::truncate_to_max_bytes("", 0), "");
    }

    #[test]
    fn truncate_teks_panjang_jadi_prefiks_batas_byte() {
        let panjang = "a".repeat(2048);
        let hasil = super::truncate_to_max_bytes(&panjang, 1024);
        assert_eq!(hasil.len(), 1024);
        assert!(panjang.starts_with(&hasil));
    }

    #[test]
    fn truncate_tidak_memotong_tengah_karakter_unicode() {
        // 'é' = 2 byte; batas 3 byte harus mundur ke 2 byte (satu char utuh).
        let teks = "éééé";
        assert_eq!(super::truncate_to_max_bytes(teks, 3), "é");
        assert_eq!(super::truncate_to_max_bytes(teks, 4), "éé");
    }

    #[test]
    fn catch_jni_closure_normal_lolos_ok() {
        assert_eq!(super::catch_jni(|| 42), Ok(42));
        assert_eq!(
            super::catch_jni(|| "teks".to_string()),
            Ok("teks".to_string())
        );
    }
}

// --------------------------------------------------------------- skill
#[no_mangle]
pub extern "system" fn Java_com_arka_agent_core_Arka_skillsJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    json_result(&mut env, || {
        let skills = arka_core::skill::list_names();
        serde_json::to_string(&skills).map_err(|e| e.to_string())
    })
}

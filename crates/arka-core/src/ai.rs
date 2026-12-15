//! Klien AI: streaming chat ke provider `openai`-compatible dan `anthropic`.
//!
//! Streaming dibuat "pull" ([ChatStream::next]) supaya pemanggil JNI bisa
//! meneruskan tiap potongan ke UI sekaligus memeriksa tombol Stop tanpa
//! memaksa satu sama lain meminjam `JNIEnv`.

use crate::paths::Platform;
use crate::provider::Provider;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ChatMsg {
    pub role: String,
    pub content: String,
    /// Pesan assistant yang meminta tool call (OpenAI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Value>,
    /// Id tool call untuk pesan hasil (OpenAI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Isi pesan berupa blok (Anthropic: tool_use / tool_result).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<Value>,
    /// Metadata dari aplikasi; tidak pernah dikirim ke provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Waktu pesan dibuat (ms epoch), dipakai untuk menandai batas ringkasan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    /// Id pesan yang dibalas (fitur reply). Metadata saja: `agent::run_chat`
    /// mengubahnya menjadi kutipan di dalam `content` sebelum dikirim, jadi
    /// provider tidak pernah melihat kolom ini.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
}

impl ChatMsg {
    /// Pesan teks biasa tanpa tool call.
    pub fn plain(role: &str, content: &str) -> Self {
        Self {
            role: role.to_string(),
            content: content.to_string(),
            tool_calls: None,
            tool_call_id: None,
            blocks: None,
            id: None,
            created_at: None,
            reply_to: None,
        }
    }
}

/// Satu permintaan eksekusi perintah dari model.
#[derive(Clone, Debug)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

fn client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        // Bukan timeout total: jawaban panjang bisa berjalan lama.
        .timeout(Duration::from_secs(600))
        .user_agent("ArkaAgent/1.0")
        .build()
        .map_err(|e| format!("Klien HTTP gagal dibuat: {e}"))
}

/// Interval pemeriksaan saat stream sunyi: [`ChatStream::next`] bangun dari
/// menunggu channel tiap interval ini untuk memeriksa flag batal dan batas
/// idle, bukan menunggu timeout total 600 detik. Batas ini diterapkan di
/// sisi penerima channel (lihat `ChatStream`), bukan `reqwest`
/// `read_timeout`: builder blocking reqwest 0.12 tidak menyediakan
/// `read_timeout`, dan timeout di tengah `read_line` mergegukan baris parsial
/// maupun kelanjutan stream-nya.
const STREAM_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Batas sunyi tanpa data sebelum stream sungguhan dinyatakan timeout.
///
/// 180 detik dipilih jauh di atas jeda normal antar-token (termasuk
/// first-token model penalaran yang lambat, yang bisa sunyi puluhan detik),
/// jauh di bawah timeout total 600 detik dan deadline chat bawaan 900 detik.
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

/// Pesan dari thread pembaca stream ke [`ChatStream::next`].
enum StreamLine {
    Line(String),
    /// Read gagal di thread pembaca; thread selesai setelah mengirim ini.
    ReadError(std::io::ErrorKind, String),
}

/// Keputusan loop baca setelah sebuah read gagal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadOutcome {
    /// Coba baca lagi (timeout per-read biasa, stream belum terlalu lama sunyi).
    Retry,
    /// Anggap stream selesai (biasanya karena dibatalkan pemanggil).
    Eof,
    /// Kegagalan sungguhan: stream sunyi terlalu lama atau koneksi rusak.
    Error,
}

/// Keputusan murni hasil read: dibatalkan selalu menang (EOF supaya jalur
/// batal pemanggil yang berjalan), error timeout hanya gagal setelah idle
/// melewati [`STREAM_IDLE_TIMEOUT`], error lain langsung gagal.
fn decide_read_outcome(cancelled: bool, kind: std::io::ErrorKind, idle: Duration) -> ReadOutcome {
    if cancelled {
        return ReadOutcome::Eof;
    }
    let is_timeout = matches!(
        kind,
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    );
    if is_timeout && idle < STREAM_IDLE_TIMEOUT {
        ReadOutcome::Retry
    } else {
        ReadOutcome::Error
    }
}

/// Susun URL endpoint dari Base URL provider.
///
/// Base URL boleh ditulis dengan atau tanpa `/v1` (kebanyakan orang menyalin
/// dari dokumentasi provider yang menyertakannya).
///
/// Perhatikan: [path] adalah path **relatif** setelah `/v1`, dan tiap protokol
/// memakai nama berbeda — OpenAI-compatible memakai `chat/completions`,
/// Anthropic memakai `messages`. Jangan samakan keduanya.
pub fn endpoint(p: &Provider, path: &str) -> String {
    let base = p.base_url.trim().trim_end_matches('/');
    // Sebagian gateway sudah menyertakan versi API di base URL, mis.
    //   OpenAI    https://api.openai.com/v1
    //   Gemini    https://generativelanguage.googleapis.com/v1beta/openai
    //   OpenRouter https://openrouter.ai/api/v1
    // Menambahkan "/v1" lagi ke URL seperti itu menghasilkan 404, jadi hanya
    // tambahkan kalau base belum punya segmen versi.
    let has_version = base.ends_with("/v1")
        || base.ends_with("/v2")
        || base.contains("/v1beta")
        || base.ends_with("/openai");
    if has_version {
        format!("{base}/{path}")
    } else {
        format!("{base}/v1/{path}")
    }
}

/// Model free-tier OpenCode tidak bisa dipakai dari klien lain.
///
/// Dokumentasi Zen: "Free-tier chat models require OpenCode; use paid models
/// or Go from other clients." Akun baru yang hanya mengandalkan model gratis
/// akan selalu kena 429 di Arka walau kuotanya belum terpakai sama sekali.
fn is_opencode_free_model(provider: &Provider, model: &str) -> bool {
    if !provider.base_url.to_lowercase().contains("opencode.ai") {
        return false;
    }
    let m = model.trim().to_lowercase();
    m.contains("free") || m == "big-pickle"
}

fn describe_http_error(status: u16, body: &str, provider: &Provider, model: &str) -> String {
    let snippet: String = body.chars().take(400).collect();
    match status {
        401 | 403 => format!("API key ditolak provider (HTTP {status}). {snippet}"),
        404 => format!(
            "Endpoint atau model tidak ditemukan (HTTP 404). Periksa Base URL dan nama model. {snippet}"
        ),
        429 => {
            let mut msg = format!("Kuota/rate limit provider habis (HTTP 429). {snippet}");
            if is_opencode_free_model(provider, model) {
                msg.push_str(
                    " Model free OpenCode hanya bisa dipakai dari aplikasi OpenCode; \
                     dari Arka (klien lain) pakai model berbayar/Go dan pastikan \
                     saldo Console sudah terisi.",
                );
            }
            msg
        }
        _ => format!("Provider mengembalikan HTTP {status}. {snippet}"),
    }
}

fn auth_headers(
    rb: reqwest::blocking::RequestBuilder,
    p: &Provider,
) -> reqwest::blocking::RequestBuilder {
    if p.kind == "anthropic" {
        rb.header("x-api-key", p.api_key.trim())
            .header("anthropic-version", "2023-06-01")
    } else {
        rb.bearer_auth(p.api_key.trim())
    }
}

fn message_value(anthropic: bool, m: &ChatMsg) -> Value {
    let content = if let Some(blocks) = &m.blocks {
        blocks.clone()
    } else if m.tool_calls.is_some() && m.content.is_empty() {
        Value::Null
    } else {
        json!(m.content)
    };
    let mut v = json!({"role": m.role, "content": content});
    if !anthropic {
        if let Some(tc) = &m.tool_calls {
            v["tool_calls"] = tc.clone();
        }
        if let Some(id) = &m.tool_call_id {
            v["tool_call_id"] = json!(id);
        }
    }
    v
}

fn request_body(
    anthropic: bool,
    model: &str,
    messages: &[ChatMsg],
    with_tools: bool,
    include_usage: bool,
    platform: Platform,
    extra_tools: &[Value],
) -> Value {
    // Gabungkan SEMUA pesan system. Dulu hanya yang pertama yang dikirim,
    // jadi kartu memori/pengingat yang ditambahkan di ujung riwayat diam-diam
    // hilang sebelum sampai ke model.
    let system = {
        let parts: Vec<&str> = messages
            .iter()
            .filter(|m| m.role == "system")
            .map(|m| m.content.as_str())
            .collect();
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n\n"))
        }
    };
    let rest: Vec<Value> = messages
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| message_value(anthropic, m))
        .collect();
    if anthropic {
        let mut v = json!({
            "model": model,
            "max_tokens": 4096,
            "stream": true,
            "system": system,
            "messages": rest,
        });
        if with_tools {
            v["tools"] = crate::prompt::anthropic_tools_schema(platform);
            // Tool MCP (kalau ada server aktif) memakai bentuk yang sama.
            if !extra_tools.is_empty() {
                if let Some(arr) = v["tools"].as_array_mut() {
                    arr.extend_from_slice(extra_tools);
                }
            }
        }
        v
    } else {
        // OpenAI-compatible memakai pesan `system` di dalam array `messages`.
        // Sebelumnya pesan ini tersaring keluar dan tidak pernah dikirim,
        // sehingga model tidak menerima prompt sistem (termasuk ringkasan
        // konteks) sama sekali.
        let mut msgs = Vec::with_capacity(rest.len() + 1);
        if let Some(sys) = system {
            msgs.push(json!({"role": "system", "content": sys}));
        }
        msgs.extend(rest);
        let mut v = json!({"model": model, "stream": true, "messages": msgs});
        // Minta laporan token di chunk terakhir supaya statistik provider
        // bisa diisi. Endpoint lama yang tidak kenal `stream_options` akan
        // menolak request — karena itu `include_usage` dicoba terpisah
        // (lihat [ChatStream::open]).
        if include_usage {
            v["stream_options"] = json!({"include_usage": true});
        }
        if with_tools {
            v["tools"] = crate::prompt::tools_schema(platform);
            v["tool_choice"] = json!("auto");
            if !extra_tools.is_empty() {
                if let Some(arr) = v["tools"].as_array_mut() {
                    arr.extend_from_slice(extra_tools);
                }
            }
        }
        v
    }
}

/// Stream jawaban model. Pakai [ChatStream::next] sampai `None`, lalu
/// [ChatStream::take_tool_calls] untuk melihat permintaan tool (kalau ada).
pub struct ChatStream {
    /// Baris dari thread pembaca jaringan. Thread itu yang memblokir di
    /// `read_line` reqwest; `next()` menunggu channel ini dengan timeout,
    /// sehingga stream sunyi tetap bisa diperiksa flag batalnya berkala dan
    /// baris parsial di tangan thread pembaca tidak pernah terusik.
    reader: std::sync::mpsc::Receiver<StreamLine>,
    anthropic: bool,
    finished: bool,
    calls: Vec<ToolCall>,
    /// Total token yang dilaporkan provider (kalau endpoint mengirim `usage`).
    usage_tokens: i64,
    /// Flag batal pemanggil (kalau ada): diperiksa di setiap read timeout
    /// dan antar-baris, supaya Stop terasa cepat walau stream sunyi.
    cancel: Option<Arc<AtomicBool>>,
    /// Terakhir kali baris `data:` diterima; dasar batas idle sunyi.
    last_data_at: Instant,
}

impl ChatStream {
    /// Kirim permintaan dan kembalikan stream yang siap dibaca.
    ///
    /// Provider yang tidak mendukung function calling ditanya ulang tanpa
    /// tools supaya chat biasa tetap berfungsi (fallback).
    pub fn open(
        provider: &Provider,
        model: &str,
        messages: &[ChatMsg],
        platform: Platform,
    ) -> Result<Self, String> {
        Self::open_with_tools(provider, model, messages, platform, &[])
    }

    /// Seperti [open], plus tool tambahan dari luar (mis. server MCP).
    /// `extra_tools` sudah dalam bentuk protokol provider yang aktif.
    pub fn open_with_tools(
        provider: &Provider,
        model: &str,
        messages: &[ChatMsg],
        platform: Platform,
        extra_tools: &[Value],
    ) -> Result<Self, String> {
        Self::open_with_tools_cancel(provider, model, messages, platform, extra_tools, None)
    }

    /// Seperti [open_with_tools], dengan flag batal: connect/send yang masih
    /// menunggu tidak dimulai setelah batal, dan [`next`](Self::next) yang
    /// sunyi berhenti pada timeout read berikutnya.
    pub fn open_with_tools_cancel(
        provider: &Provider,
        model: &str,
        messages: &[ChatMsg],
        platform: Platform,
        extra_tools: &[Value],
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self, String> {
        Self::open_inner(
            provider,
            model,
            messages,
            true,
            platform,
            extra_tools,
            cancel,
        )
    }

    /// Seperti [open], tetapi tanpa tool schema. Dipakai untuk peringkasan
    /// konteks supaya model tidak menjawab dengan memanggil tool.
    pub fn open_without_tools(
        provider: &Provider,
        model: &str,
        messages: &[ChatMsg],
    ) -> Result<Self, String> {
        Self::open_without_tools_cancel(provider, model, messages, None)
    }

    /// Seperti [open_without_tools], dengan flag batal (lihat
    /// [open_with_tools_cancel]).
    pub fn open_without_tools_cancel(
        provider: &Provider,
        model: &str,
        messages: &[ChatMsg],
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self, String> {
        Self::open_inner(
            provider,
            model,
            messages,
            false,
            Platform::Android,
            &[],
            cancel,
        )
    }

    fn open_inner(
        provider: &Provider,
        model: &str,
        messages: &[ChatMsg],
        allow_tools: bool,
        platform: Platform,
        extra_tools: &[Value],
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self, String> {
        if provider.api_key.trim().is_empty() {
            return Err(format!(
                "API key untuk provider {} belum diisi. Buka tab Provider untuk mengisinya.",
                provider.name
            ));
        }
        let anthropic = provider.kind == "anthropic";
        // Path berbeda per protokol (lihat endpoint()).
        let url = if anthropic {
            endpoint(provider, "messages")
        } else {
            endpoint(provider, "chat/completions")
        };
        let mut last_error = "Gagal menghubungi provider".to_string();
        // Coba kombinasi (tools?, usage?). Provider yang menolak
        // `stream_options` akan bilang 400 — lalu dicoba tanpa usage supaya
        // chat tetap jalan (statistik token hanya kosong di kasus itu).
        // Kalau pemanggil tidak butuh tools (mis. peringkasan konteks),
        // cukup coba variasi usage saja.
        let combos: &[(bool, bool)] = if allow_tools {
            &[(true, true), (true, false), (false, false), (false, true)]
        } else {
            &[(false, true), (false, false)]
        };
        for &(with_tools, include_usage) in combos {
            // Pre-check murah sebelum send blocking: batal yang sudah masuk
            // sebelum percobaan ini tidak memulai panggilan provider baru.
            // Connect/send yang sedang terbang tetap dibatasi timeout klien
            // yang ada (connect 30s, total 600s) — tidak bisa diputus paksa.
            if cancel.as_ref().map_or(false, |f| f.load(Ordering::SeqCst)) {
                return Err("Dibatalkan.".to_string());
            }
            let body = request_body(
                anthropic,
                model,
                messages,
                with_tools,
                include_usage,
                platform,
                // Tool MCP hanya dikirim saat provider memang menerima tool.
                if with_tools { extra_tools } else { &[] },
            );
            let resp = auth_headers(client()?.post(&url).json(&body), provider)
                .send()
                .map_err(|e| format!("Gagal menghubungi provider: {e}"))?;
            if resp.status().is_success() {
                // Thread pembaca: satu-satunya yang memblokir di jaringan.
                // Channel terbatas memberi backpressure; receiver yang
                // di-drop (stream ditinggalkan karena batal/error/done)
                // membuat send berikutnya gagal dan thread keluar,
                // menutup koneksi responsnya.
                let (tx, rx) = std::sync::mpsc::sync_channel::<StreamLine>(64);
                std::thread::Builder::new()
                    .name("arka-ai-stream".into())
                    .spawn(move || {
                        let mut reader = BufReader::new(resp);
                        loop {
                            let mut line = String::new();
                            match reader.read_line(&mut line) {
                                Ok(0) => break,
                                Ok(_) => {
                                    if tx.send(StreamLine::Line(line)).is_err() {
                                        break;
                                    }
                                }
                                Err(e) => {
                                    let _ = tx.send(StreamLine::ReadError(e.kind(), e.to_string()));
                                    break;
                                }
                            }
                        }
                    })
                    .map_err(|e| format!("Thread pembaca stream gagal dimulai: {e}"))?;
                return Ok(Self {
                    reader: rx,
                    anthropic,
                    finished: false,
                    calls: Vec::new(),
                    usage_tokens: 0,
                    cancel: cancel.clone(),
                    last_data_at: Instant::now(),
                });
            }
            let status = resp.status().as_u16();
            let text = resp.text().unwrap_or_default();
            last_error = describe_http_error(status, &text, provider, model);
            // 400/422: biasanya "tools tidak didukung" atau
            // "stream_options tidak dikenal" — coba variasi berikutnya.
            // Kecuali error konteks terlalu panjang: mencoba 4 varian tidak
            // membantu dan hanya menambah latency. Biarkan agent loop yang
            // mengatur ulang anggaran lewat memory::prepare.
            if is_context_error(&last_error) {
                return Err(last_error);
            }
            if (400..=422).contains(&status) {
                continue;
            }
            return Err(last_error);
        }
        Err(last_error)
    }

    /// Ambil tool call yang terkumpul (dipanggil setelah stream habis).
    pub fn take_tool_calls(&mut self) -> Vec<ToolCall> {
        std::mem::take(&mut self.calls)
    }

    /// Total token yang dilaporkan provider untuk permintaan ini.
    /// 0 kalau provider tidak mengirim metadata `usage`.
    pub fn usage_tokens(&self) -> i64 {
        self.usage_tokens
    }

    /// Kumpulkan metadata `usage` dari chunk SSE.
    ///
    /// OpenAI mengirim `usage` di chunk terakhir kalau request memakai
    /// `stream_options.include_usage`; beberapa gateway mengirimnya di chunk
    /// pertama. Anthropic mengirim `input_tokens` di `message_start` dan
    /// `output_tokens` di `message_delta`.
    fn collect_usage(&mut self, json: &Value) {
        let mut add = 0i64;
        if let Some(total) = json.pointer("/usage/total_tokens").and_then(|v| v.as_i64()) {
            add = add.max(total);
        }
        let prompt = json
            .pointer("/usage/prompt_tokens")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let completion = json
            .pointer("/usage/completion_tokens")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if add == 0 && (prompt > 0 || completion > 0) {
            add = prompt + completion;
        }
        // Anthropic: message_start (input) + message_delta (output)
        let a_in = json
            .pointer("/message/usage/input_tokens")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let a_out = json
            .pointer("/usage/output_tokens")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if add == 0 && (a_in > 0 || a_out > 0) {
            add = a_in + a_out;
        }
        if add > 0 {
            // Jangan menimpa nilai yang lebih besar (beberapa provider mengirim
            // usage parsial di beberapa chunk).
            self.usage_tokens = self.usage_tokens.max(add);
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .map_or(false, |f| f.load(Ordering::SeqCst))
    }

    /// Potongan teks berikutnya. `None` = stream selesai (atau dibatalkan).
    pub fn next(&mut self) -> Option<Result<String, String>> {
        if self.finished {
            return None;
        }
        loop {
            // Antar-baris (termasuk banjir keepalive non-data) batal tetap
            // terlihat tanpa menunggu data teks berikutnya.
            if self.cancelled() {
                self.finished = true;
                return None;
            }
            // Menunggu channel dengan timeout per-read: thread pembaca tetap
            // memblokir di read_line-nya (baris parsial aman di sana), loop
            // ini bangun berkala untuk memutuskan Retry/Eof/Error.
            let line_owned = match self.reader.recv_timeout(STREAM_READ_TIMEOUT) {
                Ok(StreamLine::Line(l)) => l,
                Ok(StreamLine::ReadError(kind, msg)) => {
                    // Thread pembaca sudah selesai; retry tidak mungkin.
                    self.finished = true;
                    if decide_read_outcome(self.cancelled(), kind, self.last_data_at.elapsed())
                        == ReadOutcome::Eof
                    {
                        return None;
                    }
                    return Some(Err(format!("Koneksi ke provider terputus: {msg}")));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    match decide_read_outcome(
                        self.cancelled(),
                        std::io::ErrorKind::TimedOut,
                        self.last_data_at.elapsed(),
                    ) {
                        ReadOutcome::Eof => {
                            self.finished = true;
                            return None;
                        }
                        ReadOutcome::Retry => continue,
                        ReadOutcome::Error => {
                            self.finished = true;
                            return Some(Err(format!(
                                "Koneksi ke provider timeout: tidak ada data selama {} detik.",
                                STREAM_IDLE_TIMEOUT.as_secs()
                            )));
                        }
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.finished = true;
                    return None;
                }
            };
            let trimmed = line_owned.trim_end_matches(['\r', '\n']);
            let Some(payload) = trimmed.strip_prefix("data:") else {
                continue;
            };
            let payload = payload.trim();
            if payload == "[DONE]" {
                self.finished = true;
                return None;
            }
            if payload.is_empty() {
                continue;
            }
            self.last_data_at = Instant::now();
            let Ok(json) = serde_json::from_str::<Value>(payload) else {
                continue;
            };
            if let Some(err) = json
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
            {
                self.finished = true;
                return Some(Err(format!("Provider menolak permintaan: {err}")));
            }
            if let Err(e) = collect_tool_calls(&mut self.calls, self.anthropic, &json) {
                // Indeks tool call dari provider melewati batas aman: hentikan
                // stream sebagai error (jalur stream_error agent) alih-alih
                // menumbuhkan Vec sampai OOM (C-M8).
                self.finished = true;
                return Some(Err(e));
            }
            self.collect_usage(&json);
            let delta = if self.anthropic {
                json.pointer("/delta/text").and_then(|t| t.as_str())
            } else {
                json.pointer("/choices/0/delta/content")
                    .and_then(|t| t.as_str())
            };
            if let Some(text) = delta {
                if !text.is_empty() {
                    return Some(Ok(text.to_string()));
                }
            }
        }
    }
}

/// Apakah pesan error dari provider menandakan konteks terlalu panjang?
///
/// Dipakai untuk retry otomatis dengan anggaran token lebih kecil. Router
/// seperti combo round-robin bisa memilih model 8k walau request sebelumnya
/// dilayani model 128k, jadi batasnya baru ketahuan dari error ini.
pub fn is_context_error(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("context length")
        || m.contains("context_length")
        || m.contains("maximum context")
        || m.contains("too many tokens")
        || m.contains("reduce the length")
        || m.contains("prompt is too long")
        || m.contains("input is too long")
        || m.contains("token limit")
        || m.contains("exceeds the maximum")
}

/// Kirim percakapan dan kembalikan seluruh teks jawaban (tanpa streaming ke
/// UI, tanpa tools). Dipakai untuk meringkas konteks lama.
pub fn complete(provider: &Provider, model: &str, messages: &[ChatMsg]) -> Result<String, String> {
    complete_cancel(provider, model, messages, None)
}

/// Seperti [`complete`], dengan flag batal: stream yang dibatalkan di tengah
/// menghasilkan `Err("Dibatalkan.")`, bukan teks parsial yang tampak utuh
/// (pemanggil ringkasan akan menyimpannya sebagai ringkasan jadi).
pub fn complete_cancel(
    provider: &Provider,
    model: &str,
    messages: &[ChatMsg],
    cancel: Option<Arc<AtomicBool>>,
) -> Result<String, String> {
    let mut stream =
        ChatStream::open_without_tools_cancel(provider, model, messages, cancel.clone())?;
    let mut out = String::new();
    while let Some(item) = stream.next() {
        match item {
            Ok(delta) => out.push_str(&delta),
            Err(e) => return Err(e),
        }
    }
    if cancel.as_ref().map_or(false, |f| f.load(Ordering::SeqCst)) {
        return Err("Dibatalkan.".into());
    }
    if out.trim().is_empty() {
        return Err("Provider tidak mengirim ringkasan.".into());
    }
    Ok(out)
}

/// Batas absolut indeks tool call dari provider. Provider sah mengirim
/// indeks kecil berurutan (satu putaran jarang lebih dari belasan tool call);
/// 1024 sudah jauh di atas itu dan membatasi alokasi Vec terburuk apa pun
/// yang dikirim gateway yang rusak/hostile.
const MAX_TOOL_CALL_INDEX: usize = 1024;
/// Slack di atas jumlah tool call yang sudah terlihat: provider paralel yang
/// sah kadang melompati indeks sesaat (fragment datang tidak berurutan),
/// jadi indeks boleh menahun sampai jauh dari posisi append saat ini —
/// tetapi tidak sejauh jutaan.
const TOOL_CALL_INDEX_SLACK: usize = 64;

/// Predikat murni batas indeks tool call: indeks terlalu besar bila melewati
/// batas absolut ATAU melampaui `calls_len + slack`.
fn tool_call_index_too_large(index: usize, calls_len: usize) -> bool {
    index > MAX_TOOL_CALL_INDEX || index > calls_len + TOOL_CALL_INDEX_SLACK
}

/// Kumpulkan potongan tool call dari SSE OpenAI/Anthropic.
///
/// Err kalau indeks OpenAI yang dikontrol provider melewati batas
/// [`tool_call_index_too_large`] — pemanggil stream mengubahnya menjadi
/// error stream, bukan menumbuhkan Vec mengikuti indeks itu.
fn collect_tool_calls(
    calls: &mut Vec<ToolCall>,
    anthropic: bool,
    json: &Value,
) -> Result<(), String> {
    if anthropic {
        match json.get("type").and_then(|v| v.as_str()).unwrap_or("") {
            "content_block_start" => {
                let Some(cb) = json.get("content_block") else {
                    return Ok(());
                };
                if cb.get("type").and_then(|v| v.as_str()) != Some("tool_use") {
                    return Ok(());
                }
                let id = cb
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = cb
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                // Anthropic mengirim `input: {}` di start lalu partial_json
                // di delta. Jangan simpan `{}` itu atau argumennya rusak.
                let input = cb
                    .get("input")
                    .filter(|v| *v != &json!({}))
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                calls.push(ToolCall {
                    id,
                    name,
                    arguments: input,
                });
            }
            "content_block_delta" => {
                if json.pointer("/delta/type").and_then(|v| v.as_str()) != Some("input_json_delta")
                {
                    return Ok(());
                }
                if let (Some(part), Some(last)) = (
                    json.pointer("/delta/partial_json").and_then(|v| v.as_str()),
                    calls.last_mut(),
                ) {
                    last.arguments.push_str(part);
                }
            }
            _ => {}
        }
        return Ok(());
    }

    let Some(list) = json
        .pointer("/choices/0/delta/tool_calls")
        .and_then(|v| v.as_array())
    else {
        return Ok(());
    };
    for c in list {
        let raw_index = c.get("index").and_then(|v| v.as_u64()).unwrap_or(0);
        let index = usize::try_from(raw_index)
            .map_err(|_| format!("Indeks tool call provider tidak masuk akal: {raw_index}"))?;
        if tool_call_index_too_large(index, calls.len()) {
            return Err(format!(
                "Indeks tool call provider tidak masuk akal: {raw_index}"
            ));
        }
        while calls.len() <= index {
            calls.push(ToolCall {
                id: String::new(),
                name: String::new(),
                arguments: String::new(),
            });
        }
        if let Some(id) = c.get("id").and_then(|v| v.as_str()) {
            if !id.is_empty() {
                calls[index].id = id.to_string();
            }
        }
        if let Some(func) = c.get("function") {
            if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                if !name.is_empty() {
                    calls[index].name = name.to_string();
                }
            }
            if let Some(args) = func.get("arguments").and_then(|v| v.as_str()) {
                calls[index].arguments.push_str(args);
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct ModelsResp {
    #[serde(default)]
    data: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    #[serde(default)]
    id: String,
}

/// Ambil daftar model dari endpoint `/models` provider. Gagal kalau endpoint
/// tidak ada atau API key ditolak (dipakai tombol "Tes koneksi").
fn fetch_models(p: &Provider) -> Result<Vec<String>, String> {
    if p.api_key.trim().is_empty() {
        return Err("API key belum diisi.".into());
    }
    let url = endpoint(p, "models");
    let rb = auth_headers(client()?.get(&url), p);
    let resp = rb
        .send()
        .map_err(|e| format!("Gagal menghubungi provider: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "Endpoint model mengembalikan HTTP {}",
            resp.status().as_u16()
        ));
    }
    let parsed: ModelsResp = resp
        .json()
        .map_err(|e| format!("Balasan model tidak dikenali: {e}"))?;
    Ok(parsed
        .data
        .into_iter()
        .map(|m| m.id)
        .filter(|s| !s.is_empty())
        .collect())
}

// ---------------------------------------------------------------------------
// Perkiraan jendela konteks model
// ---------------------------------------------------------------------------
//
// Anggaran konteks dulu selalu 24.000 token berapa pun modelnya: model 8k
// kena error konteks, model 128k dipaksa meringkas riwayat padahal ruangnya
// masih lega. Dengan deteksi ini anggaran ikut kapasitas model sebenarnya.

/// Slot hasil deteksi per `base_url|model`.
///
/// `Pending` mencegah beberapa chat yang berjalan bersamaan mengulang fetch
/// ke `/models` pada waktu yang sama.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CtxSlot {
    Pending,
    Done(Option<usize>),
}

static CTX_CACHE: OnceLock<Mutex<HashMap<String, CtxSlot>>> = OnceLock::new();

fn ctx_cache() -> &'static Mutex<HashMap<String, CtxSlot>> {
    CTX_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Jendela konteks (dalam token) untuk `model` pada provider `p`.
///
/// Urutan sumber, dari yang paling bisa dipercaya:
/// 1. Endpoint `/models` — banyak gateway (OpenRouter, vLLM, LiteLLM, OmniRoute)
///    menyertakan `context_length` / `context_window` / `max_model_len`.
/// 2. Angka pada nama model (`qwen2.5-32k`, `llama-3.1-128k`).
/// 3. Tabel keluarga model yang umum (claude, gpt-4o, dll).
///
/// Hasil di-cache per proses. Kalau tidak ada perkiraan lokal sama sekali,
/// menunggu fetch paling lama 6 detik sebelum jatuh ke anggaran default.
pub fn context_window(p: &Provider, model: &str) -> Option<usize> {
    let model = model.trim();
    if model.is_empty() {
        return None;
    }
    let key = format!("{}|{model}", p.base_url.trim());

    if let Some(slot) = ctx_cache().lock().ok().and_then(|c| c.get(&key).copied()) {
        return match slot {
            CtxSlot::Done(v) => v,
            // Fetch sedang berjalan di thread lain: jangan dobel, pakai
            // perkiraan lokal saja.
            CtxSlot::Pending => local_window(model),
        };
    }

    let local = local_window(model);
    if p.api_key.trim().is_empty() {
        return local;
    }
    if let Ok(mut c) = ctx_cache().lock() {
        c.insert(key.clone(), CtxSlot::Pending);
    }
    let (tx, rx) = std::sync::mpsc::channel();
    {
        let p = p.clone();
        let model = model.to_string();
        let key = key.clone();
        std::thread::spawn(move || {
            let found = fetch_context_window(&p, &model);
            if let Ok(mut c) = ctx_cache().lock() {
                c.insert(key, CtxSlot::Done(found));
            }
            let _ = tx.send(found);
        });
    }
    if local.is_some() {
        // Sudah ada perkiraan yang layak dipakai: jangan menahan chat
        // menunggu jaringan.
        return local;
    }
    rx.recv_timeout(Duration::from_secs(6)).unwrap_or(None)
}

/// Perkiraan tanpa jaringan: dari nama model, lalu tabel keluarga.
fn local_window(model: &str) -> Option<usize> {
    window_from_name(model).or_else(|| window_from_family(model))
}

/// Ambil angka jendela konteks dari payload `GET /models`.
fn fetch_context_window(p: &Provider, model: &str) -> Option<usize> {
    let url = endpoint(p, "models");
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(8))
        .build()
        .ok()?;
    let resp = auth_headers(client.get(&url), p).send().ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let v: Value = resp.json().ok()?;
    let items = v
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| v.get("models").and_then(Value::as_array))?;
    for it in items {
        let id = it
            .get("id")
            .or_else(|| it.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if id.eq_ignore_ascii_case(model) || model.ends_with(id) || id.ends_with(model) {
            if let Some(n) = window_in_value(it) {
                return Some(n);
            }
        }
    }
    // Id bisa berbeda penamaan (prefix vendor). Hanya pakai baris pertama
    // kalau dafturnya memang berisi satu model — jangan mengambil angka milik
    // model lain.
    if items.len() == 1 {
        return window_in_value(&items[0]);
    }
    None
}

/// Kunci yang umum dipakai untuk menyimpan kapasitas konteks.
const WINDOW_KEYS: [&str; 5] = [
    "context_length",
    "context_window",
    "max_context_tokens",
    "max_model_len",
    "ctx_len",
];

fn window_in_value(v: &Value) -> Option<usize> {
    for k in WINDOW_KEYS {
        if let Some(n) = v.get(k).and_then(value_to_window) {
            return Some(n);
        }
    }
    v.get("details")
        .and_then(|d| d.get("context_length"))
        .and_then(value_to_window)
}

/// Angka yang masuk akal sebagai jendela konteks (>= 1000 token).
/// `max_tokens` sengaja tidak dipakai: di sebagian besar API itu artinya
/// batas output, bukan kapasitas konteks.
fn value_to_window(v: &Value) -> Option<usize> {
    let n = match v {
        Value::Number(n) => n.as_u64()?,
        Value::String(s) => s.trim().trim_end_matches(" tokens").trim().parse().ok()?,
        _ => return None,
    };
    let n = n as usize;
    (n >= 1_000 && n <= 10_000_000).then_some(n)
}

/// Baca angka + satuan `k` / `m` dari nama model, mis. `qwen2.5-32k` → 32.000.
///
/// Sengaja tidak mengangkat `8b`/`70b`: itu jumlah parameter, bukan konteks.
fn window_from_name(model: &str) -> Option<usize> {
    let m = model.rsplit('/').next().unwrap_or(model).to_lowercase();
    let b = m.as_bytes();
    let mut i = 0;
    let mut best: Option<usize> = None;
    while i < b.len() {
        if !b[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
            i += 1;
        }
        let Ok(num) = m[start..i].trim_end_matches('.').parse::<f64>() else {
            continue;
        };
        let unit = b.get(i).map(|c| (*c as char).to_ascii_lowercase());
        // Batas kata: `32k-instruct`, `32k`, `2m.04` — bukan `32kllm` acak.
        let after = b.get(i + 1).map(u8::is_ascii_alphanumeric).unwrap_or(false);
        let n = match unit {
            Some('k') if !after => (num * 1_000.0) as usize,
            Some('m') if !after => (num * 1_000_000.0) as usize,
            _ => continue,
        };
        if (1_000..=10_000_000).contains(&n) {
            best = Some(best.map_or(n, |b: usize| b.max(n)));
        }
    }
    best
}

/// Tabel keluarga model yang beredar umum di gateway.
///
/// Ini tebakan terakhir, jadi nilainya dibatasi anggaran aman oleh pemanggil
/// (≈60% dari sini, maksimum 128k). Kalau meleset, mekanisme retry konteks
/// yang sudah ada akan memangkas anggaran sendiri.
fn window_from_family(model: &str) -> Option<usize> {
    // Nama gateway sering berupa `vendor/model`.
    let m = model.rsplit('/').next().unwrap_or(model).to_lowercase();
    let has = |s: &str| m.contains(s);
    if has("haiku") || has("sonnet") || has("opus") || has("claude") {
        return Some(200_000);
    }
    if has("gpt-4o") || has("gpt-4.1") || has("gpt-4-turbo") || has("gpt-4.5") {
        return Some(128_000);
    }
    if m.starts_with("o1") || m.starts_with("o3") || m.starts_with("o4") {
        return Some(200_000);
    }
    if has("gemini-1.5-pro") || has("gemini-2") || has("gemini-3") {
        return Some(1_000_000);
    }
    if has("gpt-3.5") {
        return Some(16_385);
    }
    if m.starts_with("gpt-4") {
        return Some(8_192);
    }
    if has("deepseek") {
        return Some(64_000);
    }
    if has("qwen") || has("glm") {
        return Some(32_768);
    }
    if has("llama-3.1") || has("llama-3.3") || has("llama3.1") || has("llama3.3") {
        return Some(128_000);
    }
    if has("mistral") || has("mixtral") {
        return Some(32_000);
    }
    if has("gemma") || has("phi") {
        return Some(8_192);
    }
    None
}

/// Daftar model untuk dropdown chat/provider — **tanpa network**.
///
/// Pemanggilan lama selalu `GET /models` tiap kali dropdown dibuka sehingga
/// UI ngelag. Sekarang yang dipakai adalah daftar yang sudah tersimpan di DB
/// (diisi sekali lewat `refresh_models` / tombol manual).
pub fn list_models(p: &Provider) -> Result<Vec<String>, String> {
    // Trim SEBELUM dedup: entri tersimpan " a" dan "a" adalah model yang sama
    // dan tidak boleh bertahan sebagai dua baris dropdown setelah digabung
    // dengan model utama (yang memang di-trim di bawah).
    let mut ids: Vec<String> = p
        .models
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if !p.model.trim().is_empty() {
        ids.push(p.model.trim().to_string());
    }
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// Cek daftar model dari server (manual, lewat tombol refresh di UI).
/// Hasilnya digabung dengan model yang sudah dipilih pengguna.
pub fn refresh_models(p: &Provider) -> Result<Vec<String>, String> {
    let mut ids = list_models(p)?;
    ids.extend(fetch_models(p)?);
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// Tes koneksi: benar-benar memanggil API supaya hasilnya bukan sekadar
/// "URL valid". Memakai `GET /models` karena murah dan tidak membuat pesan.
pub fn test_connection(p: &Provider) -> Result<String, String> {
    if p.api_key.trim().is_empty() {
        return Err("API key belum diisi.".into());
    }
    let models = fetch_models(p)?;
    if models.is_empty() {
        return Ok("Terhubung, tetapi provider tidak mengirim daftar model.".into());
    }
    Ok(format!("Terhubung. {} model tersedia.", models.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_from_name_reads_k_and_m_suffixes() {
        assert_eq!(window_from_name("qwen2.5-32k-instruct"), Some(32_000));
        assert_eq!(
            window_from_name("llama-3.1-8b-instruct-128k"),
            Some(128_000)
        );
        assert_eq!(window_from_name("my-model-2m"), Some(2_000_000));
        assert_eq!(window_from_name("provider/llama-3.3-70b-8k"), Some(8_000));
    }

    #[test]
    fn window_from_name_ignores_parameter_counts() {
        // `8b`/`14b` jumlah parameter, bukan jendela konteks.
        assert_eq!(window_from_name("llama-3.1-8b"), None);
        assert_eq!(window_from_name("deepseek-r1-distill-qwen-14b"), None);
        // Tanggal rilis sering berupa angka: jangan tertukar.
        assert_eq!(window_from_name("gpt-4o-2024-05-13"), None);
        assert_eq!(window_from_name("claude-3-5-sonnet-20241022"), None);
    }

    #[test]
    fn window_from_family_covers_common_models() {
        assert_eq!(
            window_from_family("anthropic/claude-3-5-sonnet-20241022"),
            Some(200_000)
        );
        assert_eq!(window_from_family("gpt-4o-mini"), Some(128_000));
        assert_eq!(window_from_family("gpt-3.5-turbo"), Some(16_385));
        assert_eq!(window_from_family("openai/o1-preview"), Some(200_000));
        assert_eq!(window_from_family("model-asing-tanpa-ket-riwayat"), None);
    }

    #[test]
    fn window_value_rejects_tiny_and_output_only_numbers() {
        // Angka terlalu kecil tidak mungkin jendela konteks.
        assert_eq!(value_to_window(&json!(500)), None);
        assert_eq!(value_to_window(&json!(4096)), Some(4_096));
        assert_eq!(value_to_window(&json!(32768)), Some(32_768));
        assert_eq!(value_to_window(&json!("131072")), Some(131_072));
        assert_eq!(value_to_window(&json!(true)), None);
        // `max_tokens` sengaja bukan kunci yang dibaca: artinya output.
        assert_eq!(window_in_value(&json!({"max_tokens": 4096})), None);
        assert_eq!(
            window_in_value(&json!({"context_length": 32768})),
            Some(32_768)
        );
    }

    #[test]
    fn openai_body_keeps_system_prompt() {
        let msgs = vec![
            ChatMsg::plain("system", "aturan penting"),
            ChatMsg::plain("user", "halo"),
        ];
        let body = request_body(false, "m", &msgs, false, false, Platform::Android, &[]);
        let arr = body["messages"].as_array().unwrap();
        assert_eq!(arr[0]["role"], "system");
        assert_eq!(arr[0]["content"], "aturan penting");
        assert_eq!(arr[1]["role"], "user");
    }

    #[test]
    fn body_menambahkan_tool_luar() {
        let msgs = vec![ChatMsg::plain("user", "halo")];
        let extra = vec![json!({
            "type": "function",
            "function": {"name": "mcp__x__y", "parameters": {"type": "object"}}
        })];
        let body = request_body(false, "m", &msgs, true, false, Platform::Android, &extra);
        assert!(body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == "mcp__x__y"));

        let extra = vec![json!({"name": "mcp__x__y", "input_schema": {"type": "object"}})];
        let body = request_body(true, "m", &msgs, true, false, Platform::Android, &extra);
        assert!(body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "mcp__x__y"));
    }

    #[test]
    fn all_system_messages_are_sent() {
        let msgs = vec![
            ChatMsg::plain("system", "aturan dasar"),
            ChatMsg::plain("user", "halo"),
            ChatMsg::plain("system", "kartu memori: workspace /data/arka"),
        ];
        let body = request_body(false, "m", &msgs, false, false, Platform::Android, &[]);
        let sys = body["messages"][0]["content"].as_str().unwrap();
        assert!(sys.contains("aturan dasar"));
        assert!(sys.contains("kartu memori: workspace /data/arka"));
        assert_eq!(body["messages"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn anthropic_body_uses_system_field() {
        let msgs = vec![
            ChatMsg::plain("system", "aturan"),
            ChatMsg::plain("user", "halo"),
        ];
        let body = request_body(true, "m", &msgs, false, false, Platform::Android, &[]);
        assert_eq!(body["system"], "aturan");
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn pesan_429_opencode_free_menjelaskan_batasannya() {
        let p = Provider {
            id: "o".into(),
            name: "OpenCode".into(),
            kind: "openai".into(),
            base_url: "https://opencode.ai/inference/openai/v1".into(),
            api_key: "k".into(),
            model: "subq-savant-1.4-free".into(),
            models: Vec::new(),
            is_default: false,
            created_at: 0,
            key_unreadable: false,
        };
        assert!(is_opencode_free_model(&p, "subq-savant-1.4-free"));
        assert!(is_opencode_free_model(&p, "big-pickle"));
        assert!(!is_opencode_free_model(&p, "deepseek-v4.1-flash"));

        let msg = describe_http_error(429, "rate limited", &p, "subq-savant-1.4-free");
        assert!(msg.contains("HTTP 429"), "{msg}");
        assert!(
            msg.contains("hanya bisa dipakai dari aplikasi OpenCode"),
            "{msg}"
        );

        // Provider lain dengan model "free" tidak boleh kena hint ini.
        let mut lain = p.clone();
        lain.base_url = "https://api.example.com/v1".into();
        assert!(!is_opencode_free_model(&lain, "subq-savant-1.4-free"));
    }

    #[test]
    fn context_errors_are_detected() {
        assert!(is_context_error(
            "Provider mengembalikan HTTP 400. {\"error\":\"context_length_exceeded\"}"
        ));
        assert!(is_context_error(
            "This model's maximum context length is 8192 tokens"
        ));
        assert!(!is_context_error("API key ditolak provider (HTTP 401)"));
    }

    #[test]
    fn openai_tool_call_fragments_are_merged() {
        let mut calls = Vec::new();
        collect_tool_calls(
            &mut calls,
            false,
            &json!({
                "choices": [{"delta": {"tool_calls": [{
                    "index": 0, "id": "call_1", "type": "function",
                    "function": {"name": "run_command", "arguments": "{\"comm"}
                }]}}]
            }),
        )
        .unwrap();
        collect_tool_calls(
            &mut calls,
            false,
            &json!({
                "choices": [{"delta": {"tool_calls": [{
                    "index": 0, "function": {"arguments": "and\":\"uname -a\"}"}
                }]}}]
            }),
        )
        .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_1");
        assert_eq!(calls[0].name, "run_command");
        assert_eq!(calls[0].arguments, r#"{"command":"uname -a"}"#);
    }

    #[test]
    fn anthropic_tool_call_fragments_are_merged() {
        let mut calls = Vec::new();
        collect_tool_calls(
            &mut calls,
            true,
            &json!({
                "type": "content_block_start",
                "content_block": {"type": "tool_use", "id": "toolu_1",
                                  "name": "run_command", "input": {}}
            }),
        )
        .unwrap();
        collect_tool_calls(
            &mut calls,
            true,
            &json!({
                "type": "content_block_delta",
                "delta": {"type": "input_json_delta",
                          "partial_json": "{\"command\":\"cat /etc/os-release\"}"}
            }),
        )
        .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "toolu_1");
        assert_eq!(calls[0].arguments, r#"{"command":"cat /etc/os-release"}"#);
    }

    #[test]
    fn tool_call_index_cap_boundaries() {
        // Di batas absolut 1024 dengan panjang cukup (960 + slack 64 = 1024): ok.
        assert!(!tool_call_index_too_large(1024, 960));
        // Satu di atas batas absolut: err walau panjang sudah besar.
        assert!(tool_call_index_too_large(1025, 2000));
        // Celah dalam slack: ok.
        assert!(!tool_call_index_too_large(50, 2));
        assert!(!tool_call_index_too_large(66, 2));
        // Tepat di luar slack: err.
        assert!(tool_call_index_too_large(67, 2));
        assert!(!tool_call_index_too_large(0, 0));
    }

    #[test]
    fn tool_call_index_over_cap_is_stream_error_without_growth() {
        let mut calls: Vec<ToolCall> = Vec::new();
        let err = collect_tool_calls(
            &mut calls,
            false,
            &json!({
                "choices": [{"delta": {"tool_calls": [{
                    "index": 10_000_000, "id": "call_jahat", "type": "function",
                    "function": {"name": "run_command", "arguments": "{}"}
                }]}}]
            }),
        )
        .expect_err("indeks raksasa harus Err");
        assert!(err.contains("10000000"), "{err}");
        assert!(
            calls.is_empty(),
            "Vec tidak boleh tumbuh mengikuti indeks provider"
        );

        // Celah kecil dalam slack tetap diterima dan mengisi slot antara.
        let mut calls: Vec<ToolCall> = Vec::new();
        collect_tool_calls(
            &mut calls,
            false,
            &json!({
                "choices": [{"delta": {"tool_calls": [{
                    "index": 5, "id": "call_lompat", "type": "function",
                    "function": {"name": "read_file", "arguments": "{}"}
                }]}}]
            }),
        )
        .unwrap();
        assert_eq!(calls.len(), 6);
        assert_eq!(calls[5].id, "call_lompat");
    }

    #[test]
    fn list_models_trims_before_dedup() {
        let p = Provider {
            id: "lm-uji".into(),
            name: "Uji".into(),
            kind: "openai".into(),
            base_url: "https://contoh/v1".into(),
            api_key: "k".into(),
            model: " b ".into(),
            models: vec![" a ".into(), "a".into(), "".into(), "b".into()],
            is_default: false,
            created_at: 0,
            key_unreadable: false,
        };
        assert_eq!(
            list_models(&p).unwrap(),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn read_outcome_cancel_wins_as_eof() {
        use std::io::ErrorKind;
        assert_eq!(
            decide_read_outcome(true, ErrorKind::TimedOut, Duration::from_secs(0)),
            ReadOutcome::Eof
        );
        assert_eq!(
            decide_read_outcome(true, ErrorKind::ConnectionReset, Duration::from_secs(999)),
            ReadOutcome::Eof
        );
    }

    #[test]
    fn read_outcome_timeout_retries_until_idle_bound() {
        use std::io::ErrorKind;
        let bound = STREAM_IDLE_TIMEOUT;
        for kind in [ErrorKind::TimedOut, ErrorKind::WouldBlock] {
            assert_eq!(
                decide_read_outcome(false, kind, Duration::from_secs(5)),
                ReadOutcome::Retry,
                "{kind:?} sesaat harus retry"
            );
            assert_eq!(
                decide_read_outcome(false, kind, bound - Duration::from_secs(1)),
                ReadOutcome::Retry,
                "{kind:?} tepat di bawah batas harus retry"
            );
            assert_eq!(
                decide_read_outcome(false, kind, bound),
                ReadOutcome::Error,
                "{kind:?} di batas harus Error"
            );
            assert_eq!(
                decide_read_outcome(false, kind, bound + Duration::from_secs(60)),
                ReadOutcome::Error
            );
        }
    }

    #[test]
    fn read_outcome_non_timeout_errors_fail_immediately() {
        use std::io::ErrorKind;
        for kind in [
            ErrorKind::ConnectionReset,
            ErrorKind::BrokenPipe,
            ErrorKind::InvalidData,
        ] {
            assert_eq!(
                decide_read_outcome(false, kind, Duration::from_secs(1)),
                ReadOutcome::Error,
                "{kind:?} bukan timeout read: langsung Error"
            );
        }
    }
}

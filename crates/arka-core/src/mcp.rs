//! Klien MCP (Model Context Protocol) lewat stdio.
//!
//! Server MCP adalah proses terpisah yang berbicara JSON-RPC 2.0 per baris di
//! stdin/stdout (mis. `rustudio mcp`, `npx @modelcontextprotocol/server-filesystem`).
//! Di sini hanya sisi **klien**: mulai server, `initialize`, ambil daftar tool,
//! lalu teruskan panggilan tool dari model.
//!
//! Kenapa di `arka-core`: tool MCP harus terlihat oleh agent loop yang sama di
//! kedua platform. Konfigurasi disimpan di tabel `settings` supaya ikut format
//! JSON yang sama dengan Android.

use crate::settings;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Kunci tabel `settings` berisi JSON array [`ServerConfig`].
pub const SETTINGS_KEY: &str = "mcp_servers";

/// Batas menunggu jawaban satu permintaan JSON-RPC.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Batas tool dari semua server, supaya schema tidak membengkak.
const MAX_TOOLS: usize = 200;

fn enabled_default() -> bool {
    true
}

/// Satu server MCP yang dikonfigurasi pengguna.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// Program yang dijalankan (mis. `rustudio`, `npx`, `uvx`).
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Variabel lingkungan, format `KEY=VALUE`.
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default = "enabled_default")]
    pub enabled: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            enabled: true,
        }
    }
}

impl ServerConfig {
    /// Nama yang aman dipakai sebagai bagian nama tool.
    pub fn label(&self) -> String {
        if self.name.trim().is_empty() {
            self.command.clone()
        } else {
            self.name.clone()
        }
    }
}

/// Semua server yang tersimpan (urutan dipertahankan).
pub fn servers() -> Vec<ServerConfig> {
    settings::get(SETTINGS_KEY)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Konfigurasi tersimpan sebagai JSON rapi (untuk kotak editor di UI).
pub fn servers_json_pretty() -> String {
    serde_json::to_string_pretty(&servers()).unwrap_or_else(|_| "[]".to_string())
}

/// Simpan daftar server. Id kosong diisi otomatis supaya tiap baris unik.
pub fn save_servers(list: &[ServerConfig]) -> Result<(), String> {
    let mut clean: Vec<ServerConfig> = Vec::new();
    for (i, s) in list.iter().enumerate() {
        if s.command.trim().is_empty() {
            return Err(format!("Server #{} belum punya command", i + 1));
        }
        let mut s = s.clone();
        if s.id.trim().is_empty() {
            s.id = uuid::Uuid::new_v4().to_string();
        }
        if s.name.trim().is_empty() {
            s.name = s.command.clone();
        }
        clean.push(s);
    }
    let raw = serde_json::to_string(&clean).map_err(|e| e.to_string())?;
    settings::set(SETTINGS_KEY, &raw)
}

/// Satu tool yang ditawarkan server MCP.
#[derive(Clone, Debug, PartialEq)]
pub struct McpTool {
    pub server_id: String,
    pub server_name: String,
    /// Nama asli dari server (tanpa prefix).
    pub name: String,
    pub description: String,
    /// JSON Schema parameter (`inputSchema`).
    pub schema: Value,
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

impl McpTool {
    /// Nama unik yang dikirim ke model: `mcp__<server>__<tool>`.
    pub fn tool_name(&self) -> String {
        format!(
            "mcp__{}__{}",
            sanitize(&self.server_name),
            sanitize(&self.name)
        )
    }

    fn schema_object(&self) -> Value {
        if self.schema.is_object() {
            self.schema.clone()
        } else {
            json!({"type": "object", "properties": {}})
        }
    }

    /// Bentuk tool untuk protokol OpenAI.
    pub fn openai(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": self.tool_name(),
                "description": format!("[MCP {}] {}", self.server_name, self.description),
                "parameters": self.schema_object(),
            }
        })
    }

    /// Bentuk tool untuk protokol Anthropic.
    pub fn anthropic(&self) -> Value {
        json!({
            "name": self.tool_name(),
            "description": format!("[MCP {}] {}", self.server_name, self.description),
            "input_schema": self.schema_object(),
        })
    }
}

/// Satu proses server MCP yang hidup.
pub struct Client {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
    next_id: u64,
    server_id: String,
    server_name: String,
}

impl Client {
    /// Jalankan server lalu lakukan handshake MCP.
    pub fn start(cfg: &ServerConfig) -> Result<Self, String> {
        let mut cmd = Command::new(cfg.command.trim());
        cmd.args(&cfg.args);
        for kv in &cfg.env {
            if let Some((k, v)) = kv.split_once('=') {
                if !k.trim().is_empty() {
                    cmd.env(k.trim(), v);
                }
            }
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // stderr dibuang: server yang banyak bicara tidak boleh memblokir
            // pipe, dan aplikasi GUI tidak punya konsol untuk menampilkannya.
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Gagal menjalankan MCP {}: {e}", cfg.label()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "MCP: stdin tidak tersedia".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "MCP: stdout tidak tersedia".to_string())?;

        // Pembacaan stdout di thread sendiri supaya permintaan bisa timeout
        // (server yang hang tidak boleh membekukan seluruh chat).
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(l) => {
                        if tx.send(l).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        let mut client = Self {
            child,
            stdin,
            lines: rx,
            next_id: 1,
            server_id: cfg.id.clone(),
            server_name: cfg.label(),
        };
        client.initialize()?;
        Ok(client)
    }

    fn send(&mut self, msg: &Value) -> Result<(), String> {
        let line = serde_json::to_string(msg).map_err(|e| e.to_string())?;
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.write_all(b"\n"))
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("MCP {}: gagal menulis: {e}", self.server_name))
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;

        let deadline = Instant::now() + REQUEST_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("MCP {}: timeout menunggu {method}", self.server_name));
            }
            let line = self.lines.recv_timeout(left).map_err(|_| {
                format!("MCP {}: timeout menunggu {method}", self.server_name)
            })?;
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            // Abaikan notifikasi dan jawaban untuk id lain.
            if v.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(err) = v.get("error") {
                let msg = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("error tanpa pesan");
                return Err(format!("MCP {}: {msg}", self.server_name));
            }
            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn initialize(&mut self) -> Result<(), String> {
        self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {
                    "name": "Arka Agent",
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }),
        )?;
        self.send(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        }))
    }

    /// Daftar tool dari server ini.
    pub fn tools(&mut self) -> Result<Vec<McpTool>, String> {
        let res = self.request("tools/list", json!({}))?;
        let arr = res
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(arr
            .into_iter()
            .filter_map(|t| {
                let name = t.get("name").and_then(Value::as_str)?.to_string();
                Some(McpTool {
                    server_id: self.server_id.clone(),
                    server_name: self.server_name.clone(),
                    name,
                    description: t
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    schema: t
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                })
            })
            .collect())
    }

    /// Panggil satu tool dan gabungkan isi jawabannya menjadi teks.
    pub fn call(&mut self, tool: &str, args: &Value) -> Result<String, String> {
        let res = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": args }),
        )?;
        let is_error = res.get("isError").and_then(Value::as_bool).unwrap_or(false);
        let mut out = String::new();
        if let Some(items) = res.get("content").and_then(Value::as_array) {
            for it in items {
                match it.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        out.push_str(it.get("text").and_then(Value::as_str).unwrap_or(""));
                        out.push('\n');
                    }
                    Some(other) => out.push_str(&format!("[{other} content]\n")),
                    None => {}
                }
            }
        }
        if out.trim().is_empty() {
            out = res.to_string();
        }
        if is_error {
            Ok(format!("MCP error: {out}"))
        } else {
            Ok(out)
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // Server adalah proses anak: tanpa kill, ia hidup terus setelah chat
        // selesai (dan `rustudio mcp` menahan koneksi ke aplikasi induk).
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Kumpulan server + tool MCP untuk satu sesi chat.
#[derive(Default)]
pub struct Hub {
    clients: Vec<Client>,
    pub tools: Vec<McpTool>,
    /// Server yang gagal dijalankan / handshake, untuk ditampilkan ke pengguna.
    pub errors: Vec<String>,
}

impl Hub {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Mulai semua server yang aktif di konfigurasi.
    pub fn start_enabled() -> Self {
        Self::start_with(&servers())
    }

    /// Inti [`Hub::start_enabled`] dengan konfigurasi eksplisit (untuk tes).
    pub fn start_with(configs: &[ServerConfig]) -> Self {
        let mut hub = Self::empty();
        for cfg in configs.iter().filter(|c| c.enabled) {
            if cfg.command.trim().is_empty() {
                continue;
            }
            match Client::start(cfg) {
                Ok(mut client) => match client.tools() {
                    Ok(tools) => {
                        hub.tools.extend(tools);
                        hub.clients.push(client);
                    }
                    Err(e) => hub.errors.push(e),
                },
                Err(e) => hub.errors.push(e),
            }
            if hub.tools.len() >= MAX_TOOLS {
                break;
            }
        }
        hub.tools.truncate(MAX_TOOLS);
        hub
    }

    /// Apakah nama tool ini milik MCP.
    pub fn is_tool(&self, name: &str) -> bool {
        self.tools.iter().any(|t| t.tool_name() == name)
    }

    /// Tool untuk protokol provider (`anthropic` = true).
    pub fn schemas_for(&self, anthropic: bool) -> Vec<Value> {
        self.tools
            .iter()
            .map(|t| if anthropic { t.anthropic() } else { t.openai() })
            .collect()
    }

    /// Teruskan panggilan model ke server pemilik tool.
    pub fn call(&mut self, tool_name: &str, args: &Value) -> Result<String, String> {
        let tool = self
            .tools
            .iter()
            .find(|t| t.tool_name() == tool_name)
            .cloned()
            .ok_or_else(|| format!("Tool MCP tidak dikenal: {tool_name}"))?;
        let client = self
            .clients
            .iter_mut()
            .find(|c| c.server_id == tool.server_id)
            .ok_or_else(|| format!("Server MCP {} tidak terhubung", tool.server_name))?;
        client.call(&tool.name, args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool() -> McpTool {
        McpTool {
            server_id: "s1".into(),
            server_name: "rustudio".into(),
            name: "get tree".into(),
            description: "Baca pohon".into(),
            schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        }
    }

    #[test]
    fn nama_tool_unik_dan_aman() {
        let t = tool();
        assert_eq!(t.tool_name(), "mcp__rustudio__get_tree");
        // Nama ber-spasi tidak boleh menghasilkan tool yang tidak valid.
        assert!(!t.tool_name().contains(' '));
    }

    #[test]
    fn schema_mengikuti_protokol_provider() {
        let t = tool();
        let o = t.openai();
        assert_eq!(o["type"], "function");
        assert_eq!(o["function"]["name"], "mcp__rustudio__get_tree");
        assert_eq!(o["function"]["parameters"]["properties"]["path"]["type"], "string");

        let a = t.anthropic();
        assert_eq!(a["name"], "mcp__rustudio__get_tree");
        assert_eq!(a["input_schema"]["type"], "object");
    }

    #[test]
    fn schema_bukan_objek_diganti_objek_kosong() {
        let mut t = tool();
        t.schema = json!("bukan object");
        assert_eq!(t.openai()["function"]["parameters"]["type"], "object");
    }

    #[test]
    fn konfigurasi_bolak_balik_json() {
        let cfg = ServerConfig {
            id: "a".into(),
            name: "rustudio".into(),
            command: "rustudio".into(),
            args: vec!["mcp".into()],
            env: vec!["RUST_LOG=warn".into()],
            enabled: true,
        };
        let raw = serde_json::to_string(&vec![cfg.clone()]).unwrap();
        let parsed: Vec<ServerConfig> = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed[0], cfg);
        // enabled tidak ada di JSON lama → default aktif.
        let lama: ServerConfig = serde_json::from_str(r#"{"command":"x"}"#).unwrap();
        assert!(lama.enabled);
    }

    /// Server MCP tiruan (shell) untuk membuktikan handshake + tools/list +
    /// tools/call tanpa aplikasi asli. Hanya dijalankan di Unix (CI Linux);
    /// build Windows tetap mengompilasi modulnya.
    #[cfg(unix)]
    #[test]
    fn round_trip_dengan_server_stdio() {
        use std::io::Write as _;
        let dir = std::env::temp_dir().join(format!("arka-mcp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("server.sh");
        let mut f = std::fs::File::create(&script).unwrap();
        write!(
            f,
            r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":"2025-03-26","capabilities":{{}},"serverInfo":{{"name":"fake","version":"0"}}}}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[{{"name":"echo","description":"Echo","inputSchema":{{"type":"object","properties":{{"text":{{"type":"string"}}}}}}}}]}}}}\n' "$id" ;;
    *'"tools/call"'*) printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"halo dari fake"}}]}}}}\n' "$id" ;;
  esac
done
"#
        )
        .unwrap();
        drop(f);
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = ServerConfig {
            id: "uji".into(),
            name: "fake".into(),
            command: "sh".into(),
            args: vec![script.to_string_lossy().to_string()],
            env: Vec::new(),
            enabled: true,
        };
        let mut hub = Hub::start_with(&[cfg]);
        assert!(hub.errors.is_empty(), "{:?}", hub.errors);
        assert_eq!(hub.tools.len(), 1);
        assert!(hub.is_tool("mcp__fake__echo"));
        let out = hub
            .call("mcp__fake__echo", &json!({"text": "hai"}))
            .unwrap();
        assert!(out.contains("halo dari fake"), "{out}");
        drop(hub);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

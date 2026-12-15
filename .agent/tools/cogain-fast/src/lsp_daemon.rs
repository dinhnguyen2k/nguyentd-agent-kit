use crate::common::{
    resolve_target_root, sha1_hex, sha256_hex, to_posix_rel, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK,
};
use crate::hook_runner;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DEFAULT_LSP_PORT: u16 = 48991;
const CSHARP_WARMUP_GRACE_SECS: u64 = 60;
const TS_WARMUP_GRACE_SECS: u64 = 25;
const CSHARP_WARMUP_PULL_TIMEOUT_SECS: u64 = 45;
const TS_WARMUP_PULL_TIMEOUT_SECS: u64 = 20;
const HOOK_WARMUP_WAIT_CSHARP_MS: u64 = 1500;
const HOOK_WARMUP_WAIT_TS_MS: u64 = 2500;
const PUSH_DIAG_TIMEOUT_MS: u64 = 6000;

fn lsp_port() -> u16 {
    std::env::var("COGAIN_LSP_PORT")
        .or_else(|_| std::env::var("AGY_LSP_PORT"))
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_LSP_PORT)
}

pub fn agy_lsp_home() -> PathBuf {
    if let Ok(v) = std::env::var("AGY_LSP_HOME") {
        if !v.trim().is_empty() {
            return PathBuf::from(v);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".local/share/agy-lsp")
}

fn path_to_uri(abs: &Path) -> String {
    let s = abs.to_string_lossy().replace('\\', "/");
    let mut encoded = String::with_capacity(s.len() + 16);
    encoded.push_str("file://");
    if !s.starts_with('/') {
        encoded.push('/');
    }
    for ch in s.chars() {
        match ch {
            ' ' => encoded.push_str("%20"),
            '#' => encoded.push_str("%23"),
            '?' => encoded.push_str("%3F"),
            '%' => encoded.push_str("%25"),
            c if (c as u32) < 0x20 => {
                encoded.push_str(&format!("%{:02X}", c as u8));
            }
            c => encoded.push(c),
        }
    }
    encoded
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn uri_to_path(uri: &str) -> PathBuf {
    let stripped = uri.strip_prefix("file://").unwrap_or(uri);
    let bytes = stripped.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    PathBuf::from(String::from_utf8_lossy(&out).into_owned())
}

fn canonicalize_lsp_uri(raw_uri: &str) -> String {
    path_to_uri(&uri_to_path(raw_uri))
}

fn file_mtime_and_len(path: &Path) -> Option<(u128, u64)> {
    let md = fs::metadata(path).ok()?;
    let mtime_ns = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((mtime_ns, md.len()))
}

fn detect_lang(file_path: &str) -> Option<&'static str> {
    let lower = file_path.to_ascii_lowercase();
    if lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".js")
        || lower.ends_with(".jsx")
        || lower.ends_with(".mts")
        || lower.ends_with(".cts")
    {
        Some("ts")
    } else if lower.ends_with(".cs") {
        Some("csharp")
    } else {
        None
    }
}

/// Mã chẩn đoán "khai báo không dùng" của TypeScript; tsgo trả ở mức cảnh báo (2) dù tsconfig bật noUnused*.
const TS_UNUSED_CODES: [u64; 7] = [6133, 6138, 6192, 6196, 6198, 6199, 6205];

fn is_ts_unused_diag(d: &Value) -> bool {
    let code = match d.get("code") {
        Some(Value::Number(n)) => n.as_u64(),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    };
    code.is_some_and(|c| TS_UNUSED_CODES.contains(&c))
}

/// Bỏ comment `//`, `/* ... */` và trailing comma trong JSONC (`tsconfig*.json`).
fn strip_jsonc_comments_and_trailing_commas(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut no_comments = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_str = false;
    let mut esc = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            no_comments.push(b as char);
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            no_comments.push('"');
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        no_comments.push(b as char);
        i += 1;
    }
    let nb = no_comments.as_bytes();
    let mut out = String::with_capacity(nb.len());
    let mut j = 0;
    in_str = false;
    esc = false;
    while j < nb.len() {
        let b = nb[j];
        if in_str {
            out.push(b as char);
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            j += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push('"');
            j += 1;
            continue;
        }
        if b == b',' {
            let mut k = j + 1;
            while k < nb.len() && nb[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < nb.len() && (nb[k] == b'}' || nb[k] == b']') {
                j += 1;
                continue;
            }
        }
        out.push(b as char);
        j += 1;
    }
    out
}

/// Phân tích `(noUnusedLocals, noUnusedParameters)` đệ quy dọc theo chuỗi `"extends"` tối đa 4 cấp,
/// tôn trọng override tường minh ở file con (ví dụ con đặt `false` thắng cha `true`).
fn resolve_tsconfig_unused_flags(cfg_path: &Path, depth: u8) -> (Option<bool>, Option<bool>, bool) {
    if depth > 4 {
        return (None, None, false);
    }
    let Ok(text) = fs::read_to_string(cfg_path) else {
        return (None, None, false);
    };
    let cleaned = strip_jsonc_comments_and_trailing_commas(&text);
    let Ok(val) = serde_json::from_str::<Value>(&cleaned) else {
        return (None, None, false);
    };
    let co = val.get("compilerOptions").and_then(|v| v.as_object());
    let has_co = co.is_some();
    let mut locals = co
        .and_then(|o| o.get("noUnusedLocals"))
        .and_then(|v| v.as_bool());
    let mut params = co
        .and_then(|o| o.get("noUnusedParameters"))
        .and_then(|v| v.as_bool());

    if locals.is_none() || params.is_none() {
        let mut bases: Vec<String> = Vec::new();
        if let Some(ext) = val.get("extends") {
            if let Some(s) = ext.as_str() {
                bases.push(s.to_string());
            } else if let Some(arr) = ext.as_array() {
                for item in arr.iter().rev() {
                    if let Some(s) = item.as_str() {
                        bases.push(s.to_string());
                    }
                }
            }
        }
        if let Some(parent_dir) = cfg_path.parent() {
            for ext in bases {
                let mut next_path = parent_dir.join(&ext);
                if !next_path.is_file() && !ext.ends_with(".json") {
                    let with_json = parent_dir.join(format!("{ext}.json"));
                    if with_json.is_file() {
                        next_path = with_json;
                    }
                }
                if next_path.is_file() {
                    let (p_locals, p_params, _) =
                        resolve_tsconfig_unused_flags(&next_path, depth + 1);
                    if locals.is_none() {
                        locals = p_locals;
                    }
                    if params.is_none() {
                        params = p_params;
                    }
                }
            }
        }
    }
    (locals, params, has_co)
}

fn tsconfig_unused_enforced_recursive(cfg_path: &Path, depth: u8) -> Option<bool> {
    let (locals, params, has_co) = resolve_tsconfig_unused_flags(cfg_path, depth);
    if locals == Some(true) || params == Some(true) {
        return Some(true);
    }
    if locals.is_some() || params.is_some() || has_co {
        return Some(false);
    }
    None
}

/// Tìm tsconfig sở hữu file (đi ngược lên tới root) và cho biết có bật noUnusedLocals/noUnusedParameters không.
fn ts_unused_enforced(root: &Path, abs: &Path) -> bool {
    let mut dir = abs.parent();
    while let Some(d) = dir {
        let in_src = abs.starts_with(d.join("src"));
        let primary = if in_src { "tsconfig.app.json" } else { "tsconfig.node.json" };
        for name in [primary, "tsconfig.json"] {
            let cfg_path = d.join(name);
            if cfg_path.is_file() {
                if let Some(enforced) = tsconfig_unused_enforced_recursive(&cfg_path, 0) {
                    return enforced;
                }
            }
        }
        if d == root {
            break;
        }
        dir = d.parent();
    }
    false
}

struct LspServerState {
    child: Mutex<Child>,
    stdin: Mutex<ChildStdin>,
    next_id: AtomicU64,
    waiters: Mutex<HashSet<u64>>,
    pending: Mutex<HashMap<u64, Value>>,
    cvar: Condvar,
    diagnostics: Mutex<HashMap<String, Vec<Value>>>,
    diag_uri_gen: Mutex<HashMap<String, u64>>,
    diag_uri_ver: Mutex<HashMap<String, u64>>,
    diag_cvar: Condvar,
    open_docs: Mutex<HashMap<String, (u64, u128, u64, String)>>, // uri -> (version, mtime_ns, len, sha1)
    supports_pull_diag: AtomicBool,
    initialized: AtomicBool,
    ready: AtomicBool,
    alive: AtomicBool,
    lang: String,
    root: PathBuf,
}

impl Drop for LspServerState {
    fn drop(&mut self) {
        if let Ok(mut child) = self.child.lock() {
            match child.try_wait() {
                Ok(Some(_)) => {}
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
    }
}

impl LspServerState {
    fn write_msg(&self, msg: &Value) -> Result<(), String> {
        let body = serde_json::to_string(msg).map_err(|e| e.to_string())?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        let mut stdin = self.stdin.lock().map_err(|e| e.to_string())?;
        stdin
            .write_all(header.as_bytes())
            .map_err(|e| e.to_string())?;
        stdin.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
        stdin.flush().map_err(|e| e.to_string())
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.write_msg(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        }))
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err("LSP server exited".to_string());
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut w) = self.waiters.lock() {
            w.insert(id);
        }
        struct WaiterCleanup<'a> {
            st: &'a LspServerState,
            id: u64,
        }
        impl<'a> Drop for WaiterCleanup<'a> {
            fn drop(&mut self) {
                if let Ok(mut w) = self.st.waiters.lock() {
                    w.remove(&self.id);
                }
                if let Ok(mut p) = self.st.pending.lock() {
                    p.remove(&self.id);
                }
            }
        }
        let _cleanup = WaiterCleanup { st: self, id };

        self.write_msg(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))?;
        let deadline = Instant::now() + timeout;
        let mut guard = self.pending.lock().map_err(|e| e.to_string())?;
        loop {
            if let Some(resp) = guard.remove(&id) {
                if let Some(err) = resp.get("error") {
                    return Err(err
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("LSP error")
                        .to_string());
                }
                return Ok(resp.get("result").cloned().unwrap_or(Value::Null));
            }
            if !self.alive.load(Ordering::SeqCst) {
                return Err("LSP server exited while waiting".to_string());
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(format!("LSP timeout ({method})"));
            }
            let (ng, _) = self.cvar.wait_timeout(guard, rem).map_err(|e| e.to_string())?;
            guard = ng;
        }
    }

    fn sync_file(&self, abs_path: &Path) -> Result<(String, bool), String> {
        let uri = path_to_uri(abs_path);
        let (mtime_ns, file_len) = file_mtime_and_len(abs_path).unwrap_or((0, 0));
        let bytes = fs::read(abs_path).map_err(|e| e.to_string())?;
        let hash = sha1_hex(&bytes);
        let text = String::from_utf8_lossy(&bytes).to_string();
        let lang_id = if self.lang == "csharp" {
            "csharp"
        } else if uri.ends_with(".tsx") {
            "typescriptreact"
        } else if uri.ends_with(".jsx") {
            "javascriptreact"
        } else if uri.ends_with(".js") {
            "javascript"
        } else {
            "typescript"
        };

        let existing = {
            let docs = self.open_docs.lock().map_err(|e| e.to_string())?;
            docs.get(&uri).cloned()
        };
        if let Some((ver, _, _, prev_hash)) = existing {
            if prev_hash == hash {
                return Ok((uri, false));
            }
            let next_ver = ver + 1;
            self.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": uri, "version": next_ver },
                    "contentChanges": [{ "text": text }]
                }),
            )?;
            let _ = self.notify(
                "textDocument/didSave",
                json!({
                    "textDocument": { "uri": uri },
                    "text": text
                }),
            );
            if let Ok(mut docs) = self.open_docs.lock() {
                docs.insert(uri.clone(), (next_ver, mtime_ns, file_len, hash));
            }
            Ok((uri, true))
        } else {
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": lang_id,
                        "version": 1,
                        "text": text
                    }
                }),
            )?;
            let _ = self.notify(
                "textDocument/didSave",
                json!({
                    "textDocument": { "uri": uri },
                    "text": text
                }),
            );
            if let Ok(mut docs) = self.open_docs.lock() {
                docs.insert(uri.clone(), (1, mtime_ns, file_len, hash));
            }
            Ok((uri, true))
        }
    }

    fn sync_stale_open_docs(&self, skip_uri: &str) {
        let snapshot: Vec<(String, u64, u128, u64, String)> = match self.open_docs.lock() {
            Ok(docs) => docs
                .iter()
                .filter(|(u, _)| u.as_str() != skip_uri)
                .map(|(u, (ver, mt, len, sha))| (u.clone(), *ver, *mt, *len, sha.clone()))
                .collect(),
            Err(_) => return,
        };
        for (uri, ver, prev_mtime, prev_len, prev_hash) in snapshot {
            let path = uri_to_path(&uri);
            let Some((cur_mtime, cur_len)) = file_mtime_and_len(&path) else {
                if let Ok(mut docs) = self.open_docs.lock() {
                    docs.remove(&uri);
                }
                let _ = self.notify(
                    "textDocument/didClose",
                    json!({ "textDocument": { "uri": uri } }),
                );
                continue;
            };
            // O(1) stat fast-path: skip full disk read & SHA-1 when mtime_ns and byte length are unchanged!
            if prev_mtime > 0 && cur_mtime == prev_mtime && cur_len == prev_len {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let hash = sha1_hex(&bytes);
            if hash == prev_hash {
                if let Ok(mut docs) = self.open_docs.lock() {
                    if let Some(entry) = docs.get_mut(&uri) {
                        entry.1 = cur_mtime;
                        entry.2 = cur_len;
                    }
                }
                continue;
            }
            let text = String::from_utf8_lossy(&bytes).to_string();
            let next_ver = ver + 1;
            if self
                .notify(
                    "textDocument/didChange",
                    json!({
                        "textDocument": { "uri": uri, "version": next_ver },
                        "contentChanges": [{ "text": text }]
                    }),
                )
                .is_ok()
            {
                let _ = self.notify(
                    "textDocument/didSave",
                    json!({
                        "textDocument": { "uri": uri },
                        "text": text
                    }),
                );
                if let Ok(mut docs) = self.open_docs.lock() {
                    docs.insert(uri, (next_ver, cur_mtime, cur_len, hash));
                }
            }
        }
    }

    fn get_diagnostics_for(&self, abs_path: &Path) -> Result<Vec<Value>, String> {
        let is_ready = self.ready.load(Ordering::SeqCst);
        let pull_timeout = if self.lang == "csharp" {
            Duration::from_secs(if is_ready { 15 } else { CSHARP_WARMUP_PULL_TIMEOUT_SECS })
        } else {
            Duration::from_secs(if is_ready { 12 } else { TS_WARMUP_PULL_TIMEOUT_SECS })
        };
        self.get_diagnostics_for_with_timeout(
            abs_path,
            pull_timeout,
            Duration::from_millis(PUSH_DIAG_TIMEOUT_MS),
        )
    }

    fn get_diagnostics_for_with_timeout(
        &self,
        abs_path: &Path,
        pull_timeout: Duration,
        push_timeout: Duration,
    ) -> Result<Vec<Value>, String> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err("LSP server exited".to_string());
        }
        let target_uri = path_to_uri(abs_path);
        self.sync_stale_open_docs(&target_uri);
        let prev_gen = self
            .diag_uri_gen
            .lock()
            .map_err(|e| e.to_string())?
            .get(&target_uri)
            .copied()
            .unwrap_or(0);
        let had_cached = self
            .diagnostics
            .lock()
            .map_err(|e| e.to_string())?
            .contains_key(&target_uri);
        let (uri, changed) = self.sync_file(abs_path)?;

        if self.supports_pull_diag.load(Ordering::SeqCst) {
            let res = self.request(
                "textDocument/diagnostic",
                json!({ "textDocument": { "uri": uri } }),
                pull_timeout,
            )?;
            if res.get("kind").and_then(|v| v.as_str()) == Some("unchanged") {
                self.ready.store(true, Ordering::SeqCst);
                let guard = self.diagnostics.lock().map_err(|e| e.to_string())?;
                return Ok(guard.get(&uri).cloned().unwrap_or_default());
            }
            if let Some(items) = res.get("items").and_then(|v| v.as_array()) {
                let items_vec = items.clone();
                if let Ok(mut guard) = self.diagnostics.lock() {
                    guard.insert(uri, items_vec.clone());
                }
                self.ready.store(true, Ordering::SeqCst);
                return Ok(items_vec);
            }
            return Err("Phản hồi textDocument/diagnostic không hợp lệ".to_string());
        }

        let diags = wait_push_diagnostics(
            &self.alive,
            &self.diag_uri_gen,
            &self.diag_cvar,
            &self.diagnostics,
            &uri,
            prev_gen,
            changed,
            had_cached,
            push_timeout,
        )?;
        self.ready.store(true, Ordering::SeqCst);
        Ok(diags)
    }
}

#[allow(clippy::too_many_arguments)]
fn wait_push_diagnostics(
    alive: &AtomicBool,
    diag_uri_gen: &Mutex<HashMap<String, u64>>,
    diag_cvar: &Condvar,
    diagnostics: &Mutex<HashMap<String, Vec<Value>>>,
    uri: &str,
    prev_gen: u64,
    changed: bool,
    had_cached: bool,
    push_timeout: Duration,
) -> Result<Vec<Value>, String> {
    if changed || !had_cached {
        let mut g = diag_uri_gen.lock().map_err(|e| e.to_string())?;
        let deadline = Instant::now() + push_timeout;
        while alive.load(Ordering::SeqCst) && g.get(uri).copied().unwrap_or(0) == prev_gen {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let (ng, _) = diag_cvar
                .wait_timeout(g, rem)
                .map_err(|e| e.to_string())?;
            g = ng;
        }
        if !alive.load(Ordering::SeqCst) {
            return Err("LSP server exited while waiting".to_string());
        }
        // Không trả cache cũ hoặc [] khi nội dung vừa đổi/chưa có cache mà server chưa publish generation mới.
        let cur_gen = g.get(uri).copied().unwrap_or(0);
        if cur_gen == prev_gen {
            return Err("LSP timeout (publishDiagnostics: no fresh diagnostics)".to_string());
        }
    }
    if !alive.load(Ordering::SeqCst) {
        return Err("LSP server exited while waiting".to_string());
    }
    let guard = diagnostics.lock().map_err(|e| e.to_string())?;
    Ok(guard.get(uri).cloned().unwrap_or_default())
}

fn spawn_lsp_server(lang: &str, root: &Path) -> Result<Arc<LspServerState>, String> {
    let home_dir = agy_lsp_home();
    let repo_lsp = root.join(".agent/harness/lsp");
    let wrapper = if lang == "ts" {
        let cand = home_dir.join("tsgo-wrapper.sh");
        if cand.exists() {
            cand
        } else {
            repo_lsp.join("tsgo-wrapper.sh")
        }
    } else {
        let cand = home_dir.join("csharp-ls-wrapper.sh");
        if cand.exists() {
            cand
        } else {
            repo_lsp.join("csharp-ls-wrapper.sh")
        }
    };

    if !wrapper.exists() {
        return Err(format!("LSP wrapper not found: {}", wrapper.display()));
    }

    let mut cmd = Command::new("bash");
    cmd.arg(&wrapper);
    let stderr_cfg = std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".cache/cogain-lsp"))
        .and_then(|dir| {
            let _ = fs::create_dir_all(&dir);
            let log_path = dir.join(format!("{lang}-stderr.log"));
            if fs::metadata(&log_path).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
                let _ = fs::rename(&log_path, dir.join(format!("{lang}-stderr.log.1")));
            }
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
                .ok()
        })
        .map(Stdio::from)
        .unwrap_or_else(Stdio::null);
    cmd.current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(stderr_cfg);

    let mut child = cmd.spawn().map_err(|e| format!("Spawn {lang} LSP failed: {e}"))?;
    let stdin = child.stdin.take().ok_or("missing child stdin")?;
    let stdout = child.stdout.take().ok_or("missing child stdout")?;

    let state = Arc::new(LspServerState {
        child: Mutex::new(child),
        stdin: Mutex::new(stdin),
        next_id: AtomicU64::new(1),
        waiters: Mutex::new(HashSet::new()),
        pending: Mutex::new(HashMap::new()),
        cvar: Condvar::new(),
        diagnostics: Mutex::new(HashMap::new()),
        diag_uri_gen: Mutex::new(HashMap::new()),
        diag_uri_ver: Mutex::new(HashMap::new()),
        diag_cvar: Condvar::new(),
        open_docs: Mutex::new(HashMap::new()),
        supports_pull_diag: AtomicBool::new(false),
        initialized: AtomicBool::new(false),
        ready: AtomicBool::new(false),
        alive: AtomicBool::new(true),
        lang: lang.to_string(),
        root: root.to_path_buf(),
    });

    // Use Weak<LspServerState> in reader thread so dropping server Arc immediately kills Child via Drop!
    let st_weak = Arc::downgrade(&state);
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut content_len: Option<usize> = None;
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        if let Some(st_reader) = st_weak.upgrade() {
                            st_reader.alive.store(false, Ordering::SeqCst);
                            st_reader.cvar.notify_all();
                            st_reader.diag_cvar.notify_all();
                            if let Ok(mut ch) = st_reader.child.lock() {
                                let _ = ch.try_wait();
                            }
                        }
                        return;
                    }
                    Ok(_) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            break;
                        }
                        if let Some((k, v)) = trimmed.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().ok();
                            }
                        }
                    }
                }
            }
            let Some(len) = content_len else {
                continue;
            };
            let mut buf = vec![0u8; len];
            if reader.read_exact(&mut buf).is_err() {
                if let Some(st_reader) = st_weak.upgrade() {
                    st_reader.alive.store(false, Ordering::SeqCst);
                    st_reader.cvar.notify_all();
                    st_reader.diag_cvar.notify_all();
                    if let Ok(mut ch) = st_reader.child.lock() {
                        let _ = ch.try_wait();
                    }
                }
                return;
            }
            let Some(st_reader) = st_weak.upgrade() else {
                return;
            };
            let Ok(msg) = serde_json::from_slice::<Value>(&buf) else {
                continue;
            };
            if msg.get("method").is_some() {
                if let Some(req_id) = msg.get("id").filter(|v| !v.is_null()).cloned() {
                    // Server-to-client request (numeric or string id, e.g. "ts1")
                    let method = msg["method"].as_str().unwrap_or("");
                    let result = if method == "workspace/configuration" {
                        let count = msg
                            .pointer("/params/items")
                            .and_then(|v| v.as_array())
                            .map(|a| a.len())
                            .unwrap_or(1);
                        Value::Array(vec![json!({}); count])
                    } else {
                        Value::Null
                    };
                    let _ = st_reader.write_msg(&json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": result
                    }));
                } else if msg.get("method").and_then(|v| v.as_str())
                    == Some("textDocument/publishDiagnostics")
                {
                    if let Some(raw_uri) = msg.pointer("/params/uri").and_then(|v| v.as_str()) {
                        let canon_uri = canonicalize_lsp_uri(raw_uri);
                        let incoming_ver = msg.pointer("/params/version").and_then(|v| v.as_u64());
                        // Drop stale out-of-order diagnostics if server reports version older than already diagnosed or currently open
                        if let Some(iv) = incoming_ver {
                            let stale_vs_open = st_reader
                                .open_docs
                                .lock()
                                .ok()
                                .and_then(|d| d.get(&canon_uri).map(|(open_v, _, _, _)| iv < *open_v))
                                .unwrap_or(false);
                            let stale_vs_diag = st_reader
                                .diag_uri_ver
                                .lock()
                                .ok()
                                .and_then(|dv| dv.get(&canon_uri).map(|prev_v| iv < *prev_v))
                                .unwrap_or(false);
                            if stale_vs_open || stale_vs_diag {
                                continue;
                            }
                            if let Ok(mut dv) = st_reader.diag_uri_ver.lock() {
                                dv.insert(canon_uri.clone(), iv);
                            }
                        }
                        let diags = msg
                            .pointer("/params/diagnostics")
                            .and_then(|v| v.as_array())
                            .cloned()
                            .unwrap_or_default();
                        if let Ok(mut guard) = st_reader.diagnostics.lock() {
                            guard.insert(canon_uri.clone(), diags);
                        }
                        if let Ok(mut g) = st_reader.diag_uri_gen.lock() {
                            let next = g.get(&canon_uri).copied().unwrap_or(0) + 1;
                            g.insert(canon_uri, next);
                        }
                        st_reader.ready.store(true, Ordering::SeqCst);
                        st_reader.diag_cvar.notify_all();
                    }
                }
            } else if let Some(id) = msg.get("id").and_then(|v| v.as_u64()) {
                let still_waiting = st_reader
                    .waiters
                    .lock()
                    .map(|w| w.contains(&id))
                    .unwrap_or(false);
                if still_waiting {
                    if let Ok(mut guard) = st_reader.pending.lock() {
                        guard.insert(id, msg);
                        st_reader.cvar.notify_all();
                    }
                }
            }
        }
    });

    let root_uri = path_to_uri(root);
    let init_params = json!({
        "processId": std::process::id(),
        "rootUri": root_uri,
        "workspaceFolders": [{ "uri": root_uri, "name": root.file_name().and_then(|s| s.to_str()).unwrap_or("repo") }],
        "capabilities": {
            "textDocument": {
                "synchronization": { "didSave": true },
                "definition": { "dynamicRegistration": false },
                "references": { "dynamicRegistration": false },
                "implementation": { "dynamicRegistration": false },
                "hover": { "contentFormat": ["markdown", "plaintext"] },
                "rename": { "prepareSupport": true },
                "publishDiagnostics": { "relatedInformation": true },
                "diagnostic": { "dynamicRegistration": false },
                "callHierarchy": { "dynamicRegistration": false }
            },
            "workspace": { "workspaceFolders": true }
        }
    });

    let init_res = state.request("initialize", init_params, Duration::from_secs(20))?;
    let pull_diag = init_res
        .pointer("/capabilities/diagnosticProvider")
        .map(|v| !v.is_null())
        .unwrap_or(false);
    state.supports_pull_diag.store(pull_diag, Ordering::SeqCst);
    state.notify("initialized", json!({}))?;
    state.initialized.store(true, Ordering::SeqCst);
    Ok(state)
}

fn current_exe_fingerprint() -> String {
    let Ok(exe) = std::env::current_exe() else {
        return String::new();
    };
    if let Ok(bytes) = fs::read(&exe) {
        return sha256_hex(&bytes);
    }
    if let Ok(meta) = fs::metadata(&exe) {
        let len = meta.len();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        return format!("{len}:{mtime}");
    }
    String::new()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WarmupStatus {
    Running,
    Ready,
    Failed(String),
}

struct WarmupSlot {
    started_at: Instant,
    state: Mutex<WarmupStatus>,
    cvar: Condvar,
}

enum HookServerOutcome {
    Ready(Arc<LspServerState>),
    Warming,
    Error(String),
}

struct DaemonCtx {
    servers: Mutex<HashMap<String, Arc<LspServerState>>>, // key: "{lang}:{root}"
    warmups: Mutex<HashMap<String, Arc<WarmupSlot>>>,     // key: "{lang}:{root}"
    spawn_lock: Mutex<()>,
    requests: AtomicU64,
    shutdown: AtomicBool,
    port: u16,
    bin_sha256: String,
}

impl DaemonCtx {
    fn get_or_spawn(&self, lang: &str, root: &Path) -> Result<Arc<LspServerState>, String> {
        let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let key = format!("{lang}:{}", canon.display());
        {
            let guard = self.servers.lock().map_err(|e| e.to_string())?;
            if let Some(st) = guard.get(&key) {
                if st.alive.load(Ordering::SeqCst) {
                    return Ok(Arc::clone(st));
                }
            }
        }
        let _spawn_guard = self.spawn_lock.lock().map_err(|e| e.to_string())?;
        {
            let guard = self.servers.lock().map_err(|e| e.to_string())?;
            if let Some(st) = guard.get(&key) {
                if st.alive.load(Ordering::SeqCst) {
                    return Ok(Arc::clone(st));
                }
            }
        }
        let st = spawn_lsp_server(lang, &canon)?;
        let mut guard = self.servers.lock().map_err(|e| e.to_string())?;
        guard.insert(key, Arc::clone(&st));
        Ok(st)
    }

    fn get_alive_ready(&self, key: &str) -> Option<Arc<LspServerState>> {
        let guard = self.servers.lock().ok()?;
        let st = guard.get(key)?;
        if st.alive.load(Ordering::SeqCst) && st.ready.load(Ordering::SeqCst) {
            Some(Arc::clone(st))
        } else {
            None
        }
    }

    /// Đảm bảo mỗi `(root, lang)` chỉ chạy tối đa 1 probe nạp workspace nền với hạn hữu hạn.
    /// Hook post-edit chờ ngắn (1.5s C# / 2.5s TS) rồi trả `Warming` sớm thay vì treo 18s hay làm bẩn breaker.
    fn acquire_for_hook(
        self: &Arc<Self>,
        lang: &str,
        root: &Path,
        sample_abs: &Path,
    ) -> HookServerOutcome {
        let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let key = format!("{lang}:{}", canon.display());
        if let Some(st) = self.get_alive_ready(&key) {
            return HookServerOutcome::Ready(st);
        }

        let grace = Duration::from_secs(if lang == "csharp" {
            CSHARP_WARMUP_GRACE_SECS
        } else {
            TS_WARMUP_GRACE_SECS
        });
        let hook_wait = Duration::from_millis(if lang == "csharp" {
            HOOK_WARMUP_WAIT_CSHARP_MS
        } else {
            HOOK_WARMUP_WAIT_TS_MS
        });

        let (slot, spawned_here) = {
            let Ok(mut wmap) = self.warmups.lock() else {
                return HookServerOutcome::Error("warmup lock poisoned".to_string());
            };
            if let Some(existing) = wmap.get(&key).cloned() {
                let st_snapshot = existing
                    .state
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or(WarmupStatus::Failed("warmup state poisoned".to_string()));
                match st_snapshot {
                    WarmupStatus::Running => {
                        if existing.started_at.elapsed() > grace {
                            wmap.remove(&key);
                            return HookServerOutcome::Error(format!(
                                "LSP warmup timeout ({lang})"
                            ));
                        }
                        (existing, false)
                    }
                    WarmupStatus::Failed(err) => {
                        wmap.remove(&key);
                        return HookServerOutcome::Error(err);
                    }
                    WarmupStatus::Ready => {
                        // Server cũ từng ready nhưng vừa chết -> dọn slot và tạo probe mới
                        wmap.remove(&key);
                        let fresh = Arc::new(WarmupSlot {
                            started_at: Instant::now(),
                            state: Mutex::new(WarmupStatus::Running),
                            cvar: Condvar::new(),
                        });
                        wmap.insert(key.clone(), Arc::clone(&fresh));
                        (fresh, true)
                    }
                }
            } else {
                let fresh = Arc::new(WarmupSlot {
                    started_at: Instant::now(),
                    state: Mutex::new(WarmupStatus::Running),
                    cvar: Condvar::new(),
                });
                wmap.insert(key.clone(), Arc::clone(&fresh));
                (fresh, true)
            }
        };

        if spawned_here {
            let ctx_bg = Arc::clone(self);
            let slot_bg = Arc::clone(&slot);
            let lang_bg = lang.to_string();
            let root_bg = canon.clone();
            let sample_bg = sample_abs.to_path_buf();
            thread::spawn(move || {
                let pull_to = Duration::from_secs(if lang_bg == "csharp" {
                    CSHARP_WARMUP_PULL_TIMEOUT_SECS
                } else {
                    TS_WARMUP_PULL_TIMEOUT_SECS
                });
                let push_to = Duration::from_secs(if lang_bg == "csharp" { 30 } else { 15 });
                let outcome = match ctx_bg.get_or_spawn(&lang_bg, &root_bg) {
                    Ok(srv) => match srv.get_diagnostics_for_with_timeout(&sample_bg, pull_to, push_to) {
                        Ok(_) => {
                            srv.ready.store(true, Ordering::SeqCst);
                            WarmupStatus::Ready
                        }
                        Err(e) => WarmupStatus::Failed(e),
                    },
                    Err(e) => WarmupStatus::Failed(e),
                };
                if let Ok(mut st) = slot_bg.state.lock() {
                    *st = outcome;
                    slot_bg.cvar.notify_all();
                }
            });
        }

        let deadline = Instant::now() + hook_wait;
        let Ok(mut st) = slot.state.lock() else {
            return HookServerOutcome::Error("warmup state poisoned".to_string());
        };
        while *st == WarmupStatus::Running {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let Ok((ng, _)) = slot.cvar.wait_timeout(st, rem) else {
                return HookServerOutcome::Error("warmup wait error".to_string());
            };
            st = ng;
        }
        match st.clone() {
            WarmupStatus::Ready => {
                drop(st);
                if let Ok(mut wmap) = self.warmups.lock() {
                    wmap.remove(&key);
                }
                if let Some(srv) = self.get_alive_ready(&key) {
                    HookServerOutcome::Ready(srv)
                } else {
                    HookServerOutcome::Error("LSP server exited after warmup".to_string())
                }
            }
            WarmupStatus::Failed(err) => {
                drop(st);
                if let Ok(mut wmap) = self.warmups.lock() {
                    wmap.remove(&key);
                }
                HookServerOutcome::Error(err)
            }
            WarmupStatus::Running => {
                if slot.started_at.elapsed() > grace {
                    drop(st);
                    if let Ok(mut wmap) = self.warmups.lock() {
                        wmap.remove(&key);
                    }
                    HookServerOutcome::Error(format!("LSP warmup timeout ({lang})"))
                } else {
                    HookServerOutcome::Warming
                }
            }
        }
    }

    fn restart_all(&self) {
        if let Ok(mut wmap) = self.warmups.lock() {
            wmap.clear();
        }
        let drained: Vec<Arc<LspServerState>> = if let Ok(mut guard) = self.servers.lock() {
            guard.drain().map(|(_, st)| st).collect()
        } else {
            Vec::new()
        };
        for st in drained {
            let _ = st.notify("exit", Value::Null);
            drop(st);
        }
    }

    fn status_json(&self) -> Value {
        let mut list = Vec::new();
        if let Ok(guard) = self.servers.lock() {
            for (k, st) in guard.iter() {
                list.push(json!({
                    "key": k,
                    "lang": st.lang,
                    "root": st.root.to_string_lossy(),
                    "alive": st.alive.load(Ordering::SeqCst),
                    "initialized": st.initialized.load(Ordering::SeqCst),
                    "ready": st.ready.load(Ordering::SeqCst),
                    "pullDiagnostics": st.supports_pull_diag.load(Ordering::SeqCst)
                }));
            }
        }
        json!({
            "ok": true,
            "pid": std::process::id(),
            "port": self.port,
            "binSha256": self.bin_sha256,
            "requests": self.requests.load(Ordering::SeqCst),
            "servers": list
        })
    }

    fn handle_check(self: &Arc<Self>, root: &Path, files: &[String], hook_mode: bool) -> Value {
        if files.is_empty() {
            return json!({
                "ok": false,
                "checked": 0,
                "warming": false,
                "warmingFiles": [],
                "cleanFiles": [],
                "error": "Thiếu danh sách tệp cần kiểm tra. Dùng: cogain-lsp check <file1> [file2...]",
                "errors": [{
                    "file": "",
                    "line": 0,
                    "severity": "error",
                    "message": "Thiếu danh sách tệp cần kiểm tra."
                }]
            });
        }
        let mut errors = Vec::new();
        let mut checked: usize = 0;
        let mut warming_files: Vec<String> = Vec::new();
        let mut clean_files: Vec<String> = Vec::new();
        let mut unsupported_files: Vec<String> = Vec::new();
        for f in files {
            if f.starts_with('-') {
                errors.push(json!({
                    "file": f,
                    "line": 0,
                    "severity": "error",
                    "message": format!("Tham số không hợp lệ cho check: {f}")
                }));
                continue;
            }
            let abs = if Path::new(f).is_absolute() {
                PathBuf::from(f)
            } else {
                root.join(f)
            };
            let rel = to_posix_rel(root, &abs);
            if !abs.exists() {
                errors.push(json!({
                    "file": rel,
                    "line": 0,
                    "severity": "error",
                    "message": format!("Tệp không tồn tại: {rel}")
                }));
                continue;
            }
            let Some(lang) = detect_lang(&rel) else {
                unsupported_files.push(rel.clone());
                if !hook_mode {
                    errors.push(json!({
                        "file": rel,
                        "line": 0,
                        "severity": "error",
                        "message": format!("Tệp không thuộc phạm vi ngôn ngữ LSP (.cs/.ts/.tsx): {rel}")
                    }));
                }
                continue;
            };
            let srv_res = if hook_mode {
                match self.acquire_for_hook(lang, root, &abs) {
                    HookServerOutcome::Ready(s) => Ok(s),
                    HookServerOutcome::Warming => {
                        warming_files.push(rel);
                        continue;
                    }
                    HookServerOutcome::Error(e) => Err(e),
                }
            } else {
                self.get_or_spawn(lang, root)
            };
            let diag_res = match srv_res {
                Ok(srv) => {
                    if hook_mode {
                        srv.get_diagnostics_for_with_timeout(
                            &abs,
                            Duration::from_millis(1200),
                            Duration::from_millis(1200),
                        )
                    } else {
                        srv.get_diagnostics_for(&abs)
                    }
                }
                Err(e) => Err(e),
            };
            match diag_res {
                Ok(diags) => {
                    checked += 1;
                    let unused_is_error = lang == "ts" && ts_unused_enforced(root, &abs);
                    let mut file_err_cnt = 0usize;
                    for d in diags {
                        let sev = d.get("severity").and_then(|v| v.as_u64()).unwrap_or(1);
                        if sev == 1 || (unused_is_error && is_ts_unused_diag(&d)) {
                            file_err_cnt += 1;
                            let line = d
                                .pointer("/range/start/line")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0)
                                + 1;
                            let msg = d
                                .get("message")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            errors.push(json!({
                                "file": rel,
                                "line": line,
                                "severity": "error",
                                "message": msg
                            }));
                        }
                    }
                    if file_err_cnt == 0 {
                        clean_files.push(rel);
                    }
                }
                Err(e) => {
                    // Trong hook_mode (PostToolUse), timeout ngắn 1.2s khi Roslyn/TS đang bận re-index
                    // được đẩy sang warmingFiles (giữ file trong dirtyFiles chờ fast-build/fast-check cuối đợt)
                    // thay vì treo 18s hay làm nổ cầu chì OPEN giả!
                    if hook_mode && e.contains("LSP timeout") {
                        warming_files.push(rel);
                    } else {
                        errors.push(json!({
                            "file": rel,
                            "line": 0,
                            "severity": "error",
                            "message": e
                        }));
                    }
                }
            }
        }
        if checked == 0 && errors.is_empty() && warming_files.is_empty() {
            errors.push(json!({
                "file": "",
                "line": 0,
                "severity": "error",
                "message": "Không có tệp .ts/.tsx/.cs hợp lệ nào được kiểm tra."
            }));
        }
        json!({
            "ok": errors.is_empty() && checked > 0 && warming_files.is_empty(),
            "checked": checked,
            "warming": !warming_files.is_empty(),
            "warmingFiles": warming_files,
            "cleanFiles": clean_files,
            "unsupportedFiles": unsupported_files,
            "errors": errors
        })
    }

    fn handle_lsp_tool(&self, tool: &str, root: &Path, args: &Value) -> Result<Value, String> {
        if tool == "restart_server" {
            self.restart_all();
            return Ok(json!({ "restarted": true }));
        }
        if tool == "find_workspace_symbols" {
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let lang = args
                .get("language")
                .and_then(|v| v.as_str())
                .unwrap_or("ts");
            let srv = self.get_or_spawn(lang, root)?;
            return srv.request(
                "workspace/symbol",
                json!({ "query": query }),
                Duration::from_secs(12),
            );
        }

        let file_str = args
            .get("filePath")
            .or_else(|| args.get("file"))
            .or_else(|| args.get("path"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("Tool `{tool}` thiếu `filePath`"))?;
        let abs = if Path::new(file_str).is_absolute() {
            PathBuf::from(file_str)
        } else {
            root.join(file_str)
        };
        let lang = detect_lang(file_str).ok_or_else(|| format!("Unsupported LSP extension: {file_str}"))?;
        let srv = self.get_or_spawn(lang, root)?;

        if tool == "get_diagnostics" {
            let diags = srv.get_diagnostics_for(&abs)?;
            let rel = to_posix_rel(root, &abs);
            return Ok(json!({ "file": rel, "diagnostics": diags }));
        }

        let (uri, _) = srv.sync_file(&abs)?;
        let line = args.get("line").and_then(|v| v.as_u64()).unwrap_or(1).saturating_sub(1);
        let character = args
            .get("character")
            .or_else(|| args.get("column"))
            .and_then(|v| v.as_u64())
            .unwrap_or(1)
            .saturating_sub(1);
        let pos_params = json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character }
        });

        match tool {
            "find_definition" => srv.request("textDocument/definition", pos_params, Duration::from_secs(10)),
            "find_implementation" => srv.request("textDocument/implementation", pos_params, Duration::from_secs(10)),
            "find_references" => {
                let mut p = pos_params;
                p["context"] = json!({
                    "includeDeclaration": args.get("includeDeclaration").and_then(|v| v.as_bool()).unwrap_or(true)
                });
                srv.request("textDocument/references", p, Duration::from_secs(12))
            }
            "get_hover" => srv.request("textDocument/hover", pos_params, Duration::from_secs(10)),
            "prepare_call_hierarchy" => srv.request("textDocument/prepareCallHierarchy", pos_params, Duration::from_secs(10)),
            "get_incoming_calls" => {
                let item = args.get("item").cloned().unwrap_or(Value::Null);
                let target = if item.is_null() {
                    let prep = srv.request("textDocument/prepareCallHierarchy", pos_params, Duration::from_secs(10))?;
                    prep.as_array().and_then(|a| a.first()).cloned().unwrap_or(Value::Null)
                } else {
                    item
                };
                if target.is_null() {
                    return Ok(json!([]));
                }
                srv.request("callHierarchy/incomingCalls", json!({ "item": target }), Duration::from_secs(10))
            }
            "get_outgoing_calls" => {
                let item = args.get("item").cloned().unwrap_or(Value::Null);
                let target = if item.is_null() {
                    let prep = srv.request("textDocument/prepareCallHierarchy", pos_params, Duration::from_secs(10))?;
                    prep.as_array().and_then(|a| a.first()).cloned().unwrap_or(Value::Null)
                } else {
                    item
                };
                if target.is_null() {
                    return Ok(json!([]));
                }
                srv.request("callHierarchy/outgoingCalls", json!({ "item": target }), Duration::from_secs(10))
            }
            "rename_symbol" | "rename_symbol_strict" => {
                let new_name = args
                    .get("newName")
                    .or_else(|| args.get("new_name"))
                    .and_then(|v| v.as_str())
                    .ok_or("Thiếu `newName`")?;
                let mut p = pos_params;
                p["newName"] = json!(new_name);
                let edit = srv.request("textDocument/rename", p, Duration::from_secs(15))?;
                Ok(edit)
            }
            _ => Err(format!("Unknown LSP tool: {tool}")),
        }
    }
}

fn send_http(mut stream: TcpStream, status: &str, body: &Value) {
    let payload = serde_json::to_string(body).unwrap();
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        payload.len(),
        payload
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn read_http_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if buf.len() > 65536 {
            return None;
        }
    }
    let header_str = String::from_utf8_lossy(&buf[..header_end - 4]);
    let mut lines = header_str.lines();
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut content_length: usize = 0;
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);
    Some((method, path, body))
}

fn run_daemon_process(port: u16) -> i32 {
    let home_dir = agy_lsp_home();
    let _ = fs::create_dir_all(&home_dir);
    let daemon_json = home_dir.join("daemon.json");
    let sock_path = home_dir.join("hook.sock");
    let _ = fs::remove_file(&sock_path);

    let listener = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("lsp-daemon bind 127.0.0.1:{port} failed: {e}");
            return EXIT_FAIL;
        }
    };

    let bin_sha256 = current_exe_fingerprint();
    let ts_now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = fs::write(
        &daemon_json,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({
                "pid": std::process::id(),
                "port": port,
                "binSha256": bin_sha256,
                "startedAt": ts_now
            }))
            .unwrap()
        ),
    );

    let ctx = Arc::new(DaemonCtx {
        servers: Mutex::new(HashMap::new()),
        warmups: Mutex::new(HashMap::new()),
        spawn_lock: Mutex::new(()),
        requests: AtomicU64::new(0),
        shutdown: AtomicBool::new(false),
        port,
        bin_sha256,
    });

    // Unix socket hook listener for backward compatibility
    if let Ok(unix_listener) = UnixListener::bind(&sock_path) {
        let _ = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600));
        let uctx = Arc::clone(&ctx);
        thread::spawn(move || {
            for stream in unix_listener.incoming().flatten() {
                if uctx.shutdown.load(Ordering::SeqCst) {
                    break;
                }
                let mut s = stream;
                let mut reader = BufReader::new(&mut s);
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() && !line.trim().is_empty() {
                    let resp = if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                        let kind = v
                            .get("kind")
                            .and_then(|x| x.as_str())
                            .unwrap_or("agy-pre")
                            .to_string();
                        let payload = v.get("payload").cloned().unwrap_or(v);
                        hook_runner::evaluate_hook_value(&kind, &payload)
                    } else {
                        json!({})
                    };
                    let _ = s.write_all(format!("{}\n", serde_json::to_string(&resp).unwrap()).as_bytes());
                }
            }
        });
    }

    while !ctx.shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                ctx.requests.fetch_add(1, Ordering::SeqCst);
                let c = Arc::clone(&ctx);
                thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                    let Some((method, path, body)) = read_http_request(&mut stream) else {
                        return;
                    };
                    match (method.as_str(), path.as_str()) {
                        ("GET", "/health") => {
                            send_http(
                                stream,
                                "200 OK",
                                &json!({
                                    "ok": true,
                                    "pid": std::process::id(),
                                    "port": c.port,
                                    "binSha256": c.bin_sha256
                                }),
                            );
                        }
                        ("GET", "/status") => {
                            send_http(stream, "200 OK", &c.status_json());
                        }
                        ("POST", "/restart") => {
                            c.restart_all();
                            send_http(stream, "200 OK", &json!({ "ok": true, "restarted": true }));
                        }
                        ("POST", "/shutdown") => {
                            c.restart_all();
                            c.shutdown.store(true, Ordering::SeqCst);
                            send_http(stream, "200 OK", &json!({ "ok": true }));
                            // Wake blocking accept() loop cleanly
                            let _ = TcpStream::connect(("127.0.0.1", c.port));
                        }
                        ("POST", "/check") => {
                            let val: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                            let root_s = val.get("root").and_then(|v| v.as_str()).unwrap_or(".");
                            let hook_mode = val.get("mode").and_then(|v| v.as_str()) == Some("hook");
                            let files: Vec<String> = val
                                .get("files")
                                .and_then(|v| v.as_array())
                                .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                                .unwrap_or_default();
                            send_http(stream, "200 OK", &c.handle_check(Path::new(root_s), &files, hook_mode));
                        }
                        ("POST", "/lsp") => {
                            let val: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                            let tool = val.get("tool").and_then(|v| v.as_str()).unwrap_or("");
                            let root_s = val.get("root").and_then(|v| v.as_str()).unwrap_or(".");
                            let args = val.get("arguments").cloned().unwrap_or_else(|| json!({}));
                            match c.handle_lsp_tool(tool, Path::new(root_s), &args) {
                                Ok(res) => send_http(stream, "200 OK", &json!({ "ok": true, "result": res })),
                                Err(err) => send_http(stream, "200 OK", &json!({ "ok": false, "error": err })),
                            }
                        }
                        _ => {
                            send_http(stream, "404 Not Found", &json!({ "ok": false, "error": "not found" }));
                        }
                    }
                });
            }
            Err(_) => {
                if ctx.shutdown.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    let _ = fs::remove_file(&sock_path);
    let _ = fs::remove_file(&daemon_json);
    let _ = uri_to_path("file:///");
    EXIT_OK
}

fn http_call(port: u16, method: &str, path: &str, body: Option<&Value>, timeout_ms: u64) -> Result<Value, String> {
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(400))
        .map_err(|e| format!("connect failed: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(timeout_ms)));
    let payload = body.map(|b| serde_json::to_string(b).unwrap()).unwrap_or_default();
    let req = if body.is_some() {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        )
    } else {
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
    };
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&buf);
    let body_str = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or(&text);
    serde_json::from_str::<Value>(body_str).map_err(|e| e.to_string())
}

pub fn ensure_daemon(port: u16) -> Result<(), String> {
    let want_sha = current_exe_fingerprint();
    if let Ok(v) = http_call(port, "GET", "/health", None, 500) {
        if v.get("ok").and_then(|x| x.as_bool()) == Some(true) {
            let cur_sha = v.get("binSha256").and_then(|x| x.as_str()).unwrap_or("");
            if want_sha.is_empty() || cur_sha == want_sha {
                return Ok(());
            }
            let _ = http_call(port, "POST", "/shutdown", Some(&json!({})), 2000);
            let mut stopped = false;
            for _ in 0..15 {
                thread::sleep(Duration::from_millis(100));
                if http_call(port, "GET", "/health", None, 250).is_err() {
                    stopped = true;
                    break;
                }
            }
            if !stopped {
                if let Some(old_pid) = v.get("pid").and_then(|x| x.as_u64()) {
                    let _ = Command::new("kill").arg(old_pid.to_string()).status();
                    for _ in 0..15 {
                        thread::sleep(Duration::from_millis(100));
                        if http_call(port, "GET", "/health", None, 250).is_err() {
                            break;
                        }
                    }
                }
            }
        }
    }
    let home = agy_lsp_home();
    let _ = fs::create_dir_all(&home);
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("daemon.log"))
        .map_err(|e| e.to_string())?;
    let log_err = log_file.try_clone().map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Command::new(exe)
        .args(["lsp-daemon", "--daemon-child", "--port", &port.to_string()])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err))
        .spawn()
        .map_err(|e| format!("Không thể spawn lsp-daemon: {e}"))?;

    for _ in 0..30 {
        thread::sleep(Duration::from_millis(80));
        if http_call(port, "GET", "/health", None, 400)
            .ok()
            .and_then(|v| v.get("ok").and_then(|x| x.as_bool()))
            == Some(true)
        {
            return Ok(());
        }
    }
    Err("Warm LSP daemon không lên kịp".to_string())
}

pub fn run_daemon(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("cogain-fast lsp-daemon [--daemon-child] [--port <N>]");
        return EXIT_OK;
    }
    let is_child = args.iter().any(|a| a == "--daemon-child");
    let mut port = lsp_port();
    for i in 0..args.len() {
        if args[i] == "--port" && i + 1 < args.len() {
            if let Ok(p) = args[i + 1].parse() {
                port = p;
            }
        }
    }
    if is_child {
        run_daemon_process(port)
    } else {
        match ensure_daemon(port) {
            Ok(()) => {
                if let Ok(st) = http_call(port, "GET", "/status", None, 2000) {
                    println!("{}", serde_json::to_string_pretty(&st).unwrap());
                }
                EXIT_OK
            }
            Err(e) => {
                eprintln!("✖ {e}");
                EXIT_FAIL
            }
        }
    }
}

pub(crate) fn expand_cli_file_args(root: &Path, raw_args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in raw_args {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.contains(',')
            && !Path::new(trimmed).exists()
            && !root.join(trimmed).exists()
        {
            for part in trimmed.split(',') {
                let p = part.trim();
                if !p.is_empty() {
                    out.push(p.to_string());
                }
            }
        } else {
            out.push(trimmed.to_string());
        }
    }
    out
}
/// INV-10 (Zero Silent Pass): `cogain-lsp check` chỉ được PASS khi `ok == true`, `warming == false`,
/// `errors` rỗng VÀ tập `cleanFiles` phủ 100% tập tệp yêu cầu (`R != empty && R <= C`).
pub(crate) fn verify_lsp_cli_check_coverage(
    root: &Path,
    requested_files: &[String],
    resp: &Value,
) -> Result<(), String> {
    if requested_files.is_empty() {
        return Err("Danh sách tệp yêu cầu rỗng.".to_string());
    }
    if resp.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        return Err("Daemon không xác nhận `ok: true`.".to_string());
    }
    if resp.get("warming").and_then(|x| x.as_bool()) == Some(true) {
        return Err("Warm LSP đang khởi động/re-index (INCOMPLETE, chưa thể xác nhận PASS).".to_string());
    }
    if resp
        .get("errors")
        .and_then(|e| e.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false)
    {
        return Err("Phản hồi có lỗi chẩn đoán.".to_string());
    }
    let clean_set: std::collections::HashSet<String> = resp
        .get("cleanFiles")
        .and_then(|c| c.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str())
                .map(|s| s.replace('\\', "/"))
                .collect()
        })
        .unwrap_or_default();
    for req in requested_files {
        let abs = if Path::new(req).is_absolute() {
            PathBuf::from(req)
        } else {
            root.join(req)
        };
        let rel = to_posix_rel(root, &abs);
        if !clean_set.contains(&rel) {
            return Err(format!("Thiếu bằng chứng cleanFiles cho '{rel}' (INV-10 coverage mismatch)."));
        }
    }
    Ok(())
}

pub fn run_cli(args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    if sub == "-h" || sub == "--help" {
        println!(
            "cogain-fast lsp-cli <status|check|restart|stop|definition|references|hover|symbols> [args...]"
        );
        return EXIT_OK;
    }
    let port = lsp_port();
    if sub == "stop" {
        let _ = http_call(port, "POST", "/shutdown", Some(&json!({})), 2000);
        println!("{}", json!({ "ok": true, "stopped": true }));
        return EXIT_OK;
    }
    if sub == "status" {
        if let Ok(v) = http_call(port, "GET", "/status", None, 2000) {
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
            return EXIT_OK;
        }
    }
    if let Err(e) = ensure_daemon(port) {
        eprintln!("✖ {e}");
        return EXIT_FAIL;
    }
    let root = resolve_target_root(None)
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let mut requested_check_files: Vec<String> = Vec::new();
    let out = match sub {
        "status" => http_call(port, "GET", "/status", None, 3000),
        "restart" => http_call(port, "POST", "/restart", Some(&json!({})), 5000),
        "check" => {
            if args[1..].iter().any(|a| a == "-h" || a == "--help") {
                println!("cogain-lsp check <file1> [file2...]");
                return EXIT_OK;
            }
            if args.len() <= 1 {
                eprintln!("✖ Thiếu danh sách tệp cần kiểm tra. Dùng: cogain-lsp check <file1> [file2...]");
                return EXIT_INVALID_ARGS;
            }
            let files = expand_cli_file_args(&root, &args[1..]);
            if files.is_empty() {
                eprintln!("✖ Thiếu danh sách tệp cần kiểm tra. Dùng: cogain-lsp check <file1> [file2...]");
                return EXIT_INVALID_ARGS;
            }
            requested_check_files = files.clone();
            http_call(
                port,
                "POST",
                "/check",
                Some(&json!({ "root": root.to_string_lossy(), "files": files })),
                60000,
            )
        }
        "definition" | "references" | "hover" | "symbols" | "diagnostics" => {
            let tool = match sub {
                "definition" => "find_definition",
                "references" => "find_references",
                "hover" => "get_hover",
                "symbols" => "find_workspace_symbols",
                _ => "get_diagnostics",
            };
            let mut m = serde_json::Map::new();
            if sub == "symbols" {
                m.insert(
                    "query".to_string(),
                    json!(args.get(1).map(|s| s.as_str()).unwrap_or("")),
                );
            } else if let Some(fp) = args.get(1) {
                m.insert("filePath".to_string(), json!(fp));
                if let Some(ln) = args.get(2).and_then(|s| s.parse::<u64>().ok()) {
                    m.insert("line".to_string(), json!(ln));
                }
                if let Some(col) = args.get(3).and_then(|s| s.parse::<u64>().ok()) {
                    m.insert("character".to_string(), json!(col));
                }
            }
            http_call(
                port,
                "POST",
                "/lsp",
                Some(&json!({ "tool": tool, "root": root.to_string_lossy(), "arguments": Value::Object(m) })),
                20000,
            )
        }
        _ => Err(format!("LSP CLI subcommand không hợp lệ: {sub}")),
    };
    match out {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
            if sub == "check" {
                if let Err(reason) = verify_lsp_cli_check_coverage(&root, &requested_check_files, &v) {
                    eprintln!("✖ [cogain-lsp check] {reason}");
                    return EXIT_FAIL;
                }
                let rel_files: Vec<String> = requested_check_files
                    .iter()
                    .map(|req| {
                        let abs = if Path::new(req).is_absolute() {
                            PathBuf::from(req)
                        } else {
                            root.join(req)
                        };
                        to_posix_rel(&root, &abs)
                    })
                    .collect();
                let hashes = crate::verification_evidence::compute_file_hashes(&root, &rel_files);
                let rec = crate::verification_evidence::ProofRecord::passed(
                    &root,
                    crate::verification_evidence::CheckKind::FileDiagnostics,
                    "lsp-check",
                    crate::shell_accel::cached_local_toolchain_digest(&root),
                    hashes,
                    vec![],
                );
                let _ = crate::verification_evidence::append_proof_record(&root, &rec);
                EXIT_OK
            } else if v.get("ok").and_then(|x| x.as_bool()) == Some(true) {
                EXIT_OK
            } else {
                EXIT_FAIL
            }
        }
        Err(e) => {
            eprintln!("✖ {e}");
            EXIT_FAIL
        }
    }
}

fn lsp_tool_definitions() -> Value {
    json!([
        { "name": "find_definition", "description": "Find symbol definition", "inputSchema": { "type": "object", "required": ["filePath", "line", "character"], "properties": { "filePath": {"type":"string"}, "line": {"type":"number"}, "character": {"type":"number"} } } },
        { "name": "find_references", "description": "Find all references", "inputSchema": { "type": "object", "required": ["filePath", "line", "character"], "properties": { "filePath": {"type":"string"}, "line": {"type":"number"}, "character": {"type":"number"} } } },
        { "name": "rename_symbol", "description": "Rename symbol", "inputSchema": { "type": "object", "required": ["filePath", "line", "character", "newName"], "properties": { "filePath": {"type":"string"}, "line": {"type":"number"}, "character": {"type":"number"}, "newName": {"type":"string"} } } },
        { "name": "rename_symbol_strict", "description": "Strict rename symbol", "inputSchema": { "type": "object", "required": ["filePath", "line", "character", "newName"], "properties": { "filePath": {"type":"string"}, "line": {"type":"number"}, "character": {"type":"number"}, "newName": {"type":"string"} } } },
        { "name": "get_diagnostics", "description": "Get language server diagnostics", "inputSchema": { "type": "object", "required": ["filePath"], "properties": { "filePath": {"type":"string"} } } },
        { "name": "restart_server", "description": "Restart warm LSP servers", "inputSchema": { "type": "object", "properties": {} } },
        { "name": "get_hover", "description": "Get hover type/doc info", "inputSchema": { "type": "object", "required": ["filePath", "line", "character"], "properties": { "filePath": {"type":"string"}, "line": {"type":"number"}, "character": {"type":"number"} } } },
        { "name": "find_workspace_symbols", "description": "Search workspace symbols", "inputSchema": { "type": "object", "required": ["query"], "properties": { "query": {"type":"string"}, "language": {"type":"string"} } } },
        { "name": "find_implementation", "description": "Find implementations", "inputSchema": { "type": "object", "required": ["filePath", "line", "character"], "properties": { "filePath": {"type":"string"}, "line": {"type":"number"}, "character": {"type":"number"} } } },
        { "name": "prepare_call_hierarchy", "description": "Prepare call hierarchy", "inputSchema": { "type": "object", "required": ["filePath", "line", "character"], "properties": { "filePath": {"type":"string"}, "line": {"type":"number"}, "character": {"type":"number"} } } },
        { "name": "get_incoming_calls", "description": "Get incoming calls", "inputSchema": { "type": "object", "required": ["filePath", "line", "character"], "properties": { "filePath": {"type":"string"}, "line": {"type":"number"}, "character": {"type":"number"} } } },
        { "name": "get_outgoing_calls", "description": "Get outgoing calls", "inputSchema": { "type": "object", "required": ["filePath", "line", "character"], "properties": { "filePath": {"type":"string"}, "line": {"type":"number"}, "character": {"type":"number"} } } }
    ])
}

pub fn run_mcp(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("cogain-fast lsp-mcp [--root <dir>]");
        return EXIT_OK;
    }
    let root = resolve_target_root(None)
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let port = lsp_port();
    let _ = ensure_daemon(port);
    let _ = HashSet::<String>::new();

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(id) = req.get("id").cloned() else { continue };
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
        if method.starts_with("notifications/") {
            continue;
        }
        let resp = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": req.pointer("/params/protocolVersion").and_then(|v| v.as_str()).unwrap_or("2024-11-05"),
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "cogain-lsp", "version": "2.0.0" }
                }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": lsp_tool_definitions() }
            }),
            "tools/call" => {
                let tname = req.pointer("/params/name").and_then(|v| v.as_str()).unwrap_or("");
                let targs = req.pointer("/params/arguments").cloned().unwrap_or_else(|| json!({}));
                let _ = ensure_daemon(port);
                match http_call(
                    port,
                    "POST",
                    "/lsp",
                    Some(&json!({ "tool": tname, "root": root.to_string_lossy(), "arguments": targs })),
                    20000,
                ) {
                    Ok(res) if res.get("ok").and_then(|v| v.as_bool()) == Some(true) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": serde_json::to_string_pretty(&res["result"]).unwrap() }],
                            "isError": false
                        }
                    }),
                    Ok(res) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": res["error"].as_str().unwrap_or("LSP error") }],
                            "isError": true
                        }
                    }),
                    Err(e) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": e }],
                            "isError": true
                        }
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") }
            }),
        };
        let _ = writeln!(out, "{}", serde_json::to_string(&resp).unwrap());
        let _ = out.flush();
    }
    EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_diag_timeout_without_publish_never_returns_false_green() {
        let alive = AtomicBool::new(true);
        let gen_map = Mutex::new(HashMap::<String, u64>::new());
        let cvar = Condvar::new();
        let diags = Mutex::new(HashMap::<String, Vec<Value>>::new());

        let res = wait_push_diagnostics(
            &alive,
            &gen_map,
            &cvar,
            &diags,
            "file:///repo/a.ts",
            0,
            true,
            false,
            Duration::from_millis(30),
        );
        assert!(res.is_err(), "no publish must fail instead of returning false-green []");
        assert!(res.unwrap_err().contains("publishDiagnostics"));
    }

    #[test]
    fn push_diag_stale_green_cache_after_edit_never_returns_false_green() {
        let alive = AtomicBool::new(true);
        let uri = "file:///repo/a.ts";
        let gen_map = Mutex::new(HashMap::from([(uri.to_string(), 1u64)]));
        let cvar = Condvar::new();
        let diags = Mutex::new(HashMap::from([(uri.to_string(), vec![])]));

        // File previously had cached green [], now changed=true, server fails to publish gen 2
        let res = wait_push_diagnostics(
            &alive,
            &gen_map,
            &cvar,
            &diags,
            uri,
            1,
            true,
            true,
            Duration::from_millis(30),
        );
        assert!(res.is_err(), "edited file without generation advance must not return stale green cache");
    }

    #[test]
    fn push_diag_fresh_empty_publish_and_unchanged_fast_path_succeed() {
        let alive = Arc::new(AtomicBool::new(true));
        let uri = "file:///repo/a.ts";
        let gen_map = Arc::new(Mutex::new(HashMap::from([(uri.to_string(), 1u64)])));
        let cvar = Arc::new(Condvar::new());
        let diags = Arc::new(Mutex::new(HashMap::from([(
            uri.to_string(),
            vec![json!({ "severity": 1, "message": "old error" })],
        )])));

        // Fast path: unchanged + had_cached returns cached immediately
        let cached = wait_push_diagnostics(
            &alive,
            &gen_map,
            &cvar,
            &diags,
            uri,
            1,
            false,
            true,
            Duration::from_millis(10),
        )
        .expect("unchanged cached file should use fast path");
        assert_eq!(cached.len(), 1);

        // Fresh publish with [] advancing generation 1 -> 2 must return Ok([])
        let gen_bg = Arc::clone(&gen_map);
        let diags_bg = Arc::clone(&diags);
        let cvar_bg = Arc::clone(&cvar);
        let uri_bg = uri.to_string();
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(15));
            diags_bg.lock().unwrap().insert(uri_bg.clone(), vec![]);
            gen_bg.lock().unwrap().insert(uri_bg, 2);
            cvar_bg.notify_all();
        });

        let fresh = wait_push_diagnostics(
            &alive,
            &gen_map,
            &cvar,
            &diags,
            uri,
            1,
            true,
            true,
            Duration::from_millis(300),
        )
        .expect("fresh publish with empty diagnostics must succeed");
        handle.join().unwrap();
        assert!(fresh.is_empty());
    }

    #[test]
    fn uri_roundtrips_vietnamese_utf8_and_percent_encoded_tanstack_dollar_routes() {
        let vn_path = Path::new("/repo/frontend/Đơn Hàng/ChiTiết #1/index.tsx");
        let uri = path_to_uri(vn_path);
        assert!(uri.contains("Đơn%20Hàng"), "Vietnamese UTF-8 must remain valid UTF-8, not Latin-1 mojibake: {uri}");
        assert_eq!(uri_to_path(&uri), vn_path);

        // Percent-encoded `$id` (%24id) emitted by tsgo/tsserver must canonicalize to exact same key as raw `$id`
        let local_route = Path::new("/repo/frontend/bizdoc/src/routes/_app/sale/sale-order/$id/detail/index.tsx");
        let server_encoded = "file:///repo/frontend/bizdoc/src/routes/_app/sale/sale-order/%24id/detail/index.tsx";
        assert_eq!(canonicalize_lsp_uri(server_encoded), path_to_uri(local_route));

        // Single-pass decoding must NOT double-decode `%2520` into space
        let literal_pct_path = Path::new("/repo/a%20literal.ts");
        assert_eq!(uri_to_path(&path_to_uri(literal_pct_path)), literal_pct_path);
    }

    #[test]
    fn lsp_cli_splits_comma_separated_file_arguments_preserving_literal_existing_files() {
        // Bất biến INV-100X-LSP-01: `cogain-lsp check f1.cs,f2.cs` (mẫu subagent gọi đồng dạng `verify --files`)
        // bắt buộc tách sạch danh sách tệp nhưng vẫn giữ nguyên tên tệp thật có dấu phẩy trên đĩa.
        let tmp = std::env::temp_dir().join(format!("cogain-lsp-args-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let literal_comma = "weird,name.cs";
        fs::write(tmp.join(literal_comma), "class Weird {}\n").unwrap();

        let expanded = expand_cli_file_args(
            &tmp,
            &[
                "backend/src/Services/HR/A.cs,backend/src/Services/HR/B.cs".to_string(),
                literal_comma.to_string(),
                "frontend/hrm/src/x.tsx, frontend/hrm/src/y.tsx".to_string(),
            ],
        );
        let _ = fs::remove_dir_all(&tmp);
        assert_eq!(
            expanded,
            vec![
                "backend/src/Services/HR/A.cs",
                "backend/src/Services/HR/B.cs",
                "weird,name.cs",
                "frontend/hrm/src/x.tsx",
                "frontend/hrm/src/y.tsx",
            ]
        );

        // INV-10 Zero Silent Pass property checks:
        let root_p = Path::new("/repo/workspace");
        let req = vec!["a.cs".to_string(), "b.cs".to_string()];
        assert!(verify_lsp_cli_check_coverage(root_p, &req, &json!({})).is_err());
        assert!(verify_lsp_cli_check_coverage(root_p, &req, &json!({"ok": true, "checked": 0, "cleanFiles": []})).is_err());
        assert!(
            verify_lsp_cli_check_coverage(root_p, &req, &json!({"ok": true, "checked": 1, "cleanFiles": ["a.cs"]})).is_err(),
            "INV-10: partial coverage (1 of 2 files) must NEVER silently pass!"
        );
        assert!(
            verify_lsp_cli_check_coverage(
                root_p,
                &req,
                &json!({"ok": true, "warming": true, "checked": 2, "cleanFiles": ["a.cs", "b.cs"]})
            )
            .is_err(),
            "INV-10: warming=true must NEVER pass!"
        );
        assert!(
            verify_lsp_cli_check_coverage(
                root_p,
                &req,
                &json!({"ok": true, "warming": false, "checked": 2, "cleanFiles": ["a.cs", "b.cs"], "errors": []})
            )
            .is_ok()
        );
    }

    #[test]
    fn ts_unused_enforced_follows_tsconfig_extends_chain() {
        let tmp = std::env::temp_dir().join(format!("cogain-tsconfig-extends-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("frontend/hrm/src")).unwrap();
        // Base config enforces noUnusedLocals=true; child extends base without repeating the flag.
        fs::write(
            tmp.join("frontend/tsconfig.base.json"),
            r#"{ "compilerOptions": { "noUnusedLocals": true, "noUnusedParameters": false } }"#,
        )
        .unwrap();
        fs::write(
            tmp.join("frontend/hrm/tsconfig.app.json"),
            r#"{ "extends": "../tsconfig.base.json", "compilerOptions": { "strict": true } }"#,
        )
        .unwrap();
        let file = tmp.join("frontend/hrm/src/demo.ts");
        fs::write(&file, "export const x = 1;\n").unwrap();

        assert!(
            ts_unused_enforced(&tmp, &file),
            "noUnusedLocals inherited via extends must return true"
        );

        // Child explicit override=false wins over base=true
        fs::write(
            tmp.join("frontend/hrm/tsconfig.app.json"),
            r#"{ "extends": "../tsconfig.base.json", "compilerOptions": { "noUnusedLocals": false, "noUnusedParameters": false } }"#,
        )
        .unwrap();
        assert!(
            !ts_unused_enforced(&tmp, &file),
            "explicit child override=false must override base=true"
        );
        let _ = fs::remove_dir_all(&tmp);
    }
}

mod bson;
mod designer;
mod project;

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use designer::{xaml_project_relative_path, DesignerSession, RenderResult};
use project::ProjectInfo;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 2 && args[1] == "open" {
        if args.len() < 3 {
            project::show_cli_error("Использование: avalonia-preview-lsp open <файл.axaml>");
            std::process::exit(2);
        }
        std::process::exit(run_open(&args[2], None, true));
    }
    if args.len() >= 3 && args[1] == "render" {
        let out = args.get(3).map(|s| s.as_str());
        std::process::exit(run_open(&args[2], out, false));
    }
    std::process::exit(run_lsp());
}

fn run_open(xaml_path: &str, explicit_out: Option<&str>, open_in_zed: bool) -> i32 {
    match run_open_inner(xaml_path, explicit_out, open_in_zed) {
        Ok(()) => 0,
        Err(e) => {
            project::log(&format!("CLI error: {e}"));
            project::show_cli_error(&e);
            1
        }
    }
}

fn run_open_inner(
    xaml_path: &str,
    explicit_out: Option<&str>,
    open_in_zed: bool,
) -> Result<(), String> {
    let full = PathBuf::from(xaml_path);
    let full = project::normalize_path(fs::canonicalize(&full).unwrap_or(full));
    if !full.is_file() {
        return Err(format!("Файл не найден: {}", full.display()));
    }
    let ext = full
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "axaml" | "xaml") {
        return Err("Команда Avalonia Preview работает только для .axaml/.xaml файлов.".to_string());
    }
    project::log(&format!("CLI open: {}", full.display()));
    let info = project::resolve_project(&full)?;
    project::ensure_built(&info)?;
    let mut session = DesignerSession::start(info.clone())?;
    let rel = xaml_project_relative_path(&info, &full);
    let xaml = fs::read_to_string(&full).map_err(|e| format!("Не удалось прочитать XAML: {e}"))?;
    let result = session.update_xaml(&xaml, &rel);
    if let Some(err) = &result.error {
        let text = err.replace('\r', "");
        let lines: Vec<&str> = text.lines().take(6).collect();
        return Err(lines.join("\n"));
    }
    let png = result
        .png
        .ok_or_else(|| "Avalonia previewer не вернул кадр.".to_string())?;
    let png_path = if let Some(out) = explicit_out {
        PathBuf::from(out)
    } else {
        project::preview_png_path(&full)?
    };
    if let Some(parent) = png_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Не удалось создать {}: {e}", parent.display()))?;
    }
    fs::write(&png_path, &png)
        .map_err(|e| format!("Не удалось записать {}: {e}", png_path.display()))?;
    project::log(&format!(
        "CLI saved preview: {} ({}x{})",
        png_path.display(),
        result.width,
        result.height
    ));
    if open_in_zed {
        project::open_in_zed(&png_path)?;
    }
    Ok(())
}

// ------------------------- LSP server -------------------------

struct DocRequest {
    uri: String,
    path: PathBuf,
    text: String,
}

enum EngineMsg {
    Doc(DocRequest),
    Shutdown,
}

type SharedStdout = Arc<Mutex<io::Stdout>>;

fn send_json<T: serde::Serialize>(stdout: &SharedStdout, value: &T) {
    let Ok(json) = serde_json::to_string(value) else {
        return;
    };
    let bytes = json.as_bytes();
    let header = format!("Content-Length: {}\r\n\r\n", bytes.len());
    let mut out = stdout.lock().unwrap();
    let _ = out.write_all(header.as_bytes());
    let _ = out.write_all(bytes);
    let _ = out.flush();
}

fn publish_diagnostics(
    stdout: &SharedStdout,
    uri: &str,
    line: Option<i32>,
    column: Option<i32>,
    message: Option<&str>,
) {
    let diagnostics: Vec<Value> = match message {
        None => Vec::new(),
        Some(msg) => {
            let l = line.map(|v| (v - 1).max(0)).unwrap_or(0);
            let c = column.map(|v| (v - 1).max(0)).unwrap_or(0);
            vec![json!({
                "range": {
                    "start": { "line": l, "character": c },
                    "end": { "line": l, "character": c + 200 }
                },
                "severity": 1,
                "source": "Avalonia Preview",
                "message": msg
            })]
        }
    };
    send_json(
        stdout,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": { "uri": uri, "diagnostics": diagnostics }
        }),
    );
}

fn render_doc(
    req: &DocRequest,
    session: &mut Option<DesignerSession>,
    stdout: &SharedStdout,
) {
    let path = &req.path;
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "axaml" | "xaml") {
        return;
    }
    project::log(&format!("Doc changed: {}", path.display()));

    let info = match project::resolve_project(path) {
        Ok(i) => i,
        Err(e) => {
            project::log(&format!("ResolveProject failed: {e}"));
            publish_diagnostics(stdout, &req.uri, None, None, Some(&e));
            return;
        }
    };
    if let Err(e) = project::ensure_built(&info) {
        project::log(&format!("Build failed: {e}"));
        publish_diagnostics(stdout, &req.uri, None, None, Some(&e));
        return;
    }

    let need_new = match session.as_mut() {
        Some(s) => !s.matches(&info) || !s.is_alive(),
        None => true,
    };
    if need_new {
        *session = None;
        match DesignerSession::start(info.clone()) {
            Ok(s) => *session = Some(s),
            Err(e) => {
                project::log(&format!("Start session failed: {e}"));
                publish_diagnostics(stdout, &req.uri, None, None, Some(&e));
                return;
            }
        }
    }

    let rel = xaml_project_relative_path(&info, path);
    let result: RenderResult = session.as_mut().unwrap().update_xaml(&req.text, &rel);
    if let Some(err) = &result.error {
        project::log(&format!("Render error: {}", err.lines().next().unwrap_or("")));
        publish_diagnostics(stdout, &req.uri, result.error_line, result.error_column, Some(err));
        return;
    }
    match &result.png {
        Some(png) => match project::preview_png_path(path) {
            Ok(png_path) => match fs::write(&png_path, png) {
                Ok(()) => {
                    project::log(&format!(
                        "Saved preview: {} ({}x{})",
                        png_path.display(),
                        result.width,
                        result.height
                    ));
                    publish_diagnostics(stdout, &req.uri, None, None, None);
                }
                Err(e) => {
                    let msg = format!("Не удалось сохранить PNG предпросмотра: {e}");
                    project::log(&msg);
                    publish_diagnostics(stdout, &req.uri, None, None, Some(&msg));
                }
            },
            Err(e) => publish_diagnostics(stdout, &req.uri, None, None, Some(&e)),
        },
        None => publish_diagnostics(
            stdout,
            &req.uri,
            None,
            None,
            Some("Avalonia previewer не вернул кадр."),
        ),
    }
}

fn worker_loop(rx: Receiver<EngineMsg>, stdout: SharedStdout) {
    let mut session: Option<DesignerSession> = None;
    loop {
        let mut req = match rx.recv() {
            Ok(EngineMsg::Doc(d)) => d,
            Ok(EngineMsg::Shutdown) | Err(_) => break,
        };
        let mut shutdown = false;
        loop {
            match rx.recv_timeout(Duration::from_millis(300)) {
                Ok(EngineMsg::Doc(d)) => req = d,
                Ok(EngineMsg::Shutdown) => {
                    shutdown = true;
                    break;
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    shutdown = true;
                    break;
                }
            }
        }
        if shutdown {
            break;
        }
        render_doc(&req, &mut session, &stdout);
    }
    // Dropping session kills the Avalonia designer HostApp process.
    drop(session);
}

fn read_line<R: BufRead>(reader: &mut R) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let n = reader.read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    while matches!(buf.last(), Some(b'\n') | Some(b'\r')) {
        buf.pop();
    }
    Ok(Some(String::from_utf8_lossy(&buf).to_string()))
}

fn read_lsp_message<R: BufRead>(reader: &mut R) -> Option<String> {
    let mut content_length: Option<usize> = None;
    loop {
        let line = read_line(reader).ok()??;
        if line.is_empty() {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("content-length:") {
            content_length = rest.trim().parse::<usize>().ok();
        }
    }
    let len = content_length?;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn uri_to_path(uri: &str) -> PathBuf {
    if let Some(rest) = uri.strip_prefix("file://") {
        let decoded = percent_decode(rest);
        // file:///D:/path -> /D:/path -> D:/path on Windows
        #[cfg(windows)]
        {
            let s = decoded.trim_start_matches('/');
            return PathBuf::from(s.replace('/', "\\"));
        }
        #[cfg(not(windows))]
        {
            return PathBuf::from(decoded);
        }
    }
    PathBuf::from(uri)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn run_lsp() -> i32 {
    project::log("LSP starting (Rust)");
    let stdout: SharedStdout = Arc::new(Mutex::new(io::stdout()));
    let (tx, rx): (Sender<EngineMsg>, Receiver<EngineMsg>) = mpsc::channel();
    let worker_stdout = stdout.clone();
    let worker = thread::spawn(move || worker_loop(rx, worker_stdout));

    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut docs: HashMap<String, (PathBuf, String)> = HashMap::new();

    while let Some(msg) = read_lsp_message(&mut reader) {
        let root: Value = match serde_json::from_str(&msg) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let method = root.get("method").and_then(Value::as_str).unwrap_or("");
        let id = root.get("id").cloned();
        let params = root.get("params");

        match method {
            "initialize" => {
                if let Some(id) = id {
                    send_json(
                        &stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "capabilities": {
                                    "textDocumentSync": {
                                        "openClose": true,
                                        "change": 1,
                                        "save": { "includeText": true }
                                    }
                                },
                                "serverInfo": { "name": "Avalonia Preview", "version": "0.2.5" }
                            }
                        }),
                    );
                }
            }
            "shutdown" => {
                if let Some(id) = id {
                    send_json(
                        &stdout,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": Value::Null }),
                    );
                }
            }
            "exit" => break,
            "textDocument/didOpen" => {
                if let Some(td) = params.and_then(|p| p.get("textDocument")) {
                    let uri = td.get("uri").and_then(Value::as_str).unwrap_or("").to_string();
                    let text = td.get("text").and_then(Value::as_str).unwrap_or("").to_string();
                    let path = uri_to_path(&uri);
                    docs.insert(uri.clone(), (path.clone(), text.clone()));
                    let _ = tx.send(EngineMsg::Doc(DocRequest { uri, path, text }));
                }
            }
            "textDocument/didChange" => {
                if let Some(p) = params {
                    if let Some(uri) = p
                        .get("textDocument")
                        .and_then(|t| t.get("uri"))
                        .and_then(Value::as_str)
                    {
                        let mut text = docs.get(uri).map(|d| d.1.clone()).unwrap_or_default();
                        if let Some(changes) = p.get("contentChanges").and_then(Value::as_array) {
                            for ch in changes {
                                if let Some(t) = ch.get("text").and_then(Value::as_str) {
                                    text = t.to_string();
                                }
                            }
                        }
                        let path = docs
                            .get(uri)
                            .map(|d| d.0.clone())
                            .unwrap_or_else(|| uri_to_path(uri));
                        docs.insert(uri.to_string(), (path.clone(), text.clone()));
                        let _ = tx.send(EngineMsg::Doc(DocRequest {
                            uri: uri.to_string(),
                            path,
                            text,
                        }));
                    }
                }
            }
            "textDocument/didSave" => {
                if let Some(p) = params {
                    if let Some(uri) = p
                        .get("textDocument")
                        .and_then(|t| t.get("uri"))
                        .and_then(Value::as_str)
                    {
                        let mut entry = docs.get(uri).cloned();
                        if let Some(t) = p.get("text").and_then(Value::as_str) {
                            if let Some((path, text)) = entry.as_mut() {
                                *text = t.to_string();
                                let _ = tx.send(EngineMsg::Doc(DocRequest {
                                    uri: uri.to_string(),
                                    path: path.clone(),
                                    text: text.clone(),
                                }));
                            } else {
                                let path = uri_to_path(uri);
                                let text = t.to_string();
                                docs.insert(uri.to_string(), (path.clone(), text.clone()));
                                let _ = tx.send(EngineMsg::Doc(DocRequest {
                                    uri: uri.to_string(),
                                    path,
                                    text,
                                }));
                            }
                        } else if let Some((path, text)) = entry.take() {
                            let _ = tx.send(EngineMsg::Doc(DocRequest {
                                uri: uri.to_string(),
                                path,
                                text,
                            }));
                        }
                    }
                }
            }
            "textDocument/didClose" => {
                if let Some(uri) = params
                    .and_then(|p| p.get("textDocument"))
                    .and_then(|t| t.get("uri"))
                    .and_then(Value::as_str)
                {
                    docs.remove(uri);
                }
            }
            _ => {
                if let Some(id) = id {
                    let mut result = Value::Null;
                    if method == "workspace/configuration" {
                        if let Some(items) = params
                            .and_then(|p| p.get("items"))
                            .and_then(Value::as_array)
                        {
                            result = Value::Array(vec![Value::Null; items.len()]);
                        }
                    }
                    send_json(
                        &stdout,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    );
                }
            }
        }
    }

    let _ = tx.send(EngineMsg::Shutdown);
    drop(tx);
    let _ = worker.join();
    project::log("LSP exiting");
    0
}

#[allow(dead_code)]
fn _unused(_: &Path) {}




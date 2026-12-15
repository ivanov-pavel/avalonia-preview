use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::bson::{self, Bson, PValue};
use crate::project::{self, ProjectInfo};

const GUID_UPDATE_XAML: [u8; 16] = [
    0x2E, 0x9A, 0xEC, 0x9A, 0x15, 0x63, 0x66, 0x40, 0xB4, 0xBA, 0xE9, 0xA9, 0xEF, 0xD0, 0xF8, 0xCC,
];
const GUID_UPDATE_XAML_RESULT: [u8; 16] = [
    0x93, 0x00, 0xA7, 0xB7, 0x5D, 0x0C, 0xFD, 0x47, 0x92, 0x61, 0x22, 0x08, 0x6D, 0x43, 0xA2, 0xE2,
];
const GUID_START_SESSION: [u8; 16] = [
    0xCF, 0x87, 0x48, 0x85, 0x94, 0x26, 0xB6, 0x4E, 0xB4, 0x99, 0x74, 0x61, 0xB6, 0xFB, 0x96, 0xC7,
];
const GUID_REQUEST_VIEWPORT_RESIZE: [u8; 16] = [
    0xD8, 0xB3, 0x47, 0x9B, 0xDF, 0x61, 0x38, 0x4C, 0xAC, 0xD4, 0x8C, 0x1B, 0xB7, 0x25, 0x54, 0xAC,
];
const GUID_CLIENT_SUPPORTED_FORMATS: [u8; 16] = [
    0x25, 0x10, 0x48, 0x63, 0x16, 0x70, 0xFE, 0x43, 0xBA, 0xDC, 0xF2, 0xFD, 0x0F, 0x88, 0x60, 0x9E,
];
const GUID_CLIENT_RENDER_INFO: [u8; 16] = [
    0xD3, 0x25, 0x3C, 0x7A, 0x52, 0x36, 0x8D, 0x43, 0x8E, 0xF1, 0x86, 0xE9, 0x42, 0xCC, 0x96, 0xC0,
];
const GUID_FRAME_RECEIVED: [u8; 16] = [
    0x8A, 0x4F, 0x01, 0x68, 0x9D, 0x28, 0x51, 0x48, 0x8D, 0x34, 0x53, 0x67, 0xED, 0xA7, 0xF8, 0x27,
];
const GUID_FRAME: [u8; 16] = [
    0xEE, 0x13, 0x83, 0xF5, 0x69, 0xFE, 0x36, 0x45, 0x81, 0x9D, 0xF5, 0x2E, 0xDF, 0x20, 0x1A, 0x0E,
];
const GUID_MEASURE_VIEWPORT: [u8; 16] = [
    0x10, 0x53, 0x3C, 0x6E, 0xB1, 0xE2, 0x3D, 0x4C, 0x86, 0x88, 0x01, 0x18, 0x3A, 0xA4, 0x8C, 0x5B,
];
const GUID_CLIENT_VIEWPORT_ALLOCATED: [u8; 16] = [
    0xE6, 0x8D, 0x7A, 0xBD, 0xB8, 0x3D, 0x13, 0x4A, 0x85, 0x83, 0xD6, 0xD4, 0xAB, 0x18, 0x9A, 0x31,
];

#[derive(Clone, Debug)]
pub struct RenderResult {
    pub png: Option<Vec<u8>>,
    pub width: i32,
    pub height: i32,
    pub error: Option<String>,
    pub error_line: Option<i32>,
    pub error_column: Option<i32>,
}

impl RenderResult {
    fn error(message: impl Into<String>) -> Self {
        Self {
            png: None,
            width: 0,
            height: 0,
            error: Some(message.into()),
            error_line: None,
            error_column: None,
        }
    }
}

struct Shared {
    writer: Arc<Mutex<TcpStream>>,
    pending: Arc<Mutex<Option<Sender<RenderResult>>>>,
}

pub struct DesignerSession {
    project: ProjectInfo,
    writer: Arc<Mutex<TcpStream>>,
    pending: Arc<Mutex<Option<Sender<RenderResult>>>>,
    child: Child,
    reader: Option<JoinHandle<()>>,
}

fn send_packet(stream: &mut TcpStream, guid: &[u8; 16], payload: &[u8]) -> io::Result<()> {
    let mut packet = Vec::with_capacity(20 + payload.len());
    packet.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    packet.extend_from_slice(guid);
    packet.extend_from_slice(payload);
    stream.write_all(&packet)?;
    stream.flush()
}

fn send_message(writer: &Arc<Mutex<TcpStream>>, guid: &[u8; 16], payload: &[u8]) -> io::Result<()> {
    let mut stream = writer.lock().unwrap();
    send_packet(&mut stream, guid, payload)
}

fn read_exact(stream: &mut TcpStream, buf: &mut [u8]) -> io::Result<()> {
    let mut read = 0usize;
    while read < buf.len() {
        match stream.read(&mut buf[read..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "connection closed",
                ))
            }
            Ok(n) => read += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn complete_pending(
    pending: &Arc<Mutex<Option<Sender<RenderResult>>>>,
    result: RenderResult,
) {
    let sender = pending.lock().unwrap().take();
    if let Some(tx) = sender {
        let _ = tx.send(result);
    }
}

fn parse_update_error(doc: &PValue) -> RenderResult {
    let error = doc
        .get("Error")
        .and_then(|v| v.as_str())
        .unwrap_or("XAML error")
        .to_string();
    let mut line = None;
    let mut col = None;
    if let Some(ex) = doc.get("Exception").and_then(|v| v.as_doc()) {
        if let Some(l) = ex.get("LineNumber").and_then(|v| v.as_i32()) {
            if l > 0 {
                line = Some(l);
            }
        }
        if let Some(c) = ex.get("LinePosition").and_then(|v| v.as_i32()) {
            if c > 0 {
                col = Some(c);
            }
        }
    }
    RenderResult {
        png: None,
        width: 0,
        height: 0,
        error: Some(error),
        error_line: line,
        error_column: col,
    }
}

fn handle_frame(doc: &PValue, shared: &Shared) -> RenderResult {
    let seq = doc
        .get("SequenceId")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let _ = send_message(
        &shared.writer,
        &GUID_FRAME_RECEIVED,
        &bson::doc(vec![("SequenceId", Bson::Int64(seq))]),
    );
    let format = doc
        .get("Format")
        .and_then(|v| v.as_i32())
        .unwrap_or(1);
    let width = doc.get("Width").and_then(|v| v.as_i32()).unwrap_or(0);
    let height = doc.get("Height").and_then(|v| v.as_i32()).unwrap_or(0);
    let stride = doc.get("Stride").and_then(|v| v.as_i32()).unwrap_or(0);
    let data = doc
        .get("Data")
        .and_then(|v| v.as_binary())
        .unwrap_or(&[]);
    match encode_png(format, width, height, stride, data) {
        Ok(png) => RenderResult {
            png: Some(png),
            width,
            height,
            error: None,
            error_line: None,
            error_column: None,
        },
        Err(e) => RenderResult::error(format!("PNG encode error: {e}")),
    }
}

fn reader_loop(mut stream: TcpStream, shared: Shared) {
    loop {
        let mut header = [0u8; 20];
        if read_exact(&mut stream, &mut header).is_err() {
            break;
        }
        let len = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
        if len > 200 * 1024 * 1024 {
            project::log(&format!("Invalid incoming BSON length {len}"));
            break;
        }
        let mut payload = vec![0u8; len];
        if read_exact(&mut stream, &mut payload).is_err() {
            break;
        }
        let guid = &header[4..20];
        let doc = match bson::decode_doc(&payload) {
            Ok(d) => PValue::Doc(d),
            Err(e) => {
                project::log(&format!("BSON decode error: {e}"));
                continue;
            }
        };
        if guid == GUID_START_SESSION {
            project::log("StartDesignerSession");
        } else if guid == GUID_REQUEST_VIEWPORT_RESIZE {
            let w = doc.get("Width").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let h = doc.get("Height").and_then(|v| v.as_f64()).unwrap_or(0.0);
            project::log(&format!("RequestViewportResize {w}x{h}"));
        } else if guid == GUID_UPDATE_XAML_RESULT {
            let err = doc.get("Error").and_then(|v| v.as_str()).unwrap_or("");
            if !err.is_empty() {
                let result = parse_update_error(&doc);
                project::log(&format!(
                    "UpdateXamlResult error: {}",
                    err.lines().next().unwrap_or("")
                ));
                complete_pending(&shared.pending, result);
            } else {
                project::log("UpdateXamlResult: OK");
            }
        } else if guid == GUID_FRAME {
            let w = doc.get("Width").and_then(|v| v.as_i32()).unwrap_or(0);
            let h = doc.get("Height").and_then(|v| v.as_i32()).unwrap_or(0);
            let fmt = doc.get("Format").and_then(|v| v.as_i32()).unwrap_or(0);
            project::log(&format!("Frame {w}x{h} fmt={fmt}"));
            let result = handle_frame(&doc, &shared);
            complete_pending(&shared.pending, result);
        } else if guid == GUID_MEASURE_VIEWPORT {
            // ignore
        } else if guid == GUID_CLIENT_VIEWPORT_ALLOCATED {
            // ignore
        } else {
            let mut known = Vec::new();
            for b in guid {
                known.push(format!("{b:02X}"));
            }
            project::log(&format!("Unknown message guid {}", known.join("")));
        }
    }
    project::log("HostApp connection closed");
    complete_pending(
        &shared.pending,
        RenderResult::error("Соединение с Avalonia previewer закрыто."),
    );
}

fn log_reader<R: Read + Send + 'static>(mut reader: R, prefix: &'static str) {
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut pending = Vec::new();
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    pending.extend_from_slice(&buf[..n]);
                    while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
                        let line = String::from_utf8_lossy(&pending[..pos]).trim().to_string();
                        if !line.is_empty() {
                            project::log(&format!("[{prefix}] {line}"));
                        }
                        pending.drain(..=pos);
                    }
                }
                Err(_) => break,
            }
        }
    });
}

impl DesignerSession {
    pub fn start(project: ProjectInfo) -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Не удалось открыть TCP-порт: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| e.to_string())?
            .port();

        let (tx, rx) = mpsc::channel::<TcpStream>();
        thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let _ = tx.send(stream);
            }
        });

        let host_tfm = project.host_runtime_tfm.clone();
        let (runtime_tfm, framework_version) = if host_tfm.starts_with("net8") {
            ("net8.0", "8.0.0")
        } else {
            ("net10.0", "10.0.0")
        };
        let runtime_config = project::log_dir().join(format!("hostapp-{runtime_tfm}.runtimeconfig.json"));
        let runtime_json = format!(
            "{{\"runtimeOptions\":{{\"tfm\":\"{runtime_tfm}\",\"framework\":{{\"name\":\"Microsoft.NETCore.App\",\"version\":\"{framework_version}\"}}}}}}"
        );
        fs::write(&runtime_config, runtime_json)
            .map_err(|e| format!("Не удалось записать runtimeconfig: {e}"))?;

        let target_dir = project
            .target_path
            .parent()
            .ok_or_else(|| "Не удалось определить каталог сборки проекта.".to_string())?;
        let stem = project
            .target_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("App");
        let deps_file = target_dir.join(format!("{stem}.deps.json"));
        let session_id = format!("{:?}", std::time::SystemTime::now());

        let args = vec![
            "exec".to_string(),
            "--runtimeconfig".to_string(),
            runtime_config.to_string_lossy().to_string(),
            "--depsfile".to_string(),
            deps_file.to_string_lossy().to_string(),
            project.host_app_dll.to_string_lossy().to_string(),
            "--transport".to_string(),
            format!("tcp-bson://127.0.0.1:{port}/"),
            "--session-id".to_string(),
            session_id,
            "--method".to_string(),
            "avalonia-remote".to_string(),
            project.target_path.to_string_lossy().to_string(),
        ];
        project::log(&format!("Starting HostApp: dotnet {}", args.join(" ")));

        let mut cmd = Command::new("dotnet");
        cmd.args(&args)
            .current_dir(target_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Не удалось запустить dotnet exec HostApp: {e}"))?;
        if let Some(out) = child.stdout.take() {
            log_reader(out, "host");
        }
        if let Some(err) = child.stderr.take() {
            log_reader(err, "host:err");
        }

        let stream = rx
            .recv_timeout(Duration::from_secs(20))
            .map_err(|_| "Avalonia.Designer.HostApp не подключился за 20 секунд.".to_string())?;
        let _ = stream.set_nodelay(true);
        let read_stream = stream
            .try_clone()
            .map_err(|e| format!("Не удалось клонировать TCP-поток: {e}"))?;
        let writer = Arc::new(Mutex::new(stream));
        let pending: Arc<Mutex<Option<Sender<RenderResult>>>> = Arc::new(Mutex::new(None));
        let shared = Shared {
            writer: writer.clone(),
            pending: pending.clone(),
        };
        let reader = thread::spawn(move || reader_loop(read_stream, shared));

        // Negotiate pixel format and DPI.
        let formats_doc = bson::doc(vec![(
            "Formats",
            Bson::Array(vec![Bson::Int32(1)]), // Rgba8888
        )]);
        send_message(&writer, &GUID_CLIENT_SUPPORTED_FORMATS, &formats_doc)
            .map_err(|e| format!("Не удалось отправить SupportedPixelFormats: {e}"))?;
        let render_info = bson::doc(vec![
            ("DpiX", Bson::Double(96.0)),
            ("DpiY", Bson::Double(96.0)),
        ]);
        send_message(&writer, &GUID_CLIENT_RENDER_INFO, &render_info)
            .map_err(|e| format!("Не удалось отправить RenderInfo: {e}"))?;

        thread::sleep(Duration::from_millis(150));

        Ok(Self {
            project,
            writer,
            pending,
            child,
            reader: Some(reader),
        })
    }

    pub fn matches(&self, project: &ProjectInfo) -> bool {
        self.project.target_path == project.target_path
            && self.project.host_app_dll == project.host_app_dll
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn update_xaml(&mut self, xaml: &str, relative_path: &str) -> RenderResult {
        if !self.is_alive() {
            return RenderResult::error("Avalonia previewer процесс завершился.");
        }
        let (tx, rx) = mpsc::channel();
        {
            *self.pending.lock().unwrap() = Some(tx);
        }
        let payload = bson::doc(vec![
            ("Xaml", Bson::Str(prepare_xaml(xaml))),
            (
                "AssemblyPath",
                Bson::Str(self.project.target_path.to_string_lossy().to_string()),
            ),
            (
                "XamlFileProjectPath",
                Bson::Str(relative_path.to_string()),
            ),
        ]);
        if let Err(e) = send_message(&self.writer, &GUID_UPDATE_XAML, &payload) {
            return RenderResult::error(format!("Не удалось отправить XAML: {e}"));
        }
        match rx.recv_timeout(Duration::from_secs(20)) {
            Ok(result) => result,
            Err(_) => RenderResult::error("Avalonia previewer не прислал кадр (таймаут)."),
        }
    }
}

/// Avalonia's designer host wraps a non-Window root (e.g. UserControl) in a bare
/// transparent Window, which renders empty for many controls. Wrap visual roots in
/// an explicit Window and hoist namespace declarations / drop x:Class so the view
/// renders standalone at a stable size.
fn prepare_xaml(xaml: &str) -> String {
    let bytes = xaml.as_bytes();
    let mut i = 0usize;
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        i = 3;
    }
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if xaml[i..].starts_with("<?") {
            if let Some(end) = xaml[i..].find("?>") {
                i += end + 2;
                continue;
            }
        }
        if xaml[i..].starts_with("<!--") {
            if let Some(end) = xaml[i..].find("-->") {
                i += end + 3;
                continue;
            }
        }
        break;
    }
    if i >= bytes.len() || bytes[i] != b'<' {
        return xaml.to_string();
    }
    let start = i;
    let mut j = start + 1;
    let name_start = j;
    while j < bytes.len()
        && (bytes[j].is_ascii_alphanumeric()
            || matches!(bytes[j], b'_' | b'-' | b':' | b'.'))
    {
        j += 1;
    }
    if j == name_start {
        return xaml.to_string();
    }
    let tag = &xaml[name_start..j];
    let local = tag.rsplit(':').next().unwrap_or(tag);
    if matches!(local, "Window" | "Application") {
        return xaml.to_string();
    }
    let mut k = j;
    let mut quote: Option<u8> = None;
    while k < bytes.len() {
        let b = bytes[k];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            break;
        }
        k += 1;
    }
    if k >= bytes.len() {
        return xaml.to_string();
    }
    let self_closing = k > start && bytes[k - 1] == b'/';
    let attrs_end = if self_closing { k - 1 } else { k };
    let attrs = &xaml[j..attrs_end];
    let (kept_attrs, mut hoisted_xmlns) = filter_attrs(attrs);
    if matches!(local, "Styles" | "ResourceDictionary") {
        if !hoisted_xmlns.contains("xmlns=") {
            hoisted_xmlns.push_str(" xmlns=\"https://github.com/avaloniaui\"");
        }
        if !hoisted_xmlns.contains("xmlns:x=") {
            hoisted_xmlns.push_str(" xmlns:x=\"http://schemas.microsoft.com/winfx/2006/xaml\"");
        }
        let inner = if self_closing {
            String::new()
        } else {
            match xaml.rfind("</") {
                Some(pos) if pos > k => xaml[k + 1..pos].to_string(),
                _ => return xaml.to_string(),
            }
        };
        let (inner, preview_with) = extract_preview_with(&inner);
        let content = match preview_with {
            Some(preview) if !preview.trim().is_empty() => preview,
            _ => style_gallery().to_string(),
        };
        if local == "Styles" {
            return format!(
                "<Window{hoisted_xmlns} Width=\"800\" Height=\"600\" Background=\"#FFF3F3F3\"><Window.Styles><Styles>{inner}</Styles></Window.Styles>{content}</Window>"
            );
        }
        return format!(
            "<Window{hoisted_xmlns} Width=\"800\" Height=\"600\" Background=\"#FFF3F3F3\"><Window.Resources>{inner}</Window.Resources>{content}</Window>"
        );
    }
    if !hoisted_xmlns.contains("xmlns=") {
        hoisted_xmlns.push_str(" xmlns=\"https://github.com/avaloniaui\"");
    }
    if !hoisted_xmlns.contains("xmlns:x=") {
        hoisted_xmlns.push_str(" xmlns:x=\"http://schemas.microsoft.com/winfx/2006/xaml\"");
    }
    let inner = if self_closing {
        String::new()
    } else {
        match xaml.rfind("</") {
            Some(pos) if pos > k => xaml[k + 1..pos].to_string(),
            _ => return xaml.to_string(),
        }
    };
    if self_closing {
        format!(
            "<Window{hoisted_xmlns} Width=\"800\" Height=\"600\" Background=\"#FFF3F3F3\"><{tag}{kept_attrs} /></Window>"
        )
    } else {
        format!(
            "<Window{hoisted_xmlns} Width=\"800\" Height=\"600\" Background=\"#FFF3F3F3\"><{tag}{kept_attrs}>{inner}</{tag}></Window>"
        )
    }
}

fn extract_preview_with(inner: &str) -> (String, Option<String>) {
    let Some(start) = inner.find("<Design.PreviewWith") else {
        return (inner.to_string(), None);
    };
    let after_start = &inner[start..];
    let Some(open_end_rel) = after_start.find('>') else {
        return (inner.to_string(), None);
    };
    let open_tag = &after_start[..=open_end_rel];
    let self_closing = open_tag.trim_end().ends_with("/>");
    let mut rest = String::with_capacity(inner.len());
    rest.push_str(&inner[..start]);
    if self_closing {
        rest.push_str(&inner[start + open_end_rel + 1..]);
        return (rest, Some(String::new()));
    }
    let content_start = start + open_end_rel + 1;
    let Some(close_rel) = inner[content_start..].find("</Design.PreviewWith>") else {
        return (inner.to_string(), None);
    };
    let content = inner[content_start..content_start + close_rel].to_string();
    let close_end = content_start + close_rel + "</Design.PreviewWith>".len();
    rest.push_str(&inner[close_end..]);
    (rest, Some(content))
}

fn style_gallery() -> &'static str {
    r##"<Border Padding="20">
    <StackPanel Spacing="10">
      <TextBlock Text="Avalonia Preview - style gallery" FontSize="18" FontWeight="SemiBold" Foreground="#FF202020" />
      <StackPanel Orientation="Horizontal" Spacing="10">
        <Button Content="Button" />
        <Button Classes="PushButton" Content="PushButton" />
        <CheckBox Content="CheckBox" />
        <RadioButton Content="RadioButton" GroupName="gallery" IsChecked="True" />
      </StackPanel>
      <TextBox Text="TextBox sample" />
      <ComboBox SelectedIndex="0" HorizontalAlignment="Stretch">
        <ComboBoxItem Content="Item 1" />
        <ComboBoxItem Content="Item 2" />
        <ComboBoxItem Content="Item 3" />
      </ComboBox>
      <ProgressBar Minimum="0" Maximum="100" Value="60" />
      <Slider Minimum="0" Maximum="100" Value="40" />
      <Border BorderBrush="#FF808080" BorderThickness="1" CornerRadius="4" Padding="10">
        <TextBlock Text="Border / style sample" Foreground="#FF202020" />
      </Border>
    </StackPanel>
  </Border>"##
}

fn filter_attrs(attrs: &str) -> (String, String) {
    let bytes = attrs.as_bytes();
    let mut i = 0usize;
    let mut kept = String::new();
    let mut hoisted = String::new();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &attrs[name_start..i];
        let mut j = i;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let mut val = String::new();
        if j < bytes.len() && bytes[j] == b'=' {
            j += 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                let q = bytes[j];
                let vstart = j + 1;
                j += 1;
                while j < bytes.len() && bytes[j] != q {
                    j += 1;
                }
                val = attrs[vstart..j.min(attrs.len())].to_string();
                if j < bytes.len() {
                    j += 1;
                }
            }
        }
        i = j;
        let is_xmlns = name == "xmlns" || name.starts_with("xmlns:");
        let raw = format!(" {}=\"{}\"", name, val);
        if is_xmlns {
            hoisted.push_str(&raw);
        } else if name != "x:Class" {
            kept.push_str(&raw);
        }
    }
    (kept, hoisted)
}

impl Drop for DesignerSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Ok(stream) = self.writer.lock() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn encode_png(format: i32, width: i32, height: i32, stride: i32, data: &[u8]) -> Result<Vec<u8>, String> {
    if width <= 0 || height <= 0 {
        return Err(format!("invalid frame size {width}x{height}"));
    }
    let w = width as usize;
    let h = height as usize;
    let stride = stride.max(0) as usize;
    if stride < w * 4 || data.len() < stride * h {
        return Err(format!(
            "invalid frame buffer: stride={stride} data={} size={w}x{h}",
            data.len()
        ));
    }
    let bgra = format == 2;
    if format != 1 && format != 2 {
        return Err(format!("unsupported pixel format {format}"));
    }
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        let row = y * stride;
        for x in 0..w {
            let i = row + x * 4;
            let c0 = data[i];
            let g = data[i + 1];
            let c2 = data[i + 2];
            let a = data[i + 3];
            let mut r = if bgra { c2 } else { c0 };
            let mut b = if bgra { c0 } else { c2 };
            if a != 0 && a != 255 {
                r = ((r as u32 * 255) / a as u32).min(255) as u8;
                let mut g2 = ((g as u32 * 255) / a as u32).min(255) as u8;
                b = ((b as u32 * 255) / a as u32).min(255) as u8;
                let o = (y * w + x) * 4;
                rgba[o] = r;
                rgba[o + 1] = g2;
                rgba[o + 2] = b;
                rgba[o + 3] = a;
                let _ = &mut g2;
                continue;
            }
            let o = (y * w + x) * 4;
            rgba[o] = r;
            rgba[o + 1] = g;
            rgba[o + 2] = b;
            rgba[o + 3] = a;
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("png header: {e}"))?;
        writer
            .write_image_data(&rgba)
            .map_err(|e| format!("png data: {e}"))?;
    }
    Ok(out)
}

pub fn xaml_project_relative_path(project: &ProjectInfo, xaml_path: &Path) -> String {
    let full = project::normalize_path(
        fs::canonicalize(xaml_path).unwrap_or_else(|_| xaml_path.to_path_buf()),
    );
    let base = project::normalize_path(
        fs::canonicalize(&project.csproj_dir).unwrap_or_else(|_| project.csproj_dir.clone()),
    );
    match full.strip_prefix(&base) {
        Ok(rel) => format!("/{}", rel.to_string_lossy().replace('\\', "/")),
        Err(_) => format!(
            "/{}",
            full.file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "Fake.xaml".to_string())
        ),
    }
}

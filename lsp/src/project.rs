use std::env;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

#[derive(Clone, Debug)]
pub struct ProjectInfo {
    pub csproj: PathBuf,
    pub csproj_dir: PathBuf,
    pub target_path: PathBuf,
    pub target_framework: String,
    pub avalonia_version: String,
    pub host_app_dll: PathBuf,
    pub host_runtime_tfm: String,
}

pub fn log_dir() -> PathBuf {
    let local = env::var_os("LOCALAPPDATA").unwrap_or_default();
    let dir = PathBuf::from(local)
        .join("Zed")
        .join("avalonia-preview");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn log(message: &str) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let line = format!("[{ts}] {message}\n");
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_dir().join("preview.log"))
    {
        let _ = f.write_all(line.as_bytes());
    }
}

pub fn normalize_path(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

pub fn preview_png_path(xaml_path: &Path) -> Result<PathBuf, String> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let full = normalize_path(fs::canonicalize(xaml_path).unwrap_or_else(|_| xaml_path.to_path_buf()));
    let stem = full
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or("preview");
    // Keep previews outside the project: files under gitignored directories such as
    // obj/ are not watched by Zed, and the image tab would not auto-reload.
    let mut hasher = DefaultHasher::new();
    full.to_string_lossy().to_lowercase().hash(&mut hasher);
    let dir = log_dir()
        .join("previews")
        .join(format!("{:016x}", hasher.finish()));
    fs::create_dir_all(&dir).map_err(|e| format!("Не удалось создать {}: {e}", dir.display()))?;
    Ok(dir.join(format!("{stem}.png")))
}

pub fn find_csproj(xaml_path: &Path) -> Option<PathBuf> {
    let mut dir = xaml_path.parent();
    while let Some(d) = dir {
        if let Ok(rd) = fs::read_dir(d) {
            let mut csprojs: Vec<PathBuf> = rd
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.extension()
                        .and_then(OsStr::to_str)
                        .map(|e| e.eq_ignore_ascii_case("csproj"))
                        .unwrap_or(false)
                })
                .collect();
            csprojs.sort();
            if let Some(p) = csprojs.into_iter().next() {
                return Some(p);
            }
        }
        dir = d.parent();
    }
    None
}

struct CmdOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

fn run_with_timeout(
    program: &str,
    args: &[String],
    cwd: &Path,
    timeout: Duration,
) -> Result<CmdOutput, String> {
    let out_file = log_dir().join(format!(
        "cmd-{}-{}.out",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let out_handle = File::create(&out_file).map_err(|e| e.to_string())?;
    let err_handle = out_handle.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_handle))
        .stderr(Stdio::from(err_handle));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Не удалось запустить {program}: {e}"))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if started.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = fs::remove_file(&out_file);
                    return Err(format!("{program} превысил таймаут {} с", timeout.as_secs()));
                }
                thread::sleep(Duration::from_millis(30));
            }
            Err(e) => {
                let _ = fs::remove_file(&out_file);
                return Err(format!("Ошибка ожидания {program}: {e}"));
            }
        }
    };
    let text = fs::read_to_string(&out_file).unwrap_or_default();
    let _ = fs::remove_file(&out_file);
    Ok(CmdOutput {
        success: status.success(),
        stdout: text.clone(),
        stderr: text,
    })
}

fn nuget_root() -> PathBuf {
    let home = env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".nuget").join("packages")
}

fn version_key(v: &str) -> Vec<u64> {
    v.split('-')
        .next()
        .unwrap_or("")
        .split('.')
        .map(|p| p.parse::<u64>().unwrap_or(0))
        .collect()
}

fn newest_avalonia_version(nuget: &Path) -> Option<String> {
    let root = nuget.join("avalonia");
    let rd = fs::read_dir(&root).ok()?;
    let mut versions: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.path().join("tools").is_dir())
        .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
        .collect();
    versions.sort_by(|a, b| version_key(a).cmp(&version_key(b)));
    versions.pop()
}

pub fn resolve_project(xaml_path: &Path) -> Result<ProjectInfo, String> {
    let full = normalize_path(fs::canonicalize(xaml_path).unwrap_or_else(|_| xaml_path.to_path_buf()));
    let csproj = find_csproj(&full)
        .ok_or_else(|| "Не найден .csproj выше файла XAML.".to_string())?;
    let csproj_dir = csproj
        .parent()
        .ok_or_else(|| "Не удалось определить каталог проекта.".to_string())?
        .to_path_buf();

    let args = vec![
        "msbuild".to_string(),
        csproj.to_string_lossy().to_string(),
        "-getProperty:TargetPath".to_string(),
        "-getProperty:TargetFramework".to_string(),
        "-getProperty:AssemblyName".to_string(),
        "-getItem:PackageReference".to_string(),
        "-p:Configuration=Debug".to_string(),
        "-nologo".to_string(),
    ];
    let out = run_with_timeout("dotnet", &args, &csproj_dir, Duration::from_secs(60))?;
    if !out.success {
        return Err(format!(
            "dotnet msbuild завершился с ошибкой: {}",
            out.stderr.lines().take(5).collect::<Vec<_>>().join(" | ")
        ));
    }
    let json: Value = serde_json::from_str(&out.stdout)
        .map_err(|e| format!("Не удалось разобрать вывод msbuild: {e}"))?;

    let mut target_path = json["Properties"]["TargetPath"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let mut tfm = json["Properties"]["TargetFramework"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let mut avalonia_version = String::new();
    if let Some(refs) = json["Items"]["PackageReference"].as_array() {
        for r in refs {
            let id = r["Identity"].as_str().unwrap_or("");
            if id.eq_ignore_ascii_case("Avalonia") {
                avalonia_version = r["Version"].as_str().unwrap_or("").to_string();
                break;
            }
        }
    }
    if tfm.is_empty() {
        tfm = "net10.0".to_string();
    }
    if target_path.is_empty() {
        let asm = json["Properties"]["AssemblyName"]
            .as_str()
            .unwrap_or_else(|| csproj.file_stem().and_then(OsStr::to_str).unwrap_or("App"));
        target_path = csproj_dir
            .join("bin")
            .join("Debug")
            .join(&tfm)
            .join(format!("{asm}.dll"))
            .to_string_lossy()
            .to_string();
    }

    let nuget = nuget_root();
    let avalonia_dir = nuget.join("avalonia");
    if avalonia_version.is_empty() || !avalonia_dir.join(&avalonia_version).is_dir() {
        if let Some(v) = newest_avalonia_version(&nuget) {
            avalonia_version = v;
        }
    }
    if avalonia_version.is_empty() {
        return Err(
            "Не найдена установленная версия пакета Avalonia в ~/.nuget/packages.".to_string(),
        );
    }

    let major: u32 = tfm
        .strip_prefix("net")
        .and_then(|s| s.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok())
        .unwrap_or(10);
    let candidates: Vec<String> = if major >= 10 {
        vec!["net10.0".into(), "net8.0".into(), "netstandard2.0".into()]
    } else {
        vec!["net8.0".into(), "netstandard2.0".into(), "net10.0".into()]
    };
    let tools_root = avalonia_dir.join(&avalonia_version).join("tools");
    let mut host_app = None;
    let mut host_tfm = String::new();
    for cand in &candidates {
        let dll = tools_root
            .join(cand)
            .join("designer")
            .join("Avalonia.Designer.HostApp.dll");
        if dll.is_file() {
            host_app = Some(dll);
            host_tfm = cand.clone();
            break;
        }
    }
    let host_app_dll = host_app.ok_or_else(|| {
        format!(
            "Не найден Avalonia.Designer.HostApp.dll для Avalonia {avalonia_version} в {}",
            tools_root.display()
        )
    })?;

    let info = ProjectInfo {
        csproj,
        csproj_dir,
        target_path: PathBuf::from(target_path),
        target_framework: tfm,
        avalonia_version,
        host_app_dll,
        host_runtime_tfm: host_tfm,
    };
    log(&format!(
        "Resolved project: csproj={} target={} avalonia={} host={}",
        info.csproj.display(),
        info.target_path.display(),
        info.avalonia_version,
        info.host_app_dll.display()
    ));
    Ok(info)
}

pub fn ensure_built(info: &ProjectInfo) -> Result<(), String> {
    let target_dir = info.target_path.parent().unwrap_or(Path::new("."));
    let deps = target_dir.join(format!(
        "{}.deps.json",
        info.target_path
            .file_stem()
            .and_then(OsStr::to_str)
            .unwrap_or("App")
    ));
    let mut needs_build = !info.target_path.is_file() || !deps.is_file();
    if !needs_build {
        let target_time = fs::metadata(&info.target_path)
            .and_then(|m| m.modified())
            .ok();
        if let Some(target_time) = target_time {
            let mut newest = target_time;
            let mut stack = vec![info.csproj_dir.clone()];
            while let Some(dir) = stack.pop() {
                let Ok(rd) = fs::read_dir(&dir) else { continue };
                for entry in rd.filter_map(|e| e.ok()) {
                    let path = entry.path();
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if path.is_dir() {
                        if name.eq_ignore_ascii_case("bin")
                            || name.eq_ignore_ascii_case("obj")
                            || name.eq_ignore_ascii_case(".git")
                        {
                            continue;
                        }
                        stack.push(path);
                    } else if let Some(ext) = path.extension().and_then(OsStr::to_str) {
                        let ext = ext.to_ascii_lowercase();
                        if matches!(ext.as_str(), "cs" | "csproj" | "props" | "targets") {
                            if let Ok(m) = fs::metadata(&path).and_then(|m| m.modified()) {
                                if m > newest {
                                    newest = m;
                                }
                            }
                        }
                    }
                }
            }
            needs_build = newest > target_time;
        }
    }
    if needs_build {
        log(&format!("Building {}", info.csproj.display()));
        let args = vec![
            "build".to_string(),
            info.csproj.to_string_lossy().to_string(),
            "-c".to_string(),
            "Debug".to_string(),
            "--nologo".to_string(),
            "-v:q".to_string(),
        ];
        let out = run_with_timeout("dotnet", &args, &info.csproj_dir, Duration::from_secs(180))?;
        if !out.success {
            let tail: Vec<&str> = out.stderr.lines().rev().take(12).collect();
            let mut tail = tail;
            tail.reverse();
            return Err(format!("Ошибка сборки проекта:\n{}", tail.join("\n")));
        }
    }
    Ok(())
}

pub fn open_in_zed(png_path: &Path) -> Result<(), String> {
    let zed = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("Programs").join("Zed").join("bin").join("zed.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("zed.exe"));
    log(&format!("Opening in Zed: {}", png_path.display()));
    let mut cmd = Command::new(&zed);
    cmd.arg("--existing").arg(png_path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Не удалось запустить Zed CLI: {e}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if started.elapsed() > Duration::from_secs(8) {
                    let _ = child.kill();
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break,
        }
    }
    Ok(())
}

pub fn show_cli_error(message: &str) {
    let _ = writeln!(std::io::stderr(), "{message}");
    if env::var_os("AVALONIA_PREVIEW_NO_GUI").is_some() {
        return;
    }
    #[cfg(windows)]
    unsafe {
        #[link(name = "user32")]
        extern "system" {
            fn MessageBoxW(
                hwnd: *mut std::ffi::c_void,
                text: *const u16,
                caption: *const u16,
                utype: u32,
            ) -> i32;
        }
        let text: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
        let caption: Vec<u16> = "Avalonia Preview".encode_utf16().chain(std::iter::once(0)).collect();
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            0x30,
        );
    }
}

//! 깃털 런처 백엔드
//! - 목록 파일(catalog.json) 읽기
//! - PC에 설치된 깃털x 프로그램 버전 확인(레지스트리·설치 폴더)
//! - 구글 드라이브에서 설치 파일 받기 → SHA-256 검증 → 무인 설치
//! - 제거(레지스트리의 제거 명령 실행)

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use tauri::{AppHandle, Emitter, Manager};

// ───────────────────────── 자료형 ─────────────────────────

#[derive(Deserialize, Clone, Debug)]
pub struct Detect {
    #[serde(default)]
    names: Vec<String>,
    exe: Option<String>,
    #[serde(rename = "regVersion")]
    reg_version: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct ProgReq {
    id: String,
    detect: Option<Detect>,
}

#[derive(Serialize, Default, Clone, Debug)]
pub struct Installed {
    installed: bool,
    version: Option<String>,
    uninstall: Option<String>,
    quiet_uninstall: Option<String>,
    display_name: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct VersionReq {
    version: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    args: Vec<String>,
    sha256: String,
    drive: String,
    size: Option<u64>,
}

#[derive(Serialize, Clone)]
struct Progress {
    id: String,
    phase: String,
    received: u64,
    total: u64,
}

fn emit(app: &AppHandle, id: &str, phase: &str, received: u64, total: u64) {
    let _ = app.emit(
        "fl-progress",
        Progress { id: id.into(), phase: phase.into(), received, total },
    );
}

// ───────────────────────── 목록 파일 ─────────────────────────

fn http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("FeatherLauncher/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn fetch_catalog(url: String) -> Result<serde_json::Value, String> {
    if !url.starts_with("https://") {
        return Err("목록 주소가 올바르지 않음".into());
    }
    let sep = if url.contains('?') { '&' } else { '?' };
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let res = http()?
        .get(format!("{url}{sep}t={t}"))
        .header("Cache-Control", "no-cache")
        .send()
        .await
        .map_err(|e| format!("목록을 받지 못함: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("목록을 받지 못함 (HTTP {})", res.status().as_u16()));
    }
    let body = res.text().await.map_err(|e| format!("목록을 받지 못함: {e}"))?;
    serde_json::from_str::<serde_json::Value>(&body).map_err(|e| format!("목록 형식 오류: {e}"))
}

#[tauri::command]
fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

// ───────────────────────── 설치 확인 ─────────────────────────

fn expand_env(s: &str) -> String {
    let mut out = s.to_string();
    for key in ["LOCALAPPDATA", "APPDATA", "PROGRAMFILES", "USERPROFILE"] {
        let pat = format!("%{key}%");
        if out.to_uppercase().contains(&pat) {
            if let Ok(v) = std::env::var(key) {
                let idx = out.to_uppercase().find(&pat).unwrap();
                out.replace_range(idx..idx + pat.len(), &v);
            }
        }
    }
    out
}

fn norm(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase()
}

#[derive(Clone, Debug)]
struct UninstEntry {
    name: String,
    version: Option<String>,
    uninstall: Option<String>,
    quiet: Option<String>,
}

#[cfg(windows)]
fn uninstall_entries() -> Vec<UninstEntry> {
    use winreg::enums::*;
    use winreg::RegKey;
    let mut out = Vec::new();
    let path = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
    let roots = [
        (HKEY_CURRENT_USER, KEY_READ),
        (HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_64KEY),
        (HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_32KEY),
    ];
    for (root, flags) in roots {
        let Ok(base) = RegKey::predef(root).open_subkey_with_flags(path, flags) else { continue };
        for sub in base.enum_keys().flatten() {
            let Ok(k) = base.open_subkey_with_flags(&sub, flags) else { continue };
            let name: String = match k.get_value("DisplayName") {
                Ok(v) => v,
                Err(_) => continue,
            };
            out.push(UninstEntry {
                name,
                version: k.get_value::<String, _>("DisplayVersion").ok(),
                uninstall: k.get_value::<String, _>("UninstallString").ok(),
                quiet: k.get_value::<String, _>("QuietUninstallString").ok(),
            });
        }
    }
    out
}

#[cfg(not(windows))]
fn uninstall_entries() -> Vec<UninstEntry> {
    Vec::new()
}

/// "HKCU\Software\FeatherPDF\Install|Version" 형식의 값을 읽음
#[cfg(windows)]
fn read_reg_value(spec: &str) -> Option<String> {
    use winreg::enums::*;
    use winreg::RegKey;
    let (path, name) = spec.split_once('|')?;
    let (root, sub) = path.split_once('\\')?;
    let root = match root.to_uppercase().as_str() {
        "HKCU" | "HKEY_CURRENT_USER" => HKEY_CURRENT_USER,
        "HKLM" | "HKEY_LOCAL_MACHINE" => HKEY_LOCAL_MACHINE,
        _ => return None,
    };
    RegKey::predef(root).open_subkey(sub).ok()?.get_value::<String, _>(name).ok()
}

#[cfg(not(windows))]
fn read_reg_value(_spec: &str) -> Option<String> {
    None
}

fn match_entry<'a>(entries: &'a [UninstEntry], names: &[String]) -> Option<&'a UninstEntry> {
    let wanted: Vec<String> = names.iter().map(|n| norm(n)).filter(|n| !n.is_empty()).collect();
    // 1순위: 이름이 정확히 같음, 2순위: 이름으로 시작함(예: "깃털 PDF 0.4.2")
    entries
        .iter()
        .find(|e| wanted.contains(&norm(&e.name)))
        .or_else(|| entries.iter().find(|e| wanted.iter().any(|w| norm(&e.name).starts_with(w))))
}

#[tauri::command]
fn scan_installed(programs: Vec<ProgReq>) -> HashMap<String, Installed> {
    let entries = uninstall_entries();
    let mut out = HashMap::new();
    for p in programs {
        let mut st = Installed::default();
        if let Some(d) = &p.detect {
            if let Some(e) = match_entry(&entries, &d.names) {
                st.installed = true;
                st.version = e.version.clone();
                st.uninstall = e.uninstall.clone();
                st.quiet_uninstall = e.quiet.clone();
                st.display_name = Some(e.name.clone());
            }
            if st.version.is_none() {
                if let Some(spec) = &d.reg_version {
                    if let Some(v) = read_reg_value(spec) {
                        st.version = Some(v);
                    }
                }
            }
            if !st.installed {
                if let Some(exe) = &d.exe {
                    if Path::new(&expand_env(exe)).exists() {
                        st.installed = true;
                    }
                }
            }
        }
        out.insert(p.id, st);
    }
    out
}

// ───────────────────────── 내려받기 ─────────────────────────

fn work_dir() -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join("FeatherLauncher");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn file_sha256(path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h).ok()?;
    Some(hex::encode(h.finalize()))
}

fn find_attr(html: &str, name: &str) -> Option<String> {
    // <input type="hidden" name="uuid" value="...">
    let key = format!("name=\"{name}\"");
    let i = html.find(&key)?;
    let rest = &html[i..];
    let v = rest.find("value=\"")? + 7;
    let end = rest[v..].find('"')?;
    Some(rest[v..v + end].to_string())
}

async fn open_drive_stream(client: &reqwest::Client, id: &str) -> Result<reqwest::Response, String> {
    let base = format!("https://drive.usercontent.google.com/download?id={id}&export=download&confirm=t");
    let res = client.get(&base).send().await.map_err(|e| format!("드라이브 연결 실패: {e}"))?;
    let is_html = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.starts_with("text/html"))
        .unwrap_or(false);
    if res.status().is_success() && !is_html {
        return Ok(res);
    }
    // 큰 파일은 '바이러스 검사 불가' 확인 화면이 먼저 옴 → 화면 안의 uuid로 다시 요청
    let html = res.text().await.unwrap_or_default();
    if let Some(uuid) = find_attr(&html, "uuid") {
        let res2 = client
            .get(format!("{base}&uuid={uuid}"))
            .send()
            .await
            .map_err(|e| format!("드라이브 연결 실패: {e}"))?;
        let html2 = res2
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.starts_with("text/html"))
            .unwrap_or(false);
        if res2.status().is_success() && !html2 {
            return Ok(res2);
        }
    }
    Err("드라이브에서 파일을 받지 못함 — 잠시 뒤 다시 시도하거나 사이트에서 직접 받기".into())
}

async fn download(app: &AppHandle, id: &str, v: &VersionReq) -> Result<PathBuf, String> {
    let ext = if v.kind == "msi" { "msi" } else { "exe" };
    let safe_ver: String = v.version.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '.').collect();
    let path = work_dir()?.join(format!("{id}-{safe_ver}.{ext}"));
    let want = v.sha256.to_lowercase();

    // 이미 받아 둔 파일이 있고 검증값이 같으면 다시 받지 않음
    if path.exists() && file_sha256(&path).as_deref() == Some(want.as_str()) {
        let n = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        emit(app, id, "download", n, n);
        return Ok(path);
    }

    let client = http()?;
    let res = open_drive_stream(&client, &v.drive).await?;
    let total = res.content_length().or(v.size).unwrap_or(0);
    let part = path.with_extension(format!("{ext}.part"));
    let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut received: u64 = 0;
    let mut last_emit: u64 = 0;
    let mut stream = res.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("받는 중 끊김: {e}"))?;
        file.write_all(&chunk).map_err(|e| e.to_string())?;
        hasher.update(&chunk);
        received += chunk.len() as u64;
        if received - last_emit > 256 * 1024 || received == total {
            emit(app, id, "download", received, total);
            last_emit = received;
        }
    }
    file.flush().map_err(|e| e.to_string())?;
    drop(file);
    emit(app, id, "download", received, total.max(received));

    let got = hex::encode(hasher.finalize());
    if got != want {
        let _ = std::fs::remove_file(&part);
        return Err("받은 파일의 검증값이 맞지 않음 — 파일이 바뀌었거나 손상됨".into());
    }
    let _ = std::fs::remove_file(&path);
    std::fs::rename(&part, &path).map_err(|e| e.to_string())?;
    Ok(path)
}

// ───────────────────────── 설치·제거 ─────────────────────────

fn run_and_wait(program: &str, args: &[String]) -> Result<i32, String> {
    let status = Command::new(program)
        .args(args)
        .status()
        .map_err(|e| format!("실행 실패({program}): {e}"))?;
    Ok(status.code().unwrap_or(-1))
}

fn explain_code(kind: &str, code: i32) -> Result<i32, String> {
    match (kind, code) {
        (_, 0) => Ok(0),
        ("msi", 3010) | ("msi", 1641) => Ok(code), // 성공(재부팅 필요)
        ("msi", 1602) => Err("설치를 취소함".into()),
        ("msi", 1618) => Err("다른 설치가 진행 중 — 끝난 뒤 다시 시도".into()),
        ("msi", 1638) => Err("다른 버전이 이미 설치됨 — 먼저 제거한 뒤 설치".into()),
        _ => Err(format!("설치 프로그램이 오류 코드 {code}로 끝남")),
    }
}

#[tauri::command]
async fn install(app: AppHandle, id: String, ver: VersionReq) -> Result<i32, String> {
    let path = download(&app, &id, &ver).await?;
    emit(&app, &id, "install", 0, 0);
    let kind = ver.kind.clone();
    let args = ver.args.clone();
    let p = path.to_string_lossy().to_string();
    let code = tauri::async_runtime::spawn_blocking(move || {
        if kind == "msi" {
            let mut a = vec!["/i".to_string(), p];
            a.extend(args);
            run_and_wait("msiexec", &a)
        } else {
            run_and_wait(&p, &args)
        }
    })
    .await
    .map_err(|e| e.to_string())??;
    emit(&app, &id, "done", 0, 0);
    explain_code(&ver.kind, code)
}

/// 레지스트리의 제거 명령 문자열을 실행 파일과 인수로 나눔
fn split_command(cmd: &str) -> (String, Vec<String>) {
    let cmd = cmd.trim();
    let (prog, rest) = if let Some(stripped) = cmd.strip_prefix('"') {
        match stripped.find('"') {
            Some(i) => (stripped[..i].to_string(), stripped[i + 1..].to_string()),
            None => (stripped.to_string(), String::new()),
        }
    } else {
        let lower = cmd.to_lowercase();
        match lower.find(".exe") {
            Some(i) => (cmd[..i + 4].to_string(), cmd[i + 4..].to_string()),
            None => match cmd.split_once(' ') {
                Some((a, b)) => (a.to_string(), b.to_string()),
                None => (cmd.to_string(), String::new()),
            },
        }
    };
    let args = rest.split_whitespace().map(|s| s.to_string()).collect();
    (prog.trim().to_string(), args)
}

#[tauri::command]
async fn uninstall(
    app: AppHandle,
    id: String,
    uninstall: String,
    quiet: Option<String>,
    kind: Option<String>,
) -> Result<i32, String> {
    emit(&app, &id, "uninstall", 0, 0);
    let use_quiet = quiet.as_ref().map(|q| !q.trim().is_empty()).unwrap_or(false);
    let cmd = if use_quiet { quiet.unwrap() } else { uninstall };
    let (prog, mut args) = split_command(&cmd);
    let lower = prog.to_lowercase();
    let is_msi = lower.ends_with("msiexec.exe") || lower == "msiexec";
    if is_msi {
        // 일부 MSI는 제거 명령에 /I{코드}(변경)를 적어 둠 → /X(제거)로 바꿈
        for a in args.iter_mut() {
            if a.len() > 2 && (a.starts_with("/I") || a.starts_with("/i")) {
                *a = format!("/X{}", &a[2..]);
            }
        }
        if !args.iter().any(|a| a.eq_ignore_ascii_case("/passive") || a.eq_ignore_ascii_case("/qn")) {
            args.push("/passive".into());
        }
        args.push("/norestart".into());
    } else if !use_quiet {
        let nsis = kind.as_deref() == Some("nsis")
            || lower.ends_with("uninstall.exe")
            || lower.ends_with("uninst.exe");
        if nsis && !args.iter().any(|a| a == "/S") {
            args.push("/S".into());
        }
    }
    let code = tauri::async_runtime::spawn_blocking(move || run_and_wait(&prog, &args))
        .await
        .map_err(|e| e.to_string())??;
    emit(&app, &id, "done", 0, 0);
    if is_msi {
        explain_code("msi", code)
    } else if code == 0 {
        Ok(0)
    } else {
        Err(format!("제거 프로그램이 오류 코드 {code}로 끝남"))
    }
}

/// 런처 자신의 새 버전: 받아서 설치 프로그램을 띄우고 런처는 닫음
#[tauri::command]
async fn self_update(app: AppHandle, ver: VersionReq) -> Result<(), String> {
    let path = download(&app, "feather-launcher", &ver).await?;
    Command::new(&path)
        .args(&ver.args)
        .spawn()
        .map_err(|e| format!("업데이트 실행 실패: {e}"))?;
    app.exit(0);
    Ok(())
}

/// 드라이브 폴더·사이트처럼 허용한 주소만 기본 브라우저로 엶
#[tauri::command]
fn open_external(url: String) -> Result<(), String> {
    let ok = url.starts_with("https://drive.google.com/")
        || url.starts_with("https://knucdragon.github.io/");
    if !ok {
        return Err("허용하지 않은 주소".into());
    }
    #[cfg(windows)]
    {
        Command::new("explorer").arg(&url).spawn().map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    {
        Command::new("xdg-open").arg(&url).spawn().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_title("깃털 런처");
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            fetch_catalog,
            app_version,
            scan_installed,
            install,
            uninstall,
            self_update,
            open_external
        ])
        .run(tauri::generate_context!())
        .expect("깃털 런처를 시작하지 못함");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_quoted() {
        let (p, a) = split_command(r#""C:\Users\IT\AppData\Local\Programs\PhotoResizer\Uninstall.exe" /currentuser"#);
        assert!(p.ends_with("Uninstall.exe"));
        assert_eq!(a, vec!["/currentuser"]);
    }
    #[test]
    fn split_msi() {
        let (p, a) = split_command("MsiExec.exe /X{76B12ECF-DD60-4264-975B-28881FF5CA04}");
        assert_eq!(p, "MsiExec.exe");
        assert_eq!(a, vec!["/X{76B12ECF-DD60-4264-975B-28881FF5CA04}"]);
    }
    #[test]
    fn match_names() {
        let e = vec![
            UninstEntry { name: "깃털 PDF".into(), version: Some("0.4.2".into()), uninstall: None, quiet: None },
            UninstEntry { name: "깃털 플레이어".into(), version: Some("0.4.0".into()), uninstall: None, quiet: None },
        ];
        assert_eq!(match_entry(&e, &["깃털PDF".into()]).unwrap().version.as_deref(), Some("0.4.2"));
        assert!(match_entry(&e, &["깃털 브라우저".into()]).is_none());
    }
    #[test]
    fn uuid_attr() {
        let h = r#"<form><input type="hidden" name="id" value="abc"><input type="hidden" name="uuid" value="1234-5678"></form>"#;
        assert_eq!(find_attr(h, "uuid").as_deref(), Some("1234-5678"));
    }
}

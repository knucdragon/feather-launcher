//! 깃털 런처 백엔드
//! - 목록 파일(catalog.json) 읽기
//! - PC에 설치된 깃털x 프로그램 버전 확인(레지스트리·설치 폴더)
//! - 구글 드라이브에서 설치 파일 받기 → SHA-256 검증 → 무인 설치
//! - 제거(레지스트리의 제거 명령 실행)
//! - 알림 영역(트레이) 상주·윈도 시작 시 자동 실행·1시간마다 새 버전 확인·윈도 알림
//! - 런처 자체 업데이트: 받아서 무인 설치 → 끝나면 자동으로 다시 켜짐

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::menu::{CheckMenuItem, CheckMenuItemBuilder, MenuBuilder, MenuItem, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};

const CATALOG_URL: &str = "https://knucdragon.github.io/featherx/catalog.json";
/// 윈도 알림에 쓰는 앱 ID(설치 프로그램이 바로 가기에 붙이는 값과 같음)
#[cfg_attr(not(windows), allow(dead_code))]
const APP_ID: &str = "kr.featherx.launcher";
/// 새 버전 확인 간격(초)
const CHECK_EVERY: u64 = 3600;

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

/// 런처 자신의 새 버전: 받아서 무인 설치(/P 진행 창만 표시)를 띄우고 런처는 닫음.
/// 설치 프로그램은 /R 옵션으로 설치가 끝나면 런처를 다시 켬
#[tauri::command]
async fn self_update(app: AppHandle, ver: VersionReq) -> Result<(), String> {
    let path = download(&app, "feather-launcher", &ver).await?;
    let args = self_update_args(&ver.args);
    emit(&app, "feather-launcher", "install", 0, 0);
    Command::new(&path)
        .args(&args)
        .spawn()
        .map_err(|e| format!("업데이트 실행 실패: {e}"))?;
    if let Some(t) = app.tray_by_id("main") {
        let _ = t.set_visible(false);
    }
    app.exit(0);
    Ok(())
}

fn self_update_args(given: &[String]) -> Vec<String> {
    let has = |a: &[String], f: &str| a.iter().any(|x| x.eq_ignore_ascii_case(f));
    let mut args = given.to_vec();
    if !has(&args, "/P") && !has(&args, "/S") {
        args.insert(0, "/P".into());
    }
    if !has(&args, "/R") {
        args.push("/R".into());
    }
    args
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

// ───────────────────────── 버전 비교 ─────────────────────────

fn lead_num(s: &str) -> u64 {
    s.trim()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .unwrap_or(0)
}

/// "0.11.7" > "0.4.2" 처럼 숫자 단위로 비교(화면의 비교 방식과 같음)
fn cmp_ver(a: &str, b: &str) -> Ordering {
    let pa: Vec<u64> = a.split(|c| c == '.' || c == '-').map(lead_num).collect();
    let pb: Vec<u64> = b.split(|c| c == '.' || c == '-').map(lead_num).collect();
    for i in 0..pa.len().max(pb.len()) {
        let (x, y) = (pa.get(i).copied().unwrap_or(0), pb.get(i).copied().unwrap_or(0));
        match x.cmp(&y) {
            Ordering::Equal => continue,
            o => return o,
        }
    }
    Ordering::Equal
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 한국 시간 기준 날짜 번호(하루에 한 번만 다시 알리는 데 씀)
fn day_no() -> u64 {
    (now_secs() + 9 * 3600) / 86400
}

// ───────────────────────── 설정 ─────────────────────────

fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Settings {
    /// 윈도 시작할 때 켜기(알림 영역에서 조용히 실행)
    #[serde(default = "yes")]
    autostart: bool,
    /// 새 버전 윈도 알림 받기
    #[serde(default = "yes")]
    notify: bool,
    /// 이미 알고 있는 프로그램 id(새 프로그램 알림용)
    #[serde(default)]
    seen: Vec<String>,
    /// 알림 키 → 알린 날짜 번호(같은 내용은 하루 한 번만 알림)
    #[serde(default)]
    notified: HashMap<String, u64>,
    #[serde(default)]
    last_check: u64,
    #[serde(default)]
    last_version: String,
    /// 창을 닫을 때 '알림 영역에서 계속 실행' 안내를 보였는지
    #[serde(default)]
    tray_hint: bool,
}

impl Default for Settings {
    fn default() -> Self {
        serde_json::from_str("{}").expect("기본 설정")
    }
}

#[derive(Serialize, Clone, Default, Debug)]
struct Item {
    id: String,
    name: String,
    from: String,
    to: String,
}

#[derive(Serialize, Clone, Default, Debug)]
struct Summary {
    /// 설치된 프로그램 중 새 버전이 있는 것
    updates: Vec<Item>,
    /// 목록에 새로 올라온 프로그램(설치 안 됨)
    fresh: Vec<Item>,
    /// 런처 자신의 새 버전
    launcher: Option<String>,
    checked_at: u64,
}

struct Shared {
    settings: Mutex<Settings>,
    path: PathBuf,
    summary: Mutex<Summary>,
    updated_from: Mutex<Option<String>>,
    checking: AtomicBool,
}

impl Shared {
    fn save(&self) {
        let s = self.settings.lock().unwrap().clone();
        if let Ok(text) = serde_json::to_string_pretty(&s) {
            let tmp = self.path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &self.path);
            }
        }
    }
}

struct TrayItems {
    selfupd: MenuItem<tauri::Wry>,
    auto: CheckMenuItem<tauri::Wry>,
    notify: CheckMenuItem<tauri::Wry>,
}

#[derive(Serialize)]
struct SettingsView {
    autostart: bool,
    notify: bool,
    last_check: u64,
    updated_from: Option<String>,
    summary: Summary,
}

fn settings_view(app: &AppHandle) -> SettingsView {
    let st = app.state::<Shared>();
    let s = st.settings.lock().unwrap().clone();
    let updated_from = st.updated_from.lock().unwrap().clone();
    let summary = st.summary.lock().unwrap().clone();
    SettingsView { autostart: s.autostart, notify: s.notify, last_check: s.last_check, updated_from, summary }
}

#[tauri::command]
fn get_settings(app: AppHandle) -> SettingsView {
    settings_view(&app)
}

/// key: "autostart" | "notify"
#[tauri::command]
fn set_option(app: AppHandle, key: String, on: bool) -> Result<SettingsView, String> {
    apply_option(&app, &key, on)?;
    Ok(settings_view(&app))
}

fn apply_option(app: &AppHandle, key: &str, on: bool) -> Result<(), String> {
    let st = app.state::<Shared>();
    match key {
        "autostart" => {
            apply_autostart(app, on)?;
            st.settings.lock().unwrap().autostart = on;
        }
        "notify" => st.settings.lock().unwrap().notify = on,
        _ => return Err("알 수 없는 설정".into()),
    }
    st.save();
    if let Some(items) = app.try_state::<TrayItems>() {
        let item = if key == "autostart" { &items.auto } else { &items.notify };
        let _ = item.set_checked(on);
    }
    let _ = app.emit("fl-settings", ());
    Ok(())
}

fn apply_autostart(app: &AppHandle, on: bool) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt;
    let al = app.autolaunch();
    if on {
        al.enable().map_err(|e| format!("자동 실행을 켜지 못함: {e}"))
    } else if al.is_enabled().unwrap_or(false) {
        al.disable().map_err(|e| format!("자동 실행을 끄지 못함: {e}"))
    } else {
        Ok(())
    }
}

// ───────────────────────── 새 버전 확인 ─────────────────────────

async fn check_catalog(app: &AppHandle) -> Result<Summary, String> {
    let cat = fetch_catalog(CATALOG_URL.to_string()).await?;
    let progs = cat.get("programs").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let cur = app.package_info().version.to_string();
    let mut reqs = Vec::new();
    let mut meta: Vec<(String, String, String)> = Vec::new();
    let mut launcher = None;
    for p in &progs {
        let id = p["id"].as_str().unwrap_or("").to_string();
        if id.is_empty() {
            continue;
        }
        let latest = p["versions"].get(0).and_then(|v| v["version"].as_str()).map(String::from);
        if p["self"].as_bool().unwrap_or(false) {
            if let Some(l) = latest {
                if cmp_ver(&l, &cur) == Ordering::Greater {
                    launcher = Some(l);
                }
            }
            continue;
        }
        if p["soon"].as_bool().unwrap_or(false) {
            continue;
        }
        let Some(latest) = latest else { continue };
        let detect: Option<Detect> = serde_json::from_value(p["detect"].clone()).unwrap_or(None);
        reqs.push(ProgReq { id: id.clone(), detect });
        meta.push((id, p["name"].as_str().unwrap_or("").to_string(), latest));
    }
    let ins = tauri::async_runtime::spawn_blocking(move || scan_installed(reqs))
        .await
        .map_err(|e| e.to_string())?;

    let st = app.state::<Shared>();
    let mut sum = Summary { launcher, checked_at: now_secs(), ..Default::default() };
    {
        let mut s = st.settings.lock().unwrap();
        let first = s.seen.is_empty();
        for (id, name, latest) in meta {
            if let Some(i) = ins.get(&id) {
                if i.installed {
                    if let Some(v) = &i.version {
                        if cmp_ver(v, &latest) == Ordering::Less {
                            sum.updates.push(Item { id: id.clone(), name: name.clone(), from: v.clone(), to: latest.clone() });
                        }
                    }
                } else if !first && !s.seen.contains(&id) {
                    sum.fresh.push(Item { id: id.clone(), name: name.clone(), from: String::new(), to: latest.clone() });
                }
            }
            if !s.seen.contains(&id) {
                s.seen.push(id);
            }
        }
        s.last_check = sum.checked_at;
    }
    st.save();
    *st.summary.lock().unwrap() = sum.clone();
    Ok(sum)
}

/// 같은 알림을 오늘 이미 했으면 false, 아니면 기록하고 true
fn mark(s: &mut Settings, key: &str, today: u64) -> bool {
    if s.notified.get(key) == Some(&today) {
        return false;
    }
    s.notified.insert(key.to_string(), today);
    true
}

#[derive(Clone, Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
struct Note {
    title: String,
    line1: String,
    line2: String,
    buttons: Vec<(String, String)>,
}

fn list_text(items: &[&Item], with_from: bool) -> String {
    let mut parts: Vec<String> = items
        .iter()
        .take(3)
        .map(|u| {
            if with_from {
                format!("{} v{} → v{}", u.name, u.from, u.to)
            } else {
                format!("{} v{}", u.name, u.to)
            }
        })
        .collect();
    if items.len() > 3 {
        parts.push(format!("외 {}개", items.len() - 3));
    }
    parts.join(", ")
}

/// 확인 결과에서 오늘 아직 알리지 않은 것만 알림 문구로 만듦
fn build_notes(s: &mut Settings, sum: &Summary, cur: &str, today: u64) -> Vec<Note> {
    let mut notes = Vec::new();
    if let Some(v) = &sum.launcher {
        if mark(s, &format!("self@{v}"), today) {
            notes.push(Note {
                title: format!("깃털 런처 새 버전 v{v}"),
                line1: format!("지금 v{cur} · 업데이트하면 설치 뒤 자동으로 다시 켜짐"),
                line2: String::new(),
                buttons: vec![("지금 업데이트".into(), "self-update".into()), ("나중에".into(), "later".into())],
            });
        }
    }
    let upd: Vec<&Item> = sum
        .updates
        .iter()
        .filter(|u| mark(s, &format!("upd:{}@{}", u.id, u.to), today))
        .collect();
    if !upd.is_empty() {
        let title = if upd.len() == 1 {
            format!("{} 새 버전 v{}", upd[0].name, upd[0].to)
        } else {
            format!("깃털x 업데이트 {}개", upd.len())
        };
        notes.push(Note {
            title,
            line1: list_text(&upd, true),
            line2: "깃털 런처에서 바로 업데이트할 수 있음".into(),
            buttons: vec![
                ((if upd.len() == 1 { "업데이트" } else { "모두 업데이트" }).into(), "update-all".into()),
                ("열기".into(), "open".into()),
            ],
        });
    }
    let fresh: Vec<&Item> = sum.fresh.iter().filter(|u| mark(s, &format!("new:{}", u.id), today)).collect();
    if !fresh.is_empty() {
        notes.push(Note {
            title: "새 깃털x 프로그램".into(),
            line1: list_text(&fresh, false),
            line2: "깃털 런처에서 설치할 수 있음".into(),
            buttons: vec![("열기".into(), "open".into())],
        });
    }
    // 30일 지난 기록은 정리
    s.notified.retain(|_, d| today.saturating_sub(*d) <= 30);
    notes
}

async fn check_and_notify(app: &AppHandle) -> Result<Summary, String> {
    let st = app.state::<Shared>();
    if st.checking.swap(true, AtomicOrdering::SeqCst) {
        return Ok(st.summary.lock().unwrap().clone());
    }
    let r = check_catalog(app).await;
    st.checking.store(false, AtomicOrdering::SeqCst);
    let sum = r?;
    update_tray(app, &sum);
    let _ = app.emit("fl-check", &sum);

    // 창을 보고 있으면 화면에 이미 보이므로 알림은 띄우지 않음(기록만 함)
    let watching = app
        .get_webview_window("main")
        .map(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false))
        .unwrap_or(false);
    let cur = app.package_info().version.to_string();
    let notes = {
        let mut s = st.settings.lock().unwrap();
        if !s.notify {
            Vec::new()
        } else {
            build_notes(&mut s, &sum, &cur, day_no())
        }
    };
    st.save();
    if !watching {
        for n in notes {
            show_note(app, n);
        }
    }
    Ok(sum)
}

#[tauri::command]
async fn check_now(app: AppHandle) -> Result<Summary, String> {
    check_and_notify(&app).await
}

fn spawn_checker(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(8)).await;
        let mut first = true;
        loop {
            let last = app.state::<Shared>().settings.lock().unwrap().last_check;
            // 절전에서 깨어난 뒤에도 바로 확인되도록 5분마다 시계를 봄
            if first || now_secs().saturating_sub(last) >= CHECK_EVERY {
                let _ = check_and_notify(&app).await;
                first = false;
            }
            tokio::time::sleep(Duration::from_secs(300)).await;
        }
    });
}

// ───────────────────────── 알림·창·트레이 ─────────────────────────

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// 알림·트레이 메뉴에서 고른 동작
fn handle_action(app: &AppHandle, action: &str) {
    match action {
        "later" => {}
        "update-all" | "self-update" => {
            show_main(app);
            let _ = app.emit("fl-action", action.to_string());
        }
        _ => show_main(app),
    }
}

#[cfg(windows)]
fn toast_icon(app: &AppHandle) -> Option<PathBuf> {
    let dir = app.path().app_local_data_dir().ok()?;
    std::fs::create_dir_all(&dir).ok()?;
    let p = dir.join("toast-icon.png");
    let bytes: &[u8] = include_bytes!("../icons/128x128.png");
    if std::fs::metadata(&p).map(|m| m.len() != bytes.len() as u64).unwrap_or(true) {
        std::fs::write(&p, bytes).ok()?;
    }
    Some(p)
}

/// 바로 가기가 없어도 알림이 뜨도록 앱 ID를 등록(이름·아이콘)
#[cfg(windows)]
fn register_app_id(app: &AppHandle) {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let icon = toast_icon(app);
    if let Ok((k, _)) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(format!(r"Software\Classes\AppUserModelId\{APP_ID}"))
    {
        let _ = k.set_value("DisplayName", &"깃털 런처");
        if let Some(p) = icon {
            let _ = k.set_value("IconUri", &p.to_string_lossy().to_string());
        }
    }
}

#[cfg(windows)]
fn show_note(app: &AppHandle, n: Note) {
    let app = app.clone();
    std::thread::spawn(move || {
        use tauri_winrt_notification::{Duration as ToastDuration, IconCrop, Toast};
        let h = app.clone();
        let mut t = Toast::new(APP_ID).title(&n.title).text1(&n.line1);
        if !n.line2.is_empty() {
            t = t.text2(&n.line2);
        }
        if let Some(icon) = toast_icon(&app) {
            t = t.icon(&icon, IconCrop::Square, "깃털 런처");
        }
        for (label, act) in &n.buttons {
            t = t.add_button(label, act);
        }
        let t = t.duration(ToastDuration::Long).on_activated(move |action| {
            handle_action(&h, action.as_deref().unwrap_or("open"));
            Ok(())
        });
        let _ = t.show();
    });
}

#[cfg(not(windows))]
fn show_note(_app: &AppHandle, n: Note) {
    eprintln!("[알림] {} — {} {}", n.title, n.line1, n.line2);
}

fn update_tray(app: &AppHandle, sum: &Summary) {
    let mut tip = String::from("깃털 런처");
    if sum.updates.is_empty() {
        tip.push_str(" · 모두 최신");
    } else {
        tip.push_str(&format!(" · 업데이트 {}개", sum.updates.len()));
    }
    if let Some(v) = &sum.launcher {
        tip.push_str(&format!(" · 런처 새 버전 v{v}"));
    }
    if let Some(t) = app.tray_by_id("main") {
        let _ = t.set_tooltip(Some(tip));
    }
    if let Some(items) = app.try_state::<TrayItems>() {
        match &sum.launcher {
            Some(v) => {
                let _ = items.selfupd.set_text(format!("런처 업데이트 (v{v})"));
                let _ = items.selfupd.set_enabled(true);
            }
            None => {
                let _ = items.selfupd.set_text("런처 최신 상태");
                let _ = items.selfupd.set_enabled(false);
            }
        }
    }
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let (auto_on, notify_on) = {
        let st = app.state::<Shared>();
        let s = st.settings.lock().unwrap();
        (s.autostart, s.notify)
    };
    let open = MenuItemBuilder::with_id("open", "깃털 런처 열기").build(app)?;
    let check = MenuItemBuilder::with_id("check", "지금 새 버전 확인").build(app)?;
    let selfupd = MenuItemBuilder::with_id("selfupd", "런처 최신 상태").enabled(false).build(app)?;
    let auto = CheckMenuItemBuilder::with_id("autostart", "윈도 시작할 때 켜기").checked(auto_on).build(app)?;
    let notify = CheckMenuItemBuilder::with_id("notify", "새 버전 알림 받기").checked(notify_on).build(app)?;
    let quit = MenuItemBuilder::with_id("quit", "깃털 런처 종료").build(app)?;
    let menu = MenuBuilder::new(app)
        .item(&open)
        .item(&check)
        .item(&selfupd)
        .separator()
        .item(&auto)
        .item(&notify)
        .separator()
        .item(&quit)
        .build()?;
    let mut tb = TrayIconBuilder::with_id("main")
        .tooltip("깃털 런처")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, ev| match ev.id().as_ref() {
            "open" => show_main(app),
            "check" => {
                show_main(app);
                let h = app.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = check_and_notify(&h).await;
                });
            }
            "selfupd" => handle_action(app, "self-update"),
            "autostart" | "notify" => {
                let key = ev.id().as_ref().to_string();
                let on = app
                    .try_state::<TrayItems>()
                    .and_then(|i| if key == "autostart" { i.auto.is_checked().ok() } else { i.notify.is_checked().ok() })
                    .unwrap_or(true);
                let _ = apply_option(app, &key, on);
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, ev| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tb = tb.icon(icon.clone());
    }
    tb.build(app)?;
    app.manage(TrayItems { selfupd, auto, notify });
    Ok(())
}

fn load_settings(path: &Path) -> Settings {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // 두 번째로 켜면 새 창 대신 이미 켜진 런처를 앞으로 가져옴
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !args.iter().any(|a| a == "--background") {
                show_main(app);
            }
        }))
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .app_name("FeatherLauncher")
                .arg("--background")
                .build(),
        )
        .setup(|app| {
            let handle = app.handle().clone();
            let dir = app.path().app_config_dir()?;
            std::fs::create_dir_all(&dir)?;
            let path = dir.join("settings.json");
            let mut settings = load_settings(&path);
            let cur = app.package_info().version.to_string();
            let updated_from = if !settings.last_version.is_empty()
                && cmp_ver(&cur, &settings.last_version) == Ordering::Greater
            {
                Some(settings.last_version.clone())
            } else {
                None
            };
            settings.last_version = cur;
            let autostart = settings.autostart;
            app.manage(Shared {
                settings: Mutex::new(settings),
                path,
                summary: Mutex::new(Summary::default()),
                updated_from: Mutex::new(updated_from),
                checking: AtomicBool::new(false),
            });
            app.state::<Shared>().save();

            // 자동 실행: 켜 둔 상태면 매번 다시 등록(설치 위치가 바뀌어도 맞춤)
            let _ = apply_autostart(&handle, autostart);
            #[cfg(windows)]
            register_app_id(&handle);
            build_tray(&handle)?;

            let background = std::env::args().any(|a| a == "--background");
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_title("깃털 런처");
                if !background {
                    let _ = w.show();
                    let _ = w.set_focus();
                }
            }
            spawn_checker(handle);
            Ok(())
        })
        .on_window_event(|window, event| {
            // 창을 닫으면 끄지 않고 알림 영역으로 숨김
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    let _ = window.hide();
                    let app = window.app_handle();
                    let st = app.state::<Shared>();
                    let first = {
                        let mut s = st.settings.lock().unwrap();
                        let f = !s.tray_hint;
                        s.tray_hint = true;
                        f
                    };
                    if first {
                        st.save();
                        show_note(
                            app,
                            Note {
                                title: "깃털 런처는 알림 영역에서 계속 실행됨".into(),
                                line1: "새 버전이 나오면 윈도 알림으로 알려 줌".into(),
                                line2: "완전히 끄려면 알림 영역의 깃털 아이콘 > 깃털 런처 종료".into(),
                                buttons: vec![],
                            },
                        );
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            fetch_catalog,
            app_version,
            scan_installed,
            install,
            uninstall,
            self_update,
            open_external,
            get_settings,
            set_option,
            check_now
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
    fn versions() {
        assert_eq!(cmp_ver("0.11.7", "0.4.2"), Ordering::Greater);
        assert_eq!(cmp_ver("0.2.0", "0.2"), Ordering::Equal);
        assert_eq!(cmp_ver("1.0.0-beta", "1.0.0"), Ordering::Equal);
        assert_eq!(cmp_ver("0.1.9", "0.1.10"), Ordering::Less);
    }
    #[test]
    fn self_args() {
        assert_eq!(self_update_args(&[]), vec!["/P", "/R"]);
        assert_eq!(self_update_args(&["/P".into(), "/R".into()]), vec!["/P", "/R"]);
        assert_eq!(self_update_args(&["/S".into()]), vec!["/S", "/R"]);
    }
    #[test]
    fn notes_once_a_day() {
        let mut s = Settings::default();
        let sum = Summary {
            updates: vec![Item { id: "feather-pdf".into(), name: "깃털 PDF".into(), from: "0.4.1".into(), to: "0.4.2".into() }],
            fresh: vec![Item { id: "feather-view".into(), name: "깃털뷰".into(), from: String::new(), to: "0.5.0".into() }],
            launcher: Some("0.2.1".into()),
            checked_at: 0,
        };
        let n = build_notes(&mut s, &sum, "0.2.0", 100);
        assert_eq!(n.len(), 3);
        assert!(n[0].title.contains("v0.2.1"));
        assert!(n[1].line1.contains("v0.4.1 → v0.4.2"));
        assert_eq!(build_notes(&mut s, &sum, "0.2.0", 100).len(), 0);
        assert_eq!(build_notes(&mut s, &sum, "0.2.0", 101).len(), 3);
        assert!(s.autostart && s.notify);
    }
    #[test]
    fn uuid_attr() {
        let h = r#"<form><input type="hidden" name="id" value="abc"><input type="hidden" name="uuid" value="1234-5678"></form>"#;
        assert_eq!(find_attr(h, "uuid").as_deref(), Some("1234-5678"));
    }
}

//! 깃털 런처 백엔드
//! - 목록 파일(catalog.json) 읽기
//! - PC에 설치된 깃털x 프로그램 버전 확인(레지스트리·설치 폴더)
//! - 구글 드라이브에서 설치 파일 받기 → SHA-256 검증 → 무인 설치
//! - 제거(레지스트리의 제거 명령 실행)
//! - 알림 영역(트레이) 상주·윈도 시작 시 자동 실행·1시간마다 새 버전 확인·윈도 알림
//! - 런처 자체 업데이트: 받아서 무인 설치 → 끝나면 자동으로 다시 켜짐(화면을 안 볼 때는 알아서)
//! - 설치된 프로그램 실행, 실행 중이면 닫은 뒤 업데이트, 받기 취소·드라이브 대체 주소, 작업 기록
//! - 받은 목록·아이콘을 저장해 두고 창을 열면 바로 그림(새 목록은 뒤에서 확인), 화면을 다 그린 뒤 창을 보여 줌
//! - 알림 영역에 있는 동안은 화면(웹뷰)을 띄우지 않음: 조용히 켜지면 만들지 않고, 창을 숨긴 지 5분 지나면 닫아 메모리 반납

use base64::Engine as _;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::fs::OpenOptions;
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
    /// 런처에서 바로 실행할 실행 파일 경로
    exe_path: Option<String>,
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

/// 인터넷 연결은 하나를 만들어 계속 씀(인증서 읽기·연결 맺기를 매번 하지 않게)
fn http() -> Result<reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c.clone());
    }
    let c = reqwest::Client::builder()
        .user_agent(concat!("FeatherLauncher/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(90))
        .build()
        .map_err(|e| e.to_string())?;
    Ok(CLIENT.get_or_init(|| c).clone())
}

/// 목록을 새로 받아 저장해 둠(아이콘은 뒤에서 받아 저장)
async fn fetch_and_save(app: &AppHandle, url: &str) -> Result<serde_json::Value, String> {
    let (body, v) = fetch_remote(url).await?;
    if url == CATALOG_URL {
        save_catalog(app, &body);
        let a = app.clone();
        let c = v.clone();
        tauri::async_runtime::spawn(async move { refresh_icons(a, c).await });
    }
    Ok(v)
}

#[tauri::command]
async fn fetch_catalog(app: AppHandle, url: String) -> Result<serde_json::Value, String> {
    let v = fetch_and_save(&app, &url).await?;
    Ok(with_icons(&app, v))
}

/// 저장해 둔 목록(없으면 null) — 창을 열면 네트워크를 기다리지 않고 바로 그림
#[tauri::command]
async fn cached_catalog(app: AppHandle) -> Option<serde_json::Value> {
    let body = std::fs::read_to_string(cache_dir(&app)?.join("catalog.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&body).ok()?;
    v.get("programs")?.as_array()?;
    Some(with_icons(&app, v))
}

async fn fetch_remote(url: &str) -> Result<(String, serde_json::Value), String> {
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
    let v = serde_json::from_str::<serde_json::Value>(&body).map_err(|e| format!("목록 형식 오류: {e}"))?;
    Ok((body, v))
}

// ───────────────────────── 목록·아이콘 저장 ─────────────────────────

fn cache_dir(app: &AppHandle) -> Option<PathBuf> {
    let d = app.path().app_local_data_dir().ok()?.join("cache");
    std::fs::create_dir_all(&d).ok()?;
    Some(d)
}

fn save_catalog(app: &AppHandle, body: &str) {
    let Some(d) = cache_dir(app) else { return };
    let tmp = d.join("catalog.json.tmp");
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, d.join("catalog.json"));
    }
}

/// 목록의 img(목록 주소 기준 상대 경로) → 전체 주소
fn icon_url(img: &str) -> Option<String> {
    let u = reqwest::Url::parse(CATALOG_URL).ok()?.join(img).ok()?;
    (u.scheme() == "https").then(|| u.to_string())
}

/// 아이콘 저장 파일: 주소의 검증값 앞 16자리 + 확장자
fn icon_file(dir: &Path, url: &str) -> PathBuf {
    let h = hex::encode(Sha256::digest(url.as_bytes()));
    let ext = url
        .rsplit('.')
        .next()
        .map(|e| e.to_ascii_lowercase())
        .filter(|e| matches!(e.as_str(), "webp" | "png" | "svg" | "jpg" | "jpeg" | "gif"))
        .unwrap_or_else(|| "img".into());
    dir.join(format!("{}.{ext}", &h[..16]))
}

fn mime_of(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()) {
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        _ => "image/webp",
    }
}

const ICON_MAX: usize = 512 * 1024;

/// 저장해 둔 아이콘을 목록에 그림 자료(imgData)로 넣음 — 아이콘도 네트워크를 기다리지 않고 바로 보임
fn with_icons(app: &AppHandle, mut cat: serde_json::Value) -> serde_json::Value {
    let Some(dir) = cache_dir(app).map(|d| d.join("icons")) else { return cat };
    if let Some(list) = cat.get_mut("programs").and_then(|v| v.as_array_mut()) {
        for p in list.iter_mut() {
            let Some(url) = p.get("img").and_then(|v| v.as_str()).and_then(icon_url) else { continue };
            let f = icon_file(&dir, &url);
            let Ok(b) = std::fs::read(&f) else { continue };
            if b.is_empty() || b.len() > ICON_MAX {
                continue;
            }
            let data = format!("data:{};base64,{}", mime_of(&f), base64::engine::general_purpose::STANDARD.encode(&b));
            if let Some(o) = p.as_object_mut() {
                o.insert("imgData".into(), serde_json::Value::String(data));
            }
        }
    }
    cat
}

/// 목록을 새로 받을 때마다 뒤에서 아이콘을 받아 저장(바뀐 아이콘도 반영)
async fn refresh_icons(app: AppHandle, cat: serde_json::Value) {
    let Some(dir) = cache_dir(&app).map(|d| d.join("icons")) else { return };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(client) = http() else { return };
    let urls: Vec<String> = cat
        .get("programs")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|p| p.get("img").and_then(|v| v.as_str()).and_then(icon_url)).collect())
        .unwrap_or_default();
    let jobs = urls.into_iter().map(|url| {
        let client = client.clone();
        let dir = dir.clone();
        async move {
            let Ok(res) = client.get(&url).timeout(Duration::from_secs(20)).send().await else { return };
            if !res.status().is_success() || is_html(&res) {
                return;
            }
            let Ok(b) = res.bytes().await else { return };
            if b.is_empty() || b.len() > ICON_MAX {
                return;
            }
            let f = icon_file(&dir, &url);
            if std::fs::read(&f).map(|old| old == b.as_ref()).unwrap_or(false) {
                return;
            }
            let tmp = f.with_extension("tmp");
            if std::fs::write(&tmp, &b).is_ok() {
                let _ = std::fs::rename(&tmp, &f);
            }
        }
    });
    futures_util::future::join_all(jobs).await;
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
    location: Option<String>,
    icon: Option<String>,
}

/// 프로그램 목록(설치 정보) — `want`(표시 이름)에 맞는 항목만 나머지 값을 읽음
#[cfg(windows)]
fn uninstall_entries(want: &dyn Fn(&str) -> bool) -> Vec<UninstEntry> {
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
            if !want(&name) {
                continue;
            }
            out.push(UninstEntry {
                name,
                version: k.get_value::<String, _>("DisplayVersion").ok(),
                uninstall: k.get_value::<String, _>("UninstallString").ok(),
                quiet: k.get_value::<String, _>("QuietUninstallString").ok(),
                location: k.get_value::<String, _>("InstallLocation").ok(),
                icon: k.get_value::<String, _>("DisplayIcon").ok(),
            });
        }
    }
    out
}

#[cfg(not(windows))]
fn uninstall_entries(_want: &dyn Fn(&str) -> bool) -> Vec<UninstEntry> {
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

/// detect.exe의 파일 이름(예: FeatherPDF.exe)
fn exe_file_name(d: &Detect) -> Option<String> {
    let e = expand_env(d.exe.as_ref()?);
    e.rsplit(['\\', '/']).next().filter(|n| !n.is_empty()).map(String::from)
}

/// 실행 파일 찾기: 기본 설치 경로 → 설치 위치(InstallLocation) → 표시 아이콘(DisplayIcon)
fn find_exe(d: &Detect, e: Option<&UninstEntry>) -> Option<PathBuf> {
    if let Some(x) = &d.exe {
        let p = PathBuf::from(expand_env(x));
        if p.is_file() {
            return Some(p);
        }
    }
    let e = e?;
    if let (Some(loc), Some(name)) = (&e.location, exe_file_name(d)) {
        let p = Path::new(loc.trim().trim_matches('"')).join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(icon) = &e.icon {
        let s = icon.split(',').next().unwrap_or("").trim().trim_matches('"');
        let low = s.to_lowercase();
        let p = PathBuf::from(s);
        if low.ends_with(".exe") && !low.contains("unins") && p.is_file() {
            return Some(p);
        }
    }
    None
}

#[tauri::command]
fn scan_installed(programs: Vec<ProgReq>) -> HashMap<String, Installed> {
    // 깃털x 이름으로 시작하는 항목만(같은 이름 또는 "깃털 PDF 0.4.2"처럼 뒤에 붙은 것) — 나머지 값은 읽지 않음
    let wanted: Vec<String> = programs
        .iter()
        .filter_map(|p| p.detect.as_ref())
        .flat_map(|d| d.names.iter().map(|n| norm(n)))
        .filter(|n| !n.is_empty())
        .collect();
    let entries = uninstall_entries(&|name: &str| {
        let n = norm(name);
        wanted.iter().any(|w| n.starts_with(w.as_str()))
    });
    let mut out = HashMap::new();
    for p in programs {
        let mut st = Installed::default();
        if let Some(d) = &p.detect {
            let matched = match_entry(&entries, &d.names);
            st.exe_path = find_exe(d, matched).map(|x| x.to_string_lossy().to_string());
            if let Some(e) = matched {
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
            if !st.installed && st.exe_path.is_some() {
                st.installed = true;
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

fn is_html(res: &reqwest::Response) -> bool {
    res.headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.starts_with("text/html"))
        .unwrap_or(false)
}

fn looks_quota(html: &str) -> bool {
    let l = html.to_lowercase();
    l.contains("quota") || l.contains("too many users") || html.contains("할당량")
}

/// 드라이브에서 받기. 주소 두 곳을 차례로 시도하고, 큰 파일의 '바이러스 검사 불가' 확인 화면도 넘김.
/// 실패 문구는 "DRIVE:"로 시작 → 화면에서 '드라이브에서 직접 받기' 단추를 보여 줌
async fn open_drive_stream(client: &reqwest::Client, id: &str) -> Result<reqwest::Response, String> {
    let bases = [
        format!("https://drive.usercontent.google.com/download?id={id}&export=download&confirm=t"),
        format!("https://drive.google.com/uc?export=download&id={id}&confirm=t"),
    ];
    let mut quota = false;
    let mut last = String::new();
    for base in bases.iter() {
        match client.get(base).send().await {
            Ok(res) => {
                if res.status().is_success() && !is_html(&res) {
                    return Ok(res);
                }
                let status = res.status().as_u16();
                let html = res.text().await.unwrap_or_default();
                quota |= looks_quota(&html);
                if let Some(uuid) = find_attr(&html, "uuid") {
                    if let Ok(r2) = client.get(format!("{base}&uuid={uuid}")).send().await {
                        if r2.status().is_success() && !is_html(&r2) {
                            return Ok(r2);
                        }
                        let h2 = r2.text().await.unwrap_or_default();
                        quota |= looks_quota(&h2);
                    }
                }
                last = format!("HTTP {status}");
            }
            Err(e) => last = e.to_string(),
        }
    }
    if quota {
        Err("DRIVE:드라이브 내려받기 한도를 넘음 — 잠시 뒤 다시 시도하거나 드라이브에서 직접 받기".into())
    } else {
        Err(format!("DRIVE:드라이브에서 파일을 받지 못함({last}) — 인터넷 연결 확인 뒤 다시 시도하거나 드라이브에서 직접 받기"))
    }
}

/// 받는 중 '취소'
static CANCEL: AtomicBool = AtomicBool::new(false);
/// 설치·제거 작업 중(런처 자동 업데이트가 끼어들지 않게)
static BUSY: AtomicBool = AtomicBool::new(false);

struct BusyGuard;
impl BusyGuard {
    fn new() -> Self {
        BUSY.store(true, AtomicOrdering::SeqCst);
        BusyGuard
    }
}
impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, AtomicOrdering::SeqCst);
    }
}

#[tauri::command]
fn cancel_download() {
    CANCEL.store(true, AtomicOrdering::SeqCst);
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

    CANCEL.store(false, AtomicOrdering::SeqCst);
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
        if CANCEL.load(AtomicOrdering::SeqCst) {
            drop(file);
            let _ = std::fs::remove_file(&part);
            return Err("내려받기를 취소함".into());
        }
        let chunk = chunk.map_err(|e| format!("DRIVE:받는 중 끊김({e}) — 다시 시도하거나 드라이브에서 직접 받기"))?;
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

#[cfg(windows)]
fn no_window(cmd: &mut Command) -> &mut Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000) // CREATE_NO_WINDOW
}
#[cfg(not(windows))]
#[allow(dead_code)]
fn no_window(cmd: &mut Command) -> &mut Command {
    cmd
}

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
        ("msi", 1603) => Err("설치 중 오류 — 프로그램이 켜져 있으면 닫고 다시 시도".into()),
        ("msi", 1619) => Err("설치 파일을 열지 못함 — 다시 받아 설치".into()),
        ("msi", 1625) => Err("회사 보안 정책으로 설치가 막힘 — 관리자에게 문의".into()),
        ("msi", _) => Err(format!("설치 프로그램이 오류 코드 {code}로 끝남")),
        (_, 1) => Err("설치를 취소함".into()),
        (_, 2) => Err("설치 프로그램이 중간에 멈춤 — 다시 시도".into()),
        _ => Err(format!("설치 프로그램이 오류 코드 {code}로 끝남")),
    }
}

#[tauri::command]
async fn install(app: AppHandle, id: String, ver: VersionReq) -> Result<i32, String> {
    let _busy = BusyGuard::new();
    log(&app, &format!("설치 시작 {id} v{}", ver.version));
    let path = match download(&app, &id, &ver).await {
        Ok(p) => p,
        Err(e) => {
            log(&app, &format!("받기 실패 {id} v{}: {e}", ver.version));
            return Err(e);
        }
    };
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
    let r = explain_code(&ver.kind, code);
    match &r {
        Ok(_) => {
            log(&app, &format!("설치 완료 {id} v{} (코드 {code})", ver.version));
            let _ = std::fs::remove_file(&path); // 받은 설치 파일은 지워 디스크를 아낌
        }
        Err(e) => log(&app, &format!("설치 실패 {id} v{} (코드 {code}): {e}", ver.version)),
    }
    r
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
    let _busy = BusyGuard::new();
    log(&app, &format!("제거 시작 {id}"));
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
    let r = if is_msi {
        explain_code("msi", code)
    } else if code == 0 {
        Ok(0)
    } else {
        Err(format!("제거 프로그램이 오류 코드 {code}로 끝남"))
    };
    log(&app, &format!("제거 {} {id} (코드 {code})", if r.is_ok() { "완료" } else { "실패" }));
    r
}

// ───────────────────────── 실행·실행 중 확인 ─────────────────────────

/// 설치된 프로그램 실행(검색해서 찾은 실행 파일만)
#[tauri::command]
fn launch(app: AppHandle, id: String, detect: Option<Detect>) -> Result<(), String> {
    let r = scan_installed(vec![ProgReq { id: id.clone(), detect }]);
    let p = r
        .get(&id)
        .and_then(|i| i.exe_path.clone())
        .ok_or("실행 파일을 찾지 못함 — ⋯ 메뉴에서 '최신 버전 다시 설치'")?;
    let path = PathBuf::from(&p);
    let mut cmd = Command::new(&path);
    if let Some(dir) = path.parent() {
        cmd.current_dir(dir);
    }
    cmd.spawn().map_err(|e| format!("실행하지 못함: {e}"))?;
    log(&app, &format!("실행 {id}"));
    Ok(())
}

fn image_name(detect: &Option<Detect>) -> Option<String> {
    detect.as_ref().and_then(exe_file_name)
}

/// 켜져 있는지: 윈도 프로세스 목록을 직접 봄(tasklist 를 띄우면 한 번에 수백 ms 이상 걸림)
#[cfg(windows)]
fn running(image: &str) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    let want = image.to_lowercase();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return false;
        }
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        let mut ok = Process32FirstW(snap, &mut e) != 0;
        while ok {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..n]).to_lowercase() == want {
                found = true;
                break;
            }
            ok = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
        found
    }
}
#[cfg(not(windows))]
fn running(_image: &str) -> bool {
    false
}

/// 프로그램이 켜져 있는지(업데이트·제거 전에 확인)
#[tauri::command]
async fn is_running(detect: Option<Detect>) -> bool {
    match image_name(&detect) {
        Some(n) => tauri::async_runtime::spawn_blocking(move || running(&n)).await.unwrap_or(false),
        None => false,
    }
}

/// 프로그램 닫기: 먼저 '닫기' 요청(저장 묻는 창이 뜰 수 있음), force면 강제 종료. 10초 안에 닫히면 true
#[tauri::command]
async fn close_program(app: AppHandle, id: String, detect: Option<Detect>, force: bool) -> Result<bool, String> {
    let Some(n) = image_name(&detect) else { return Ok(true) };
    log(&app, &format!("닫기 요청 {id}{}", if force { " (강제)" } else { "" }));
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        {
            let mut c = Command::new("taskkill");
            no_window(&mut c).args(["/IM", n.as_str()]);
            if force {
                c.arg("/F");
            }
            let _ = c.output();
        }
        for _ in 0..20 {
            if !running(&n) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        !running(&n)
    })
    .await
    .map_err(|e| e.to_string())
}

/// 런처 자신의 새 버전: 받아서 무인 설치(/P 진행 창만 표시)를 띄우고 런처는 닫음.
/// 설치 프로그램은 /R 옵션으로 설치가 끝나면 런처를 다시 켬
#[tauri::command]
async fn self_update(app: AppHandle, ver: VersionReq) -> Result<(), String> {
    run_self_update(&app, &ver, false).await
}

/// silent: 화면 없이 설치하고 알림 영역으로 다시 켬(런처 자동 업데이트)
async fn run_self_update(app: &AppHandle, ver: &VersionReq, silent: bool) -> Result<(), String> {
    log(app, &format!("런처 업데이트 시작 v{}{}", ver.version, if silent { " (자동)" } else { "" }));
    let path = match download(app, "feather-launcher", ver).await {
        Ok(p) => p,
        Err(e) => {
            log(app, &format!("런처 업데이트 받기 실패: {e}"));
            return Err(e);
        }
    };
    let args = if silent {
        vec!["/S".to_string(), "/R".into(), "/ARGS".into(), "--background".into()]
    } else {
        self_update_args(&ver.args)
    };
    emit(app, "feather-launcher", "install", 0, 0);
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

// ───────────────────────── 작업 기록 ─────────────────────────

/// 유닉스 초 → 한국 시간 "YYYY-MM-DD HH:MM:SS"
fn stamp_at(secs: u64) -> String {
    let t = secs + 9 * 3600;
    let days = (t / 86400) as i64;
    let sod = t % 86400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", sod / 3600, (sod % 3600) / 60, sod % 60)
}

fn log_path(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_local_data_dir().ok().map(|d| d.join("launcher.log"))
}

/// 설치·업데이트·오류를 기록(문제가 생겼을 때 원인 확인용, 512KB 넘으면 한 번 돌려씀)
fn log(app: &AppHandle, msg: &str) {
    let Some(p) = log_path(app) else { return };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(&p).map(|m| m.len() > 512 * 1024).unwrap_or(false) {
        let _ = std::fs::rename(&p, p.with_extension("old.log"));
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{} v{} {}", stamp_at(now_secs()), app.package_info().version, msg);
    }
}

#[tauri::command]
fn open_log_dir(app: AppHandle) -> Result<(), String> {
    let p = log_path(&app).ok_or("기록 폴더를 찾지 못함")?;
    let dir = p.parent().ok_or("기록 폴더를 찾지 못함")?.to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        Command::new("explorer").arg(&dir).spawn().map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    {
        Command::new("xdg-open").arg(&dir).spawn().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 받아 둔 설치 파일 정리: 받다 만 파일, 3일 지난 파일
fn clean_work_dir() {
    let Ok(dir) = work_dir() else { return };
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map(|d| d.as_secs() > 3 * 86400)
            .unwrap_or(false);
        let part = p.extension().map(|x| x == "part").unwrap_or(false);
        if old || part {
            let _ = std::fs::remove_file(&p);
        }
    }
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
    /// 런처 새 버전은 화면을 안 볼 때 알아서 설치
    #[serde(default = "yes")]
    auto_self: bool,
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
    /// 새 버전에서 바뀐 점(첫 줄)
    #[serde(default)]
    note: String,
}

#[derive(Serialize, Clone, Default, Debug)]
struct Summary {
    /// 설치된 프로그램 중 새 버전이 있는 것
    updates: Vec<Item>,
    /// 목록에 새로 올라온 프로그램(설치 안 됨)
    fresh: Vec<Item>,
    /// 런처 자신의 새 버전
    launcher: Option<String>,
    launcher_note: String,
    #[serde(skip)]
    launcher_req: Option<VersionReq>,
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
    auto_self: bool,
    last_check: u64,
    updated_from: Option<String>,
    summary: Summary,
}

fn settings_view(app: &AppHandle) -> SettingsView {
    let st = app.state::<Shared>();
    let s = st.settings.lock().unwrap().clone();
    let updated_from = st.updated_from.lock().unwrap().clone();
    let summary = st.summary.lock().unwrap().clone();
    SettingsView { autostart: s.autostart, notify: s.notify, auto_self: s.auto_self, last_check: s.last_check, updated_from, summary }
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
        "auto_self" => st.settings.lock().unwrap().auto_self = on,
        _ => return Err("알 수 없는 설정".into()),
    }
    st.save();
    if key == "autostart" || key == "notify" {
        if let Some(items) = app.try_state::<TrayItems>() {
            let item = if key == "autostart" { &items.auto } else { &items.notify };
            let _ = item.set_checked(on);
        }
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
    let cat = fetch_and_save(app, CATALOG_URL).await?;
    let progs = cat.get("programs").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let cur = app.package_info().version.to_string();
    let mut reqs = Vec::new();
    let mut meta: Vec<(String, String, String, String)> = Vec::new();
    let mut launcher = None;
    let mut launcher_note = String::new();
    let mut launcher_req = None;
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
                    launcher_note = first_note(&p["versions"][0]);
                    launcher_req = serde_json::from_value::<VersionReq>(p["versions"][0].clone()).ok();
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
        meta.push((id, p["name"].as_str().unwrap_or("").to_string(), latest, first_note(&p["versions"][0])));
    }
    let ins = tauri::async_runtime::spawn_blocking(move || scan_installed(reqs))
        .await
        .map_err(|e| e.to_string())?;

    let st = app.state::<Shared>();
    let mut sum = Summary { launcher, launcher_note, launcher_req, checked_at: now_secs(), ..Default::default() };
    {
        let mut s = st.settings.lock().unwrap();
        let first = s.seen.is_empty();
        for (id, name, latest, note) in meta {
            if let Some(i) = ins.get(&id) {
                if i.installed {
                    if let Some(v) = &i.version {
                        if cmp_ver(v, &latest) == Ordering::Less {
                            sum.updates.push(Item { id: id.clone(), name: name.clone(), from: v.clone(), to: latest.clone(), note: note.clone() });
                        }
                    }
                } else if !first && !s.seen.contains(&id) {
                    sum.fresh.push(Item { id: id.clone(), name: name.clone(), from: String::new(), to: latest.clone(), note: note.clone() });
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

/// catalog 버전 항목의 notes(문자열 또는 문자열 배열)에서 첫 줄
fn first_note(v: &serde_json::Value) -> String {
    match &v["notes"] {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(a) => a.first().and_then(|x| x.as_str()).unwrap_or("").to_string(),
        _ => String::new(),
    }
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
                line2: if sum.launcher_note.is_empty() { String::new() } else { format!("바뀐 점: {}", sum.launcher_note) },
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
            line2: if upd.len() == 1 && !upd[0].note.is_empty() {
                format!("바뀐 점: {}", upd[0].note)
            } else {
                "깃털 런처에서 바로 업데이트할 수 있음".into()
            },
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
    let sum = match r {
        Ok(s) => s,
        Err(e) => {
            log(app, &format!("새 버전 확인 실패: {e}"));
            return Err(e);
        }
    };
    log(
        app,
        &format!(
            "새 버전 확인: 업데이트 {}개, 새 프로그램 {}개{}",
            sum.updates.len(),
            sum.fresh.len(),
            sum.launcher.as_ref().map(|v| format!(", 런처 새 버전 v{v}")).unwrap_or_default()
        ),
    );
    update_tray(app, &sum);
    let _ = app.emit("fl-check", &sum);

    // 런처 자동 업데이트: 창이 숨어 있고 다른 설치 작업이 없을 때, 같은 버전은 하루 한 번만 시도
    if let (Some(v), Some(req)) = (&sum.launcher, &sum.launcher_req) {
        let hidden = !app
            .get_webview_window("main")
            .map(|w| w.is_visible().unwrap_or(false))
            .unwrap_or(false);
        let go = {
            let mut s = st.settings.lock().unwrap();
            s.auto_self && hidden && !BUSY.load(AtomicOrdering::SeqCst) && mark(&mut s, &format!("auto-self@{v}"), day_no())
        };
        if go {
            st.save();
            if run_self_update(app, req, true).await.is_ok() {
                return Ok(sum);
            }
        }
    }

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

/// 창을 새로 만들었고 화면이 다 그리면 보여 줄 차례 — 빈 창이 먼저 뜨지 않게
static SHOW_PENDING: AtomicBool = AtomicBool::new(false);
/// 창(웹뷰)을 만드는 중 — 두 번 만들지 않게
static CREATING: AtomicBool = AtomicBool::new(false);
/// 화면(웹 페이지)이 다 떠서 이벤트를 받을 수 있음
static PAGE_READY: AtomicBool = AtomicBool::new(false);
/// 창을 알림 영역으로 숨긴 시각(초) — 0이면 보이는 중이거나 창 없음
static HIDDEN_AT: AtomicU64 = AtomicU64::new(0);
/// 화면이 아직 없을 때 고른 알림 동작(모두 업데이트 등) — 화면이 다 뜨면 이어서 함
static PENDING_ACTION: Mutex<Option<String>> = Mutex::new(None);
/// 창을 숨긴 뒤 이만큼(초) 지나면 화면(웹뷰)을 닫아 메모리 반납 — 다시 열면 저장해 둔 목록으로 바로 그림
const FREE_AFTER: u64 = 300;

/// 화면이 첫 목록을 다 그렸음 → 창을 보여 줌. 그사이 고른 알림 동작이 있으면 돌려줌
#[tauri::command]
fn ui_ready(app: AppHandle) -> Option<String> {
    PAGE_READY.store(true, AtomicOrdering::SeqCst);
    if SHOW_PENDING.load(AtomicOrdering::SeqCst) {
        show_main(&app);
    }
    PENDING_ACTION.lock().unwrap().take()
}

fn show_main(app: &AppHandle) {
    HIDDEN_AT.store(0, AtomicOrdering::SeqCst);
    if let Some(w) = app.get_webview_window("main") {
        SHOW_PENDING.store(false, AtomicOrdering::SeqCst);
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    } else {
        open_main(app);
    }
}

/// 창(웹뷰)을 새로 만듦 — 숨긴 채 만들고, 화면이 다 그리면(ui_ready) 보여 줌(늦어도 2.5초 뒤)
fn open_main(app: &AppHandle) {
    SHOW_PENDING.store(true, AtomicOrdering::SeqCst);
    if CREATING.swap(true, AtomicOrdering::SeqCst) {
        return;
    }
    PAGE_READY.store(false, AtomicOrdering::SeqCst);
    let h = app.clone();
    // 윈도에서는 이벤트 처리 중(주 스레드)에 창을 만들면 멈출 수 있어 다른 스레드에서 만듦
    tauri::async_runtime::spawn(async move {
        let made = if h.get_webview_window("main").is_some() {
            Ok(())
        } else {
            match h.config().app.windows.iter().find(|w| w.label == "main").cloned() {
                Some(cfg) => tauri::WebviewWindowBuilder::from_config(&h, &cfg)
                    .and_then(|b| b.build())
                    .map(|w| {
                        let _ = w.set_title("깃털 런처");
                    })
                    .map_err(|e| e.to_string()),
                None => Err("창 설정을 찾지 못함".to_string()),
            }
        };
        CREATING.store(false, AtomicOrdering::SeqCst);
        if let Err(e) = made {
            log(&h, &format!("창을 만들지 못함: {e}"));
            return;
        }
        tokio::time::sleep(Duration::from_millis(2500)).await;
        if SHOW_PENDING.load(AtomicOrdering::SeqCst) {
            show_main(&h);
        }
    });
}

/// 창을 숨긴 지 FREE_AFTER 지나면 화면(웹뷰)을 닫음 — 설치·제거 중에는 그대로 둠
fn spawn_idle_free(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let at = HIDDEN_AT.load(AtomicOrdering::SeqCst);
            if at == 0 || now_secs().saturating_sub(at) < FREE_AFTER || BUSY.load(AtomicOrdering::SeqCst) {
                continue;
            }
            HIDDEN_AT.store(0, AtomicOrdering::SeqCst);
            if let Some(w) = app.get_webview_window("main") {
                if !w.is_visible().unwrap_or(true) {
                    PAGE_READY.store(false, AtomicOrdering::SeqCst);
                    let _ = w.destroy();
                }
            }
        }
    });
}

/// 알림·트레이 메뉴에서 고른 동작
fn handle_action(app: &AppHandle, action: &str) {
    match action {
        "later" => {}
        "update-all" | "self-update" => {
            if PAGE_READY.load(AtomicOrdering::SeqCst) && app.get_webview_window("main").is_some() {
                show_main(app);
                let _ = app.emit("fl-action", action.to_string());
            } else {
                // 화면이 아직 없음 → 만들고, 다 뜨면(ui_ready) 화면이 이어서 함
                *PENDING_ACTION.lock().unwrap() = Some(action.to_string());
                show_main(app);
            }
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
            // 알림 영역으로 조용히 켜면 화면(웹뷰)을 만들지 않음 — 창을 열 때 만듦
            if !background {
                open_main(&handle);
            }
            spawn_idle_free(handle.clone());
            clean_work_dir();
            log(&handle, &format!("시작{}", if background { " (알림 영역)" } else { "" }));
            // 알림 영역에서 조용히 업데이트된 뒤 다시 켜졌으면 알려 줌
            let (just_updated, notify_on) = {
                let st = handle.state::<Shared>();
                let u = st.updated_from.lock().unwrap().clone();
                let n = st.settings.lock().unwrap().notify;
                (u, n)
            };
            if let Some(from) = just_updated {
                log(&handle, &format!("v{from}에서 업데이트됨"));
                if background && notify_on {
                    show_note(
                        &handle,
                        Note {
                            title: format!("깃털 런처가 v{}로 업데이트됨", handle.package_info().version),
                            line1: format!("이전 v{from} · 알림 영역에서 계속 실행 중"),
                            line2: String::new(),
                            buttons: vec![("열기".into(), "open".into())],
                        },
                    );
                }
            }
            spawn_checker(handle);
            Ok(())
        })
        .on_window_event(|window, event| {
            // 창을 닫으면 끄지 않고 알림 영역으로 숨김
            if let tauri::WindowEvent::Destroyed = event {
                if window.label() == "main" {
                    PAGE_READY.store(false, AtomicOrdering::SeqCst);
                    HIDDEN_AT.store(0, AtomicOrdering::SeqCst);
                }
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    let _ = window.hide();
                    HIDDEN_AT.store(now_secs().max(1), AtomicOrdering::SeqCst);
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
            cached_catalog,
            ui_ready,
            app_version,
            scan_installed,
            install,
            uninstall,
            self_update,
            open_external,
            get_settings,
            set_option,
            check_now,
            launch,
            is_running,
            close_program,
            cancel_download,
            open_log_dir
        ])
        .build(tauri::generate_context!())
        .expect("깃털 런처를 시작하지 못함")
        .run(|_app, event| {
            // 화면(웹뷰)을 닫아도 끝내지 않고 알림 영역에 남음 — '깃털 런처 종료'·업데이트(exit)만 끝냄
            if let tauri::RunEvent::ExitRequested { code: None, api, .. } = event {
                api.prevent_exit();
            }
        });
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
            UninstEntry { name: "깃털 PDF".into(), version: Some("0.4.2".into()), uninstall: None, quiet: None, location: None, icon: None },
            UninstEntry { name: "깃털 플레이어".into(), version: Some("0.4.0".into()), uninstall: None, quiet: None, location: None, icon: None },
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
            updates: vec![Item { id: "feather-pdf".into(), name: "깃털 PDF".into(), from: "0.4.1".into(), to: "0.4.2".into(), note: "형광펜 추가".into() }],
            fresh: vec![Item { id: "feather-view".into(), name: "깃털뷰".into(), from: String::new(), to: "0.5.0".into(), note: String::new() }],
            launcher: Some("0.2.1".into()),
            launcher_note: String::new(),
            launcher_req: None,
            checked_at: 0,
        };
        let n = build_notes(&mut s, &sum, "0.2.0", 100);
        assert_eq!(n.len(), 3);
        assert!(n[0].title.contains("v0.2.1"));
        assert!(n[1].line1.contains("v0.4.1 → v0.4.2"));
        assert!(n[1].line2.contains("형광펜 추가"));
        assert_eq!(build_notes(&mut s, &sum, "0.2.0", 100).len(), 0);
        assert_eq!(build_notes(&mut s, &sum, "0.2.0", 101).len(), 3);
        assert!(s.autostart && s.notify && s.auto_self);
    }
    #[test]
    fn stamps() {
        assert_eq!(stamp_at(0), "1970-01-01 09:00:00");
        assert_eq!(stamp_at(1_796_631_125), "2026-12-07 17:12:05");
        assert_eq!(stamp_at(951_782_400), "2000-02-29 09:00:00");
    }
    #[test]
    fn notes_field() {
        let v: serde_json::Value = serde_json::json!({"notes": ["빠른 미리보기", "퀵메뉴"]});
        assert_eq!(first_note(&v), "빠른 미리보기");
        assert_eq!(first_note(&serde_json::json!({"notes": "한 줄"})), "한 줄");
        assert_eq!(first_note(&serde_json::json!({})), "");
    }
    #[test]
    fn find_exe_paths() {
        let dir = std::env::temp_dir().join("fl-test-exe");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("FeatherX.exe");
        std::fs::write(&exe, b"x").unwrap();
        let d = Detect { names: vec![], exe: Some(r"%LOCALAPPDATA%\Programs\FeatherX\FeatherX.exe".into()), reg_version: None };
        let e = UninstEntry { name: "x".into(), version: None, uninstall: None, quiet: None, location: Some(dir.to_string_lossy().to_string()), icon: None };
        assert_eq!(find_exe(&d, Some(&e)), Some(exe.clone()));
        let e2 = UninstEntry { location: None, icon: Some(format!("\"{}\",0", exe.display())), ..e.clone() };
        assert_eq!(find_exe(&d, Some(&e2)), Some(exe));
    }
    #[test]
    fn quota_page() {
        assert!(looks_quota("<title>Google Drive - Quota exceeded</title>"));
        assert!(!looks_quota("<html>virus scan warning</html>"));
    }
    #[test]
    fn icon_paths() {
        assert_eq!(icon_url("icons/zip.webp").as_deref(), Some("https://knucdragon.github.io/featherx/icons/zip.webp"));
        assert_eq!(icon_url("http://example.com/a.png"), None);
        let dir = Path::new("/tmp/fl-icons");
        let f = icon_file(dir, "https://knucdragon.github.io/featherx/icons/zip.webp");
        assert_eq!(f.extension().and_then(|e| e.to_str()), Some("webp"));
        assert_eq!(f.file_stem().map(|s| s.len()), Some(16));
        assert_eq!(mime_of(&f), "image/webp");
        assert_eq!(icon_file(dir, "https://x.io/a.PNG").extension().and_then(|e| e.to_str()), Some("png"));
        assert_eq!(icon_file(dir, "https://x.io/icon").extension().and_then(|e| e.to_str()), Some("img"));
    }
    #[test]
    fn uuid_attr() {
        let h = r#"<form><input type="hidden" name="id" value="abc"><input type="hidden" name="uuid" value="1234-5678"></form>"#;
        assert_eq!(find_attr(h, "uuid").as_deref(), Some("1234-5678"));
    }
}

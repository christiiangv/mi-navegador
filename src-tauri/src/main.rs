use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex, RwLock,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{
    http::Response,
    webview::{DownloadEvent, NewWindowResponse, PageLoadEvent},
    window::{Color, WindowBuilder},
    AppHandle, LogicalPosition, LogicalSize, Manager, WebviewBuilder, WebviewUrl, WindowEvent,
};

const BAR_HEIGHT: f64 = 114.0;
const SLEEP_TIMEOUT_SECS: u64 = 600;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone, Serialize, Deserialize)]
struct ShortcutLink {
    name: String,
    url: String,
}

#[derive(Clone, Serialize)]
struct AutocompleteSuggestion {
    kind: String,
    title: String,
    url: String,
    inline_domain: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct SavedSessionTab {
    title: String,
    url: String,
    #[serde(default)]
    pinned: bool,
}

fn default_true() -> bool { true }

#[derive(Clone, Serialize, Deserialize)]
struct BrowserConfig {
    accent: String,
    greeting: String,
    adblock: bool,
    https_only: bool,
    #[serde(default)]
    force_dark: bool,
    #[serde(default = "default_true")]
    block_cookies: bool,
    #[serde(default = "default_true")]
    strip_trackers: bool,
    bg_data: String,
    opacity: f64,
    blur: u32,
    links: Vec<ShortcutLink>,
    #[serde(default)]
    bookmarks: Vec<ShortcutLink>,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            accent: "#6366f1".to_string(),
            greeting: "Inicio".to_string(),
            adblock: true,
            https_only: true,
            force_dark: false,
            block_cookies: true,
            strip_trackers: true,
            bg_data: String::new(),
            opacity: 0.4,
            blur: 0,
            links: vec![
                ShortcutLink { name: "Brave Search".into(), url: "https://search.brave.com".into() },
                ShortcutLink { name: "Wikipedia".into(), url: "https://es.wikipedia.org".into() },
                ShortcutLink { name: "GitHub".into(), url: "https://github.com".into() },
                ShortcutLink { name: "YouTube".into(), url: "https://www.youtube.com".into() },
            ],
            bookmarks: vec![
                ShortcutLink { name: "Brave".into(), url: "https://search.brave.com".into() },
                ShortcutLink { name: "Wikipedia".into(), url: "https://es.wikipedia.org".into() },
            ],
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct TabInfo {
    id: String,
    title: String,
    url: String,
    incognito: bool,
    pinned: bool,
    sleeping: bool,
    muted: bool,
    zoom: f64,
    last_active: u64,
}

#[derive(Clone, Serialize)]
struct DownloadItem {
    id: usize,
    filename: String,
    url: String,
    path: String,
    status: String,
    timestamp: u64,
}

#[derive(Clone, Serialize)]
struct TabsPayload {
    tabs: Vec<TabInfo>,
    active_id: String,
    downloads_count: usize,
    force_dark: bool,
}

struct BrowserState {
    tabs: Mutex<Vec<TabInfo>>,
    active_tab: Mutex<String>,
    next_id: AtomicUsize,
    next_dl_id: AtomicUsize,
    blocked_domains: Arc<Vec<&'static str>>,
    blocked_paths: Arc<Vec<&'static str>>,
    dynamic_domains: Arc<RwLock<HashSet<String>>>,
    blocked_count: Arc<AtomicUsize>,
    adblock_enabled: Arc<AtomicBool>,
    https_only: Arc<AtomicBool>,
    force_dark: Arc<AtomicBool>,
    block_cookies: Arc<AtomicBool>,
    strip_trackers: Arc<AtomicBool>,
    video_fullscreen: AtomicBool,
    config: Mutex<BrowserConfig>,
    history: Mutex<Vec<TabInfo>>,
    closed_tabs: Mutex<Vec<TabInfo>>,
    downloads: Mutex<Vec<DownloadItem>>,
}

fn app_data_dir() -> PathBuf {
    let base = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    let dir = base.join("MiNavegadorSeguro");
    let _ = fs::create_dir_all(&dir);
    dir
}

fn config_file_path() -> PathBuf {
    app_data_dir().join("config.json")
}

fn session_file_path() -> PathBuf {
    app_data_dir().join("session.json")
}

fn last_session_file_path() -> PathBuf {
    app_data_dir().join("last_session.json")
}

fn history_file_path() -> PathBuf {
    app_data_dir().join("history.json")
}

fn load_config_from_disk() -> BrowserConfig {
    if let Ok(data) = fs::read_to_string(config_file_path()) {
        if let Ok(cfg) = serde_json::from_str::<BrowserConfig>(&data) {
            return cfg;
        }
    }
    BrowserConfig::default()
}

fn save_config_to_disk(cfg: &BrowserConfig) {
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let _ = fs::write(config_file_path(), json);
    }
}

fn load_session_from_disk() -> Vec<SavedSessionTab> {
    if let Ok(data) = fs::read_to_string(session_file_path()) {
        if let Ok(list) = serde_json::from_str::<Vec<SavedSessionTab>>(&data) {
            return list;
        }
    }
    Vec::new()
}

fn persist_session_tabs(app: &AppHandle) {
    let state = app.state::<BrowserState>();
    let tabs = state.tabs.lock().unwrap().clone();
    let session: Vec<SavedSessionTab> = tabs
        .into_iter()
        .filter(|t| !t.incognito && (t.url.starts_with("https://") || t.pinned))
        .map(|t| SavedSessionTab {
            title: t.title,
            url: t.url,
            pinned: t.pinned,
        })
        .collect();

    if let Ok(json) = serde_json::to_string(&session) {
        let _ = fs::write(session_file_path(), json);
    }
}

fn load_history_from_disk() -> Vec<TabInfo> {
    if let Ok(data) = fs::read_to_string(history_file_path()) {
        if let Ok(list) = serde_json::from_str::<Vec<TabInfo>>(&data) {
            return list;
        }
    }
    Vec::new()
}

fn persist_history_to_disk(hist: &[TabInfo]) {
    if let Ok(json) = serde_json::to_string(hist) {
        let _ = fs::write(history_file_path(), json);
    }
}

fn dynamic_filters_file_path() -> PathBuf {
    app_data_dir().join("dynamic_filters.txt")
}

fn load_dynamic_filters_from_disk() -> HashSet<String> {
    let mut set = HashSet::new();
    if let Ok(content) = fs::read_to_string(dynamic_filters_file_path()) {
        for line in content.lines() {
            let trimmed = line.trim().to_ascii_lowercase();
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                set.insert(trimmed);
            }
        }
    }
    set
}

fn download_and_parse_filter_lists() -> HashSet<String> {
    let sources = [
        "https://pgl.yoyo.org/adservers/serverlist.php?hostformat=hosts&showintro=0&mimetype=plaintext",
        "https://raw.githubusercontent.com/StevenBlack/hosts/master/hosts",
    ];
    let mut domains = HashSet::new();

    for src in sources {
        let mut cmd = Command::new("curl");
        cmd.args(["-s", "-L", "--max-time", "8", "-A", "Mozilla/5.0", src]);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        if let Ok(out) = cmd.output() {
            if out.status.success() && !out.stdout.is_empty() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    let clean = line.split('#').next().unwrap_or("").trim();
                    if clean.is_empty() {
                        continue;
                    }
                    let mut parts = clean.split_whitespace();
                    let first = parts.next().unwrap_or("");
                    let host = if first == "0.0.0.0" || first == "127.0.0.1" {
                        parts.next().unwrap_or("")
                    } else {
                        first
                    };
                    let host_low = host.to_ascii_lowercase();
                    if host_low.contains('.')
                        && host_low != "localhost"
                        && host_low != "localhost.localdomain"
                        && host_low != "broadcasthost"
                        && host_low != "local"
                        && host_low != "0.0.0.0"
                    {
                        domains.insert(host_low);
                    }
                }
            }
        }
    }

    if !domains.is_empty() {
        let mut sorted: Vec<String> = domains.iter().cloned().collect();
        sorted.sort();
        let _ = fs::write(dynamic_filters_file_path(), sorted.join("
"));
    }
    domains
}

fn clean_tracking_params(url_str: &str) -> (String, bool) {
    let Ok(mut parsed) = url_str.parse::<tauri::Url>() else {
        return (url_str.to_string(), false);
    };
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return (url_str.to_string(), false);
    }
    let tracking_keys = [
        "utm_source", "utm_medium", "utm_campaign", "utm_term", "utm_content", "utm_id",
        "fbclid", "gclid", "dclid", "gbraid", "wbraid", "msclkid", "mc_cid", "mc_eid",
        "igshid", "yclid", "_hsenc", "_hsmi", "oly_anon_id", "oly_enc_id", "vero_id",
        "ref_src", "ref_url",
    ];
    let existing: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if existing.is_empty() {
        return (url_str.to_string(), false);
    }
    let filtered: Vec<(String, String)> = existing
        .into_iter()
        .filter(|(k, _)| {
            let kl = k.to_ascii_lowercase();
            !tracking_keys.contains(&kl.as_str())
        })
        .collect();

    let original_count = parsed.query_pairs().count();
    if filtered.len() == original_count {
        return (url_str.to_string(), false);
    }

    if filtered.is_empty() {
        parsed.set_query(None);
    } else {
        let mut qp = parsed.query_pairs_mut();
        qp.clear();
        for (k, v) in filtered {
            qp.append_pair(&k, &v);
        }
    }
    (parsed.to_string(), true)
}

#[inline(always)]
fn is_blocked_url(
    url_str: &str,
    blocked_domains: &[&str],
    blocked_paths: &[&str],
    dynamic_domains: &RwLock<HashSet<String>>,
) -> bool {
    let lower = url_str.to_ascii_lowercase();
    if blocked_domains.iter().any(|&domain| lower.contains(domain))
        || blocked_paths.iter().any(|&path| lower.contains(path))
    {
        return true;
    }
    if let Ok(parsed) = url_str.parse::<tauri::Url>() {
        if let Some(host) = parsed.host_str() {
            let h = host.to_ascii_lowercase();
            if let Ok(dyn_set) = dynamic_domains.try_read() {
                if dyn_set.contains(&h) {
                    return true;
                }
                if let Some(stripped) = h.strip_prefix("www.") {
                    if dyn_set.contains(stripped) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn sort_pinned_first(tabs: &mut Vec<TabInfo>) {
    tabs.sort_by_key(|t| !t.pinned);
}

fn get_payload(app: &AppHandle) -> TabsPayload {
    let state = app.state::<BrowserState>();
    let tabs = state.tabs.lock().unwrap().clone();
    let active_id = state.active_tab.lock().unwrap().clone();
    let downloads_count = state.downloads.lock().unwrap().len();
    let force_dark = state.force_dark.load(Ordering::Relaxed);
    TabsPayload {
        tabs,
        active_id,
        downloads_count,
        force_dark,
    }
}

fn update_tabs_visibility(app: &AppHandle) {
    let payload = get_payload(app);
    let Some(window) = app.get_window("main") else { return };
    let is_video_fs = app
        .state::<BrowserState>()
        .video_fullscreen
        .load(Ordering::Relaxed);
    let top_offset = if is_video_fs { 0.0 } else { BAR_HEIGHT };

    let scale = window.scale_factor().unwrap_or(1.0);
    let phys_size = window.inner_size().unwrap_or(tauri::PhysicalSize::new(1280, 800));
    let width = phys_size.width as f64 / scale;
    let height = (phys_size.height as f64 / scale - top_offset).max(0.0);

    if let Some(ui) = app.get_webview("ui-bar") {
        if is_video_fs {
            let _ = ui.set_position(LogicalPosition::new(0.0, -500.0));
        } else {
            let _ = ui.set_position(LogicalPosition::new(0.0, 0.0));
        }
    }

    for t in payload.tabs {
        if t.sleeping {
            continue;
        }
        if let Some(wv) = app.get_webview(&t.id) {
            if t.id == payload.active_id {
                let _ = wv.set_position(LogicalPosition::new(0.0, top_offset));
                let _ = wv.set_size(LogicalSize::new(width, height));
                let _ = wv.set_focus();
            } else {
                let _ = wv.set_position(LogicalPosition::new(-12000.0, top_offset));
            }
        }
    }
}

fn sync_ui_tabs(app: &AppHandle) {
    let payload = get_payload(app);
    if let Some(ui) = app.get_webview("ui-bar") {
        let json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
        let js = format!("if(window.syncState) window.syncState({});", json);
        let _ = ui.eval(&js);
    }
}

fn apply_tab_runtime_flags(app: &AppHandle, tab_id: &str, muted: bool) {
    let dark = app.state::<BrowserState>().force_dark.load(Ordering::Relaxed);
    if let Some(wv) = app.get_webview(tab_id) {
        let js = format!(
            "if(window.__setTabMuted) window.__setTabMuted({}); if(window.__setForceDark) window.__setForceDark({});",
            muted, dark
        );
        let _ = wv.eval(&js);
    }
}

fn wake_tab_if_sleeping(app: &AppHandle, tab_id: &str) {
    let tab_to_wake = {
        let state = app.state::<BrowserState>();
        let mut tabs = state.tabs.lock().unwrap();
        if let Some(t) = tabs.iter_mut().find(|t| t.id == tab_id) {
            t.last_active = now_secs();
            if t.sleeping {
                t.sleeping = false;
                Some(t.clone())
            } else {
                None
            }
        } else {
            None
        }
    };

    if let Some(t) = tab_to_wake {
        let initial_page = if t.url.ends_with(".html") {
            t.url.as_str()
        } else {
            "start.html"
        };
        if spawn_tab_webview(app, &t.id, initial_page, t.incognito, t.muted).is_ok() {
            if let Some(wv) = app.get_webview(&t.id) {
                let _ = wv.set_zoom(t.zoom);
                if t.url.starts_with("https://") {
                    if let Ok(parsed) = t.url.parse() {
                        let _ = wv.navigate(parsed);
                    }
                }
            }
        }
    }
}

fn open_url_in_new_tab(app: &AppHandle, target_url: String, incognito: bool, background: bool) {
    let new_id = {
        let state = app.state::<BrowserState>();
        let id_num = state.next_id.fetch_add(1, Ordering::Relaxed);
        let id = format!("tab-{}", id_num);
        let mut tabs = state.tabs.lock().unwrap();
        tabs.push(TabInfo {
            id: id.clone(),
            title: "Cargando...".to_string(),
            url: target_url.clone(),
            incognito,
            pinned: false,
            sleeping: false,
            muted: false,
            zoom: 1.0,
            last_active: now_secs(),
        });
        sort_pinned_first(&mut tabs);
        if !background {
            *state.active_tab.lock().unwrap() = id.clone();
        }
        id
    };

    if spawn_tab_webview(app, &new_id, "start.html", incognito, false).is_ok() {
        if let Some(wv) = app.get_webview(&new_id) {
            if let Ok(parsed) = target_url.parse() {
                let _ = wv.navigate(parsed);
            }
        }
        update_tabs_visibility(app);
        sync_ui_tabs(app);
        persist_session_tabs(app);
    }
}

fn percent_decode(input: &str) -> String {
    let mut out = Vec::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn record_history_visit(app: &AppHandle, tab_id: &str, title: String, url_str: String, is_incog: bool) {
    if is_incog || !url_str.starts_with("https://") {
        return;
    }
    let hist_snapshot = {
        let state = app.state::<BrowserState>();
        let mut hist = state.history.lock().unwrap();
        let is_dup = hist.last().map(|h| h.url == url_str).unwrap_or(false);
        if !is_dup {
            hist.push(TabInfo {
                id: tab_id.to_string(),
                title,
                url: url_str,
                incognito: false,
                pinned: false,
                sleeping: false,
                muted: false,
                zoom: 1.0,
                last_active: now_secs(),
            });
            if hist.len() > 250 {
                hist.remove(0);
            }
            Some(hist.clone())
        } else {
            None
        }
    };
    if let Some(h) = hist_snapshot {
        persist_history_to_disk(&h);
    }
}

fn handle_bridge_command(app: &AppHandle, tab_id: &str, url: &tauri::Url) {
    let action = url.path().trim_start_matches('/');
    let query_val = url
        .query_pairs()
        .find(|(k, _)| k == "v")
        .map(|(_, v)| percent_decode(&v))
        .unwrap_or_default();

    let app_c = app.clone();
    let tid = tab_id.to_string();

    match action {
        "blocked_hit" => {
            let count: usize = query_val.parse().unwrap_or(1);
            app.state::<BrowserState>()
                .blocked_count
                .fetch_add(count, Ordering::Relaxed);
        }
        "title" => {
            let clean = query_val.trim();
            if !clean.is_empty() {
                let state = app.state::<BrowserState>();
                let mut tabs = state.tabs.lock().unwrap();
                if let Some(t) = tabs.iter_mut().find(|t| t.id == tid) {
                    if t.title != clean {
                        t.title = clean.chars().take(65).collect();
                        drop(tabs);
                        sync_ui_tabs(app);
                    }
                }
            }
        }
        "spa_url" => {
            let clean_url = query_val.trim().to_string();
            if clean_url.starts_with("https://") {
                let (changed, title, is_incog) = {
                    let state = app.state::<BrowserState>();
                    let mut tabs = state.tabs.lock().unwrap();
                    if let Some(t) = tabs.iter_mut().find(|t| t.id == tid) {
                        if t.url != clean_url {
                            t.url = clean_url.clone();
                            t.last_active = now_secs();
                            (true, t.title.clone(), t.incognito)
                        } else {
                            (false, String::new(), false)
                        }
                    } else {
                        (false, String::new(), false)
                    }
                };
                if changed {
                    record_history_visit(app, &tid, title, clean_url, is_incog);
                    sync_ui_tabs(app);
                    persist_session_tabs(app);
                }
            }
        }
        "video_fs" => {
            let active_fs = query_val == "1";
            app.state::<BrowserState>()
                .video_fullscreen
                .store(active_fs, Ordering::Relaxed);
            if let Some(window) = app.get_window("main") {
                let _ = window.set_fullscreen(active_fs);
            }
            update_tabs_visibility(app);
        }
        "bg_tab" => {
            if query_val.starts_with("https://") || query_val.starts_with("http://") {
                let safe_url = query_val.replacen("http://", "https://", 1);
                let is_incog = app
                    .state::<BrowserState>()
                    .tabs
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|t| t.id == tid)
                    .map(|t| t.incognito)
                    .unwrap_or(false);
                tauri::async_runtime::spawn(async move {
                    open_url_in_new_tab(&app_c, safe_url, is_incog, true);
                });
            }
        }
        "new_tab" => {
            tauri::async_runtime::spawn(async move {
                if create_tab(app_c.clone()).await.is_ok() {
                    sync_ui_tabs(&app_c);
                }
            });
        }
        "incognito_tab" => {
            tauri::async_runtime::spawn(async move {
                if create_incognito_tab(app_c.clone()).await.is_ok() {
                    sync_ui_tabs(&app_c);
                }
            });
        }
        "close_tab" => {
            tauri::async_runtime::spawn(async move {
                let _ = close_tab(app_c.clone(), tid).await;
                sync_ui_tabs(&app_c);
            });
        }
        "reopen_tab" => {
            tauri::async_runtime::spawn(async move {
                reopen_closed_tab(app_c).await;
            });
        }
        "open_history" => {
            tauri::async_runtime::spawn(async move {
                if open_history(app_c.clone()).await.is_ok() {
                    sync_ui_tabs(&app_c);
                }
            });
        }
        "open_downloads" => {
            tauri::async_runtime::spawn(async move {
                if open_downloads(app_c.clone()).await.is_ok() {
                    sync_ui_tabs(&app_c);
                }
            });
        }
        "focus_url" => {
            tauri::async_runtime::spawn(async move {
                focus_url_bar(app_c).await;
            });
        }
        "fullscreen" => {
            tauri::async_runtime::spawn(async move {
                toggle_fullscreen(app_c).await;
            });
        }
        "cycle_tab" => {
            let dir: isize = query_val.parse().unwrap_or(1);
            tauri::async_runtime::spawn(async move {
                cycle_tab(app_c.clone(), dir).await;
                sync_ui_tabs(&app_c);
            });
        }
        "tab_index" => {
            let idx: usize = query_val.parse().unwrap_or(0);
            tauri::async_runtime::spawn(async move {
                switch_tab_index(app_c.clone(), idx).await;
                sync_ui_tabs(&app_c);
            });
        }
        _ => {}
    }
}

fn spawn_tab_webview(
    app: &AppHandle,
    tab_id: &str,
    initial_page: &str,
    incognito: bool,
    initial_muted: bool,
) -> tauri::Result<()> {
    let state = app.state::<BrowserState>();
    let nav_domains = Arc::clone(&state.blocked_domains);
    let nav_paths = Arc::clone(&state.blocked_paths);
    let nav_dyn = Arc::clone(&state.dynamic_domains);
    let res_domains = Arc::clone(&state.blocked_domains);
    let res_paths = Arc::clone(&state.blocked_paths);
    let res_dyn = Arc::clone(&state.dynamic_domains);
    let res_counter = Arc::clone(&state.blocked_count);
    let adblock_nav = Arc::clone(&state.adblock_enabled);
    let adblock_res = Arc::clone(&state.adblock_enabled);
    let https_nav = Arc::clone(&state.https_only);
    let trackers_nav = Arc::clone(&state.strip_trackers);
    let initial_dark = state.force_dark.load(Ordering::Relaxed);
    let initial_cookies = state.block_cookies.load(Ordering::Relaxed);

    let window = app.get_window("main").unwrap();
    let scale = window.scale_factor().unwrap_or(1.0);
    let phys_size = window.inner_size().unwrap_or(tauri::PhysicalSize::new(1280, 800));
    let width = phys_size.width as f64 / scale;
    let height = (phys_size.height as f64 / scale - BAR_HEIGHT).max(0.0);

    let initial_adblock = state.adblock_enabled.load(Ordering::Relaxed);
    let injected_js = format!(
        r#"
        (function() {{
            if (window.__braveShieldLoaded) return;
            window.__braveShieldLoaded = true;
            window.__tabMuted = {initial_muted};
            window.__forceDark = {initial_dark};
            window.__adblockOn = {initial_adblock};
            window.__blockCookies = {initial_cookies};

            const sendCmd = (cmd, val) => {{
                const q = val !== undefined ? '?v=' + encodeURIComponent(String(val)) : '';
                window.location.href = 'https://__tauri_cmd.local/' + cmd + q;
            }};

            let pendingBlocks = 0;
            let blockFlushTimer = null;
            const reportBlocked = (n = 1) => {{
                pendingBlocks += n;
                if (blockFlushTimer) return;
                blockFlushTimer = setTimeout(() => {{
                    const batch = pendingBlocks;
                    pendingBlocks = 0;
                    blockFlushTimer = null;
                    sendCmd('blocked_hit', batch);
                }}, 400);
            }};

            // =========================================================================
            // A. ESCUDO ANTI-POPUNDER Y ANTI-SECUESTO DE CLICS (animeav1, streaming, etc.)
            // =========================================================================
            const AD_POPUP_PATTERNS = [
                'popads', 'popcash', 'propeller', 'hilltopads', 'monetag', 'admaven',
                'clickadu', 'galaksion', 'evadav', 'acint', 'trafficstars', 'juicyads',
                'exosrv', 'tsyndicate', 'realsrv', 'magsrv', 'bidgear', 'adskeeper',
                'mgid', 'taboola', 'outbrain', 'doubleclick', 'googlesyndication',
                'adsterra', 'exoclick', 'trafficjunky', 'richpush', 'onesignal',
                '1xbet', 'bet365', 'caliente', 'casino', 'redirect', 'onclick',
                'offer', 'track.', 'trk.', 'go.', 'out.', 'click.'
            ];

            const isSuspiciousPopupUrl = (rawUrl) => {{
                if (!rawUrl || rawUrl === 'about:blank') return true;
                try {{
                    const u = new URL(rawUrl, location.href);
                    const low = u.href.toLowerCase();
                    if (AD_POPUP_PATTERNS.some(p => low.includes(p))) return true;
                    // En webs de streaming/anime, cualquier popup hacia otro dominio distinto es anuncio
                    if (u.hostname && u.hostname !== location.hostname && !u.hostname.endsWith('.' + location.hostname)) {{
                        return true;
                    }}
                }} catch (e) {{
                    return true;
                }}
                return false;
            }};

            // 1. Bloquear window.open programático (popunders al hacer clic en cualquier sitio)
            const nativeWindowOpen = window.open;
            window.open = function(url, target, features) {{
                if (window.__adblockOn && isSuspiciousPopupUrl(url)) {{
                    reportBlocked(1);
                    return {{
                        closed: false,
                        focus: function() {{}},
                        blur: function() {{}},
                        close: function() {{}},
                        location: {{ href: url || '' }},
                        document: {{ write: function() {{}}, open: function() {{}}, close: function() {{}} }}
                    }};
                }}
                return nativeWindowOpen ? nativeWindowOpen.apply(this, arguments) : null;
            }};

            // 2. Neutralizar capas transparentes trampa (Click-Hijack overlays sobre reproductores)
            const neutraliseClickHijackers = () => {{
                if (!window.__adblockOn || location.protocol.startsWith('tauri')) return;
                const vw = window.innerWidth || 1280;
                const vh = window.innerHeight || 800;
                document.querySelectorAll('div, a, span, ins').forEach(el => {{
                    if (el.__shieldChecked) return;
                    el.__shieldChecked = true;
                    const st = window.getComputedStyle(el);
                    const z = parseInt(st.zIndex, 10) || 0;
                    const isFixedOrAbs = st.position === 'fixed' || st.position === 'absolute';
                    if (!isFixedOrAbs || z < 500) return;

                    const rect = el.getBoundingClientRect();
                    const coversLargeArea = rect.width >= vw * 0.65 && rect.height >= vh * 0.55;
                    const isInvisible = parseFloat(st.opacity) <= 0.05 || st.backgroundColor === 'rgba(0, 0, 0, 0)';
                    const hasNoRealContent = el.children.length === 0 && (el.innerText || '').trim().length === 0;

                    if (coversLargeArea && (isInvisible || (el.tagName === 'A' && hasNoRealContent))) {{
                        el.style.setProperty('display', 'none', 'important');
                        el.style.setProperty('pointer-events', 'none', 'important');
                        reportBlocked(1);
                    }}
                }});
            }};

            // 3. Interceptar clics en fase de captura contra enlaces trampa target="_blank"
            document.addEventListener('click', (e) => {{
                if (!window.__adblockOn) return;
                const a = e.target.closest('a[href]');
                if (a && a.target === '_blank' && isSuspiciousPopupUrl(a.href)) {{
                    e.preventDefault();
                    e.stopImmediatePropagation();
                    reportBlocked(1);
                }}
            }}, true);

            // =========================================================================
            // B. BLOQUEADOR REAL EN YOUTUBE Y TWITCH (Initial HTML + JSON + Fetch + XHR)
            // =========================================================================
            const YT_AD_KEYS = new Set([
                'adPlacements',
                'playerAds',
                'adSlots',
                'adBreakHeartbeatParams',
                'instreamAdBreakRenderer',
                'ad3Module',
                'adRequestConfig',
                'adBreakParams'
            ]);

            const stripYouTubeAdsDeep = (obj, depth = 0) => {{
                if (!obj || typeof obj !== 'object' || depth > 7) return false;
                let stripped = false;
                if (Array.isArray(obj)) {{
                    for (let i = 0; i < obj.length; i++) {{
                        if (stripYouTubeAdsDeep(obj[i], depth + 1)) stripped = true;
                    }}
                    return stripped;
                }}
                for (const k of Object.keys(obj)) {{
                    if (YT_AD_KEYS.has(k)) {{
                        delete obj[k];
                        stripped = true;
                    }} else if (k === 'ptrackingUrl' || k === 'aturl' || k === 'adLoggingData') {{
                        delete obj[k];
                        stripped = true;
                    }} else if (obj[k] && typeof obj[k] === 'object') {{
                        if (stripYouTubeAdsDeep(obj[k], depth + 1)) stripped = true;
                    }}
                }}
                return stripped;
            }};

            // 1. Interceptar ytInitialPlayerResponse y ytInitialData en la carga inicial de YouTube
            if (location.hostname.includes('youtube.com')) {{
                ['ytInitialPlayerResponse', 'ytInitialData'].forEach((propName) => {{
                    let internalVal = window[propName];
                    if (internalVal && typeof internalVal === 'object') {{
                        if (stripYouTubeAdsDeep(internalVal)) reportBlocked(1);
                    }}
                    try {{
                        Object.defineProperty(window, propName, {{
                            configurable: true,
                            enumerable: true,
                            get() {{ return internalVal; }},
                            set(val) {{
                                if (window.__adblockOn && val && typeof val === 'object') {{
                                    if (stripYouTubeAdsDeep(val)) reportBlocked(1);
                                }}
                                internalVal = val;
                            }}
                        }});
                    }} catch (e) {{}}
                }});

                // 2. Interceptar JSON.parse para respuestas internas del reproductor y Shorts
                const nativeJsonParse = JSON.parse;
                JSON.parse = function(text, reviver) {{
                    const res = nativeJsonParse.apply(this, arguments);
                    if (
                        window.__adblockOn &&
                        res &&
                        typeof res === 'object' &&
                        typeof text === 'string' &&
                        (text.includes('adPlacements') || text.includes('playerAds') || text.includes('adSlots'))
                    ) {{
                        if (stripYouTubeAdsDeep(res)) reportBlocked(1);
                    }}
                    return res;
                }};
            }}

            // 3. Interceptar fetch (SPA navigations, /youtubei/v1/player, Twitch .m3u8)
            const nativeFetch = window.fetch;
            if (nativeFetch) {{
                window.fetch = async function(input, init) {{
                    const urlStr = typeof input === 'string' ? input : (input && input.url ? input.url : '');
                    if (window.__adblockOn && urlStr) {{
                        const low = urlStr.toLowerCase();
                        if (
                            low.includes('doubleclick.net') ||
                            low.includes('googlesyndication.com') ||
                            low.includes('googleadservices.com') ||
                            low.includes('/pagead/') ||
                            low.includes('/api/stats/ads') ||
                            low.includes('/ptracking') ||
                            low.includes('spade.twitch.tv') ||
                            low.includes('imasdk.googleapis.com')
                        ) {{
                            reportBlocked(1);
                            return new Response('', {{ status: 200, statusText: 'OK' }});
                        }}

                        if (
                            low.includes('/youtubei/v1/player') ||
                            low.includes('/youtubei/v1/next') ||
                            low.includes('/youtubei/v1/reel/')
                        ) {{
                            const res = await nativeFetch.apply(this, arguments);
                            try {{
                                const data = await res.clone().json();
                                if (stripYouTubeAdsDeep(data)) {{
                                    reportBlocked(1);
                                    return new Response(JSON.stringify(data), {{
                                        status: res.status,
                                        statusText: res.statusText,
                                        headers: res.headers
                                    }});
                                }}
                            }} catch (e) {{}}
                            return res;
                        }}

                        if (low.includes('.m3u8') && (low.includes('ttvnw.net') || low.includes('twitch'))) {{
                            const res = await nativeFetch.apply(this, arguments);
                            try {{
                                const text = await res.clone().text();
                                if (text.includes('stitched-ad') || text.includes('twitch-ad')) {{
                                    reportBlocked(1);
                                    const cleanedLines = text.split('\n').filter(line =>
                                        !line.includes('stitched-ad') &&
                                        !line.includes('twitch-ad') &&
                                        !line.includes('X-TV-TWITCH-AD')
                                    );
                                    return new Response(cleanedLines.join('\n'), {{
                                        status: res.status,
                                        statusText: res.statusText,
                                        headers: res.headers
                                    }});
                                }}
                            }} catch (e) {{}}
                            return res;
                        }}
                    }}
                    return nativeFetch.apply(this, arguments);
                }};
            }}

            // 4. Interceptar XMLHttpRequest para peticiones legacy de YouTube
            const origXhrOpen = XMLHttpRequest.prototype.open;
            XMLHttpRequest.prototype.open = function(method, url) {{
                this.__reqUrl = typeof url === 'string' ? url : '';
                return origXhrOpen.apply(this, arguments);
            }};
            const origXhrSend = XMLHttpRequest.prototype.send;
            XMLHttpRequest.prototype.send = function() {{
                if (window.__adblockOn && this.__reqUrl) {{
                    const low = this.__reqUrl.toLowerCase();
                    if (
                        low.includes('doubleclick.net') ||
                        low.includes('googlesyndication.com') ||
                        low.includes('/pagead/') ||
                        low.includes('/api/stats/ads') ||
                        low.includes('/ptracking')
                    ) {{
                        reportBlocked(1);
                        return;
                    }}
                }}
                return origXhrSend.apply(this, arguments);
            }};

            // 5. Vigilante rápido (150ms) por si YouTube inyecta un anuncio SSAI en el reproductor
            const fastSkipYouTubeAd = () => {{
                if (!window.__adblockOn || !location.hostname.includes('youtube.com')) return;
                const player = document.getElementById('movie_player');
                const adShowing = (player && (player.classList.contains('ad-showing') || player.classList.contains('ad-interrupting')))
                    || document.querySelector('.ad-showing, .ad-interrupting');
                if (adShowing) {{
                    const video = (player && player.querySelector('video')) || document.querySelector('video');
                    if (video) {{
                        video.muted = true;
                        video.playbackRate = 16.0;
                        if (isFinite(video.duration) && video.duration > 0.2) {{
                            try {{ video.currentTime = video.duration - 0.05; }} catch (e) {{}}
                        }}
                    }}
                    const skipSelectors = [
                        '.ytp-ad-skip-button',
                        '.ytp-ad-skip-button-modern',
                        '.ytp-skip-ad-button',
                        'button[id^="skip-button"]'
                    ];
                    for (const sel of skipSelectors) {{
                        const btn = document.querySelector(sel);
                        if (btn) {{
                            btn.click();
                            btn.dispatchEvent(new MouseEvent('pointerdown', {{ bubbles: true }}));
                            btn.dispatchEvent(new MouseEvent('pointerup', {{ bubbles: true }}));
                        }}
                    }}
                }}
            }};
            setInterval(fastSkipYouTubeAd, 150);

            // =========================================================================
            // 1. Sincronización en tiempo real de título y URL en SPAs (YouTube, X, GitHub)
            // =========================================================================
            let lastTitle = '';
            let lastHref = location.href;
            const syncMeta = () => {{
                if (location.protocol.startsWith('tauri')) return;
                if (location.href !== lastHref && location.href.startsWith('https://')) {{
                    lastHref = location.href;
                    sendCmd('spa_url', location.href);
                }}
                if (document.title && document.title !== lastTitle) {{
                    lastTitle = document.title;
                    sendCmd('title', document.title);
                }}
            }};

            const origPush = history.pushState;
            history.pushState = function() {{
                const r = origPush.apply(this, arguments);
                setTimeout(syncMeta, 40);
                return r;
            }};
            const origReplace = history.replaceState;
            history.replaceState = function() {{
                const r = origReplace.apply(this, arguments);
                setTimeout(syncMeta, 40);
                return r;
            }};
            window.addEventListener('popstate', () => setTimeout(syncMeta, 40));
            window.addEventListener('DOMContentLoaded', syncMeta);
            window.addEventListener('load', syncMeta);

            // 2. Pantalla completa real en reproductores de vídeo (YouTube/Twitch/Anime)
            document.addEventListener('fullscreenchange', () => {{
                const isFs = !!document.fullscreenElement;
                sendCmd('video_fs', isFs ? '1' : '0');
            }});

            // 3. Control de silencio por pestaña (Mute)
            const applyMuteToMedia = () => {{
                document.querySelectorAll('video, audio').forEach(m => {{
                    if (m.muted !== window.__tabMuted) m.muted = window.__tabMuted;
                }});
            }};
            window.__setTabMuted = function(state) {{
                window.__tabMuted = !!state;
                applyMuteToMedia();
            }};

            // 4. Modo Oscuro forzado inteligente en páginas blancas
            window.__setForceDark = function(enabled) {{
                window.__forceDark = !!enabled;
                if (location.protocol.startsWith('tauri')) return;
                let st = document.getElementById('__forced_dark_style');
                if (!window.__forceDark) {{
                    if (st) st.remove();
                    return;
                }}
                if (!st) {{
                    st = document.createElement('style');
                    st.id = '__forced_dark_style';
                    st.textContent = `
                        html {{ filter: invert(0.9) hue-rotate(180deg) !important; background: #111 !important; }}
                        img, video, picture, canvas, iframe, [style*="background-image"] {{
                            filter: invert(1) hue-rotate(180deg) !important;
                        }}
                    `;
                    (document.head || document.documentElement).appendChild(st);
                }}
            }};
            if (window.__forceDark) window.__setForceDark(true);

            // 5. Clic central (rueda) sobre enlaces -> pestaña en segundo plano
            document.addEventListener('auxclick', (e) => {{
                if (e.button === 1) {{
                    const a = e.target.closest('a[href]');
                    if (a && a.href && a.href.startsWith('http')) {{
                        e.preventDefault();
                        e.stopPropagation();
                        sendCmd('bg_tab', a.href);
                    }}
                }}
            }}, true);

            // 6. Botones laterales del ratón (Atrás / Adelante)
            window.addEventListener('mouseup', (e) => {{
                if (e.button === 3) {{ e.preventDefault(); window.history.back(); }}
                else if (e.button === 4) {{ e.preventDefault(); window.history.forward(); }}
            }}, true);

            // 7. Buscador interno en página (Ctrl+F)
            window.__toggleFindBar = function() {{
                let box = document.getElementById('__mini_find_box');
                if (box) {{
                    const inp = box.querySelector('input');
                    if (box.style.display === 'none') {{
                        box.style.display = 'flex';
                        inp.focus();
                        inp.select();
                    }} else {{
                        box.style.display = 'none';
                    }}
                    return;
                }}
                box = document.createElement('div');
                box.id = '__mini_find_box';
                box.style.cssText = 'position:fixed;top:12px;right:16px;z-index:2147483647;background:#16161f;border:1px solid rgba(255,255,255,0.16);border-radius:10px;padding:6px 8px;display:flex;align-items:center;gap:6px;box-shadow:0 12px 30px rgba(0,0,0,0.55);font-family:sans-serif;';
                box.innerHTML = `
                    <input type="text" placeholder="Buscar en página..." style="background:#22222e;border:1px solid rgba(255,255,255,0.1);color:#fff;padding:5px 8px;border-radius:6px;font-size:12px;outline:none;width:180px;">
                    <button id="__f_prev" title="Anterior" style="background:#252533;color:#e4e4ec;border:none;border-radius:5px;padding:4px 7px;cursor:pointer;font-size:11px;">▲</button>
                    <button id="__f_next" title="Siguiente" style="background:#252533;color:#e4e4ec;border:none;border-radius:5px;padding:4px 7px;cursor:pointer;font-size:11px;">▼</button>
                    <button id="__f_close" title="Cerrar (Esc)" style="background:transparent;color:#9898a8;border:none;cursor:pointer;font-size:15px;padding:0 4px;">×</button>
                `;
                document.documentElement.appendChild(box);
                const inp = box.querySelector('input');
                const runFind = (backwards) => {{
                    if (inp.value) window.find(inp.value, false, backwards, true, false, true, false);
                }};
                inp.addEventListener('keydown', (ev) => {{
                    if (ev.key === 'Enter') {{ ev.preventDefault(); runFind(ev.shiftKey); }}
                    if (ev.key === 'Escape') {{ box.style.display = 'none'; }}
                }});
                box.querySelector('#__f_prev').onclick = () => runFind(true);
                box.querySelector('#__f_next').onclick = () => runFind(false);
                box.querySelector('#__f_close').onclick = () => {{ box.style.display = 'none'; }};
                inp.focus();
            }};

            // 8. Atajos de teclado completos
            window.addEventListener('keydown', (e) => {{
                const key = e.key.toLowerCase();
                if (e.altKey && e.key === 'ArrowLeft') {{
                    e.preventDefault();
                    window.history.back();
                }} else if (e.altKey && e.key === 'ArrowRight') {{
                    e.preventDefault();
                    window.history.forward();
                }} else if (e.ctrlKey && e.key === 'Tab') {{
                    e.preventDefault();
                    sendCmd('cycle_tab', e.shiftKey ? -1 : 1);
                }} else if (e.ctrlKey && !e.shiftKey && !e.altKey && key >= '1' && key <= '9') {{
                    e.preventDefault();
                    sendCmd('tab_index', parseInt(key, 10) - 1);
                }} else if (e.ctrlKey && e.shiftKey && key === 't') {{
                    e.preventDefault();
                    sendCmd('reopen_tab');
                }} else if (e.ctrlKey && e.shiftKey && key === 'n') {{
                    e.preventDefault();
                    sendCmd('incognito_tab');
                }} else if (e.ctrlKey && key === 't') {{
                    e.preventDefault();
                    sendCmd('new_tab');
                }} else if (e.ctrlKey && key === 'w') {{
                    e.preventDefault();
                    sendCmd('close_tab');
                }} else if (e.ctrlKey && key === 'l') {{
                    e.preventDefault();
                    sendCmd('focus_url');
                }} else if (e.ctrlKey && key === 'h') {{
                    e.preventDefault();
                    sendCmd('open_history');
                }} else if (e.ctrlKey && key === 'j') {{
                    e.preventDefault();
                    sendCmd('open_downloads');
                }} else if (e.ctrlKey && key === 'f') {{
                    e.preventDefault();
                    window.__toggleFindBar();
                }} else if (e.key === 'F11') {{
                    e.preventDefault();
                    sendCmd('fullscreen');
                }} else if ((e.ctrlKey && key === 'r') || e.key === 'F5') {{
                    e.preventDefault();
                    window.location.reload();
                }}
            }}, true);

            // Engaño Anti-Adblock
            try {{
                Object.defineProperty(window, 'canRunAds', {{ value: true, writable: false }});
                Object.defineProperty(window, 'isAdBlockActive', {{ value: false, writable: false }});
                Object.defineProperty(window, 'adblockEnabled', {{ value: false, writable: false }});
                window.google_ad_status = 1;
                window.adsbygoogle = window.adsbygoogle || {{ loaded: true, push: function() {{}} }};
            }} catch (e) {{}}

            // =========================================================================
            // C. BLOQUEADOR AUTOMÁTICO DE BANNERS DE COOKIES
            // =========================================================================
            const dismissCookieBanners = () => {{
                if (!window.__blockCookies || location.protocol.startsWith('tauri')) return;
                if (!document.getElementById('__cookie_shield_css')) {{
                    const st = document.createElement('style');
                    st.id = '__cookie_shield_css';
                    st.textContent = `
                        #onetrust-banner-sdk, #onetrust-consent-sdk, .onetrust-pc-dark-filter,
                        #CybotCookiebotDialog, #CybotCookiebotDialogBodyUnderlay,
                        .cc-window, .cc-banner, .qc-cmp2-container, #qc-cmp2-main,
                        #didomi-host, .didomi-popup-container, .didomi-notice-popup,
                        #truste-consent-track, .evidon-banner, #cookie-law-info-bar,
                        .fc-consent-root, .fc-dialog-overlay,
                        [id*="cookie-banner" i], [id*="cookie-consent" i], [id*="cookie-notice" i],
                        [class*="cookie-banner" i], [class*="cookie-consent" i], [class*="cookie-notice" i],
                        [aria-label*="cookie" i][role="dialog"] {{
                            display: none !important;
                            visibility: hidden !important;
                            opacity: 0 !important;
                            pointer-events: none !important;
                        }}
                    `;
                    (document.head || document.documentElement).appendChild(st);
                }}

                const rejectKeywords = [
                    'rechazar todo', 'rechazar todas', 'rechazar', 'reject all', 'decline all',
                    'deny all', 'solo necesarias', 'solo esenciales', 'only necessary', 'disagree'
                ];
                document.querySelectorAll('button, a[role="button"], input[type="button"]').forEach(btn => {{
                    if (btn.__cookieTried) return;
                    const txt = (btn.innerText || btn.value || '').trim().toLowerCase();
                    if (txt.length > 0 && txt.length <= 28 && rejectKeywords.some(k => txt === k || txt.includes(k))) {{
                        const parentModal = btn.closest('[id*="cookie" i], [class*="cookie" i], [id*="consent" i], [class*="consent" i], [id*="onetrust" i], [id*="didomi" i], [role="dialog"]');
                        if (parentModal) {{
                            btn.__cookieTried = true;
                            try {{ btn.click(); reportBlocked(1); }} catch (e) {{}}
                        }}
                    }}
                }});

                if (document.body && document.body.style.overflow === 'hidden') {{
                    const hasOpenDialog = document.querySelector('dialog[open], [role="dialog"]:not([id*="cookie" i]):not([class*="cookie" i])');
                    if (!hasOpenDialog) {{
                        document.body.style.setProperty('overflow', 'auto', 'important');
                        document.documentElement.style.setProperty('overflow', 'auto', 'important');
                    }}
                }}
            }};

            const injectCSS = () => {{
                if (!window.__adblockOn || document.getElementById('shield-cosmetic-css')) return;
                const style = document.createElement('style');
                style.id = 'shield-cosmetic-css';
                style.textContent = `
                    ins.adsbygoogle, [id^="google_ads_"], [id^="div-gpt-ad"],
                    [id*="taboola"], [id*="outbrain"], .adsbygoogle,
                    .taboola-widget, .outbrain-widget, .OUTBRAIN, .trc_rbox_container,
                    iframe[src*="doubleclick"], iframe[src*="googlesyndication"],
                    iframe[src*="amazon-adsystem"], iframe[src*="popads"],
                    iframe[src*="hilltopads"], iframe[src*="monetag"],
                    div[data-ad-slot], div[data-ad-unit], div[data-testid="ad-banner"],
                    ytd-ad-slot-renderer, ytd-banner-promo-renderer,
                    ytd-in-feed-ad-layout-renderer, ytd-promoted-sparkles-web-renderer,
                    ytd-display-ad-renderer, ytd-statement-banner-renderer,
                    #masthead-ad, #player-ads, .ytp-ad-module, .ytp-ad-overlay-container,
                    .stream-display-ad, [data-a-target="video-ad-label"],
                    [data-a-target="video-ad-countdown"] {{
                        display: none !important; visibility: hidden !important;
                        opacity: 0 !important; pointer-events: none !important;
                        height: 0 !important; min-height: 0 !important; max-height: 0 !important;
                    }}
                `;
                (document.head || document.documentElement).appendChild(style);
            }};
            injectCSS();

            const cleanDynamicAds = () => {{
                syncMeta();
                applyMuteToMedia();
                if (window.__forceDark) window.__setForceDark(true);
                dismissCookieBanners();
                if (!window.__adblockOn) return;

                neutraliseClickHijackers();

                // Respaldo instantáneo para cualquier anuncio que logre colarse en YouTube/Twitch
                const adShowing = document.querySelector('.ad-showing, .ad-interrupting');
                if (adShowing) {{
                    const video = document.querySelector('video');
                    if (video && isFinite(video.duration) && video.duration > 0) {{
                        video.muted = true;
                        video.currentTime = video.duration;
                    }}
                    const skipBtn = document.querySelector('.ytp-ad-skip-button, .ytp-ad-skip-button-modern, .ytp-skip-ad-button');
                    if (skipBtn) skipBtn.click();
                    reportBlocked(1);
                }}
            }};

            let cleanTimer = null;
            const observer = new MutationObserver(() => {{
                if (cleanTimer) return;
                cleanTimer = setTimeout(() => {{
                    cleanTimer = null;
                    injectCSS();
                    cleanDynamicAds();
                }}, 220);
            }});
            if (document.documentElement) {{
                observer.observe(document.documentElement, {{ childList: true, subtree: true }});
            }}
        }})();
        "#,
        initial_muted = initial_muted,
        initial_dark = initial_dark,
        initial_adblock = initial_adblock,
        initial_cookies = initial_cookies
    );

    let app_nav = app.clone();
    let app_newwin = app.clone();
    let app_load = app.clone();
    let app_dl = app.clone();
    let tid_nav = tab_id.to_string();
    let tid_newwin = tab_id.to_string();

    let mut builder = WebviewBuilder::new(tab_id, WebviewUrl::App(initial_page.into()))
        .background_color(Color(11, 11, 15, 255))
        .zoom_hotkeys_enabled(true)
        .initialization_script(&injected_js);

    if incognito {
        builder = builder.incognito(true);
    }

    let webview = builder
        .on_page_load(move |_wv, payload| {
            let is_loading = matches!(payload.event(), PageLoadEvent::Started);
            if let Some(ui) = app_load.get_webview("ui-bar") {
                let js = format!("if(window.setLoading) window.setLoading({});", is_loading);
                let _ = ui.eval(&js);
            }
        })
        .on_new_window(move |url, _features| {
            let url_str = url.as_str().to_string();
            let state = app_newwin.state::<BrowserState>();
            let shield_on = state.adblock_enabled.load(Ordering::Relaxed);

            if shield_on {
                let blocked_by_list = is_blocked_url(&url_str, &state.blocked_domains, &state.blocked_paths, &state.dynamic_domains);
                let current_host = state
                    .tabs
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|t| t.id == tid_newwin)
                    .and_then(|t| t.url.parse::<tauri::Url>().ok())
                    .and_then(|u| u.host_str().map(|h| h.to_string()));
                let target_host = url.host_str().map(|h| h.to_string());
                let is_external_popup = match (&current_host, &target_host) {
                    (Some(c), Some(t)) => c != t && !t.ends_with(&format!(".{}", c)),
                    _ => true,
                };

                if blocked_by_list || is_external_popup || !url_str.starts_with("https://") {
                    state.blocked_count.fetch_add(1, Ordering::Relaxed);
                    return NewWindowResponse::Deny;
                }
            }

            if url_str.starts_with("https://") {
                let app_clone = app_newwin.clone();
                tauri::async_runtime::spawn(async move {
                    open_url_in_new_tab(&app_clone, url_str, incognito, false);
                });
            }
            NewWindowResponse::Deny
        })
        .on_download(move |_webview, event| {
            match event {
                DownloadEvent::Requested { url, destination } => {
                    let clean_name = url
                        .path_segments()
                        .and_then(|s| s.last())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("descarga")
                        .to_string();

                    let final_path = if let Some(downloads_dir) = dirs_download_path() {
                        downloads_dir.join(&clean_name)
                    } else {
                        PathBuf::from(&clean_name)
                    };
                    *destination = final_path.clone();

                    let state = app_dl.state::<BrowserState>();
                    let dl_id = state.next_dl_id.fetch_add(1, Ordering::Relaxed);
                    let mut dls = state.downloads.lock().unwrap();
                    dls.insert(
                        0,
                        DownloadItem {
                            id: dl_id,
                            filename: clean_name,
                            url: url.to_string(),
                            path: final_path.to_string_lossy().to_string(),
                            status: "downloading".to_string(),
                            timestamp: now_secs(),
                        },
                    );
                    if dls.len() > 50 {
                        dls.pop();
                    }
                    drop(dls);
                    sync_ui_tabs(&app_dl);
                }
                DownloadEvent::Finished { url, path, success } => {
                    let state = app_dl.state::<BrowserState>();
                    let mut dls = state.downloads.lock().unwrap();
                    if let Some(item) = dls.iter_mut().find(|d| d.url == url.as_str() && d.status == "downloading") {
                        item.status = if success { "completed".into() } else { "failed".into() };
                        if let Some(p) = path {
                            item.path = p.to_string_lossy().to_string();
                        }
                    }
                    drop(dls);
                    sync_ui_tabs(&app_dl);
                }
                _ => {}
            }
            true
        })
        .on_navigation(move |url| {
            let url_str = url.as_str();

            if url.host_str() == Some("__tauri_cmd.local") {
                handle_bridge_command(&app_nav, &tid_nav, url);
                return false;
            }

            let is_local = url_str.starts_with("tauri://") || url_str.contains("tauri.localhost");

            if !is_local && https_nav.load(Ordering::Relaxed) && url.scheme() == "http" {
                return false;
            }
            if !is_local
                && adblock_nav.load(Ordering::Relaxed)
                && is_blocked_url(url_str, &nav_domains, &nav_paths, &nav_dyn)
            {
                return false;
            }

            if !is_local && trackers_nav.load(Ordering::Relaxed) {
                let (cleaned_url, was_stripped) = clean_tracking_params(url_str);
                if was_stripped {
                    let app_redir = app_nav.clone();
                    let tid_redir = tid_nav.clone();
                    app_nav.state::<BrowserState>().blocked_count.fetch_add(1, Ordering::Relaxed);
                    tauri::async_runtime::spawn(async move {
                        if let Some(wv) = app_redir.get_webview(&tid_redir) {
                            if let Ok(parsed) = cleaned_url.parse() {
                                let _ = wv.navigate(parsed);
                            }
                        }
                    });
                    return false;
                }
            }

            let (new_title, is_incog) = {
                let state = app_nav.state::<BrowserState>();
                let mut tabs = state.tabs.lock().unwrap();
                let mut title = String::new();
                let mut incog = false;

                if let Some(tab) = tabs.iter_mut().find(|t| t.id == tid_nav) {
                    tab.url = url_str.to_string();
                    tab.last_active = now_secs();
                    incog = tab.incognito;
                    title = if url_str.contains("settings.html") {
                        "Ajustes".to_string()
                    } else if url_str.contains("history.html") {
                        "Historial".to_string()
                    } else if url_str.contains("downloads.html") {
                        "Descargas".to_string()
                    } else if url_str.contains("start.html") {
                        if tab.incognito { "Incógnito".to_string() } else { "Inicio".to_string() }
                    } else {
                        url.host_str()
                            .unwrap_or("Web")
                            .trim_start_matches("www.")
                            .to_string()
                    };
                    tab.title = title.clone();
                }
                (title, incog)
            };

            record_history_visit(&app_nav, &tid_nav, new_title, url_str.to_string(), is_incog);
            sync_ui_tabs(&app_nav);
            persist_session_tabs(&app_nav);
            true
        })
        .on_web_resource_request(move |request, response| {
            if !adblock_res.load(Ordering::Relaxed) {
                return;
            }
            let uri = request.uri().to_string();
            if !uri.starts_with("http") {
                return;
            }
            if is_blocked_url(&uri, &res_domains, &res_paths, &res_dyn) {
                res_counter.fetch_add(1, Ordering::Relaxed);
                let is_js = uri.contains(".js") || uri.contains("script") || uri.contains("pagead");
                if is_js {
                    *response = Response::builder()
                        .status(200)
                        .header("Content-Type", "application/javascript")
                        .body(b"window.canRunAds=true;".to_vec().into())
                        .unwrap();
                } else {
                    *response = Response::builder()
                        .status(200)
                        .body(Vec::new().into())
                        .unwrap();
                }
            }
        });

    window.add_child(
        webview,
        LogicalPosition::new(0.0, BAR_HEIGHT),
        LogicalSize::new(width, height),
    )?;

    Ok(())
}

fn dirs_download_path() -> Option<PathBuf> {
    std::env::var("USERPROFILE")
        .ok()
        .map(|home| PathBuf::from(home).join("Downloads"))
}

#[tauri::command]
async fn set_ui_bar_height(app: AppHandle, height: f64) {
    let Some(window) = app.get_window("main") else { return };
    let scale = window.scale_factor().unwrap_or(1.0);
    let phys_size = window.inner_size().unwrap_or(tauri::PhysicalSize::new(1280, 800));
    let width = phys_size.width as f64 / scale;
    if let Some(ui) = app.get_webview("ui-bar") {
        let _ = ui.set_size(LogicalSize::new(width, height.max(BAR_HEIGHT)));
    }
}

fn url_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn fetch_live_search_suggestions(query: &str) -> Vec<String> {
    let encoded = url_encode_query(query);
    let endpoints = [
        format!("https://search.brave.com/api/suggest?q={}", encoded),
        format!("https://ac.duckduckgo.com/ac/?q={}&type=list", encoded),
    ];

    for ep in endpoints {
        let mut cmd = Command::new("curl");
        cmd.args(["-s", "-L", "--max-time", "2", "-A", "Mozilla/5.0", &ep]);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        if let Ok(output) = cmd.output() {
            if output.status.success() && !output.stdout.is_empty() {
                if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
                    if let Some(arr) = val.as_array().and_then(|a| a.get(1)).and_then(|v| v.as_array()) {
                        let list: Vec<String> = arr
                            .iter()
                            .filter_map(|item| item.as_str().map(|s| s.to_string()))
                            .filter(|s| !s.is_empty())
                            .take(5)
                            .collect();
                        if !list.is_empty() {
                            return list;
                        }
                    }
                }
            }
        }
    }
    Vec::new()
}

#[tauri::command]
async fn get_omnibox_suggestions(app: AppHandle, query: String) -> Vec<AutocompleteSuggestion> {
    let trimmed = query.trim();
    let q = trimmed.to_ascii_lowercase();
    if q.is_empty() {
        return Vec::new();
    }

    let mut candidate_domains: Vec<String> = vec![
        "youtube.com".into(),
        "github.com".into(),
        "wikipedia.org".into(),
        "twitch.tv".into(),
        "search.brave.com".into(),
        "reddit.com".into(),
        "x.com".into(),
        "netflix.com".into(),
        "amazon.es".into(),
        "animeav1.com".into(),
    ];

    let mut local_results = Vec::new();
    let mut seen_urls = HashSet::new();

    {
        let state = app.state::<BrowserState>();
        let cfg = state.config.lock().unwrap();
        for b in &cfg.bookmarks {
            if let Ok(u) = b.url.parse::<tauri::Url>() {
                if let Some(h) = u.host_str() {
                    candidate_domains.push(h.trim_start_matches("www.").to_ascii_lowercase());
                }
            }
            if b.name.to_ascii_lowercase().contains(&q) || b.url.to_ascii_lowercase().contains(&q) {
                if seen_urls.insert(b.url.clone()) {
                    local_results.push(AutocompleteSuggestion {
                        kind: "bookmark".into(),
                        title: b.name.clone(),
                        url: b.url.clone(),
                        inline_domain: None,
                    });
                }
            }
        }
    }

    {
        let state = app.state::<BrowserState>();
        let hist = state.history.lock().unwrap();
        for h in hist.iter().rev() {
            if let Ok(u) = h.url.parse::<tauri::Url>() {
                if let Some(host) = u.host_str() {
                    candidate_domains.push(host.trim_start_matches("www.").to_ascii_lowercase());
                }
            }
            if local_results.len() < 4
                && (h.title.to_ascii_lowercase().contains(&q) || h.url.to_ascii_lowercase().contains(&q))
            {
                if seen_urls.insert(h.url.clone()) {
                    local_results.push(AutocompleteSuggestion {
                        kind: "history".into(),
                        title: h.title.clone(),
                        url: h.url.clone(),
                        inline_domain: None,
                    });
                }
            }
        }
    }

    let clean_q = q.trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.");
    let inline_match = if !clean_q.contains(' ') && clean_q.len() >= 2 {
        candidate_domains
            .into_iter()
            .find(|d| d.starts_with(clean_q) && d.len() > clean_q.len())
    } else {
        None
    };

    let q_for_web = trimmed.to_string();
    let web_terms = tauri::async_runtime::spawn_blocking(move || fetch_live_search_suggestions(&q_for_web))
        .await
        .unwrap_or_default();

    let mut results = local_results;
    for term in web_terms {
        if results.len() >= 7 {
            break;
        }
        let search_url = format!("https://search.brave.com/search?q={}", url_encode_query(&term));
        if seen_urls.insert(search_url.clone()) {
            results.push(AutocompleteSuggestion {
                kind: "search".into(),
                title: term,
                url: search_url,
                inline_domain: None,
            });
        }
    }

    if let Some(dom) = inline_match {
        if let Some(first) = results.first_mut() {
            first.inline_domain = Some(dom);
        } else {
            results.push(AutocompleteSuggestion {
                kind: "domain".into(),
                title: dom.clone(),
                url: format!("https://{}", dom),
                inline_domain: Some(dom),
            });
        }
    }

    results.truncate(7);
    results
}

#[tauri::command]
async fn toggle_force_dark(app: AppHandle) -> TabsPayload {
    let next_val = {
        let state = app.state::<BrowserState>();
        let prev = state.force_dark.load(Ordering::Relaxed);
        let next = !prev;
        state.force_dark.store(next, Ordering::Relaxed);
        let mut cfg = state.config.lock().unwrap();
        cfg.force_dark = next;
        save_config_to_disk(&cfg);
        next
    };

    let tabs = app.state::<BrowserState>().tabs.lock().unwrap().clone();
    for t in tabs {
        if !t.sleeping {
            if let Some(wv) = app.get_webview(&t.id) {
                let js = format!("if(window.__setForceDark) window.__setForceDark({});", next_val);
                let _ = wv.eval(&js);
            }
        }
    }
    get_payload(&app)
}

#[tauri::command]
async fn toggle_mute_tab(app: AppHandle, id: String) -> TabsPayload {
    let new_muted = {
        let state = app.state::<BrowserState>();
        let mut tabs = state.tabs.lock().unwrap();
        let mut val = false;
        if let Some(t) = tabs.iter_mut().find(|t| t.id == id) {
            t.muted = !t.muted;
            val = t.muted;
        }
        val
    };
    apply_tab_runtime_flags(&app, &id, new_muted);
    get_payload(&app)
}

#[tauri::command]
async fn get_config(app: AppHandle) -> BrowserConfig {
    app.state::<BrowserState>().config.lock().unwrap().clone()
}

#[tauri::command]
async fn save_config(app: AppHandle, config: BrowserConfig) {
    let dark_val = config.force_dark;
    let cookies_val = config.block_cookies;
    {
        let state = app.state::<BrowserState>();
        state.adblock_enabled.store(config.adblock, Ordering::Relaxed);
        state.https_only.store(config.https_only, Ordering::Relaxed);
        state.force_dark.store(dark_val, Ordering::Relaxed);
        state.block_cookies.store(cookies_val, Ordering::Relaxed);
        state.strip_trackers.store(config.strip_trackers, Ordering::Relaxed);
        *state.config.lock().unwrap() = config.clone();
    }
    save_config_to_disk(&config);

    let tabs = app.state::<BrowserState>().tabs.lock().unwrap().clone();
    for t in tabs {
        if !t.sleeping {
            if let Some(wv) = app.get_webview(&t.id) {
                let js = format!(
                    "window.__blockCookies = {}; if(window.applyCustomTheme) window.applyCustomTheme(); if(window.__setForceDark) window.__setForceDark({});",
                    cookies_val, dark_val
                );
                let _ = wv.eval(&js);
            }
        }
    }
    if let Some(ui) = app.get_webview("ui-bar") {
        let _ = ui.eval("if(window.applyBarPreferences) window.applyBarPreferences();");
    }
    sync_ui_tabs(&app);
}

#[tauri::command]
async fn toggle_bookmark(app: AppHandle, name: String, url: String) -> BrowserConfig {
    let updated = {
        let state = app.state::<BrowserState>();
        let mut cfg = state.config.lock().unwrap();
        if let Some(pos) = cfg.bookmarks.iter().position(|b| b.url == url) {
            cfg.bookmarks.remove(pos);
        } else {
            cfg.bookmarks.push(ShortcutLink { name, url });
        }
        cfg.clone()
    };
    save_config_to_disk(&updated);
    updated
}

fn extract_chromium_bookmarks(node: &serde_json::Value, out: &mut Vec<ShortcutLink>) {
    if let Some(obj) = node.as_object() {
        if obj.get("type").and_then(|v| v.as_str()) == Some("url") {
            if let (Some(name), Some(url)) = (
                obj.get("name").and_then(|v| v.as_str()),
                obj.get("url").and_then(|v| v.as_str()),
            ) {
                if url.starts_with("https://") || url.starts_with("http://") {
                    out.push(ShortcutLink {
                        name: name.chars().take(36).collect(),
                        url: url.replacen("http://", "https://", 1),
                    });
                }
            }
        }
        if let Some(children) = obj.get("children").and_then(|v| v.as_array()) {
            for child in children {
                extract_chromium_bookmarks(child, out);
            }
        }
    }
}

#[tauri::command]
async fn import_browser_bookmarks(app: AppHandle) -> usize {
    let Some(local_app) = std::env::var("LOCALAPPDATA").ok().map(PathBuf::from) else {
        return 0;
    };
    let candidates = [
        local_app.join("BraveSoftware\\Brave-Browser\\User Data\\Default\\Bookmarks"),
        local_app.join("Google\\Chrome\\User Data\\Default\\Bookmarks"),
        local_app.join("Microsoft\\Edge\\User Data\\Default\\Bookmarks"),
    ];

    let mut found = Vec::new();
    for path in candidates {
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&content) {
                if let Some(roots) = json.get("roots") {
                    if let Some(bar) = roots.get("bookmark_bar") {
                        extract_chromium_bookmarks(bar, &mut found);
                    }
                    if let Some(other) = roots.get("other") {
                        extract_chromium_bookmarks(other, &mut found);
                    }
                }
            }
        }
    }

    let (added_count, updated_cfg) = {
        let state = app.state::<BrowserState>();
        let mut cfg = state.config.lock().unwrap();
        let existing: HashSet<String> = cfg.bookmarks.iter().map(|b| b.url.clone()).collect();
        let mut count = 0;
        for item in found {
            if !existing.contains(&item.url) && !cfg.bookmarks.iter().any(|b| b.url == item.url) {
                cfg.bookmarks.push(item);
                count += 1;
            }
        }
        (count, cfg.clone())
    };

    if added_count > 0 {
        save_config_to_disk(&updated_cfg);
        if let Some(ui) = app.get_webview("ui-bar") {
            let _ = ui.eval("if(window.applyBarPreferences) window.applyBarPreferences();");
        }
    }
    added_count
}

#[tauri::command]
async fn change_zoom(app: AppHandle, delta: f64) -> TabsPayload {
    let (active_id, new_zoom) = {
        let state = app.state::<BrowserState>();
        let active = state.active_tab.lock().unwrap().clone();
        let mut tabs = state.tabs.lock().unwrap();
        let mut next_z = 1.0;
        if let Some(t) = tabs.iter_mut().find(|t| t.id == active) {
            if delta == 0.0 {
                t.zoom = 1.0;
            } else {
                t.zoom = ((t.zoom + delta) * 10.0).round() / 10.0;
                t.zoom = t.zoom.clamp(0.5, 2.0);
            }
            next_z = t.zoom;
        }
        (active, next_z)
    };
    if let Some(wv) = app.get_webview(&active_id) {
        let _ = wv.set_zoom(new_zoom);
    }
    get_payload(&app)
}

#[tauri::command]
async fn get_history(app: AppHandle) -> Vec<TabInfo> {
    let mut hist = app.state::<BrowserState>().history.lock().unwrap().clone();
    hist.reverse();
    hist
}

#[tauri::command]
async fn clear_history(app: AppHandle) {
    app.state::<BrowserState>().history.lock().unwrap().clear();
    let _ = fs::remove_file(history_file_path());
}

#[tauri::command]
async fn get_downloads(app: AppHandle) -> Vec<DownloadItem> {
    app.state::<BrowserState>().downloads.lock().unwrap().clone()
}

#[tauri::command]
async fn open_download_item(path: String, folder_only: bool) {
    if folder_only {
        let _ = Command::new("explorer")
            .args(["/select,", &path])
            .spawn();
    } else {
        let _ = Command::new("cmd")
            .args(["/C", "start", "", &path])
            .spawn();
    }
}

#[tauri::command]
async fn clear_browsing_data(app: AppHandle) {
    {
        let state = app.state::<BrowserState>();
        state.history.lock().unwrap().clear();
        state.closed_tabs.lock().unwrap().clear();
        state.downloads.lock().unwrap().clear();
        let _ = fs::remove_file(history_file_path());
        let _ = fs::remove_file(session_file_path());
    }
    let tabs = app.state::<BrowserState>().tabs.lock().unwrap().clone();
    for t in tabs {
        if !t.sleeping {
            if let Some(wv) = app.get_webview(&t.id) {
                let _ = wv.clear_all_browsing_data();
            }
        }
    }
    sync_ui_tabs(&app);
}

#[tauri::command]
async fn toggle_fullscreen(app: AppHandle) {
    if let Some(window) = app.get_window("main") {
        let is_fs = window.is_fullscreen().unwrap_or(false);
        let _ = window.set_fullscreen(!is_fs);
    }
}

#[tauri::command]
async fn trigger_find_in_page(app: AppHandle) {
    let active_id = app.state::<BrowserState>().active_tab.lock().unwrap().clone();
    if let Some(wv) = app.get_webview(&active_id) {
        let _ = wv.eval("if(window.__toggleFindBar) window.__toggleFindBar();");
    }
}

#[tauri::command]
async fn get_initial_state(app: AppHandle) -> TabsPayload {
    get_payload(&app)
}

#[tauri::command]
async fn get_blocked_count(app: AppHandle) -> usize {
    app.state::<BrowserState>().blocked_count.load(Ordering::Relaxed)
}

#[tauri::command]
async fn create_tab(app: AppHandle) -> Result<TabsPayload, String> {
    let new_id = {
        let state = app.state::<BrowserState>();
        let id_num = state.next_id.fetch_add(1, Ordering::Relaxed);
        let id = format!("tab-{}", id_num);
        let mut tabs = state.tabs.lock().unwrap();
        tabs.push(TabInfo {
            id: id.clone(),
            title: "Inicio".to_string(),
            url: "start.html".to_string(),
            incognito: false,
            pinned: false,
            sleeping: false,
            muted: false,
            zoom: 1.0,
            last_active: now_secs(),
        });
        sort_pinned_first(&mut tabs);
        *state.active_tab.lock().unwrap() = id.clone();
        id
    };

    spawn_tab_webview(&app, &new_id, "start.html", false, false).map_err(|e| e.to_string())?;
    update_tabs_visibility(&app);
    persist_session_tabs(&app);
    Ok(get_payload(&app))
}

#[tauri::command]
async fn create_incognito_tab(app: AppHandle) -> Result<TabsPayload, String> {
    let new_id = {
        let state = app.state::<BrowserState>();
        let id_num = state.next_id.fetch_add(1, Ordering::Relaxed);
        let id = format!("tab-{}", id_num);
        let mut tabs = state.tabs.lock().unwrap();
        tabs.push(TabInfo {
            id: id.clone(),
            title: "Incógnito".to_string(),
            url: "start.html".to_string(),
            incognito: true,
            pinned: false,
            sleeping: false,
            muted: false,
            zoom: 1.0,
            last_active: now_secs(),
        });
        sort_pinned_first(&mut tabs);
        *state.active_tab.lock().unwrap() = id.clone();
        id
    };

    spawn_tab_webview(&app, &new_id, "start.html", true, false).map_err(|e| e.to_string())?;
    update_tabs_visibility(&app);
    Ok(get_payload(&app))
}

#[tauri::command]
async fn reopen_closed_tab(app: AppHandle) {
    let last_closed = {
        let state = app.state::<BrowserState>();
        let item = state.closed_tabs.lock().unwrap().pop();
        item
    };
    if let Some(tab) = last_closed {
        if tab.url.starts_with("https://") {
            open_url_in_new_tab(&app, tab.url, false, false);
        } else if create_tab(app.clone()).await.is_ok() {
            sync_ui_tabs(&app);
        }
    }
}

#[tauri::command]
async fn has_last_session() -> bool {
    if let Ok(data) = fs::read_to_string(last_session_file_path()) {
        if let Ok(list) = serde_json::from_str::<Vec<SavedSessionTab>>(&data) {
            return !list.is_empty();
        }
    }
    false
}

#[tauri::command]
async fn restore_last_session(app: AppHandle) -> TabsPayload {
    let saved = if let Ok(data) = fs::read_to_string(last_session_file_path()) {
        serde_json::from_str::<Vec<SavedSessionTab>>(&data).unwrap_or_default()
    } else {
        Vec::new()
    };

    for (idx, tab) in saved.into_iter().enumerate() {
        if tab.url.starts_with("https://") {
            open_url_in_new_tab(&app, tab.url, false, idx > 0);
        }
    }
    let _ = fs::remove_file(last_session_file_path());
    get_payload(&app)
}

#[tauri::command]
async fn toggle_pin_tab(app: AppHandle, id: String) -> TabsPayload {
    {
        let state = app.state::<BrowserState>();
        let mut tabs = state.tabs.lock().unwrap();
        if let Some(t) = tabs.iter_mut().find(|t| t.id == id) {
            t.pinned = !t.pinned;
        }
        sort_pinned_first(&mut tabs);
    }
    persist_session_tabs(&app);
    get_payload(&app)
}

#[tauri::command]
async fn duplicate_tab(app: AppHandle, id: String) -> TabsPayload {
    let target = {
        let state = app.state::<BrowserState>();
        let tabs = state.tabs.lock().unwrap();
        tabs.iter().find(|t| t.id == id).cloned()
    };
    if let Some(t) = target {
        if t.url.starts_with("https://") {
            open_url_in_new_tab(&app, t.url, t.incognito, false);
        } else {
            let _ = create_tab(app.clone()).await;
        }
    }
    get_payload(&app)
}

#[tauri::command]
async fn sleep_tab(app: AppHandle, id: String) -> TabsPayload {
    let active_id = app.state::<BrowserState>().active_tab.lock().unwrap().clone();
    if id == active_id {
        return get_payload(&app);
    }
    let can_sleep = {
        let state = app.state::<BrowserState>();
        let mut tabs = state.tabs.lock().unwrap();
        if let Some(t) = tabs.iter_mut().find(|t| t.id == id) {
            if !t.sleeping && !t.pinned {
                t.sleeping = true;
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    if can_sleep {
        if let Some(wv) = app.get_webview(&id) {
            let _ = wv.close();
        }
    }
    get_payload(&app)
}

#[tauri::command]
async fn close_other_tabs(app: AppHandle, keep_id: String) -> TabsPayload {
    let to_close: Vec<String> = {
        let state = app.state::<BrowserState>();
        let mut tabs = state.tabs.lock().unwrap();
        let closing: Vec<String> = tabs
            .iter()
            .filter(|t| t.id != keep_id && !t.pinned)
            .map(|t| t.id.clone())
            .collect();
        tabs.retain(|t| t.id == keep_id || t.pinned);
        *state.active_tab.lock().unwrap() = keep_id.clone();
        closing
    };

    for cid in to_close {
        if let Some(wv) = app.get_webview(&cid) {
            let _ = wv.close();
        }
    }
    wake_tab_if_sleeping(&app, &keep_id);
    update_tabs_visibility(&app);
    persist_session_tabs(&app);
    get_payload(&app)
}

#[tauri::command]
async fn open_internal_page(app: AppHandle, page: String, title: String) -> Result<TabsPayload, String> {
    let existing_id = {
        let state = app.state::<BrowserState>();
        let tabs = state.tabs.lock().unwrap();
        tabs.iter().find(|t| t.url.contains(&page)).map(|t| t.id.clone())
    };

    if let Some(id) = existing_id {
        {
            let state = app.state::<BrowserState>();
            *state.active_tab.lock().unwrap() = id.clone();
        }
        wake_tab_if_sleeping(&app, &id);
        update_tabs_visibility(&app);
        return Ok(get_payload(&app));
    }

    let new_id = {
        let state = app.state::<BrowserState>();
        let id_num = state.next_id.fetch_add(1, Ordering::Relaxed);
        let id = format!("tab-{}", id_num);
        let mut tabs = state.tabs.lock().unwrap();
        tabs.push(TabInfo {
            id: id.clone(),
            title,
            url: page.clone(),
            incognito: false,
            pinned: false,
            sleeping: false,
            muted: false,
            zoom: 1.0,
            last_active: now_secs(),
        });
        sort_pinned_first(&mut tabs);
        *state.active_tab.lock().unwrap() = id.clone();
        id
    };

    spawn_tab_webview(&app, &new_id, &page, false, false).map_err(|e| e.to_string())?;
    update_tabs_visibility(&app);
    Ok(get_payload(&app))
}

#[tauri::command]
async fn open_settings(app: AppHandle) -> Result<TabsPayload, String> {
    open_internal_page(app, "settings.html".into(), "Ajustes".into()).await
}

#[tauri::command]
async fn open_history(app: AppHandle) -> Result<TabsPayload, String> {
    open_internal_page(app, "history.html".into(), "Historial".into()).await
}

#[tauri::command]
async fn open_downloads(app: AppHandle) -> Result<TabsPayload, String> {
    open_internal_page(app, "downloads.html".into(), "Descargas".into()).await
}

#[tauri::command]
async fn shortcut_close_tab(app: AppHandle) {
    let active_id = app.state::<BrowserState>().active_tab.lock().unwrap().clone();
    let _ = close_tab(app.clone(), active_id).await;
    sync_ui_tabs(&app);
}

#[tauri::command]
async fn focus_url_bar(app: AppHandle) {
    if let Some(ui) = app.get_webview("ui-bar") {
        let _ = ui.set_focus();
        let _ = ui.eval("const u = document.getElementById('url-bar'); if(u){ u.focus(); u.select(); }");
    }
}

#[tauri::command]
async fn switch_tab(app: AppHandle, id: String) -> TabsPayload {
    {
        let state = app.state::<BrowserState>();
        *state.active_tab.lock().unwrap() = id.clone();
    }
    wake_tab_if_sleeping(&app, &id);
    update_tabs_visibility(&app);
    get_payload(&app)
}

#[tauri::command]
async fn cycle_tab(app: AppHandle, dir: isize) -> TabsPayload {
    let target_id = {
        let state = app.state::<BrowserState>();
        let tabs = state.tabs.lock().unwrap();
        let active = state.active_tab.lock().unwrap().clone();
        if tabs.is_empty() {
            active
        } else {
            let pos = tabs.iter().position(|t| t.id == active).unwrap_or(0) as isize;
            let len = tabs.len() as isize;
            let next = (pos + dir).rem_euclid(len) as usize;
            tabs[next].id.clone()
        }
    };
    switch_tab(app, target_id).await
}

#[tauri::command]
async fn switch_tab_index(app: AppHandle, index: usize) -> TabsPayload {
    let target_id = {
        let state = app.state::<BrowserState>();
        let tabs = state.tabs.lock().unwrap();
        if tabs.is_empty() {
            state.active_tab.lock().unwrap().clone()
        } else if index >= 8 || index >= tabs.len() {
            tabs.last().unwrap().id.clone()
        } else {
            tabs[index].id.clone()
        }
    };
    switch_tab(app, target_id).await
}

#[tauri::command]
async fn close_tab(app: AppHandle, id: String) -> TabsPayload {
    let (should_close_wv, closed_info, next_active_id) = {
        let state = app.state::<BrowserState>();
        let mut tabs = state.tabs.lock().unwrap();
        let is_pinned = tabs.iter().find(|t| t.id == id).map(|t| t.pinned).unwrap_or(false);
        if tabs.len() <= 1 || is_pinned {
            (false, None, None)
        } else {
            let removed = tabs.iter().find(|t| t.id == id).cloned();
            tabs.retain(|t| t.id != id);
            let next_active = tabs.last().unwrap().id.clone();
            let mut active = state.active_tab.lock().unwrap();
            if *active == id {
                *active = next_active.clone();
            }
            (true, removed, Some(active.clone()))
        }
    };

    if should_close_wv {
        if let Some(info) = closed_info {
            if !info.incognito {
                let state = app.state::<BrowserState>();
                let mut closed = state.closed_tabs.lock().unwrap();
                closed.push(info.clone());
                if closed.len() > 20 {
                    closed.remove(0);
                }
            }
            if !info.sleeping {
                if let Some(wv) = app.get_webview(&id) {
                    if info.incognito {
                        let _ = wv.clear_all_browsing_data();
                    }
                    let _ = wv.set_position(LogicalPosition::new(-12000.0, BAR_HEIGHT));
                    let _ = wv.close();
                }
            }
        }
        if let Some(aid) = next_active_id {
            wake_tab_if_sleeping(&app, &aid);
        }
        update_tabs_visibility(&app);
        persist_session_tabs(&app);
    }

    get_payload(&app)
}

#[tauri::command]
async fn reorder_tabs(app: AppHandle, from_id: String, to_id: String) -> TabsPayload {
    if from_id != to_id {
        let state = app.state::<BrowserState>();
        let mut tabs = state.tabs.lock().unwrap();
        if let (Some(from_idx), Some(to_idx)) = (
            tabs.iter().position(|t| t.id == from_id),
            tabs.iter().position(|t| t.id == to_id),
        ) {
            if tabs[from_idx].pinned == tabs[to_idx].pinned {
                let item = tabs.remove(from_idx);
                tabs.insert(to_idx, item);
            }
        }
    }
    get_payload(&app)
}

#[tauri::command]
async fn toggle_pip(app: AppHandle) {
    let active_id = app.state::<BrowserState>().active_tab.lock().unwrap().clone();
    if let Some(wv) = app.get_webview(&active_id) {
        let pip_js = r#"
            (async function() {
                try {
                    if (document.pictureInPictureElement) {
                        await document.exitPictureInPicture();
                        return;
                    }
                    const videos = Array.from(document.querySelectorAll('video'))
                        .filter(v => v.readyState >= 2 && !v.disablePictureInPicture);
                    if (!videos.length) return;
                    videos.sort((a, b) => (b.clientWidth * b.clientHeight) - (a.clientWidth * a.clientHeight));
                    await videos[0].requestPictureInPicture();
                } catch (e) {}
            })();
        "#;
        let _ = wv.eval(pip_js);
    }
}

#[tauri::command]
async fn translate_current_page(app: AppHandle) {
    let (active_id, current_url) = {
        let state = app.state::<BrowserState>();
        let aid = state.active_tab.lock().unwrap().clone();
        let url = state
            .tabs
            .lock()
            .unwrap()
            .iter()
            .find(|t| t.id == aid)
            .map(|t| t.url.clone())
            .unwrap_or_default();
        (aid, url)
    };
    if current_url.starts_with("https://") && !current_url.contains("translate.google.com") {
        let tr_url = format!(
            "https://translate.google.com/translate?sl=auto&tl=es&u={}",
            url_encode_query(&current_url)
        );
        if let Some(wv) = app.get_webview(&active_id) {
            if let Ok(parsed) = tr_url.parse() {
                let _ = wv.navigate(parsed);
            }
        }
    }
}

#[tauri::command]
async fn get_filter_count(app: AppHandle) -> usize {
    app.state::<BrowserState>()
        .dynamic_domains
        .read()
        .map(|s| s.len())
        .unwrap_or(0)
}

#[tauri::command]
async fn update_filter_lists(app: AppHandle) -> usize {
    let fetched = tauri::async_runtime::spawn_blocking(download_and_parse_filter_lists)
        .await
        .unwrap_or_default();
    if !fetched.is_empty() {
        let dyn_arc = Arc::clone(&app.state::<BrowserState>().dynamic_domains);
        if let Ok(mut guard) = dyn_arc.write() {
            *guard = fetched;
        };
    }
    app.state::<BrowserState>()
        .dynamic_domains
        .read()
        .map(|s| s.len())
        .unwrap_or(0)
}

#[tauri::command]
async fn navigate(app: AppHandle, input: String) {
    let (active_id, strip_on) = {
        let state = app.state::<BrowserState>();
        let aid = state.active_tab.lock().unwrap().clone();
        let st = state.strip_trackers.load(Ordering::Relaxed);
        (aid, st)
    };
    wake_tab_if_sleeping(&app, &active_id);
    if let Some(webview) = app.get_webview(&active_id) {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut target_url = if trimmed.starts_with("https://") {
            trimmed.to_string()
        } else if trimmed.starts_with("http://") {
            trimmed.replacen("http://", "https://", 1)
        } else if trimmed.contains('.') && !trimmed.contains(' ') {
            format!("https://{}", trimmed)
        } else {
            format!("https://search.brave.com/search?q={}", url_encode_query(trimmed))
        };

        if strip_on {
            let (cleaned, stripped) = clean_tracking_params(&target_url);
            if stripped {
                app.state::<BrowserState>().blocked_count.fetch_add(1, Ordering::Relaxed);
                target_url = cleaned;
            }
        }

        if let Ok(parsed_url) = target_url.parse() {
            let _ = webview.navigate(parsed_url);
        }
    }
}

#[tauri::command]
async fn go_back(app: AppHandle) {
    let active_id = app.state::<BrowserState>().active_tab.lock().unwrap().clone();
    if let Some(wv) = app.get_webview(&active_id) {
        let _ = wv.eval("history.back()");
    }
}

#[tauri::command]
async fn go_forward(app: AppHandle) {
    let active_id = app.state::<BrowserState>().active_tab.lock().unwrap().clone();
    if let Some(wv) = app.get_webview(&active_id) {
        let _ = wv.eval("history.forward()");
    }
}

#[tauri::command]
async fn reload(app: AppHandle) {
    let active_id = app.state::<BrowserState>().active_tab.lock().unwrap().clone();
    wake_tab_if_sleeping(&app, &active_id);
    if let Some(wv) = app.get_webview(&active_id) {
        if wv.reload().is_err() {
            let _ = wv.eval("location.reload()");
        }
    }
}

#[tauri::command]
async fn go_home(app: AppHandle) -> Result<TabsPayload, String> {
    let (active_id, is_incog, is_muted, was_sleeping) = {
        let state = app.state::<BrowserState>();
        let aid = state.active_tab.lock().unwrap().clone();
        let info = state
            .tabs
            .lock()
            .unwrap()
            .iter()
            .find(|t| t.id == aid)
            .map(|t| (t.incognito, t.muted, t.sleeping))
            .unwrap_or((false, false, false));
        (aid, info.0, info.1, info.2)
    };

    if !was_sleeping {
        if let Some(wv) = app.get_webview(&active_id) {
            let _ = wv.close();
        }
    }
    {
        let state = app.state::<BrowserState>();
        let mut tabs = state.tabs.lock().unwrap();
        if let Some(t) = tabs.iter_mut().find(|t| t.id == active_id) {
            t.title = if is_incog { "Incógnito".to_string() } else { "Inicio".to_string() };
            t.url = "start.html".to_string();
            t.sleeping = false;
            t.last_active = now_secs();
        }
    }
    spawn_tab_webview(&app, &active_id, "start.html", is_incog, is_muted).map_err(|e| e.to_string())?;
    update_tabs_visibility(&app);
    persist_session_tabs(&app);
    Ok(get_payload(&app))
}

fn main() {
    let saved_cfg = load_config_from_disk();
    let previous_session = load_session_from_disk();
    if !previous_session.is_empty() {
        if let Ok(json) = serde_json::to_string(&previous_session) {
            let _ = fs::write(last_session_file_path(), json);
        }
    }
    let restored_history = load_history_from_disk();

    let blocked_set: HashSet<&'static str> = [
        "doubleclick.net", "google-analytics.com", "googletagmanager.com",
        "googlesyndication.com", "googleadservices.com", "adservice.google.",
        "youtube.com/api/stats/ads", "youtube.com/pagead/", "youtube.com/ptracking",
        "connect.facebook.net", "facebook.com/tr", "analytics.tiktok.com",
        "ads-twitter.com", "static.ads-twitter.com", "analytics.twitter.com",
        "ads.linkedin.com", "snap.licdn.com", "ads.pinterest.com",
        "adnxs.com", "ads.yahoo.com", "scorecardresearch.com", "quantserve.com",
        "criteo.com", "criteo.net", "taboola.com", "outbrain.com", "pubmatic.com",
        "rubiconproject.com", "openx.net", "casalemedia.com", "amazon-adsystem.com",
        "smartadserver.com", "teads.tv", "adform.net", "bidswitch.net", "media.net",
        "sharethrough.com", "triplelift.com", "33across.com", "sovrn.com", "indexww.com",
        "yieldmo.com", "zedo.com", "popads.net", "popcash.net", "propellerads.com",
        "mgid.com", "revcontent.com", "adsterra.com", "exoclick.com", "trafficjunky.com",
        "hotjar.com", "clarity.ms", "sentry.io", "branch.io", "appsflyer.com",
        "adjust.com", "mixpanel.com", "segment.io", "amplitude.com", "newrelic.com",
        "nr-data.net", "bugsnag.com", "omtrdc.net", "demdex.net", "krxd.net",
        "blockadblock.com", "fuckadblock.com", "admiral.com", "getadmiral.com",
        "hilltopads.net", "hilltopads.com", "monetag.com", "admaven.com", "clickadu.com",
        "galaksion.com", "evadav.com", "acint.net", "trafficstars.com", "juicyads.com",
        "exosrv.com", "tsyndicate.com", "realsrv.com", "magsrv.com", "bidgear.com",
        "adskeeper.com", "adskeeper.co.uk", "richpush.co", "onesignal.com",
        "imasdk.googleapis.com", "doubleverify.com", "moatads.com", "spade.twitch.tv",
        "twitch.tv/ads", "ads.twitch.tv", "ad.doubleclick.net", "static.doubleclick.net",
        "mediavisor.doubleclick.net", "pagead2.googlesyndication.com",
        "tpc.googlesyndication.com", "partner.googleadservices.com", "1xbet", "bet365",
    ]
    .into_iter()
    .collect();

    let blocked_paths_set: HashSet<&'static str> = [
        "/pagead/", "/adserver/", "/adsystem/", "/ads/js/",
        "/banner_ad", "/popunder", "/interstitial", "/vast/", "/vmap",
        "prebid.js", "gpt.js", "show_ads.js", "popunder.js", "adblock-detector",
    ]
    .into_iter()
    .collect();

    let initial_tabs = vec![TabInfo {
        id: "tab-1".to_string(),
        title: "Inicio".to_string(),
        url: "start.html".to_string(),
        incognito: false,
        pinned: false,
        sleeping: false,
        muted: false,
        zoom: 1.0,
        last_active: now_secs(),
    }];
    let next_counter = 2usize;

    let first_tab = initial_tabs[0].clone();

    let cached_dyn_filters = load_dynamic_filters_from_disk();
    let dyn_domains_arc = Arc::new(RwLock::new(cached_dyn_filters));
    let dyn_updater_arc = Arc::clone(&dyn_domains_arc);

    std::thread::spawn(move || {
        let fresh = download_and_parse_filter_lists();
        if !fresh.is_empty() {
            if let Ok(mut guard) = dyn_updater_arc.write() {
                *guard = fresh;
            }
        }
    });

    let state = BrowserState {
        tabs: Mutex::new(initial_tabs),
        active_tab: Mutex::new(first_tab.id.clone()),
        next_id: AtomicUsize::new(next_counter),
        next_dl_id: AtomicUsize::new(1),
        blocked_domains: Arc::new(blocked_set.into_iter().collect()),
        blocked_paths: Arc::new(blocked_paths_set.into_iter().collect()),
        dynamic_domains: dyn_domains_arc,
        blocked_count: Arc::new(AtomicUsize::new(0)),
        adblock_enabled: Arc::new(AtomicBool::new(saved_cfg.adblock)),
        https_only: Arc::new(AtomicBool::new(saved_cfg.https_only)),
        force_dark: Arc::new(AtomicBool::new(saved_cfg.force_dark)),
        block_cookies: Arc::new(AtomicBool::new(saved_cfg.block_cookies)),
        strip_trackers: Arc::new(AtomicBool::new(saved_cfg.strip_trackers)),
        video_fullscreen: AtomicBool::new(false),
        config: Mutex::new(saved_cfg),
        history: Mutex::new(restored_history),
        closed_tabs: Mutex::new(Vec::new()),
        downloads: Mutex::new(Vec::new()),
    };

    tauri::Builder::default()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            get_config, save_config, toggle_bookmark, import_browser_bookmarks,
            get_omnibox_suggestions, set_ui_bar_height,
            toggle_force_dark, toggle_mute_tab,
            change_zoom, get_history, clear_history,
            get_downloads, open_download_item, clear_browsing_data,
            toggle_fullscreen, trigger_find_in_page,
            get_initial_state, get_blocked_count,
            create_tab, create_incognito_tab, reopen_closed_tab,
            has_last_session, restore_last_session,
            toggle_pin_tab, duplicate_tab, sleep_tab, close_other_tabs, reorder_tabs,
            toggle_pip, translate_current_page, get_filter_count, update_filter_lists,
            shortcut_close_tab, focus_url_bar,
            switch_tab, cycle_tab, switch_tab_index, close_tab,
            navigate, go_back, go_forward, reload,
            go_home, open_settings, open_history, open_downloads
        ])
        .setup(move |app| {
            let window = WindowBuilder::new(app, "main")
                .title("Navegador Seguro")
                .inner_size(1280.0, 800.0)
                .background_color(Color(11, 11, 15, 255))
                .build()?;

            let ui_webview = WebviewBuilder::new("ui-bar", WebviewUrl::App("index.html".into()))
                .background_color(Color(11, 11, 15, 255));

            window.add_child(
                ui_webview,
                LogicalPosition::new(0.0, 0.0),
                LogicalSize::new(1280.0, BAR_HEIGHT),
            )?;

            spawn_tab_webview(app.handle(), &first_tab.id, "start.html", false, false)?;
            if let Some(wv) = app.get_webview(&first_tab.id) {
                let _ = wv.set_focus();
            }

            let app_sleeper = app.handle().clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(60));
                let now = now_secs();
                let to_sleep: Vec<String> = {
                    let state = app_sleeper.state::<BrowserState>();
                    let active = state.active_tab.lock().unwrap().clone();
                    let mut tabs = state.tabs.lock().unwrap();
                    let mut ids = Vec::new();
                    for t in tabs.iter_mut() {
                        if t.id != active
                            && !t.pinned
                            && !t.sleeping
                            && !t.url.ends_with(".html")
                            && now.saturating_sub(t.last_active) >= SLEEP_TIMEOUT_SECS
                        {
                            t.sleeping = true;
                            ids.push(t.id.clone());
                        }
                    }
                    ids
                };

                if !to_sleep.is_empty() {
                    for sid in to_sleep {
                        if let Some(wv) = app_sleeper.get_webview(&sid) {
                            let _ = wv.close();
                        }
                    }
                    sync_ui_tabs(&app_sleeper);
                }
            });

            let win_clone = window.clone();
            let app_event = app.handle().clone();
            window.on_window_event(move |event| match event {
                WindowEvent::Resized(size) => {
                    let scale = win_clone.scale_factor().unwrap_or(1.0);
                    let width = size.width as f64 / scale;

                    if let Some(ui) = win_clone.get_webview("ui-bar") {
                        let _ = ui.set_size(LogicalSize::new(width, BAR_HEIGHT));
                    }
                    update_tabs_visibility(&app_event);
                }
                WindowEvent::CloseRequested { .. } => {
                    std::process::exit(0);
                }
                _ => {}
            });

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("Error al ejecutar el navegador");
}

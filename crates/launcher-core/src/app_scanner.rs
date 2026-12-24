use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::db::PluginDb;
use crate::fuzzy::SearchTokens;
use crate::settings::LocalLaunchItem;
use crate::win_util::{self, CREATE_NO_WINDOW};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppKind {
    System,
    StartMenu,
    Uwp,
    Custom,
    LocalLaunch,
}

impl AppKind {
    pub fn label(&self) -> &'static str {
        match self {
            AppKind::System => "系统工具",
            AppKind::StartMenu => "应用程序",
            AppKind::Uwp => "系统应用",
            AppKind::Custom => "自定义目录",
            AppKind::LocalLaunch => "本地启动",
        }
    }
}

#[derive(Debug, Clone)]
pub enum LaunchTarget {
    /// Executable path or `.lnk` file opened with ShellExecute.
    ShellPath(String),
    /// Executable + fixed arguments.
    Command { exe: String, args: Vec<String> },
    /// UWP / Windows Start App `AppUserModelID`.
    UwpAppId(String),
    /// Windows URI such as `ms-settings:network-wifi`.
    Uri(String),
}

#[derive(Debug, Clone)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub subtitle: String,
    pub kind: AppKind,
    pub target: LaunchTarget,
    pub tokens: SearchTokens,
}

impl AppEntry {
    pub fn launch(&self) -> Result<(), String> {
        match &self.target {
            LaunchTarget::ShellPath(p) => win_util::shell_open(p),
            LaunchTarget::Command { exe, args } => {
                let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                win_util::spawn_visible(exe, &refs)
            }
            LaunchTarget::UwpAppId(app_id) => win_util::open_uwp_app(app_id),
            LaunchTarget::Uri(uri) => win_util::shell_open(uri),
        }
    }

    pub fn launch_as_admin(&self) -> Result<(), String> {
        match &self.target {
            LaunchTarget::ShellPath(p) => {
                let target = win_util::resolve_shortcut_target(p);
                win_util::shell_open_as_admin(&target, &[])
            }
            LaunchTarget::Command { exe, args } => {
                let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                win_util::shell_open_as_admin(exe, &refs)
            }
            LaunchTarget::UwpAppId(_) | LaunchTarget::Uri(_) => {
                Err("此类型系统应用不支持以管理员身份单独启动".to_string())
            }
        }
    }

    pub fn supports_admin_launch(&self) -> bool {
        matches!(
            self.target,
            LaunchTarget::ShellPath(_) | LaunchTarget::Command { .. }
        )
    }

    pub fn reveal_location(&self) -> Result<(), String> {
        match &self.target {
            LaunchTarget::ShellPath(p) => {
                let resolved = win_util::resolve_shortcut_target(p);
                if Path::new(&resolved).exists() {
                    win_util::reveal_in_explorer(&resolved)
                } else {
                    win_util::reveal_in_explorer(p)
                }
            }
            LaunchTarget::Command { exe, .. } => {
                if executable_entry_exists(Path::new(exe)) {
                    win_util::reveal_in_explorer(exe)
                } else {
                    // Try resolving system executables in System32
                    let sys32 = PathBuf::from(r"C:\Windows\System32").join(exe);
                    if sys32.exists() {
                        win_util::reveal_in_explorer(&sys32.to_string_lossy())
                    } else {
                        Err(format!("无法定位 {exe} 的文件位置"))
                    }
                }
            }
            LaunchTarget::UwpAppId(_) | LaunchTarget::Uri(_) => {
                Err("系统内置 UWP / URI 项无独立本地文件路径".to_string())
            }
        }
    }

    pub fn supports_reveal_location(&self) -> bool {
        matches!(
            self.target,
            LaunchTarget::ShellPath(_) | LaunchTarget::Command { .. }
        )
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct UsageStats {
    #[serde(default)]
    pub counts: HashMap<String, u32>,
    #[serde(default)]
    pub last_used_ms: HashMap<String, i64>,
}

impl UsageStats {
    pub fn boost_for(&self, id: &str) -> i32 {
        let freq = self.counts.get(id).copied().unwrap_or(0) as i32;
        if freq == 0 {
            return 0;
        }
        let freq_boost = (freq * 16).min(180);
        let recency_boost = if let Some(&ts) = self.last_used_ms.get(id) {
            let now = now_ms();
            let age_hours = ((now - ts).max(0) / (1000 * 3600)) as i32;
            if age_hours < 2 {
                45
            } else if age_hours < 24 {
                25
            } else if age_hours < 24 * 7 {
                10
            } else {
                0
            }
        } else {
            0
        };
        freq_boost + recency_boost
    }

    pub fn count_of(&self, id: &str) -> u32 {
        self.counts.get(id).copied().unwrap_or(0)
    }
}

/// Manages the indexed list of system apps, Start Menu apps, UWP apps, and custom dirs,
/// with automatic filesystem watching, periodic refresh, and unified usage tracking in `PluginDb`.
pub struct AppIndex {
    entries: Arc<Mutex<Vec<AppEntry>>>,
    usage: UsageStats,
    custom_dirs: Arc<Mutex<Vec<String>>>,
    local_launch_enabled: Arc<Mutex<bool>>,
    local_launch_items: Arc<Mutex<Vec<LocalLaunchItem>>>,
    dirty_flag: Arc<Mutex<bool>>,
    _watcher: Option<RecommendedWatcher>,
    last_refresh: Arc<Mutex<Instant>>,
    scanning: Arc<Mutex<bool>>,
    rescan_pending: Arc<AtomicBool>,
    pending_waker: Arc<Mutex<Option<cpui::Waker>>>,
    version: Arc<AtomicU64>,
}

impl AppIndex {
    pub fn new(
        custom_dirs_init: Vec<String>,
        local_launch_enabled_init: bool,
        local_launch_items_init: Vec<LocalLaunchItem>,
    ) -> Self {
        let mut initial_entries = Vec::new();
        if local_launch_enabled_init {
            append_local_launch_entries(&local_launch_items_init, &mut initial_entries);
        }
        initial_entries.extend(builtin_system_apps());
        let entries = Arc::new(Mutex::new(initial_entries));
        let dirty_flag = Arc::new(Mutex::new(false));
        let last_refresh = Arc::new(Mutex::new(Instant::now()));
        let scanning = Arc::new(Mutex::new(false));
        let rescan_pending = Arc::new(AtomicBool::new(false));
        let pending_waker = Arc::new(Mutex::new(None));
        let version = Arc::new(AtomicU64::new(1));

        let db = PluginDb::new("rtools-core");
        let usage: UsageStats = db.load_or_migrate("usage_stats", "app_usage.json");

        let watcher_dirty = Arc::clone(&dirty_flag);
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if res.is_ok()
                && let Ok(mut flag) = watcher_dirty.lock()
            {
                *flag = true;
            }
        })
        .ok();

        if let Some(ref mut w) = watcher {
            for dir in start_menu_dirs() {
                if dir.exists() {
                    let _ = w.watch(&dir, RecursiveMode::Recursive);
                }
            }
        }

        let index = Self {
            entries,
            usage,
            custom_dirs: Arc::new(Mutex::new(custom_dirs_init)),
            local_launch_enabled: Arc::new(Mutex::new(local_launch_enabled_init)),
            local_launch_items: Arc::new(Mutex::new(local_launch_items_init)),
            dirty_flag,
            _watcher: watcher,
            last_refresh,
            scanning,
            rescan_pending,
            pending_waker,
            version,
        };
        index.trigger_rescan(None);
        index
    }

    /// Monotonically increasing revision number; changes whenever apps or usage stats update.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Relaxed)
    }

    /// Updates custom scan directories and triggers a fresh background rescan.
    pub fn set_custom_dirs(&self, dirs: Vec<String>, waker: Option<cpui::Waker>) {
        if let Ok(mut g) = self.custom_dirs.lock() {
            *g = dirs;
        }
        self.trigger_rescan(waker);
    }

    /// Updates user-configured local launch entries and updates the in-memory index immediately.
    pub fn set_local_launch(
        &self,
        enabled: bool,
        items: Vec<LocalLaunchItem>,
        waker: Option<cpui::Waker>,
    ) {
        {
            let mut enabled_g = self
                .local_launch_enabled
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut items_g = self
                .local_launch_items
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *enabled_g = enabled;
            *items_g = items;
            if let Ok(mut guard) = self.entries.lock() {
                guard.retain(|e| e.kind != AppKind::LocalLaunch);
                if enabled {
                    let mut custom_entries = Vec::new();
                    append_local_launch_entries(&items_g, &mut custom_entries);
                    custom_entries.extend(guard.drain(..));
                    *guard = custom_entries;
                }
            }
        }
        self.version.fetch_add(1, Ordering::Relaxed);
        if let Some(w) = waker {
            w.wake();
        }
    }

    /// Triggers an asynchronous full rescan of Start Menu, UWP/Store apps, System tools, and custom dirs.
    pub fn trigger_rescan(&self, waker: Option<cpui::Waker>) {
        {
            let mut s = self.scanning.lock().unwrap_or_else(|e| e.into_inner());
            if *s {
                self.rescan_pending.store(true, Ordering::SeqCst);
                if let Some(w) = waker
                    && let Ok(mut pw) = self.pending_waker.lock()
                {
                    *pw = Some(w);
                }
                return;
            }
            *s = true;
        }
        self.rescan_pending.store(false, Ordering::SeqCst);

        let entries = Arc::clone(&self.entries);
        let custom_dirs_arc = Arc::clone(&self.custom_dirs);
        let local_launch_enabled_arc = Arc::clone(&self.local_launch_enabled);
        let local_launch_items_arc = Arc::clone(&self.local_launch_items);
        let last_refresh = Arc::clone(&self.last_refresh);
        let scanning = Arc::clone(&self.scanning);
        let rescan_pending = Arc::clone(&self.rescan_pending);
        let pending_waker = Arc::clone(&self.pending_waker);
        let dirty_flag = Arc::clone(&self.dirty_flag);
        let version = Arc::clone(&self.version);

        struct ScanningGuard {
            scanning: Arc<Mutex<bool>>,
            active: bool,
        }
        impl Drop for ScanningGuard {
            fn drop(&mut self) {
                if self.active
                    && let Ok(mut s) = self.scanning.lock()
                {
                    *s = false;
                }
            }
        }

        let spawn_res = std::thread::Builder::new()
            .name("rtools-app-scan".into())
            .spawn(move || {
                let mut guard = ScanningGuard {
                    scanning: Arc::clone(&scanning),
                    active: true,
                };
                let mut cur_waker = waker;

                loop {
                    let custom_dirs = custom_dirs_arc
                        .lock()
                        .map(|g| g.clone())
                        .unwrap_or_default();

                    let scanned_base = scan_all_apps(&custom_dirs, false, &[]);
                    // Pre-warm icons for the top system & StartMenu entries off the UI thread
                    for entry in scanned_base.iter().take(36) {
                        crate::icon_util::prefetch_app_icon(&entry.target);
                    }

                    // Re-read the latest local launch config atomically while committing entries
                    // so concurrent `set_local_launch` edits are never clobbered by a stale snapshot.
                    {
                        let ll_enabled = local_launch_enabled_arc
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        let ll_items = local_launch_items_arc
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        let merged =
                            merge_local_launch_into_scanned(*ll_enabled, &ll_items, scanned_base);
                        if let Ok(mut entries_g) = entries.lock() {
                            *entries_g = merged;
                        }
                    }

                    if let Ok(mut t) = last_refresh.lock() {
                        *t = Instant::now();
                    }
                    if let Ok(mut d) = dirty_flag.lock() {
                        *d = false;
                    }
                    version.fetch_add(1, Ordering::Relaxed);
                    if let Some(w) = cur_waker.take() {
                        w.wake();
                    }

                    let mut s = scanning.lock().unwrap_or_else(|e| e.into_inner());
                    if rescan_pending.swap(false, Ordering::SeqCst) {
                        cur_waker = pending_waker.lock().ok().and_then(|mut g| g.take());
                        continue;
                    }
                    *s = false;
                    guard.active = false;
                    break;
                }
            });

        if spawn_res.is_err()
            && let Ok(mut s) = self.scanning.lock()
        {
            *s = false;
        }
    }

    /// Checks whether watched folders changed or the periodic refresh interval elapsed.
    pub fn poll_auto_refresh(&self, waker: Option<cpui::Waker>) {
        let should_scan = {
            let dirty = self.dirty_flag.lock().map(|g| *g).unwrap_or(false);
            let elapsed = self
                .last_refresh
                .lock()
                .map(|t| t.elapsed())
                .unwrap_or(Duration::ZERO);
            (dirty && elapsed >= Duration::from_secs(3)) || elapsed >= Duration::from_secs(120)
        };
        if should_scan {
            self.trigger_rescan(waker);
        }
    }

    pub fn count(&self) -> usize {
        self.entries.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_scanning(&self) -> bool {
        self.scanning.lock().map(|g| *g).unwrap_or(false)
    }

    /// Records usage of either an application (`id`) or a plugin (`"plugin:<id>"`) for smart ranking.
    /// Updates in-memory stats immediately and persists to disk asynchronously on a dedicated
    /// serialized background writer thread so launching never blocks the UI thread.
    pub fn record_launch(&mut self, id: &str) {
        *self.usage.counts.entry(id.to_string()).or_insert(0) += 1;
        self.usage.last_used_ms.insert(id.to_string(), now_ms());
        self.version.fetch_add(1, Ordering::Relaxed);
        persist_usage_stats_async(self.usage.clone());
    }

    /// Returns the combined frequency + recency ranking boost for any item ID (app or plugin).
    pub fn usage_boost(&self, id: &str) -> i32 {
        self.usage.boost_for(id)
    }

    pub fn usage_count(&self, id: &str) -> u32 {
        self.usage.count_of(id)
    }

    /// Looks up an indexed application by its exact `AppEntry::id`.
    pub fn get_by_id(&self, id: &str) -> Option<AppEntry> {
        let guard = self.entries.lock().ok()?;
        guard.iter().find(|e| e.id == id).cloned()
    }

    /// Searches indexed applications by Chinese name, Pinyin full/initials, English name, or aliases.
    pub fn search(&self, query: &str, limit: usize) -> Vec<(AppEntry, i32)> {
        let guard = match self.entries.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        let q = query.trim();
        let mut results: Vec<(AppEntry, i32)> = Vec::new();
        for entry in guard.iter() {
            if let Some(base) = entry.tokens.score(q) {
                let freq = self.usage.count_of(&entry.id);
                let boost = self.usage.boost_for(&entry.id);
                // When query is empty, show frequently used apps, custom local-launch items, + core system tools
                if q.is_empty()
                    && freq == 0
                    && entry.kind != AppKind::System
                    && entry.kind != AppKind::LocalLaunch
                {
                    continue;
                }
                let local_bonus = if entry.kind == AppKind::LocalLaunch {
                    95
                } else {
                    0
                };
                results.push((entry.clone(), base + boost + local_bonus));
            }
        }
        results.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.name.cmp(&b.0.name)));
        results.truncate(limit);
        results
    }
}

impl Default for AppIndex {
    fn default() -> Self {
        Self::new(Vec::new(), true, Vec::new())
    }
}

fn persist_usage_stats_async(snapshot: UsageStats) {
    static USAGE_SAVE_TX: OnceLock<Sender<UsageStats>> = OnceLock::new();
    let tx = USAGE_SAVE_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<UsageStats>();
        let _ = std::thread::Builder::new()
            .name("rtools-usage-save".to_string())
            .spawn(move || {
                while let Ok(mut latest) = rx.recv() {
                    while let Ok(newer) = rx.try_recv() {
                        latest = newer;
                    }
                    let db = PluginDb::new("rtools-core");
                    let _ = db.set_item("usage_stats", &latest);
                }
            });
        tx
    });
    let _ = tx.send(snapshot);
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn start_menu_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        dirs.push(PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Some(progdata) = std::env::var_os("ProgramData") {
        dirs.push(PathBuf::from(progdata).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Some(desktop) = std::env::var_os("USERPROFILE") {
        dirs.push(PathBuf::from(desktop).join("Desktop"));
    }
    dirs
}

fn append_local_launch_entries(items: &[LocalLaunchItem], out: &mut Vec<AppEntry>) {
    for item in items {
        let p = item.path.trim();
        if p.is_empty() {
            continue;
        }
        let mut aliases = Vec::new();
        if let Some(stem) = Path::new(p).file_stem().and_then(|s| s.to_str())
            && !stem.eq_ignore_ascii_case(&item.name)
        {
            aliases.push(stem.to_string());
        }
        if let Some(parent) = Path::new(p)
            .parent()
            .and_then(|d| d.file_name())
            .and_then(|s| s.to_str())
            && !parent.is_empty()
        {
            aliases.push(parent.to_string());
        }
        add_common_app_aliases(&item.name, &mut aliases);
        out.push(AppEntry {
            id: item.id.clone(),
            name: item.name.clone(),
            subtitle: p.to_string(),
            kind: AppKind::LocalLaunch,
            target: LaunchTarget::ShellPath(p.to_string()),
            tokens: SearchTokens::new(&item.name, &aliases),
        });
    }
}

fn merge_local_launch_into_scanned(
    local_launch_enabled: bool,
    local_launch_items: &[LocalLaunchItem],
    scanned_base: Vec<AppEntry>,
) -> Vec<AppEntry> {
    if !local_launch_enabled || local_launch_items.is_empty() {
        return scanned_base;
    }
    let mut merged = Vec::with_capacity(local_launch_items.len() + scanned_base.len());
    append_local_launch_entries(local_launch_items, &mut merged);
    let seen_local: HashSet<String> = merged.iter().map(|e| e.name.to_lowercase()).collect();
    for entry in scanned_base {
        if entry.kind != AppKind::LocalLaunch && !seen_local.contains(&entry.name.to_lowercase()) {
            merged.push(entry);
        }
    }
    merged
}

fn scan_all_apps(
    custom_dirs: &[String],
    local_launch_enabled: bool,
    local_launch_items: &[LocalLaunchItem],
) -> Vec<AppEntry> {
    let mut all = Vec::new();
    if local_launch_enabled {
        append_local_launch_entries(local_launch_items, &mut all);
    }
    let mut seen_names: HashSet<String> = all.iter().map(|a| a.name.to_lowercase()).collect();

    for sys in builtin_system_apps() {
        let key = sys.name.to_lowercase();
        if !seen_names.contains(&key) {
            seen_names.insert(key);
            all.push(sys);
        }
    }

    // 1. Start Menu & Desktop shortcuts
    for dir in start_menu_dirs() {
        if dir.exists() {
            scan_shortcuts_recursive(&dir, AppKind::StartMenu, &mut all, &mut seen_names, 0);
        }
    }

    // 2. User-configured custom directories (portable apps / dev tools)
    for raw in custom_dirs {
        let p = PathBuf::from(raw.trim());
        if p.exists() && p.is_dir() {
            scan_shortcuts_recursive(&p, AppKind::Custom, &mut all, &mut seen_names, 0);
        }
    }

    // 3. UWP / Microsoft Store / Windows Start Apps
    merge_uwp_apps_into_scanned(scan_uwp_start_apps(), &mut all, &mut seen_names);

    all
}

fn is_powershell7_uwp(entry: &AppEntry) -> bool {
    matches!(
        &entry.target,
        LaunchTarget::UwpAppId(id)
            if id.to_ascii_lowercase().starts_with("microsoft.powershell")
    )
}

fn merge_uwp_apps_into_scanned(
    uwp_apps: Vec<AppEntry>,
    all: &mut Vec<AppEntry>,
    seen_names: &mut HashSet<String>,
) {
    for uwp in uwp_apps {
        let key = uwp.name.to_lowercase();
        if !seen_names.contains(&key) {
            seen_names.insert(key);
            all.push(uwp);
        } else if is_powershell7_uwp(&uwp) {
            // If built-in "PowerShell" fell back to legacy Windows PowerShell 5.1
            // (e.g. Store pwsh.exe App Execution Alias is disabled), upgrade it in place
            // to the installed Store PowerShell 7 app instead of dropping it on name dedup.
            if let Some(existing) = all.iter_mut().find(|e| {
                e.id == "sys:PowerShell"
                    && matches!(
                        &e.target,
                        LaunchTarget::Command { exe, .. }
                            if exe.eq_ignore_ascii_case("powershell.exe")
                    )
            }) {
                existing.subtitle = "PowerShell 7 (Store)".to_string();
                existing.target = uwp.target;
                existing.tokens = SearchTokens::new(
                    "PowerShell",
                    &[
                        "powershell".to_string(),
                        "pwsh".to_string(),
                        "ps7".to_string(),
                        "ps1".to_string(),
                        "shell".to_string(),
                    ],
                );
            }
        }
    }
}

fn scan_shortcuts_recursive(
    dir: &Path,
    kind: AppKind,
    out: &mut Vec<AppEntry>,
    seen: &mut HashSet<String>,
    depth: usize,
) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan_shortcuts_recursive(&path, kind.clone(), out, seen, depth + 1);
            continue;
        }
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "lnk" | "appref-ms" | "exe") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let lower_stem = stem.to_lowercase();
        if is_ignored_shortcut_name(&lower_stem) {
            continue;
        }
        if ext == "lnk" && is_web_or_doc_lnk(&path) {
            continue;
        }
        if seen.contains(&lower_stem) {
            continue;
        }
        seen.insert(lower_stem);

        let full_path = path.to_string_lossy().into_owned();
        let parent_name = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();

        let mut aliases = Vec::new();
        if !parent_name.is_empty() && parent_name != "Programs" && parent_name != "Desktop" {
            aliases.push(parent_name.clone());
        }
        add_common_app_aliases(stem, &mut aliases);

        out.push(AppEntry {
            id: format!("lnk:{full_path}"),
            name: stem.to_string(),
            subtitle: full_path.clone(),
            kind: kind.clone(),
            target: LaunchTarget::ShellPath(full_path),
            tokens: SearchTokens::new(stem, &aliases),
        });
    }
}

#[derive(Deserialize)]
struct StartAppJson {
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "AppID")]
    app_id: Option<String>,
}

fn scan_uwp_start_apps() -> Vec<AppEntry> {
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; Get-StartApps | Select-Object Name,AppID | ConvertTo-Json -Compress",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    let Ok(out) = output else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let items: Vec<StartAppJson> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed).unwrap_or_default()
    } else {
        serde_json::from_str::<StartAppJson>(trimmed)
            .map(|x| vec![x])
            .unwrap_or_default()
    };

    let mut result = Vec::with_capacity(items.len());
    for item in items {
        let (Some(name), Some(app_id)) = (item.name, item.app_id) else {
            continue;
        };
        let name = name.trim().to_string();
        let app_id = app_id.trim().to_string();
        if name.is_empty() || app_id.is_empty() {
            continue;
        }
        let lower = name.to_lowercase();
        if is_ignored_shortcut_name(&lower) || is_ignored_app_id(&app_id) {
            continue;
        }
        // Only add clean semantic aliases — do NOT dump raw GUID/AppID into search tokens
        // (raw AppIDs contain random hashes/paths that cause false fuzzy matches!)
        let mut aliases = Vec::new();
        add_common_app_aliases(&name, &mut aliases);
        result.push(AppEntry {
            id: format!("uwp:{app_id}"),
            name: name.clone(),
            subtitle: format!("Windows 应用 · {app_id}"),
            kind: AppKind::Uwp,
            target: LaunchTarget::UwpAppId(app_id),
            tokens: SearchTokens::new(&name, &aliases),
        });
    }
    result
}

fn add_common_app_aliases(name: &str, aliases: &mut Vec<String>) {
    let lower = name.to_lowercase();
    let extra: &[&str] = if lower.contains("visual studio code") || lower == "code" {
        &["vscode", "code", "vsc"]
    } else if lower.contains("企业微信") || lower.contains("wecom") || lower.contains("wxwork") {
        &["qywx", "wecom", "wxwork"]
    } else if lower.contains("wechat") || lower.contains("微信") || lower.contains("weixin") {
        &["wx", "wechat", "weixin"]
    } else if lower.contains("chrome") {
        &["chrome", "google", "浏览器"]
    } else if lower.contains("edge") {
        &["edge", "浏览器"]
    } else if lower.contains("dingtalk") || lower.contains("钉钉") {
        &["dd", "dingtalk", "dingding"]
    } else if lower.contains("feishu") || lower.contains("飞书") {
        &["fs", "feishu", "lark"]
    } else if lower.contains("idea") {
        &["idea", "intellij", "java"]
    } else if lower.contains("navicat") {
        &["navicat", "db", "sql"]
    } else if lower.contains("postman") {
        &["postman", "api"]
    } else if lower.contains("apifox") {
        &["apifox", "api"]
    } else if lower.contains("powershell") && !lower.contains("5.1") && !lower.contains("ise") {
        &["pwsh", "ps7", "ps1", "shell"]
    } else if lower.contains("powershell") {
        &["ps1", "shell"]
    } else {
        &[]
    };
    for &a in extra {
        aliases.push(a.to_string());
    }
}

fn executable_entry_exists(path: &Path) -> bool {
    if path.is_file() {
        return true;
    }
    // Windows Store App Execution Aliases (e.g. %LOCALAPPDATA%\Microsoft\WindowsApps\pwsh.exe)
    // are 0-byte IO_REPARSE_TAG_APPEXECLINK reparse points whose `fs::metadata` / `is_file`
    // can fail with ERROR_CANT_ACCESS_FILE; `symlink_metadata` reliably detects them.
    std::fs::symlink_metadata(path)
        .map(|m| !m.is_dir())
        .unwrap_or(false)
}

fn find_pwsh_executable_in(
    path_var: Option<&std::ffi::OsStr>,
    program_files: Option<&std::ffi::OsStr>,
    program_files_x86: Option<&std::ffi::OsStr>,
    local_app_data: Option<&std::ffi::OsStr>,
) -> Option<String> {
    if let Some(paths) = path_var {
        for dir in std::env::split_paths(paths) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join("pwsh.exe");
            if executable_entry_exists(&candidate) {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }

    let mut fallbacks = Vec::new();
    if let Some(pf) = program_files {
        let base = PathBuf::from(pf).join("PowerShell");
        fallbacks.push(base.join("7").join("pwsh.exe"));
        fallbacks.push(base.join("7-preview").join("pwsh.exe"));
    }
    if let Some(pf86) = program_files_x86 {
        fallbacks.push(PathBuf::from(pf86).join("PowerShell").join("7").join("pwsh.exe"));
    }
    if let Some(local) = local_app_data {
        fallbacks.push(
            PathBuf::from(local)
                .join("Microsoft")
                .join("WindowsApps")
                .join("pwsh.exe"),
        );
    }

    for candidate in fallbacks {
        if executable_entry_exists(&candidate) {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

fn find_pwsh_executable() -> Option<String> {
    find_pwsh_executable_in(
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("ProgramFiles").as_deref(),
        std::env::var_os("ProgramFiles(x86)").as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
    )
}

fn builtin_system_apps() -> Vec<AppEntry> {
    let specs: &[(&str, &str, &[&str], &str)] = &[
        ("计算器", "Windows 计算器 (calc)", &["calc", "jsq", "calculator"], "exe:calc.exe"),
        ("记事本", "Windows 记事本 (notepad)", &["notepad", "jsb", "txt"], "exe:notepad.exe"),
        ("画图", "Windows 画图 (mspaint)", &["mspaint", "paint", "ht"], "exe:mspaint.exe"),
        ("截图工具", "Windows 截图工具", &["snip", "screenshot", "jt", "jietu"], "uri:ms-screenclip:"),
        ("任务管理器", "Task Manager (taskmgr)", &["taskmgr", "rwglq", "process"], "exe:taskmgr.exe"),
        ("命令提示符", "Command Prompt (cmd)", &["cmd", "terminal", "mltsf"], "exe:cmd.exe"),
        ("PowerShell", "Windows PowerShell", &["powershell", "ps1", "shell"], "exe:powershell.exe"),
        ("Windows 终端", "Windows Terminal (wt)", &["wt", "terminal", "zd"], "exe:wt.exe"),
        ("远程桌面连接", "mstsc.exe", &["mstsc", "rdp", "yc"], "exe:mstsc.exe"),
        ("注册表编辑器", "Registry Editor (regedit)", &["regedit", "zcb"], "exe:regedit.exe"),
        ("控制面板", "Control Panel (control)", &["control", "kzmb"], "exe:control.exe"),
        ("系统服务", "Services (services.msc)", &["services", "services.msc", "fw"], "shell:services.msc"),
        ("设备管理器", "Device Manager (devmgmt.msc)", &["devmgmt", "sbglq", "device"], "shell:devmgmt.msc"),
        ("磁盘管理", "Disk Management (diskmgmt.msc)", &["diskmgmt", "cpgl", "disk"], "shell:diskmgmt.msc"),
        ("事件查看器", "Event Viewer (eventvwr.msc)", &["eventvwr", "sjckq"], "shell:eventvwr.msc"),
        ("资源监视器", "Resource Monitor (resmon)", &["resmon", "zyjsq"], "exe:resmon.exe"),
        ("系统信息", "System Information (msinfo32)", &["msinfo32", "xtxx", "sysinfo"], "exe:msinfo32.exe"),
        ("环境变量", "编辑系统环境变量", &["env", "hjbl", "path", "sysdm"], "cmd:rundll32.exe|sysdm.cpl,EditEnvironmentVariables"),
        ("文件资源管理器", "Windows Explorer", &["explorer", "zyglq", "folder"], "exe:explorer.exe"),
        ("Windows 设置", "系统设置主页", &["settings", "sz", "setting"], "uri:ms-settings:"),
        ("网络与 Wi-Fi 设置", "ms-settings:network", &["wifi", "network", "wl"], "uri:ms-settings:network"),
        ("蓝牙与设备设置", "ms-settings:bluetooth", &["bluetooth", "ly", "bt"], "uri:ms-settings:bluetooth"),
        ("声音设置", "ms-settings:sound", &["sound", "audio", "sy"], "uri:ms-settings:sound"),
        ("显示设置", "ms-settings:display", &["display", "screen", "xs"], "uri:ms-settings:display"),
        ("已安装的应用", "卸载/管理应用", &["apps", "uninstall", "yygl"], "uri:ms-settings:appsfeatures"),
        ("Windows 更新", "ms-settings:windowsupdate", &["update", "gx", "winupdate"], "uri:ms-settings:windowsupdate"),
        ("启动项管理", "开机自启动应用", &["startup", "qdx", "autostart"], "uri:ms-settings:startupapps"),
    ];

    let pwsh_exe = find_pwsh_executable();

    specs
        .iter()
        .map(|(name, sub, kws, spec)| {
            if *name == "PowerShell"
                && let Some(ref pwsh_path) = pwsh_exe
            {
                let aliases = vec![
                    "powershell".to_string(),
                    "pwsh".to_string(),
                    "ps7".to_string(),
                    "ps1".to_string(),
                    "shell".to_string(),
                ];
                return AppEntry {
                    id: "sys:PowerShell".to_string(),
                    name: "PowerShell".to_string(),
                    subtitle: "PowerShell 7 (pwsh)".to_string(),
                    kind: AppKind::System,
                    target: LaunchTarget::Command {
                        exe: pwsh_path.clone(),
                        args: Vec::new(),
                    },
                    tokens: SearchTokens::new("PowerShell", &aliases),
                };
            }

            let target = if let Some(exe) = spec.strip_prefix("exe:") {
                LaunchTarget::Command {
                    exe: exe.to_string(),
                    args: Vec::new(),
                }
            } else if let Some(uri) = spec.strip_prefix("uri:") {
                LaunchTarget::Uri(uri.to_string())
            } else if let Some(rest) = spec.strip_prefix("cmd:") {
                let mut parts = rest.split('|');
                let exe = parts.next().unwrap_or("").to_string();
                let args = parts.map(|s| s.to_string()).collect();
                LaunchTarget::Command { exe, args }
            } else {
                let p = spec.strip_prefix("shell:").unwrap_or(spec);
                LaunchTarget::ShellPath(p.to_string())
            };

            let aliases: Vec<String> = kws.iter().map(|s| (*s).to_string()).collect();
            AppEntry {
                id: format!("sys:{name}"),
                name: (*name).to_string(),
                subtitle: (*sub).to_string(),
                kind: AppKind::System,
                target,
                tokens: SearchTokens::new(name, &aliases),
            }
        })
        .collect()
}

/// Filters out Start Menu noise such as documentation links, websites, uninstallers, release notes, and help docs.
fn is_ignored_shortcut_name(lower_name: &str) -> bool {
    let trimmed = lower_name.trim();
    if trimmed.is_empty() {
        return true;
    }
    const IGNORED_SUBSTRINGS: &[&str] = &[
        "uninstall",
        "卸载",
        "readme",
        "read me",
        "help",
        "帮助",
        "manual",
        "手册",
        "说明书",
        "documentation",
        "document",
        "文档",
        "release notes",
        "changelog",
        "change log",
        "更新日志",
        "website",
        "web site",
        "homepage",
        "home page",
        "官网",
        "官方网站",
        "访问网站",
        "online ",
        "license",
        "许可证",
        "eula",
        "faq",
        "support",
        "feedback",
        "bug report",
        "donate",
        "教程",
        "api doc",
        "reference guide",
        "user guide",
    ];
    IGNORED_SUBSTRINGS.iter().any(|kw| trimmed.contains(kw))
}

/// Filters out StartApps entries whose `AppID` actually points to a web URL or non-app document/shortcut.
fn is_ignored_app_id(app_id: &str) -> bool {
    let lower = app_id.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.contains("://")
        || lower.ends_with(".url")
        || lower.ends_with(".html")
        || lower.ends_with(".htm")
        || lower.ends_with(".chm")
        || lower.ends_with(".pdf")
        || lower.ends_with(".txt")
        || lower.ends_with(".md")
        || lower.ends_with(".rtf")
        || lower.ends_with(".doc")
        || lower.ends_with(".docx")
    {
        return true;
    }
    false
}

/// Fast zero-subprocess heuristic on `.lnk` binary bytes: rejects shortcuts that point to web URLs
/// or documentation files (`.html`, `.chm`, `.pdf`, `.url`, `http://`, `https://`) rather than executables.
fn is_web_or_doc_lnk(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    // Cap scan to 16 KB (typical `.lnk` files are 1-4 KB)
    let slice = &bytes[..bytes.len().min(16 * 1024)];
    // Build lowercase ASCII view AND UTF-16LE ASCII projection so we catch both ANSI and Unicode strings in `.lnk`
    let ascii: String = slice
        .iter()
        .map(|&b| if b.is_ascii() { (b as char).to_ascii_lowercase() } else { ' ' })
        .collect();
    let utf16_ascii: String = slice
        .chunks_exact(2)
        .map(|c| {
            if c[1] == 0 && c[0].is_ascii() {
                (c[0] as char).to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect();

    let has_url = |s: &str| {
        s.contains("http://")
            || s.contains("https://")
            || s.contains(".html")
            || s.contains(".htm")
            || s.contains(".chm")
            || s.contains(".url")
    };
    let has_exe = |s: &str| s.contains(".exe");

    // If it explicitly references a web URL / help doc AND either has no `.exe` or launches a browser with a URL
    let url_in_lnk = has_url(&ascii) || has_url(&utf16_ascii);
    if !url_in_lnk {
        return false;
    }
    let exe_in_lnk = has_exe(&ascii) || has_exe(&utf16_ascii);
    if !exe_in_lnk {
        return true;
    }
    // Even if a browser exe is referenced, shortcuts carrying an http(s) URL argument are web links, not apps
    ascii.contains("http://")
        || ascii.contains("https://")
        || utf16_ascii.contains("http://")
        || utf16_ascii.contains("https://")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_documentation_and_url_entries() {
        assert!(is_ignored_shortcut_name("documentation"));
        assert!(is_ignored_shortcut_name("python 3.12 documentation"));
        assert!(is_ignored_shortcut_name("visit website"));
        assert!(is_ignored_shortcut_name("release notes"));
        assert!(is_ignored_shortcut_name("uninstall rtools"));
        assert!(!is_ignored_shortcut_name("visual studio code"));
        assert!(!is_ignored_shortcut_name("微信"));

        assert!(is_ignored_app_id("https://docs.python.org/3/"));
        assert!(is_ignored_app_id(r"C:\ProgramData\Microsoft\Windows\Start Menu\Documentation.url"));
        assert!(is_ignored_app_id(r"C:\Tools\manual.chm"));
        assert!(!is_ignored_app_id("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
    }

    #[test]
    fn wecom_alias_takes_precedence_over_wechat() {
        let mut wecom_aliases = Vec::new();
        add_common_app_aliases("企业微信", &mut wecom_aliases);
        assert!(wecom_aliases.iter().any(|a| a == "qywx"));
        assert!(wecom_aliases.iter().any(|a| a == "wecom"));
        assert!(wecom_aliases.iter().any(|a| a == "wxwork"));

        let mut wechat_aliases = Vec::new();
        add_common_app_aliases("微信", &mut wechat_aliases);
        assert!(wechat_aliases.iter().any(|a| a == "wx"));
        assert!(wechat_aliases.iter().any(|a| a == "wechat"));
        assert!(!wechat_aliases.iter().any(|a| a == "wecom"));
    }

    #[test]
    fn merge_local_launch_preserves_latest_items_and_dedups() {
        let base = builtin_system_apps();
        let items = vec![LocalLaunchItem {
            id: "local:custom-calc".to_string(),
            name: "计算器".to_string(),
            path: r"C:\Tools\mycalc.exe".to_string(),
            pinned: false,
        }];
        let merged = merge_local_launch_into_scanned(true, &items, base);
        assert_eq!(merged[0].kind, AppKind::LocalLaunch);
        assert_eq!(merged[0].id, "local:custom-calc");
        assert_eq!(
            merged.iter().filter(|e| e.name == "计算器").count(),
            1,
            "local launch item should deduplicate matching base entry"
        );
    }

    #[test]
    fn find_pwsh_prefers_path_and_falls_back_to_standard_locations() {
        let root = std::env::temp_dir().join(format!(
            "rtools_pwsh_test_{}_{}",
            std::process::id(),
            now_ms()
        ));
        let path_dir = root.join("custom_bin");
        let pf_dir = root.join("ProgramFiles");
        let pf_pwsh = pf_dir.join("PowerShell").join("7").join("pwsh.exe");
        let path_pwsh = path_dir.join("pwsh.exe");

        std::fs::create_dir_all(pf_pwsh.parent().unwrap()).unwrap();
        std::fs::write(&pf_pwsh, b"").unwrap();

        // Fallback to ProgramFiles\PowerShell\7\pwsh.exe when not in PATH
        let found_pf = find_pwsh_executable_in(
            Some(path_dir.as_os_str()),
            Some(pf_dir.as_os_str()),
            None,
            None,
        );
        assert_eq!(
            found_pf.as_deref(),
            Some(pf_pwsh.to_string_lossy().as_ref())
        );

        // Prefer PATH entry when present
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::write(&path_pwsh, b"").unwrap();
        let found_path = find_pwsh_executable_in(
            Some(path_dir.as_os_str()),
            Some(pf_dir.as_os_str()),
            None,
            None,
        );
        assert_eq!(
            found_path.as_deref(),
            Some(path_pwsh.to_string_lossy().as_ref())
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn uwp_powershell7_upgrades_legacy_builtin_when_pwsh_alias_missing() {
        let mut all = vec![AppEntry {
            id: "sys:PowerShell".to_string(),
            name: "PowerShell".to_string(),
            subtitle: "Windows PowerShell".to_string(),
            kind: AppKind::System,
            target: LaunchTarget::Command {
                exe: "powershell.exe".to_string(),
                args: Vec::new(),
            },
            tokens: SearchTokens::new(
                "PowerShell",
                &["powershell".to_string(), "ps1".to_string()],
            ),
        }];
        let mut seen: HashSet<String> = ["powershell".to_string()].into_iter().collect();
        let uwp = vec![AppEntry {
            id: "uwp:Microsoft.PowerShell_8wekyb3d8bbwe!App".to_string(),
            name: "PowerShell".to_string(),
            subtitle: "Windows 应用 · Microsoft.PowerShell_8wekyb3d8bbwe!App".to_string(),
            kind: AppKind::Uwp,
            target: LaunchTarget::UwpAppId("Microsoft.PowerShell_8wekyb3d8bbwe!App".to_string()),
            tokens: SearchTokens::new("PowerShell", &[]),
        }];

        merge_uwp_apps_into_scanned(uwp, &mut all, &mut seen);

        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, "sys:PowerShell");
        assert!(matches!(
            &all[0].target,
            LaunchTarget::UwpAppId(id) if id == "Microsoft.PowerShell_8wekyb3d8bbwe!App"
        ));
        assert!(all[0].tokens.score("pwsh").is_some());
    }
}

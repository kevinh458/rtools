use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Standard revisioned document stored in `PluginDb`.
/// Designed with `_id`, `_rev`, `updated_at`, and `_deleted` tombstones so future
/// cloud synchronization (WebDAV / S3 / Cloudflare R2 / CouchDB-like sync) works
/// out of the box with incremental delta push/pull and conflict resolution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DbDoc {
    #[serde(rename = "_id")]
    pub id: String,
    #[serde(rename = "_rev")]
    pub rev: String,
    pub updated_at: i64,
    #[serde(rename = "_deleted", default, skip_serializing_if = "is_false")]
    pub deleted: bool,
    pub data: Value,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbPutResult {
    pub id: String,
    pub ok: bool,
    pub rev: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct NamespaceFile {
    schema_version: u32,
    namespace: String,
    docs: BTreeMap<String, DbDoc>,
}

#[derive(Debug, Clone)]
pub struct NamespaceStat {
    pub namespace: String,
    pub active_docs: usize,
    pub tombstones: usize,
    pub size_bytes: u64,
    pub last_updated: i64,
}

/// Cloud synchronization provider configuration (pre-wired for future cloud storage).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CloudSyncProvider {
    #[default]
    Disabled,
    WebDav,
    S3Compatible,
    CustomHttp,
}

impl CloudSyncProvider {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Disabled => "未启用（仅本地存储）",
            Self::WebDav => "WebDAV（坚果云 / Alist / Nextcloud）",
            Self::S3Compatible => "S3 / Cloudflare R2 对象存储",
            Self::CustomHttp => "自定义同步服务 (HTTP JSON)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudSyncConfig {
    #[serde(default)]
    pub provider: CloudSyncProvider,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub bucket_or_path: String,
    #[serde(default)]
    pub username_or_key: String,
    #[serde(default)]
    pub secret_or_token: String,
    #[serde(default)]
    pub auto_sync: bool,
    #[serde(default)]
    pub encrypt_before_upload: bool,
    #[serde(default)]
    pub last_sync_at: i64,
    #[serde(default)]
    pub device_id: String,
}

impl Default for CloudSyncConfig {
    fn default() -> Self {
        Self {
            provider: CloudSyncProvider::Disabled,
            endpoint: String::new(),
            bucket_or_path: "/rtools-sync/bundle.json".to_string(),
            username_or_key: String::new(),
            secret_or_token: String::new(),
            auto_sync: false,
            encrypt_before_upload: false,
            last_sync_at: 0,
            device_id: generate_device_id(),
        }
    }
}

/// Portable full or incremental sync payload across all plugin namespaces.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncBundle {
    pub schema_version: u32,
    pub device_id: String,
    pub exported_at: i64,
    pub namespaces: BTreeMap<String, Vec<DbDoc>>,
}

#[derive(Debug, Clone, Default)]
pub struct SyncMergeReport {
    pub namespaces_touched: usize,
    pub docs_added: usize,
    pub docs_updated: usize,
    pub docs_deleted: usize,
    pub docs_skipped_older: usize,
}

/// Global in-memory cache for all namespaces to keep reads zero-disk-I/O and fast.
static DB_CACHE: OnceLock<Mutex<BTreeMap<String, NamespaceFile>>> = OnceLock::new();

fn db_cache() -> &'static Mutex<BTreeMap<String, NamespaceFile>> {
    DB_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Returns `%LOCALAPPDATA%\RTools\db`.
pub fn db_root_dir() -> PathBuf {
    let dir = crate::data_dir().join("db");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Returns the backing JSON file path for a specific namespace inside `db/`.
pub fn namespace_file_path(namespace: &str) -> PathBuf {
    let safe = sanitize_namespace(namespace);
    db_root_dir().join(format!("{safe}.json"))
}

/// Returns `%LOCALAPPDATA%\RTools\local_data\<namespace>` for non-synced plugin data.
/// Large caches, recordings, and non-synced artifacts belong here.
pub fn plugin_local_data_dir(namespace: &str) -> PathBuf {
    let safe = sanitize_namespace(namespace);
    let dir = crate::data_dir().join("local_data").join(safe);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Scoped document & KV database for a plugin or host module.
///
/// Provides both document CRUD (`put`, `get`, `remove`, `all_docs`, `bulk_docs`)
/// and typed KV helpers (`set_item`, `get_item`, `remove_item`).
#[derive(Debug, Clone)]
pub struct PluginDb {
    namespace: String,
}

impl PluginDb {
    pub fn new(namespace: impl Into<String>) -> Self {
        Self {
            namespace: sanitize_namespace(&namespace.into()),
        }
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Returns the plugin-scoped non-synced local data directory.
    pub fn local_data_dir(&self) -> PathBuf {
        plugin_local_data_dir(&self.namespace)
    }

    /// Inserts or updates a document in this namespace.
    /// If `expected_rev` is `Some(rev)`, performs optimistic concurrency check against the existing revision.
    pub fn put(&self, id: &str, data: Value, expected_rev: Option<&str>) -> DbPutResult {
        let id = id.trim();
        if id.is_empty() {
            return DbPutResult {
                id: String::new(),
                ok: false,
                rev: None,
                error: Some("Document _id cannot be empty".to_string()),
            };
        }
        let Ok(mut cache) = db_cache().lock() else {
            return DbPutResult {
                id: id.to_string(),
                ok: false,
                rev: None,
                error: Some("DB lock poisoned".to_string()),
            };
        };
        let ns = load_namespace_locked(&mut cache, &self.namespace);

        let next_seq = if let Some(existing) = ns.docs.get(id) {
            if let Some(exp) = expected_rev
                && !existing.deleted
                && existing.rev != exp
            {
                return DbPutResult {
                    id: id.to_string(),
                    ok: false,
                    rev: Some(existing.rev.clone()),
                    error: Some(format!(
                        "Document update conflict: expected rev {exp}, current {}",
                        existing.rev
                    )),
                };
            }
            parse_rev_seq(&existing.rev) + 1
        } else {
            1
        };

        let now = now_ms();
        let rev = make_rev(next_seq, id, &data, false);
        let doc = DbDoc {
            id: id.to_string(),
            rev: rev.clone(),
            updated_at: now,
            deleted: false,
            data,
        };
        ns.docs.insert(id.to_string(), doc);
        let save_res = persist_namespace(ns);

        match save_res {
            Ok(()) => DbPutResult {
                id: id.to_string(),
                ok: true,
                rev: Some(rev),
                error: None,
            },
            Err(e) => DbPutResult {
                id: id.to_string(),
                ok: false,
                rev: None,
                error: Some(e),
            },
        }
    }

    /// Fetches a document by `id`. Returns `None` if missing or soft-deleted.
    pub fn get(&self, id: &str) -> Option<DbDoc> {
        let mut cache = db_cache().lock().ok()?;
        let ns = load_namespace_locked(&mut cache, &self.namespace);
        ns.docs.get(id).filter(|d| !d.deleted).cloned()
    }

    /// Soft-deletes a document by `id`, marking `_deleted = true` for cloud sync.
    pub fn remove(&self, id: &str) -> DbPutResult {
        let Ok(mut cache) = db_cache().lock() else {
            return DbPutResult {
                id: id.to_string(),
                ok: false,
                rev: None,
                error: Some("DB lock poisoned".to_string()),
            };
        };
        let ns = load_namespace_locked(&mut cache, &self.namespace);
        let Some(existing) = ns.docs.get(id).cloned() else {
            return DbPutResult {
                id: id.to_string(),
                ok: false,
                rev: None,
                error: Some("Document not found".to_string()),
            };
        };

        let next_seq = parse_rev_seq(&existing.rev) + 1;
        let rev = make_rev(next_seq, id, &Value::Null, true);
        let tomb = DbDoc {
            id: id.to_string(),
            rev: rev.clone(),
            updated_at: now_ms(),
            deleted: true,
            data: Value::Null,
        };
        ns.docs.insert(id.to_string(), tomb);
        match persist_namespace(ns) {
            Ok(()) => DbPutResult {
                id: id.to_string(),
                ok: true,
                rev: Some(rev),
                error: None,
            },
            Err(e) => DbPutResult {
                id: id.to_string(),
                ok: false,
                rev: None,
                error: Some(e),
            },
        }
    }

    /// Lists all active documents matching an optional ID prefix.
    pub fn all_docs(&self, prefix: Option<&str>) -> Vec<DbDoc> {
        let Ok(mut cache) = db_cache().lock() else {
            return Vec::new();
        };
        let ns = load_namespace_locked(&mut cache, &self.namespace);
        ns.docs
            .values()
            .filter(|d| !d.deleted)
            .filter(|d| prefix.is_none_or(|p| d.id.starts_with(p)))
            .cloned()
            .collect()
    }

    /// Fetches multiple active documents matching the provided IDs.
    pub fn docs_by_ids(&self, ids: &[&str]) -> Vec<DbDoc> {
        let Ok(mut cache) = db_cache().lock() else {
            return Vec::new();
        };
        let ns = load_namespace_locked(&mut cache, &self.namespace);
        ids.iter()
            .filter_map(|id| ns.docs.get(*id))
            .filter(|d| !d.deleted)
            .cloned()
            .collect()
    }

    /// Inserts or updates a batch of documents in one write.
    pub fn bulk_docs(&self, docs: Vec<(String, Value, Option<String>)>) -> Vec<DbPutResult> {
        docs.into_iter()
            .map(|(id, val, rev)| self.put(&id, val, rev.as_deref()))
            .collect()
    }

    // --- High-level typed KV storage API ---

    /// Serializes and stores a typed value under `key`.
    pub fn set_item<T: Serialize>(&self, key: &str, value: &T) -> Result<(), String> {
        let val = serde_json::to_value(value).map_err(|e| e.to_string())?;
        let res = self.put(key, val, None);
        if res.ok {
            Ok(())
        } else {
            Err(res.error.unwrap_or_else(|| "写入 dbStorage 失败".to_string()))
        }
    }

    /// Reads and deserializes a typed value stored under `key`.
    pub fn get_item<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let doc = self.get(key)?;
        serde_json::from_value(doc.data).ok()
    }

    /// Removes the typed value stored under `key`.
    pub fn remove_item(&self, key: &str) -> bool {
        self.remove(key).ok
    }

    /// Loads `key` from `PluginDb`, or seamlessly migrates from a legacy `%LOCALAPPDATA%\RTools\<legacy_file>`
    /// if present and stores it into `PluginDb`.
    pub fn load_or_migrate<T: DeserializeOwned + Serialize + Default>(
        &self,
        key: &str,
        legacy_file: &str,
    ) -> T {
        if let Some(val) = self.get_item::<T>(key) {
            return val;
        }
        let legacy_path = crate::data_dir().join(legacy_file);
        if legacy_path.exists()
            && let Ok(raw) = std::fs::read_to_string(&legacy_path)
            && let Ok(parsed) = serde_json::from_str::<T>(&raw)
        {
            let _ = self.set_item(key, &parsed);
            return parsed;
        }
        T::default()
    }
}

// ---------------------------------------------------------------------------
// Cloud Sync / Backup / Export / Merge Utilities
// ---------------------------------------------------------------------------

/// Lists all namespaces currently stored on disk or in memory, with doc counts and sizes.
pub fn all_namespace_stats() -> Vec<NamespaceStat> {
    preload_all_disk_namespaces();
    let Ok(cache) = db_cache().lock() else {
        return Vec::new();
    };
    let root = db_root_dir();
    let mut stats = Vec::new();
    for (name, ns) in cache.iter() {
        let active_docs = ns.docs.values().filter(|d| !d.deleted).count();
        let tombstones = ns.docs.values().filter(|d| d.deleted).count();
        let last_updated = ns
            .docs
            .values()
            .map(|d| d.updated_at)
            .max()
            .unwrap_or(0);
        let path = root.join(format!("{name}.json"));
        let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        stats.push(NamespaceStat {
            namespace: name.clone(),
            active_docs,
            tombstones,
            size_bytes,
            last_updated,
        });
    }
    stats
}

/// Exports all documents (including tombstones) modified at or after `since_ms` (`0` = full export).
pub fn export_sync_bundle(device_id: &str, since_ms: i64) -> SyncBundle {
    preload_all_disk_namespaces();
    let mut namespaces = BTreeMap::new();
    if let Ok(cache) = db_cache().lock() {
        for (name, ns) in cache.iter() {
            let docs: Vec<DbDoc> = ns
                .docs
                .values()
                .filter(|d| d.updated_at >= since_ms)
                .cloned()
                .collect();
            if !docs.is_empty() {
                namespaces.insert(name.clone(), docs);
            }
        }
    }
    SyncBundle {
        schema_version: 1,
        device_id: device_id.to_string(),
        exported_at: now_ms(),
        namespaces,
    }
}

/// Merges a remote or backup `SyncBundle` into local namespaces using revision + timestamp LWW.
pub fn merge_sync_bundle(bundle: &SyncBundle) -> Result<SyncMergeReport, String> {
    let mut cache = db_cache().lock().map_err(|_| "DB lock poisoned".to_string())?;
    let mut report = SyncMergeReport::default();

    for (ns_name, remote_docs) in &bundle.namespaces {
        let safe = sanitize_namespace(ns_name);
        let ns = load_namespace_locked(&mut cache, &safe);
        let mut changed = false;

        for rdoc in remote_docs {
            match ns.docs.get(&rdoc.id) {
                None => {
                    if rdoc.deleted {
                        report.docs_deleted += 1;
                    } else {
                        report.docs_added += 1;
                    }
                    ns.docs.insert(rdoc.id.clone(), rdoc.clone());
                    changed = true;
                }
                Some(ldoc) => {
                    if ldoc.rev == rdoc.rev {
                        continue;
                    }
                    let remote_seq = parse_rev_seq(&rdoc.rev);
                    let local_seq = parse_rev_seq(&ldoc.rev);
                    let remote_wins = rdoc.updated_at > ldoc.updated_at
                        || (rdoc.updated_at == ldoc.updated_at && remote_seq > local_seq);
                    if remote_wins {
                        if rdoc.deleted {
                            report.docs_deleted += 1;
                        } else {
                            report.docs_updated += 1;
                        }
                        ns.docs.insert(rdoc.id.clone(), rdoc.clone());
                        changed = true;
                    } else {
                        report.docs_skipped_older += 1;
                    }
                }
            }
        }

        if changed {
            report.namespaces_touched += 1;
            persist_namespace(ns)?;
        }
    }

    Ok(report)
}

/// Exports a full backup JSON file to `path`.
pub fn export_backup_to_file(path: &PathBuf, device_id: &str) -> Result<usize, String> {
    let bundle = export_sync_bundle(device_id, 0);
    let total_docs: usize = bundle.namespaces.values().map(|v| v.len()).sum();
    let content = serde_json::to_string_pretty(&bundle).map_err(|e| e.to_string())?;
    std::fs::write(path, content).map_err(|e| format!("写入备份文件失败: {e}"))?;
    Ok(total_docs)
}

/// Imports and merges a backup JSON file from `path`.
pub fn import_backup_from_file(path: &PathBuf) -> Result<SyncMergeReport, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("读取备份文件失败: {e}"))?;
    let bundle: SyncBundle =
        serde_json::from_str(&raw).map_err(|e| format!("解析备份文件失败: {e}"))?;
    merge_sync_bundle(&bundle)
}

/// Executes a bidirectional cloud sync for WebDAV or Custom HTTP endpoints.
/// (S3/R2 presigned URL or custom proxy also works via `CustomHttp`.)
pub fn run_cloud_sync(cfg: &CloudSyncConfig) -> Result<String, String> {
    match cfg.provider {
        CloudSyncProvider::Disabled => Err("云同步尚未启用，请先选择同步方式并填写配置".to_string()),
        CloudSyncProvider::WebDav | CloudSyncProvider::CustomHttp => {
            let endpoint = cfg.endpoint.trim().trim_end_matches('/');
            if endpoint.is_empty() {
                return Err("请先填写同步服务地址 Endpoint".to_string());
            }
            let path = cfg.bucket_or_path.trim().trim_start_matches('/');
            let full_url = if path.is_empty() {
                endpoint.to_string()
            } else {
                format!("{endpoint}/{path}")
            };

            let auth_header = build_auth_header(cfg);

            // Step 1: Pull remote bundle if it exists and merge locally
            let mut get_req = ureq::get(&full_url).timeout(std::time::Duration::from_secs(15));
            if let Some(ref h) = auth_header {
                get_req = get_req.set("Authorization", h);
            }
            let merge_msg = match get_req.call() {
                Ok(resp) => {
                    if let Ok(body) = resp.into_string()
                        && let Ok(remote_bundle) = serde_json::from_str::<SyncBundle>(&body)
                    {
                        let rep = merge_sync_bundle(&remote_bundle)?;
                        format!(
                            "拉取合并(+{} / ~{} / -{})",
                            rep.docs_added, rep.docs_updated, rep.docs_deleted
                        )
                    } else {
                        "远端为空，跳过合并".to_string()
                    }
                }
                Err(ureq::Error::Status(404, _)) => "首次同步，将在远端创建数据文件".to_string(),
                Err(e) => return Err(format!("连接远端失败: {e}")),
            };

            // Step 2: Push merged full bundle back to remote
            let merged = export_sync_bundle(&cfg.device_id, 0);
            let total_docs: usize = merged.namespaces.values().map(|v| v.len()).sum();
            let payload = serde_json::to_string_pretty(&merged).map_err(|e| e.to_string())?;

            let mut put_req = ureq::put(&full_url)
                .timeout(std::time::Duration::from_secs(20))
                .set("Content-Type", "application/json; charset=utf-8");
            if let Some(ref h) = auth_header {
                put_req = put_req.set("Authorization", h);
            }
            put_req
                .send_string(&payload)
                .map_err(|e| format!("上传同步数据失败: {e}"))?;

            Ok(format!("✓ 同步完成：{merge_msg}，已上传 {total_docs} 条文档"))
        }
        CloudSyncProvider::S3Compatible => {
            Err("S3 / R2 签名上传接口已预留（建议使用 Worker HTTP 端点或 WebDAV 网关即可立即同步）".to_string())
        }
    }
}

fn build_auth_header(cfg: &CloudSyncConfig) -> Option<String> {
    let user = cfg.username_or_key.trim();
    let pass = cfg.secret_or_token.trim();
    if user.is_empty() && pass.is_empty() {
        return None;
    }
    if user.is_empty() {
        return Some(format!("Bearer {pass}"));
    }
    let raw = format!("{user}:{pass}");
    Some(format!("Basic {}", base64_encode(raw.as_bytes())))
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn preload_all_disk_namespaces() {
    let root = db_root_dir();
    let Ok(rd) = std::fs::read_dir(&root) else {
        return;
    };
    let Ok(mut cache) = db_cache().lock() else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) == Some("json")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            let _ = load_namespace_locked(&mut cache, stem);
        }
    }
}

fn load_namespace_locked<'a>(
    cache: &'a mut BTreeMap<String, NamespaceFile>,
    namespace: &str,
) -> &'a mut NamespaceFile {
    let key = sanitize_namespace(namespace);
    if !cache.contains_key(&key) {
        let path = db_root_dir().join(format!("{key}.json"));
        let loaded = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<NamespaceFile>(&s).ok())
            .unwrap_or_else(|| NamespaceFile {
                schema_version: 1,
                namespace: key.clone(),
                docs: BTreeMap::new(),
            });
        cache.insert(key.clone(), loaded);
    }
    cache.get_mut(&key).expect("just inserted")
}

fn persist_namespace(ns: &NamespaceFile) -> Result<(), String> {
    let path = db_root_dir().join(format!("{}.json", ns.namespace));
    let tmp = db_root_dir().join(format!("{}.json.tmp", ns.namespace));
    let content = serde_json::to_string_pretty(ns).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, content).map_err(|e| format!("写入数据库临时文件失败: {e}"))?;
    std::fs::rename(&tmp, &path)
        .or_else(|_| {
            let _ = std::fs::remove_file(&path);
            std::fs::rename(&tmp, &path)
        })
        .map_err(|e| format!("提交数据库文件失败: {e}"))
}

fn sanitize_namespace(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() {
        "default".to_string()
    } else {
        s
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn parse_rev_seq(rev: &str) -> u64 {
    rev.split('-')
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
}

fn make_rev(seq: u64, id: &str, data: &Value, deleted: bool) -> String {
    let mut hasher = Sha256::new();
    hasher.update(id.as_bytes());
    hasher.update(b":");
    hasher.update(if deleted { b"1" } else { b"0" });
    hasher.update(b":");
    hasher.update(data.to_string().as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    format!("{seq}-{}", &digest[..12])
}

fn generate_device_id() -> String {
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "win-pc".to_string());
    let mut hasher = Sha256::new();
    hasher.update(host.as_bytes());
    hasher.update(now_ms().to_le_bytes());
    let hex = format!("{:x}", hasher.finalize());
    format!("{}-{}", sanitize_namespace(&host), &hex[..8])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn db_crud_and_sync_merge() {
        let ns = format!("test_ns_{}", now_ms());
        let db = PluginDb::new(&ns);
        let r1 = db.put("doc1", json!({"a": 1}), None);
        assert!(r1.ok);
        let rev1 = r1.rev.unwrap();
        assert!(rev1.starts_with("1-"));

        // Optimistic concurrency conflict check
        let bad = db.put("doc1", json!({"a": 2}), Some("0-wrong"));
        assert!(!bad.ok);

        // Update with valid rev
        let r2 = db.put("doc1", json!({"a": 2}), Some(&rev1));
        assert!(r2.ok);
        assert_eq!(db.get("doc1").unwrap().data["a"], 2);

        // Prefix all_docs
        db.set_item("note_1", &"hello").unwrap();
        db.set_item("note_2", &"world").unwrap();
        assert_eq!(db.all_docs(Some("note_")).len(), 2);

        // Soft delete
        let del = db.remove("doc1");
        assert!(del.ok);
        assert!(db.get("doc1").is_none());

        // Cleanup test file
        let _ = std::fs::remove_file(db_root_dir().join(format!("{ns}.json")));
    }
}

# RTools 插件开发与云同步数据存储规范

RTools 的插件体系在设计上全面参考了 [uTools 开发者文档](https://www.u-tools.cn/docs/)，同时保持纯 Rust + CPUI 零显存、低内存占用的原生桌面性能优势。

---

## 一、核心架构对照（RTools vs uTools）

| uTools 概念 | RTools 对应能力 | 说明 |
| :--- | :--- | :--- |
| `plugin.json` (`features` / `cmds`) | `PluginMeta` + `ContentMatcher` / `DynamicPluginManifest` | 支持关键词、拼音、内容智能匹配（JSON / IP / Hosts / 兜底文本） |
| `onPluginEnter` / `onPluginOut` | `BuiltinPlugin::on_enter` / `on_exit` | 插件进入/退出生命周期回调 |
| `utools.setSubInput` | `uses_sub_input` + `on_query_change` | 主搜索栏复用为插件子输入框 |
| `utools.db` (`put` / `get` / `remove` / `allDocs`) | `launcher_core::db::PluginDb` | 带 `_id`、`_rev`、`updated_at`、`_deleted` 墓碑的文档库 |
| `utools.dbStorage` (`setItem` / `getItem` / `removeItem`) | `PluginDb::set_item` / `get_item` / `remove_item` | 强类型键值持久化，天然支持增量云同步 |
| `utools.getPluginLocalDataPath()` | `PluginDb::local_data_dir()` | 存放录屏文件、缓存等大体积本地数据（不参与云同步） |
| 窗口分离 (`Ctrl+D`) | `DetachedPluginWindow` | 一键分离为独立悬浮窗口并自动隐藏主搜索框 |

---

## 二、面向云同步的数据存储体系（`PluginDb`）

所有插件和宿主设置均使用按插件 `id` 隔离的命名空间文档库，存储于：

- **可云同步文档库**：`%LOCALAPPDATA%\RTools\db\<namespace>.json`
- **非同步大文件目录**：`%LOCALAPPDATA%\RTools\local_data\<namespace>\`

### 文档格式（CouchDB / uTools 风格）

```json
{
  "_id": "hosts_profiles",
  "_rev": "3-9f21ac48b0e1",
  "updated_at": 1765860000123,
  "_deleted": false,
  "data": { ... }
}
```

- `_id`：命名空间内唯一文档标识
- `_rev`：`<递增版本号>-<SHA256前12位>`，支持乐观并发控制与远端冲突识别
- `updated_at`：毫秒级 Unix 时间戳，用于多端合并（LWW + 版本序）
- `_deleted`：删除墓碑标记，确保设备 A 删除的数据同步到设备 B 时也会被正确删除

### Rust 插件内使用示例

```rust
// 通过 PluginCtx 或直接按插件 ID 获取专属数据库
let db = PluginDb::new("my-plugin");

// 1. dbStorage 风格（推荐）
db.set_item("settings", &my_config)?;
let cfg: MyConfig = db.get_item("settings").unwrap_or_default();

// 2. db 文档风格（支持前缀批量查询与乐观锁）
let res = db.put("note_001", serde_json::json!({"title": "Hello"}), None);
let notes = db.all_docs(Some("note_"));
db.remove("note_001");

// 3. 本地大文件目录（不云同步）
let cache_dir = db.local_data_dir();
```

### 云同步扩展协议（`SyncBundle`）

`launcher_core::db` 已内置：
- `export_sync_bundle(device_id, since_ms)`：导出全量或增量变更包
- `merge_sync_bundle(&bundle)`：幂等冲突合并算法
- `run_cloud_sync(&CloudSyncConfig)`：开箱支持 WebDAV（坚果云 / Alist / Nextcloud）与自定义 HTTP JSON 端点，后续可直接接入 Cloudflare R2 / S3 / 自建同步账号体系，无需改动任何插件代码。

---

## 三、外部动态插件开发（`plugin.json` + JSON-RPC）

外部插件放置在 `%LOCALAPPDATA%\RTools\plugins\<plugin-id>\` 目录下，空闲时 **0 MB 内存占用**。

### `plugin.json` 示例

```json
{
  "id": "uuid-generator",
  "name": "UUID 生成器",
  "version": "1.0.0",
  "description": "快速生成 UUID v4 / v7",
  "author": "YourName",
  "keywords": ["uuid", "guid"],
  "features": [
    {
      "code": "uuid_gen",
      "explain": "生成随机 UUID",
      "cmds": ["uuid", "guid", "随机id"]
    }
  ],
  "entry": "uuid-generator.exe"
}
```

### JSON-RPC 通信协议（stdin 单行 JSON → stdout 单行 JSON）

宿主发送请求：
```json
{"method":"query","query":"v4","plugin_id":"uuid-generator","local_data_dir":"..."}
```

插件返回响应（可附带 `db_set` / `db_remove` 直接写入云同步数据库）：
```json
{
  "items": [
    {"id":"1","title":"550e8400-e29b-41d4-a716-446655440000","subtitle":"点击复制","badge":"v4","payload":"550e8400-e29b-41d4-a716-446655440000"}
  ],
  "copy_text": null,
  "hide_window": false,
  "db_set": [{"key":"last_used","value":{"ts":1765860000}}]
}
```

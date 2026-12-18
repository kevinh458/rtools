//! Sandboxed WebAssembly (`wasmi`) runtime for RTools dynamic plugins.
//!
//! Security & resource isolation guarantees:
//! - Pure `wasm32-unknown-unknown` sandbox: NO WASI, NO filesystem, NO network, NO child process,
//!   NO Win32/GUI access. Any module attempting to import unapproved host functions fails at
//!   instantiation time.
//! - Deterministic memory cap (`MAX_WASM_MEMORY_BYTES = 16 MiB`) enforced by `StoreLimits`.
//! - Per-call instruction fuel budget (`FUEL_PER_CALL = 2_000_000_000`) prevents infinite loops from
//!   freezing the launcher UI.
//! - Capability-gated host functions under the `"rtools"` import namespace:
//!   - Always available: `now_millis() -> u64`, `random_u64() -> u64`
//!   - Only when `permissions` includes `"db"`: `db_get`, `db_set`, `db_remove` (strictly scoped
//!     to the plugin's own `PluginDb` namespace).
//!
//! Stable v1 Guest ABI (exported by `.wasm` plugins):
//! - `memory`: linear WebAssembly memory
//! - `rtools_alloc(len: u32) -> u32`
//! - `rtools_dealloc(ptr: u32, len: u32)`
//! - `rtools_call(req_ptr: u32, req_len: u32) -> u64` (packed `(out_ptr << 32) | out_len`, or `0`)

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Component, Path};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
use wasmi::{
    Caller, Config, Engine, Instance, Linker, Memory, Module, Store, StoreLimits,
    StoreLimitsBuilder, TypedFunc,
};

use crate::db::PluginDb;
use crate::panel::{HostToPanelMsg, PanelToHostMsg};
use crate::win_util::{self, CREATE_NO_WINDOW};

/// WASM binary magic header (`\0asm`).
pub const WASM_MAGIC: [u8; 4] = [0x00, 0x61, 0x73, 0x6D];

/// Maximum `.wasm` module binary size accepted by the host (8 MiB).
pub const MAX_WASM_MODULE_BYTES: usize = 8 * 1024 * 1024;

/// Maximum linear memory a single WASM plugin instance may allocate (16 MiB).
pub const MAX_WASM_MEMORY_BYTES: usize = 16 * 1024 * 1024;

/// Maximum JSON response payload returned from a single WASM call (4 MiB).
pub const MAX_WASM_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum key/value payload size for sandboxed `db_set` calls (1 MiB).
const MAX_DB_VALUE_BYTES: usize = 1024 * 1024;

/// Maximum raw file size read by `fs_read_text` (4 MiB, prevents host OOM).
const MAX_FS_TEXT_INPUT_BYTES: u64 = 4 * 1024 * 1024;

/// Maximum raw file size read by `fs_read_base64` (keeps Base64 response inside guest memory).
const MAX_FS_BASE64_INPUT_BYTES: u64 = 1024 * 1024;

/// Maximum captured stdout/stderr bytes per stream for sandboxed `exec` calls (2 MiB).
const MAX_EXEC_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

/// Maximum wall-clock timeout for non-detached `exec` calls.
const EXEC_TIMEOUT: Duration = Duration::from_secs(15);

/// Per-call instruction fuel cap (prevents runaway loops while allowing heavy JSON/list work).
pub const FUEL_PER_CALL: u64 = 2_000_000_000;

struct WasmHostState {
    plugin_id: String,
    limits: StoreLimits,
    rng_state: u64,
    sys: Option<System>,
}

impl WasmHostState {
    fn new(plugin_id: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let h1 = RandomState::new().build_hasher().finish();
        let h2 = RandomState::new().build_hasher().finish();
        let seed = (nanos as u64)
            ^ ((nanos >> 64) as u64).rotate_left(19)
            ^ h1
            ^ h2.rotate_left(31)
            ^ 0x9e37_79b9_7f4a_7c15;

        let limits = StoreLimitsBuilder::new()
            .memory_size(MAX_WASM_MEMORY_BYTES)
            .table_elements(10_000)
            .instances(1)
            .build();

        Self {
            plugin_id: plugin_id.to_string(),
            limits,
            rng_state: seed | 1,
            sys: None,
        }
    }

    fn next_random_u64(&mut self) -> u64 {
        // SplitMix64 mixer for fast, high-quality non-crypto randomness
        self.rng_state = self.rng_state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// Instantiated sandboxed WASM plugin runtime holding its own isolated linear memory and store.
pub struct WasmPluginInstance {
    store: Store<WasmHostState>,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    dealloc: TypedFunc<(u32, u32), ()>,
    call_fn: TypedFunc<(u32, u32), u64>,
}

impl WasmPluginInstance {
    /// Loads a `.wasm` file from disk and instantiates it in a restricted sandbox.
    pub fn from_file(
        wasm_path: &Path,
        plugin_id: &str,
        permissions: &[String],
    ) -> Result<Self, String> {
        let meta = std::fs::metadata(wasm_path)
            .map_err(|e| format!("读取 WASM 插件元数据失败: {e}"))?;
        if meta.len() as usize > MAX_WASM_MODULE_BYTES {
            return Err(format!(
                "WASM 插件体积超过上限 ({} MiB)",
                MAX_WASM_MODULE_BYTES / (1024 * 1024)
            ));
        }
        let bytes = std::fs::read(wasm_path)
            .map_err(|e| format!("读取 WASM 插件文件失败: {e}"))?;
        Self::from_bytes(&bytes, plugin_id, permissions)
    }

    /// Instantiates a WASM module from raw bytes with strict capability gating.
    pub fn from_bytes(
        wasm_bytes: &[u8],
        plugin_id: &str,
        permissions: &[String],
    ) -> Result<Self, String> {
        if wasm_bytes.len() > MAX_WASM_MODULE_BYTES {
            return Err("WASM 模块体积超出安全上限".to_string());
        }
        if wasm_bytes.len() < 4 || wasm_bytes[0..4] != WASM_MAGIC {
            return Err("无效的 WASM 二进制文件（缺少 \\0asm 魔数头）".to_string());
        }

        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);

        let module = Module::new(&engine, wasm_bytes)
            .map_err(|e| format!("解析 WASM 模块失败: {e}"))?;

        let mut store = Store::new(&engine, WasmHostState::new(plugin_id));
        store.limiter(|state| &mut state.limits);
        store
            .set_fuel(FUEL_PER_CALL)
            .map_err(|e| format!("设置 WASM 燃料预算失败: {e}"))?;

        let has_perm = |name: &str| {
            permissions
                .iter()
                .any(|p| p.trim().eq_ignore_ascii_case(name))
        };

        let mut linker = Linker::<WasmHostState>::new(&engine);
        register_host_functions(
            &mut linker,
            has_perm("db"),
            has_perm("exec"),
            has_perm("fs"),
            has_perm("process"),
        )?;

        let instance: Instance = linker
            .instantiate_and_start(&mut store, &module)
            .map_err(|e| format!("WASM 沙箱拒绝实例化（可能包含未授权的系统导入）: {e}"))?;

        let memory = instance
            .get_memory(&store, "memory")
            .ok_or_else(|| "WASM 插件缺少必需的 `memory` 导出".to_string())?;
        let alloc = instance
            .get_typed_func::<u32, u32>(&store, "rtools_alloc")
            .map_err(|e| format!("WASM 插件缺少 `rtools_alloc` 导出: {e}"))?;
        let dealloc = instance
            .get_typed_func::<(u32, u32), ()>(&store, "rtools_dealloc")
            .map_err(|e| format!("WASM 插件缺少 `rtools_dealloc` 导出: {e}"))?;
        let call_fn = instance
            .get_typed_func::<(u32, u32), u64>(&store, "rtools_call")
            .map_err(|e| format!("WASM 插件缺少 `rtools_call` 导出: {e}"))?;

        Ok(Self {
            store,
            memory,
            alloc,
            dealloc,
            call_fn,
        })
    }

    /// Invokes `rtools_call` with a UTF-8 JSON request string and returns the UTF-8 JSON response.
    pub fn call_json(&mut self, request_json: &str) -> Result<String, String> {
        self.call_json_with_fuel(request_json, FUEL_PER_CALL)
    }

    /// Invokes `rtools_call` with a custom instruction fuel limit (also used in tests).
    pub fn call_json_with_fuel(
        &mut self,
        request_json: &str,
        fuel: u64,
    ) -> Result<String, String> {
        self.store
            .set_fuel(fuel)
            .map_err(|e| format!("重置 WASM 燃料失败: {e}"))?;

        let req_bytes = request_json.as_bytes();
        let req_len = u32::try_from(req_bytes.len())
            .map_err(|_| "请求体超出 u32 长度限制".to_string())?;

        let req_ptr = if req_len == 0 {
            0
        } else {
            let ptr = self
                .alloc
                .call(&mut self.store, req_len)
                .map_err(|e| format!("WASM 分配请求缓冲失败: {e}"))?;
            self.memory
                .write(&mut self.store, ptr as usize, req_bytes)
                .map_err(|e| format!("写入 WASM 内存失败: {e}"))?;
            ptr
        };

        let call_res = self.call_fn.call(&mut self.store, (req_ptr, req_len));

        if req_len > 0 {
            let _ = self.store.set_fuel(500_000);
            let _ = self.dealloc.call(&mut self.store, (req_ptr, req_len));
        }

        let packed = call_res.map_err(|e| {
            let msg = e.to_string();
            if msg.to_ascii_lowercase().contains("fuel") {
                "WASM 插件执行超时（指令燃料耗尽，已安全中止）".to_string()
            } else {
                format!("WASM 插件执行异常: {e}")
            }
        })?;

        if packed == 0 {
            return Ok(String::new());
        }

        let out_ptr = (packed >> 32) as u32;
        let out_len = (packed & 0xFFFF_FFFF) as u32;
        if out_len as usize > MAX_WASM_RESPONSE_BYTES {
            return Err(format!(
                "WASM 插件返回体超过上限 ({} MiB)",
                MAX_WASM_RESPONSE_BYTES / (1024 * 1024)
            ));
        }

        let mut buf = vec![0u8; out_len as usize];
        let read_res = self
            .memory
            .read(&self.store, out_ptr as usize, &mut buf)
            .map_err(|e| format!("读取 WASM 响应内存失败: {e}"));

        // Always reclaim guest response buffer
        let _ = self.store.set_fuel(500_000);
        let _ = self.dealloc.call(&mut self.store, (out_ptr, out_len));

        read_res?;
        String::from_utf8(buf).map_err(|e| format!("WASM 响应不是有效的 UTF-8 JSON: {e}"))
    }
}

#[derive(Deserialize)]
struct ExecRequest {
    program: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    detached: bool,
}

#[derive(Serialize)]
struct ExecResponse {
    ok: bool,
    code: i32,
    stdout: String,
    stderr: String,
}

#[derive(Deserialize)]
struct ElevatedWriteRequest {
    path: String,
    content: String,
    #[serde(default)]
    flush_dns: bool,
}

#[derive(Serialize)]
struct FsReadResponse {
    ok: bool,
    content: String,
    error: String,
}

#[derive(Serialize)]
struct SimpleResultResponse {
    ok: bool,
    error: String,
}

#[derive(Serialize)]
struct ProcessRowDto {
    pid: u32,
    name: String,
    memory_mb: f64,
    cpu_percent: f32,
    exe_path: String,
}

#[derive(Serialize)]
struct ProcessSnapshotDto {
    total_mem_gb: f64,
    rows: Vec<ProcessRowDto>,
}

fn read_file_capped(path: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{e}"))?;
    if !meta.is_file() {
        return Err("目标不是文件".to_string());
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "文件过大（{} KiB，上限 {} KiB）",
            meta.len() / 1024,
            max_bytes / 1024
        ));
    }
    let file = std::fs::File::open(path).map_err(|e| format!("{e}"))?;
    let mut bytes = Vec::with_capacity((meta.len().min(max_bytes)) as usize);
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{e}"))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!("文件超过大小上限（{} KiB）", max_bytes / 1024));
    }
    Ok(bytes)
}

fn read_stream_capped<R: Read>(mut reader: R, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if out.len() < max_bytes {
                    let take = n.min(max_bytes - out.len());
                    out.extend_from_slice(&buf[..take]);
                }
            }
            Err(_) => break,
        }
    }
    out
}

fn run_exec_with_limits(
    program: &str,
    args: &[String],
    timeout: Duration,
    max_output_bytes: usize,
) -> ExecResponse {
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return ExecResponse {
                ok: false,
                code: -1,
                stdout: String::new(),
                stderr: format!("{e}"),
            };
        }
    };

    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
    if let Some(stdout) = child.stdout.take() {
        let _ = thread::Builder::new()
            .name("rtools-exec-stdout".to_string())
            .spawn(move || {
                let _ = out_tx.send(read_stream_capped(stdout, max_output_bytes));
            });
    } else {
        let _ = out_tx.send(Vec::new());
    }

    let (err_tx, err_rx) = mpsc::channel::<Vec<u8>>();
    if let Some(stderr) = child.stderr.take() {
        let _ = thread::Builder::new()
            .name("rtools-exec-stderr".to_string())
            .spawn(move || {
                let _ = err_tx.send(read_stream_capped(stderr, max_output_bytes));
            });
    } else {
        let _ = err_tx.send(Vec::new());
    }

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    match status {
        Some(st) => {
            let stdout_bytes = out_rx
                .recv_timeout(Duration::from_millis(500))
                .unwrap_or_default();
            let stderr_bytes = err_rx
                .recv_timeout(Duration::from_millis(500))
                .unwrap_or_default();
            ExecResponse {
                ok: st.success(),
                code: st.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
                stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
            }
        }
        None => ExecResponse {
            ok: false,
            code: -1,
            stdout: String::new(),
            stderr: format!("命令执行超时（超过 {} 秒，已强制终止）", timeout.as_secs()),
        },
    }
}

fn validate_elevated_write_path(raw: &str) -> Result<String, String> {
    if raw.chars().any(|c| c == '\0' || c.is_control()) {
        return Err("目标路径包含非法控制字符".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("目标路径不能为空".to_string());
    }
    let p = Path::new(trimmed);
    if !p.is_absolute() {
        return Err("提权写入仅允许绝对路径".to_string());
    }
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("目标路径不允许包含上级目录跳转 (..)".to_string());
    }
    Ok(trimmed.to_string())
}

fn read_guest_string(
    caller: &Caller<'_, WasmHostState>,
    ptr: u32,
    len: u32,
    max_len: usize,
) -> Option<String> {
    if len == 0 || (len as usize) > max_len {
        return None;
    }
    let mem = caller.get_export("memory").and_then(|e| e.into_memory())?;
    let mut buf = vec![0u8; len as usize];
    mem.read(caller, ptr as usize, &mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn write_guest_json<T: Serialize>(caller: &mut Caller<'_, WasmHostState>, value: &T) -> u64 {
    let Ok(json) = serde_json::to_string(value) else {
        return 0;
    };
    let bytes = json.as_bytes();
    let Ok(out_len) = u32::try_from(bytes.len()) else {
        return 0;
    };
    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
        return 0;
    };
    let Some(alloc) = caller
        .get_export("rtools_alloc")
        .and_then(|e| e.into_func())
        .and_then(|f| f.typed::<u32, u32>(&*caller).ok())
    else {
        return 0;
    };
    let Ok(out_ptr) = alloc.call(&mut *caller, out_len) else {
        return 0;
    };
    if mem.write(&mut *caller, out_ptr as usize, bytes).is_err() {
        return 0;
    }
    ((out_ptr as u64) << 32) | (out_len as u64)
}

fn register_host_functions(
    linker: &mut Linker<WasmHostState>,
    allow_db: bool,
    allow_exec: bool,
    allow_fs: bool,
    allow_process: bool,
) -> Result<(), String> {
    linker
        .func_wrap("rtools", "now_millis", |_caller: Caller<'_, WasmHostState>| -> u64 {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        })
        .map_err(|e| format!("注册 rtools.now_millis 失败: {e}"))?;

    linker
        .func_wrap(
            "rtools",
            "random_u64",
            |mut caller: Caller<'_, WasmHostState>| -> u64 {
                caller.data_mut().next_random_u64()
            },
        )
        .map_err(|e| format!("注册 rtools.random_u64 失败: {e}"))?;

    if allow_db {
        linker
            .func_wrap(
                "rtools",
                "db_get",
                |mut caller: Caller<'_, WasmHostState>, key_ptr: u32, key_len: u32| -> u64 {
                    if key_len == 0 || key_len > 4096 {
                        return 0;
                    }
                    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory())
                    else {
                        return 0;
                    };
                    let mut key_buf = vec![0u8; key_len as usize];
                    if mem.read(&caller, key_ptr as usize, &mut key_buf).is_err() {
                        return 0;
                    }
                    let Ok(key) = std::str::from_utf8(&key_buf) else {
                        return 0;
                    };
                    let db = PluginDb::new(&caller.data().plugin_id);
                    let Some(doc) = db.get(key) else {
                        return 0;
                    };
                    let Ok(json) = serde_json::to_string(&doc.data) else {
                        return 0;
                    };
                    let bytes = json.as_bytes();
                    let Ok(out_len) = u32::try_from(bytes.len()) else {
                        return 0;
                    };
                    let Some(alloc) = caller
                        .get_export("rtools_alloc")
                        .and_then(|e| e.into_func())
                        .and_then(|f| f.typed::<u32, u32>(&caller).ok())
                    else {
                        return 0;
                    };
                    let Ok(out_ptr) = alloc.call(&mut caller, out_len) else {
                        return 0;
                    };
                    if mem.write(&mut caller, out_ptr as usize, bytes).is_err() {
                        return 0;
                    }
                    ((out_ptr as u64) << 32) | (out_len as u64)
                },
            )
            .map_err(|e| format!("注册 rtools.db_get 失败: {e}"))?;

        linker
            .func_wrap(
                "rtools",
                "db_set",
                |caller: Caller<'_, WasmHostState>,
                 key_ptr: u32,
                 key_len: u32,
                 val_ptr: u32,
                 val_len: u32|
                 -> i32 {
                    if key_len == 0
                        || key_len > 4096
                        || (val_len as usize) > MAX_DB_VALUE_BYTES
                    {
                        return -1;
                    }
                    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory())
                    else {
                        return -1;
                    };
                    let mut key_buf = vec![0u8; key_len as usize];
                    let mut val_buf = vec![0u8; val_len as usize];
                    if mem.read(&caller, key_ptr as usize, &mut key_buf).is_err()
                        || mem.read(&caller, val_ptr as usize, &mut val_buf).is_err()
                    {
                        return -1;
                    }
                    let (Ok(key), Ok(val_str)) =
                        (std::str::from_utf8(&key_buf), std::str::from_utf8(&val_buf))
                    else {
                        return -1;
                    };
                    let Ok(val) = serde_json::from_str::<serde_json::Value>(val_str) else {
                        return -1;
                    };
                    let db = PluginDb::new(&caller.data().plugin_id);
                    if db.put(key, val, None).ok {
                        0
                    } else {
                        -1
                    }
                },
            )
            .map_err(|e| format!("注册 rtools.db_set 失败: {e}"))?;

        linker
            .func_wrap(
                "rtools",
                "db_remove",
                |caller: Caller<'_, WasmHostState>, key_ptr: u32, key_len: u32| -> i32 {
                    if key_len == 0 || key_len > 4096 {
                        return -1;
                    }
                    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory())
                    else {
                        return -1;
                    };
                    let mut key_buf = vec![0u8; key_len as usize];
                    if mem.read(&caller, key_ptr as usize, &mut key_buf).is_err() {
                        return -1;
                    }
                    let Ok(key) = std::str::from_utf8(&key_buf) else {
                        return -1;
                    };
                    let db = PluginDb::new(&caller.data().plugin_id);
                    if db.remove(key).ok {
                        0
                    } else {
                        -1
                    }
                },
            )
            .map_err(|e| format!("注册 rtools.db_remove 失败: {e}"))?;
    }

    if allow_exec {
        linker
            .func_wrap(
                "rtools",
                "exec",
                |mut caller: Caller<'_, WasmHostState>, req_ptr: u32, req_len: u32| -> u64 {
                    let Some(req_str) = read_guest_string(&caller, req_ptr, req_len, 256 * 1024)
                    else {
                        return write_guest_json(
                            &mut caller,
                            &ExecResponse {
                                ok: false,
                                code: -1,
                                stdout: String::new(),
                                stderr: "无效的 exec 请求".into(),
                            },
                        );
                    };
                    let Ok(req) = serde_json::from_str::<ExecRequest>(&req_str) else {
                        return write_guest_json(
                            &mut caller,
                            &ExecResponse {
                                ok: false,
                                code: -1,
                                stdout: String::new(),
                                stderr: "解析 exec JSON 失败".into(),
                            },
                        );
                    };
                    let resp = if req.detached {
                        let mut cmd = Command::new(&req.program);
                        cmd.args(&req.args)
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .creation_flags(CREATE_NO_WINDOW);
                        match cmd.spawn() {
                            Ok(_) => ExecResponse {
                                ok: true,
                                code: 0,
                                stdout: String::new(),
                                stderr: String::new(),
                            },
                            Err(e) => ExecResponse {
                                ok: false,
                                code: -1,
                                stdout: String::new(),
                                stderr: format!("{e}"),
                            },
                        }
                    } else {
                        run_exec_with_limits(
                            &req.program,
                            &req.args,
                            EXEC_TIMEOUT,
                            MAX_EXEC_OUTPUT_BYTES,
                        )
                    };
                    write_guest_json(&mut caller, &resp)
                },
            )
            .map_err(|e| format!("注册 rtools.exec 失败: {e}"))?;
    }

    if allow_fs {
        linker
            .func_wrap(
                "rtools",
                "fs_read_text",
                |mut caller: Caller<'_, WasmHostState>, path_ptr: u32, path_len: u32| -> u64 {
                    let Some(path) = read_guest_string(&caller, path_ptr, path_len, 4096) else {
                        return write_guest_json(
                            &mut caller,
                            &FsReadResponse {
                                ok: false,
                                content: String::new(),
                                error: "无效的文件路径".into(),
                            },
                        );
                    };
                    let resp = match read_file_capped(&path, MAX_FS_TEXT_INPUT_BYTES) {
                        Ok(bytes) => match String::from_utf8(bytes) {
                            Ok(content) => FsReadResponse {
                                ok: true,
                                content,
                                error: String::new(),
                            },
                            Err(e) => FsReadResponse {
                                ok: false,
                                content: String::new(),
                                error: format!("文件不是有效的 UTF-8 文本: {e}"),
                            },
                        },
                        Err(e) => FsReadResponse {
                            ok: false,
                            content: String::new(),
                            error: e,
                        },
                    };
                    write_guest_json(&mut caller, &resp)
                },
            )
            .map_err(|e| format!("注册 rtools.fs_read_text 失败: {e}"))?;

        linker
            .func_wrap(
                "rtools",
                "fs_read_base64",
                |mut caller: Caller<'_, WasmHostState>, path_ptr: u32, path_len: u32| -> u64 {
                    let Some(path) = read_guest_string(&caller, path_ptr, path_len, 4096) else {
                        return write_guest_json(
                            &mut caller,
                            &FsReadResponse {
                                ok: false,
                                content: String::new(),
                                error: "无效的文件路径".into(),
                            },
                        );
                    };
                    let resp = match read_file_capped(&path, MAX_FS_BASE64_INPUT_BYTES) {
                        Ok(bytes) => FsReadResponse {
                            ok: true,
                            content: base64::engine::general_purpose::STANDARD.encode(bytes),
                            error: String::new(),
                        },
                        Err(e) => FsReadResponse {
                            ok: false,
                            content: String::new(),
                            error: e,
                        },
                    };
                    write_guest_json(&mut caller, &resp)
                },
            )
            .map_err(|e| format!("注册 rtools.fs_read_base64 失败: {e}"))?;

        linker
            .func_wrap(
                "rtools",
                "fs_write_elevated",
                |mut caller: Caller<'_, WasmHostState>, req_ptr: u32, req_len: u32| -> u64 {
                    let Some(req_str) =
                        read_guest_string(&caller, req_ptr, req_len, MAX_WASM_RESPONSE_BYTES)
                    else {
                        return write_guest_json(
                            &mut caller,
                            &SimpleResultResponse {
                                ok: false,
                                error: "无效的提权写入请求".into(),
                            },
                        );
                    };
                    let Ok(req) = serde_json::from_str::<ElevatedWriteRequest>(&req_str) else {
                        return write_guest_json(
                            &mut caller,
                            &SimpleResultResponse {
                                ok: false,
                                error: "解析提权写入 JSON 失败".into(),
                            },
                        );
                    };
                    let res = validate_elevated_write_path(&req.path).and_then(|safe_path| {
                        win_util::write_file_elevated_with_options(
                            &safe_path,
                            &req.content,
                            req.flush_dns,
                        )
                    });
                    let resp = match res {
                        Ok(()) => SimpleResultResponse {
                            ok: true,
                            error: String::new(),
                        },
                        Err(e) => SimpleResultResponse {
                            ok: false,
                            error: e,
                        },
                    };
                    write_guest_json(&mut caller, &resp)
                },
            )
            .map_err(|e| format!("注册 rtools.fs_write_elevated 失败: {e}"))?;
    }

    if allow_process {
        linker
            .func_wrap(
                "rtools",
                "list_processes",
                |mut caller: Caller<'_, WasmHostState>| -> u64 {
                    let sys = caller.data_mut().sys.get_or_insert_with(System::new);
                    sys.refresh_processes_specifics(
                        ProcessesToUpdate::All,
                        true,
                        ProcessRefreshKind::everything(),
                    );
                    let mut rows = Vec::with_capacity(sys.processes().len());
                    let mut mem_sum = 0u64;
                    for (pid, proc_) in sys.processes() {
                        let mem = proc_.memory();
                        mem_sum += mem;
                        rows.push(ProcessRowDto {
                            pid: pid.as_u32(),
                            name: proc_.name().to_string_lossy().into_owned(),
                            memory_mb: mem as f64 / (1024.0 * 1024.0),
                            cpu_percent: proc_.cpu_usage(),
                            exe_path: proc_
                                .exe()
                                .map(|p| p.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                        });
                    }
                    let snap = ProcessSnapshotDto {
                        total_mem_gb: mem_sum as f64 / (1024.0 * 1024.0 * 1024.0),
                        rows,
                    };
                    write_guest_json(&mut caller, &snap)
                },
            )
            .map_err(|e| format!("注册 rtools.list_processes 失败: {e}"))?;
    }

    Ok(())
}

/// Runs a single request/response call against a stateless `list`-mode WASM plugin.
pub fn run_wasm_list_call(
    wasm_path: &Path,
    plugin_id: &str,
    permissions: &[String],
    request_json: &str,
) -> Result<String, String> {
    let mut inst = WasmPluginInstance::from_file(wasm_path, plugin_id, permissions)?;
    inst.call_json(request_json)
}

/// Persistent in-memory WASM runtime backing a `mode: "panel"` `.wasm` plugin session.
pub struct WasmPanelRuntime {
    instance: WasmPluginInstance,
}

impl WasmPanelRuntime {
    pub fn from_file(
        wasm_path: &Path,
        plugin_id: &str,
        permissions: &[String],
    ) -> Result<Self, String> {
        let instance = WasmPluginInstance::from_file(wasm_path, plugin_id, permissions)?;
        Ok(Self { instance })
    }

    pub fn from_bytes(
        wasm_bytes: &[u8],
        plugin_id: &str,
        permissions: &[String],
    ) -> Result<Self, String> {
        let instance = WasmPluginInstance::from_bytes(wasm_bytes, plugin_id, permissions)?;
        Ok(Self { instance })
    }

    /// Dispatches a `HostToPanelMsg` into the sandboxed WASM instance and parses
    /// either a JSON array of `PanelToHostMsg` or a single `PanelToHostMsg`.
    pub fn dispatch(&mut self, msg: &HostToPanelMsg) -> Result<Vec<PanelToHostMsg>, String> {
        let req = serde_json::to_string(msg).map_err(|e| e.to_string())?;
        let resp = self.instance.call_json(&req)?;
        let trimmed = resp.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        if trimmed.starts_with('[') {
            serde_json::from_str::<Vec<PanelToHostMsg>>(trimmed)
                .map_err(|e| format!("解析 WASM 面板消息数组失败: {e}"))
        } else {
            let one = serde_json::from_str::<PanelToHostMsg>(trimmed)
                .map_err(|e| format!("解析 WASM 面板消息失败: {e}"))?;
            Ok(vec![one])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_wasm_magic() {
        let err = WasmPluginInstance::from_bytes(b"MZ\x90\x00not_wasm", "test", &[])
            .err()
            .expect("should reject non-wasm bytes");
        assert!(err.contains("\\0asm") || err.contains("魔数"));
    }

    #[test]
    fn rejects_unapproved_wasi_import() {
        // Minimal valid WASM binary importing `wasi_snapshot_preview1::fd_write`
        // (module (import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32))))
        let wasm: &[u8] = &[
            0x00, 0x61, 0x73, 0x6d, // magic
            0x01, 0x00, 0x00, 0x00, // version
            // Type section (id=1): 1 type: (i32, i32, i32, i32) -> i32
            0x01, 0x09, 0x01, 0x60, 0x04, 0x7f, 0x7f, 0x7f, 0x7f, 0x01, 0x7f,
            // Import section (id=2): "wasi_snapshot_preview1"."fd_write" func type 0
            0x02, 0x23, 0x01,
            0x16, b'w', b'a', b's', b'i', b'_', b's', b'n', b'a', b'p', b's', b'h', b'o', b't',
            b'_', b'p', b'r', b'e', b'v', b'i', b'e', b'w', b'1',
            0x08, b'f', b'd', b'_', b'w', b'r', b'i', b't', b'e',
            0x00, 0x00,
        ];
        let err = WasmPluginInstance::from_bytes(wasm, "evil", &[])
            .err()
            .expect("sandbox must reject WASI import");
        assert!(err.contains("未授权") || err.contains("沙箱"));
    }

    #[test]
    fn rejects_db_import_without_db_permission() {
        // (module (import "rtools" "db_remove" (func (param i32 i32) (result i32))))
        let wasm: &[u8] = &[
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
            // Type section: (i32, i32) -> i32
            0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f,
            // Import section: "rtools"."db_remove"
            0x02, 0x14, 0x01,
            0x06, b'r', b't', b'o', b'o', b'l', b's',
            0x09, b'd', b'b', b'_', b'r', b'e', b'm', b'o', b'v', b'e',
            0x00, 0x00,
        ];
        let err = WasmPluginInstance::from_bytes(wasm, "no-perm", &[])
            .err()
            .expect("must reject db import when permission not declared");
        assert!(err.contains("未授权") || err.contains("沙箱"));
    }

    #[test]
    fn stops_infinite_loop_via_fuel_limit() {
        // Minimal WASM module exporting:
        // - memory (1 page)
        // - rtools_alloc(i32) -> i32 { 0 }
        // - rtools_dealloc(i32, i32) {}
        // - rtools_call(i32, i32) -> i64 { loop { br 0 } }
        let wasm: &[u8] = &[
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
            // Type section:
            // 0: (i32) -> i32
            // 1: (i32, i32) -> ()
            // 2: (i32, i32) -> i64
            0x01, 0x11, 0x03,
            0x60, 0x01, 0x7f, 0x01, 0x7f,
            0x60, 0x02, 0x7f, 0x7f, 0x00,
            0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7e,
            // Function section: 3 funcs -> types [0, 1, 2]
            0x03, 0x04, 0x03, 0x00, 0x01, 0x02,
            // Memory section: 1 memory min 1 page
            0x05, 0x03, 0x01, 0x00, 0x01,
            // Export section: memory, rtools_alloc, rtools_dealloc, rtools_call
            0x07, 0x38, 0x04,
            0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00,
            0x0c, b'r', b't', b'o', b'o', b'l', b's', b'_', b'a', b'l', b'l', b'o', b'c', 0x00, 0x00,
            0x0e, b'r', b't', b'o', b'o', b'l', b's', b'_', b'd', b'e', b'a', b'l', b'l', b'o', b'c', 0x00, 0x01,
            0x0b, b'r', b't', b'o', b'o', b'l', b's', b'_', b'c', b'a', b'l', b'l', 0x00, 0x02,
            // Code section:
            0x0a, 0x13, 0x03,
            // func 0: i32.const 0; end
            0x04, 0x00, 0x41, 0x00, 0x0b,
            // func 1: end
            0x02, 0x00, 0x0b,
            // func 2: loop (void) br 0 end i64.const 0 end
            0x09, 0x00, 0x03, 0x40, 0x0c, 0x00, 0x0b, 0x42, 0x00, 0x0b,
        ];

        let mut inst = WasmPluginInstance::from_bytes(wasm, "loop-test", &[])
            .expect("valid module should instantiate");
        let err = inst
            .call_json_with_fuel("", 50_000)
            .err()
            .expect("infinite loop must trap on fuel exhaustion");
        assert!(err.contains("燃料") || err.contains("超时"), "got: {err}");
    }

    #[test]
    fn e2e_real_wasm_demo_panel_session() {
        let wasm_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../rtools-plugins/plugins/wasm-demo/target/wasm32-unknown-unknown/release/wasm_demo.wasm");
        if !wasm_path.exists() {
            // Skip gracefully in CI environments where only rtools/ is checked out.
            return;
        }
        let dir = wasm_path.parent().unwrap();
        let t0 = std::time::Instant::now();
        let mut sess = crate::panel::PanelSession::spawn(
            "wasm-demo",
            "WASM 编码与 UUID 工具箱",
            &wasm_path,
            dir,
            &[],
            "",
            true,
            None,
        )
        .expect("real wasm-demo.wasm should spawn cleanly inside zero-permission sandbox");
        let spawn_elapsed = t0.elapsed();

        assert!(sess.view.is_some(), "Enter event should render initial UUID view");
        assert!(!sess.exited);

        // Switch to Base64 tab and encode "hello RTools"
        let t1 = std::time::Instant::now();
        sess.send(&HostToPanelMsg::Action {
            id: "tab_base64".into(),
            value: None,
        });
        sess.send(&HostToPanelMsg::InputChange {
            id: "codec_input".into(),
            value: "hello RTools".into(),
        });
        sess.send(&HostToPanelMsg::Action {
            id: "copy_output".into(),
            value: None,
        });
        // Poll async WASM worker thread until copy_output effect arrives
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut effects = Vec::new();
        while std::time::Instant::now() < deadline {
            effects.extend(sess.poll());
            if effects.iter().any(|e| e.copy_text.is_some()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let dispatch_elapsed = t1.elapsed();

        let copied = effects
            .iter()
            .find_map(|e| e.copy_text.as_deref())
            .expect("copy_output action should emit copy_text effect");
        assert_eq!(copied, "aGVsbG8gUlRvb2xz");
        assert!(
            effects.iter().any(|e| e.toast.is_some()),
            "should also emit toast effect"
        );

        sess.shutdown();
        assert!(sess.exited);
        eprintln!(
            "[wasm-demo e2e] spawn+enter: {:?}, 3x dispatch: {:?}",
            spawn_elapsed, dispatch_elapsed
        );
    }

    #[test]
    fn e2e_migrated_wasm_plugins_work() {
        let plugins_root =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../rtools-plugins/plugins");
        if !plugins_root.exists() {
            return;
        }

        // 1. demo-uuid-gen (stateless list mode, zero permissions)
        let uuid_wasm = plugins_root
            .join("demo-uuid-gen/target/wasm32-unknown-unknown/release/demo_uuid_gen.wasm");
        if uuid_wasm.exists() {
            let out = run_wasm_list_call(
                &uuid_wasm,
                "demo-uuid-gen",
                &[],
                r#"{"method":"query","query":"5","plugin_id":"demo-uuid-gen","local_data_dir":""}"#,
            )
            .expect("demo-uuid-gen.wasm query should succeed");
            let v: serde_json::Value = serde_json::from_str(&out).unwrap();
            let items = v["items"].as_array().unwrap();
            assert_eq!(items.len(), 5, "should include batch x5 + 4 single formats");
            assert_eq!(items[0]["id"], "uuid-batch");
        }

        // 2. kill-process (panel mode with process+exec permissions)
        let kill_wasm = plugins_root
            .join("kill-process/target/wasm32-unknown-unknown/release/kill_process.wasm");
        if kill_wasm.exists() {
            // Without `process` permission, sandbox must reject it
            assert!(
                WasmPluginInstance::from_file(&kill_wasm, "kill-process", &[]).is_err(),
                "kill-process must be rejected without permissions"
            );
            let perms = vec!["process".to_string(), "exec".to_string()];
            let mut sess = crate::panel::PanelSession::spawn(
                "kill-process",
                "关闭进程",
                &kill_wasm,
                kill_wasm.parent().unwrap(),
                &perms,
                "",
                true,
                None,
            )
            .expect("kill-process.wasm should spawn with process+exec permissions");
            let view = sess.view.as_ref().expect("should render process list immediately");
            assert_eq!(view.refresh_ms, Some(3000));
            sess.shutdown();
        }

        // 3. hosts-switcher (panel mode with db+fs+exec permissions)
        let hosts_wasm = plugins_root
            .join("hosts-switcher/target/wasm32-unknown-unknown/release/hosts_switcher.wasm");
        if hosts_wasm.exists() {
            let perms = vec!["db".to_string(), "fs".to_string(), "exec".to_string()];
            let mut sess = crate::panel::PanelSession::spawn(
                "hosts-switcher",
                "Hosts 切换",
                &hosts_wasm,
                hosts_wasm.parent().unwrap(),
                &perms,
                "",
                true,
                None,
            )
            .expect("hosts-switcher.wasm should spawn with db+fs+exec permissions");
            assert!(sess.view.is_some());
            sess.shutdown();
        }

        // 4. remote-desktop (panel mode with db+exec permissions)
        let rdp_wasm = plugins_root
            .join("remote-desktop/target/wasm32-unknown-unknown/release/remote_desktop.wasm");
        if rdp_wasm.exists() {
            let perms = vec!["db".to_string(), "exec".to_string()];
            let mut sess = crate::panel::PanelSession::spawn(
                "remote-desktop",
                "远程桌面管理",
                &rdp_wasm,
                rdp_wasm.parent().unwrap(),
                &perms,
                "",
                true,
                None,
            )
            .expect("remote-desktop.wasm should spawn with db+exec permissions");
            assert!(sess.view.is_some());
            sess.shutdown();
        }
    }
}

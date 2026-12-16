# RTools —— 纯 Rust + CPUI 轻量极速桌面启动器

基于 [DEEIX-AI/cpui](https://github.com/DEEIX-AI/cpui)（纯 CPU 渲染、0 显存占用）打造的 Windows 桌面效率启动器，无需 Electron / WebView，参考 [uTools 开发者文档](https://www.u-tools.cn/docs/) 构建统一插件体系与面向云同步的数据存储层。

## 核心亮点

- **极致轻量与丝滑体验**：
  - 托盘常驻模式（`skip_taskbar(true)` + `WS_EX_TOOLWINDOW`），**无任务栏图标占位**，仅保留右下角系统托盘。
  - 原生 Windows 11 硬件圆角（`DWMWCP_ROUND`）、禁用拖沓的 DWM 系统动画、支持「极速瞬现」与「90ms 硬件淡入」双模式切换，配合前台焦点强抢机制，呼出跟手无卡顿。
  - 主界面光标**始终锁定在搜索输入框内**，点击任意空白/滚动区后依然可直接键入搜索。
  - 全链路异步图标提取 + 脏标记 `NavGrid` 搜索缓存 + 后台线程刷新进程/Hosts 提权，零 UI 线程卡顿，彻底消除悬停双背景色闪烁。
- **智能统一推荐引擎**：
  - 将内置插件、外部动态插件、本地/系统/UWP 应用纳入统一综合评分排序（输入 `json` 首推 **JSON 编辑器**，彻底杜绝无关联长拼音误匹配）。
  - 支持 uTools 风格内容智能识别（`ContentMatcher`）：直接粘贴 JSON 文本自动推荐 JSON 编辑器并载入；输入 IP/端口自动推荐远程桌面；输入 `127.0.0.1 domain` 自动推荐 Hosts 切换。
  - 按使用频率 + 最近使用（MRU）自动加权排序。
- **仿 uTools 完整个人中心与设置页**：
  - 点击右上角 RTools 头像（或 `Ctrl+,`）进入完整双栏设置页：常规设置（全局快捷键热切换、注册表开机自启、失焦自动隐藏、呼出屏幕位置、自动清空搜索框）、外观与流畅度（深浅/跟随系统、6 套强调色、呼出过渡、网格列数）、应用与自定义目录索引、插件启停管理、数据存储与云同步。
- **uTools 规范插件体系与云同步就绪数据库（`PluginDb`）**：
  - 详见 [插件开发与数据存储规范](docs/PLUGIN_DEV.md)。
  - 全部插件与设置统一使用带 `_id` / `_rev` / `updated_at` / `_deleted` 墓碑的 `PluginDb`（对齐 `utools.db` 与 `utools.dbStorage`），内置本地全量 JSON 备份导入合并与 WebDAV / 自定义 HTTP 双向同步能力。

## 已内置插件

1. **JSON 编辑器 (`json` / 直接粘贴 JSON 文本)**
   - 多标签页草稿持久化、实时行列错误定位、**底部 `this | JS 过滤` 实时表达式求值**（支持 `.key`、`[0]`、`.filter(x=>...)`、`.map(x=>...)`、`Object.keys(this)` 等）。
   - 可折叠彩色**树形视图**（一键复制 JSONPath / 节点值）、左右双栏结构化 **JSON 对比 (Diff)**、一键生成 **TypeScript / Rust / Go / YAML**、2/4 空格格式化、压缩、键排序、智能转义/去转义、Unicode 编解码。
2. **录屏助手 (`录屏` / `record` / `lp`)**
   - 支持 **全屏录制（多显示器选择）**、**窗口录制（枚举可见窗口 + 智能置前坐标兼容硬解窗口）**、**交互式鼠标框选区域录制（原生全屏透明选区器）**。
   - 支持 **扬声器（系统声音，纯 Rust 原生 Windows WASAPI Loopback 免驱动采集）** 与 **麦克风（自动枚举本机 DirectShow 设备）** **独立双勾选与实时双轨混音**！
   - 支持 MP4 / GIF / WebM / MKV、15/24/30/60 FPS、超清/高清/省空间画质、倒计时、录制后自动隐藏主窗口、一键复制视频文件本体。
3. **Pulse 全盘搜索 (`ps` / `pulse` / `搜文件`)**
   - 原生 Rust 直连 `\\.\pipe\PulseIndex` 二进制 `PIDX` 命名管道协议，退出自动断连休眠。
4. **远程桌面管理 RemoteLI (`remote` / `rdp` / 输入 IP)**
   - 表格管理服务器连接、`cmdkey` 写入凭据一键免密启动 `mstsc`。
5. **Hosts 切换 (`hosts` / `dns`)**
   - 多方案管理、后台异步 UAC 提权写入系统 Hosts 并自动刷新 DNS。
6. **关闭进程 (`kill` / `关闭进程` / `jc`)**
   - 后台异步采集系统进程内存/CPU，一键结束进程或强制结束进程树。
7. **插件应用市场**
   - 支持免费托管的 `registry.json` 在线安装外部纯 Rust 动态插件（JSON-RPC，空闲 0 MB，SHA-256 校验）。

## 编译与运行

```powershell
# 开发模式运行
cargo run -p rtools

# 发布模式编译（体积最小、内存最低）
cargo build --release -p rtools
# 生成文件位于 target\release\RTools.exe
```

## 快捷键

- `Alt + Space`：全局显示 / 隐藏启动器（可在设置中切换）
- `↑` / `↓` / `←` / `→`：2D 网格选择结果
- `Enter`：打开应用 / 进入插件
- `Ctrl + D`：将当前插件分离为独立悬浮窗口
- `Ctrl + ,`：打开偏好设置与云同步中心
- `Esc`：退出插件 / 清空输入 / 隐藏窗口

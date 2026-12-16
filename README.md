# CPUI Tools —— 纯 Rust + CPUI 轻量极速桌面启动器

基于 [DEEIX-AI/cpui](https://github.com/DEEIX-AI/cpui)（纯 CPU 渲染、0 显存占用）打造的 Windows 桌面效率启动器，无需 Electron / WebView，显著降低常驻内存。

## 已内置功能

1. **应用关键词快开 + 自动感知新增应用**
   - 支持中文名称、全拼、拼音首字母、英文及常用别名（如 `wx`/`vscode`/`calc`/`wt`/`env`）。
   - 自动扫描开始菜单（`.lnk`/`.exe`）、Windows 系统工具、系统设置（`ms-settings:*`）以及通过 `Get-StartApps` 扫描全部 UWP / Microsoft Store 系统应用。
   - 内置文件系统监听（`notify`）+ 后台定时刷新，系统或商店新增应用后会自动识别，无需重启。
   - 支持按使用频率自动加权排序。
2. **Pulse 全盘搜索 (`ps` / `pulse` / `搜文件`)**
   - 原生 Rust 直连 `\\.\pipe\PulseIndex` 二进制 `PIDX` 命名管道协议。
   - 自动按需执行 `sc start PulseIndex --enable-search` 唤醒服务；退出插件或隐藏窗口时立即断开连接，15 秒后服务自动休眠释放内存。
   - 支持拼音、`ext:`、`size:`、`dm:`、仅文件夹切换（`Tab`）、排序、分页加载、拖入文件夹限定范围、定位目录、复制路径、复制文件本体、打开终端与 Pulse 打开。
3. **远程桌面管理 RemoteLI (`remote` / `rdp` / `远程桌面`)**
   - 复刻 RemoteLI 表格交互：编号、地址/设备代码、用户名、密码（支持显隐切换）、备注、亮/暗色切换、`+` 新增、实时搜索。
   - 一键 `连接`（自动通过 `cmdkey` 写入凭据并启动 `mstsc`）、`编辑`、`删除`，本地 JSON 持久化。
4. **JSON 编辑器 (`json` / `格式化`)**
   - 2 空格 / 4 空格格式化、单行压缩、递归键排序、转义/反转义、实时语法校验（精确到行和列）、剪贴板一键导入导出。
5. **录屏助手 (`录屏` / `record` / `lp`)**
   - 自动检测本机 `ffmpeg`（走 `gdigrab`），支持全屏或自定义区域录制、15/30/60 FPS、MP4/GIF/WebM 输出、实时计时、优雅停止保存与历史记录回放。
6. **Hosts 切换 (`hosts` / `dns`)**
   - 多方案管理与勾选开关、只读查看实时系统 Hosts、写入 `C:\Windows\System32\drivers\etc\hosts` 时自动 UAC 提权并自动执行 `ipconfig /flushdns`。
7. **关闭进程 (`kill` / `关闭进程` / `jc`)**
   - 实时查看全部系统进程（PID / 路径 / 内存 MB / CPU %），按内存/CPU/名称排序，支持一键结束单进程或强制结束进程树。
8. **插件市场（免费远程下载）**
   - 支持配置免费托管的 `registry.json`（GitHub Raw / jsDelivr / Cloudflare Pages / Gitee），在线下载纯 Rust 动态插件（JSON-RPC stdin/stdout 协议，空闲 0 MB）并进行 SHA-256 校验。

## 编译与运行

```powershell
# 开发模式运行
cargo run -p cpui-tools

# 发布模式编译（体积最小、内存最低）
cargo build --release -p cpui-tools
# 生成文件位于 target\release\cpui-tools.exe
```

## 快捷键

- `Alt + Space`：全局显示 / 隐藏启动器
- `↑` / `↓`：选择结果
- `Enter`：打开应用 / 进入插件
- `Esc`：退出插件 / 清空输入 / 隐藏窗口

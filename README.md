# MECHREVO (Rust 控制中心替代)

轻量 Rust 实现，替代 OEM「机械革命控制中心」。**不需要内核驱动**：通过固件 ACPI-WMI 邮箱
(`root\WMI` → `OemWMIMethod.OemWMIfun` / WMAA) 读写风扇、性能模式、按键锁、Turbo 等。
（需 BIOS 1.15+，见 `docs/findings.md`。）

## 组成

| 组件 | 说明 | 内存实测 |
|---|---|---|
| `crates/mm-core` | 库：WMI COM 客户端、WMAA 命令集、传感器、温度 | — |
| `crates/mmctl` | 命令行探针（`env` / `state` / `set-mode` / `fans` / `mode` / `probe`） | — |
| `crates/mmd` | 后台服务（SYSTEM）：持有 WMI 会话，在 `127.0.0.1:47321` 提供 JSON-lines RPC | 工作集 ≈ 5–12 MB |
| `crates/mmui` | Slint 原生界面（软件渲染，无 WebView2）+ 系统托盘；开窗 1.1s 轮询、隐藏到托盘降为 5s | 托盘常驻 ≈ 19 MB / 私有 ≈ 3 MB；开窗 ≈ 30 MB / 私有 ≈ 10 MB |

对比：原 OEM 栈常驻 ≈ 248 MB（GCUBridge 57 + GCUService 144 + Systray 47），安装包 312 MB。
Tauri 2/WebView2 原型实测 ≈ 390 MB（6 个进程）——已弃用，改 Slint。

## 构建

```sh
cargo build --release
```

## 使用

### 安装（推荐）

```powershell
cargo build --release
powershell -ExecutionPolicy Bypass -File scripts\install.ps1   # 需管理员
```

安装到 `C:\Program Files\MechrevoNext\`（`mmd.exe` + `mmui.exe` + `mmctl.exe`，共约 8 MB）：

- `mmd` 注册为 Windows 服务（LocalSystem，自动启动，失败自动重启）；
- `mmui` 写入 `HKCU\...\Run`：`"C:\Program Files\MechrevoNext\mmui.exe" --minimized`（登录后只显示托盘图标）；
- 安装脚本末尾会自动在当前会话启动一次 `mmui --minimized`（无需注销重登即可看到托盘）；
- 可在任务栏托盘图标上左键打开窗口、右键「打开控制中心 / 退出」。

卸载：`powershell -ExecutionPolicy Bypass -File scripts\uninstall.ps1`（需管理员）。

### 手动运行

```sh
./target/release/mmd.exe run        # 测试用控制台模式
./target/release/mmd.exe install    # 管理员：安装并启动服务（自动启动）
./target/release/mmd.exe uninstall  # 管理员：停止并删除服务

./target/release/mmui.exe            # 启动界面 + 托盘
./target/release/mmui.exe --minimized  # 只显示托盘图标
./target/release/mmui.exe --dark     # 本次启动强制暗色（--light 强制浅色，不写入偏好）

./target/release/mmctl env            # 无需管理员：内存/电源/显示/CPU
./target/release/mmctl state          # 需管理员：WMAA 全部只读状态
./target/release/mmctl set-mode <1|2> # 需管理员：切换性能模式（写后回读校验）
```

界面行为：关闭窗口 = 隐藏到托盘（进程继续运行）；只有托盘菜单「退出」才真正结束进程。
顶栏右侧和托盘菜单均可主动切换主题（跟随系统 / 浅色 / 深色），选择写入 `HKCU\Software\MechrevoNext\ThemeMode`
持久保存；「跟随系统」模式下会实时响应系统深浅色切换。

## mmd RPC（127.0.0.1:47321，每行一个 JSON）

```
{"cmd":"state"}                                            -> 完整状态快照（fans 固定为 [fan1, fan2] 槽位，读取失败项为 null）
{"cmd":"set","target":"perf_mode","value":2}               -> 写 + 回读后的完整状态
{"cmd":"set","target":"win_lock|fn_lock|copilot_lock|turbo","value":0|1}
{"cmd":"ping"}
```

安全与边界规则：

- `set` 严格校验参数：`perf_mode` 只允许 `1` / `2`，开关类只允许 `0` / `1`，缺失或非法 `value` 直接报错，绝不默认写 `0`；
- **所有硬件写入都做写后回读校验**，不一致时返回 `ok:false` 及回读后的真实状态，UI 开关自动回弹；
- `mmd` 通过 TCP 表反查对端进程 PID 并检查其 Token 完整性级别（Integrity Level），
  只有 **Medium（中完整性）及以上**的本机进程才能执行 `set`，低完整性沙箱 / AppContainer / UWP 进程会被拒绝；
- 单请求最大 64 KB、最大 32 个并发连接、连接空闲读超时 500ms，收到停止信号后 1s 内退出；
- `mmd install` 自带失败恢复配置（5s / 10s / 30s 重启，并开启非崩溃失败触发恢复）。

平台研究与实测记录见 [`docs/findings.md`](docs/findings.md)。

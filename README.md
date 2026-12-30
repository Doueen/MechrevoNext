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
| `crates/mmui` | Slint 原生界面（软件渲染，无 WebView2），每秒轮询 `mmd` | 工作集 ≈ 29 MB / 私有 ≈ 10 MB |

对比：原 OEM 栈常驻 ≈ 248 MB（GCUBridge 57 + GCUService 144 + Systray 47），安装包 312 MB。
Tauri 2/WebView2 原型实测 ≈ 390 MB（6 个进程）——已弃用，改 Slint。

## 构建

```sh
cargo build --release
```

## 使用

```sh
# 1) 以管理员运行守护进程（测试用控制台模式；或 mmd install 注册为 Windows 服务）
./target/release/mmd.exe run
./target/release/mmd.exe install     # 管理员：安装并启动服务（自动启动）
./target/release/mmd.exe uninstall   # 管理员：停止并删除服务

# 2) 启动界面（普通权限即可）
./target/release/mmui.exe

# 3) 命令行探针
./target/release/mmctl env            # 无需管理员：内存/电源/显示/CPU
./target/release/mmctl state          # 需管理员：WMAA 全部只读状态
./target/release/mmctl set-mode <1|2> # 需管理员：切换性能模式（写后回读校验）
```

## mmd RPC（127.0.0.1:47321，每行一个 JSON）

```
{"cmd":"state"}                                            -> 完整状态快照
{"cmd":"set","target":"perf_mode","value":2}               -> 写 + 回读后的完整状态
{"cmd":"set","target":"win_lock|fn_lock|copilot_lock|turbo","value":0|1}
{"cmd":"ping"}
```

平台研究与实测记录见 [`docs/findings.md`](docs/findings.md)。

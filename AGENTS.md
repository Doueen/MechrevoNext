# AGENTS.md

轻量 Rust 替代 OEM「机械革命控制中心」（MECHREVO XINGYAO / P916F-STX，BIOS 1.15+）。
不需要内核驱动：通过固件 ACPI-WMI 邮箱 `root\WMI → OemWMIMethod.OemWMIfun`（WMAA）读写风扇/性能模式/按键锁/Turbo。

## 结构

- `crates/mm-core` — 库：WMI COM 客户端、WMAA 命令集、传感器（内存/电源/显示/CPU/温度）
- `crates/mmd` — 后台服务（Windows 服务，LocalSystem）：持有 WMI 会话，`127.0.0.1:47321` JSON-lines RPC
- `crates/mmctl` — 命令行探针（`env` / `state` / `set-mode` / `fans` / `mode` / `probe`）
- `crates/mmui` — Slint 1.19 原生界面（winit + 软件渲染）+ 系统托盘；`ui/app.slint`、`ui/tray.png`
- `scripts/install.ps1` / `scripts/uninstall.ps1` — 安装/卸载（需管理员）
- `docs/findings.md` — 实测记录、协议、踩坑（改动前先读）

## 常用命令

```sh
cargo build --release                      # 需拉新 crate 时加 CARGO_HTTP_PROXY=http://127.0.0.1:7897
powershell -ExecutionPolicy Bypass -File scripts\install.ps1    # 管理员：装到 C:\Program Files\MechrevoNext\ + 服务 + 登录自启
powershell -ExecutionPolicy Bypass -File scripts\uninstall.ps1  # 管理员
./target/release/mmctl env|state|set-mode <1|2>
./target/release/mmui.exe [--minimized] [--dark|--light]
```

RPC：`{"cmd":"state"}`、`{"cmd":"set","target":"perf_mode|win_lock|fn_lock|copilot_lock|turbo","value":0|1}`、`{"cmd":"fan_set","mode":"auto|quiet|balanced|performance|manual","pwm":40}`、`{"cmd":"fan_set","mode":"curve","points":[{"temp_c":40,"pwm":30}]}`、`{"cmd":"battery_set","enabled":true,"lower":80,"upper":95}`（`enabled:false` 关闭保护并恢复 `100/100` 阈值）、`{"cmd":"kb_light_set","level":0|1|2}`、`{"cmd":"ping"}`。

风扇手动 PWM 与软件曲线走 PMC2（`0x68/0x6C`，经 `\\.\inpoutx64`）由 `mmd` worker 执行：写命令要求客户端 Medium+ IL，温度失效/超温 ≥88°C/服务停止会自动 `D5 10` 恢复固件自动调速。电池限充是持久状态，停止服务不会清除，需要显式 `battery_set enabled=false` 关闭。详见 `docs/findings.md` 2026-12-30 末段。

## 约束

- 硬件写操作必须写后回读校验；测试完恢复原值。只写固件文档化的模式（SPFM 仅 1/2）。
- 改 `mmd`/`mmui` 后要重新 `install.ps1` 才生效（服务在跑，二进制被锁，替换需要 UAC）。
- 服务在 session 0：`EnumDisplaySettingsW`/`GetSystemMetrics` 只给 1024×768，显示信息走 WMI `Win32_VideoController`（已实现，10s 缓存）。
- 本机 OEM 控制中心（GCUBridge/GCUService/SystrayComponent）仍在运行，可能与 EC 状态互相覆盖（观察到 perf_mode 被改回 2）。
- 验证要用真实证据：真实鼠标点击托盘/界面 + 截图 + 读 daemon state，不只跑单测。
- 工作区约定：commit 用本人身份，不改写历史。

## 待办

- [x] **风扇曲线（软件曲线）**：已落地 PM2 `D6` PWM + 静音/均衡/高性能/手动曲线与温度/退出自动恢复兜底；原生 XRAM 曲线表（`0x0F00+`）仍不写。
- [x] **电池充电阈值**：已落地 PM2 `F1/F2/F3` 读写 + 回读校验 + 失败回滚（UI 预设关闭/60%/80%/90%）。
- [x] **键盘背光（单色白光三档）**：已确认本机为 `Normal` 单色白光（无 ITE8291 HID），背光档位是 H2RAM `KBBL`（物理 `0xFEEC2333`）`0/1/2`（关/低亮/高亮，对应 EC PWM `0/0x7F/0xFF`），不是 `GKBT/SKBT`（后者是无操作超时秒数）。已实现 `kb_light_set` + UI「键盘背光」分段控件并实机验证亮灭。RGB 灯效不支持（本机 `RGBLightbarSupport=0`）。
- [ ] **登录自启实机复核**：`HKCU\…\Run\MechrevoNext = "C:\Program Files\MechrevoNext\mmui.exe" --minimized` 已写入、`--minimized` 启动已验证；真实注销/重登未测。
- [ ] **卸载 OEM 原版**：正式替换前停用/卸载 GCUBridge、GCUService、UWP 控制中心，避免争抢 EC。
- [ ] **打包**：三件套安装/卸载脚本已就绪（合计 ~8.2 MB）；可补单文件安装器/签名。
- [ ] **开机自启服务健康**：`sc failure mmd` 已配重启；未测服务崩溃后自动恢复的实际表现。

# MechrevoNext

轻量 Rust 实现，替代 OEM「机械革命控制中心」（机械革命星耀 / P916F-STX，BIOS 1.15+）。
**不需要内核驱动**：通过固件 ACPI-WMI 邮箱
(`root\WMI` → `OemWMIMethod.OemWMIfun` / WMAA) 读写风扇、性能模式、按键锁、Turbo 等。
逆向过程与协议细节见 [`docs/findings.md`](docs/findings.md)。

> A lightweight Rust replacement for the stock MECHREVO control center on the
> XINGYAO / P916F-STX (BIOS 1.15+): no kernel driver — all fan / performance
> mode / charge limit / keyboard backlight control goes through the firmware
> ACPI-WMI mailbox (WMAA). Native Slint UI (software renderer, no WebView2),
> ~8 MB install, ~19 MB resident in the tray. Docs are in Chinese.

## 界面截图

| 控制 | 自动化 |
|---|---|
| ![control](docs/screenshots/control.png) | ![automation](docs/screenshots/automation.png) |
| 状态 | 历史 |
| ![status](docs/screenshots/status.png) | ![history](docs/screenshots/history.png) |

顶栏显示项自定义（`显示项` 弹窗）：

![display items](docs/screenshots/display-items.png)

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

### 单文件安装器

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1
```

生成 `dist\MechrevoNext-Setup.exe`（约 10 MB），内嵌 `mmd.exe` / `mmui.exe` / `mmctl.exe`，
双击即可安装或覆盖升级（自动请求 UAC，停旧服务、替换文件、重新注册服务与登录自启并启动托盘）。

```powershell
.\dist\MechrevoNext-Setup.exe /uninstall   # 卸载（停服务 + 删除安装目录 + 清除登录自启）
.\dist\MechrevoNext-Setup.exe /extract DIR # 只解出三个二进制（无需管理员，便于校验）
.\dist\MechrevoNext-Setup.exe /silent      # 静默模式，不弹结果对话框
```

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
主界面使用「控制 / 自动化 / 状态 / 历史」四个分页，只实例化当前页的卡片，避免长页面在 Slint 软件渲染下滚动掉帧；
历史柱状图使用模型原位更新，历史页才轮询 `/history`。

## mmd RPC（127.0.0.1:47321，每行一个 JSON）

```
{"cmd":"state"}                                            -> 完整状态快照（fans 固定为 [fan1, fan2] 槽位；含 battery_health / battery_stats / scene / automation / alerts）
{"cmd":"set","target":"perf_mode","value":2}               -> 写 + 回读后的完整状态
{"cmd":"set","target":"win_lock|fn_lock|copilot_lock|turbo","value":0|1}
{"cmd":"fan_set","mode":"auto|quiet|balanced|performance|manual","pwm":40}
{"cmd":"battery_set","enabled":true,"lower":80,"upper":95}
{"cmd":"kb_light_set","level":0|1|2}
{"cmd":"scene_set","enabled":true,"ac":{"perf_mode":2,"fan_mode":"performance"},"battery":{"perf_mode":1,"fan_mode":"quiet"}}
{"cmd":"history"}                                          -> 近 10 分钟遥测（每 2 秒 1 条，最多 300 条）+ 最近 50 条告警事件
{"cmd":"ping"}
```

`scene_set` 还支持可选的 `schedules` 与 `processes` 数组（省略时保留现有规则）：

```json
{"cmd":"scene_set","enabled":true,"ac":{},"battery":{},
 "schedules":[{"enabled":true,"days":31,"start":"22:00","end":"07:00",
               "action":{"perf_mode":1,"fan_mode":"quiet"}}],
 "processes":[{"enabled":true,"process":"game.exe",
               "action":{"perf_mode":2,"fan_mode":"performance"}}]}
```

`days` 是周一为 bit0 的 7 位掩码（31=工作日，96=周末，127=每天）；`end <= start` 表示跨午夜。
规则优先级：**进程触发 > 计划任务 > 电源场景**；触发条件消失后自动回落到下一优先级。
状态快照新增 `automation.trigger`（当前生效来源）与 `recent_alert_events`（最近 8 条新告警，
供托盘端去重后推送 Windows 通知）。

### 界面与自动化功能

- **托盘快捷操作**：托盘右键菜单直接切换性能模式、风扇模式、电池限充（关/60%/80%/90%）、键盘背光与主题；托盘 tooltip 显示当前模式与温度（有告警时优先显示告警）。
- **场景自动化**：接通电源 / 使用电池切换稳定 4 秒后，自动应用对应的性能模式与风扇预设（默认关闭，可在「场景自动化」卡片开关与修改）。配置持久化在 `C:\ProgramData\MechrevoNext\scenes.json`。
- **计划任务与进程触发**：在「自动化」页按时间段（每天 / 工作日 / 周末，支持跨午夜）或按进程名（如 `game.exe`）添加规则；进程规则优先于计划，计划优先于电源场景，条件消失后自动回落。
- **Windows 通知**：高温、风扇停转、风扇回退、限充异常等新告警由托盘进程（用户会话）通过系统 Toast 推送，重启托盘不会重放旧告警。
- **电池健康与充电统计**：`root\WMI` 读取设计容量、满充容量、循环次数与健康度；按实测充放电功率积分得到今日与累计的充电/放电 Wh，持久化在 `battery_stats.json`。
- **历史记录与告警**：10 分钟温度/风扇/CPU/电池功率历史柱状图；告警规则为高温（≥88°C）、软件风扇模式下风扇停转（<300 RPM）、风扇控制自动回退、限充疑似未生效（达到停止阈值仍 >2 W 充电）；告警事件记录在 `alerts.json` 并写入 `mmd.log`。
- **分页界面**：控制、自动化、状态、历史四页按需实例化；历史模型原位更新，移除历史轮询对非历史页的干扰。
- **开发/测试用环境变量**（不设置时行为不变）：`MMD_PORT`、`MMD_DATA_DIR`、`MMD_NO_PM2`（`mmd`）；`MMUI_DAEMON`（`mmui`，例如 `127.0.0.1:47322` 连接隔离测试实例）；`MMUI_INSTANCE_MUTEX`（仅测试用，隔离单实例互斥锁）。

安全与边界规则：

- `set` 严格校验参数：`perf_mode` 只允许 `1` / `2`，开关类只允许 `0` / `1`，缺失或非法 `value` 直接报错，绝不默认写 `0`；
- **所有硬件写入都做写后回读校验**，不一致时返回 `ok:false` 及回读后的真实状态，UI 开关自动回弹；
- `mmd` 通过 TCP 表反查对端进程 PID 并检查其 Token 完整性级别（Integrity Level），
  只有 **Medium（中完整性）及以上**的本机进程才能执行 `set`，低完整性沙箱 / AppContainer / UWP 进程会被拒绝；
- 单请求最大 64 KB、最大 32 个并发连接、连接空闲读超时 500ms，收到停止信号后 1s 内退出；
- `mmd install` 自带失败恢复配置（5s / 10s / 30s 重启，并开启非崩溃失败触发恢复）。

平台研究与实测记录见 [`docs/findings.md`](docs/findings.md)。

## 许可

[MIT](LICENSE) © 2026 张洪正 (Doueen)

仅在机械革命星耀（MECHREVO XINGYAO / P916F-STX，BIOS 1.15+）实机验证；其他机型请先用只读探针
`mmctl env` / `mmctl state` 确认协议，再使用写操作。


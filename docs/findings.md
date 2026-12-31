# MECHREVO 控制中心替代品（Rust）

目标：用单个轻量 Rust 程序替换 OEM「机械革命控制中心」（312 MB、常驻 ~250 MB、.NET + UWP 双栈），
做到低内存/低磁盘占用，并提供现代化前端。

## 工作区

| crate | 作用 |
|---|---|
| `crates/mm-core` | 硬件访问层：`wmi`（root\WMI `OemWMIMethod.OemWMIfun` COM 调用）、`sensors`（内存/电源/显示/CPU 使用率，无需管理员） |
| `crates/mmctl` | 命令行探针：`env` / `fans` / `mode` / `status` / `probe` |

## 早期状态（2026-12-28，BIOS 1.07 阶段，后已升级 1.15 解锁）

- `mmctl env`：可用（内存、电源、显示模式、CPU 使用率）
- `mmctl fans|mode`：需要管理员；在**本机 BIOS 1.07** 上 WMI 调用返回 `WBEM_E_FAILED`（见下）

## 固件接口研究结论（重要）

平台：MECHREVO XINGYAO Series / P916F-STX，Ryzen AI 9 H 365，Insyde BIOS **1.07**（2025-06-11），
ITE IT5571 EC（EC 版本 1.7.0）。

### WMI 接口（社区文档，BIOS 1.15 实测）

- `root\WMI` → `OemWMIMethod`（GUID `ABBC0F5B-8EA1-11D1-A000-C90629100000`，ACPI 方法 `WMAA`）
  - `OemWMIfun(u8Input[64], out u32, out u8[256])`  —— BMOF 解码结果
  - `OemWMIfunEx(u8Input[4128], out u32, out u8[4128])`
  - `OemWMIEvent`（`Force`，GUID `ABBC0F5C-…`）异步事件
- `u8Input = [MFID, SFID, args...]`，`u8Output[0] = status`（0 = 成功）
- 分发表（来自 xingyao / xytweaks 两个同机型仓库的 DSDT 分析，1.15 固件）：

| MFID | SFID | 方法 | 用途 |
|---:|---:|---|---|
| 0x01 | 0x01 | GVER | 接口版本（0x00020004） |
| 0x02 | 0x01 | GFNS | 风扇转速 word（输入 byte2 = 0/1 选择 FNS0/FNS1） |
| 0x03 | 0x01 / 0x02 | GWLS / SWLS | Win 键锁 读/写 |
| 0x03 | 0x03 / 0x04 | GFLS / SFLS | Fn 锁 读/写 |
| 0x03 | 0x05 / 0x06 | GCLS / SCLS | Copilot 键锁 读/写 |
| 0x03 | 0x07 / 0x08 | GTPS / STPS | Turbo 状态 读/写 |
| 0x03 | 0x09 / 0x0A | GPFM / SPFM | 性能模式 读/写（写会先调 THMM，有副作用） |
| 0x03 | 0x0B / 0x0C | GKBT / SKBT | 键盘状态字 读/写 |

### 本机 BIOS 1.07 的实测（阻塞点）

- 本机 DSDT 30,312 字节，`WMAA` 仅为 1 参数空桩 `Return (WMEN)`，缺少 1.15 DSDT 中的 19 个辅助方法
  （GVER/GFNS/GPFM/SPFM/ECMD/WIBE/WOBE/THMM 辅助等；方法总数 78 vs 97）。
- 实机调用（管理员）：`OemWMIfun` 仅接受 64 字节输入，任何请求均 `WBEM_E_FAILED (0x80041001)`；
  `OemWMIfunEx` 仅接受 4128 字节输入，同样失败。
- `\\.\ACPIDriver` 设备不存在（无 UWACPIDriver.sys），ACPI 无 `INOU0000`、无 `AcpiTest_MULong`。
- 厂商 `UEFI_Firmware.dll` 使用的 UEFI 变量（GUID `{9f33f85c-13ca-4fd1-9c4a-96217722c593}`，
  `OemMagicVariable` / `UniWillVariable`）：以 SYSTEM + SeSystemEnvironmentPrivilege 读取返回
  `ERROR_ENVVAR_NOT_FOUND (203)`，厂商 `UEFI_Firmware.exe --Get*` 全部失败（退出码 -8）。
- 结论：**BIOS 1.07 固件没有把 EC/UEFI 控制通道暴露给 Windows 软件**；社区验证的 WMI 控制接口
  是后续 BIOS（1.09/1.15）才加入的。要么升级 BIOS 到 1.15，要么只能在 1.07 上实现标准系统功能
  （监控、电源计划等）而不能做风扇/模式/键锁等 EC 控制。

## 参考

- YMGPwcca/Mechrevo-Xingyao-14 — 同机型 ACPI/WMI、EC、电池限充逆向（CC BY 4.0）
- dwdcth/mechrevo-xingyao14-linux-tweaks — 同机型完整 ACPI 转储（dsdt.dsl + SSDT1..30）
- zsr71/Mechrevo-Wujie14-2026-Fan-Monitor — 同代 MECHREVO `OemWMIMethod` 协议实例
- pali/bmfdec（bmf2mof.wasm）— BMOF 解码


## 2026-12-29 更新：BIOS 升级到 1.15 后接口解锁并实测通过

官方 BIOS 包（官网按序列号 425058Z0C705000780C 查询 → "BIOS更新AI9 365"）：
`https://driver.mechrevo.com/d.mechrevo.com/driver/MECHREVO2026/BIOS/XY14/AI/STX_SKU2_1.15.zip`
（内层 `STX_SKU2_1.15.exe` SHA-256 `11718b7f…e0ec446a`，H2OFFT 由 Insyde 签名、WHQL cat 校验通过）。
刷写后 `SMBIOSBIOSVersion = 1.15`（2026-05-07）。

### 实测（`mmctl state`，管理员，Rust `OemWMIfun` 每次 64 字节）

| 项 | 结果 |
|---|---|
| GVER (1/1) | `0x00020004` |
| GFNS (2/1) fan0/fan1 | `4219` / `4015`（原始字 `0x105A` / `0x0FA0`） |
| GPFM (3/9) perf_mode | `0x01`（Balance） |
| GWLS (3/1) / GFLS (3/3) / GCLS (3/5) | `0` / `0` / `0` |
| GTPS (3/7) | `1` |
| GKBT (3/11) | `0x012c` |

### 写测试（`mmctl set-mode`）

- `SPFM (3/0A) arg=2` → 回复 byte0 = `0x95`（不是状态字节，而是 ECMD 命令码），回读 `GPFM = 0x02` ✓
- 再 `arg=1` → byte0 = `0x94`，回读 `0x01` ✓（已恢复原状态）
- 因此 SPFM 成功与否用回读判定；`win/fn/copilot lock` 等 setter 的回复格式尚未实测。

`MSAcpi_ThermalZoneTemperature` 在 root\WMI 中，非管理员查询被拒（服务以管理员/SYSTEM 运行可读）。

## 2026-12-29 服务/UI 落地与内存实测

- `mmd`（windows-service，SYSTEM）在 127.0.0.1:47321 提供 JSON-lines RPC：`{"cmd":"state"}`、`{"cmd":"set","target":"perf_mode|win_lock|fn_lock|copilot_lock|turbo","value":0|1}`。
  实测通过：perf_mode 2→1、win_lock 1→0 均写入成功并回读；state 含温度 `thermal_c`（root\WMI `MSAcpi_ThermalZoneTemperature`，54.1°C）。
- `mmd.exe` 工作集 ≈ 11.7–12.3 MB（常驻守护进程目标达成）。
- **Tauri 2 (WebView2) 仪表盘 `mmui.exe` 实测：进程 27 MB + msedgewebview2 6 个进程工作集 ≈ 390 MB（私有 ≈ 210 MB）；加 `--disable-gpu` 仍 ≈ 340 MB**。
  → 放弃 Tauri/WebView2，UI 改用 Slint 原生渲染（目标 UI 进程 < 30 MB）。

## 2026-12-30 Slint 原生界面（替换 Tauri）

- 放弃 Tauri/WebView2 后，`crates/mmui` 改为 **Slint 1.19（winit + 软件渲染）** 单文件 `ui/app.slint`。
- 实测（150% DPI，窗口 1000×720）：`mmui.exe` 工作集 ≈ 28.7 MB，私有 ≈ 10.1 MB，**无 msedgewebview2 子进程**。
  `mmd.exe` 工作集稳定在 5–12 MB。
- 交互实测（真实鼠标点击界面）：
  - 点「高性能」→ `mmd` state `perf_mode=2`；点「标准」→ `perf_mode=1`。
  - 点「Fn 键锁」开关 → `fn_lock=1`，再点 → `0`。
- `mmd` 并发模型改为：每连接一个线程 → 请求送单 worker 线程（独占 COM/WMI 会话）→ 回复；避免慢请求阻塞 accept。
- 界面按 Quiet Surface 令牌实现：单底面 + 白卡 + 发丝线，单一强调色，分段控件滑块 240ms 缓动，开关 220ms。
  默认浅色，启动时读 `HKCU\...\Themes\Personalize\AppsUseLightTheme` 决定是否切换暗色令牌。
- 待办：系统托盘、自启动安装（`mmd install` 需管理员确认）、风扇曲线（未验证）、暗色主题实测。

### 2026-12-30 后续验证

- `mmd` 新并发模型（每连接线程 + 单 WMI worker）已部署到 `scratch\mrccin\mmd.exe` 运行：8 个并发客户端全部成功返回（排队 ~0.2s/个，不再出现 10053 断连），工作集 12.2 MB / 私有 2 MB。
- `mmui --dark` 暗色令牌实测通过（截图确认对比度与控件可读）；`--light` 可强制浅色；默认读系统 AppsUseLightTheme。

## 2026-12-30 系统托盘 + 服务安装（1+2 完成）

### 托盘（Slint 1.19 原生 `SystemTrayIcon`，不需要自写 Win32 消息循环）
- `slint` 加 feature `system-tray`（注意：cargo 需能访问 crates.io，本机经 7897 代理时用 `CARGO_HTTP_PROXY=http://127.0.0.1:7897`）。
- `ui/app.slint` 新增根组件 `Tray inherits SystemTrayIcon`：`icon: @image-url("tray.png")`（32×32 程序生成的紫色圆角方块 + 白色 M），`Menu { MenuItem "打开控制中心" / MenuSeparator / MenuItem "退出" }`，`clicked => open_window`。
  Slint 生成的 Rust API 没有 `on_clicked`（`clicked` 是内建回调），在 .slint 里转发到自定义回调 `open_window` 即可。
- 关闭窗口：`ui.window().on_close_requested(|| CloseRequestResponse::HideWindow)`；`slint::run_event_loop()` 在托盘可见时不会因窗口隐藏而退出（不要用 `ui.run()`，它会在返回时 hide）。
- 托盘点击恢复窗口后 `FindWindowW(None,"Mechrevo Next")` + `ShowWindow(SW_SHOW)` + `SetForegroundWindow`（实测真实点击后 `GetForegroundWindow()==主窗口`）。
- 实测（安装到 Program Files 后）：`--minimized` 启动只创建托盘窗口，**工作集 19.1 MB / 私有 2.9 MB**；点开窗口后 30.2 MB / 10.1 MB；关闭窗口隐藏后进程存活。
- 真实鼠标验证：左键托盘→窗口显示并前置；右键→菜单（`#32768`）；点「退出」或 Down/Down/Enter → 进程退出、托盘图标注销。
- Windows 11 新托盘图标默认在溢出区：`HKCU\Control Panel\NotifyIconSettings\<hash>` 的 `IsPromoted=1` 才会常显（键按 exe 路径哈希，装到新路径后要重新设；install.ps1 里做 best-effort 设置）。

### 安装/自启动
- `mmd install` 改为可重入：已存在则 stop → 等 Stopped → delete → 等记录消失 → 重新 create + start → 轮询到 Running（100×100ms）；`mmd uninstall` 同样等待删除完成。
- `scripts/install.ps1`（需管理员）：停 mmui/mmd → 复制 `mmd.exe/mmui.exe/mmctl.exe` 到 `C:\Program Files\MechrevoNext\`（278 KB / 7.74 MB / 183 KB）→ `mmd.exe install` → `sc failure mmd reset= 86400 actions= restart/5000/restart/10000/restart/30000` → `HKCU\...\Run\MechrevoNext = "<dest>\mmui.exe" --minimized` → 提升托盘图标 → 校验服务状态。
- `scripts/uninstall.ps1`：停 mmui → `mmd uninstall` → 删 Run 项 → 删目录。
- 实测：服务 `mmd` State=Running / StartMode=Auto / StartName=LocalSystem / PathName=`"C:\Program Files\MechrevoNext\mmd.exe"`；进程工作集 11.8 MB、私有 1.7 MB；RPC `state` 返回 `wmi_ver 0x00020004`、fans、thermal 正常（SYSTEM 下 WMI 可用）。
- 安装后总占用：mmd 11.8 MB + mmui(托盘) 19.1 MB ≈ 31 MB（原 OEM 常驻 ≈ 248 MB）；磁盘 8.2 MB（原 312 MB）。

### 服务化后发现的 session-0 问题与修复
- `mmd` 以 Windows 服务（session 0）运行后，`EnumDisplaySettingsW` 只能返回 1024×768 默认值（控制台模式运行在同一会话所以之前是对的）。
- 修复：`mm-core` 的 `sensors::display()` 在结果为 1024×768（或枚举失败）时改查 WMI `root\cimv2 Win32_VideoController`（`CurrentHorizontalResolution/VerticalResolution/RefreshRate`），结果缓存 10s；实测服务返回 `3840×2160 @ 60 Hz`，单次 state 约 240 ms（含 150 ms CPU 采样）。
- 另：原 OEM 控制中心（GCUBridge/GCUService/SystrayComponent）仍在本机运行，可能与本工具争抢 EC 状态（观察过 perf_mode 被改回 2）；正式替换时应卸载 OEM 服务。

## 2026-12-30 安全加固、UI 美化与主题主动切换

### Review 后加固（mmd / mm-core）
- 写接口 `set` 严格校验：`perf_mode` 仅允许 1/2，`win_lock/fn_lock/copilot_lock/turbo` 仅允许 0/1，缺失或类型错误 `value` 直接拒绝。
- 所有 setter 均写后回读校验（含 `win/fn/copilot/turbo`），失败时 `mmd` 返回 `ok:false` + 回读后的快照，UI 开关回弹实际硬件值。
- RPC 客户端权限：通过 `GetExtendedTcpTable` 反查连接对端 PID，`OpenProcessToken` + `TokenIntegrityLevel` 要求客户端进程达到 Medium IL（0x2000）；Low IL / AppContainer 沙箱进程拒绝写。行长限制 64 KB、并发连接上限 32、读超时 500ms。
- 停止/恢复：`stop` 原子标志在所有连接与 worker 循环中检查，空闲连接不再导致 `worker.join()` 卡死；`run_loop` 失败以 `ServiceSpecific(1)` 退出并写入 `C:\ProgramData\MechrevoNext\mmd.log`；`mmd install` 内建 `update_failure_actions` + `set_failure_actions_on_non_crash_failures(true)`。
- 性能：`ThermalSensor` 复用 COM 会话、`CpuSampler` 增量采样（空闲预热避免首帧偏高），风扇数组固定两槽对齐。实测单次 `state` RPC 从 270–907ms 降至 **78–107ms**。

### UI 美化（Apple HIG 布局 + Quiet Surface）与主动主题切换
- 布局重构：顶栏状态胶囊（成对软底/深字绿红令牌）+ 性能模式卡（紫色选中分段滑块）+ 2×3 大数字指标网格 + 紧凑开关列表 + 底栏状态与刷新按钮。浅色/暗色双套令牌经实机截图核对对比度。
- 主题切换：顶栏 `ThemeSwitcher`（跟随 / 浅色 / 深色）与托盘菜单「主题」子菜单共用 `set_theme` 回调，写入 `HKCU\Software\MechrevoNext\ThemeMode`（DWORD 0/1/2）持久化；`--dark/--light` 仅为当次启动覆盖、不落盘；模式 0 下后台每 1.2s 轮询 `AppsUseLightTheme` 自动跟随系统变化。
- 单实例：`Local\MechrevoNextMmuiMutex` 互斥锁防多开；二次非 minimized 启动通过进程快照 + 窗口标题匹配前置已有实例。
- 实测：真实鼠标点击「深色」→ `ThemeMode=2` 且背景由 `(245,245,247)` 变为 `(22,22,25)`；重启不带参数自动恢复所选主题；点击「跟随系统」恢复 `ThemeMode=0`。

## 2026-12-30 REA 逆向与 OEM 通道实测（本轮）

### 工具链与产物（均不入库）
- **REA**：`rea-agents@6.7.0` MCP，通过 `target/re/rea_client.py`（Python MCP 客户端）调用。
- **Ghidra 版本约束**：REA 6.7.0 只接受 **Ghidra 12.1.4**（12.2 报 `unsupported_version`），安装于 `C:\Programs\ghidra_12.1.4_PUBLIC`；JDK 25 位于 `C:\Programs\Jdk\jdk25.0.5_1`（仅在 REA MCP 的 `env` 里指定 `JAVA_HOME`，不改全局 JDK 21）。
- **加壳结论**：`GCUService.exe`（15.7 MB）有商业 VM 加壳，方法体全是 11 字节 stub（共享 RVA `0x822288`），只有元数据/常量/部分未加壳 helper 可读。不要反复对它跑全量 Ghidra 反编译（`DecompilerSwitchAnalyzer` 会跑很久且拿不到真逻辑）。
- **未加壳可反编译组件**（已用 `ilspycmd` 反编译到 `target/re/decompiled/`）：
  - `SystrayComponent.exe`（托盘）：本机 MQTT 凭证与主题。
  - `GCUBridge.exe`（桥接服务）：内嵌 **MQTTnet broker**，监听 `13688`；同时用 `UEFI_Firmware.dll` 的 `ReadUefi/WriteUefi` 读写 UEFI 变量缓冲区。
  - `DefaultTool.exe`：EC 常量定义（`Define/ECSpec.cs`、`RamFan*_ECSpec.cs`）与 `MyECIO/AcpiCtrl.cs`。

### OEM 通信与控制链结论
1. **MQTT 控制链**：`SystrayComponent` / UWP 前端 ↔ `GCUBridge.exe`（`localhost:13688`，非 TLS，MQTTnet）。凭证（`MQTTDatsService.cs`）：`username="UWPClient_User_10"`, `password="UWPClient_Pwd888881772688_10"`。`GCUBridge` 停止时 13688 不监听（当前已停）。
2. **EC 底层驱动在 P916F 上不适用**：
   - `AcpiCtrl.cs` 用 `\\.\ACPIDriver` + IOCTL `0x9C40A488`（ECREAD）/`0x9C40A48C`（ECWRITE）访问 EC 偏移（如电池 `0x7B9=1977`、`0x7D0=2000`），但**本机没有 `ACPIDriver` 设备/驱动**，DSDT 里也没有它依赖的 `ECRR/ECRW/INOU0000` 方法。
   - `MyEcCtrl.Read/Write` 在本版本多为空 stub（共享 RVA `0x156c6`）。`ADDR_BATTERY_CHARGE_LIMIT_UP/DOWN` 是旧平台通用常量，**不适用 P916F**（与社区结论一致）。
3. **BIOS 1.15 WMI `OemWMIfun`（WMAA）能力边界**：DSDT 已反编译确认 `MFID=3` 仅支持 `SFID 0x01..0x0C`（Win 锁、Fn 锁、Copilot 锁、Turbo、GPFM/SPFM、键盘背光超时 `KBST=300s`），**没有风扇曲线或电池限充 SFID**（`0x0D/0x0E` 在 DSDT `WMAA` 中无对应 case；`UEFI_Firmware.exe --GetBatteryMode` 实测返回 -8）。
   - `SPFM` 写会先调 `THMM`（AMD ALIB `0x0C` DPTC 参数）再发 `ECMD 0x94`（Balance）或 `0x95`（Performance）到 EC 命令口。
4. **电池限充真实通道：ITE IT5571 PMC2（I/O `0x68` 数据、`0x6C` 命令/状态）**：
   - 位定义：`OBF=bit0 (0x01)`、`IBF=bit1 (0x02)`。
   - 只读命令：`F1`→`0x6C` + `0x12/0x13/0x14`→`0x68`（读开关状态 / T1 停充阈值 / T2 主动放电上限）；写：`0xF2 val`（T1，0..100）、`0xF3 val`（T2，0..100），`0xF1 0x11` 开启、`0xF1 0x10` 关闭。
   - 前端 `BatteryProtection/Control` MQTT 报文（前端 `GamingCenter3_Cross.dll` 反汇编确认）：
     - 查询：`{"Action":"GET"}`；状态主题：`System/BatteryProtection`。
     - 三档保护模式：`Action` = `0`（Performance/高性能）、`1`（Balanced/均衡）、`2`（Healthy/健康充电），字符串对应 `"Healthy"` / `"Balance"` / `"Performance"`。
     - 另：`Battery_Commands` 枚举（`BatteryProtection2` 内嵌）：`GET=0, CHARGING_UP_LIMIT=1, CHARGING_DOWN_LIMIT=2, RECOVERY=3, TYPE_C_ADAPTOR_PRIORITY_SWITCH_ON=4, TYPE_C_ADAPTOR_PRIORITY_SWITCH_OFF=5`；`BatteryHealthProtection_Status`：`PERFORMANCEDMODE=0, BALANCEDMODE=1, HEALTHYMODE=2`。

### 本机已验证的无内核驱动新通道：`inpoutx64.sys`（当前 Medium IL 即可访问）
本机 `C:\Windows\System32\drivers\inpoutx64.sys`（15 KB，`Auto` 启动，`Running`）正在运行。经 REA/Ghidra 反汇编其 IRP 分发函数确认支持以下 IOCTL（设备路径 `\\.\inpoutx64`）：

| IOCTL | 功能 | 输入/输出缓冲 |
|---|---|---|
| `0x9C402004` | `inb` 端口读字节 | `uint16 port` → 首字节为读回值 |
| `0x9C402008` | `outb` 端口写字节 | `uint16 port` + `byte val`（偏移 2） |
| `0x9C40200C` / `0x10` | 16 位端口读 / 写 | 同上（字宽） |
| `0x9C402014` / `0x18` | 32 位端口读 / 写 | 同上（双字宽，写值在偏移 4） |
| `0x9C40201C` | 映射物理内存（只读安全） | 48B 缓冲：偏移 `8`=`len(u64)`、偏移 `16`=`phys(u64)`；返回偏移 `24`=`映射后用户态 VA`、偏移 `0`=`section handle` |
| `0x9C402020` | 解除物理内存映射 | 偏移 `0`=`section handle`、偏移 `24`=`VA` |

- **H2RAM 实测（只读）**：映射物理 `0xFEEC2300` 长 `0x100`，与 EC XRAM `0x0300..0x03FF` 一一对应：
  - `FNS0`（`+0x3B` u16）= `6178`、`FNS1`（`+0x3D`）= `6039`，与 `mmd` WMI `fans:[6178,6039]` **完全一致**；`FTVL`（`+0x3F`）= `2` 与 `perf_mode=2` 一致。
  - `TEMP` 在 `+0xFE`（实测 `55`），电池信息区 `+0x80..0xA0` 为 ACPI 电池状态块（含 SOC 百分比与状态位；关闭充电限制后阈值区仍保留写入值，关闭限充需显式清零阈值）。
  - 此映射**不需要 WMI（非管理员也能做风扇/温度/EC 遥测采集）**，但当前服务仍以 SYSTEM 运行，无权限问题；`inpoutx64` 非本工具安装，卸载 OEM 时需留意是否随之移除。
- **PMC2 只读实测**：`F1 12`（限充状态）返回 `0x00`、`F1 13`（T1）返回 `0x00`、`F1 14`（T2）返回 `0x00`，`status_after=0x00`，说明本机当前未开启 PMC2 电池限充（`0xF1 0x10` 关闭态读数为 0），读取流程在本机握手成功、无超时、无残留输出字节。

### 风扇曲线现状与待办边界
- 默认风扇表 JSON（`UserFanTables/DefaultFanTable_*.json`）结构已确认：16 段 `CPU[]/GPU[]`（`UpT`, `DownT`, `Duty`）+ `FanControlRespective` + `CpuTemp_DefaultMaxLevel`/`GpuTemp_DefaultMaxLevel`。
- 前端 `Fan/Table` 主题存在；`ModeProfile` 的 `FAN.TableName` 引用 `M1T1..M4T5`（对应 `FanTable_Manager1p5`）。
- **风扇表写入 EC 的 XRAM 基址**（`RamFan1p5_ECSpec`：CPU `UpT` `0xF00=3840`、`DownT` `0xF10=3856`、`Duty` `0xF20=3872`，GPU `0xF30/0xF40/0xF50`，状态/控制字节 `3933/3934/3935`）尚未在本机 XRAM 验证（这些地址超出 H2RAM 的 256B `0x300..0x3FF` 窗口，标准 ACPI EC `0x62/0x66` 的 `0x80` 读命令在本机握手后未返回 OBF，说明 ITE 本机 EC 读接口非标准 16 位地址序列或未开放）。
- **严格按 AGENTS.md**：未做任何风扇曲线或电池限充写操作。后续如要实现电池限充写（PMC2 `F1 11` / `F2` / `F3`），必须先做快照与限值硬上限（T1/T2 ∈ 20..100 且 T2 ≥ T1）、写后 `F1 13/14` 回读校验、测后恢复原值，并经用户明确授权。

## 2026-12-30 PM2 风扇/电池写入验证与功能落地（用户授权后实测）

### 本机实测通过的风扇写命令（IT5571 PMC2，经 `\\.\inpoutx64`）
- `D6 raw`（设置双风扇直接 PWM）：`raw = round(percent * 255 / 100)`（`0..255` 编码，发 100 只是 39%）。写后 EC 保持该占空比，无需周期重发。
- `D5 10`（恢复自动）：清除手动占空比目标，EC 按固件温度曲线自然调速。
- `D7 units` / `D8 units`（风扇 0 / 风扇 1 独立 RPM 闭环）：`units = round(rpm / 100)`；本机测试目标 4500/5500 RPM，约 3s 收敛到 4445/5458 RPM。软件曲线最终采用 `D6` 百分比控制（跨温度段更直观且线性已验证）。
- 风扇 RPM 只读查询：`D5 0x18/0x19`（风扇 0 低/高字节）与 `D5 0x16/0x17`（风扇 1），`low + 256*high` 直接为 RPM；用高字节两次采样一致性校验防撕裂。

### 电池充电限充写协议（已本机验证）
- 顺序：`F1 10`（关闭）→ `F3 upper`（写 T2，有回显且回显==写入值）→ `F2 lower`（写 T1，回显==写入值）→ 若启用再发 `F1 11`（启用）。
- 回读：`F1 12`（启用 0/1）、`F1 13`（T1 %）、`F1 14`（T2 %）。**关闭开关不会清空 T1/T2 寄存器**（实测关闭后仍读到 `[0, 80, 100]`），因此「关闭限充」接口会显式写入并清零为 `0/0/0`。
- **滞回参数与关闭恢复实测修正（2026-12-30 晚间复核）**：
  - 在 P916F-STX（AMD，EC BIOS 1.15）上，`enabled=true` 时必须保证 `T2 > T1` 且留有滞回区间（实测 `80/95` 正常充电，`80/100` 会锁死不充，写 `0/0` 也会触发异常停充/放电）；当前 UI 预设改为 `60/75`、`80/95`、`90/95`。
  - **关闭限充不能清零为 `0/0`**：`0/0` 会让电池锁在「不充不放」状态。`disable_battery_limit()` 现改为发 `F1 10` 关闭后写入 `lower=100, upper=100`（回读 `enabled=0, lower=100, upper=100`），实测电池立即恢复正常充电。`restore_battery_limit` 遇到 `0/0` 快照也会自动走关闭恢复路径。
  - PMC2 写入的回显（`F2/F3` 返回参数）与 `F1 12/13/14` 回读一致**只证明邮箱命令被接收，不等于电池已停充**——验证限充是否生效必须同时看 `BatteryStatus` 的 `ChargeRate/DischargeRate` 实际充放电功率。外部脚本不得与 `mmd` 并发读写 PMC2（否则命令/响应字节流交错导致 OBF 超时）。
- **电池功耗数据源（已实现）**：`mmd` 新增 `BatterySensor`（复用 `root\WMI` COM 会话查询 `BatteryStatus`），读取 `ChargeRate`/`DischargeRate`（mW）与 `Voltage`（mV），在 `state` RPC 输出 `battery_power_w`（充电正数、放电负数、保持 0）、`battery_voltage_v`、`battery_power_state`，每 900ms 节流刷新一次。UI 实时状态网格第 6 格改为「电池功耗」（如 `+9.4 W · 13.34 V 正在充电`）。

### 软件曲线与工程实现（本轮落地）
- 未直接刷写 EC 风扇表：本机型配置 `fan_custom_curve=false`，原生曲线表在 XRAM `0x0F00+`（超出 H2RAM 窗口且本机无 XRAM 写通道）。改为 `mmd` 内软件风扇曲线引擎：
  - 模式：`auto`（`D5 10`）、`quiet` / `balanced` / `performance` 预设曲线、自定义温度-PWM 点（`fan_set mode=curve points=[{temp_c,pwm},...]`）、手动固定 PWM `manual`（10..100%）。
  - 参数硬校验：手动 PWM ∈ `10..100`；曲线 2..16 个点，`temp_c` 在 `30..95°C` 严格递增，`pwm` 在 `10..100` 单调不减。
  - 安全兜底：曲线每 2s tick 按最新温度下发 `D6`；温度读取失败、样本超过 6s 未更新或温度 ≥88°C 时立即 `D5 10` 交还 EC；服务停止 / controller Drop 时若处于非 Auto 模式自动恢复 EC 自动。
  - 电池限充为 EC 持久状态，**服务退出时不重置电池限充**；电池写入失败自动回滚到写前快照。
  - 新增 RPC 写命令 `fan_set` / `battery_set` 与 `set` 一样纳入 `trusted_writer`（Medium+ IL）检查。
- 实机 RPC 验证（通过 `scripts/install.ps1` 部署到 `C:\Program Files\MechrevoNext\` 后）：
  - 非法参数 `fan_set pwm=5`、`battery_set lower=10` 正确拒绝且不改硬件。
  - 静音曲线在 `thermal_c≈39.1°C` 时将风扇从约 `4382/4178 RPM` 降至 `2665/2601 RPM`；切回 `auto` 后 `fan_mode` 恢复 `auto`。
  - `battery_set {enabled:true,lower:80,upper:100}` 回读 `{"enabled":true,"lower":80,"upper":100}`；关闭后恢复 `{"enabled":false,"lower":0,"upper":0}`。
- **顺手修复连接槽位泄漏 bug**：原 `read_line_bounded` 在客户端关闭连接（EOF）时返回 `Ok(None)`，而 `serve_conn` 把 `Ok(None)` 当成超时 `continue`，导致短连接关闭后线程永不退出、`active` 连接数只增不减，最终触发 `too many connections`（上限 32）。修复为区分 `ReadEvent::Line / Timeout / Eof / Stopped`，EOF 立即退出连接线程并回收 `active` 槽位；实测连续 50 个短连接 ping 全部成功（50/50）。
- **SCM 停止自动恢复验证**：手动 PWM 55%（转速降到 5615/5431 RPM）→ `Stop-Service mmd` 正常停止后，独立 PM2 探测确认转速已回升到 6039/5891 RPM（EC 自动接管），重启后 `fan_mode=auto`、电池限充仍为 `0/0/0`（未被服务重启篡改）。
- **启动自动恢复保险（防强杀残留）**：若 `mmd` 被任务管理器强杀，`Drop` 不会执行，D6 手动占空比会留在 EC 中。现已在 `FanBatteryController::new()` 启动时主动发一次 `D5 10` 交还 EC 自动，且 `Drop` / `fallback_to_auto` 的恢复均带 3 次重试。部署后日志已确认输出 `startup safety: D5 10 sent (fans handed back to EC auto)`。

## 2026-12-30 深色模式白色标题栏修复
- 原生标题栏默认由 DWM 按浅色绘制，与 Slint 深色主题不一致。
- 尝试 `no-frame: true` + 自绘 `WindowMoveArea` 标题栏时发现：Slint 1.19 的 winit 后端在 `no-frame` 下启用透明窗口（`wants_transparent`），软件渲染器（`renderer-software`）在 Windows 上会出现局部重绘透明穿孔、图标碎片残影，因此放弃 `no-frame`。
- 最终方案：保留原生窗口边框（原生 Snap、拖动、缩放、阴影全部可靠），用 `DwmSetWindowAttribute` 设置：
  - 属性 `20`（`DWMWA_USE_IMMERSIVE_DARK_MODE`）跟随 dark/light；
  - Windows 11 属性 `35`（`DWMWA_CAPTION_COLOR`）与 `34`（`DWMWA_BORDER_COLOR`）设为当前主题背景色（深色 `#161619` → COLORREF `0x00191916`；浅色 `#f5f5f7` → `0x00f7f5f5`）；
  - 属性 `36`（`DWMWA_TEXT_COLOR`）设为当前主题前景色；
  - 最后发 `SetWindowPos(..., SWP_FRAMECHANGED)` 强制立即重绘非客户区。
  - 调用时机：`apply_theme()` 与 `ui.show()` 之后（此时原生 HWND 已创建）。
- 实机验证（真实鼠标点击「深色」/「浅色」，采样截图中心像素）：
  - 深色：标题栏 RGB `(22, 22, 25)` == 页面背景 RGB `(22, 22, 25)`；
  - 浅色：标题栏 RGB `(245, 245, 247)` == 页面背景 RGB `(245, 245, 247)`。

## 2026-12-31 托盘快捷操作 / 场景自动化 / 电池健康统计 / 历史与告警

### 新增模块与 RPC

- `mm-core`：`monitor.rs`（10 分钟历史环形缓冲 300×2s、充放电 Wh 累计 `ChargeStats`、告警规则与事件 `AlertTracker`）、`automation.rs`（`SceneConfig` 校验 + 4 秒防抖 `PowerDebounce`）；`battery.rs` 增加 `BatteryHealth`（`BatteryStaticData.DesignedCapacity`、`BatteryFullChargedCapacity.FullChargedCapacity`、`BatteryCycleCount.CycleCount`）。
- `mmd`：`svc::Runtime` 取代裸 `snapshot_with_control`/`handle_request`，worker 循环 10ms tick：电池采样（900ms 节流）→ 充放电积分（30s 落盘）→ 健康度 60s 缓存 → 场景电源检查 1Hz（4s 防抖）→ 历史/告警 2s 采样（WMI 风扇 + 温度 + CPU + 功率）。
- RPC：`scene_set`（写命令，纳入 Medium+ IL 校验）、`history`（只读，返回 samples + alert_events）；`state` 新增 `battery_health`、`battery_stats`、`scene`、`automation`、`alerts`、`history_interval_s`。
- 持久化（`C:\ProgramData\MechrevoNext\`）：`scenes.json`、`battery_stats.json`、`alerts.json`（写入用 `.tmp` + rename 原子替换）。
- 测试辅助环境变量：`MMD_PORT`、`MMD_DATA_DIR`、`MMD_NO_PM2`（跳过 PMC2，避免与在跑服务并发访问）、`MMUI_DAEMON`。

### 实机验证（隔离实例，非管理员）

- 非管理员直连 `OemWmi` 会 `Impersonation failed - Access denied (0x80041003)`，属预期；隔离实例以 `MMD_PORT=47322 MMD_NO_PM2=1 MMD_DATA_DIR=%TEMP%\mmdev` 运行，WMAA 字段为 null，其余传感器均为真实数据。
- 真实 `battery_health`：`design_mwh=74978`、`full_charged_mwh=70532`、`health_pct=94.1`、`cycle_count=151`（次日复核 152）。
- `battery_stats` 正常累计（放电 0.0021 → 0.15 Wh）；`history` 每 2s 产出样本（`interval_s=2`）。
- `scene_set`：`perf_mode=3` 与 `fan_mode="manual"` 均被拒绝；合法配置写入 `scenes.json`，4 秒后 `automation` 出现 `last_applied_at` 与 `last_result="交流电源 → 风扇 自动"`；重启测试 daemon 后从 `scenes.json` 恢复并再次应用（日志 `scene applied: 交流电源 -> 风扇 自动`）。
- UI（Slint）实测截图：场景自动化卡片、电池健康/充电统计卡片（94.1% / 75.0 Wh / 70.5 Wh / 152 次）、历史图表与告警列表、固定底栏状态行均正常；旧版单页滚动使用 `ScrollView`（已由下面的四分页替代）。

### 踩坑：Slint 1.19 `ScrollView` 内容高度

- 把多个卡片直接放进 `ScrollView { VerticalLayout { ... } }` 时，`Flickable` 的 `content-height` 只按直接布局子元素的 `min-height` 推导，卡片 `Rectangle` 的 min 贡献与 `preferred-height` 不一致，导致滚不到底、末尾区块被裁掉。
- 解决办法：给内部 `VerticalLayout` 起 id，显式 `ScrollView { content-height: content_layout.preferred-height; ... }`；并用一个 `vertical-stretch: 1` 的外层 `Rectangle` 包住 `ScrollView`（`width/height: 100%`），避免 `ScrollView` 自身 `preferred-height: 100%` 把固定底栏挤出窗口。
- 调试手段：临时 `in-out property <float>` 绑定 `content_layout.preferred-height / 1px` 等，通过 debug 构建的 `on_*` 回调 `eprintln!` 输出（`#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` 只有 debug 构建带控制台）。

### 掉帧定位与四分页改造（2026-12-31）

- 旧长页在 150% DPI 下约 1376 logical px 高，超出窗口视口；软件渲染器滚动时整段视口重绘，真实拖拽滚动条只有约 15–25 FPS。
- 用独立隐藏桌面 + 独立测试二进制复测（不占用交互桌面、不抢焦点）：连续拖动 8 秒时，渲染循环在修复后的分页版本中稳定 61–62 FPS；此前同条件隐藏桌面只证到历史模型/周期更新与布局相关的抖动，因此最终同时处理场景规模与更新路径。
- `mmui` 改为「控制 / 自动化 / 状态 / 历史」四分页；Slint `if root.page == ...` 只实例化当前页，未显示页的卡片不进入每个渲染帧的 item 树。窗口 `preferred-height` 降到 700 px、`min-height` 600 px，四页在最小高度下都能直接放完，不再依赖长滚动条。
- 历史图表改为 `VecModel` 原位 `set_row_data`（仅在值变化时通知），不每 2 秒重建 120 个 Repeater 节点；轮询线程通过页状态原子变量只在历史页拉 `/history`，切到历史页立即刷新。
- 测试辅助：`MMUI_INSTANCE_MUTEX` 可覆盖单实例互斥锁；隐藏桌面基准用复制出的独立 `mmui-bench.exe`，避免与用户正在使用的 `mmui.exe` 抢占互斥锁或窗口。

### 待部署

- `C:\Program Files\MechrevoNext\` 内的 `mmd.exe`/`mmui.exe` 仍为旧版；需要管理员执行 `scripts\install.ps1` 重新安装后新功能才在真实服务上生效（服务在跑时二进制被锁，普通权限无法替换）。

## 2026-12-30 键盘背光逆向与落地（单色白光三档）

### 硬件类型与误区澄清
- 本机无 `VID_048D`（ITE8291/7001）HID 设备，内置键盘走 PS/2 `ACPI\KBC8042`；OEM 注册表 `ItemSupport` 为 `KeyboardSupport=1`、`KeyboardType=0`（`RGBKB_Type.Normal`）、`RGBLightbarSupport=0`。
- OEM `SingleColorKeyboard.cs` 里写的 EC `0x078C`（bit1 关断、bit4 使能、bits[7:5] 亮度）依赖 `\\.\ACPIDriver`，本机既无该驱动，且 `0x62/0x66` 标准 16 位 `0x80` 读在本机 EC 固件也不支持，因此 `0x078C` 路径不适用本机。
- `WMAA MFID=3 SFID=0x0B/0x0C`（`GKBT/SKBT`）读写的是 H2RAM `KBST`（偏移 `0x35`，`u16`，当前 `300` 秒），它是**键盘背光无操作自动熄灭超时秒数**，不是亮度档位（此前文档中的「键盘状态字」描述据此更正）。

### 真实通道：H2RAM `KBBL`（物理 `0xFEEC2333`）
- 从本地 BIOS 1.15 包 `isflash.bin`（偏移 `0x268E30` 起 `0x18000` 字节）提取出 IT5571 EC 固件（`02 00 70` 复位向量，`IT557x V1.09` 字符串）做 8051 反汇编：
  - DSDT `EC0` 的 `ERAM`（SystemMemory `0xFEEC2300`，长 `0x100`）中 `KBBL` 位于偏移 `0x33`（对应 EC XRAM `0x0333`），H2RAM 只读映射实机值正常。
  - EC 固件函数 `0x9F77`（由周期任务 `0xA2F2` 调用）读取 `KBBL` 并写入背光 PWM 寄存器 `XRAM[0x1802]`：
    - `KBBL=0` → PWM `0x00`（关）
    - `KBBL=1` → PWM `0x7F`（半亮 / 低亮）
    - `KBBL=2` → PWM `0xFF`（全亮 / 高亮）
  - 快捷键路径函数 `0xA56C` 执行 `KBBL = (KBBL + 1) % 3` 并调用 `0xD379` 发查询通知，对应 DSDT `_Q11`（按 `KBBL=0/1/2` 写 `WMI1.WMEN=0x20/0x21/0x22` 并 `Notify(WMI1, 0xA0)`）。因此用户按 Fn 背光快捷键后，`mmd` 每秒轮询 `KBBL` 会自动同步 UI 选中态。
  - 写 H2RAM `+0x33` 不占 `0x62/0x66` ACPI EC 命令口，不与 Windows `ACPI.sys` 冲突，也不占用 PMC2（`0x68/0x6C`）通道。

### 落地与实机验证
- 新增 `mm-core/src/kbbl.rs`：通过 `\\.\inpoutx64` 的 `IOCTL_MAP_PHYS (0x9C40201C)` 映射 `0xFEEC2300` 页，写 `KBBL` 后回读校验（10×20ms），`Drop` 时解映射并关闭句柄。
- `mmd` 新增 RPC `{"cmd":"kb_light_set","level":0|1|2}`（要求 Medium+ IL），`state` 返回 `kb_backlight` 与 `kb_backlight_ok`。`mmctl kb-light [0|1|2]` 可直接读写。
- `mmui` 在「风扇与电池」卡片新增「键盘背光」分段控件（关闭 / 低亮 / 高亮），并压缩整体纵向间距使 1440p/150% DPI 下一屏完整显示含底部状态栏。
- 实机验证：
  - 独立提权脚本写 `1 → 2 → 0` 时用户确认**键盘背光实际亮起**并恢复熄灭，回读 `[1..] / [2..] / [0..]` 全部稳定。
  - 部署到 `C:\Program Files\MechrevoNext\` 后通过 `mmctl kb-light 1/0` 经 `mmd` RPC 写入与回读一致，最终恢复 `0`（关闭）。

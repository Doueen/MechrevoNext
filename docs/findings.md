# MECHREVO 控制中心替代品（Rust）

目标：用单个轻量 Rust 程序替换 OEM「机械革命控制中心」（312 MB、常驻 ~250 MB、.NET + UWP 双栈），
做到低内存/低磁盘占用，并提供现代化前端。

## 工作区

| crate | 作用 |
|---|---|
| `crates/mm-core` | 硬件访问层：`wmi`（root\WMI `OemWMIMethod.OemWMIfun` COM 调用）、`sensors`（内存/电源/显示/CPU 使用率，无需管理员） |
| `crates/mmctl` | 命令行探针：`env` / `fans` / `mode` / `status` / `probe` |

## 当前状态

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

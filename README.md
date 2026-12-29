# MECHREVO (Rust 控制中心替代)

轻量 Rust 实现，替代 OEM「机械革命控制中心」。

## 构建

```sh
cargo build --release
./target/release/mmctl env            # 无需管理员：内存/电源/显示/CPU
./target/release/mmctl state          # 需管理员：WMAA 全部只读状态（版本/风扇/模式/键锁/turbo/kbst）
./target/release/mmctl set-mode <1|2> # 需管理员：切换性能模式（写后回读校验）
```

## 结构

- `crates/mm-core` — WMI ACPI (`OemWMIMethod.OemWMIfun`) COM 客户端 + 用户态传感器
- `crates/mmctl` — 命令行探针（只读）

平台研究与当前阻塞点见 [`docs/findings.md`](docs/findings.md)。

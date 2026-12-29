# MECHREVO (Rust 控制中心替代)

轻量 Rust 实现，替代 OEM「机械革命控制中心」。

## 构建

```sh
cargo build --release
./target/release/mmctl env       # 无需管理员：内存/电源/显示/CPU
./target/release/mmctl status    # 需管理员：+ 风扇转速/性能模式（WMI）
```

## 结构

- `crates/mm-core` — WMI ACPI (`OemWMIMethod.OemWMIfun`) COM 客户端 + 用户态传感器
- `crates/mmctl` — 命令行探针（只读）

平台研究与当前阻塞点见 [`docs/findings.md`](docs/findings.md)。

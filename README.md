# Skyward for Xiaomi Mi 4 (cancro)

基于 [Skyward](https://github.com/kirklin/skyward) 的第三方 Recovery 移植版，GPL-3.0 开源。

## 功能

- **一键扩容 System 到 3GB**：运行时读取手机真实 GPT 生成新分区表，16/32/64GB eMMC 通用；扩容前自动把原表备份到 `/data/local/tmp/gpt-before-expand.bin`
- 简体 / 繁体中文界面
- 文件传输（MTP，cancro 3.4 内核适配）
- 备份、擦除、刷入、文件管理、终端等 Recovery 常用功能

## 刷入

手机进 fastboot，执行：

```bash
fastboot flash recovery skyward-cancro.img
```

然后进 Recovery 即可使用。

## ⚠️ 关于扩容

- **扩容会清空 data 分区里的所有资料**（照片、应用、文件），操作前请备份。userdata 起点会改变，旧数据无法保留。
- 只有需要大体积 system 镜像时才扩容；原厂 1.25GB 分区装不下的镜像才需要。
- 扩容前请把手机充到 25% 以上。
- 原分区表会自动备份到 `/data/local/tmp/gpt-before-expand.bin`，需要时可手动恢复。

## 救砖

刷机有风险。万一变砖，用 MiFlash 线刷 MIUI 9 出厂包即可恢复分区表。

## 文件

- `skyward-cancro.img` — Recovery 镜像（16MB，刷入 recovery 分区）
- `crates/` — 完整源码（本仓库即为源码仓库，默认分支 `cancro-port`）

## 源码

本仓库是 Skyward 的 fork，`main` 分支保持上游原样，移植改动在 `cancro-port` 分支。按 Skyward 的标准方式编译：

```bash
cargo build --release --target armv7-linux-androideabi -p skyward
```

设备配置在 `devices/cancro.toml`。

## 许可

GPL-3.0-or-later，详见 `LICENSE`。本移植版的改动同样遵循此许可。

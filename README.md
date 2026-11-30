# Skyward for Xiaomi Mi 4 (cancro)

基于 [Skyward](https://github.com/SkywardOS/skyward) 的第三方 Recovery 移植版，GPL-3.0 开源。

## 功能

- **一键扩容 System 到 3GB**：运行时读取手机真实 GPT 生成新分区表，16/32/64GB eMMC 通用；扩容前自动把原表备份到 `/data/local/tmp/gpt-before-expand.bin`
- 刷入 LineageOS 21 等大体积 system 镜像（原厂 1.25GB / 旧扩容 1.6GB 都不够，必须 3GB）
- 简体 / 繁体中文界面
- 文件传输（MTP，cancro 3.4 内核适配）

## 刷机步骤

1. 手机进 fastboot，刷入本 Recovery：`fastboot flash recovery skyward-cancro.img`
2. 进 Recovery → **扩容 System** → 自动重启
3. 安装 LineageOS 21 原包 → 开机

## ⚠️ 重要警告

- **扩容会清空 data 分区里的所有资料**（照片、应用、文件），操作前请备份。userdata 起点会改变，旧数据无法保留。
- 不扩容直接刷 LOS 21 会报 `E1001: Failed to update system image`。
- 刷机有风险。救砖方法：MiFlash 线刷 MIUI 9 出厂包可恢复分区表。
- 扩容前请把手机充到 25% 以上。

## 文件说明

- `skyward-cancro.img` — Recovery 镜像（16MB，刷入 recovery 分区）
- `skyward-source.zip` — 完整源码（git archive 导出，不含编译产物）

## 源码

源码包 `skyward-source.zip` 解开后按 Skyward 的标准方式编译：

```bash
cargo build --release --target armv7-linux-androideabi -p skyward
```

本移植版的设备配置在 `devices/cancro.toml`，打包脚本在 `../cancro-skyward/legacy/slim_pack.py`（不在本源码包内，镜像已预编译好）。

## 许可

GPL-3.0-or-later，详见 `LICENSE`。本移植版的改动同样遵循此许可。

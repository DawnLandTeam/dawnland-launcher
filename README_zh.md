# 🌅 DLML 黎明启动器（Dawnland Launcher）

[English](README.md) | [官方网站](https://dlml.app) | [Wiki 文档中心](https://dlml.app/wiki/) | [版本下载](https://github.com/DawnLandTeam/dawnland-launcher/releases) | [Discord 社区](https://discord.gg/XCD7YDMF8E)

**DLML 黎明启动器（Dawnland Launcher）** 是一款基于 **Rust + Tauri v2 + Vue 3 + TypeScript** 打造的高性能开源《我的世界》（Minecraft）桌面启动器。告别 Electron 臃肿内存占用，原生支持 **Windows** 与 **Linux**（macOS 规划中，支持源码编译），内置**本地离线 / 云端 AI 崩溃自动诊断**、JVM 智能调优以及 CurseForge / Modrinth 整合包生态管理。

---

## ✨ 核心特性

- **⚡ Rust & Tauri v2 极速轻量**：基于 Tokio 异步并发打造，内存占用极低、秒级冷启动，并通过 Cloudflare R2 节点实现无感增量热更。
- **🤖 AI 崩溃自动诊断（本地 & 云端）**：游戏异常退出后自动捕获 `crash-reports` 与 `latest.log`，在 Rust 底层自动脱敏本地用户名路径与凭据，支持 **内置 `llama.cpp` 离线 GGUF 模型** 与 **OpenAI 兼容云端大模型** 精准定位冲突 Mod。
- **🚀 高并发下载引擎**：多线程并发拉取游戏资产与依赖库，逐文件执行 SHA-1 校验，支持断点续传与镜像下载源切换。
- **🧩 整合包生态与模组去重**：原生检索并支持拖拽安装 CurseForge（`.zip`）与 Modrinth（`.mrpack`）整合包，自动补全依赖、应用 `overrides`，并内置**重复 Mod 检测**与**模组汉化辅助**。
- **☕ 智能 Java 管理与 JVM 调优**：全盘深度扫描本地 JDK，按游戏版本一键部署便携版 Java 8 / 17 / 21，提供实例级堆内存（`-Xms` / `-Xmx`）与 G1GC 调优。
- **📦 纯净实例隔离**：每个实例独立隔离 `mods/`、`config/` 与 `saves/`，底层不可变 `assets/` 与 `libraries/` 全盘共享。
- **🔐 多账号安全与服务器大厅**：支持微软正版 OAuth 2.0 PKCE、离线模式与 Authlib-Injector（如 LittleSkin）外置登录，内置联机服务器大厅。

---

## 💻 平台支持情况

| 操作系统 | 支持状态 | 获取方式 |
| :--- | :--- | :--- |
| **Windows (x64)** | ✅ 官方原生支持 | `.exe` / `.msi` 安装包（[GitHub Releases](https://github.com/DawnLandTeam/dawnland-launcher/releases)） |
| **Linux (x86_64)** | ✅ 官方原生支持 | `.AppImage` 便携包（[Linux 运行指南](https://dlml.app/wiki/guides/linux-minecraft-guide)） |
| **macOS** | 🗓️ 规划中 | 暂可通过 [本地源码编译指南](https://dlml.app/wiki/building) 自行构建 |

---

## 📚 常用技术指南

- [Minecraft 游戏崩溃日志排查指南：用本地/云端 AI 自动定位冲突 Mod](https://dlml.app/wiki/guides/crash-ai-troubleshooting)
- [Minecraft Java 17 / Java 21 报错解决与 JVM 内存调优指南](https://dlml.app/wiki/guides/java-jvm-tuning)
- [CurseForge (.zip) 与 Modrinth (.mrpack) 整合包导入与依赖修复教程](https://dlml.app/wiki/guides/modpack-import-guide)
- [Linux 原生运行 Minecraft：依赖安装、性能调优与跨平台启动指南](https://dlml.app/wiki/guides/linux-minecraft-guide)

---

## 📦 项目架构

在线服务器大厅、版本分发及 R2 增量节点服务由配套的 **Go (Gin + GORM)** 后端提供支持。桌面端内部由 Rust 独占系统级文件 I/O、网络并发与子进程管理，Vue 3 前端作为纯表现层通过 Tauri IPC 与事件总线驱动。

---

## 🛠️ 本地开发指南

### 1. 环境准备
确保您的计算机已安装以下依赖：
- **Node.js**（推荐 v20 LTS 或以上）
- **pnpm**（`npm install -g pnpm`）
- **Rust** 及其编译环境（[rustup](https://rustup.rs/)）
- *(Windows)* C++ 编译工具链（Visual Studio Build Tools）
- *(Linux)* `libwebkit2gtk-4.1-dev`, `build-essential`, `curl`, `wget`, `file`, `libxdo-dev`, `libssl-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`

### 2. 安装依赖
```bash
pnpm install
```

### 3. 本地启动开发服务器
```bash
pnpm tauri dev
```

### 4. 生产环境构建
```bash
pnpm tauri build
```
编译产物将会生成在 `src-tauri/target/release/bundle/` 目录下。

---

## 📝 开源协议

本项目基于 **Apache License 2.0** 协议开源，欢迎提交 Issue 和 PR！

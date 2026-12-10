# 🌅 Dawnland Launcher (DLML)

[简体中文](README_zh.md) | [Official Website](https://dlml.app/en/) | [Documentation Wiki](https://dlml.app/wiki/en/) | [Releases](https://github.com/DawnLandTeam/dawnland-launcher/releases) | [Discord](https://discord.gg/XCD7YDMF8E)

**Dawnland Launcher (DLML)** is a fast, lightweight, open-source Minecraft launcher built with **Rust + Tauri v2 + Vue 3 + TypeScript**. Designed to eliminate Electron memory bloat, it brings native performance, **local & cloud AI crash diagnostics**, automated JVM tuning, and seamless CurseForge / Modrinth modpack management to **Windows** and **Linux**.

---

## ✨ Core Features

- **⚡ Rust & Tauri v2 Native Speed**: Built on Tokio async concurrency with a minimal memory footprint, rapid startup, and Cloudflare R2 incremental delta updates via Tauri Updater.
- **🤖 AI Crash Diagnostics (Local & Cloud)**: Automatically captures crash reports (`crash-reports` & `latest.log`), redacts private user paths and tokens in Rust, and pinpoints conflicting mods using either **built-in offline `llama.cpp` GGUF models** or **OpenAI-compatible cloud LLMs**.
- **🚀 High-Concurrency Download Engine**: Parallel asset & library fetching with SHA-1 checksum validation, resumable transfers, and mirror switching.
- **🧩 CurseForge & Modrinth Ecosystem**: Search, browse, and drag-and-drop install `.zip` (CurseForge) and `.mrpack` (Modrinth) modpacks with automatic dependency resolution, `overrides` handling, **duplicate mod detection**, and **mod localization helpers**.
- **☕ Smart Java & JVM Auto-Tuner**: Full-disk JDK scanning, one-click portable Java 8 / 17 / 21 deployment, and per-instance heap (`-Xms` / `-Xmx`) & G1GC tuning.
- **📦 Pure Instance Isolation**: Dedicated `mods/`, `config/`, and `saves/` folders per profile while sharing immutable `assets/` and `libraries/` globally.
- **🔐 Multi-Account Security & Server Lobby**: Native Microsoft OAuth 2.0 PKCE authentication, offline profiles, Authlib-Injector (e.g., LittleSkin) support, and an integrated multiplayer server lobby.

---

## 💻 Platform Support

| Platform | Status | Distribution |
| :--- | :--- | :--- |
| **Windows (x64)** | ✅ Supported | `.exe` / `.msi` installers ([Releases](https://github.com/DawnLandTeam/dawnland-launcher/releases)) |
| **Linux (x86_64)** | ✅ Supported | `.AppImage` ([Linux Setup Guide](https://dlml.app/wiki/en/guides/linux-minecraft-guide)) |
| **macOS** | 🗓️ Planned | Build from source via [Building Guide](https://dlml.app/wiki/en/building) |

---

## 📚 Documentation & Troubleshooting Guides

- [AI Crash Log Guide: Find Conflicting Mods with Local & Cloud AI](https://dlml.app/wiki/en/guides/crash-ai-troubleshooting)
- [Fixing Minecraft Java 17 / 21 Errors & Tuning JVM Memory](https://dlml.app/wiki/en/guides/java-jvm-tuning)
- [CurseForge (.zip) & Modrinth (.mrpack) Import and Dependency Guide](https://dlml.app/wiki/en/guides/modpack-import-guide)
- [Running Minecraft Natively on Linux: Dependencies & Performance Tips](https://dlml.app/wiki/en/guides/linux-minecraft-guide)

---

## 📦 Project Architecture

Some online features (server discovery lobby, version feeds, and R2 delta update distribution) operate with a companion backend service written in **Go (Gin + GORM)**. Inside the desktop app, Rust owns all filesystem, network, and process operations, while Vue 3 acts purely as a typed presentation layer over Tauri IPC events.

---

## 🛠️ Local Development Guide

### 1. Environment Preparation
Make sure your machine has the following dependencies installed:
- **Node.js** (v20 LTS or above recommended)
- **pnpm** (`npm install -g pnpm`)
- **Rust** stable toolchain ([rustup](https://rustup.rs/))
- *(Windows)* C++ compilation toolchain (Visual Studio Build Tools)
- *(Linux)* `libwebkit2gtk-4.1-dev`, `build-essential`, `curl`, `wget`, `file`, `libxdo-dev`, `libssl-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`

### 2. Install Dependencies
```bash
pnpm install
```

### 3. Start Local Development Server
```bash
pnpm tauri dev
```

### 4. Production Build
```bash
pnpm tauri build
```
Compiled artifacts are generated in `src-tauri/target/release/bundle/`.

---

## 📝 License

This project is open-sourced under the **Apache License 2.0**. Issues and PRs are welcome!

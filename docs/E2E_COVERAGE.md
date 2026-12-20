# Dawnland Launcher E2E 测试覆盖率报告

> 最近验证时间：2026-12-20  
> 测试执行模式：Playwright + WebView2 CDP（单 Worker 沙盒隔离 + 本地 Loopback Mock Server + `#[cfg(feature = "e2e")]` 最小化隔离钩子）  
> 实测结果：**15 / 15 套件、55 / 55 测试用例全部通过（耗时 1m 48s）**

---

## 1. 总览指标

| 指标 | 已覆盖 / 总数 | 覆盖率 | 目标 | 状态 |
| :--- | :---: | :---: | :---: | :---: |
| **核心功能点回测矩阵（Feature Matrix）** | **70 / 75** | **93.3%** | ≥ 90% | ✅ 达标 |
| **可测 Tauri IPC 命令触达率（剔除 41 个显式豁免命令）** | **155 / 166** | **93.4%** | ≥ 90% | ✅ 达标 |
| **全量 Tauri IPC 命令触达率（不含 dev-only `greet`）** | 155 / 207 | 74.9% | 参考口径 | ℹ️ 已透明列明 |
| **E2E 套件与用例通过率** | **55 / 55** | **100%** | 100% | ✅ 全绿 |
| **合理豁免项占比（Feature 口径）** | 5 / 75 | 6.7% | ≤ 10% | ✅ 达标 |

---

## 2. E2E 测试架构与沙盒隔离机制

为在不污染宿主机环境、且不破坏非 E2E 生产代码的前提下实现高确定性端到端验证，E2E 基础设施包含以下机制：

1. **WebView2 CDP 远程调试与独立沙盒**（[e2e/fixtures.ts](../e2e/fixtures.ts)）：
   - 每次运行将 `src-tauri/target/release/DLML.exe` 复制至 `e2e/.temp/worker-0/`，并注入独立的 `WEBVIEW2_USER_DATA_FOLDER` 与 `--remote-debugging-port`。
   - 受 Tauri `single-instance` 插件约束，`playwright.config.ts` 固定 `workers: 1`，并设置 `actionTimeout: 30_000` 防止定位器失效导致长时间挂死。
2. **最小化 `#[cfg(feature = "e2e")]` 隔离钩子**（非 `e2e` feature 下零行为变化）：
   - [src-tauri/src/lib.rs](../src-tauri/src/lib.rs)：在 `feature = "e2e"` 下跳过 `register_deep_link()`，避免 E2E 覆盖宿主机 Windows 注册表 `HKCU\Software\Classes\dlml`。
   - [src-tauri/src/core/background.rs](../src-tauri/src/core/background.rs)：`get_background_storage_root()` 优先读取 `DAWNLAND_E2E_APP_DATA_DIR`，同时隔离背景图与存储清理中心扫描根目录（`storage.rs::resolve_storage_roots` 复用此函数），不触碰宿主机 `%APPDATA%`。
   - [src-tauri/src/core/backend.rs](../src-tauri/src/core/backend.rs)：在 `#[cfg(any(debug_assertions, feature = "e2e"))]` 下支持运行时环境变量 `VITE_WEB_BACKEND_URL`，使 `--features e2e` Release 包可指向本地 Mock Server。
   - [src-tauri/src/core/manager.rs](../src-tauri/src/core/manager.rs)（`download_mod_file_task`）与 [src-tauri/src/downloader/download.rs](../src-tauri/src/downloader/download.rs)（`download_file_core`）：支持 `DAWNLAND_E2E_MODRINTH_CDN_BASE` 将 `https://cdn.modrinth.com/...` 重定向至本地 Mock CDN，规避弱网/代理超时。
3. **本地确定性 Loopback Mock Backend**（[e2e/fixtures/mock-backend.ts](../e2e/fixtures/mock-backend.ts)）：
   - 监听 `127.0.0.1:0` 随机空闲端口，完整模拟：
     - Go Web 后端：`/api/client-config`、`/api/launcher/announcement`、`/api/launcher/update/:os/:version`（默认 `204`，支持动态注入更新载荷）、`/api/servers`（含筛选/详情/推荐/整合包下载）、`/api/translations/meta` & `/snapshot`。
     - Authlib-Injector (Yggdrasil)：`/yggdrasil`、`/authserver/authenticate`、`/validate`、`/refresh`、`/sessionserver/...`。
     - OpenAI 兼容远程 AI：`/ai/v1/models`、`/ai/v1/chat/completions`（支持 SSE 流式与非流式响应）。
     - Modrinth CDN Mock：`/modrinth-cdn/...` 按文件名动态生成合法最小 `.jar`（含 `fabric.mod.json` 与 `META-INF/neoforge.mods.toml`）或 `.zip` 资源包。
4. **纯 Node 合法测试资产生成器**（[e2e/fixtures/mock-assets.ts](../e2e/fixtures/mock-assets.ts)）：
   - 提供可运行的 Mock Game JAR、缺失依赖测试 Mod JAR、合法 RGBA PNG、资源包 ZIP、光影包 ZIP、数据包 ZIP、世界目录、`.mrpack` 整合包、Fabric Mod JAR。

---

## 3. 分模块功能回测矩阵（Feature Matrix）

### 3.1 全局壳层与主页（8 / 8）

| 功能点 | 状态 | 对应 Spec / 用例 | 验证方式 |
| :--- | :---: | :--- | :--- |
| 应用启动、侧边栏导航与路由切换 | ✅ | `01-account.spec.ts` / `08-shell-home-and-centers.spec.ts` | UI |
| 标题栏公告中心（拉取、展示、刷新、已读持久化） | ✅ | `08` Test 1 | UI + IPC + Mock Backend |
| 标题栏通知中心（打开/关闭） | ✅ | `08` Test 2 | UI |
| 深色 / 浅色主题切换与状态复原 | ✅ | `08` Test 2 | UI (`html.dark`) |
| 主页实例/账号联动、后端健康地址与系统信息 | ✅ | `08` Test 3 | UI + IPC |
| 任务中心抽屉与任务历史列表 | ✅ | `08` Test 4 | UI + IPC |
| DOM 拖放 `authlib-injector:` URI 自动添加外置服务器 | ✅ | `08` Test 5 | DragEvent + IPC |
| 统计数据查询（全局与实例级） | ✅ | `08` Test 3 / `11` Test 1 | UI + IPC |

### 3.2 账号与认证（6 / 7）

| 功能点 | 状态 | 对应 Spec / 用例 | 验证方式 |
| :--- | :---: | :--- | :--- |
| 添加离线账号、查看账号详情弹窗、删除离线账号 | ✅ | `01-account.spec.ts` | UI |
| 多离线账号切换与列表删除刷新 | ✅ | `09` Test 1 | UI + IPC |
| 添加 Authlib-Injector 外置服务器与元数据拉取 | ✅ | `09` Test 2 | IPC + Mock Yggdrasil |
| Authlib-Injector 用户登录、保存角色与详情弹窗展示 | ✅ | `09` Test 2 | UI + IPC + Mock Yggdrasil |
| 删除 Authlib 账号与移除外置服务器 | ✅ | `09` Test 2 | IPC |
| 账号列表持久化读取 | ✅ | `09` Test 1–2 | IPC |
| 真实微软 OAuth 浏览器登录与在线皮肤上传 | ⏭️ 豁免 | — | 需真实微软账号与浏览器交互 |

### 3.3 实例管理与本地资源（14 / 15）

| 功能点 | 状态 | 对应 Spec / 用例 | 验证方式 |
| :--- | :---: | :--- | :--- |
| 扫描已安装实例并展示列表 | ✅ | `03` / `04` / `05` / `06` / `07` / `10` | UI + 磁盘造数 |
| 实例重命名弹窗（磁盘目录与配置同步变更） | ✅ | `10` Test 1 | UI + 磁盘断言 |
| 实例数据检查（`check_instance_data`） | ✅ | `10` Test 1 | IPC |
| 实例删除（UI 与磁盘彻底移除） | ✅ | `10` Test 4 | IPC + UI 断言 |
| 本地模组搜索、启用/禁用切换、删除 | ✅ | `03` Test 5 | UI + 磁盘断言 |
| 重复模组冲突检测（`check_duplicate_mods`） | ✅ | `10` Test 3 | IPC |
| 按名称禁用模组（`disable_mod_by_name`） | ✅ | `10` Test 3 | IPC |
| 本地模组导入（`import_local_mod_to_instance`） | ✅ | `10` Test 3 | IPC + 磁盘断言 |
| 拖放安装识别与批量导入管线（`inspect_dropped_files` / `import_dropped_files_to_instance`） | ✅ | `10` Test 3 | IPC + 磁盘断言 |
| 本地资源包列表与删除 | ✅ | `10` Test 2 | UI + IPC |
| 本地光影包列表与删除 | ✅ | `10` Test 2 | UI + IPC |
| 本地存档/世界列表与删除 | ✅ | `10` Test 2 | UI + IPC |
| 本地数据包目录查询、列表与删除 | ✅ | `10` Test 2 | IPC |
| 全局自定义资源获取/应用到实例/删除与 Mod 映射读取 | ✅ | `10` Test 3 | IPC + 磁盘断言 |
| 在资源管理器中打开实例/子目录弹窗 | ⏭️ 豁免 | — | 依赖 Win32 Explorer 外部窗口 |

### 3.4 实例设置、加载器、预设与整合包（14 / 14）

| 功能点 | 状态 | 对应 Spec / 用例 | 验证方式 |
| :--- | :---: | :--- | :--- |
| 实例设置读取/保存持久化（分辨率、JVM 参数） | ✅ | `11` Test 1 | UI + IPC |
| 前置依赖检查开关持久化 | ✅ | `11` Test 1 | IPC |
| JVM 调优预览（`get_jvm_tuning_preview`） | ✅ | `11` Test 1 | IPC |
| 全局游戏默认配置读写与实例配置设为全局 | ✅ | `11` Test 1 | IPC |
| 纯原版实例警告横幅与安装 Fabric 加载器 | ✅ | `05` Test 2–3 | UI + 真实下载任务 |
| 加载器版本切换（降级/升级徽章提示） | ✅ | `05` Test 4 | UI |
| 卸载加载器回退原版并禁用所有模组（`.disable`） | ✅ | `05` Test 5 | UI + 磁盘断言 |
| 新建实例向导参数校验与加载器冲突矩阵（OptiFine 冲突） | ✅ | `05` Test 6 | UI |
| 从 Modrinth 搜索并添加 Mod 到预设 | ✅ | `04` Test 3 | UI + Modrinth API |
| 通过 `InstancePresetModal` 应用预设并安装 | ✅ | `04` Test 4–5 | UI + Mock CDN |
| 图形化编辑预设（移除条目并验证空态持久化） | ✅ | `04` Test 6 | UI |
| 整合包更新标签页与降级风险提示弹窗（取消） | ✅ | `06` Test 2–3 | UI |
| 整合包导出弹窗（Modrinth/CurseForge）与真实 `.mrpack` 导出 | ✅ | `06` Test 4 / `11` Test 2 | UI + IPC + 磁盘断言 |
| 本地 `.mrpack` 名称与元数据解析 | ✅ | `11` Test 3 | IPC |

### 3.5 启动与崩溃捕获（4 / 5）

| 功能点 | 状态 | 对应 Spec / 用例 | 验证方式 |
| :--- | :---: | :--- | :--- |
| 启动前置依赖缺失警告弹窗 | ✅ | `07` Test 2 | UI + Mock Mod JAR |
| 真实拉起 JVM 进程、游戏输出日志窗口与强制停止 | ✅ | `07` Test 3 | UI + 子进程生命周期 |
| 非零退出码崩溃捕获与 `CrashReportModal` 弹窗 | ✅ | `07` Test 4 | UI |
| 崩溃历史记录自动落库、展开与预览 | ✅ | `07` Test 4 | UI + SQLite |
| 真实完整 Minecraft 3D 客户端渲染进游戏 | ⏭️ 豁免 | — | 需数百 MB 原版资源与 GPU 窗口 |

### 3.6 下载中心与服务器大厅（7 / 8）

| 功能点 | 状态 | 对应 Spec / 用例 | 验证方式 |
| :--- | :---: | :--- | :--- |
| 下载中心全部 7 个标签页切换 | ✅ | `13` Test 2 | UI |
| Modrinth 独立模组安装（JEI）与带前置依赖安装（AppleSkin + Fabric API） | ✅ | `03` Test 2–4 | UI + Mock CDN |
| Modrinth 资源包搜索与安装（Bare Bones） | ✅ | `04` Test 2 | UI + Mock CDN |
| Modrinth 版本/加载器/全类型分类与检索 IPC（Modpack/Shader/Datapack） | ✅ | `13` Test 2 | IPC |
| Mojang 原版版本、Fabric/Forge/NeoForge 加载器元数据查询 | ✅ | `13` Test 2 / `05` | IPC |
| 服务器大厅列表、推荐、筛选、详情弹窗与 Ping 容错 | ✅ | `13` Test 1 | UI + IPC + Mock Backend |
| 实例绑定服务器与服务器整合包文件下载 | ✅ | `13` Test 1 | IPC + Mock Backend |
| CurseForge 线上 API 检索与下载 | ⏭️ 豁免 | — | 需线上配置 `CURSE_API_KEY` |

### 3.7 截图管理与外观背景（6 / 6）

| 功能点 | 状态 | 对应 Spec / 用例 | 验证方式 |
| :--- | :---: | :--- | :--- |
| 全局截图中心列表、缩略图生成与刷新 | ✅ | `12` Test 1 | UI + IPC + 磁盘断言 |
| 收藏切换与“仅看收藏”过滤 | ✅ | `12` Test 2 | UI + IPC |
| Lightbox 大图预览与键盘切换/关闭 | ✅ | `12` Test 2 | UI |
| 截图重命名与复制到剪贴板 | ✅ | `12` Test 2 | IPC + 磁盘断言 |
| 设为启动器背景（隔离 `appDataDir`）、模糊度/不透明度/填充调节与重置 | ✅ | `12` Test 3 | UI + IPC + 隔离目录断言 |
| 实例内截图标签页与批量删除（磁盘文件移除） | ✅ | `12` Test 4 | UI + IPC + 磁盘断言 |

### 3.8 设置中心（通用 / Java / 存储清理 / 日志 / 关于更新）（6 / 7）

| 功能点 | 状态 | 对应 Spec / 用例 | 验证方式 |
| :--- | :---: | :--- | :--- |
| 通用设置（语言切换 `zh-CN` ↔ `en`、内存滑块、高级设置折叠面板） | ✅ | `02` Test 1 / `14` Test 1 | UI + IPC |
| 关于页与更新检查（模拟弹出 `UpdaterModal` 含版本与日志并关闭） | ✅ | `02` Test 2 | UI + Mock Backend |
| Java 管理（本地扫描、推荐版本、下载路径读写还原、缓存清理、手动增删） | ✅ | `14` Test 2 | UI + IPC |
| 存储与清理中心（全景扫描、分层清理、数据库压缩、单项删除、旧缓存清理） | ✅ | `14` Test 3 | UI + IPC + 磁盘断言 |
| 统一日志中心（最近日志、级别动态切换、前端批量上报、读取与诊断导出 ZIP） | ✅ | `14` Test 4 | UI + IPC + 磁盘断言 |
| 设置保存/读取回环校验 | ✅ | `14` Test 1 | IPC |
| 真实二进制自更新覆盖与重启 | ⏭️ 豁免 | — | 会替换测试中的可执行文件并中断进程 |

### 3.9 实验性功能（翻译自动重命名 & AI 崩溃分析）（5 / 5）

| 功能点 | 状态 | 对应 Spec / 用例 | 验证方式 |
| :--- | :---: | :--- | :--- |
| 实验性门控默认关闭且隐藏内嵌 LLM 选项 | ✅ | `15` Test 1 | UI |
| 翻译库统计、从后端同步翻译、候选搜索与自定义译名 | ✅ | `15` Test 2 | IPC + Mock Backend |
| 重命名模板预览、实例翻译解析与批量重命名预览/应用 | ✅ | `15` Test 2 | IPC |
| 远程 AI 模型列表拉取与 SSE 流式崩溃诊断 | ✅ | `15` Test 3 | IPC + Mock OpenAI |
| 崩溃历史 CRUD（保存/查询/单条删除/清空） | ✅ | `15` Test 3 | IPC |

---

## 4. Tauri IPC 命令覆盖明细（207 个注册命令，不含 dev-only `greet`）

- **直接命名于 `e2e/*.spec.ts`**：**128 个**
- **经 E2E UI 链路实际触发（未直接出现在 spec 字符串中）**：**27 个**
  - 账号：`add_offline_account`
  - 启动与状态：`launch_instance`, `is_instance_running`
  - 实例与加载器：`get_instance_loader_info`, `install_instance_loader`, `switch_instance_loader_version`, `uninstall_instance_loader`, `get_instance_details`, `rename_instance`, `get_forge_loaders`/`get_neoforge_loaders`（已在 `13` 直接覆盖）
  - 模组与预设：`get_installed_mods`, `toggle_mod_status`, `delete_local_mod`, `get_asset_presets`, `resolve_preset_for_instance`, `download_resolved_preset`, `add_mod_to_preset`, `get_preset_details`, `update_preset`, `enrich_online_projects`
  - Modrinth：`search_modrinth`, `search_modrinth_resourcepacks`, `get_modrinth_mod_files`, `get_modrinth_mod_details`, `get_modrinth_mod_versions`
  - 其他：`check_launcher_update`, `task_create`, `app_track_event`
- **已覆盖总计**：**155 / 207（74.9% 全量口径）**
- **剔除 41 个显式豁免命令后**：**155 / 166（93.4% 可测口径）**

### 4.1 显式豁免的 41 个 IPC 命令

1. **CurseForge 线上 API Key 依赖（17 个）**：
   `set_curseforge_api_key`, `get_curseforge_game_versions`, `get_curseforge_loaders`, `search_curseforge`, `search_curseforge_resourcepacks`, `search_curseforge_modpacks`, `get_curseforge_modpack_versions`, `get_cf_mod_files`, `get_cf_mod_details`, `get_curseforge_categories`, `get_curseforge_resourcepack_categories`, `get_curseforge_shaderpack_categories`, `search_curseforge_shaderpacks`, `get_curseforge_world_categories`, `search_curseforge_worlds`, `get_curseforge_datapack_categories`, `search_curseforge_datapacks`
2. **真实微软 OAuth 登录与在线皮肤（6 个）**：
   `start_microsoft_login`, `poll_microsoft_token`, `refresh_microsoft_token`, `login_microsoft_oauth`, `fetch_account_textures`, `upload_microsoft_skin`
3. **Win32 原生文件对话框 / Explorer 外部窗口（8 个）**：
   `open_instance_folder`, `open_instance_subfolder`, `open_custom_asset_folder`, `pick_and_set_launcher_background`, `reveal_screenshot`, `export_screenshots`, `open_log_directory`, `open_storage_path`
4. **真实二进制自更新与大体积外部安装下载（10 个）**：
   `update_launcher`, `download_java`, `download_model`, `download_engine`, `install_vanilla_version`, `install_fabric_instance`, `install_forge_instance`, `install_modpack`, `download_and_install_online_modpack`, `install_server_modpack`

### 4.2 剩余未覆盖的非豁免边缘命令（11 个，占比 6.6%）

`resolve_manual_match`, `batch_download`, `proxy_image_base64`, `install_mod_to_instance`, `download_mod_to_directory`, `scan_full_disk`, `cancel_task`, `force_cancel_task`, `clear_task_history`, `delete_task`, `retry_task`

---

## 5. 本地与 CI 运行指南

```powershell
# 1. 编译启用 E2E 隔离与 DevTools 的 Release 包
pnpm run build:e2e

# 2. 运行全量 15 个 E2E 套件（单 Worker，约 1m 48s）
pnpm run test:e2e -- --reporter=list

# 3. 交互式 UI 调试模式
pnpm run e2e

# 4. 单独运行某个套件
pnpm exec playwright test e2e/14-settings-storage-java-logs.spec.ts --reporter=list
```

- **宿主机零污染保证**：`DAWNLAND_E2E_APP_DATA_DIR`、`register_deep_link` 屏蔽以及 `e2e/.temp/worker-0` 沙盒确保 E2E 运行绝不修改真实 `%APPDATA%` 或注册表。

### 5.1 GitHub Actions 自动化门禁（仅限 `main` 分支 PR）

- **Workflow 文件**：[`.github/workflows/e2e.yml`](../.github/workflows/e2e.yml)（Check 名称：`E2E Tests (Windows)`）。
- **触发范围**：
  - 自动触发：仅在目标分支为 `main` 的 PR（例如 `dev` → `main` 正式发版 PR）上自动运行；指向 `dev` 的普通 PR **不会**自动运行或被 E2E 门禁拦截。
  - 手动触发：支持 `workflow_dispatch`。
  - 并发控制：同一 PR 的新提交会自动取消旧的运行（`cancel-in-progress: true`）。
- **Runner**：绑定 `['self-hosted', 'Windows']`。
- **纯文档 PR 快速放行**：若变更文件全部匹配 `*.md`、`docs/**`、`LICENSE`、`.editorconfig`，会跳过构建与测试并直接输出绿色通过状态与说明摘要，避免阻塞必需检查。
- **按需触发（ChatOps）**：在任意 PR 下由仓库成员评论 `/e2e-test` 可触发 [`.github/workflows/e2e-chatops.yml`](../.github/workflows/e2e-chatops.yml)，并复用同一套报告生成、Checks 展示与 Artifact 上传流程。

### 5.2 GitHub 原生报告查看位置

每次 CI 运行完成后（无论成功或失败），无需配置 GitHub Pages，即可在 GitHub 页面直接查看以下 4 类报告：

1. **Job Summary**：Actions Run 页面底部的摘要页，展示通过/失败/Flaky/跳过统计、15 个套件明细表、失败错误详情折叠块（`<details>`）与覆盖率引用。
2. **PR Checks 交互报告**：通过 `dorny/test-reporter@v1` 解析 `test-results/e2e-junit.xml`，在 PR 的 **Checks** 标签页生成 `E2E Test Report (Playwright)`。
3. **单一汇总 PR Comment**：使用标记 `<!-- dawnland-e2e-report -->` 原地创建/更新唯一一条评论（避免多次 push 刷屏），内含汇总表与直达 Run/Summary/Checks 的链接。Fork PR 若令牌只读会自动忽略评论报错（`continue-on-error: true`）。
4. **可下载 Artifact（保留 14 天）**：Artifact 名称为 `e2e-report-pr-<pr_number>`（手动触发为 `e2e-report-pr-<run_id>`），包含：
   - `playwright-report/`（交互式 HTML 报告）
   - `test-results/`（失败截图、Retry Trace、`e2e-results.json`、`e2e-junit.xml`、`e2e-summary.md`、`e2e-pr-comment.md`）
   - `e2e/tauri-worker-*-last.log`（后端 Tauri 启动/运行日志）

### 5.3 合并后启用 `main` 专属 Ruleset

请勿修改现有的 `Quality Gate` Ruleset（ID `28369386`，同时作用于 `main` 与 `dev`），避免误拦 `dev` 分支 PR。待本改动合入 `main` 且 `E2E Tests (Windows)` 首次运行产生 Check 上下文后，可按以下任一方式新增**仅作用于 `main`** 的 Ruleset：

**方式一：GitHub CLI（`gh api`）**

```powershell
$payload = @'
{
  "name": "Main Release E2E Gate",
  "target": "branch",
  "enforcement": "active",
  "conditions": {
    "ref_name": {
      "include": ["refs/heads/main"],
      "exclude": []
    }
  },
  "rules": [
    {
      "type": "required_status_checks",
      "parameters": {
        "strict_required_status_checks_policy": false,
        "do_not_enforce_on_create": false,
        "required_status_checks": [
          {
            "context": "E2E Tests (Windows)",
            "integration_id": 15368
          }
        ]
      }
    }
  ]
}
'@
$payload | gh api --method POST /repos/DawnLandTeam/dawnland-launcher/rulesets --input -
```

**方式二：GitHub 网页 UI**

1. 打开 `DawnLandTeam/dawnland-launcher` → **Settings** → **Rules** → **Rulesets** → **New ruleset** → **New branch ruleset**。
2. Ruleset Name 填写 `Main Release E2E Gate`，Enforcement status 选择 **Active**。
3. **Target branches** 添加 `main`（不要添加 `dev`）。
4. 勾选 **Require status checks to pass**，搜索并添加 `E2E Tests (Windows)`（来源：GitHub Actions），保存。

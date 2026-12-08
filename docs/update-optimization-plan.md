# Glosyn 下载更新优化方案（P0 + P1 + P2 已落地）

## 目标

保持 Glosyn 轻量原生定位（不引入重型更新框架或新增第三方依赖，直接复用已存在的 `flate2` 与 `ring`），系统性优化「检查 → 选源 → 下载 → 校验 → 提权/重启安装」全链路的下载速度、弱网成功率、内存占用与交互体验。

## 已落地改动

### P0：防卡死、可取消与清晰进度体验
1. **官方 `asset.size` 预校验与兜底展示**（`src/updater.rs`）
   - `ReleaseInfo` 解析 GitHub Release asset 自带的 `size`。
   - 镜像返回 `Content-Length` 与官方 `asset_size` 不符时在 0 字节阶段快速失败切源；镜像未返回 `Content-Length`（chunked）时回退显示官方大小，未知总大小时显示「已下载 X（总大小未知）」，彻底消除 `/ 0 KiB`。
2. **低速熔断、错误摘要与代理识别修正**（`src/updater.rs`、`src/platform.rs`）
   - 收紧连接/读超时（5s / 10s），增加滑动窗口低速熔断（宽限 6s 后连续 6s 平均速率低于 `32 KiB/s` 自动切源）。
   - 汇总各候选源的失败原因，避免仅暴露最后一个源的报错。
   - 新增 `platform::has_system_or_env_proxy()`，修复配置 `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` 环境变量时 `auto` 模式误判无代理的问题。
   - 会话内记忆最近一次校验通过的下载源，下次优先复用。
3. **下载可取消、阶段化进度与状态修正**（`src/app.rs`、`src/ui/settings.rs`、`src/ui/bubble.rs`）
   - `GlosynApp` 持有下载任务 `AbortHandle` 与递增 `download_seq`，关于页与主浮窗均支持随时「取消下载」并隔离旧任务延迟事件。
   - 细分 `FetchingChecksums` / `Connecting` / `Downloading` / `Verifying` 四阶段，按 `B / KiB / MiB`、百分比、实时速率和slim进度条展示。
   - 后台自动检查失败后保留简短错误信息在「关于」页，可点击「检查更新」重试；失败且已有版本信息时托盘/关于页直接提供「重试下载」；定时检查不再覆盖 `ReadyToRestart` 暂存态。
   - 明确「关于」页自动更新说明，区分自动检查、后台下载、隐藏自动重启与需要 UAC 提权时的手动重启提示。

### P1：体积减半、首包竞速、流式落盘与弱网续传
1. **优先下载 Deflate ZIP 压缩包**（`.github/workflows/release.yml`、`src/updater.rs`）
   - 发布产物同时上传 `Glosyn-<tag>-windows-x64.zip` 与原有 `glosyn.exe`（完全兼容旧版客户端），`SHA256SUMS.txt` 同时列出两者校验值。
   - 新版客户端优先选择 `.zip`（实测 `glosyn.exe` 从 `20.43 MiB` 压至 `8.86 MiB`，下载流量减少 **56.6%**），复用内置零 `unsafe` ZIP 解压与双层校验。
2. **首包竞速（Hedged Mirror Selection）**（`src/updater.rs`）
   - 分批错峰（`800ms`）对前 3 个候选源并发探活，最先返回 `200 OK`、通过体积检查与 `PK`/`MZ` 魔数校验的源胜出并立即中止其余连接；被中止的未测源在胜出源后续失败时仍可回补重试。
3. **流式落盘 + 边下边算 SHA-256 + 清理残留文件**（`src/updater.rs`）
   - 下载流直接写入 `data_dir/updates/` 临时文件并增量更新 `Sha256`，裸 `.exe` 下载和安装均支持文件到文件流式校验，显著降低峰值内存。
   - `cleanup_old_binary()` 启动时顺带清理 `data_dir/updates/` 下异常退出残留的孤立临时文件。
4. **同源 `Range` 断流续传**（`src/updater.rs`）
   - 已下载超过阈值后发生网络抖动或提前截断时，对同源发起 `Range: bytes=<offset>-`（携带 `If-Range`）短重试最多 2 次，严格校验 `206 Partial Content` 与 `Content-Range` 后追加写入并继续计算 SHA-256。

### P2：提权校验加固与离线 Ed25519 清单验签
1. **提权助手网络加固**（`src/updater/handoff.rs`）
   - 补齐 `Accept: application/vnd.github+json` 请求头，并增加瞬态失败重试，减少 UAC 确认后因网络抖动导致的失败。
2. **离线 Ed25519 签名清单验签**（`src/updater/signature.rs`、`src/updater.rs`、`src/updater/handoff.rs`、`scripts/sign-release.ps1`）
   - 复用 `Cargo.lock` 中已有的 `ring`（无新增 crate），验证 `SHA256SUMS.txt` + `SHA256SUMS.txt.sig` 的 Ed25519 签名，并强制校验清单内 `# glosyn-release: <tag>` 与目标版本一致以防重放降级。
   - 当构建时注入 `GLOSYN_UPDATE_PUBLIC_KEY`（64 位十六进制 Ed25519 公钥）：
     - 在纯无代理且直连 GitHub 失败的环境中，仍可通过镜像拉取签名清单离线完成安全验签；
     - 提权安装时通过只读共享内存将签名清单交给提权助手本地验签，无需在 UAC 后再次联网访问 GitHub。

## 启用离线签名发布（维护者一次性配置）

1. 本机生成 Ed25519 密钥对（私钥切勿提交到仓库）：
   ```pwsh
   ./scripts/sign-release.ps1 -GenerateKey ./glosyn-release-signing.pem
   ```
2. 将生成的私钥文件内容配置到 GitHub 仓库的 Actions Secret：`GLOSYN_RELEASE_SIGNING_KEY`。
3. 触发 Release 工作流后，CI 会自动导出公钥注入 `GLOSYN_UPDATE_PUBLIC_KEY` 编入二进制，并对 `SHA256SUMS.txt` 生成 `SHA256SUMS.txt.sig` 随 Release 发布。未配置该 Secret 时，工作流自动退回原有 GitHub 在线校验路径，零破坏。

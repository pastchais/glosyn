# Glosyn 下载更新优化方案（P0 + P1 + P2 已落地）

## 目标

保持 Glosyn 轻量原生定位（不引入重型更新框架或新增第三方依赖，直接复用已存在的 `flate2` 与 `ring`），系统性优化「检查 → 选源 → 下载 → 校验 → 提权/重启安装」全链路的下载速度、弱网成功率、内存占用与交互体验。

## 已落地改动

### P0：防卡死、可取消与清晰进度体验
1. **官方 `asset.size` 预校验与兜底展示**（`src/updater.rs`）
   - `ReleaseInfo` 解析 GitHub Release asset 自带的 `size`。
   - 镜像返回 `Content-Length` 与官方 `asset_size` 不符时在 0 字节阶段快速失败切源；镜像未返回 `Content-Length`（chunked）时回退显示官方大小，未知总大小时显示「已下载 X（总大小未知）」，彻底消除 `/ 0 KiB`。
2. **低速熔断、错误摘要与代理识别修正**（`src/updater.rs`、`src/platform.rs`）
   - 下载连接与读取超时分别为 8 秒、15 秒，总时限 300 秒。宽限 8 秒后，连续两个 8 秒窗口的均速低于 `16 KiB/s` 时停止当前流并尝试恢复。
   - 汇总各候选源的失败原因，避免仅暴露最后一个源的报错。
   - 新增 `platform::has_system_or_env_proxy()`，修复配置 `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` 环境变量时 `auto` 模式误判无代理的问题。
   - 会话内记忆最近一次校验通过的下载源，下次优先复用。
3. **下载可取消、阶段化进度与状态修正**（`src/app.rs`、`src/ui/settings.rs`、`src/ui/bubble.rs`）
   - `src/updater/session.rs` 统一管理检查时钟、取消通道、任务序号和已校验的暂存包。双进程模式由常驻端持有，界面重建时只同步状态；单进程模式由应用持有。取消后不再接受旧任务的进度或完成事件。
   - 检查时间、失败次数和预览版选择写入 `updates/check.json`，不从该记录恢复下载地址或安装权限。自动检查间隔 12 小时，前两次失败分别在 2 分钟、10 分钟后重试。默认手动检查；仅提醒不自动下载。
   - 细分 `FetchingChecksums` / `Connecting` / `Downloading` / `Verifying` 四阶段，按 `B / KiB / MiB`、百分比、实时速率和slim进度条展示。
   - 后台自动检查失败后保留简短错误信息在「关于」页，可点击「检查更新」重试；失败且已有版本信息时托盘/关于页直接提供「重试下载」；定时检查不再覆盖 `ReadyToRestart` 暂存态。
   - 隐藏窗口、截图、下载完成和回收界面都不会安装。选择「后台下载，退出时安装」后，明确退出才会安装已就绪的版本，安装后保持退出。需要 UAC 时必须手动选择「重启更新」。
   - 「本次仅本机」暂停检查、下载和安装，包括重试和退出安装。即使已有暂存包，管理员助手也可能需要联网核验，因此先结束仅本机，再主动安装；不会自动重放被拦截的安装请求。完整退出后需重新下载。
   - 退出或重启前检查贴图、编辑中的文本、设置草稿、对话框和进行中的工作，等待历史写入确认。显式重启由旧常驻端或单进程应用发起，新版取得单实例锁、加载配置、创建托盘与菜单宿主、注册所有已启用的全局快捷键并完成请求的首窗握手后才确认。关闭或未设置的快捷键不参与检查。提前退出或 30 秒未就绪时，核对新旧程序摘要并尝试恢复。

### P1：体积减半、首包竞速、流式落盘与弱网续传
1. **优先下载 Deflate ZIP 压缩包**（`.github/workflows/release.yml`、`src/updater.rs`）
   - 发布产物同时上传 `Glosyn-<tag>-windows-x64.zip` 与原有 `glosyn.exe`（完全兼容旧版客户端），`SHA256SUMS.txt` 同时列出两者校验值。
   - 新版客户端优先选择 `.zip`（实测 `glosyn.exe` 从 `20.43 MiB` 压至 `8.86 MiB`，下载流量减少 **56.6%**），复用内置零 `unsafe` ZIP 解压与双层校验。
2. **首包竞速（Hedged Mirror Selection）**（`src/updater.rs`）
   - 分批错峰（`800ms`）对前 3 个候选源并发探活，最先返回 `200 OK`、通过体积检查与 `PK`/`MZ` 魔数校验的源胜出并立即中止其余连接；被中止的未测源在胜出源后续失败时仍可回补重试。
3. **流式落盘 + 边下边算 SHA-256 + 清理残留文件**（`src/updater.rs`）
   - 下载流直接写入 `data_dir/updates/` 临时文件并增量更新 `Sha256`，裸 `.exe` 下载和安装均支持文件到文件流式校验，显著降低峰值内存。
   - 只由启动完成的更新所有者清理孤立下载文件，不在界面重建时清理。程序旁的 `.glosyn-update.json` 只记录备份编号和新旧摘要；只清理同目录、编号匹配且新旧摘要均正确的 `.glosyn-update-<UUID>.old`，不扫描删除用户的其他备份。
   - 普通启动遇到托盘或快捷键故障时仍允许使用设置，但保留恢复记录及配对副本。下次正常启动后再核验清理。记录仍在时拒绝新一轮替换，提权前也检查，不用再次安装来清理旧记录；若目录权限限制清理，需先人工核对备份和权限。
   - 若退出安装后新版无法启动，先退出所有实例，备份整个数据目录及程序和恢复记录。确认副本与原有可信旧版摘要一致后，再将新版另存、把对应的旧版副本恢复为原程序名；无法确认时从官方发布重新获取并核验旧版。恢复记录本身不能充当可信发布来源。
4. **同源 `Range` 断流续传**（`src/updater.rs`）
   - 同一下载任务在已接收至少 256 KiB 后最多恢复 3 次。强 ETag 配合 `If-Range` 和 `Range: bytes=<offset>-`；确认 206 的偏移、总长与响应标识后才追加。响应不一致或收到整包时丢弃旧前缀，重新算 SHA-256。这不是退出整个应用后的跨次断点续传。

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

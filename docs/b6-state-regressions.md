# B6：桌面交互与状态时序回归

日期：2026-12-07。基线：`f8a76b2`（v0.2.7）。

原审计方案仅列到 B5。本批按继续审计的要求接续检查桌面交互、异步保存与翻译状态边界。先复跑 B5 未通过的三个原生场景，再针对真实调用入口构造故障和生成测试；没有将桌面环境差异当成已证实的产品缺陷。

## 已复现并修复

### 1. 旧保存任务会提交新草稿

触发：关闭历史记录或迁移存储时，保存设置需要先等待历史刷盘；等待期间继续编辑，或者丢弃并重新打开设置。原来的完成事件只有 `Settings` 标记，回调直接保存当时的 `settings_ui`，因而把点击保存之后的内容、甚至新会话的草稿写入磁盘。

修复：保存请求携带编辑会话身份及实际提交字段快照。历史保存成功后，仅当会话、设置、存储目录、凭据编辑与清除列表仍匹配，才继续提交。已丢弃的草稿不提交；仍有草稿但内容已变时明确提示重新保存。请求快照仅在需要异步等待的保存中创建。

属性验证：真实历史写入线程在写入后、确认刷盘前被测试通道暂挂；生成 Unicode 草稿及继续编辑/重新打开的组合，验证旧设置文件逐字节不变、历史确实保存、新草稿仍未保存、显式重试可成功。另有正常路径属性，验证未变草稿会正确提交并关闭，重复点击不产生第二个保存任务。

### 2. 忙碌状态下原文与译文可能错配

触发：历史操作进行中，点击新词、打开新文本、交换语言或在输入框编辑。原来外层入口先修改原文、语言或极简加载状态，内层翻译函数才拒绝请求，造成新原文仍对应旧译文，或者没有任务却显示加载中。输入框还直接写入 `bubble.source`，绕过了应用入口的检查。

修复：新翻译、打开文本、语言交换和输入编辑共用 `prepare_translation_change`。先检查历史/更新状态并保留需要保存的旧结果，再修改界面状态。输入框把候选文本交给应用入口；被拒绝后通过现有模型同步恢复原文并显示错误。粘贴入口也去掉了提前覆盖原文的重复赋值。

属性验证：真实历史操作由测试通道暂挂；生成完整/极简模式、Unicode 译文及操作序列，验证原文、语言、卡片、选中的极简结果和窗口模式保持一致，且无虚假的加载状态；解除阻塞后下一次翻译成功。扩展原生输入测试，验证中文输入完成后，更新期间的编辑被拒绝并恢复原文，解除阻塞后继续编辑成功。

### 3. 运行时不可用时重试会清空已有结果

触发：异步运行时初始化失败后打开已有历史记录，点击卡片重试。原来先重置卡片和 active run，再检查运行时，导致已有译文被清空，卡片停留在生成状态。

修复：重试在修改卡片前先取得运行时句柄。不可用时保留结果并明确报错；后续有可用运行时后可以重新发起翻译。

属性验证：生成 Unicode 已保存译文、完整/极简模式和多次重试，验证译文及终态不变，仍被识别为历史记录；恢复运行时后真实离线查词可完成。

## 测试与验证

新增四项属性测试，默认分别生成 24、24、32、32 组用例；保留自动缩减的失败种子 `proptest-regressions/app/workflow_tests.txt`。三处缺陷均先观察到属性失败，再修复转绿；输入框路径在扩展生成器后也先复现了失败。

| 检查 | 结果 |
| --- | --- |
| 全量自动测试 | 163 passed，0 failed，5 ignored |
| Clippy（所有 target，`-D warnings`） | 通过 |
| 格式检查 | 通过 |
| Windows Release 构建 | 通过 |
| 设置最小化/恢复 | 通过 |
| 面板、拖动、托盘、输入法和输入恢复 | 通过 |
| 隐藏划词及剪贴板交接 | 通过 |
| 剪贴板恢复及快捷键设置 | 通过 |

默认忽略的 5 项为 4 项原生交互测试和 1 项手动性能基准。本批不重复 B5 体积实验，也不将本批正确性修复宣称为性能提升。原生测试在受控窗口、当前 Windows 桌面上运行；不代表全部第三方应用、多显示器、远程桌面或高负载环境均已覆盖。

复跑 B5 的三个原生失败场景时，修复前全部通过，说明它们本批没有形成稳定的产品缺陷复现。未修改这些原有断言来获得通过。

## 复现入口

```powershell
cargo test --locked deferred_settings_save
cargo test --locked blocked_translation_actions_preserve_the_displayed_result_and_can_retry
cargo test --locked unavailable_runtime_retry_preserves_saved_result_until_it_can_start
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --all -- --check
./scripts/build-release.ps1

# 原生场景必须各自启动独立进程，不能在同一进程内并行运行。
cargo test --locked desktop::tests::native_settings_minimize_and_restore -- --ignored --exact --nocapture --test-threads=1
cargo test --locked desktop::tests::native_panels_and_tray_lifecycle -- --ignored --exact --nocapture --test-threads=1
cargo test --locked app::workflow_tests::hidden_shortcut_captures_through_the_tray_clipboard_owner -- --ignored --exact --nocapture --test-threads=1
cargo test --locked desktop::tests::native_clipboard_recovery_and_hotkey_settings -- --ignored --exact --nocapture --test-threads=1
```

本机红绿测试日志、最终构建与原生测试日志、截图保存在被 Git 忽略的 `.measure/b6/`；设置恢复和输入面板截图已人工检查。测试使用临时设置和历史目录，不对用户安装执行升级，不写入用户凭据或开机启动项。

# #59 核验子进程里禁用 CLI 自更新 —— 验证

状态：**完成**。工单 [GitHub issue #59](https://github.com/xiaolin624/listen/issues/59)。
分支 `implement/issue-59-npm-offline`，基线 `316d2e1`（= `main` 尖端），工作树
`E:\luyin\.worktrees\npm-offline`。主工作树 `E:\luyin` 的 7 份用户改动全程未触碰：未 add、
未 commit、未 stash、未 reset；用户正在运行的 Listen（PID 5516，`dist\Listen-0.1.0`）未停、
未替换。

## 结论

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| 白名单子环境包含 npm 不联网配置 | 通过 | `child_environment` 单测；`cmd.exe` 真实子进程集成测试 |
| 强制更新检查时核验查询在 12 s 内返回 | 通过 | 真实 CLI、临时 HOME、`lastChecked=0`：`workspace list` 1.82–2.00 s，`usage free` 2.28–2.44 s，均 exit 0、单 JSON、字段齐全 |
| 强制更新检查时应用仍完成采集 | 通过 | 私有桌面真机：`lastChecked=0` → `phase=Capturing`（322 ms）→ `phase=Result`、`recognition=complete`、完整文本；`timing_first_task_started_ms=5023` |
| CLI 认为有新版可用时不自更新 | 通过 | `update-state` 写 `latestVersion=2.21.0` + PATH 上放一个记录调用的假 `npm.cmd`：假 npm **从未被调用**，应用仍 `Result` |
| 真正连不上网的分类不变 | 通过 | 既有 `classify_cli_failure` / `CloudError::CliNetwork` 测试全部保留并通过，本次未改分类代码 |
| 尾随 `{"warning":…}` 非致命 | 通过 | 既有 `first_json` / `single_record` 单测保留并通过；本次未改首值解析，真实核验查询仍返回单 JSON |
| 免费保护检查未放宽 | 通过 | 只改子进程环境；唯一工作空间、额度、`autoStop`、有效期校验一行未动 |
| `status.txt` 键集合不变 | 通过 | 实跑 70 个键（70 unique）；`status::tests::every_block_together_is_the_frozen_seventy_keys_and_the_required_thirty` 通过（70 / 30 required） |
| `delivery.json` schema 不变 | 通过 | 未改 delivery 代码；`delivery_config` 目标全部通过 |
| `-Task Test` 全绿 | 通过 | **403 passed / 0 failed / 16 ignored**（基线 400 / 0 / 16，新增 3 个测试；33 个测试目标） |
| `-Task CheckFormat` | 通过 | 无输出、exit 0 |

## 现象与时间线

2026-12-09：

- 14:56:16 用户启动已安装的 Listen（`E:\luyin\dist\Listen-0.1.0\listen.exe`）。
- 14:56:56 `~/.bailian/update-state.json` 的 `lastChecked` 落在这个时刻，`latestVersion=2.20.0`；
  CLI 在同一天自更新到 2.20.0。
- 首次采集：`phase=Failure`，
  `detail=The Alibaba trial's free-only protection could not be verified…`（音频保留、未发送）。
- 手工按应用白名单子环境复刻两条查询：`workspace list` 1.75 s、`usage free` 2.3 s，均 exit 0、
  单 JSON、字段齐全；更新完成后再 `--control start` 正常。

应用的单条核验查询上限是 `app/listen/src/cloud/free_only.rs` 的 `QUERY_DEADLINE = 12 s`。
同一条自更新命令 `npm install -g bailian-cli@latest` 在本机实测 **56.7 s**（见下表），子进程在
12 s 被整棵进程树杀掉，于是 `verify()` 得到 `ProtectionUnavailable`，应用报「保护无法核验」。

## 根因

`bailian-cli` 2.20.0 的执行包装（`bailian-cli-runtime/dist/index.mjs` 的 `jr`）逻辑是：

```text
if (command.prepare || process.env.NO_UPDATE_NOTIFIER === "1") { await run(); return; }
xr(...)   // 读 update-state；超过 24h 就 fetch registry 最新版（AbortSignal.timeout(3000)）
await run();
await xrPromise;
if (有比当前更新的版本 && 非预发布) br(...)  // 同步 npm install -g bailian-cli@latest，无超时
```

`#57` 把子进程环境改成白名单、不再继承代理变量，但 **没有阻止 npm 的网络操作**：
`npm` 读用户 `~/.npmrc`（本机有 `proxy=http://127.0.0.1:7897`），`npm install -g` 会正常联网，
在核验窗口里跑满超时。真正的 12 s 溢出发生在 `br()` 的 `npm install -g`，不是 3 s 的版本查询。

本机实测（清空父 shell 的代理变量，`--dry-run` 避免写入）：

| 命令 | 联网（默认） | 加 #59 的 npm 配置 |
| --- | --- | --- |
| `npm view bailian-cli version` | 2058 ms | 1222 ms |
| `npm install -g bailian-cli@latest --dry-run` | **56703 ms** | **2175 ms** |

注意：`npm_config_offline=true` 在缓存已有时不是「快速失败」，而是**从缓存快速完成**；缓存缺失时
npm 会直接报错而不是联网等待。两种情况下都不会挂住，这正是需要的性质。

## 改了什么

1. **子进程环境新增自更新护栏**（`app/listen/src/cloud/free_only.rs` 的 `SELF_UPDATE_GUARD`）：
   - `npm_config_offline=true`
   - `npm_config_audit=false`
   - `npm_config_fund=false`
   - `npm_config_update_notifier=false`
   - `NO_UPDATE_NOTIFIER=1`

   前四个按工单要求，作用在 npm 上：`offline` 让 npm 只读缓存/立即失败，另外三个去掉 npm 自己的
   额外网络往返。`NO_UPDATE_NOTIFIER=1` 是 CLI 2.20.0 自己的总开关（`jr` 直接跳过 `xr`/`br`），
   所以核验子进程根本不会发起版本查询或安装；四个 npm 变量保留给忽略该开关的 CLI 版本兜底。
2. **测试接缝**：`query()` 拆出 `query_with(program, arguments, parent)`，生产调用仍是
   `bl.cmd` + `std::env::var`，行为等价；通过 `cloud` 模块导出（与 `child_environment` 同一处），
   复现测试因此能注入假的 `bl.cmd`/`npm.cmd`，走真实的
   `cmd.exe + CREATE_SUSPENDED + Job Object + 12 s 截止` 代码路径。
3. **测试**（3 个新增，见下）。免费保护校验、错误分类/文案、尾随 JSON 容错、`status.txt` /
   `delivery.json` 一行未改。

## 验证

### 真实 CLI、强制触发更新检查

用临时 HOME（复制 `~/.bailian` 的 `config.json` / `install.json` / `telemetry-uid`，避免写用户
`update-state`），把 `update-state.json` 写成 `{"lastChecked":0,"latestVersion":"2.20.0"}`，再按应用
白名单环境（`child_environment` 的全部键）跑真实 CLI 3 轮：

| 轮次 | 命令 | 耗时 | 结果 |
| --- | --- | --- | --- |
| 1 | `workspace list` | 1998 ms | exit 0、单 JSON |
| 1 | `usage free --model qwen-audio-3.1-asr-flash-message` | 2442 ms | exit 0、字段齐全 |
| 2 | `workspace list` | 1913 ms | exit 0 |
| 2 | `usage free` | 2353 ms | exit 0 |
| 3 | `workspace list` | 1821 ms | exit 0 |
| 3 | `usage free` | 2275 ms | exit 0 |

字段实例：`remaining=934566`、`total=1000000`、`expires=2026-12-21`、`autoStop=true`、
`model=qwen-audio-3.1-asr-flash-message`、`type=Audio`；`workspaceId` 唯一且 `default=true`。
六次全部远低于 12 s；`update-state` 保持 `lastChecked=0`，说明 `NO_UPDATE_NOTIFIER=1` 让 CLI
完全跳过了检查。

作为对照，只加四个 npm 变量、**不加** `NO_UPDATE_NOTIFIER` 时，同一强制场景
`workspace list` 为 4560 ms：更新检查确实运行了，但本机 Node 直连 registry 约 4.5 s，超过 CLI
自带的 3 s 查询超时，因此没有写回 `update-state`、也没有进入安装分支。这条对照说明两件事：
`#57` 的白名单让 CLI 直连（不走用户 `.npmrc` 代理）；即使某版 CLI 不认 `NO_UPDATE_NOTIFIER`，
安装分支也不会在 12 s 内跑完 56.7 s 的联网安装。

### 应用采集（真机、私有桌面）

用户的实例占着 `Ctrl+Alt+R`，私有桌面又不足以隔离 `RegisterHotKey`（实测 `CreateDesktop` 后仍报
「热键已注册」；`CreateWindowStation` 需要本进程没有的权限，error 5）。因此这次真机验证用一个
**仅测试用的构建**：把 `gui.rs` 注册的 `b'R'` 临时改成 `b'Q'`（并同步错误文案），其余代码不动；
验证完已 `git checkout -- app/listen/src/gui.rs` 并从最终源码重新 `-Task Build`。最终提交里
热键仍是 `Ctrl+Alt+R`。

两次运行都用私有桌面 `Listen59`、独立 `--runtime`、同一份冻结语料
`E:\luyin\.artifacts\quality-corpus\mandarin.wav`，不碰 `dist\Listen-0.1.0\runtime`，不杀用户进程。

**运行 A（工单要求的强制检查）**：`update-state.json` = `{"lastChecked":0,"latestVersion":"2.20.0"}`。

| 事件 | 实测 |
| --- | --- |
| 进程启动 → `phase=Ready` | 392 ms |
| `--control start` → `phase=Capturing` | 322 ms |
| 采集 15 s 后 `--control stop` → `phase=Result` | 107 ms |
| `recognition` | `complete` |
| `timing_first_task_started_ms` | **5023 ms**（核验+连接在 5 s 内完成） |
| `timing_cloud_connect_ms` / `timing_cloud_final_ms` | 235 ms / 49 ms |
| `current-result.txt` | 41 字完整文本（“这段语音只在本机处理，不会上传到云端。请保留完整的发言内容，由我检查以后手动发送。”） |
| `status.txt` | 70 键 |

**运行 B（CLI 认为有新版可用）**：`update-state.json` =
`{"lastChecked":<now>,"latestVersion":"2.21.0"}`，并在 PATH 最前面放一个只记录调用、立即 `exit 1`
的假 `npm.cmd`（防止真的联网安装）。结果：

| 事件 | 实测 |
| --- | --- |
| 进程启动 → `Ready` | 321 ms |
| `--control start` → `Capturing` | 295 ms |
| 采集 12 s 后 `stop` → `Result` | 105 ms |
| `recognition` | `complete`，41 字完整文本 |
| `timing_first_task_started_ms` | 4970 ms |
| 假 `npm.cmd` 调用记录 | **不存在**（`npm-called.txt` 未生成） |

运行 B 直接证明：即使 CLI 的 `update-state` 缓存里明确写着「2.21.0 > 2.20.0」，核验子进程也
**没有尝试** `npm install -g`；应用照常完成云端识别。两次运行的 `status.txt` 都是 70 个键。

关于 `phase=Capturing` 的口径：`CloudSessions::start()` 先返回一个 `state=Capturing` 的会话，核验
在后台 worker 里做，所以「进入 Capturing」本身不能证明核验通过；事故里也是先采集、随后
`phase=Failure`。本次真正的判据是 **`phase=Result` + `recognition=complete` + 完整文本 +
`timing_first_task_started_ms` ≈ 5 s < 12 s**，而 `Capturing` 只是完成判据里要求的阶段点。

### 证据文件（`.artifacts` 已 gitignore，未入库）

- `.artifacts/issue-59/red-test.log`：红（120 passed / 2 failed / 1 ignored）
- `.artifacts/issue-59/green-test2.log`、`green-final-test.log`、`green-moved-test.log`、
  `green-head-test2.log`：全绿（403 / 0 / 16）
- `.artifacts/issue-59/npm-offline-measurements.log`：npm 四组耗时
- `.artifacts/issue-59/real-cli-forced-check.log`、`real-cli-forced-check-detail.log`：真实 CLI
- `.artifacts/issue-59/desk-run-a3.log`、`desk-run-b.log`：两次私有桌面运行
- `.artifacts/issue-59/runtime-desk-a/status.txt`、`runtime-desk-b/status.txt`：70 键状态
- `.artifacts/issue-59/update-state.backup.json`：用户 `update-state.json` 的备份（已按 hash 恢复）

## 单测清单（新增 3 个）

`cloud::free_only::tests`（1 个）：

| 测试 | 覆盖 |
| --- | --- |
| `the_child_environment_disables_the_cli_self_update` | 纯函数断言五个键与值（四个 npm 变量 + `NO_UPDATE_NOTIFIER=1`） |

`tests/cloud_cli_environment.rs`（新增 2 个，集成目标）：

| 测试 | 覆盖 |
| --- | --- |
| `the_real_child_process_disables_the_cli_self_update` | 真的启动 `cmd.exe /c set`，打印实际环境，断言五个键与值都传到了子进程 |
| `a_cli_that_tries_to_self_update_still_answers_within_the_deadline` | **复现用例**：假 `bl.cmd` 无条件调用假 `npm.cmd`；假 npm 只在 `npm_config_offline=true` 时立即返回，否则 `ping` 阻塞 30 s。测试走真实 `query_with`（cmd.exe + 挂起启动 + Job Object + 12 s 截止），断言查询在截止前返回 JSON，且假 npm 确实被调用过。实现前它会在 12 s 被杀死并返回 `ProtectionUnavailable`（红）。 |

这两个集成测试与 #57 的「无代理变量」测试放在同一个目标。复现测试最初写在 lib 里，红日志之后发现
进程创建会扰动并行的 `glossary` 计时测试（阈值 100 ms，实测 102–108 ms），于是移到集成目标；
`cargo test` 逐个测试目标串行运行，lib 的计时测试因此不再和进程创建重叠。这段移动不改变新增
测试数（仍是 3 个）和最终 403 / 0 / 16 的总数。

红 → 绿：`.artifacts/issue-59/red-test.log`（2 个新测试失败：环境缺 `npm_config_offline`；复现
用例在 12 s 截止被 `ProtectionUnavailable` 杀掉；当时复现测试还在 lib）→
`green-test2.log` / `green-final-test.log` / `green-moved-test.log` / `green-head-test2.log`
（403 / 0 / 16）。既有测试未改动、未放宽阈值。全量运行里出现过两次与本改动无关的负载敏感抖动：
`glossary::tests::correcting_hundreds_of_terms_stays_in_the_millisecond_range` 108.06 ms（阈值
100 ms），以及 `latency_and_preparation::backfill_to_the_bound_target_stays_inside_the_three_hundred_millisecond_budget`
581 ms（预算 300 ms）；安静后重跑均通过，阈值按要求未动。`-Task CheckFormat` 无输出、exit 0。

## 偏差与决策记录

1. **多加了 `NO_UPDATE_NOTIFIER=1`**。工单只列了四个 npm 变量；但 2.20.0 的 `jr` 用这个变量把
   整个自更新（含 3 s 版本查询和 `npm install -g`）短路，比「让 npm 失败得快」更直接。四个 npm
   变量仍然保留并测试，作为不认该开关的 CLI 版本的兜底。该变量只加在应用启动的核验子进程里，
   不影响用户在终端跑的 `bl`。
2. **`npm_config_offline` 不是「快速失败」而是「有缓存就快速完成、无缓存就快速失败」**。实测离线
   dry-run `npm install` 2175 ms、exit 0；这同样满足「不挂起」的目标，文档按实际行为描述。
3. **真机运行用了测试专用热键 `Ctrl+Alt+Q`**。用户实例占着 `Ctrl+Alt+R`，私有桌面的
   `RegisterHotKey` 仍冲突，新 window station 又因权限不足建不出来；只改 `gui.rs` 的按键常量，
   验证后已恢复并重建。生产路径（CLI、核验、云端连接）未改。
4. **运行 B 的 `latestVersion=2.21.0` 与假 npm 是合成条件**：只为在不改用户全局 CLI、不联网安装
   的前提下，把 CLI 的「有新版 → 调 npm」分支逼出来；假 npm 只记录调用。用户
   `update-state.json` 已按备份恢复（SHA256 一致）。
5. **临时 HOME 与备份恢复两条路都用了**：CLI 计时用临时 HOME（不碰用户状态）；应用真机必须用
   真实 `%USERPROFILE%` 的登录凭据，所以改用户 `update-state.json` 前先备份、跑完恢复。

## 以后 CLI 自更新还会不会影响核验

不会（在 2.20.0 及仍支持 `NO_UPDATE_NOTIFIER` 的版本上）：核验子进程现在跳过整个自更新检查，
运行 B 已实测「缓存说 2.21.0 可用」时假 npm 从未被调用。

如果将来某个 CLI 版本移除 `NO_UPDATE_NOTIFIER`：四个 npm 变量仍会把安装钉在本机缓存上（实测
56.7 s → 2.2 s；冷缓存立即失败），12 s 单条上限内有足够余量；复现单测覆盖的正是这条「CLI 仍然
调 npm」的路径。若某版 CLI 连 npm 的 `offline` 也忽略，则只能靠 `QUERY_DEADLINE` 杀掉安装进程，
核验会退化为「无法核验」——届时需要重新评估，但这不是本次 2.20.0 的情况。

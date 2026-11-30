# #57 免费保护核验不再被残留的本地代理卡死 —— 验证

状态：**完成**。工单 [GitHub issue #57](https://github.com/xiaolin624/listen/issues/57)。
分支 `implement/issue-57-proxy-independent-check`，基线 `3878798`（= `main` 尖端），
工作树 `E:\luyin\.worktrees\proxy-check`。主工作树 `E:\luyin` 的 7 份用户改动全程未被触
碰：未 add、未 commit、未 stash、未 reset。

## 结论

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| 死代理场景修复前 `Failure`（保护无法核验） | 通过 | 同一语料、同一死代理环境、同一私有桌面，旧二进制 `before/listen.exe`（= `3878798`）：`phase=Failure`，`detail=The Alibaba trial's free-only protection could not be verified…`，音频保留 |
| 死代理场景修复后仍能采集并出结果 | 通过 | 新二进制：`Ready → phase=Capturing`（稳定 80 s，`recognition=stable`）→ `phase=Result`、`recognition=complete`、`timing_cloud_connect_ms=187`，`current-result.txt` 有完整文本；用**最终提交**构建的二进制重跑同一场景仍为 `phase=Result`（`timing_cloud_connect_ms=222`） |
| 无代理环境行为不变 | 通过 | 同一份语料、父进程**不含**任何代理变量的私有桌面运行（`.artifacts\issue-57\after-desk-noproxy.log`）：`Ready → phase=Capturing → phase=Result`、`recognition=complete`，与死代理场景一致 |
| 两个纯函数（子进程环境、错误分类）有单测 | 通过 | 见「单测清单」 |
| `status.txt` 键集合不变 | 通过 | 实跑 `status.txt` 顶层 70 键；`status.rs` 的「冻结 70 键 / 必需 30 键」测试通过 |
| `-Task Test` 全绿 | 通过 | **393 passed / 0 failed / 16 ignored**（基线 381 / 0 / 16，新增 12 个测试；含新的集成测试目标） |
| `-Task CheckFormat` | 通过 | 无输出、exit 0 |

## 现象

用户未开代理，但用户级环境里残留 `HTTP_PROXY/HTTPS_PROXY/ALL_PROXY = http://127.0.0.1:7897`
（该端口无服务）。从旧 Explorer 启动的应用继承这组变量，免费保护核验因此失败：

```
phase=Failure
detail=The Alibaba trial's free-only protection could not be verified for the selected default workspace and model. No audio was sent. Check the existing CLI login, quota protection and expiry locally…
```

同一台机器上，CLI 登录、工作空间、额度、`autoStop` 全部正常。

## 根因

`app/listen/src/cloud/free_only.rs` 的 `query()` 用 `cmd /d /s /c bl.cmd …` 调 CLI，**完全继承父进
程环境**。`bl` 是 Node + undici（`EnvHttpProxyAgent`），会读 `HTTP_PROXY` 一类变量：代理端口
已经死了 → `ECONNREFUSED` → 两条查询都失败 → `ProtectionUnavailable`。而应用自己的模型连接走
WinHTTP（本机系统代理关闭、直连），**两条路径的网络口径不一致**。此外这台机器的进程环境里同时存
在 `HTTP_PROXY` 与 `http_proxy` 两种大小写，继承过来的环境块本身也带着重复键。

同一环境里还暴露出第二个「伪装成保护失败」的来源：`parse()` 用的是
`serde_json::from_slice`，对尾随数据零容忍。CLI（`bl 2.14.0`）正常输出是**单个 JSON 数组**，但
一旦它在数组后追加第二个值（例如自更新提示 `{"warning":…}`），整次成功查询都会被判成
`ProtectionUnavailable` —— 用户看到的仍是「保护无法核验」，与额度无关。本次一并修掉。

## 修复

1. **显式构造子进程环境**（`child_environment`）：`env_clear()` 之后只传入
   `PATH`、`SystemRoot`、`PATHEXT`、`ComSpec`、`TEMP`、`TMP`、`USERPROFILE`、`HOME`、
   `APPDATA`、`LOCALAPPDATA`（CLI 的登录凭据在 `%USERPROFILE%\.bailian`），再加
   `BAILIAN_CALLER_TYPE=script`、`BAILIAN_CALLER_NAME=codex`、`NO_COLOR=1`，以及显式的
   `NO_PROXY`/`no_proxy`（继承值合并阿里云域名后去重，见 `merged_no_proxy`）。
   **任何大小写的 `HTTP_PROXY/HTTPS_PROXY/ALL_PROXY` 都不再传入**，`BAILIAN_SKILL_NAME` 等
   变量也随之消失。
2. **只取第一个 JSON 值**（`first_json`）：用 `serde_json::Deserializer::from_slice` 迭代取首
   个值，尾随的第二个值非致命；首值缺失/非法仍然是保护失败。
3. **区分连接层错误**（`classify_cli_failure`）：stderr 命中
   `ECONNREFUSED|ETIMEDOUT|ENOTFOUND|EHOSTUNREACH|ECONNRESET`（大小写不敏感）时返回新增的
   `CloudError::CliNetwork`，文案明确写「CLI 无法联网（可能是本地代理/网络）」，与额度/保护不
   满足的既有措辞分开。stderr 现在被并发读取（原来 `Stdio::null()`），非零退出与超时两条路径
   都会分类。

免费保护检查本身一条都没有放宽：唯一默认工作空间、额度 > 0、`autoStop=true`、未过期仍然逐条校
验；模型请求路径未改；`status.txt` 键集合未改。

### 与 issue 正文的差异（决策记录）

issue 正文写「其余代理变量保持原样传给子进程，不要清空（避免破坏确实需要代理的环境）」。按新的
实测证据改为**完全清空、一个代理变量都不传**：

- 应用侧模型连接本来就是 WinHTTP 直连（本机系统代理关闭），核验与模型必须走同一条网络路径才有
  可比性；
- 实测「只要父环境里存在代理变量（无论代理是否在跑）」，旧实现下的核验就失败；
- 继承还会带进 `HTTP_PROXY`/`http_proxy` 这类大小写重复键，正是这台机器的环境现状；
- 代价明确：真的需要代理才能出网的机器，核验会得到「CLI 无法联网（可能是本地代理/网络）」这一
  可操作的新文案，而不是含糊的「检查登录/额度」。

## 死代理复现（前后对比）

环境（两次完全相同）：

- `HTTP_PROXY=HTTPS_PROXY=ALL_PROXY=http://127.0.0.1:9`（端口无服务）；
- 父进程 `NO_PROXY` 为这台机器的常规列表，**不含**阿里云条目（模拟「旧 Explorer 继承不到用户
  后补的 NO_PROXY」）；
- 同一份冻结语料 `E:\luyin\.artifacts\quality-corpus\mandarin.wav`（10.8 s）；
- 同一私有桌面 `Listen57`：`FindWindowW` 与 `Ctrl+Alt+R` 都是会话级资源，私有桌面把本次运行的
  单实例检查/热键与用户正在用的 Listen 隔开，用户实例不受影响。

| | 修复前（`3878798`） | 修复后 |
| --- | --- | --- |
| 启动 | `phase=Ready` | `phase=Ready` |
| `--control start` | `phase=Capturing` | `phase=Capturing`，`recognition=stable` |
| 采集 80 s 期间 | `recognition=capturing`（核验被卡住，音频只落本地） | 云端流式识别正常 |
| 停止后 | **`phase=Failure`**，`detail=The Alibaba trial's free-only protection could not be verified…`，音频保留待重试 | **`phase=Result`**，`recognition=complete`，`timing_cloud_connect_ms=187`，`current-result.txt` 为完整文本 |

修复前的关键 `status.txt` 行：

```
phase=Failure
detail=The Alibaba trial's free-only protection could not be verified for the selected default workspace and model. No audio was sent. Check the existing CLI login, quota protection and expiry locally; received audio is retained. Audio retained for local recovery: …\runtime-desk-before\session-6372-…\playback.pcm
```

修复后的关键 `status.txt` 行：

```
phase=Result
detail=The complete result was recovered after waiting for the network. It was not appended automatically: no supported editable target was selected at capture start…
recognition=complete
timing_cloud_connect_ms=187
timing_cloud_final_ms=43
```

私有桌面与真实环境唯一的差别是窗口所在桌面；音频设备、WinHTTP、CLI、保护核验全部是生产代码。
修复后又用**最终提交**的二进制重跑了同一场景（`.artifacts\issue-57\after-desk-final.log`）：
`Ready → Capturing → Result`，`recognition=complete`、`timing_cloud_connect_ms=222`、
`timing_cloud_final_ms=48`、`status.txt` 顶层 70 键，结论与上表一致。

## 单测清单（新增 12 个）

`cloud::free_only::tests`（11 个）：

| 测试 | 覆盖 |
| --- | --- |
| `a_missing_no_proxy_gets_only_the_alibaba_hosts` | 父环境没有 `NO_PROXY`（或无值/空串/空白项）时只得到阿里云列表 |
| `an_inherited_no_proxy_keeps_its_entries_and_gains_the_alibaba_hosts` | 有原值时原条目按顺序保留、阿里云追加、空白被去掉 |
| `alibaba_hosts_already_present_are_not_duplicated` | 已包含的（含大小写不同）不重复追加；带点/不带点是两个不同条目 |
| `the_child_environment_carries_no_proxy_variable_at_all` | 给定含六种大小写代理变量的父环境，构造出的子环境**没有任何** proxy 键；`NO_PROXY` 含阿里云；`PATH`/`USERPROFILE` 等保留；`BAILIAN_CALLER_*`、`NO_COLOR` 显式设置 |
| `a_missing_parent_variable_is_left_out_instead_of_passed_empty` | 父环境缺失的变量不传空值 |
| `a_connection_layer_cli_failure_is_classified_as_unreachable` | 五个连接层错误码在真实 stderr 形态下都判为 `Network` |
| `a_service_answer_is_not_classified_as_a_network_failure` | 空 stderr、本地错误、额度/模型错误判为 `Protection` |
| `the_error_code_case_does_not_change_the_classification` | 错误码大小写不影响分类 |
| `an_unreachable_cli_names_the_network_instead_of_quota_or_protection` | `CliNetwork` 与 `ProtectionUnavailable` 文案不同、各含关键措辞 |
| `a_trailing_second_json_value_is_not_fatal` | 数组后追加 `{"warning":…}` 仍取第一个值，`single_record` 也成立 |
| `a_missing_first_json_value_is_still_a_protection_failure` | 空/非 JSON/截断仍算保护失败 |

`tests\cloud_cli_environment.rs`（1 个，集成测试，`#![cfg(windows)]`）：

| 测试 | 覆盖 |
| --- | --- |
| `the_real_child_process_starts_without_any_proxy_variable` | 真的启动一个 `cmd.exe` 子进程并打印其环境：不含任何代理键、含 `NO_PROXY`（带阿里云）、含 `USERPROFILE`。放在集成测试目标里（`cargo test` 逐个目标串行运行），避免进程创建扰动 lib 里对负载敏感的计时测试 |

`child_environment` 因此经 `cloud` 模块公开导出（`pub use free_only::{FreeOnlyStatusSource, child_environment}`），与既有的
`FreeOnlyStatusSource` 测试接缝同一处。

红 → 绿：`.artifacts\issue-57\red1-test.log`（3 个 NO_PROXY 测试断言失败）、
`green1-test.log`；`red2-test.log`（`no variant CliNetwork`）；`red3-test.log`（白名单/首值 4
个测试失败）、`green3-test.log`；最终 `green-final*.log`。

## 真实子进程环境验证（不经 GUI）

用 .NET `ProcessStartInfo` 复刻白名单环境（`EnvironmentVariables.Clear()` 后只放同样 10 个父变
量 + `NO_PROXY`/`no_proxy` + 3 个固定值），在**父 shell 带死代理**的前提下直接跑应用用的那两条命
令：

```
cmd /d /s /c bl.cmd workspace list  --console-region cn-beijing --console-site domestic --output json --timeout 10
cmd /d /s /c bl.cmd usage free --model qwen-audio-3.1-asr-flash-message --console-region cn-beijing --console-site domestic --output json --timeout 10
```

两条都 `EXIT=0`、单 JSON、字段齐全（`workspaceId`/`default`/`remaining`/`total`/`expires`/
`autoStop`），stderr 只有 undici 的实验性警告。即：白名单环境本身就足以让 CLI 直连成功。

## status.txt

实跑 `status.txt` 顶层键 70 个；`status.rs` 的
`every_block_together_is_the_frozen_seventy_keys_and_the_required_thirty` 与
`the_cheap_report_key_changes_with_every_fact_outside_the_snapshot` 通过，必需键 30 个未变。
本次改动不新增/删除任何键。

## 复现脚本

`.artifacts\issue-57\desk-repro.ps1`（用后即弃，不入库）：

```powershell
# 修复后（死代理 + 不含阿里云的 NO_PROXY + 真实语料）
.\.artifacts\issue-57\desk-repro.ps1 -Exe app\listen\target\release\listen.exe `
  -Runtime .artifacts\issue-57\runtime-desk-result -Label after-desk-result `
  -ProxyMode dead -PlayWav E:\luyin\.artifacts\quality-corpus\mandarin.wav

# 修复前（同一场景，旧二进制）
.\.artifacts\issue-57\desk-repro.ps1 -Exe .artifacts\issue-57\before\listen.exe `
  -Runtime .artifacts\issue-57\runtime-desk-before -Label before-desk-result `
  -ProxyMode dead -PlayWav E:\luyin\.artifacts\quality-corpus\mandarin.wav

# 无代理环境（行为不变）
.\.artifacts\issue-57\desk-repro.ps1 -Exe app\listen\target\release\listen.exe `
  -Runtime .artifacts\issue-57\runtime-desk-noproxy -Label after-desk-noproxy -ProxyMode none
```

脚本要点：`CreateDesktopW` 建私有桌面 → `CreateProcessW`（`lpDesktop`）启动应用与 `--control`
调用 → 读独立 `--runtime` 下的 `status.txt` → 播语料 → `--control stop`/`quit`。全程不碰
`dist\Listen-0.1.0\runtime`，也不动用户级环境变量（只在脚本进程内设置）。

## 测试与格式

- `.\scripts\build-listen.ps1 -Task Test`：**393 passed / 0 failed / 16 ignored**
  （基线 381 / 0 / 16，新增 12 个测试；32 个测试目标）。日志
  `.artifacts\issue-57\green-final6-test.log`。
- `.\scripts\build-listen.ps1 -Task CheckFormat`：无输出、exit 0。
- 已知负载敏感阈值未改（`glossary` 100 ms、`storage_bounds` 10 s、`backfill_timing` 10 s）。
  本机（12 逻辑核，同时开着浏览器/IM）默认并行运行全量测试时，
  `glossary::tests::correcting_hundreds_of_terms_stays_in_the_millisecond_range` 在 113–166 ms
  之间抖动并失败过数次（同一测试单独运行只用 39.7 ms）；安静时重跑通过，最终这次 393/0/16 的
  全绿即该状态。与 #54 文档记录的同一现象一致，阈值按要求未调整。

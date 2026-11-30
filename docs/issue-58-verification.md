# #58 目标输入框暂时只读时先等它可写，再决定是否回退面板 —— 验证

状态：**完成**（真机复现未成功，见「真机验证」）。工单
[GitHub issue #58](https://github.com/xiaolin624/listen/issues/58)。
分支 `implement/issue-58-readonly-wait`，基线 `8d442e0`（= `main` 尖端），
工作树 `E:\luyin\.worktrees\readonly-wait`。主工作树 `E:\luyin` 的 7 份用户改动全程未被触
碰：未 add、未 commit、未 stash、未 reset --hard。

## 结论

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| 交付时只读/禁用 → 有界等待，恢复可写后走正常直写 | 通过 | 集成测试 `a_temporarily_read_only_target_is_waited_for_and_then_written_directly`（只读 2 次后 `Appended`，`replace` 只调 1 次）；单测 `a_target_that_becomes_writable_again_is_waited_for_and_the_wait_is_measured`（200 ms、3 次探针、2 次 100 ms 间隔） |
| 3 秒仍不可写 → 沿用回退语义 + 新文案 | 通过 | 集成测试 `a_target_that_stays_unwritable_falls_back_with_the_wait_explained`（`Fallback`、`delivery.json` 仍为 `state=fallback`、0 次写、detail 含「stayed read-only or disabled for 3 seconds」「still generating its reply」「expanded result panel」） |
| 一开始可写 → 不发生等待 | 通过 | 集成测试 `a_writable_target_is_probed_once_and_never_waited_for`（1 次探针、`delivery_target_wait_ms=0`）；单测 `a_writable_target_is_answered_once_and_never_paused`、`a_finally_refused_target_is_not_waited_for` |
| `latency.jsonl` 记录等待时长 | 通过 | 三个集成测试都断言新字段 `delivery_target_wait_ms`（0 / 约 200 / ≥3000）与 `Timing::delivery_target_wait_ms` 一致 |
| `delivery.json` 字段契约不变 | 通过 | 未改 `delivery.rs`/`DeliveryLedger`；集成测试断言只读超时段的记录仍是 `state=fallback` |
| `status.txt` 键集合不变 | 通过 | 未改 `status.rs`；`status::tests::every_block_together_is_the_frozen_seventy_keys_and_the_required_thirty` 在本次全量测试中通过（70 键 / 必需 30 键） |
| 绑定语义与安全检查未放宽 | 通过 | 等待只调用**已绑定** target 的新 `Target::readiness()`；不重选焦点、不换元素；`replace` 里原有的 `validate_writable` 一条未少（identity/control type/enabled/password/read-only） |
| `-Task Test` 全绿 | 通过 | **400 passed / 0 failed / 16 ignored**（基线 393 / 0 / 16，新增 7 个测试），33 个测试目标 |
| `-Task CheckFormat` 无输出 | 通过 | exit 0、无输出 |

## 现象

用户把光标放进 DeepSeek Harness（CEF 宿主）的输入框，按停止后仍弹结果面板，而不是追加到输入
框。工单记录的那条持久记录：

```
seq=5  state=fallback
detail=The original target is read-only. No text was written to any control. …
```

同一批记录里其他段是 `appended`，直写只用约 3 ms；回退那一段是 2718 ms（2 s 读回确认超时 +
粘贴回退）。即：绑定成功、直写路径正常，失败发生在**交付那一刻目标变成只读**。

> 取证说明：查看时 `dist\Listen-0.1.0\runtime-cloud\delivery.json` 已被用户实例的后续成功交付
> 重写/压缩（现只有 seq 4、7 的 `appended`），所以 seq=5 的证据以工单正文为准。

## 代码路径

1. **绑定**（采集开始时，一次）：`app/listen/src/target.rs` 的 `NativeEditor::bind` →
   `validate_writable()`；失败文案含 `The original target is read-only` /
   `The original target is disabled`。
2. **交付**：`app/listen/src/lib.rs` 的 `deliver()`（迟到结果走 `deliver_late()`）→
   `TargetWriteSession::open`（拿写锁、读草稿）→ `write()` → `Target::replace` →
   `target.rs` 的 `replace_content()`，其中 `editor.validate()` 就是 `validate_writable()`。
3. **失败分类**：`app/listen/src/target_write.rs` 的 `failed_write()`——读回证明目标仍是原内容
   时才标 `Delivery::Fallback`，并写明 detail。旧的只读失败就是这样变成回退面板的。

本次改动只动第 2 步**之前**：交付时先问一次「这个已绑定元素现在可写吗」，暂时不可写就有界重试；
原来的 `validate_writable` 检查与 `failed_write` 分类一行未改。

## 等待策略

一句话：**对同一个已绑定 target，`~100 ms` 一次、最多 `3 s` 地重问 `Target::readiness()`；期间
一旦可写就继续原样的直写路径，3 s 用完仍不可写才回退，并把等待时长记进 `latency.jsonl`。**

细节：

- 新增 `Target::readiness()`（默认 `Ready`，所以既有测试/适配器不会被动等待）与
  `TargetReadiness { Ready, TemporarilyUnwritable, Refused }`。
- `NativeEditor::readiness()` 复用同一套 `writability()` 检查：只读、禁用 → `TemporarilyUnwritable`；
  identity 失效/被重建、已不是编辑器、密码框 → `Refused`（**立即**回退，不白等 3 s）。
- 等待发生在拿写锁、读草稿、写 `started` 标记**之前**：等待期间不写任何控件、不落任何标记；
  等待结束后才读草稿，所以 3 秒里宿主自己改变的内容不会被覆盖。
- 等待只针对同一个已绑定元素：`readiness()` 走该 target 自己的 UIA 线程（`Request::Readiness`），
  不会重新选焦点、不会对当前焦点粘贴。
- 超时后**不再尝试写入**，直接 `Delivery::Fallback` + `keep_pending`；`delivery.json` 仍是
  `state=fallback`，schema 未变。
- 正常交付与迟到交付（`deliver_late`）共用同一等待；迟到路径的 detail 沿用既有的
  「recovered … it was not appended automatically: <原因>」句式。

## 单测清单（新增 7 个）

`app/listen/src/target_write.rs`（4 个，`await_writable_with` 注入时钟与 `pause`，不真实等待）：

| 测试 | 覆盖 |
| --- | --- |
| `a_target_that_becomes_writable_again_is_waited_for_and_the_wait_is_measured` | 前 2 次 `TemporarilyUnwritable`、第 3 次 `Ready`：3 次探针、2 次 100 ms 间隔、`waited_ms=200`、未超时 |
| `a_target_that_never_becomes_writable_stops_at_the_budget` | 一直不可写：`expired=true`、恰好 30 次暂停（总 3 s）、`waited_ms=3000`（不越过预算） |
| `a_writable_target_is_answered_once_and_never_paused` | 一开始可写：1 次探针、0 次暂停、`waited_ms=0` |
| `a_finally_refused_target_is_not_waited_for` | `Refused`（销毁/重建等）：不等待、`waited_ms=0`、`expired=false`，保留既有文案与时序 |

`app/listen/tests/readonly_wait.rs`（3 个，走 `Application::dispatch/poll/snapshot` 同一接口，
只替换识别会话与绑定编辑器，无音频设备、无网络）：

| 测试 | 覆盖 |
| --- | --- |
| `a_temporarily_read_only_target_is_waited_for_and_then_written_directly` | 假 editor 前 2 次 `readiness` 报「暂时只读」、之后可写 → 最终 `Appended`、草稿追加一次、`replace` 1 次、等待时长被记录并与 `latency.jsonl` 一致 |
| `a_target_that_stays_unwritable_falls_back_with_the_wait_explained` | 一直只读 → `Fallback` + 新文案（含 3 秒、生成回复、面板）、0 次写、`delivery_target_wait_ms ≥ 3000`、`delivery.json` 仍 `fallback` |
| `a_writable_target_is_probed_once_and_never_waited_for` | 一开始可写 → 1 次探针、`delivery_target_wait_ms=0`、`latency.jsonl` 同值 |

红 → 绿（日志在 `.artifacts\issue-58\`）：

| 步骤 | 日志 | 内容 |
| --- | --- | --- |
| 红 1 | `red1.log` | 新集成测试编译失败：`readiness` 不是 `Target` 的成员、`Timing` 没有 `delivery_target_wait_ms` |
| 绿 1 | `green1.log` | 只加探针+字段后，可写用例通过（探针 1 次、等待 0） |
| 红 2 | `red2.log` | 只读 2 次后恢复的用例失败：只探 1 次、`delivery_target_wait_ms=0`，交付没有等待 |
| 绿 2 | `green2.log` | 加入 100 ms/3 s 等待循环后，等待用例与可写用例同时通过 |
| 红 3 | `red3.log` | 临时移除「超时即回退」分支后，一直只读用例回到旧文案（`The original target is read-only`） |
| 绿 3 | `green3.log` / `green-unit.log` | 恢复该分支：3 个集成测试 + 4 个策略单测全绿 |

诚实说明：策略单测（`await_writable_with`）与「超时即回退」分支在红 2 之后一起落地，所以它们的
第一次失败就是编译失败（红 1/红 2 阶段），没有单独一次行为红；红 3 用「先移除已写好的分支」证明
超时用例对行为敏感，随后恢复。

## 真机验证：未复现

**没能在真机上复现「助手正在生成回复时按停止 → 目标只读 → 等待后直写」**，原因如下：

1. `Ctrl+Alt+R` 是会话级全局热键，用户正在运行的 Listen 实例占着它；同一桌面上再起一个实例会被
   #35 的单实例检查挡下，热键也会冲突。用户进程不能杀、`dist\Listen-0.1.0\runtime-cloud` 不能写。
2. #57 的「私有桌面」隔离能解决第 1 点，但**复现本工单还需要真实宿主进入「生成回复」态**：宿主
   就是当前这个 DeepSeek Harness GUI 会话，无法在同一私有桌面上再开一个带用户登录态的宿主；也
   不存在可脚本化的第二份宿主配置。
3. 现场实测（只读探测，未改宿主）：在本代理生成这条回复期间，宿主的输入框是
   `pid=24676 proc=DeepSeek Harness class='GRgSLq_input' enabled=True readOnly=False`
   ——**整个生成期间它就是可写的**。这与工单推断一致：只读窗口只出现在「停止/收尾」那一瞬间，
   不是整个生成过程，因此无法靠「开始一次生成」稳定制造，必须由人按键停止才可能触发。
4. #57 当时用的私有桌面复现脚本没有留在仓库或 `.artifacts` 里（`.artifacts\issue-57` 只剩一份
   `package-verify-installed.json`），本次也没有再自建一套「私有桌面 + 可控只读 CEF 宿主」的装
   置：那需要复制宿主进程与用户登录态，代价和破坏面都超出本工单的尽力范围。

因此本工单的真机结论是：**未复现**。替代证据是第 3 条实测（只读是瞬时状态）＋ 三个集成测试在同一
个 `Application` 交付接口上覆盖「暂时只读 → 等待 → 直写」「一直只读 → 3 秒后回退」「可写 → 不等
待」；`readiness()` 到真实 UIA 的最后一段（`ValuePattern.IsReadOnly` / `IsEnabled` 的读取）与既有
`validate_writable()` 是同一段代码，未新增第二条判断路径。

## status.txt 与 delivery.json

- `status.txt`：本次不新增/删除任何键。`delivery_target_wait_ms` **只**写进 `latency.jsonl` 与
  `Snapshot::timing`，不渲染进 `status.txt`；冻结 70 键 / 必需 30 键的测试通过。
- `delivery.json`：`DeliveryLedger` 未改，`state` 仍是 `appended` / `fallback` / `uncertain` 三种；
  等待超时仍归为 `fallback`（读回证明目标未变时才允许的保守终态）。

## 偏差（与 issue 正文的差异）

1. **等待接缝**：issue 写「重试 `validate_writable`」。实现上新增 `Target::readiness()` 探针、由
   `target_write.rs` 的 `await_writable` 执行 100 ms/3 s 策略，原因：(a) 需要在**写 `started` 标记
   之前**等待，而 `validate_writable` 只在 `replace` 内部被调用；(b) 需要把等待时长返回给调用方
   （`Target::replace` 的签名只有 `AppResult<()>`）。`NativeEditor` 里把原 `validate_writable`
   拆成 `writability()` + `validate_writable()`，两者文案与判断顺序完全不变。
2. **只等两种状态**：只读、禁用才等；identity 失效/重建、非编辑器、密码框立即回退（`Refused`）。
   issue 只说「只读或禁用」，这里把它实现成显式分类，避免「目标已被销毁还白等 3 秒」。
3. **迟到交付也等待**：issue 只提普通交付。`deliver_late` 用的是同一个已绑定元素，套用同一等待；
   它仍先过 `wait_baseline`（草稿未被证明不变就不写），等待不改变这条前置证明。
4. **超时后不尝试写入**：issue 说「3 秒后仍不可写 → 沿用现有回退语义」。这里直接回退、不再走一次
   注定失败的 `replace`，因此 detail 由新文案给出（`not_delivered` + 「stayed read-only or
   disabled for 3 seconds (for example, the assistant was still generating its reply)」），而不是
   `failed_write` 的旧式 `(The original target is read-only.)`。`fallback`/`keep_pending` 语义不变。
5. **新字段进 `Timing`**：`Timing::delivery_target_wait_ms` 供面板/测试读取，但**不**进
   `status.txt`（键集合要求），只进 `latency.jsonl`（`delivery_target_wait_ms`）。

## 还有哪些情况仍会弹面板

- 3 秒等待结束后目标仍只读/禁用（例如宿主生成时间远超 3 秒，或宿主把输入框锁住不给写）。
- 目标被销毁/重建/换窗口/不再是受支持编辑器/变成密码框：`Refused`，立即回退，不等待。
- 等待期间草稿被用户改动：等待结束后读到的新草稿是写入基准，`replace` 仍按「读到的草稿」检查；
  若在 `replace` 内部又被改动，按既有 `failed_write` 语义回退/uncertain。
- 直写成功但读回确认不了（CEF 宿主丢弃 `SetValue`）：走既有的粘贴回退；粘贴回退也失败才是面板。
- 迟到结果：草稿基线未证明不变、`started` 标记写不下去（`Refused` 分支）等既有保守原因。

## 测试与格式

- `.\scripts\build-listen.ps1 -Task Test`：**400 passed / 0 failed / 16 ignored**，33 个测试目标
  （基线 393 / 0 / 16；新增 4 个单测 + 3 个集成测试）。日志
  `.artifacts\issue-58\green-full-try3.log`。
- `.\scripts\build-listen.ps1 -Task CheckFormat`：无输出、exit 0。
- 已知负载敏感阈值未改（`glossary` 100 ms、`storage_bounds` 10 s、`backfill_timing` 10 s）。本机
  同时跑着浏览器/IM/多个 DeepSeek Harness 进程时，`glossary` 的 300 词测试在 108–147 ms 抖动，
  同一批重跑中 8 次里有 7 次只挂它（日志 `green-full-try1/2/4..8.log`），第 3 次全量干净通过
  （`green-full-try3.log`）。与 #54/#57 文档记录的同一现象一致，阈值按要求未调整。

## 复现命令

```powershell
# 新增的三个集成测试（约 3.2 s，含 3 秒等待用例）
.\scripts\build-listen.ps1 -Task Test   # 或：
# cargo test --test readonly_wait -- --nocapture

# 等待策略单测（注入时钟，毫秒级完成）
# cargo test --lib target_write:: -- --nocapture
```

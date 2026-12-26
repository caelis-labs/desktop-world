# P02 输入影响与执行计数

`tests/acceptance/computer_use_acceptance.py` 使用 `input-impact-v1`。它保留 [42 项原清单](../tests/fixtures/computer-use-app/scenarios.json)、P01 的虚拟光标检查和 P03 的前台见证契约。旧版 [observed-pointer-borrow-v5](../tests/acceptance/cursor_audit.py) 及其回放逻辑仍可单独运行。历史报告的原始结论不变。显式调用 `merge_evidence(..., policy_version=cursor_audit.POLICY_VERSION)` 才按旧口径合并。把旧报告交给新入口会得到证据不足。

## 运行条件

在 macOS 14.2 或更新系统上使用独占测试桌面。先冻结与发行包一致的候选二进制，并记录源码、二进制散列及环境。默认关闭执行记录。监督者可为同一二进制启用私有诊断，诊断不改变输入路线或功能。

单场景运行时可在校准前编译自有目标夹具，减少 Swift 编译对传感器采样的影响。下面给出 B03 的完整命令。使用与本次冻结源码匹配的夹具。报告会记录实际启动文件的 `fixture_binary_sha256`，用于复核。

```sh
cargo build --manifest-path cmd/dtw/Cargo.toml --locked --release
build="$(mktemp -d)"
xcrun swiftc -target "$(uname -m)-apple-macos14.2" -module-cache-path "$build/cache" \
  tests/fixtures/computer-use-app/macos/*.swift -framework AppKit -framework WebKit \
  -o "$build/ComputerUse"
python3 tests/acceptance/computer_use_acceptance.py \
  --dtw /absolute/path/to/frozen/dtw --scenario B03 \
  --fixture-binary "$build/ComputerUse" \
  --output /tmp/dtw-b03-fresh-001 --case b03-001 \
  --source-revision '<frozen-source-id>' --input-self-check
```

使用新的输出目录。去掉 `--scenario B03` 和 `--fixture-binary` 可运行 core 和 P01–P03。单场景预编译仅影响目标夹具，见证者仍独立构建和启动。所有试验都启动 `dtw mcp`，由平台优先使用后台路线。当前报告保留 `foreground_allowed: true`，以便和历史输入审计使用同一格式。旧报告可由 `input_impact.assess` 按采集时的策略复核。

如需先判断能否校准，可单独运行预检。

```sh
python3 tests/acceptance/computer_use_acceptance.py \
  --output /tmp/dtw-preflight-fresh-001 --input-self-check-preflight
```

预检会启动并置前自有见证窗口，读取指针、窗口栈和前台状态。**预检不校准指针、不移动指针、不发键、不运行目标任务。** 它与主动自检互斥。两个入口都要求独立观察器先记录唯一一次见证者激活及稳定的指针原点，再由见证者检查焦点、弹窗、实际命中窗口和上层遮挡。顶层 `can_calibrate` 仅表明当次检查和清理完成，不计入 P02。阻碍原因在 `evidence_gaps`。真实自检会重新执行全部条件，预检不会自动升级为主动自检。

见证窗口始终使用普通窗口层级。AppKit 命中位置与系统辅助功能命中的进程和窗口都必须属于当前见证者。系统光标需同时匹配专用层级及系统 WindowServer 可执行文件路径。目标点周围如有其他窗口，只检查至多两个恰好覆盖主屏的窗口。ScreenCaptureKit 仅对指定单窗的 8×8 点区域取原生 1× 或 2× 样本，逐个检查原始 alpha 字节，全部为零且检查前后窗口栈和进程生存期不变才允许继续。不会解析 RGB 或保存图像。权限不足、局部覆盖、格式未知和身份变化都会阻止输入，不主动请求权限。主动自检最多等待 50 ms 确认指针抵达目标，复核同一组条件后才发送配对测试键。

**自检会改变真实桌面。** 显式指定 `--input-self-check` 后，独立见证程序先取得自己的测试窗口，确认没有按住鼠标键或常用修饰键，将真实指针移动到自己的窗口内一次，再向自己的 PID 投递带标签的 F19 按下和释放。它不向全局注入键，不恢复指针。监督进程先核对窗口服务器的前台变化、指针起止位置及成对按键，成功后才标记正式测量起点。自检失败会保留证据并停止业务启动。省略该开关仅关闭主动自检，实际任务本身仍可能使用前台。此时可诊断业务与执行计数，P02 缺少校准，统一验收不会通过。

## 如何读报告

顶层 `report.json` 保留业务原始失败、清理结果、`execution_metrics`、`cursor_policy` 和各场景状态。`cursor/probe/report.json` 是业务运行原件，`cursor/report.json` 是监督进程关联后的记录。核验时重算判据，不信任缓存的 `assessment`。

| 记录 | 含义 |
| --- | --- |
| `cursor_policy.status` | `passed`、`failed` 或 `unknown`。未知映射到 P02 的 `inconclusive`，不能放行。 |
| `no_observed_interference` | 观察到位移、切焦点或错误投递则为 false。传感器未校准、时钟或归因证据缺失则不能推断无干扰。 |
| `calls` | 每个 exec 的真实指针变化区间、焦点变化次数、前台路线区间、键盘目的地、释放、证据缺口和违规。前台时长按允许或实际使用的前台路线区间求并集。 |
| `cursor_changes`、`focus_changes` | 正式期内整段采样记录的指针和焦点变化次数。同一变化跨越两个请求时只统计一次。 |
| `unattributed_changes` | 未能匹配到请求的指针或焦点变化，保留原始采样区间和前后状态。无法据此断定是脚本、应用还是用户造成了变化。 |
| `max_sample_gap_ms` | 实测相邻读取的最大时间包络。请求采样周期为 2 ms，间隔达到 50 ms 足以遮住整个校准静默期，视为证据不足。采样之间更短的变化仍可能漏检。 |
| `owned_inputs`、`native_input_counts` | 自有接收进程从启动至退出的完整输入日志与归因计数。每个事件只可归给一个相容、已派发的原生步骤。对照请求内记录和全程记录，另计焦点准备、见证者意外输入及未配对组。 |
| `N03/B03.business_metrics` | 夹具关闭后重新核对原生日志和保存计数、Web 日志和审核行。原始失败和迟到的写入同时保留。 |

两只观察器在采样期间向 macOS 请求精确定时，允许系统正常休眠。调度请求无法保证覆盖率。每次读取继续记录起止时刻，报告保留超限的最大实测空档。即使自检成功，正测期存在超限空档也不能放行。可省略自检参数，在全新自有夹具上诊断调度和日志问题。此类运行没有经过校准，不能补齐上一次测量的空档。

所有 P02 时间使用同机单调运行时间微秒。观察器在每次读取两侧打点。转移最早可发生在上次读取开始，最晚可发生在本次读取结束。只有整个变化区间都处于可证明的同一条路线内才予归因。合法前台位移可以停在终点，仍记为干扰。移走再移回保留两次变化。定向路线出现无法归因的位移、跨边界、缺日志、截断、无法证明的弹窗来源或未确认释放均不能通过。已证实的串键、接管后新增投递或未释放属于失败。复核历史禁止前台的报告时，前台投递也会判为失败。

监督记录的 `continuous.cursor` 和 `continuous.focus` 覆盖从 `self_check.reset_us` 到 `measurement_end_us` 的连续区间，包含首个请求前、请求间和末个回执后的静默期。判定器对照每个请求的前后状态和变化区间。跨段移走再移回仍记为两次未归因变化，结果为 `unknown` 且 `no_observed_interference` 为 false。缺少整段记录、仅有空脚本或取样不完整时无法证明无干扰。若有明确的用户接管时间，后续新输入即使来自另一个请求或连接也会阻断验收。这一规则只处理已记录的接管证据，不能推断所有用户行为均可被观测。

有前置关闭记录时，监督者先等待原 MCP 进程和原生 worker 全部退出，持续采样至少 100 ms，再主动关闭自有测试窗。正式观察终点固定在确认退出后 50 ms，另一半静默段继续检查边界。`supervisor_teardown` 单列整个尾段，要求同一运行、同一夹具进程、确认退出日志和完整采样。若关窗前已有未归因变化，或服务退出后指针移动，判为未知。监督者关闭自有测试窗时，前台目标先隐藏自己的窗口再退出。仅接受一次从已核实的目标转回原见证者的变化，多次切换或转往其他进程都判为未知。尾段焦点变化记入 `teardown_focus_changes` 并将无干扰结论置为 false。缺少前置标记时，完整观察一直覆盖夹具退出。任何阶段都不根据观察结果事后挑选安静区间。

校准键和正式输入分开记录。正式期内见证者收到输入会阻断验收。只有同一次原生调用内、同一自有进程生存期、单一主文档窗口中的配对事件可补充键盘收件和释放证据。多文档、外部应用或异步事件缺少这类证据时保留未知。焦点准备中的同窗非位置事件不能重复充当后续点击的释放证明。修饰键变化只能按同一键的配对事件辅助判断，不能据此证明物理键状态。成功的业务读回不会覆盖未知输入。这里只能证明采样覆盖内的现象，不能据此断言所有平台或所有窗口从未收到输入。

<a id="g08"></a>

## G08 遮挡下的后台点击

使用同一发行候选程序，在独占的 macOS 测试桌面上运行一次试验。每次试验都启动新的见证窗和独立计数器。见证窗必须在前，至少遮住目标 32 × 32 点，且不完全遮住它。点击前后各检查三个新样本，要求目标进程、启动时间、窗口号和遮挡关系保持一致，目标仍未激活。

在普通连接上只发一次指定的按钮点击。实际派发必须走已验证的语义或定向后台路线，不能有焦点准备、前台或物理路线。还要求计数器在派发开始后到原始回执之间只增加一次，清理成功，全程观测不到干扰。增量与输入事件自带的 `frontmost_pid` 必须逐条匹配已绑定的见证进程。复核时在 `raw.default.overlap.event_focus` 中保存这些采样，不用前后状态覆盖事件瞬间的反证。只有业务成功或仅收到拒绝都不能通过。

探针默认使用新连接直接点击。矩阵的热态试次在探针参数中加 `--start warm`，先在同一连接对已运行的自有目标做一次只读语义观察。再次确认遮挡、目标身份和初始计数后才允许点击。复核会对照两次请求的脚本摘要、执行标识和时间顺序，并要求首个请求没有输入、图片或焦点准备。冷、热试次都只启动 `dtw mcp`。

不带 `--input-self-check` 时仅做未校准诊断，业务仍可能改变前台。诊断遇到已观察到的干扰、覆盖缺口或清理错误会失败。即使命令退出码为 0，`diagnostic_completed` 也只表示诊断完成，不能用于放行。

路径沿用[验证指南](next-validation.md)中的目录。先做预检，再检查 `can_calibrate` 和桌面独占条件。

```sh
pre="$run_root/preflight"
python3 "$accept/computer_use_acceptance.py" --output "$pre" --input-self-check-preflight
```

仅在获准主动校准时运行下例。它会移动一次真实指针，并向见证窗投递一对 F19 按下和释放事件。中止时保留原件，不能用新一轮替换。

```sh
python3 "$accept/next_impact_probe.py" --dtw "$bin" --output "$run_root/g08-default" \
  --observer "$pre/cursor-observer" --focus-observer "$pre/focus-observer" --input-self-check
```

以下步骤只读原始记录，从采样、见证日志、MCP 帧、运行时记录和业务日志重建测量窗口。复核成功后在新私有目录写入 `audits.json`，其 `default` 对象对应[放行矩阵](next-matrix.md)的 `raw.default`。这些材料含本机窗口和进程标识，不发给模型。

```sh
python3 "$accept/next_impact_evidence.py" --dtw "$bin" \
  --default "$run_root/g08-default" --output "$run_root/g08-review"
```

## D01 复算

输入审计监督者向子进程提供 `DTW_ACCEPTANCE_RUN_ID`。共享的 Unix 启动器为每条连接分配全新的 `execution-trace/events.jsonl`，将绝对路径和运行标识分别传入 `DTW_EXECUTION_TRACE_FILE` 和 `DTW_EXECUTION_RUN_ID`。Windows 缺少等效的权限证明，不写该记录。私有父目录权限为 0700，文件不能已存在。诊断标识及文件路径不接收来自脚本的值。原始 MCP 帧、观察器输出和夹具日志仅供测试监督者使用，不提供给执行任务的 Agent。

- 按运行、连接、执行 ID、递增序号和调用号核对 trace。每次执行都要有独立的清理记录和完整结束标记。写动作还须核对 JSON 模式下 `_meta` 中的执行 ID、效果摘要与实际回执。`script_host_calls` 只数真实跨桥调用，包括 `scene.after`。控制流里从未进入的分支不计数。同一原始回执只计一次，新执行 ID 各计一次。已知请求、连接或派发证据不一致时，重复回执不能用于复算。
- `read` 是与脚本读取直接对应的首次原生读取。`refresh` 分别计入额外解析、翻页、复核及自动读回。按桥操作和原生读取类型分别汇总。内部焦点准备单独判定，不能冒充没有前台占用。
- `execution_trace.phase_us` 按相位取时间区间并集。等待、原生调用、编码、清理和首尾相位可能重叠，不把这些时长相加。直接 MCP 往返另计 `mcp_exec_us`。缺少独立记录的模型等待保持 null。
- `duplicate_business_writes` 只统计每个应写一次的业务键多出的次数。非目标键、禁止写入和遗漏分别统计。日志不完整时计数为 null。控制台的派发次数不能替代业务日志。
- `current_real_app_tasks.py --execution-trace` 可要求当前真实 Agent 任务收集运行时计数。Chrome 的独立库存保存日志另行计数。MCP 字节、出图数与像素和模型实际收到的输入分开。可经 `current_task_metrics.metrics(..., host_exposure=...)` 传入宿主针对每次 exec 的有序记录，字段为 `agent_call`、`execution_id`、`images`、`image_pixels`，及可选的 `tokens` 与 `tokenizer`。无宿主记录时送模量为 null，混合 tokenizer 或输出格式不汇总 token。

合成测试可直接运行，不会启动 GUI 或模型。

```sh
python3 -m unittest discover -s tests/acceptance -p 'test_computer_use_impact.py'
python3 -m unittest discover -s tests/acceptance -p 'test_computer_use_evidence.py'
python3 -m unittest discover -s tests/acceptance -p 'test_current_real_app_tasks.py'
```

macOS 上另可单独编译合成窗口和透明度反例。该测试不启动应用或读取桌面。

```sh
build="$(mktemp -d)"
xcrun swiftc -target "$(uname -m)-apple-macos14.2" -module-cache-path "$build/cache" \
  tests/fixtures/computer-use-app/macos/WitnessVisibility.swift \
  tests/fixtures/computer-use-app/contracts/WitnessVisibilityTests.swift \
  -o "$build/visibility-tests" && "$build/visibility-tests"
```

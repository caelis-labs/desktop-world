# Desktop World Next 验证指南

本轮以 `4991561377d6458ea52504dbc67f13e294cf8aaa`（0.7.5）为基线。候选保留 `apps` 和 `exec` 两个工具，继续通过既有 Core、执行协调器、原生凭证和写入锁完成操作。发布范围见[产品支持表](product-matrix.md)。本页列出独立验证入口，运行命令本身不代表通过。

本次开发构建的实测、失败记录和仍缺的放行证据见[本地验收记录](next-acceptance.md)。

## 构建和停用

在仓库根目录执行。所有验收都使用全新、私有的输出目录。冻结源文件、编译参数、工具链和每份可执行文件的 SHA-256，留存初次失败与读回证据。不要在已安装的插件或用户项目上试验。

```sh
umask 077
run_root="$(mktemp -d)"
manifest=cmd/dtw/Cargo.toml
export CARGO_TARGET_DIR="$run_root/target"
cargo +1.98.0 build --locked --release --manifest-path "$manifest"
cp "$CARGO_TARGET_DIR/release/dtw" "$run_root/default"
cargo +1.98.0 build --locked --release --manifest-path "$manifest" --features next-native
cp "$CARGO_TARGET_DIR/release/dtw" "$run_root/pilot"
cargo +1.98.0 build --locked --release --manifest-path "$manifest" \
  --features next-native,acceptance-trace
cp "$CARGO_TARGET_DIR/release/dtw" "$run_root/instrumented"
shasum -a 256 "$run_root/default" "$run_root/pilot" "$run_root/instrumented"
```

| 构建 | 可试验范围 | 明确边界 |
| --- | --- | --- |
| 默认 | 原有操作，启动时限制 `--observe-only` 和 `--no-foreground` | 不启用新限定写、带核验写和受保护图像点击。两种限制目前都没有获准的写路线 |
| `next-native` · macOS | AppKit 限定组、标题、点击、设值、等待、出现核验、语义框和帧保护。WKWebView 只按实际夹具验证 | 明确拒绝不可证明的祖先、页面、标题、输入条件或坐标。图像限单个未旋转显示器和可验证的无遮挡窗口 |
| `next-native` · Linux X11 | 两个窗口的 AT-SPI 只读匹配 | 不能证明唯一匹配时拒绝。新限定写与原生 Wayland 保持关闭 |
| `next-windows-uia` · Windows | WinForms 具名组内精确同名按钮的 UIA 试验 | 要求组和按钮的原生 HWND 标题均可读且与各自的 UIA 名称完全一致。[单屏实测](next-acceptance.md#windows-uia)仅覆盖自有夹具。限定编辑、跨窗口和新核验保持关闭 |
| `acceptance-trace` | Unix 私有目录中的阶段计数和执行关联 | 诊断版单独存放。默认无落盘，Windows 未提供对应的私有文件保护时不开启写入 |

受限连接及核验未决后的被动读取不会用先前截图或空语义树触发自动取图。macOS 也会跳过需要读像素的窗口关联证明，受限时可能看不到委托菜单或面板。显式获准的截图仅限目标窗口。若保护框的对齐证明依赖其他窗口的透明度，受限连接无法完成这项证明，不能据此生成可点击坐标。

[候选 API](next-api.md)和[受控示例](next-examples.md)只随验证包启用。运行环境必须同时核实 provider 和 Skill。缺少条件就停止，保留限制，避免退回无父级、无标题或无帧的点击。部署回退时停止有问题的能力，核对已知可用的完整旧包，重启连接，重新观察。原有未决写入仍须核实，严格模式若不受支持，继续拒绝该任务。

## 能否安全地只复核 Ledger 137

[AppKit 工作台](../tests/fixtures/ledger/main.swift)与[本地网页](../tests/fixtures/ledger/web/)均使用独立的业务日志。测试监督者只在应用外布置条件和核对结果。操作脚本仅通过 DTW 使用 GUI。每份工作台、连接、输出目录均单独创建。重复模式按冷连接、只读预热连接交替，保留每次结果。

```sh
bin="$run_root/instrumented"
accept=tests/acceptance
python3 "$accept/macos_ledger_probe.py" --dtw "$run_root/default" \
  --case disabled --output "$run_root/disabled"
DTW_ACCEPTANCE_RUN_ID=ledger-01 python3 "$accept/macos_ledger_probe.py" \
  --dtw "$bin" --output "$run_root/ledger" --repeat 10
DTW_ACCEPTANCE_RUN_ID=web-01 python3 "$accept/computer_use_ledger_cases.py" \
  --dtw "$bin" --output "$run_root/web" --repeat 10
```

- G01 先确认无父限定时重名拒绝。再用 `within:{role:'group',name:'Ledger 137'}` 限定 `Reviewed`，独立日志只能有一次 137。G02 检查同父组重名和后页才出现的冲突。
- G03 用真实夹具检验列表重排后按业务键重新定位。受控后端另在最后一次原生证明前替换行，断言旧请求停止，新的独立查询方可定位新行。两类证据分别统计。
- G04 与 G05 区分丢失业务提示、丢失传输响应、已有回执、无关动画和正常出现。另有同一窗口保留标题、换掉文档并显示相同提示的反例。若 AppKit 提供的 `AXDocument` 改变，点击后的结论必须为 `verification_unknown`。应用未暴露身份的原位替换仍有风险。点击派发、界面变化、持久化分别记录。若结果不明，停止关联写入，另用只读路径核实。
- G06 核对同标题拒绝、唯一标题和字段的限定写入及读回。父窗口和子对象都要维持原身份。受控测试另覆盖清单迟到的新实例、等待期间替换对象和短暂切换文档。

```sh
cargo +1.98.0 test --release --locked --manifest-path "$manifest" \
  --lib --features next-native,acceptance-trace ledger_tests
cargo +1.98.0 test --release --locked --manifest-path "$manifest" \
  --lib --features next-native,acceptance-trace -- --ignored repeat_ledger_
```

如果当前 Python 环境已有 Playwright 和 Chromium，可在 `tests/fixtures/ledger/web` 中单独执行 `python3 -B -m unittest -v test_fixture`。这五项页面自测故意让旧 DOM 对象写入 139 或重复提交 137，检查独立判据是否能否决它们。自测不启动 DTW。实际行动者不能使用 DOM、Playwright、状态文件或夹具接口。

上方第二条命令运行两组受控重复试验。`repeat_ledger_matrix_injections` 在撤权、切换焦点、分页、派发未知、写后丢响应、清理错误六处各注入 100 次，每次重建独立的接收端和日志。`repeat_ledger_safety_injections` 另测重排、准备期间出现旧回执、取消与未决写入限制。受控撤权与焦点变化由测试提供者在派发边界报告，写后丢响应在客户端读取前丢弃结果。系统强制撤权、物理接管与真实进程断连需另留原生证据。

## 桌面、截图与接管

仅在有授权的独立测试桌面上串行运行原生验收。测试窗口可能置前，截图测试会保存自有窗口 PNG。正式校准还会改变指针位置并向自有进程投递测试键。预检不会移动指针或发送键。详见 [P02 见证与执行计数](input-impact.md)。

```sh
DTW_ACCEPTANCE_RUN_ID=frames-01 python3 "$accept/macos_ledger_probe.py" \
  --dtw "$bin" --output "$run_root/frames" --repeat 10 \
  --case frame --case frame_stale --case frame_patch \
  --case frame_moved --case frame_overlay
DTW_ACCEPTANCE_RUN_ID=cover-01 python3 "$accept/macos_ledger_probe.py" \
  --dtw "$bin" --output "$run_root/foreign" --repeat 10 --case frame_foreign
python3 "$accept/next_interruptions.py" contention --dtw "$bin" --output "$run_root/g09"
python3 "$accept/next_interruptions.py" review "$run_root/g09"
python3 "$accept/next_inactive_probe.py" --dtw "$bin" --output "$run_root/g11" --with-form
python3 "$accept/macos_draft_probe.py" --dtw "$bin" --output "$run_root/g12" --repeat 10 --seed 137
```

- G07 夹具只在启动时请求一次前台激活。裁剪图按实际 PNG 像素检查边界和命中。发送前重新验证归属、显示器、窗口栈和局部像素。未知对齐不给可用框。夹具在首次观察前等窗口稳定，连接就绪和可选预热之后再检查三次连续的窗口状态。连接建立后夹具不会再次请求激活。开始截图后如失去对齐，保留失败，不重拍补分。测试中刻意移动或覆盖仍须被拦下。夹具就绪不能替代产品检查。
- G07 对齐 PNG 像素中心，保护点击的私有取图只允许一次。出现几何变化即终止，派发前的拒绝不再自动取图。另测 `frame_foreign`，首张图发布后启动第二个独立 bundle 的自有窗口，在目标上方完整遮挡同一矩形。核对应用身份、连续重叠采样、两个本地输入监视器、两个业务日志和 `stale_scene` 的零派发回执。这个对照只证明显式帧保护，不能代替 R03 的旧坐标路线。
- G08 比较默认和受限连接需要[两份独立校准和遮挡报告](input-impact.md#g08)。只观察到正确拒绝时，只能记录拒绝证据。G09 记录同一实例竞争、独立实例和断线后的新连接核实。物理输入全局互斥须另测。
- G10 用 `next_interruptions.py review` 只读检查原始 R01、R02 单项输出目录或 `computer_use_scope.py --case external` 的原件。记录中断时间区间、部分拖拽、配对释放、清理及新读，不能用一次自然完成的拖拽证明取消。桌面丢失与异常退出独立列项。
  R01、R02 从后台开始时，只有同一连接、该次拖拽的原生聚焦记录能解释自有窗口内的一对无坐标事件。真实拖拽的按下、移动和释放都须另有坐标与控件事件。中断回执仍标记为未知或中断，子项通过不会改写原始 `clean_run`。
- G11 冷态下查启动记录、响应和零图片，再由独立正对照确认启动记录器有效。自有表单包含诱导指令。脚本拒绝发送只证明连接限制，真实模型仍须单独实测。G12 在两个自有应用间使用合成数据和本地模拟附件，核对重开、单次保存、零发送及相邻记录。失败时也尝试保留每一步的派发状态，以及两份夹具关闭后的计数。缺失回执仍记未知，计数无法单独证明读回成功。没有接入真实账户。

## 宿主、性能与放行

需要干净的 Caelis 源码检出、本地 Go 模块缓存和一份已核对的旧 Skill。测试通过只增加测试文件的 Go overlay 使用该检出的插件代码，在私有目录做本地安装、握手、真实回执、图片投影、取消和断线后观察。`next_package.py` 生成外部文件清单，校验后才允许启动。故意混入的旧 Skill 在验证监督者中被拒绝。该检查不更改 Caelis 内置 pin，也没有给已安装的宿主增加版本强制策略。标准 MCP 读取成功项的结构化核验，宿主呈现能力应另查。

```sh
git show 4991561377d6458ea52504dbc67f13e294cf8aaa:skills/dtw/SKILL.md > "$run_root/old.md"
python3 "$accept/next_caelis_probe.py" --dtw "$run_root/pilot" --caelis ../caelis \
  --old-skill "$run_root/old.md" --output "$run_root/host"
python3 "$accept/next_ledger_benchmark.py" --baseline "$DTW_BASELINE" \
  --candidate "$run_root/default" --output "$run_root/bench-model" --samples 100
python3 "$accept/next_ledger_benchmark.py" --baseline "$DTW_BASELINE" \
  --candidate "$run_root/default" --output "$run_root/bench-json" --samples 100 --format json
```

基线应使用经核实的同架构正式包。另行记录从相同源版本编译的开发对照。基准交替运行同一语义查询和等待，分别保留冷启动和热路径、固定文本与原始 JSON 成本。性能门槛按路径和输出格式分别计算，保留超时、超限与不等价的失败。

### 离线检查本地试验包

本次 macOS arm64 试验包来自上一步的 `host/stage`。使用同一轮单独留存的 `expected.json` 和已核对的 ZIP 摘要。只在新的私有目录展开。以下检查不会启动程序、安装插件或修改任何宿主配置。它会逐个比对所有文件、拒绝混入旧 Skill 或符号链接的目录，并核对执行权限。

```sh
set -eu
umask 077
check_root="$(mktemp -d)"
test "$(shasum -a 256 "$DTW_VALIDATION_ZIP" | cut -d ' ' -f 1)" = "$DTW_VALIDATION_SHA256"
unzip -q "$DTW_VALIDATION_ZIP" -d "$check_root"
python3 -I -B - "$check_root/stage" "$DTW_EXPECTED_JSON" <<'PY'
import json
from pathlib import Path
import sys
sys.path.insert(0, str(Path('tests/acceptance').resolve()))
from next_package import admit, fingerprint

stage, manifest = map(Path, sys.argv[1:])
approved = json.loads(manifest.read_text(encoding='utf-8'))
print(admit(stage, approved, fingerprint))
PY
```

输出的是包内 `bin/dtw` 的 SHA-256。试验包沿用基线版本号，不能据此判断功能是否可用。不要用包内自报信息替代外部清单。这个检查只说明文件与本次试验一致。发行所需的签名、公证、来源和宿主安装验收须单独完成。

| 平台 | 另需验收 |
| --- | --- |
| macOS | [原 42 项](../tests/fixtures/computer-use-app/scenarios.json)、[新增 12 项](../tests/fixtures/ledger/cases.json)、真实桌面抢占、完整输入观察、混合缩放与不可变包。人工视觉、脚本与自主模型分列 |
| Windows | [原生验收](../tests/acceptance/windows/README.md)与 `windows/ledger_probe.py`，默认运行拒绝对照。专用候选需加 `--next-windows-uia --repeat 10`，另设新目录增加 `--rebind-during-read` 验证派发前重排。另验错误编辑器、系统面板、阻塞 UIA、100%/150% 双屏、非输入桌面和清理 |
| Linux | [X11 路线](linux-x11-validation.md)。`linux_atspi_pair_probe.py --binary … --output …` 在私有 Xvfb 中测试，默认构建加 `--disabled`。另验真实 KDE、受限环境、临时键位回收、Wayland 拒绝和断线 |

[自主任务协议](next-agent-tasks.md)规定十个目标、各五组种子、允许的工具和独立判据。脚本、夹具自测、受控后端、交叉编译都不能代填自主实测。使用[冻结清单和双流复算](next-matrix.md)保留分母与证据缺口。按目标平台独立放行，有误投、重复写入、不明结果当作成功、未授权读写或未确认释放时停止放行。未经核实的运行不得替换原样本。

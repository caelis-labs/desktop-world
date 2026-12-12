# macOS 电脑操作优化与验收

2026-12-12 在 macOS 27.2.1 arm64 上验证。首轮开发候选的 SHA-256 为
`9a627d833dabe4f4469125ef26922ee5229fb9f6fd738af3bdc56629d7699faf`。
以下结果适用于本地源码构建。对照项目用于选择设计，没有做跨项目速度或成功率排名。

## 与社区实现的对照

| 参考 | 可借鉴的做法 | DTW 的取舍 |
| --- | --- | --- |
| [Cua Driver 的执行流程](https://github.com/trycua/cua/blob/main/docs/content/docs/cua-driver/concepts/how-cua-driver-works.mdx) | 根据目标能力优先使用后台路线，单独核验动作结果 | 自动优先后台，必要时才用前台或真实指针。对同一实例的写入协调覆盖一次脚本中相邻动作之间的空隙。 |
| [Peekaboo 的界面观察](https://github.com/stanchan/peekaboo/blob/main/docs/commands/see.md) | 用快照和控件标识衔接观察、点击与输入 | 沿用 DTW 的窗口内 ID，键入前重新核对原生对象、归属和焦点。控件读取不为暴露隐藏输入框而自动点击网页。 |
| [agent-browser 的快照引用](https://github.com/vercel-labs/agent-browser/blob/main/skill-data/core/references/snapshot-refs.md) | 按交互性压缩初次观察，使用短引用操作控件 | 增加按需控件视图和分页上限。普通视图保留静态文本，供检查错误、确认消息和回执。 |
| [Cua 的锁屏问题记录](https://github.com/trycua/cua/issues/5482) | 屏保或锁定可能让应用仍在运行，辅助功能窗口列表却变空 | 读取前后检查会话，阻止新的输入，保留已派发证据和配对释放。按需使用 [Apple 限时电源请求](https://developer.apple.com/documentation/iokit/1557078-iopmassertioncreatewithdescripti) 减少空闲息屏。 |

## 模型如何少走弯路

仍只暴露 `apps` 和 `exec`。从 `apps` 复制应用标识，每次 `exec` 只操作一个应用。详细用法见[随包 Skill](../skills/dtw/SKILL.md)和[方法参数](../skills/dtw/API.md#methods)。

| 当前目标 | 建议操作 |
| --- | --- |
| 知道字段名称并要完整替换 | 用严格定位器的 `setValue` 和 `waitFor({value})`，无需先点字段。另查保存结果。 |
| 依赖键盘事件 | 同一脚本内用 `await field.click()` 和 `await app.typeText(text)`。语义点击确认焦点后自动检查接收者，中间可执行 `META+A`。 |
| 在复杂界面找入口 | `await app.look({interactive:true,limit:20})`。只提供 `showMenu` 的静态行被过滤，空页不自动附图。用 `await app.look({cursor:page.semantics.next})` 续读，游标保留筛选和页大小。 |
| 查文本或验证保存 | 用 `look({text})`、`look({role,text})` 或 `readText({target})`。控件视图可能省略业务回执。 |
| 等待导航和弹窗 | 已知目的标题时用 `app.wait({title,window:'stable',timeout_ms:10000})`。检查返回窗口，再处理确实存在的遮挡。新建窗口用 `waitForNewWindow()`。 |

分页上限为 1–80。页内只有一项不能证明目标全局唯一。筛掉的重复身份仍影响旧 ID 复用。遇到 `focus_changed`、中断或未知派发，先检查字段已有内容和动作回执，再决定下一步。

## 模型负担审查

主入口 Skill 从基线 `929189c` 的 2,996 字节缩至 1,881 字节。上一轮候选为 3,809 字节。默认路径只教观察、执行和核验，坐标裁剪、参数边界和异常恢复细节留在按需查阅的文档里。

| 原本要由模型处理 | 当前默认行为 | 仍需模型决定 |
| --- | --- | --- |
| 为每个动作选择焦点或后台策略 | DTW 自动选择可用路线，同一实例写入冲突会在派发前拒绝 | 用户是否正在操作同一内容，当前动作是否合适 |
| 找出编辑框，再把 ID 传给每一步 | 严格定位器确认唯一字段，语义点击确认焦点后，自动约束同一脚本紧接的键入 | 选择业务上正确的字段，决定完整替换还是触发键盘事件 |
| 猜测点击后要等多久 | 已确认编辑框或随后全选成功时跳过通用等待。其他可能切换焦点的快捷键保留原有等待 | 指定何种窗口、字段值或业务结果代表任务完成 |
| 焦点被抢后判断是否已向邻居写入 | 输入前及后续按键按下前复核接收者，冲突则停止，保留已发生动作的证据 | 若发生部分输入，检查实际内容及提交状态，避免重复执行 |

以下脚本在一个 `exec` 内完成需要键盘事件的编辑。

```javascript
const note = app.getByRole('text_field',{name:'Native note',exact:true});
await note.setValue('');
await note.click();
await app.typeText('Desk中文');
await note.waitFor({value:'Desk中文'});
```

坐标点击、切换字段、Tab、跨脚本操作不自动沿用旧编辑框。已知 ID 仍可显式传给 `typeText({target,text})`。自动核对只在原生点击已确认 `element_focused` 时成立。模型需要认识当前任务的结束条件，仍需独立核验保存或提交。

## 实窗结果

### Chrome 多步任务

B01 使用独立 Chrome 副本、新配置目录和本机回环网页。各次运行均通过业务状态核对多语言笔记只保存一次、加载长目录后第 137 项只触发一次。测试串包含中文、重音字符、阿拉伯文及 emoji。光标审计未检测到物理指针移动。

| 执行方式 | `exec` 次数 | JS 输入字节 | MCP 文本字节 | 返回图片数 |
| --- | ---: | ---: | ---: | ---: |
| 上轮候选，轮询到首个窗口，按截图选点 | 14 | 1,124 | 22,587 | 3 |
| 上轮候选，等待文档标题稳定并显式传回编辑框 ID | 10 | 899 | 21,173 | 0 |
| 当前候选，等待文档标题稳定，全选后直接键入 | 10 | 869 | 21,173 | 0 |

前两行使用同一候选 `622f5386`。首轮窗口标题仍为“无标题”，随后弹出翻译窗口，助手查看 DTW 截图并选点。等待文档标题稳定的脚本可发现并关闭翻译窗口，直接取得目标字段。当前候选减少了重复传参，调用次数与上轮语义脚本持平。各轮均只执行 B01 和指针审计，其余 40 个基准项目未运行。

数据来自测试客户端 `mcp.jsonl`。按 UTF-8 分别统计 `arguments.source` 与 JSON 模式 `content[].text`，图片只计张数。页面启动时序和机器负载不同。中间版本与最终版本的全选和文本输入路由记录间隔分别为 1.91 和 1.10 秒，整段编辑调用分别为 3.44 和 4.03 秒。这些单次记录不能证明总体提速或成功率变化。

### 同一 AppKit 窗口的默认模型输出

| 查询 | JS 输入字节 | 模型文本字节 | 相对完整页减少 |
| --- | ---: | ---: | ---: |
| `await app.look({full:true});` | 28 | 3,341 | — |
| `await app.look({interactive:true});` | 35 | 1,625 | 51.4% |
| `await app.look({role:'text_field'});` | 36 | 1,004 | 69.9% |

三次查询均包含目标和相邻文本框，均未附图。这里统计默认 MCP 文本展示，区别于上面的 JSON 模式。切换查询会建立新的输出基线，后续同一查询仍可返回增量。

### 共享桌面、原生输入和锁屏

- 两个独立 MCP 服务操作同一后台 AppKit 实例。一个脚本完成清空、点击、中文键入、等待值匹配和提交。应用日志确认只提交一次，相邻字段保持原值。前台和后台模式分别验证了向未聚焦邻居键入会被拒绝。
- 同一表单任务中，原先手写筛选、取 ID 并逐步传回字段的脚本为 784 字节，改用严格定位器和自动核对后为 400 字节。各用一次 `exec`，实测分别为 4.79 和 5.99 秒。脚本长度包含缩进，缩短也受示例写法影响。
- 另一个实窗用例由应用在点击成功后主动把焦点移到相邻字段。脚本直接调用 `app.typeText(字符串)`，DTW 返回 `focus_changed`，没有发出按键，两处字段都保持原值。
- 另一服务在首个脚本写入后、结束前尝试覆盖同一实例，得到 `native_input_busy` 和 `not_dispatched`。前一脚本结束后写入成功。独立前台窗口在观察期内未收到键鼠事件。660 次采样中前台应用和指针变化均为零，最大间隔约 29 毫秒。采样不覆盖两个采样点之间的全部变化。
- AppKit 和 WKWebView 另有 11 个定向场景通过，涵盖同名消歧、字段启用等待、原生及网页赋值、滚动与拒绝路径、菜单、选项和新窗口。曾发现焦点提示让原生页达到 12,301 字节，超过 12,288 字节校验上限。修复后先预留提示空间，剩余元素进入下一页。
- 只读查询和空闲连接未持有防息屏请求。输入脚本执行时系统能看到请求，正常结束后同一进程仍存活且请求已释放。取消执行后该进程退出，请求已释放，原 MCP 连接可以重新读取。未等待 120 秒系统兜底超时。锁定、断开控制台及登录未完成使用合成会话数据测试。没有实机触发锁屏、睡眠或用户切换。锁定字段未公开，不能保证每种屏保和系统版本都能识别。

## 共享 Mac 的默认行为

[标准 MCP 示例](examples/mcp.json)和[插件入口](../plugins/claude/.mcp.json)都只启动 `dtw mcp`。无需额外的环境变量或路由参数。[宿主集成](harness-integration.md#sharing-a-mac)说明了连接与操作系统的边界。

- 有可用后台路线时优先使用。任务确实需要前台时仍可能激活应用或移动真实指针。应用也可能自行置前。用户、旧版本和其他自动化工具不受 DTW 写入协调约束。
- 仅在输入期间短暂申请防息屏，正常结束或进程退出时释放。系统超时上限为每个工作进程 120 秒。只读观察和空闲连接不申请，模型两轮调用之间仍可能自然锁屏。
- 发现 `screen_locked` 或 `desktop_unavailable` 时停止，用户恢复会话后重新读取。没有解锁、绕过认证或在锁屏内继续完成任务的能力。

## 审查后的回归验证

修复候选的 SHA-256 为 `a8424e34b946a683576cd0259b302e3b4ff79a8279fa5119df4f8155b7a5baa7`。以下结果来自同一台 Mac 的自有 AppKit 窗口和受控后端。前文的性能、输出大小和 Chrome 数据保留首轮口径。

- 后台编辑器确认聚焦后，测试应用关闭最后一个窗口。随后 `app.keypress('META+A')` 返回 `focus_changed / not_dispatched`。目标应用没有按键事件，前台见证窗口没有收到事件。共享桌面测试的 1,061 次采样未见前台应用或指针变化。受控后端另验证了没有固定编辑器时仍可用无窗口快捷键新建文档。
- 前台应用在收到 Command 按下事件时把焦点交给相邻输入框。首轮日志随后出现 A 按下和释放。修复后只出现 Command 释放，修饰键状态归零。回执为 `focus_changed / unknown`，并说明只发出了修饰键。焦点稳定时，⌘A 和输入能替换原字段内容。主键前的复核最多分配 100 毫秒，AX 读取与系统按键派发仍是两次独立操作。
- `look({role:'text_field',text:'Native note',limit:1})` 的第二个控件可用续页 ID 点击，再用同一 ID 读回 `neighbor`。受控后端还验证了缓冲控件与新读取的控件一起返回时的行为。原生对象标识在同页或跨页重复时，DTW 都会拒绝续绑。

修复后源码检查、823 项 Rust release 测试（库 810、命令行 10、MCP 3）、Swift 输入与清单检查和 8 项工作进程收尾测试均通过。

## 复核

首轮 `sh scripts/check-source.sh` 通过。宿主上的 Rust release 测试通过 820 项，其中库测试 807 项、命令行测试 10 项、MCP 测试 3 项。Swift 原生输入和窗口清单检查通过，8 种原生工作进程收尾用例通过。受限沙箱拦截了本地套接字和部分 Swift 宏编译，相关检查在宿主重跑。

以下实窗测试需已授权且空闲的解锁 Mac，会启动并关闭测试窗口。每次使用新目录。Chrome 若需要外部选点，按该轮截图请求核对图像及坐标。测试使用固定脚本与独立结果检查，未做真实模型自主规划、线上账号、发布包或其他平台验收。

```sh
cargo +1.98.0 build --release --manifest-path cmd/dtw/Cargo.toml --locked --bin dtw
binary="$PWD/cmd/dtw/target/release/dtw"
out="$(mktemp -d /private/tmp/dtw-macos.XXXXXX)"
for scenario in shared_desktop targeted_text idle_display; do
  python3 tests/acceptance/macos_owned_gui_probe.py --dtw "$binary" --case "$scenario" --output "$out/$scenario"
done
python3 tests/acceptance/macos_owned_gui_probe.py --dtw "$binary" --output "$out/appkit" \
  --case locator_clicks --case native_setter_and_wait --case web_setter \
  --case target_scroll --case target_scroll_refusals --case invoke_menu \
  --case select_option --case select_option_refusals --case select_web_option_refusal \
  --case show_menu --case wait_for_new_window
python3 tests/acceptance/computer_use_acceptance.py --dtw "$binary" --scenario B01 --output "$out/chrome"
```

# Orchestrator Web

本机网页工作台，复用原 Orchestrator 数据。一个 Orchestrator 使用一个目录，可关联多个
工程，每个工程可使用多个 Agent。这里不替换桌面终端，也不自动启动 Agent。

## 启动

在仓库根目录运行：

```powershell
cargo run -p muxdock-orchestrator-web
```

产品使用时不需要单独运行这个命令：打开 MuxDock 左侧 Orchestrators 后，桌面进程会在自身内部启动
loopback Axum 服务并打开浏览器。服务与 MuxDock 一起退出，管理凭据只存在于本次进程。

下面的命令仍保留为开发和 HTTP smoke 验证入口。用浏览器打开输出的完整本机地址；它包含本次服务的本机管理凭据，不是分享链接。Ctrl+C 关闭此独立验证服务。

默认使用 MuxDock 已有 Orchestrator 索引和 Projects 目录表，不读凭据或恢复会话。
可在网页创建 Orchestrator（填写本机绝对目录），关联已在 Projects 登记的工程。
打开一个已有 Orchestrator，也可直接指定它自己的目录：

```powershell
cargo run -p muxdock-orchestrator-web -- --orchestrator-directory D:\git\my-orchestrator
```

独立验证可指定 `--registry <绝对索引目录> --projects-file <已有 v2 projects.toml>`；它不会被正式安装包使用。
`--orchestrator-directory` 与 `--registry` 互斥；`--port 0` 是默认随机本机端口。
不接受外部监听地址，未实现远程访问或多人权限。

## 当前可用

- 新建 Orchestrator、选择已登记的 Orchestrator、关联工程。
- 查看目标、任务、工程、消息与原 Run 详情。
- 保存 Goal；新建 Task 只需一句任务描述，工程自动选中且可切换，其他内容按需补充。
- 修改 Task、记录后续消息、处理问题并保存答复。
- 新建 Task 时选择执行 Agent（默认自动选择），保存后自动安排；查看执行记录、取消未启动的准备并显式收取原 Run 回执。
- 导出完整或明确拒绝的只读 HTML 进度快照；文件可用浏览器打开并手动分享。
- 原请求 ID/ticket 的显式重试、版本冲突拒绝；不会自动重复提交不确定保存。

页面展示的是已保存状态。保存任务或答复不表示已派发、Agent 已消费、开始执行
或任务已完成。原生自动派发、完整停止、实时协作、远程控制继续由原计划推进。
快照包含 Orchestrator 名称、工程 ID、目标、任务及验收文字；导出前确认这些文字
适合分享。快照不实时更新，不含操作权限。

创建 ticket 保留在本次服务内。服务重启后丢失的 ticket 不能自动补造；先核对
原 Orchestrator 目录。规划和消息的已保存 ID 可由原账本恢复，浏览器不会自动重发。

## 验证

```powershell
node --test crates/muxdock-orchestrator-web/tests/model.test.mjs
cargo nextest run -p muxdock-orchestrator-web
python crates/muxdock-orchestrator-web/tests/http_smoke.py --executable <built-exe> --output-root <new-owned-evidence-directory>
```

HTTP smoke 需要 Node，直接调用网页任务转换函数来核对真实保存、修订与重开。
只建立自有数据和两个受控网页进程，每次启动30秒、请求10秒、退出10秒
有界；不创建 Agent。完整 Rust 检查见根目录 CONTRIBUTING.md。

设计记录：ADR-0148（接入决策）、ADR-0149（原写服务 home 修复）。


兼容说明：产品原名 Manager。已有 `.muxdock/manager.json`、`manager-*` ID、
账本、项目关联和原 MCP 工具名保持兼容。网页仍接受旧的 `--manager-directory`
参数；新说明使用 `--orchestrator-directory`。名称变化不要求移动或重建目录。


## 项目资料 / 记忆导入

在“工程”中点某个已关联工程的“项目资料”：

1. 首次点“添加资料”，查看工程中的记忆和文档，勾选需要的内容后保存。
2. 平时直接搜索和查看当前资料；源文件改动后点“更新资料”。
3. 要添加其他目录或缩小查找范围，再打开“资料来源”。
4. 需要找回旧内容时打开“历史记录”，按保存时间查看；不需要管理导入版本。

原文件保持不变，内部自动保留快照和来源。网页服务重启后读取已保存内容；
查看资料不会自动扫描、更新源文件或启动Agent。

首版支持Local工程与UTF-8 Markdown/text，常用来源包括AGENTS.md、CLAUDE.md、
MEMORY.md、README.md和docs/doc/memory目录；不自动读取全局Agent私有数据库。
每个文件最多128KiB、每次导入总文本512KiB、最多64个来源；扫描深度6、每个根
目录2048个目录项，触及扫描限制会明确提示列表可能不完整。每项目保留最多32次
导入，整个知识记录最多16MiB，超限明确拒绝，不静默删历史。

检索是本机按行、忽略大小写的关键词匹配；多词需在同一行匹配，最多返回32个
来源并给出版本、hash、行号和片段。完整内容通过来源详情读取。没有调用模型、
embedding服务或启动Agent，不把“已导入”当作“已充分了解项目”。

原有只读MCP manager_read新增project_context视图，例如：

```json
{"view":"project_context","project_id":"<linked-project-id>","query":{"kind":"sources"}}
```

拿到版本与来源ID后可用kind=source读取，或kind=search搜索；两者都要求显式
revision。MCP不提供文件扫描/导入写权限，来源目录身份等内部数据不暴露。

设计记录：ADR-0151（项目资料契约）。

## 简单创建任务

点“新建任务”，写一句要做的事，然后点“创建任务”。工程默认采用当前任务列表
筛选的工程，没有筛选时采用第一个已关联工程；多工程时可在表单中切换。

“更多设置”里的关联目标、工作范围和验收条件都可不填。留空时按任务描述限定
工作范围，要求提供结果和验证说明，并等待人工验收。已有任务的要求会保留，
需要时再展开修改。保存会自动请求桌面 MuxDock 为该 Run 新建会话；网页进程不会自己启动 Agent。桌面宿主不可用时会明确停在等待状态。

设计记录：ADR-0152（任务输入约定）。

## 自动安排任务

新建任务时只需写任务描述；工程自动带入。执行 Agent 是一个下拉选项，默认“自动选择”，
也可以指定 Claude Code、Codex 或 OpenCode。点“创建任务”后，网页会自动读取已保存的
项目资料并安排执行准备，不需要再点第二个按钮。

桌面 MuxDock 会话宿主存在时，Local Claude 和 Codex 都使用普通交互式终端，支持权限提示、键盘输入、调整大小和继续追问。任务首次提示指向已保存的任务文件；Claude 通过后台 Hook、Codex 通过只读会话记录采集原任务结果。新任务不再使用 print/stream-json 或 exec/json。两者由桌面进程持有，
并显示为 MuxDock 的真实 session/tab；OpenCode 仍会明确提示尚未接入。新建任务后的网页流程
自动保存准备并请求该 session，不需要第二个按钮。没有桌面宿主时只返回
“session_host_unavailable”，不会退化为网页子进程。Agent 权限环境仍可能拒绝具体工具调用，
拒绝原因会显示在执行记录中。已存在的执行记录可以查看；未启动的准备可以取消，实际
启动过的原 Run 可以显式收取回执。
工作范围、验收和已导入项目资料自动带入，可在执行记录中查看。资料使用已保存快照，不
临时扫描原目录；任务修订和资料更新不改写原 Run 收到的内容。执行准备票据遗失时，只能
找回已保存的准备，不能自动补造未保存的准备。

设计记录：ADR-0153（准备、恢复与原生边界）。

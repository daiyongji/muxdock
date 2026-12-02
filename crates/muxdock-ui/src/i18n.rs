//! Lightweight process-wide localization for MuxDock-owned UI copy.
//!
//! The application has one global language setting shared by every window.
//! English source strings are stable lookup keys for the two v1 locales; an
//! unknown key intentionally falls back to the English source text. Terminal
//! output, project names, prompts, paths, and other user/agent data must never
//! be passed through these helpers.

use std::sync::atomic::{AtomicU8, Ordering};

use muxdock_core::settings::UiLanguage;

static LANGUAGE: AtomicU8 = AtomicU8::new(0);

#[must_use]
pub fn language() -> UiLanguage {
    match LANGUAGE.load(Ordering::Relaxed) {
        1 => UiLanguage::SimplifiedChinese,
        _ => UiLanguage::English,
    }
}

pub fn set_language(value: UiLanguage) {
    let encoded = match value {
        UiLanguage::English => 0,
        UiLanguage::SimplifiedChinese => 1,
    };
    LANGUAGE.store(encoded, Ordering::Relaxed);
}

/// Translate a static MuxDock-owned label using the current UI language.
#[must_use]
pub fn tr(source: &'static str) -> &'static str {
    translate(language(), source)
}

/// Translate a static MuxDock-owned label for an explicit language.
#[must_use]
pub fn translate(value: UiLanguage, source: &'static str) -> &'static str {
    match value {
        UiLanguage::English => source,
        UiLanguage::SimplifiedChinese => zh_cn(source).unwrap_or(source),
    }
}

/// Translate an owned MuxDock-generated label or wrapper.
///
/// Recognized templates preserve their variable portions; unknown strings are
/// returned unchanged.
/// Raw terminal and agent output must not be passed through this function.
#[must_use]
pub fn tr_owned(source: impl Into<String>) -> String {
    let source = source.into();
    if language() == UiLanguage::English {
        return source;
    }
    if let Some(exact) = zh_cn(&source) {
        return exact.to_string();
    }
    translate_dynamic_zh(source)
}

#[must_use]
pub fn theme_display_name(id: &str) -> String {
    theme_display_name_for(language(), id)
}

#[must_use]
pub fn theme_display_name_for(value: UiLanguage, id: &str) -> String {
    let english = match id {
        "slate" => "Slate",
        "paper" => "Paper",
        "dark_plus" | "dark-plus" => "Dark+",
        "light_plus" | "light-plus" => "Light+",
        "one_dark" | "one-dark" => "One Dark",
        "dracula" => "Dracula",
        "nord" => "Nord",
        "solarized_dark" | "solarized-dark" => "Solarized Dark",
        "solarized_light" | "solarized-light" => "Solarized Light",
        "gruvbox_dark" | "gruvbox-dark" => "Gruvbox Dark",
        "monokai" => "Monokai",
        other => return other.to_string(),
    };
    translate(value, english).to_string()
}

// Keeping these generated-message patterns together makes the boundary between
// first-party templates and untouched user/external content auditable.
#[allow(clippy::too_many_lines)]
fn translate_dynamic_zh(source: String) -> String {
    if source.starts_with("Live Share · ") {
        let detail = source.trim_start_matches("Live Share · ");
        let detail = detail
            .replace("connecting…", "正在连接…")
            .replace("shared · waiting for viewers", "共享中 · 正在等待查看者")
            .replace("shared · ", "共享中 · ")
            .replace("sharing ended", "共享已结束")
            .replace("relay connected", "中继已连接")
            .replace("relay ended", "中继已结束")
            .replace(" active viewers", " 位活跃查看者")
            .replace(" active viewer", " 位活跃查看者")
            .replace(" active / ", " 位活跃 / ")
            .replace(" connected", " 位已连接");
        return format!("实时共享 · {detail}");
    }
    if let Some(detail) = source.strip_prefix("Live Share: ") {
        let detail = detail
            .replace(" viewers", " 位查看者")
            .replace(" viewer", " 位查看者")
            .replace(" active / ", " 位活跃 / ")
            .replace(" connected", " 位已连接");
        return format!("实时共享：{detail}");
    }
    if source.contains(" agent") {
        let translated: Vec<String> = source
            .split(" · ")
            .map(|part| {
                for (suffix, replacement) in [
                    (" agents", " 个智能体"),
                    (" agent", " 个智能体"),
                    (" running", " 个运行中"),
                    (" done", " 个已完成"),
                    (" stopped", " 个已停止"),
                ] {
                    if let Some(value) = part.strip_suffix(suffix) {
                        return format!("{value}{replacement}");
                    }
                }
                part.to_string()
            })
            .collect();
        return translated.join(" · ");
    }
    for (suffix, translated) in [
        (" running", " 个运行中"),
        (" idle", " 个空闲"),
        (" error", " 个错误"),
        (" tokens", " 个令牌"),
    ] {
        if let Some(value) = source.strip_suffix(suffix) {
            return format!("{value}{translated}");
        }
    }
    for (suffix, translated) in [(" tab", " 个标签页"), (" tabs", " 个标签页")] {
        if let Some(value) = source.strip_suffix(suffix) {
            return format!("{value}{translated}");
        }
    }
    if let Some(value) = source.strip_prefix("● testing ") {
        return format!("● 正在测试 {value}");
    }
    if let Some(value) = source
        .strip_prefix("Delete this host and its ")
        .and_then(|s| s.strip_suffix(" configured project(s)?"))
    {
        return format!("删除此主机及其 {value} 个已配置项目？");
    }
    if let Some(value) = source
        .strip_prefix("More (")
        .and_then(|s| s.strip_suffix(')'))
    {
        return format!("更多（{value}）");
    }
    if let Some(value) = source
        .strip_prefix("+ ")
        .and_then(|s| s.strip_suffix(" more"))
    {
        return format!("另有 {value} 项");
    }
    if let Some(value) = source.strip_prefix("Location: ") {
        return format!("位置：{value}");
    }
    if let Some(value) = source.strip_prefix("Connect to ") {
        return format!("连接到 {value}");
    }
    if let Some(value) = source
        .strip_prefix("Last connected ")
        .and_then(|value| value.strip_suffix(" ago"))
    {
        if let Some(minutes) = value.strip_suffix('m') {
            return format!("上次连接于 {minutes} 分钟前");
        }
        if let Some(hours) = value.strip_suffix('h') {
            return format!("上次连接于 {hours} 小时前");
        }
        if let Some(days) = value.strip_suffix('d') {
            return format!("上次连接于 {days} 天前");
        }
        return format!("上次连接于 {value} 前");
    }
    if let Some(value) = source.strip_prefix("Start ") {
        return format!("启动 {value}");
    }
    if let Some(value) = source.strip_prefix("Launch ") {
        return format!("启动 {value}");
    }
    if let Some(value) = source.strip_prefix("Balance: ") {
        if let Some(value) = value.strip_suffix(" remaining") {
            return format!("余额：剩余 {value}");
        }
        return format!("余额：{value}");
    }
    if let Some(value) = source
        .strip_prefix("Choose from ")
        .and_then(|s| s.strip_suffix(" saved servers"))
    {
        return format!("从 {value} 个已保存服务器中选择");
    }
    if let Some(value) = source
        .strip_prefix("Waiting for authorization… (expires in ")
        .and_then(|s| s.strip_suffix(')'))
    {
        return format!("正在等待授权…（{value} 后过期）");
    }
    if let Some(value) = source.strip_prefix("Error: ") {
        return format!("错误：{value}");
    }
    if let Some(value) = source.strip_prefix("Signed in as ") {
        return format!("已登录为 {value}");
    }
    if let Some(value) = source
        .strip_prefix("Version ")
        .and_then(|s| s.strip_suffix(" is available."))
    {
        return format!("版本 {value} 可用。");
    }
    if let Some(value) = source.strip_prefix("Published ") {
        return format!("发布于 {value}");
    }
    if let Some(value) = source
        .strip_prefix("Installing version ")
        .and_then(|s| s.strip_suffix('…'))
    {
        return format!("正在安装版本 {value}…");
    }
    if let Some(value) = source
        .strip_prefix("Downloading and verifying version ")
        .and_then(|s| s.strip_suffix('…'))
    {
        return format!("正在下载并验证版本 {value}…");
    }
    if let Some(value) = source
        .strip_prefix("Version ")
        .and_then(|s| s.strip_suffix(" is ready to install."))
    {
        return format!("版本 {value} 已准备好安装。");
    }
    if let Some(value) = source
        .strip_prefix("Confirming version ")
        .and_then(|s| s.strip_suffix(" is still current…"))
    {
        return format!("正在确认版本 {value} 仍为当前更新…");
    }
    if let Some(value) = source
        .strip_prefix("Update ")
        .and_then(|s| s.strip_suffix(" available"))
    {
        return format!("更新 {value} 可用");
    }
    if let Some(value) = source.strip_prefix("Downloading update ") {
        return format!("正在下载更新 {value}");
    }
    if let Some(value) = source.strip_prefix("Restart to update ") {
        return format!("重启以更新至 {value}");
    }
    if let Some(value) = source.strip_prefix("Installing update ") {
        return format!("正在安装更新 {value}");
    }
    if let Some(value) = source.strip_prefix("Verifying update ") {
        return format!("正在验证更新 {value}");
    }
    if let Some(value) = source.strip_prefix("regex: ") {
        return format!("正则表达式：{value}");
    }
    for (prefix, suffix, translated) in [
        ("preparing ", " attachment(s)…", "正在准备"),
        ("uploading ", " file(s)…", "正在上传"),
        ("attached ", " file(s)", "已附加"),
        ("queued ", " attachment(s)", "已排队"),
    ] {
        if let Some(value) = source
            .strip_prefix(prefix)
            .and_then(|value| value.strip_suffix(suffix))
        {
            let tail = if prefix == "uploading " {
                "个文件…"
            } else if prefix == "preparing " {
                "个附件…"
            } else if prefix == "attached " {
                "个文件"
            } else {
                "个附件"
            };
            return format!("{translated} {value} {tail}");
        }
    }
    if let Some(value) = source
        .strip_prefix("report received → injected (")
        .and_then(|value| value.strip_suffix(')'))
    {
        return format!("已收到报告 → 已注入（{value}）");
    }
    if let Some(reason) = source.strip_prefix("Upload failed: ") {
        return format!("上传失败：{}", zh_cn(reason).unwrap_or(reason));
    }
    for (prefix, translated) in [
        ("not found: ", "未找到："),
        ("opening ", "正在打开 "),
        ("downloading ", "正在下载 "),
        ("searching ", "正在搜索 "),
        (
            "session sharing started, but invite copy failed: ",
            "会话共享已启动，但邀请复制失败：",
        ),
        ("invite copy failed: ", "邀请复制失败："),
        ("invite rotation failed: ", "邀请轮换失败："),
        ("attach failed: ", "附件处理失败："),
        ("copy failed: ", "复制失败："),
        ("open failed: ", "打开失败："),
        ("share failed: ", "共享失败："),
        ("report read failed: ", "读取报告失败："),
        ("opened ", "已打开 "),
        ("shared ", "已共享 "),
    ] {
        if let Some(value) = source.strip_prefix(prefix) {
            return format!("{translated}{value}");
        }
    }
    if let Some((current, total)) = source.split_once(" of ") {
        return format!("{current} / {total}");
    }
    source
}

#[allow(clippy::too_many_lines)]
fn zh_cn(source: &str) -> Option<&'static str> {
    Some(match source {
        // Manager sidebar snapshots.
        "Orchestrators" => "Orchestrator 工作台",
        "Choose existing registry…" => "选择已有管理数据目录…",
        "Existing Orchestrators" => "已有 Orchestrator",
        "Open Orchestrator directory" => "打开 Orchestrator 目录",
        "Open Orchestrator directory…" => "打开 Orchestrator 目录…",
        "Open an existing Orchestrator directory." => "打开一个已有的 Orchestrator 目录。",
        "No Orchestrators yet. Create an Orchestrator to begin." => {
            "还没有 Orchestrator，先创建一个。"
        }
        "No Orchestrator was found in that folder. Use Create Orchestrator for a new one." => {
            "此目录中没有 Orchestrator，新目录请使用创建入口。"
        }
        "The Orchestrator directory overlaps application storage. Choose a different Orchestrator folder." => {
            "Orchestrator 目录与应用内部存储重叠，请选择其他目录。"
        }

        "Select an Orchestrator to verify its saved records." => {
            "选择 Orchestrator 后校验其保存记录。"
        }
        "Overview" => "概览",
        "Goals" => "目标",
        "Tasks" => "任务",
        "Pending inbox" => "待处理消息",
        "All messages" => "全部消息",
        "Queued outbox" => "待接收发件箱",
        "Received outbox" => "已接收待处理",
        "Next page" => "下一页",
        "Summary" => "摘要",
        "Objective" => "目标说明",
        "Scope" => "范围",
        "Acceptance" => "验收条件",
        "Stored input" => "已保存输入",
        "Stored report" => "已保存报告",
        "Dependencies" => "依赖条件",
        "Message body" => "消息正文",
        "Stored state" => "已保存状态",
        "Saved snapshot" => "已保存快照",
        "Configuration revision" => "配置修订",
        "Ledger revision" => "账本修订",
        "Loading saved Orchestrator state…" => "正在读取 Orchestrator 已保存状态…",
        "Choose a registry containing existing Orchestrators." => {
            "选择保存了已有 Orchestrator 的管理数据目录。"
        }
        "No Orchestrators are registered here." => "此目录中没有已登记的 Orchestrator。",
        "Select an Orchestrator to view its saved state." => "选择 Orchestrator 查看已保存状态。",
        "No records in this view." => "此视图中没有记录。",
        "Orchestrator records could not be read." => "无法读取 Orchestrator 记录。",
        "This Orchestrator view exceeds the size limit." => "此 Orchestrator 视图超过大小上限。",
        "Saved state changed. Refresh to start a new page." => {
            "已保存状态发生变化，请刷新后重新分页。"
        }
        "Orchestrator records are damaged or unsupported." => {
            "Orchestrator 记录已损坏或版本不受支持。"
        }
        "Acceptance recorded" => "验收已记录",
        "Current task phase" => "当前任务阶段",
        "Current task acceptance" => "当前任务的验收记录",
        "Awaiting processing" => "等待处理确认",
        "Cancellation requested" => "已请求取消",
        "Current revision" => "当前修订",
        "Delivery recorded" => "已记录投递状态",
        "Directory reservation recorded" => "目录预留已记录",
        "Input phase recorded" => "已记录输入阶段",
        "Intent retired" => "未启动计划已退役",
        "Launch attempted" => "已尝试启动",
        "Launch budget" => "启动次数预算",
        "Linked projects" => "关联项目",
        "Orchestrator native session" => "Orchestrator 原生会话",
        "Native session ID" => "原生会话 ID",
        "Owned child PID" => "所持子进程 PID",
        "Binding observed" => "已记录绑定观察",
        "Child exit observed" => "已记录子进程退出",
        "Directory reserved" => "目录仍被预留",
        "Message kind" => "消息类型",
        "Messages" => "消息",
        "No" => "否",
        "Origin" => "创建来源",
        "Previous revision" => "上一修订",
        "Processing recorded" => "已记录处理状态",
        "Prompt observation recorded" => "提交观察已记录",
        "Receipt acknowledged" => "接收已确认",
        "Recorded launch attempts" => "已记录启动次数",
        "Report recorded" => "报告已记录",
        "Runs" => "执行记录",
        "Selected revision" => "所选修订",
        "Started receipt recorded" => "开工回执已记录",
        "Stop evidence recorded" => "停止证据已记录",
        "Stop observation recorded" => "停止观察已记录",
        "Stored Runs" => "已保存执行记录",
        "Stored phase" => "已保存阶段",
        "Unreceived outbox" => "等待接收确认的发件",
        "Yes" => "是",
        "Create Orchestrator" => "创建 Orchestrator",
        "Add linked projects" => "添加项目关联",
        "Orchestrator name" => "Orchestrator 名称",
        "Orchestrator data directory" => "Orchestrator 数据目录",
        "This Orchestrator data directory is absent. Saving an Orchestrator will create it." => {
            "该 Orchestrator 数据目录当前不存在，保存 Orchestrator 时将创建。"
        }
        "Orchestrator directory" => "Orchestrator 管理目录",
        "Orchestrator setup saved" => "Orchestrator 配置已保存",
        "Project links confirmed" => "已核实当前项目关联",
        "Local management directory" => "本地管理目录",
        "Preferred Agent" => "首选 Agent",
        "Reload catalog" => "重新加载项目",
        "Existing projects" => "已有项目",
        "Already linked" => "已关联",
        "Add selected projects" => "关联所选项目",
        "Retry same request" => "重试原请求",
        "Existing project links are preserved." => "已有项目关联保持不变。",
        "Save existing projects in Projects before linking them." => {
            "请先在“项目”中保存已有项目，再进行关联。"
        }
        "Check the Orchestrator name, directory and selected projects." => {
            "请检查 Orchestrator 名称、目录和所选项目。"
        }
        "Saved Orchestrator setup changed. Reload before making another change." => {
            "Orchestrator 配置已变化，请重新加载后再修改。"
        }
        "Orchestrator setup storage is unavailable." => "Orchestrator 配置存储当前不可用。",
        "Another writer is saving Orchestrator data. Retry the same request." => {
            "其他操作正在保存 Orchestrator 数据，请重试原请求。"
        }
        "Orchestrator setup exceeds the size limit." => "Orchestrator 配置超过大小上限。",
        "The selected Orchestrator data location changed." => "所选 Orchestrator 数据位置已变化。",
        "Save projects in Projects, then reload this list to link them." => {
            "请先在“项目”中保存项目，然后重新加载此列表进行关联。"
        }
        "This project catalog contains no projects." => "此项目配置中没有项目。",
        "Loading Orchestrator setup…" => "正在读取 Orchestrator 配置…",
        "Saving Orchestrator setup…" => "正在保存 Orchestrator 配置…",
        "The save result is unknown. Retry uses the same request." => {
            "保存结果尚未确认，重试会使用原请求。"
        }
        // Global navigation and common actions.
        "Projects" => "项目",
        "Agents" => "智能体",
        "Agent Dock" => "智能体面板",
        "Providers" | "Provider" => "服务商",
        "Sessions" | "session" => "会话",
        "Settings" => "设置",
        "Terminal" => "终端",
        "Recent" => "最近记录",
        "Recent ▾" => "最近记录 ▾",
        "+ New ▾" => "+ 新建 ▾",
        "Recent locations" => "最近位置",
        "Host unknown" => "主机不明",
        "New session" => "新建会话",
        "Session actions" => "会话操作",
        "Schedule input…" => "定时任务…",
        "Shared-project tabs can't take scheduled input yet" => "共享工程标签页暂不支持定时任务",
        "This Live Share has ended; join it again to schedule input" => {
            "这个实时共享已结束，重新加入后才能设置定时任务"
        }
        "Live Share did not reconnect in time" => "实时共享未能及时重连，此次没有发送",
        "Agent did not become ready" => "智能体一直未空闲，此次没有发送",
        "Scheduled input is for Agent sessions, not shells" => {
            "定时任务只用于智能体会话，Shell 不支持"
        }
        "The Agent has exited; scheduled input needs a running Agent" => {
            "智能体已退出，定时任务需要正在运行的智能体"
        }
        "This session has no local terminal for scheduled input" => {
            "这个会话没有本机终端，不能设置定时任务"
        }
        "Scheduled input" => "定时任务",
        "Once" => "单次",
        "Repeat" => "周期",
        "Every" => "每隔",
        "3 hours" => "3 小时",
        "1 hour interval" => "1 小时",
        "6 hours" => "6 小时",
        "24 hours" => "24 小时",
        "Send once immediately after creation" => "创建后立即发送一次",
        "Repeats at a fixed interval until you pause or stop it." => {
            "按固定间隔重复发送，直到暂停或停止。"
        }
        "If the Agent stays busy, skip this round after 30 minutes or before the next round." => {
            "Agent 一直忙碌时，最多等待 30 分钟；下一轮到来前跳过本轮。"
        }
        "Ends" => "结束",
        "Never" => "不限",
        "After a number of sends" => "按次数",
        "At a set time" => "到指定时间",
        "successful sends" => "次后结束",
        "The plan ends after the last send. Skipped rounds do not count." => {
            "发送满次数后计划自动结束；跳过的轮次不计入。"
        }
        "Nothing is sent after the end time; the plan then ends by itself." => {
            "到结束时间后不再发送，计划自动结束。"
        }
        "Enter a number of sends between 1 and 999" => "请输入 1 到 999 之间的次数",
        "The end time must be after the first send" => "结束时间必须晚于第一次发送",
        "The end time passed while the plan was paused" => "计划暂停期间已到结束时间。",
        "Sends:" => "次数：",
        "Last send around:" => "预计最后一次：",
        "Sends, at most:" => "最多发送：",
        "Ends at:" => "截止：",
        "Completed at:" => "完成时间：",
        "scheduled plan completed" => "周期任务已完成",
        "Next send:" => "下次发送：",
        "Last sent:" => "上次发送：",
        "Stopped at:" => "停止时间：",
        "Paused plans" => "已暂停计划",
        "Paused" => "已暂停",
        "Skipped" => "已跳过",
        "Stopped" | "stopped" => "已停止",
        "Pause" => "暂停",
        "Stop" => "停止",
        "Sent rounds:" => "已发送：",
        "Skipped rounds:" => "已跳过：",
        "Repeat delivery record" => "周期任务发送记录",
        "This round will not be replayed. Resume the plan for future rounds." => {
            "本轮不会重发。恢复周期计划后，继续安排后续轮次。"
        }
        "Choose a session to resume…" => "选择会话并恢复…",
        "Open an Agent session, then choose it to resume this plan." => {
            "打开一个 Agent 会话，再选择它来恢复此计划。"
        }
        "The next send is set when you resume." => "恢复时安排下次发送，不补发错过的轮次。",
        "Clear finished records. Active and paused plans stay." => {
            "清理已结束记录，保留运行中及暂停的计划。"
        }
        "Choose a repeat interval between 1 minute and 10080 hours" => {
            "重复间隔应为 1 分钟到 10080 小时"
        }
        "Enter a repeat interval between 1 and 10080" => "重复间隔应为 1 到 10080",
        "The schedule reached its time limit" => "已超过可安排的时间范围，请创建新计划。",
        "The task list is full. Clear finished records first." => {
            "任务列表已满，请先清理已结束记录。"
        }
        "Could not save the schedule; nothing was sent." => "任务未能保存，此次没有发送。",
        "Could not save scheduled tasks" => "定时任务未能保存",
        "The last update could not be saved. Review the Agent before resuming." => {
            "上次更新未能保存，请检查 Agent 后再恢复计划。"
        }
        "Delivery failed or was incomplete. Review the Agent before resuming." => {
            "发送失败或未完整写入，请检查 Agent 后再恢复。"
        }
        "MuxDock restarted. Choose a session to resume this plan." => {
            "MuxDock 已重启，请选择会话恢复此计划。"
        }
        "The target session closed. Choose a session to resume this plan." => {
            "目标会话已关闭，请选择会话恢复此计划。"
        }
        "That session is no longer available. Choose another session." => {
            "此会话已关闭或变化，请重新选择。"
        }
        "The target session changed. Reopen this dialog from the intended session." => {
            "原目标会话已关闭或变化，请从目标会话重新打开此对话框。"
        }
        "Missed rounds were skipped while the plan was paused" => "已跳过暂停期间错过的轮次",
        "This round expired while waiting; missed rounds were skipped" => {
            "本轮等待超时，已跳过错过的轮次"
        }
        "Delivery was interrupted; it will not be repeated automatically" => {
            "发送过程中发生中断，不会自动重发。"
        }
        "scheduled input sent" => "定时指令已发送",
        "Create schedule" | "Schedule input" => "创建定时任务",
        "Send a message later to this session." => "在指定时间向此会话发送指令。",
        "Use continue" => "填入 continue",
        "Send and run" => "发送并执行",
        "Insert text, then press Enter" => "填入指令，并按 Enter 执行",
        "Insert only" => "仅填入",
        "Leave the text for review" => "填入后，由你确认执行",
        "Send at the scheduled time, even while the Agent is busy." => {
            "到时间立即发送，即使 Agent 正在工作。"
        }
        "Keep MuxDock running and this session open until delivery." => {
            "发送前，请保持 MuxDock 运行和此会话开启。"
        }
        "Ctrl/Cmd+Enter to schedule" => "Ctrl/Cmd+Enter 创建",
        "24-hour time" => "24 小时制",
        "Close · Esc" => "关闭 · Esc",
        "Upcoming" => "待执行",
        "History" => "历史记录",
        "Total" => "总计",
        "Open project with…" => "在工程中打开…",
        "Open an Agent's session menu to schedule your first message." => {
            "从 Agent 会话的操作菜单中，创建第一条定时指令。"
        }
        "Remove task record" => "删除任务记录",
        "Clear finished" => "清理已结束",
        "Clear sent, cancelled and needs-attention records. Pending tasks stay." => {
            "清理已发送、已取消和需要处理的记录，保留待执行任务。"
        }
        "scheduled input record removed" => "已删除定时任务记录",
        "finished scheduled inputs cleared" => "已清理结束的定时任务记录",
        "Sent at" => "发送时间：",
        "Project directory:" => "工程目录：",
        "Project path was not recorded" => "未记录完整工程路径",
        "Switch to session" => "切换到会话",
        "Open task session" => "打开此任务的会话",
        "Open this task's project with:" => "在此任务的工程打开：",
        "Session ID was not recorded." => "未保存会话 ID，无法续接原会话。",
        "This task did not record its session/project context." => {
            "此任务缺少会话 ID 或完整工程信息。"
        }
        "Could not open this session. Check the directory and Agent installation." => {
            "会话未能打开，请检查目录和 Agent 是否已安装。"
        }
        "Open project" => "打开工程",
        "Could not open this project. Check the directory and Agent installation." => {
            "工程未能打开，请检查目录和 Agent 是否已安装。"
        }
        "Window is no longer available" => "窗口已关闭",
        "Session is no longer available" => "原会话已关闭",
        "The original session is closed. Open the project to create a new schedule." => {
            "原会话已关闭，打开工程后可以创建新的定时输入。"
        }
        "Schedule input in current session" => "为当前会话安排定时输入",
        "Input" => "输入内容",
        "When" => "执行时间",
        "Send behavior" => "发送方式",
        "Press Enter after inserting" => "输入后按 Enter 执行",
        "Wait until Agent is waiting" => "等待 Agent 待命",
        "At the scheduled time, or when the Agent becomes ready." => {
            "到时间执行；如果 Agent 正在工作，则等它待命后再发送。"
        }
        "After a delay" => "多久后执行",
        "At a specific time" => "指定时间",
        "Minutes" => "分钟",
        "Hours" => "小时",
        "from now" => "后执行",
        "Hour" => "时",
        "Minute" => "分",
        "Today" => "今天",
        "Tomorrow" => "明天",
        "10 min" => "10 分钟后",
        "30 min" => "30 分钟后",
        "1 hour" => "1 小时后",
        "Tomorrow 02:00" => "明天凌晨 2 点",
        "Scheduled for:" => "预计执行时间：",
        "Mon" => "一",
        "Tue" => "二",
        "Wed" => "三",
        "Thu" => "四",
        "Fri" => "五",
        "Sat" => "六",
        "Sun" => "日",
        "Enter the instruction to send to this Agent" => "输入要发送给这个 Agent 的指令",
        "Enter for a new line · Ctrl/Cmd+Enter to schedule" => {
            "Enter 换行 · Ctrl/Cmd+Enter 创建定时任务"
        }
        "If the Agent is busy, wait up to 30 minutes for it to become ready." => {
            "如果 Agent 正在工作，最多再等待 30 分钟。"
        }
        "Enter a delay between 1 and 10080" => "请输入 1 到 10080 之间的时长",
        "Choose a shorter delay" => "请选择较短的时长",
        "Enter an hour from 0 to 23" => "小时应为 0 到 23",
        "Enter a minute from 0 to 59" => "分钟应为 0 到 59",
        "Choose a valid date and time" => "请选择有效的日期和时间",
        "That time occurs twice; choose another time" => {
            "此时间受夏令时影响存在歧义，请选择其他时间"
        }
        "That local time does not exist" => "此本地时间受夏令时影响不存在，请选择其他时间",
        "Choose a future time" => "请选择未来的时间",
        "Input cannot be empty" => "请输入要发送的内容",
        "Undo" => "撤销",
        "Redo" => "重做",
        "Cut" => "剪切",
        "Copy" => "复制",
        "Paste" => "粘贴",
        "Insert" => "插入",
        "Insert selection" => "插入所选内容",
        "Select All" | "Select all" => "全选",
        "Reformat" => "重新排版",
        "Open" => "打开",
        "Close" => "关闭",
        "Edit" => "编辑",
        "Delete" => "删除",
        "Remove" => "移除",
        "Save" => "保存",
        "Save as preset…" => "另存为预设…",
        "Update preset" => "更新预设",
        "Saving..." => "正在保存…",
        "Loading…" | "loading…" => "正在加载…",
        "Browse…" => "浏览…",
        "Cancel" => "取消",
        "Refresh" => "刷新",
        "Retry" | "Try again" => "重试",
        "Retry now" => "立即重试",
        "Search" => "搜索",
        "Find…" => "查找…",
        "Send" | "Stop after" => "发送",
        "Enter" => "进入",
        "Up" => "上一级",
        "Continue" => "继续",
        "Back" => "返回",
        "Connect" => "连接",
        "Launch" | "launch" => "启动",
        "Join" => "加入",
        "Confirm remove" => "确认移除",
        "Confirm delete" => "确认删除",
        "Open anyway" => "仍然打开",
        "Open browser" => "打开浏览器",
        "Open editor" => "打开编辑器",
        "Close settings" => "关闭设置",
        "Open settings file" => "打开设置文件",
        "Open themes folder" => "打开主题目录",
        "Add project" => "添加项目",
        "Shared projects" => "共享工程",
        "Add SSH host" => "添加 SSH 主机",
        "Edit project" => "编辑项目",
        "Edit host" => "编辑主机",
        "Edit SSH host" => "编辑 SSH 主机",
        "New SSH connection" => "新建 SSH 连接",
        "+ Add Provider" => "+ 添加服务商",
        "Refresh models" => "刷新模型",
        "Sign in with GitHub" => "使用 GitHub 登录",
        "Sign out" => "退出登录",
        "Send to test agent" => "发送给测试智能体",
        "📁  Local folder…" => "📁  本地文件夹…",
        "🐧  WSL folder…" => "🐧  WSL 文件夹…",
        "SSH host…" => "SSH 主机…",
        "Restart session sharing" => "重新开始会话共享",
        "Revoke invite" => "撤销邀请",
        "Disconnect relay" => "断开中继",

        // Agent Bridge.
        "Agent Bridge" => "Agent Bridge",
        "Agent Bridge…" => "Agent Bridge…",
        "Let an Agent on another machine use this folder or an internal SSH host." => {
            "让另一台机器上的 Agent 使用此目录或内网 SSH 主机。"
        }
        "Client" => "Client",
        "Local smoke test" => "本地连通性测试",
        "Agent provider" => "Agent 服务商",
        "Host working folder" => "Host 工作目录",
        "Client working folder" => "Client 工作目录",
        "Create Bridge" => "创建 Bridge",
        "Copy invite" => "复制邀请",
        "Bridge invite is ready. Copy it to the Client machine; the token is never shown here." => {
            "Bridge 邀请已就绪，请复制到 Client 所在机器；令牌不会显示在这里。"
        }
        "Create a bridge to generate a one-time invite." => "创建 Bridge 后会生成一次性邀请。",
        "Start Agent" => "启动 Agent",
        "Agent running" => "Agent 正在运行",
        "Creating…" => "正在创建…",
        "Disconnect" => "断开连接",
        "Local folder" => "本地目录",
        "Paste Host invite" => "粘贴 Host 邀请",
        "Remote folder" => "远程目录",
        "Exact approved command (quoted arguments are allowed)" => "精确授权命令（允许带引号参数）",
        "Start Executor" => "启动执行器",
        "Stop Executor" => "停止执行器",
        "Closing this window keeps a connection running." => "关闭窗口不会停止运行中的连接。",
        "Ready to create a bridge." => "可以创建 Bridge。",
        "Creating secure bridge…" => "正在创建安全 Bridge…",
        "Waiting for Client" => "正在等待 Client",
        "Invite created; waiting for Client." => "邀请已创建，正在等待 Client。",
        "Client connected. Start the selected Agent when ready." => {
            "Client 已连接，可以启动选定的 Agent。"
        }
        "Agent is running through the connected Client." => "Agent 正通过已连接的 Client 运行。",
        "Ready to connect." => "可以连接。",
        "Connecting to Host…" => "正在连接 Host…",
        "Client connected and ready." => "Client 已连接，可以开始执行。",
        "Ready to test the local encrypted route." => "可以测试本地加密链路。",
        "Use this once to verify the local Host ↔ Client route before pairing another machine." => {
            "连接另一台机器前，可先用此项验证本地 Host ↔ Client 链路。"
        }

        // Status and empty/loading states.
        "Running" | "running" => "运行中",
        "done" | "Completed" => "已完成",
        "Idle" => "空闲",
        "Waiting" => "等待中",
        "Waiting for Shell" => "等待 Shell",
        "Error" => "错误",
        "Canceled" => "已取消",
        "Disconnected" => "已断开",
        "Connecting..." | "Connecting…" => "正在连接…",
        "Loading fonts…" => "正在加载字体…",
        "Loading prompts…" => "正在加载提示词…",
        "Loading sessions…" => "正在加载会话…",
        "Loading session and prompt history…" => "正在加载会话和提示词历史…",
        "Checking for updates…" => "正在检查更新…",
        "Closing sessions…" => "正在关闭会话…",
        "Requesting device code…" => "正在请求设备代码…",
        "Signing in…" => "正在登录…",
        "No active agents" => "暂无活动智能体",
        "No recent sessions" => "暂无最近会话",
        "No common prompts" => "暂无常用提示词",
        "No scheduled input" => "暂无定时输入",
        "Due now" => "现在执行",
        "Scheduled" => "已安排",
        "Waiting for Agent" => "等待 Agent",
        "Sending" => "发送中",
        "Sent" => "已发送",
        "Needs attention" => "需要处理",
        "No results" => "无结果",
        "No sessions found" => "未找到会话",
        "No SSH hosts found" => "未找到 SSH 主机",
        "No projects configured" => "尚未配置项目",
        "No matching projects" => "没有匹配的项目",
        "No WSL distributions found" => "未找到 WSL 发行版",
        "Loading WSL distributions…" => "正在加载 WSL 发行版…",
        "Discovering distributions…" => "正在发现 Linux 发行版…",
        "No SSH hosts yet" => "还没有 SSH 主机",
        "WSL distribution" => "WSL 发行版",
        "No subfolders" => "没有子目录",
        "Could not start agent" => "无法启动智能体",
        "Program" => "程序",
        "Choose an existing folder before starting." => "请先选择一个有效的文件夹再启动。",
        "No terminal pane is available. Open a new tab and try again." => {
            "没有可用的终端窗格，请新建标签页后重试。"
        }
        "Check that the agent CLI is installed on this computer and available on PATH, then retry." => {
            "请确认此电脑已安装该智能体的命令行程序，且已加入 PATH，然后重试。"
        }
        "Check the connection command and selected location, then retry." => {
            "请检查连接命令和所选位置，然后重试。"
        }
        "No matching folders." => "没有匹配的文件夹。",
        "No subfolders — you can start in this folder." => "没有子目录，可以直接从此文件夹启动。",
        "No relay server selected" => "未选择中继服务器",
        "No default server saved in Settings" => "设置中未保存默认服务器",
        "No local session available to act as a test agent." => "没有可作为测试智能体的本地会话。",
        "No providers configured.\nClick + Add Provider below." => {
            "尚未配置服务商。\n请点击下方的“+ 添加服务商”。"
        }
        "Not signed in." => "尚未登录。",
        "missing" => "缺失",
        "(closed)" => "（已关闭）",
        "← Panned right" => "← 已向右移动",
        "{keys} shows the full width" => "{keys} 看全宽",
        "(not installed)" => "（未安装）",
        "(unset)" => "（未设置）",
        "(default)" => "（默认）",
        "(tool default)" => "（工具默认值）",
        "(auto name)" => "（自动命名）",
        "now" => "刚刚",
        "context" => "上下文",
        "week" => "周",

        // Status-bar flash messages. Dynamic values and external error details
        // are handled above; unknown messages remain unchanged.
        "Could not locate config directory" => "无法定位配置目录",
        "SSH host no longer exists" => "SSH 主机已不存在",
        "Project no longer exists" => "项目已不存在",
        "sent to test agent" => "已发送给测试智能体",
        "test agent: no report (timed out)" => "测试智能体：未收到报告（超时）",
        "Uploading" => "正在上传",
        "files" => "个文件",
        "Connecting to SSH host…" => "正在连接 SSH 主机…",
        "Preparing secure upload…" => "正在准备安全上传…",
        "Queued for relay…" => "正在排队等待中继…",
        "Waiting for Host credit…" => "正在等待主机接收…",
        "Verifying and staging on Host…" => "正在主机上校验并保存…",
        "attachment transfer timed out" => "附件传输超时",
        "the host received the file but did not confirm in time; it may still be attached" => {
            "主机已收到文件，但没有及时确认；文件可能仍会插入"
        }
        "copy failed: the clipboard is in use by another program" => {
            "复制失败：剪贴板正被其他程序占用"
        }
        "Verifying on remote…" => "正在远端校验…",
        "attach failed: Live Share relay is disconnected" => "附件处理失败：实时共享中继已断开",
        "drop/paste not supported for this target" => "此目标不支持拖放或粘贴",
        "can't open for this target" => "无法为此目标打开",
        "can't share: no window for session" => "无法共享：会话没有窗口",
        "can't share files from a relayed session" => "暂不支持从中继会话调用系统共享",
        "can only share files" => "只能共享文件",
        "session is no longer available" | "session not available" => "会话已不可用",
        "a relayed session cannot be shared again" => "中继会话不能再次共享",
        "this session is already shared" => "此会话已在共享",
        "Live Share connected; browser link copied" => "实时共享已连接；浏览器链接已复制",
        "session browser link copied" => "会话浏览器链接已复制",
        "invite rotation requested" => "已请求轮换邀请",
        "session sharing stopped; terminal remains active" => "会话共享已停止；终端仍在运行",
        "joined live session" => "已加入实时会话",
        "reconnected live session" => "已在原标签页重新连接实时会话",
        "Edit scheduled input" => "编辑定时任务",
        "Change this task; saving replaces its settings." => "修改这个任务，保存后替换原来的设置。",
        "Save changes" => "保存修改",
        "Tasks already set for this session" => "这个会话已有的定时任务",
        "Editing" => "正在编辑",
        "Live Share task: the project is on the sharing computer and cannot be opened here" => {
            "实时共享任务，工程在共享端，不能在本机打开"
        }
        "scheduled input updated" => "定时任务已更新",
        "This task can no longer be edited" => "这个任务已经不能编辑了",
        "The original session is closed; this task cannot be edited" => {
            "原会话已关闭，这个任务不能编辑"
        }
        "The number of sends must be more than the sends already made" => {
            "结束次数要大于已发送的次数"
        }
        "A plan that has already run cannot become a one-time task; stop it and create a new one" => {
            "已经执行过的周期计划不能改成单次，请停止后新建"
        }
        "Choose a new time; the old one has passed" => "原来的时间已经过了，请重新选择执行时间",
        "Connect to session…" => "连接到会话…",
        "Remove from Session Catalog" => "从会话目录中移除",
        "Publish to Session Catalog" => "发布到会话目录",
        "Edit role and purpose" => "编辑角色和用途",
        "Session unavailable" => "会话不可用",
        "Connect session" => "连接会话",
        "From:" => "来自：",
        "No other published sessions" => "没有其他已发布的会话",
        "Session Catalog metadata" => "会话目录信息",
        "This information is shown to connected Agents as untrusted context." => {
            "这些信息会作为不受信任的上下文提供给已连接的智能体。"
        }
        "Role: frontend / backend / reviewer" => "角色：前端 / 后端 / 审查",
        "Purpose: what this session is doing" => "用途：这个会话在做什么",
        "Session removed from Session Catalog" => "已从会话目录中移除这个会话",
        "Session published to Session Catalog" => "已把这个会话发布到会话目录",
        "Publish this session to Session Catalog first" => "请先把这个会话发布到会话目录",
        "Session Catalog metadata saved" => "会话目录信息已保存",
        "Session identity is no longer available" => "这个会话已不可用",
        "Role contains a character that is not allowed" => "角色里含有不允许的字符",
        "Purpose contains a character that is not allowed" => "用途里含有不允许的字符",
        "Role is too long" => "角色太长",
        "Purpose is too long" => "用途太长",
        "transfer requires a Codex session" => "迁移需要 Codex 会话",
        "no focused session to open from" => "没有可用于打开内容的聚焦会话",
        "can't open session: missing launch context" => "无法打开会话：缺少启动上下文",
        "attach failed: relay session is no longer available" => "附件处理失败：中继会话已不可用",
        "Live Share connection canceled; terminal remains active" => {
            "实时共享连接已取消；终端仍在运行"
        }
        "not found in project" => "项目中未找到",
        "prompt not available" => "提示词不可用",
        "transfer is available for Codex sessions" => "迁移仅适用于 Codex 会话",

        // Search, dialogs, projects, and sessions.
        "Search…" => "搜索…",
        "Search settings…" => "搜索设置…",
        "Search sessions..." => "搜索会话…",
        "Search projects or hosts..." => "搜索项目或主机…",
        "Search sessions, launches, prompts…" => "搜索会话、启动项和提示词…",
        "Search sessions, launches, prompts, content…" => "搜索会话、启动项、提示词和内容…",
        "Content" | "content" => "内容",
        "All" => "全部",
        "Prompts" | "prompt" => "提示词",
        "Search projects" => "搜索项目",
        "Search SSH hosts or enter user@hostname" => "搜索 SSH 主机或输入 user@hostname",
        "Choose where the project lives" => "选择项目所在的位置",
        "Type a path or browse" => "输入路径，或点击浏览",
        "Defaults to the folder name" => "默认使用目录名",
        "Choose Local Folder" => "选择本地文件夹",
        "Type or browse to the working directory for the new agent session." => {
            "输入或浏览新智能体会话的工作目录。"
        }
        "Connect to SSH Host" => "连接到 SSH 主机",
        "Choose a configured host or enter a new SSH destination." => {
            "选择已配置的主机，或输入新的 SSH 目标。"
        }
        "Choose Remote Folder" => "选择远程文件夹",
        "Choose WSL Folder" => "选择 WSL 文件夹",
        "Pick the working directory for the new agent session." => "选择新智能体会话的工作目录。",
        "Choose the Linux distribution that contains your project." => {
            "选择项目所在的 Linux 发行版。"
        }
        "Choose this directory or open a subfolder" => "选择此目录或打开子目录",
        "Choose a target directory" => "选择目标目录",
        "Choose a project" => "选择项目",
        "Choose a host" => "选择主机",
        "Choose ‘Use another server’ to enter a one-time relay URL." => {
            "选择“使用其他服务器”可输入一次性中继地址。"
        }
        "Choose a server" | "Select a server" => "选择服务器",
        "Select a distribution" => "选择 Linux 发行版",
        "Select an alias" => "选择别名",
        "Choose a profile" => "选择配置",
        "Project directory" => "项目目录",
        "Project name" => "项目名称",
        "Display name" => "显示名称",
        "Linux distribution" => "Linux 发行版",
        "Folder" => "文件夹",
        "Host" => "主机",
        "Distribution" => "发行版",
        "Local path" => "本地路径",
        "Remote path" => "远程路径",
        "SSH destination" => "SSH 目标",
        "SSH config" | "SSH CONFIG" => "SSH 配置",
        "SSH host" | "SSH HOSTS" => "SSH 主机",
        "SSH config alias" => "SSH 配置别名",
        "SSH username" => "SSH 用户名",
        "SSH password" => "SSH 密码",
        "Open a WSL Folder" => "打开 WSL 文件夹",
        "Open this file?" => "打开此文件？",
        "Couldn’t open this folder" => "无法打开此文件夹",
        "Check the SSH destination above" => "请检查上方的 SSH 目标",
        "Folder browsing supports HostName, User, Port, default keys, and password retry only." => {
            "文件夹浏览仅支持 HostName、User、Port、默认密钥和密码重试。"
        }
        "Paste or type a valid folder, or choose one below." => {
            "粘贴或输入有效目录，也可以从下方选择。"
        }
        "Enter a destination above. Advanced SSH options are not supported while browsing." => {
            "请在上方输入目标地址；浏览目录时暂不支持高级 SSH 选项。"
        }
        "Use an SSH config alias, user@host[:port], or ssh user@host -p 2222." => {
            "可使用 SSH 配置别名、user@host[:port]，或 ssh user@host -p 2222。"
        }
        "Leave username blank to use the local username. The password is used for this connection only and is never saved." => {
            "用户名留空时使用本地用户名；密码仅用于本次连接，绝不会保存。"
        }
        "The folder browser opens inside the selected distribution." => {
            "目录浏览器将在所选发行版内打开。"
        }
        "Loading local folders…" => "正在加载本地文件夹…",
        "Loading SSH hosts…" => "正在加载 SSH 主机…",
        "Loading folders…" => "正在加载文件夹…",
        "Hide hidden" => "隐藏隐藏项",
        "Show hidden" => "显示隐藏项",
        "Local filesystem" => "本地文件系统",
        "Remote connection" => "远程连接",
        "Parent directory" => "父目录",
        "Open sessions keep their existing connection when a host is edited." => {
            "编辑主机后，已打开的会话仍使用原连接。"
        }
        "This computer" => "此电脑",
        "Local" | "LOCAL" => "本地",
        "Remove this configured project? Running sessions stay open." => {
            "移除此项目配置？正在运行的会话不会关闭。"
        }
        "Session history" => "会话历史",
        "Keyboard shortcuts" | "Keyboard Shortcuts" => "键盘快捷键",
        "Launch with" => "启动配置",
        "Enter Open typed path  ·  Esc Close" => "Enter 打开输入的路径  ·  Esc 关闭",
        "Esc Back  ·  Enter Open typed path" => "Esc 返回  ·  Enter 打开输入的路径",
        "↑↓ Select  ·  Enter Connect  ·  Esc Close" => "↑↓ 选择  ·  Enter 连接  ·  Esc 关闭",
        "Tab Move focus  ·  Esc Close" => "Tab 移动焦点  ·  Esc 关闭",
        "Profiles" => "配置",
        "Sidebar width: default, follows the window · drag this divider to resize" => {
            "侧栏宽度：默认，随窗口变化 · 拖动这条分隔线可调整"
        }
        "Sidebar width: custom · double-click this divider to restore the default" => {
            "侧栏宽度：自定义 · 双击这条分隔线恢复默认宽度"
        }
        "Find" => "查找",
        "Choose agent" => "选择智能体",
        "Case sensitive" => "区分大小写",
        "Regular expression" | "Regex" => "正则表达式",
        "Previous match" => "上一个匹配项",
        "Next match" => "下一个匹配项",
        "Show less" => "收起",

        // Live Share.
        "Share this session" => "共享此会话",
        "Share current session" => "共享当前会话",
        "Join Live Session..." => "加入实时会话…",
        "Join live session" => "加入实时会话",
        "Connect with a new invite or return to a session you joined before." => {
            "使用新邀请连接，或返回你之前加入过的会话。"
        }
        "CONNECT WITH INVITE" => "使用邀请连接",
        "Paste a complete invite. The access token and encryption key stay hidden." => {
            "粘贴完整邀请；访问令牌和加密密钥始终保持隐藏。"
        }
        "RECENT SESSIONS" => "最近会话",
        "No recent live sessions" => "暂无最近的实时会话",
        "Sessions appear here after a successful join." => "成功加入的会话会显示在这里。",
        "Last connected just now" => "刚刚连接过",
        "Saved invites are protected by your operating-system credential store." => {
            "保存的邀请由操作系统凭据库保护。"
        }
        "Checking..." => "正在检查…",
        "Available now" => "当前可重连",
        "Reconnect" => "重新连接",
        "Try anyway" => "仍然尝试",
        "Forget" => "忘记",
        "Clear unavailable" => "清除失效",
        "COULDN'T JOIN SESSION" => "无法加入会话",
        "Saved invite is invalid" => "保存的邀请无效",
        "Saved invite is missing" => "找不到保存的邀请",
        "Saved invite could not be read" => "无法读取保存的邀请",
        "Room is no longer active" => "会话已不再在线",
        "Room is currently full" => "会话当前已满",
        "Invite was revoked or replaced" => "邀请已撤销或已更换",
        "Live Share version is incompatible" => "实时共享版本不兼容",
        "Server does not support status checks" => "服务器不支持状态检查",
        "Status check was rate limited" => "状态检查受到频率限制",
        "Server could not be reached" => "无法连接服务器",
        "Status check timed out" => "状态检查超时",
        "Could not verify availability" => "无法确认是否可重连",
        "Paste a complete MuxDock invite." => "请粘贴完整的 MuxDock 邀请。",
        "The saved invite is missing. Paste a fresh invite or forget this session." => {
            "找不到保存的邀请。请粘贴新邀请，或忘记此会话。"
        }
        "The operating-system credential store is unavailable." => "操作系统凭据库不可用。",
        "The saved invite could not be removed." => "无法移除保存的邀请。",
        "Some saved invites could not be removed." => "部分保存的邀请无法移除。",
        "The target window is no longer available." => "目标窗口已不可用。",
        "Stop sharing" => "停止共享",
        "Copy browser link" => "复制浏览器链接",
        "Connecting to Live Share…" => "正在连接实时共享…",
        "Live Share ended" => "实时共享已结束",
        "Live Share relay ended" => "实时共享中继已结束",
        "Live Share relay: connected" => "实时共享中继：已连接",
        "Cancel connection" => "取消连接",
        "Create a private invite for someone to join the terminal you are using now." => {
            "创建私密邀请，让他人加入你当前使用的终端。"
        }
        "Anyone with the invite can view this terminal, type commands, send files, and download files the session can access until you stop sharing." => {
            "获得邀请的人可查看此终端、输入命令、发送文件，并下载此会话有权访问的文件，直到你停止共享。"
        }
        "Terminal content is encrypted end to end; the relay cannot read it." => {
            "终端内容采用端到端加密，中继服务器无法读取。"
        }
        "INVITE GRANTS INTERACTIVE ACCESS" => "邀请将授予交互访问权限",
        "Paste the complete muxdock://join invite. Its access token and encryption key stay in this process." => {
            "请粘贴完整的 muxdock://join 邀请；访问令牌和加密密钥只保留在本进程中。"
        }
        "Use wss:// for remote servers. ws:// is limited to explicitly enabled loopback development." => {
            "远程服务器请使用 wss://；ws:// 仅限明确启用的本机回环开发环境。"
        }
        "CONNECTING SECURELY" => "正在安全连接",
        "Creating the encrypted room and preparing your invite. You can cancel without stopping the terminal." => {
            "正在创建加密房间并准备邀请；取消不会停止终端。"
        }
        "COULDN'T START SHARING" => "无法开始共享",
        "CURRENT SESSION" => "当前会话",
        "RELAY SERVER" => "中继服务器",
        "SERVER URL" => "服务器 URL",
        "SAVED SERVER" => "已保存的服务器",
        "SERVER FROM SETTINGS" => "设置中的服务器",
        "Default server" => "默认服务器",
        "Configured server" => "已配置的服务器",
        "Use another server" => "使用其他服务器",
        "Use the server saved in Settings" => "使用设置中保存的服务器",
        "Enter a one-time URL without changing Settings" => "输入一次性 URL，不修改设置",
        "Start sharing" => "开始共享",
        "Your local or SSH session keeps running if you cancel." => {
            "取消后，本地或 SSH 会话仍会继续运行。"
        }
        "The invite is copied to your clipboard after the connection is ready." => {
            "连接就绪后，邀请会复制到剪贴板。"
        }

        // Settings catalog and controls.
        "Appearance" => "外观",
        "Language" => "语言",
        "Interface language" => "界面语言",
        "Language used by MuxDock menus, dialogs, and application chrome." => {
            "MuxDock 菜单、对话框和应用界面使用的语言。"
        }
        "Theme" => "主题",
        "Color theme. Built-ins plus any themes/*.toml." => {
            "颜色主题。包含内置主题及 themes/*.toml 自定义主题。"
        }
        "Interface scale" => "界面缩放",
        "Interface scale level" => "界面缩放级别",
        "Scales menus and application chrome only. Range -8..8 in half-level steps." => {
            "仅缩放菜单和应用界面，范围 -8..8，步进 0.5。"
        }
        "Font" => "字体",
        "Family" => "字体族",
        "Primary monospace font." => "主等宽字体。",
        "Size" => "大小",
        "Terminal font size in points. Ctrl+wheel changes this live." => {
            "终端字体大小（磅）；Ctrl+滚轮可实时调整。"
        }
        "Fallback" => "后备字体",
        "Comma-separated fallback families for missing glyphs." => {
            "缺失字形使用的后备字体族，按顺序匹配。"
        }
        "Bold family" => "粗体字体族",
        "Optional explicit bold font (blank = synthesize)." => {
            "可选的独立粗体字体（留空则自动合成）。"
        }
        "Italic family" => "斜体字体族",
        "Optional explicit italic font (blank = synthesize)." => {
            "可选的独立斜体字体（留空则自动合成）。"
        }
        "Behavior" => "行为",
        "Scrollback rows" => "回滚行数",
        "Lines kept per pane. Changes apply immediately. Range 1..50000." => {
            "每个窗格保留的行数；修改后立即生效。范围 1..50000。"
        }
        "Keep agent pane on exit" => "智能体退出后保留窗格",
        "Leave an agent pane open (Enter to relaunch) when the child exits." => {
            "子进程退出后保留智能体窗格，可按 Enter 重新启动。"
        }
        "Claude fullscreen renderer" => "Claude 全屏渲染器",
        "Use Claude Code's alt-screen view instead of the classic inline view." => {
            "使用 Claude Code 的备用屏幕视图，而不是经典行内视图。"
        }
        "Codex fullscreen renderer" => "Codex 全屏渲染器",
        "Use Codex's faster alt-screen view for project sessions; persistent terminal scrollback is unavailable." => {
            "项目会话使用更快的 Codex 备用屏幕视图；此模式不保留终端回滚。"
        }
        "Codex" => "Codex",
        "Automatically retry model-capacity errors" => "自动重试模型容量错误",
        "Send Codex `continue` once when each selected-model capacity error appears." => {
            "每次出现所选模型容量错误时，只向 Codex 发送一次 `continue`。"
        }
        "Agents & Launch" => "智能体与启动",
        "Launch presets" => "启动预设",
        "Manage named launch presets (model, permissions, effort)." => {
            "管理命名启动预设（模型、权限和推理强度）。"
        }
        "Manage API providers and credentials." => "管理 API 服务商和凭据。",
        "Remote" => "远程",
        "Live Sessions" => "实时会话",
        "Broker URL" => "中继地址",
        "Default WSS endpoint used to share the current session." => {
            "共享当前会话时使用的默认 WSS 端点。"
        }
        "Allow insecure loopback broker" => "允许不安全的回环中继",
        "Permit ws:// only for localhost development brokers." => "仅允许本机开发中继使用 ws://。",
        "SSH Polling" => "SSH 轮询",
        "Live-status poll interval" => "实时状态轮询间隔",
        "Seconds between SSH live-status round-trips. Range 2..120." => {
            "SSH 实时状态轮询间隔（秒），范围 2..120。"
        }
        "SSH probe timeout" => "SSH 探测超时",
        "Seconds before an SSH probe command times out. Range 5..120." => {
            "SSH 探测命令超时时间（秒），范围 5..120。"
        }
        "Shortcuts" => "快捷键",
        "Advanced" => "高级",
        "Application" => "应用程序",
        "Confirm before closing MuxDock" => "关闭 MuxDock 前确认",
        "Ask for confirmation before closing the main window and exiting MuxDock." => {
            "关闭主窗口并退出 MuxDock 前要求确认。"
        }
        "Shutdown timeout (ms)" => "关闭超时（毫秒）",
        "Grace period for child processes to exit on close." => "关闭时等待子进程退出的宽限时间。",
        "Present mode" => "呈现模式",
        "wgpu surface present mode. Auto lets the backend choose." => {
            "wgpu 表面呈现模式；自动模式由后端选择。"
        }
        "Auto (backend default)" => "自动（后端默认）",
        "About" => "关于",
        "Restart to apply" => "重启后生效",
        "Press shortcut…" => "请按快捷键…",
        "Disabled" => "已禁用",
        "Disable" => "禁用",
        "Reset" => "恢复默认",
        "Show all fonts (not just monospace)" => "显示所有字体（不限于等宽字体）",
        "Default (synthesized)" => "默认（自动合成）",
        "Add fallback…" => "添加后备字体…",
        "Add fallback (type a family name)…" => "添加后备字体（输入字体族名称）…",
        "(type a family name)" => "（输入字体族名称）",
        "Select font…" => "选择字体…",

        // Shortcut descriptions.
        "Open settings" => "打开设置",
        "Command palette" => "命令面板",
        "New tab" => "新建标签页",
        "Close focused pane/tab" => "关闭当前窗格或标签页",
        "Toggle side panel" | "Toggle sidebar" => "切换侧边栏",
        "Split horizontally" | "Split horizontal" => "水平拆分",
        "Split vertically" | "Split vertical" => "垂直拆分",
        "Split pane" => "拆分窗格",
        "Increase terminal font size" => "增大终端字体",
        "Decrease terminal font size" => "减小终端字体",
        "Reset terminal font size" => "重置终端字体",
        "Focus pane left" => "聚焦左侧窗格",
        "Focus pane right" => "聚焦右侧窗格",
        "Focus pane up" => "聚焦上方窗格",
        "Focus pane down" => "聚焦下方窗格",
        "Move focus" => "移动焦点",
        "Close pane" => "关闭窗格",
        "Zoom in / out / reset" => "放大 / 缩小 / 重置",
        "Decrease interface scale" => "减小界面缩放",
        "Reset interface scale to 100%" => "将界面缩放重置为 100%",
        "Increase interface scale" => "增大界面缩放",
        "Zoom terminal" => "缩放终端",

        // Exit confirmation.
        "Close MuxDock?" => "关闭 MuxDock？",
        "All running sessions will be closed gracefully before MuxDock exits." => {
            "MuxDock 退出前会依次安全关闭所有正在运行的会话。"
        }
        "Close MuxDock" => "关闭 MuxDock",

        // Providers, updates, and miscellaneous first-party copy.
        "API Mode" => "API 模式",
        "Provider name" => "服务商名称",
        "Notes" => "备注",
        "Optional notes" => "可选备注",
        "Website" => "网站",
        "Endpoint" => "端点",
        "API Key" => "API 密钥",
        "add model…" => "添加模型…",
        "Bal. Unit" => "余额单位",
        "Bal. URL" => "余额 URL",
        "Balance: loading..." => "余额：正在加载…",
        "Balance: (no key)" => "余额：（无密钥）",
        "Balance: N/A" => "余额：不可用",
        "no model" => "无模型",
        "Authentication required" => "需要身份验证",
        "Models" | "Model" => "模型",
        "Name" => "名称",
        "Manual" => "手动",
        "Hostname" => "主机名",
        "User" => "用户",
        "Port (optional)" => "端口（可选）",
        "Port override (optional)" => "覆盖端口（可选）",
        "Testing" => "测试中",
        "Connected" => "已连接",
        "Unreachable" => "无法连接",
        "Auth required" => "需要认证",
        "Testing..." => "正在测试…",
        "Test connection" => "测试连接",
        "Retry connection" => "重试连接",
        "App under test (launch / URL):" => "待测试应用（启动命令 / URL）：",
        "Test requirement:" => "测试要求：",
        "Target test agent:" => "目标测试智能体：",
        "What should the test agent verify?" => "测试智能体应验证什么？",
        "ID" => "ID",
        "Online updates" => "在线更新",
        "Check for updates" => "检查更新",
        "Check again" => "再次检查",
        "Download update" => "下载更新",
        "Restart and update" => "重启并更新",
        "Updates" => "更新",
        "Automatic updates" => "自动更新",
        "Direct-download builds prepare signed updates in the background; installation stays explicit. Microsoft Store builds are updated by the Store." => {
            "直接下载版会在后台准备已签名更新，安装仍需明确确认；Microsoft Store 版由商店更新。"
        }
        "Verifying signature…" => "正在验证签名…",
        "Your sessions will stay open until the signed update is ready." => {
            "已签名的更新准备就绪前，你的会话会保持运行。"
        }
        "The update is ready. Restart when convenient." => "更新已准备就绪，可在方便时重启。",
        "Update failed" => "更新失败",
        "Open update details" => "打开更新详情",
        "Update installation in progress" => "正在安装更新",
        "Online updates are unavailable in this build." => "此构建不支持在线更新。",
        "Microsoft Store manages installation and updates for this build." => {
            "此构建的安装和更新由 Microsoft Store 管理。"
        }
        "MuxDock is up to date." => "MuxDock 已是最新版本。",
        "Agent-native terminal for Claude Code, Codex, and OpenCode." => {
            "面向 Claude Code、Codex 和 OpenCode 的智能体原生终端。"
        }
        "GitHub Copilot" => "GitHub Copilot",
        "Enter this code at github.com/login/device :" => {
            "请在 github.com/login/device 输入此代码："
        }
        "Codex migration checklist" => "Codex 迁移检查清单",
        "AGENTS.md rules" => "AGENTS.md 规则",
        "Imported Claude memory archive" => "已导入的 Claude 记忆归档",
        "Workflows -> Codex skills" => "工作流 -> Codex 技能",
        "Hooks/gates -> Codex checks" => "钩子/门禁 -> Codex 检查",
        "Prompt history/common prompts" => "提示词历史/常用提示词",
        "Dry run first" => "先试运行",
        "Transfer Claude Code memory..." => "迁移 Claude Code 记忆…",
        "Hide this prompt" => "隐藏此提示",
        "Default" => "默认",
        "Preset" => "预设",
        "Permission mode" => "权限模式",
        "Sandbox" => "沙箱",
        "Effort" => "推理强度",
        "Environment variables" => "环境变量",
        "Temporary (not based on a preset)" => "临时（不基于预设）",
        "Remote authentication is provided by SSH and cannot be changed here." => {
            "远端身份验证由 SSH 提供，无法在此更改。"
        }
        "KEY=VALUE per line (e.g. ANTHROPIC_BASE_URL=…)" => {
            "每行一个 KEY=VALUE（例如 ANTHROPIC_BASE_URL=…）"
        }
        "Remember as default for this row" => "记住为此行默认值",
        "Auto" => "自动",
        "Plan" => "计划",
        "Minimal" => "最低",
        "Low" => "低",
        "Medium" => "中",
        "High" => "高",
        "Auto-accept edits" => "自动接受编辑",
        "Bypass (skip all)" => "绕过（跳过全部）",
        "ReadOnly" => "只读",
        "WorkspaceWrite" => "工作区可写",
        "DangerFullAccess" => "危险：完全访问",

        // Theme names.
        "Dark+" => "深色+",
        "Light+" => "浅色+",
        "One Dark" => "One Dark",
        "Slate" => "蓝灰 Slate",
        "Paper" => "纸白 Paper",
        "Solarized Dark" => "Solarized 深色",
        "Solarized Light" => "Solarized 浅色",
        "Gruvbox Dark" => "Gruvbox 深色",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-11-29: the card menu next to 定时任务… and the dialogs it opens
    /// were still in English in the Chinese interface.
    #[test]
    fn session_card_menu_and_its_dialogs_are_translated() {
        for source in [
            "Connect to session…",
            "Publish to Session Catalog",
            "Remove from Session Catalog",
            "Edit role and purpose",
            "Connect session",
            "No other published sessions",
            "Session Catalog metadata",
            "This information is shown to connected Agents as untrusted context.",
            "Role: frontend / backend / reviewer",
            "Purpose: what this session is doing",
            "Session published to Session Catalog",
            "Session removed from Session Catalog",
            "Session Catalog metadata saved",
        ] {
            assert_ne!(
                translate(UiLanguage::SimplifiedChinese, source),
                source,
                "untranslated: {source}"
            );
        }
    }

    /// 2026-12-01: a Live Share upload card read "Upload failed: attachment
    /// transfer timed out" in English, and a failed copy said nothing at all.
    #[test]
    fn upload_card_details_and_copy_failures_are_translated() {
        assert_eq!(
            translate_dynamic_zh("Upload failed: attachment transfer timed out".to_owned()),
            "上传失败：附件传输超时"
        );
        assert_eq!(
            translate_dynamic_zh("Upload failed: host rejected".to_owned()),
            "上传失败：host rejected"
        );
        for source in [
            "Queued for relay…",
            "Waiting for Host credit…",
            "Verifying and staging on Host…",
            "the host received the file but did not confirm in time; it may still be attached",
            "copy failed: the clipboard is in use by another program",
        ] {
            assert!(zh_cn(source).is_some(), "untranslated: {source}");
        }
        assert_eq!(
            translate_dynamic_zh("copy failed: unknown".to_owned()),
            "复制失败：unknown"
        );
    }

    #[test]
    fn english_is_identity_and_unknown_chinese_keys_fall_back() {
        assert_eq!(translate(UiLanguage::English, "Settings"), "Settings");
        assert_eq!(
            translate(UiLanguage::SimplifiedChinese, "MuxDock"),
            "MuxDock"
        );
    }

    #[test]
    fn primary_navigation_and_settings_copy_have_chinese_translations() {
        assert_eq!(translate(UiLanguage::SimplifiedChinese, "Settings"), "设置");
        assert_eq!(
            translate(UiLanguage::SimplifiedChinese, "Appearance"),
            "外观"
        );
        assert_eq!(
            translate(UiLanguage::SimplifiedChinese, "Interface language"),
            "界面语言"
        );
    }

    #[test]
    fn live_share_invite_discloses_file_download_authority_in_chinese() {
        assert_eq!(
            translate(
                UiLanguage::SimplifiedChinese,
                "Anyone with the invite can view this terminal, type commands, send files, and download files the session can access until you stop sharing.",
            ),
            "获得邀请的人可查看此终端、输入命令、发送文件，并下载此会话有权访问的文件，直到你停止共享。"
        );
    }

    #[test]
    fn every_catalog_heading_field_and_shortcut_description_is_translated() {
        fn assert_catalog_text_is_translated(source: &'static str) {
            // Product names remain unchanged in Simplified Chinese.
            assert!(
                source == "Codex" || translate(UiLanguage::SimplifiedChinese, source) != source,
                "catalog text is missing a Simplified Chinese translation: {source}"
            );
        }

        for category in muxdock_core::settings::catalog() {
            assert_catalog_text_is_translated(category.label);
            for section in category.sections {
                assert_catalog_text_is_translated(section.label);
                if let muxdock_core::settings::SectionBody::Fields(fields) = section.body {
                    for field in fields {
                        assert_catalog_text_is_translated(field.label);
                        assert_catalog_text_is_translated(field.description);
                    }
                }
            }
        }
        for shortcut in muxdock_core::settings::shortcut_catalog() {
            assert_catalog_text_is_translated(shortcut.description);
        }
    }

    #[test]
    fn theme_names_are_human_readable() {
        assert_eq!(
            theme_display_name_for(UiLanguage::English, "dark_plus"),
            "Dark+"
        );
        assert_eq!(
            theme_display_name_for(UiLanguage::SimplifiedChinese, "dark_plus"),
            "深色+"
        );
        assert_eq!(
            theme_display_name_for(UiLanguage::SimplifiedChinese, "my_company"),
            "my_company"
        );
    }

    #[test]
    fn generated_first_party_status_copy_is_localized_without_touching_values() {
        assert_eq!(translate_dynamic_zh("3 tabs".into()), "3 个标签页");
        assert_eq!(
            translate_dynamic_zh("Launch muxdock · Codex".into()),
            "启动 muxdock · Codex"
        );
        assert_eq!(
            translate_dynamic_zh("Balance: 3.5 USD remaining".into()),
            "余额：剩余 3.5 USD"
        );
        assert_eq!(
            translate_dynamic_zh("2 agents · 1 running · 1 done".into()),
            "2 个智能体 · 1 个运行中 · 1 个已完成"
        );
        assert_eq!(
            translate_dynamic_zh("uploading 2 file(s)…".into()),
            "正在上传 2 个文件…"
        );
        assert_eq!(
            translate_dynamic_zh("open failed: access denied".into()),
            "打开失败：access denied"
        );
        assert_eq!(
            translate_dynamic_zh("Last connected 12m ago".into()),
            "上次连接于 12 分钟前"
        );
        assert_eq!(
            translate_dynamic_zh("Downloading and verifying version 0.2.0…".into()),
            "正在下载并验证版本 0.2.0…"
        );
        assert_eq!(
            translate_dynamic_zh("Version 0.2.0 is ready to install.".into()),
            "版本 0.2.0 已准备好安装。"
        );
        assert_eq!(
            translate_dynamic_zh("Restart to update 0.2.0".into()),
            "重启以更新至 0.2.0"
        );
        assert_eq!(
            translate(UiLanguage::SimplifiedChinese, "Connecting to SSH host…"),
            "正在连接 SSH 主机…"
        );
        assert_eq!(
            translate(UiLanguage::SimplifiedChinese, "Verifying on remote…"),
            "正在远端校验…"
        );
        assert_eq!(
            translate(UiLanguage::SimplifiedChinese, "Verifying signature…"),
            "正在验证签名…"
        );
        assert_eq!(
            translate_dynamic_zh("Downloading update 0.2.0 (42%)".into()),
            "正在下载更新 0.2.0 (42%)"
        );
    }

    #[test]
    fn primary_dialog_and_navigation_keys_have_chinese_copy() {
        for key in [
            "Orchestrators",
            "Create Orchestrator",
            "Orchestrator directory",
            "Open Orchestrator directory",
            "Agent Dock",
            "Projects",
            "Settings",
            "Search…",
            "Recent ▾",
            "+ New ▾",
            "Add project",
            "Choose where the project lives",
            "No SSH hosts yet",
            "WSL distribution",
            "Type a path or browse",
            "Defaults to the folder name",
            "Shared projects",
            "Edit SSH host",
            "Session history",
            "Choose Local Folder",
            "Connect to SSH Host",
            "Authentication required",
            "Share this session",
            "Join Live Session...",
            "Join live session",
            "RECENT SESSIONS",
            "Reconnect",
            "Forget",
            "Clear unavailable",
            "Some saved invites could not be removed.",
            "Default server",
            "Start sharing",
            "Send to test agent",
            "Provider",
            "Preset",
            "Permission mode",
            "Environment variables",
            "Save as preset…",
            "Restart session sharing",
            "Live Share relay: connected",
            "session browser link copied",
            "Could not locate config directory",
        ] {
            assert_ne!(
                translate(UiLanguage::SimplifiedChinese, key),
                key,
                "missing Simplified Chinese copy for {key}"
            );
        }
    }
}

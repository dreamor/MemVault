import { useSyncExternalStore } from "react";

export type Locale = "en" | "zh";
export type Theme = "dark" | "light";

const LOCALE_KEY = "memvault.locale";
const THEME_KEY = "memvault.theme";

/* ------------------------------------------------------------------ */
/* Message dictionary — every key exists in both locales.              */
/* ------------------------------------------------------------------ */

type Entry = { en: string; zh: string };

const MESSAGES: Record<string, Entry> = {
  // Tabs
  "tab.memories": { en: "Memories ({count})", zh: "记忆 ({count})" },
  "tab.episodic": { en: "Episodic ({count})", zh: "情境 ({count})" },
  "tab.search": { en: "Search", zh: "搜索" },
  "tab.reviewUncounted": { en: "Review", zh: "评审" },
  "tab.review": { en: "Review ({count})", zh: "评审 ({count})" },
  "tab.learning": { en: "Learning", zh: "经验" },
  "tab.stats": { en: "Stats", zh: "统计" },
  "learning.title": { en: "Learned actions", zh: "经验管理" },
  "learning.evolution": { en: "Suggestions", zh: "进化建议" },
  "learning.assessment": { en: "Revision outcomes", zh: "修订效果" },
  "learning.lineage": { en: "Version history", zh: "演进历史" },
  "learning.interrupted": { en: "Rollback interrupted the comparison", zh: "回滚中断了比较窗口" },
  "learning.pause_interrupted": { en: "A pause interrupted the comparison", zh: "暂停中断了比较窗口" },
  "learning.follow_pause_interrupted": { en: "Interrupted by a pause", zh: "暂停中断了后续观察" },
  "learning.task_retries": { en: "Repeated tasks in the sample", zh: "样本包含同一任务的多次执行" },
  "learning.task_unknown": { en: "Task identity incomplete", zh: "部分执行缺少任务标识" },
  "learning.task_counts": { en: "Across windows: {retries} repeat runs, {missing} without task IDs. No confidence bounds.", zh: "各窗口合计：重复执行 {retries} 次，缺少任务标识 {missing} 次。暂不估计置信区间。" },
  "learning.window_tasks": { en: "{n} identified tasks in this window · First check passed: {first} · Final success among closed tasks: {final}", zh: "本窗口已标识任务 {n} 个 · 首次检查通过：{first} · 已关闭任务成功：{final}" },
  "learning.retry_cost": { en: "Retry time: {ms} ms ({timed}/{total} timed)", zh: "重试耗时：{ms} 毫秒（已计时 {timed}/{total}）" },
  "learning.keep": { en: "Keep", zh: "建议保留" },
  "learning.observe": { en: "Observe", zh: "继续观察" },
  "learning.revise": { en: "Review revision", zh: "建议复核修订" },
  "learning.review_rollback": { en: "Review rollback", zh: "建议复核是否回滚" },
  "learning.mix_gap": { en: "Insufficient difficulty overlap", zh: "同难度可比样本占比不足" },
  "learning.persistent_drop": { en: "Sustained decline after adjustment", zh: "难度校正后持续退化" },
  "learning.persistent_gain": { en: "Sustained gain after adjustment", zh: "难度校正后持续改善" },
  "learning.decline": { en: "Adjusted decline in at least one window", zh: "至少一个窗口校正后下降" },
  "learning.review_signal": { en: "Negative feedback or execution alert", zh: "存在负面反馈或执行预警" },
  "learning.await_follow": { en: "First-week gain needs follow-up", zh: "首周改善仍需后续验证" },
  "learning.uncertain": { en: "No clear sustained change", zh: "尚无明确的持续变化" },
  "learning.adjusted": { en: "Week 1 at prior difficulty mix", zh: "按原难度占比校正的首周变化" },
  "learning.reversed": { en: "Adjusted and overall trends point in opposite directions", zh: "校正后与总体变化方向相反" },
  "learning.interval": { en: "{delta} pp · 95% bounds [{low}, {high}] pp", zh: "{delta} 个百分点 · 95% 区间 [{low}, {high}] 个百分点" },
  "learning.follow": { en: "Days 8–28", zh: "第 8 至 28 天" },
  "learning.follow_pending": { en: "Awaiting day 28", zh: "未满 28 天" },
  "learning.follow_interrupted": { en: "Interrupted by rollback", zh: "回滚中断观察" },
  "learning.follow_replaced": { en: "Replaced before day 28", zh: "未满 28 天已被替换" },
  "learning.follow_insufficient": { en: "Insufficient comparable evidence", zh: "可比证据不足" },
  "learning.matched": { en: "Matched {matched}/{total} · Unrated {missing}", zh: "可比 {matched}/{total} · 未标难度 {missing}" },
  "learning.duration": { en: "Mean {mean} ms ({n} timed)", zh: "平均 {mean} 毫秒（计时 {n} 次）" },
  "learning.repeats": { en: "Repeats {repeats}/{n} fingerprinted failures", zh: "重复 {repeats} 次 / 有指纹的失败 {n} 次" },
  "learning.step": { en: "1 verified edit", zh: "1 次已核实修订" },
  "learning.steps": { en: "{count} verified edits", zh: "{count} 次已核实修订" },
  "learning.baseline": { en: "Latest vs earliest observed window", zh: "最新与最早观察窗口对比" },
  "learning.short_window": { en: "Version replaced within 7 days", zh: "版本生效不足 7 天即被替换" },
  "learning.easy": { en: "Easy", zh: "简单" },
  "learning.medium": { en: "Medium", zh: "中等" },
  "learning.hard": { en: "Hard", zh: "困难" },
  "learning.strata": { en: "By task difficulty", zh: "按任务难度比较" },
  "learning.unmatched": { en: "Insufficient matched difficulty data", zh: "同难度样本不足" },
  "learning.raw": { en: "Overall pass rate", zh: "总体通过率" },
  "learning.samples": { en: "{before} vs {after} verified", zh: "验证 {before} 次 → {after} 次" },
  "learning.improved": { en: "Pass rate improved", zh: "通过率改善" },
  "learning.regressed": { en: "Pass rate dropped. Review rollback.", zh: "通过率退化，建议复核是否回滚" },
  "learning.stable": { en: "Change under 20 points", zh: "变化不足 20 个百分点" },
  "learning.observing": { en: "Observing until {date}", zh: "观察中，截止 {date}" },
  "learning.insufficient": { en: "Fewer than 5 verified runs on at least one side", zh: "至少一侧验证不足 5 次" },
  "learning.low_coverage": { en: "Coverage below 60% on at least one side", zh: "至少一侧验证覆盖率低于 60%" },
  "learning.incomparable": { en: "No comparable execution check", zh: "缺少可比较的执行检查" },
  "learning.inactive": { en: "Comparison unavailable for this version state", zh: "当前版本状态不适合比较" },
  "learning.approvedAt": { en: "Approved {date}", zh: "批准时间：{date}" },
  "learning.points": { en: "{delta} pp", zh: "{delta} 个百分点" },
  "learning.before": { en: "7d before", zh: "修订前 7 天" },
  "learning.after": { en: "7d after", zh: "修订后 7 天" },
  "learning.partial": { en: "Since edit", zh: "修订后至今" },
  "learning.duplicate": { en: "Same rule and trigger. Consider keeping one version active.", zh: "规则和条件相同，建议只保留一个启用版本。" },
  "learning.conflict": { en: "Overlapping triggers require opposite results.", zh: "触发范围重叠，对同一结果的要求相反。" },
  "learning.shared": { en: "Proven in multiple projects. Consider a shared template.", zh: "多个项目均有成功验证和正向反馈，可提炼为共用模板。" },
  "learning.retire": { en: "Repeated harmful feedback. Review for retirement.", zh: "多次收到有害反馈，建议复核是否淘汰。" },
  "learning.preview": { en: "Proposed revision", zh: "修订预览" },
  "learning.propose": { en: "Submit for review", zh: "提交修订审核" },
  "learning.compare": { en: "View related version", zh: "查看关联版本" },
  "learning.search": { en: "Search projects, rules or conditions", zh: "搜索项目、规则或条件" },
  "learning.all": { en: "All versions", zh: "全部版本" },
  "learning.alert": { en: "Review signals", zh: "复核提示" },
  "learning.active": { en: "Eligible", zh: "可用" },
  "learning.paused": { en: "Paused", zh: "手动暂停" },
  "learning.pending": { en: "Pending", zh: "待审核" },
  "learning.suspended": { en: "Suspended", zh: "自动停用" },
  "learning.downranked": { en: "Downranked", zh: "已降权" },
  "learning.revision": { en: "Needs revision", zh: "待修订" },
  "learning.superseded": { en: "Replaced", zh: "已替换" },
  "learning.invalid": { en: "Invalid scope or rule", zh: "范围或规则无效" },
  "learning.expired": { en: "Expired", zh: "已过期" },
  "learning.archived": { en: "Archived", zh: "已归档" },
  "learning.review_repeated_test_failure": { en: "Same test failure twice in a row", zh: "连续两次出现相同测试失败" },
  "learning.review_pass_rate_drop": { en: "Weekly pass rate dropped by at least 25 points", zh: "周通过率下降至少 25 个百分点" },
  "learning.refresh": { en: "Refresh", zh: "刷新" },
  "learning.empty": { en: "No learned actions yet", zh: "暂无经验" },
  "learning.noMatch": { en: "No matching versions", zh: "没有匹配的版本" },
  "learning.period": { en: "Period", zh: "周期" },
  "learning.month": { en: "Last 30 days", zh: "近 30 天" },
  "learning.week": { en: "Last 7 days", zh: "近 7 天" },
  "learning.previous": { en: "Prior 7 days", zh: "前 7 天" },
  "learning.deliveries": { en: "Delivered", zh: "投递" },
  "learning.verified": { en: "Verified", zh: "已验证" },
  "learning.failed": { en: "Failed", zh: "失败" },
  "learning.coverage": { en: "Coverage", zh: "覆盖率" },
  "learning.rate": { en: "Pass rate", zh: "通过率" },
  "learning.feedback": { en: "30-day feedback: {total} reports, {useful} useful, {harmful} harmful", zh: "近 30 天反馈：共 {total} 次，有用 {useful} 次，有害 {harmful} 次" },
  "learning.prior": { en: "Previous version", zh: "上一版本" },
  "learning.pause": { en: "Pause", zh: "暂停" },
  "learning.resume": { en: "Resume", zh: "恢复" },
  "learning.revert": { en: "Restore previous version", zh: "回滚至上一版" },
  "learning.confirm": { en: "Confirm: {action}?", zh: "确认{action}？" },
  "tab.system": { en: "System", zh: "系统" },
  "tab.data": { en: "Data", zh: "数据" },
  "tab.agents": { en: "Agents", zh: "智能体" },
  "tab.settings": { en: "Settings", zh: "设置" },

  // Header
  "header.extract": { en: "Extract from Text", zh: "从文本提取" },
  "header.newMemory": { en: "+ New Memory", zh: "+ 新建记忆" },

  // Memories toolbar
  "memories.allNamespaces": { en: "All namespaces", zh: "全部命名空间" },
  "pagination.prev": { en: "← Prev", zh: "← 上一页" },
  "pagination.next": { en: "Next →", zh: "下一页 →" },
  "pagination.page": { en: "Page {n}", zh: "第 {n} 页" },
  "memories.empty": {
    en: 'No memories stored yet. Use the CLI, MCP Server, or the "New Memory" button above.',
    zh: '暂无记忆。你可通过 CLI、MCP 服务或上方“新建记忆”按钮创建。',
  },
  "card.reviewed": { en: "Reviewed", zh: "已评审" },
  "card.steps": { en: "{n} steps", zh: "{n} 步" },

  // Episodic
  "episodic.title": { en: "Report Task Outcome", zh: "记录任务结果" },
  "episodic.hint": {
    en: "Record what an agent just did. Failures are reflected into lessons that get injected into similar future sessions.",
    zh: "记录智能体刚刚完成的工作。失败会转化为教训，并在未来相似的会话中注入。",
  },
  "episodic.task": { en: "Task", zh: "任务" },
  "episodic.taskPlaceholder": { en: "deploy the dashboard", zh: "例如：部署 dashboard" },
  "episodic.status": { en: "Status", zh: "状态" },
  "episodic.type": { en: "Type", zh: "类型" },
  "episodic.typePlaceholder": { en: "deploy", zh: "例如：部署" },
  "episodic.namespace": { en: "Namespace", zh: "命名空间" },
  "episodic.cause": { en: "Cause (drives lesson reflection)", zh: "原因（驱动教训反思）" },
  "episodic.causePlaceholder": { en: "missing env var", zh: "例如：缺少环境变量" },
  "episodic.record": { en: "Record Outcome", zh: "记录结果" },
  "episodic.recorded": { en: "Recorded {id}", zh: "已记录 {id}" },
  "episodic.lesson": { en: "Lesson ({source}): {lesson}", zh: "教训（来源：{source}）：{lesson}" },
  "episodic.listTitle": { en: "Episodes ({count})", zh: "情境 ({count})" },
  "episodic.filterAria": { en: "Filter by outcome status", zh: "按结果状态筛选" },
  "episodic.allOutcomes": { en: "All outcomes", zh: "全部结果" },
  "episodic.empty": { en: "No task outcomes recorded yet.", zh: "暂无任务结果记录。" },
  "episodic.colTime": { en: "Time", zh: "时间" },
  "episodic.colTask": { en: "Task", zh: "任务" },
  "episodic.colStatus": { en: "Status", zh: "状态" },
  "episodic.colType": { en: "Type", zh: "类型" },
  "episodic.colCause": { en: "Cause", zh: "原因" },
  "episodic.colLesson": { en: "Lesson", zh: "教训" },

  // Search
  "search.modeAria": { en: "Search mode", zh: "搜索模式" },
  "search.placeholder": { en: "Search memories...", zh: "搜索记忆…" },
  "search.expandRelations": { en: "Expand relations", zh: "展开关联" },
  "search.runAria": { en: "Run search", zh: "执行搜索" },
  "search.timeFilters": { en: "Time filters", zh: "时间过滤" },
  "search.timeFiltersActive": { en: "(active)", zh: "（已启用）" },
  "search.asOf": { en: "As of (valid-time)", zh: "截至时刻（有效时间）" },
  "search.occurredFrom": { en: "Occurred from", zh: "发生时间起" },
  "search.occurredTo": { en: "Occurred to", zh: "发生时间止" },
  "search.timeFiltersHint": {
    en: "Two different questions. “As of” asks what MemVault believed at that instant — results come back reconstructed to the state they held then, and memories deleted or superseded afterwards still appear. “Occurred” filters on when the fact itself happened, and never matches memories saved without a date. Times are entered in your local zone and sent as UTC.",
    zh: "这是两个不同的问题。「截至时刻」问的是 MemVault 在那一刻**相信什么**——结果会重建到当时的状态返回,此后被删除或取代的记忆也会出现。「发生时间」过滤的是事实**本身何时发生**,且永不匹配未标日期的记忆。时间按你的本地时区输入,以 UTC 发送。",
  },
  "search.asOfSourceLive": {
    en: "state at that instant: unchanged since",
    zh: "当时状态：此后未改动",
  },
  "search.asOfSourceHistory": {
    en: "state at that instant: reconstructed from snapshot #{id}, replaced {when}",
    zh: "当时状态：由快照 #{id} 重建，该快照于 {when} 被替换",
  },
  "search.empty": { en: "No results found.", zh: "未找到结果。" },

  // Review
  "review.title": { en: "Pending Review ({count})", zh: "待评审 ({count})" },
  "review.titleUncounted": { en: "Pending Review", zh: "待评审" },
  "review.loading": { en: "Loading pending review…", zh: "正在加载待评审项…" },
  "review.loadFailed": { en: "Could not load pending review: {error}", zh: "无法加载待评审项：{error}" },
  "review.retry": { en: "Retry", zh: "重试" },
  "review.batchTargetGone": {
    en: "Deselect proposals with a missing target before approving.",
    zh: "请取消勾选目标已不存在的提案，再批量通过。",
  },
  "review.empty": { en: "All memories have been reviewed.", zh: "所有记忆均已评审完成。" },
  "review.approve": { en: "Approve", zh: "通过" },
  "review.quickEdit": { en: "Quick Edit", zh: "快速编辑" },
  "review.reject": { en: "Reject", zh: "拒绝" },
  "review.batchControls": { en: "Batch review", zh: "批量评审" },
  "review.selectAllLoaded": { en: "Select all loaded", zh: "全选已加载项" },
  "review.selectItem": { en: "Select {content} ({id})", zh: "选择 {content}（{id}）" },
  "review.selectedCount": { en: "{count} selected", zh: "已选 {count} 项" },
  "review.approveSelected": { en: "Approve selected", zh: "批量通过" },
  "review.rejectSelected": { en: "Reject selected", zh: "批量拒绝" },
  "review.batchTitle.approve": { en: "Approve {count} selected?", zh: "通过选中的 {count} 项？" },
  "review.batchTitle.reject": { en: "Reject {count} selected?", zh: "拒绝选中的 {count} 项？" },
  "review.batchHint.approve": {
    en: "Approving a proposed edit replaces its target memory.",
    zh: "通过修改提案会取代其目标记忆。",
  },
  "review.batchHint.reject": {
    en: "Rejection removes only the selected pending entries. Rejecting a proposal alone leaves its target unchanged.",
    zh: "拒绝只移除选中的待评审项。单独拒绝提案不会改动其目标记忆。",
  },
  "review.batchProgress": { en: "{done} of {total} processed", zh: "已处理 {done} / {total} 项" },
  "review.batchResult": { en: "{succeeded} succeeded, {failed} failed", zh: "成功 {succeeded} 项，失败 {failed} 项" },
  "review.batchFailureDetails": { en: "Failure details", zh: "失败详情" },
  "review.batchConflict": {
    en: "Selection contains competing edits or both an edit and its target. Resolve them individually before approving.",
    zh: "所选项包含竞争提案，或同时选中了提案与其目标。请分开评审后再通过。",
  },
  "review.batchStale": {
    en: "The pending list changed. Close this dialog and review your selection again.",
    zh: "待评审列表已变更，请关闭此窗口并重新确认所选项。",
  },
  // Pending edit proposals (§9.3.1). A proposal is indistinguishable from a
  // near-duplicate draft without this block, so the review UI has to say what it
  // is, show the diff, and state what each action would do.
  "review.proposalBadge": { en: "Proposed edit — not a new memory", zh: "修改提案 —— 不是新记忆" },
  "review.proposalTarget": { en: "Would replace", zh: "将取代" },
  "review.proposalCurrent": { en: "Current", zh: "当前" },
  "review.proposalProposed": { en: "Proposed", zh: "提案" },
  "review.proposalOnApprove": {
    en: "Approving supersedes the target: it stops injecting and this text takes over.",
    zh: "通过将取代目标记忆：目标停止注入，改由此文本生效。",
  },
  "review.proposalOnReject": {
    en: "Rejecting deletes only the proposal — the target was never changed.",
    zh: "拒绝只删除提案本身 —— 目标记忆从未被改动。",
  },
  "review.proposalTargetGone": {
    en: "The target no longer exists. This proposal cannot be approved, but it can be rejected.",
    zh: "目标已不存在。此提案不能通过，但仍可拒绝。",
  },
  "review.proposalTargetSuperseded": {
    en: "The target has since been superseded by another memory — check that this edit is still the right one.",
    zh: "目标此后已被另一条记忆取代 —— 请确认此修改是否仍然适用。",
  },
  "review.proposalNotDuplicate": {
    en: "This is not a duplicate: rejecting it as one would silently discard a correction.",
    zh: "这不是重复项：把它当重复项拒绝会静默丢掉一次修正。",
  },
  "detail.expiresAt": { en: "Expires at", zh: "有效期至" },  "detail.expired": { en: "expired, no longer injected", zh: "已过期，不再注入" },
  "detail.archivedAt": { en: "Archived at", zh: "归档于" },
  // Progressive disclosure (§6.5): a memory shortened to fit the budget was
  // still delivered, so it must not be filed under "skipped".
  "agents.degraded": {
    en: "Shortened to fit the token budget ({count})",
    zh: "为适应 token 预算而被缩短（{count} 条）",
  },
  "agents.degradedLevel": { en: "level", zh: "级别" },

  // Stats
  "stats.total": { en: "Total Memories", zh: "记忆总数" },
  "stats.must": { en: "MUST Rules", zh: "MUST 规则" },
  "stats.references": { en: "References", zh: "参考资料" },
  "stats.reviewed": { en: "Reviewed", zh: "已评审" },
  "stats.l3": { en: "L3 (Persona)", zh: "L3（人格）" },
  "stats.l2": { en: "L2 (Scenario)", zh: "L2（场景）" },
  "stats.l1": { en: "L1 (Atom)", zh: "L1（原子）" },
  "stats.skills": { en: "Skills", zh: "技能" },
  "stats.pipeline": { en: "Pipeline Actions", zh: "流水线操作" },
  "stats.promote": { en: "Run Promote (L1→L2→L3)", zh: "运行提升 (L1→L2→L3)" },
  "stats.decay": { en: "Run Decay", zh: "运行衰减" },
  "stats.dedup": { en: "Run Dedup", zh: "运行去重" },
  "stats.agents": { en: "Connected Agents", zh: "已连接智能体" },
  "stats.noAgents": { en: "No agents have written memories yet.", zh: "暂无智能体写入记忆。" },
  "stats.complianceTitle": { en: "Compliance (last {count} sessions)", zh: "合规（最近 {count} 个会话）" },
  "stats.complianceDisabled": { en: "Compliance tracking is not enabled on this database.", zh: "此数据库未启用合规追踪。" },
  "stats.sessions": { en: "Sessions", zh: "会话数" },
  "stats.overallRate": { en: "Average Session MUST Rate", zh: "会话平均 MUST 合规率" },
  "stats.mustRate": { en: "MUST Rate", zh: "MUST 合规率" },
  "stats.colSession": { en: "Session", zh: "会话" },
  "stats.colAgent": { en: "Agent", zh: "智能体" },
  "stats.colInjected": { en: "Injected", zh: "已注入" },
  "stats.colMust": { en: "MUST ✓/✗", zh: "MUST ✓/✗" },
  "stats.colRef": { en: "REF ✓/✗", zh: "REF ✓/✗" },
  "stats.colRate": { en: "MUST Rate", zh: "MUST 合规率" },
  "stats.sessionTitle": { en: "Session {id} — {agent}", zh: "会话 {id} — {agent}" },
  "stats.closeAria": { en: "Close session detail", zh: "关闭会话详情" },
  "stats.injected": { en: "Injected", zh: "已注入" },
  "stats.mustFollowed": { en: "MUST Followed", zh: "MUST 遵守" },
  "stats.mustViolated": { en: "MUST Violated", zh: "MUST 违反" },
  "stats.refFollowed": { en: "REF Followed", zh: "REF 遵守" },
  "stats.refViolated": { en: "REF Violated", zh: "REF 违反" },
  "stats.pending": { en: "Pending", zh: "待处理" },
  "stats.compliance": { en: "Compliance", zh: "合规率" },
  "stats.effectivenessTitle": { en: "Injection Effectiveness (auto-judged from record_outcome)", zh: "注入效果（由 record_outcome 自动判定）" },
  "stats.effectivenessDisabled": { en: "Effectiveness tracking is not enabled on this database.", zh: "此数据库未启用效果追踪。" },
  "stats.useful": { en: "Useful", zh: "有用" },
  "stats.neutral": { en: "Neutral", zh: "中性" },
  "stats.harmful": { en: "Harmful", zh: "有害" },
  "stats.insufficient": { en: "Insufficient Ctx", zh: "上下文不足" },
  "stats.unjudged": { en: "Unjudged", zh: "未判定" },
  "stats.usefulRate": { en: "Usefulness Rate", zh: "有用率" },
  "stats.harmfulRate": { en: "Harmful Rate", zh: "有害率" },
  "stats.allTime": { en: "All time", zh: "全量" },
  "stats.recentEvents": { en: "Recent (up to {count} injections)", zh: "近期（最多 {count} 条注入）" },
  "stats.unknown": { en: "Unknown", zh: "无法判定" },
  "stats.coverage": { en: "Judged Coverage", zh: "已判定覆盖率" },
  "common.yes": { en: "yes", zh: "是" },
  "common.no": { en: "no", zh: "否" },
  "all.required": { en: "Required", zh: "必填" },
  "all.recommended": { en: "Recommended", zh: "推荐" },
  "all.optional": { en: "Optional", zh: "可选" },
  "all.default": { en: "Default", zh: "默认" },
  "system.enabled": { en: "available", zh: "可用" },
  "system.disabled": { en: "not available", zh: "不可用" },

  // System
  "system.storageBackend": { en: "Storage Backend", zh: "存储后端" },
  "system.storageBackendHint": {
    en: "Which MemoryStore is active. Backup/checkpoints/restore are sqlite-only.",
    zh: "当前生效的存储实现。备份/历史快照/恢复仅支持 sqlite 后端。",
  },
  "system.capabilities": { en: "Capabilities", zh: "能力" },
  "system.capabilitiesHint": { en: "What degrades without an embedding provider configured.", zh: "未配置 embedding 提供方时，以下能力会降级。" },
  "system.metrics": { en: "Metrics", zh: "指标" },
  "system.metricsEmpty": { en: "No memvault_* counters reported yet.", zh: "暂无 memvault_* 指标上报。" },
  "system.doctor": { en: "Doctor", zh: "诊断" },
  "system.doctorHint": {
    en: "Read-only hygiene scan (dangling pointers, stale/unarchived memories, live contradictions, near-duplicates, review backlog). Scans the whole store — run on demand, not automatically.",
    zh: "只读健康检查（悬空指针、过期/未归档记忆、活跃矛盾、近似重复、评审积压）。扫描整个存储 — 按需运行，不会自动执行。",
  },
  "system.doctorRun": { en: "Run Doctor", zh: "运行诊断" },
  "system.doctorScanning": { en: "Scanning…", zh: "扫描中…" },
  "system.doctorSummary": { en: "{count} memories scanned · {warnings} warning(s)", zh: "已扫描 {count} 条记忆 · {warnings} 项警告" },

  // Data
  "data.exportImport": { en: "Export / Import", zh: "导出 / 导入" },
  "data.exportHint": {
    en: "Export downloads a JSON file shaped exactly like what Import expects back — round trips through the same file.",
    zh: "导出会下载一个 JSON 文件，其结构与导入期待的文件完全一致 — 可经同一文件往返。",
  },
  "data.format": { en: "Format", zh: "格式" },
  "data.namespaceFilter": { en: "Namespace (optional filter)", zh: "命名空间（可选过滤）" },
  "data.namespacePlaceholder": { en: "all namespaces", zh: "全部命名空间" },
  "data.exporting": { en: "Exporting…", zh: "导出中…" },
  "data.export": { en: "Export", zh: "导出" },
  "data.importing": { en: "Importing…", zh: "导入中…" },
  "data.importFile": { en: "Import from file", zh: "从文件导入" },
  "data.imported": { en: "Imported {count}", zh: "已导入 {count}" },
  "data.importSkipped": { en: "{count} file(s) skipped: {list}", zh: "跳过 {count} 个文件：{list}" },
  "data.backup": { en: "Backup", zh: "备份" },
  "data.backupHint": { en: "Point-in-time SQLite snapshot, downloaded directly — nothing kept on the server.", zh: "SQLite 时点快照，直接下载 — 服务器不保留任何内容。" },
  "data.creating": { en: "Creating…", zh: "创建中…" },
  "data.createBackup": { en: "Create Backup", zh: "创建备份" },
  "data.importSkills": { en: "Import Skills from SOP", zh: "从 SOP 导入技能" },
  "data.importSkillsHint": {
    en: "Paste a Markdown SOP; each #/## heading becomes a skill (trigger:/verification: lines and list items become its metadata).",
    zh: "粘贴 Markdown SOP；每个 #/## 标题成为一个技能（trigger:/verification: 行与列表项构成其元数据）。",
  },
  "data.sopPlaceholder": {
    en: "# Deploy the dashboard\ntrigger: user asks to deploy\n1. Build the frontend\n2. Run the release script\nverification: check the health endpoint",
    zh: "# 部署 dashboard\ntrigger: user asks to deploy\n1. Build the frontend\n2. Run the release script\nverification: check the health endpoint",
  },
  "data.approveImmediately": { en: "Approve immediately (skip review inbox)", zh: "立即审批（跳过评审收件箱）" },
  "data.importSkillsBtn": { en: "Import Skills", zh: "导入技能" },
  "data.importedSkills": { en: "Imported {count} skill(s)", zh: "已导入 {count} 个技能" },
  "data.skippedNoSteps": { en: "{count} section(s) skipped (no steps)", zh: "跳过 {count} 个章节（无步骤）" },
  "data.skillLine": { en: "{title} ({count} steps)", zh: "{title}（{count} 步）" },
  "data.agentImport": { en: "Import from Other Agents", zh: "从其他智能体导入" },
  "data.agentImportHint": {
    en: "Reads memory files on this machine (Claude Code, Codex CLI, Hermes, Qoder, OpenClaw) — only useful when this server runs on the same machine as those agents. Imported candidates always land unreviewed in the Review inbox.",
    zh: "读取本机上的记忆文件（Claude Code、Codex CLI、Hermes、Qoder、OpenClaw）— 仅当服务器与这些智能体运行在同一台机器时才有用。导入的候选始终以未评审状态进入评审收件箱。",
  },
  "data.scanning": { en: "Scanning…", zh: "扫描中…" },
  "data.scanAgents": { en: "Scan for Agents", zh: "扫描智能体" },
  "data.notDetected": { en: "not detected on this machine", zh: "本机未检测到" },
  "data.sourceFiles": { en: "Source files ({count})", zh: "来源文件（{count}）" },
  "data.preview": { en: "Preview", zh: "预览" },
  "data.previewing": { en: "Previewing…", zh: "预览中…" },
  "data.namespaceOverride": { en: "Namespace override (optional)", zh: "命名空间覆盖（可选）" },
  "data.previewHint": { en: "{display}: {files} file(s) scanned, {candidates} candidate(s)", zh: "{display}：扫描了 {files} 个文件，{candidates} 个候选" },
  "data.noCandidates": { en: "No new candidates to import.", zh: "没有新的候选可导入。" },
  "data.heuristicTitle": { en: "Best-effort guess against an unconfirmed source format — verify before approving", zh: "针对未确认源格式的最佳猜测 — 审批前请核实" },
  "data.heuristic": { en: "heuristic", zh: "启发式" },
  "data.selectiveImportUnavailable": { en: "Update the MemVault server to enable selective import.", zh: "请更新 MemVault 服务以使用选择导入。" },
  "data.importCandidates": { en: "Import selected ({count})", zh: "导入已选（{count}）" },
  "data.importRunPrefix": { en: "Imported {count} · skipped {skipped} duplicate(s) — check the", zh: "已导入 {count} · 跳过 {skipped} 个重复项 — 请到" },
  "data.importRunSuffix": { en: "to approve them.", zh: "审批。" },
  "data.reviewTab": { en: "Review tab", zh: "评审页" },

  // Agents
  "agents.title": { en: "Agent Profiles", zh: "智能体配置" },
  "agents.hint": {
    en: "Read-only view of the agent registry (agents.yaml or built-in defaults) — injection rules per agent. Editing isn't supported from the dashboard; edit the YAML file and restart the server.",
    zh: "智能体注册表（agents.yaml 或内置默认）的只读视图 — 每个智能体的注入规则。dashboard 不支持编辑；请修改 YAML 文件并重启服务器。",
  },
  "agents.colId": { en: "ID", zh: "ID" },
  "agents.colDesc": { en: "Description", zh: "描述" },
  "agents.colMax": { en: "Max memories", zh: "最大记忆数" },
  "agents.colBudget": { en: "Token budget", zh: "Token 预算" },
  "agents.colPriority": { en: "Priority order", zh: "优先级顺序" },
  "agents.colNamespace": { en: "Namespace filter", zh: "命名空间过滤" },
  "agents.colExcluded": { en: "Excluded types", zh: "排除类型" },
  "agents.colApiKey": { en: "API key", zh: "API 密钥" },
  "agents.loadingPreview": { en: "Loading injection preview…", zh: "正在加载注入预览…" },
  "agents.whatReceives": { en: "What agent {profile} receives", zh: "智能体 {profile} 将接收的内容" },
  "agents.sessionSuffix": { en: " — session {id}", zh: " — 会话 {id}" },
  "agents.previewHint": {
    en: "Same pipeline as MCP session_start — MUST/REF instructions, semantic candidates, and every drop reason. Format: {format}.",
    zh: "与 MCP session_start 同一管线 — MUST/REF 指令、语义候选以及每条丢弃原因。格式：{format}。",
  },
  "agents.drops": { en: "Explainable drops ({count}):", zh: "可解释的丢弃（{count}）：" },
  "agents.nothing": { en: "Nothing to inject for this agent.", zh: "此智能体无可注入内容。" },
  "agents.namespaces": { en: "Namespaces", zh: "命名空间" },
  "agents.namespacesHint": {
    en: "Namespaces aren't a first-class entity — this aggregates the memory counts per namespace already reachable from the Memories tab's filter.",
    zh: "命名空间并非一等实体 — 此处汇总每个命名空间的记忆数量，与记忆页筛选器中的一致。",
  },
  "agents.noNamespaces": { en: "No namespaces yet.", zh: "暂无命名空间。" },

  // Settings
  "settings.title": { en: "Settings", zh: "设置" },
  "settings.backend": { en: "Backend connection", zh: "后端连接" },
  "settings.checking": { en: "Checking…", zh: "检查中…" },
  "settings.connected": { en: "● Connected", zh: "● 已连接" },
  "settings.unreachable": { en: "● Unreachable — is memvault-mcp running with --transport http?", zh: "● 无法连接 — memvault-mcp 是否已通过 --transport http 运行？" },
  "settings.apiKey": { en: "API key", zh: "API 密钥" },
  "settings.apiKeyHint": {
    en: "Sent as X-MemVault-Api-Key for admin-protected REST routes (required when the server registers an admin key in agents.yaml). Leave empty if no key is configured.",
    zh: "作为 X-MemVault-Api-Key 发送给受管理员保护的 REST 路由（当服务器在 agents.yaml 中注册了管理密钥时需要）。未配置密钥时留空即可。",
  },
  "settings.save": { en: "Save", zh: "保存" },
  "settings.saved": { en: "Saved.", zh: "已保存。" },
  "settings.agentId": { en: "Agent ID", zh: "智能体 ID" },
  "settings.agentIdHint": {
    en: "Sent as X-MemVault-Agent-Id (default admin), and used to label memories created here as dashboard. Override in the app config only if your server's registry uses a different admin agent.",
    zh: "作为 X-MemVault-Agent-Id 发送（默认为 admin），用于把在此创建的记忆标记为 dashboard 来源。仅当服务器注册表使用不同的管理智能体时，才在应用配置中覆盖。",
  },
  "settings.access": { en: "Access", zh: "访问" },
  "settings.accessHint": {
    en: "This Dashboard fetches the REST API served by memvault-mcp --db ~/.memvault/data.db --transport http --serve-web dist — the same protocol the Obsidian client uses. Run it on the machine that owns the SQLite file.",
    zh: "本 Dashboard 访问由 memvault-mcp --db ~/.memvault/data.db --transport http --serve-web dist 提供的 REST API — 与 Obsidian 客户端使用相同的协议。请在持有 SQLite 文件的机器上运行。",
  },

  // Detail
  "detail.close": { en: "Close", zh: "关闭" },
  "detail.title": { en: "Memory Detail", zh: "记忆详情" },
  "detail.relations": { en: "Relations", zh: "关联" },
  "detail.evidence": { en: "Evidence ({count}) · supports {supports} · contradicts {contradicts}", zh: "证据（{count}）· 支持 {supports} · 反驳 {contradicts}" },
  "detail.moreTraces": { en: "+ {count} more traces", zh: "另有 {count} 条追踪" },
  "detail.id": { en: "ID", zh: "ID" },
  "detail.priority": { en: "Priority", zh: "优先级" },
  "detail.layer": { en: "Layer", zh: "层" },
  "detail.type": { en: "Type", zh: "类型" },
  "detail.content": { en: "Content", zh: "内容" },
  "detail.instruction": { en: "Instruction", zh: "指令" },
  "detail.tags": { en: "Tags", zh: "标签" },
  "detail.none": { en: "none", zh: "无" },
  "detail.agent": { en: "Agent", zh: "智能体" },
  "detail.namespace": { en: "Namespace", zh: "命名空间" },
  "detail.visibility": { en: "Visibility", zh: "可见性" },
  "detail.confidence": { en: "Confidence", zh: "置信度" },
  "detail.status": { en: "Status", zh: "状态" },
  "detail.reviewed": { en: "Reviewed", zh: "已评审" },
  "detail.pending": { en: "Pending Review", zh: "待评审" },
  "detail.supersededBy": { en: " — superseded by {id}", zh: " — 已被 {id} 取代" },
  "detail.created": { en: "Created", zh: "创建时间" },
  "detail.skill": { en: "Skill", zh: "技能" },
  "detail.trigger": { en: "Trigger:", zh: "触发词：" },
  "detail.verify": { en: "Verify:", zh: "校验：" },
  "detail.version": { en: "Version:", zh: "版本：" },
  "detail.friction": { en: "Friction Evidence", zh: "摩擦证据" },
  "detail.edit": { en: "Edit", zh: "编辑" },
  "detail.markRead": { en: "Mark as Read", zh: "标记已读" },
  "detail.markReadTitle": { en: "Bump access_count — decay weighs access recency", zh: "增加访问计数 — 衰减会参考访问时效" },
  "detail.supersede": { en: "Supersede", zh: "取代" },
  "detail.history": { en: "History", zh: "历史" },
  "detail.delete": { en: "Delete", zh: "删除" },
  "detail.forget": { en: "Forget Permanently", zh: "永久遗忘" },

  // History modal
  "history.title": { en: "History — {id}", zh: "历史 — {id}" },
  "history.loading": { en: "Loading…", zh: "加载中…" },
  "history.empty": { en: "No edit history recorded for this memory yet.", zh: "该记忆暂无编辑历史。" },
  "history.restore": { en: "Restore", zh: "恢复" },
  "confirm.restore": { en: "Restore this version? The current content will be replaced (and itself saved to history).", zh: "恢复此版本？当前内容将被替换（其自身会先保存到历史）。" },

  // Quick edit
  "quickEdit.title": { en: "Quick Edit", zh: "快速编辑" },
  "quickEdit.hint": { en: "Fixes the wording and approves in one step — the memory leaves the review inbox immediately once saved.", zh: "一步完成措辞修正并通过 — 保存后该记忆即刻离开评审收件箱。" },
  "quickEdit.content": { en: "Content", zh: "内容" },
  "quickEdit.save": { en: "Approve + Save", zh: "通过并保存" },
  "cancel": { en: "Cancel", zh: "取消" },

  // Reject modal
  "reject.title": { en: "Reject Candidate", zh: "拒绝候选" },
  "reject.hint": { en: "Reject and remove this candidate memory? This can't be undone.", zh: "拒绝并删除该候选记忆？此操作不可撤销。" },
  "confirm.delete": { en: "Delete this memory?", zh: "删除这条记忆？" },

  // Supersede
  "supersede.title": { en: "Supersede Memory", zh: "取代记忆" },
  "supersede.hint": { en: "The memory being replaced is archived, not deleted. Enter the ID of the memory that replaces it.", zh: "被取代的记忆会归档而不是删除。请输入取代它的记忆 ID。" },
  "supersede.id": { en: "Replacement memory ID", zh: "替代记忆 ID" },
  "supersede.btn": { en: "Supersede", zh: "取代" },

  "forget.title": { en: "Forget Permanently", zh: "永久遗忘" },
  "forget.warning": {
    en: "This permanently erases the memory and ALL of its history — unlike Delete, it cannot be undone via Restore. A content-hash audit entry is kept, never the content itself.",
    zh: "此操作会永久清除该记忆及其全部历史记录——与“删除”不同，无法通过“恢复”撤销。仅保留内容哈希审计记录，不保留内容本身。",
  },
  "forget.mustOverride": { en: "This is a MUST-priority memory. I understand and want to override its protection.", zh: "这是 MUST 优先级记忆。我已知悉并要覆盖其保护。" },
  "forget.confirmPrompt": { en: "Type the memory ID below to confirm:", zh: "请在下方输入该记忆 ID 以确认：" },
  "forget.confirmBtn": { en: "Forget Permanently", zh: "永久遗忘" },
  "forget.autoTitle": { en: "Auto-Forget Sweep", zh: "自动遗忘清理" },
  "forget.autoHint": {
    en: "Permanently purges memories that have sat archived longer than the configured retention. Runs automatically at the end of every decay cycle only when MEMVAULT_FORGET_AUTO_ENABLED=1 is set; use the button below to preview or run the same sweep on demand regardless of that setting.",
    zh: "永久清除归档时间超过配置保留期的记忆。仅当设置了 MEMVAULT_FORGET_AUTO_ENABLED=1 时，才会在每次衰减周期结束后自动运行；无论该开关状态如何，均可用下方按钮按需预览或执行同样的清理。",
  },
  "forget.autoEnabled": { en: "Automatic sweep is ENABLED — archived memories older than {days} days are purged on every decay cycle.", zh: "自动清理已启用 — 每次衰减周期都会清除归档超过 {days} 天的记忆。" },
  "forget.autoDisabled": { en: "Automatic sweep is disabled (default). Would use a {days}-day retention if enabled via MEMVAULT_FORGET_AUTO_ENABLED=1.", zh: "自动清理当前未启用（默认）。若通过 MEMVAULT_FORGET_AUTO_ENABLED=1 启用，将使用 {days} 天的保留期。" },
  "forget.autoPreviewBtn": { en: "Preview Sweep Now", zh: "立即预览清理" },
  "forget.configNotLoaded": { en: "Forget config has not loaded yet — the sweep will not run on a guessed retention period. Refresh the page and try again.", zh: "遗忘配置尚未加载——清理不会基于猜测的保留期执行。请刷新页面后重试。" },
  "forget.bulkTitle": { en: "Bulk Forget by Filter", zh: "按条件批量遗忘" },
  "forget.bulkHint": {
    en: "Permanently erase every memory matching ALL of the filters below. Preview first — nothing is purged until you confirm.",
    zh: "永久清除所有同时匹配以下全部条件的记忆。请先预览——确认前不会清除任何内容。",
  },
  "forget.namespacePrefix": { en: "Namespace prefix", zh: "命名空间前缀" },
  "forget.namespacePrefixPlaceholder": { en: "e.g. archived:", zh: "例如：archived:" },
  "forget.agentId": { en: "Source agent ID", zh: "来源智能体 ID" },
  "forget.tag": { en: "Tag", zh: "标签" },
  "forget.beforeDays": { en: "Not updated in N days", zh: "N 天内未更新" },
  "forget.preview": { en: "Preview", zh: "预览" },
  "forget.previewing": { en: "Previewing…", zh: "预览中…" },
  "forget.matchedCount": { en: "{count} memories matched, {excluded} excluded", zh: "匹配 {count} 条记忆，排除 {excluded} 条" },
  "forget.confirmCount": { en: "Type {count} to confirm permanent erasure of {count} memories:", zh: "请输入 {count} 以确认永久清除这 {count} 条记忆：" },
  "forget.executeBtn": { en: "Forget {count} Memories", zh: "永久遗忘 {count} 条记忆" },
  "forget.executing": { en: "Forgetting…", zh: "正在遗忘…" },
  "forget.resultSummary": { en: "Purged {purged}, excluded {excluded}, failed {failed}, {compliance} compliance rows cleaned", zh: "已清除 {purged} 条，排除 {excluded} 条，失败 {failed} 条，清理合规记录 {compliance} 条" },
  "forget.logTitle": { en: "Forgotten-Log Audit Trail", zh: "遗忘审计日志" },
  "forget.logHint": {
    en: "Proof of past erasures — a content hash is kept, never the original content.",
    zh: "过往遗忘操作的凭证——仅保留内容哈希，不保留原始内容。",
  },
  "forget.logEmpty": { en: "No erasures recorded yet.", zh: "暂无遗忘记录。" },
  "forget.logRefresh": { en: "Refresh", zh: "刷新" },
  "forget.colMemoryId": { en: "Memory ID", zh: "记忆 ID" },
  "forget.colHash": { en: "Content Hash", zh: "内容哈希" },
  "forget.colScope": { en: "Scope", zh: "来源" },
  "forget.colReason": { en: "Reason", zh: "原因" },
  "forget.colBy": { en: "Requested By", zh: "请求方" },
  "forget.colAt": { en: "Erased At", zh: "遗忘时间" },

  // Memory form
  "form.editTitle": { en: "Edit Memory", zh: "编辑记忆" },
  "form.newTitle": { en: "New Memory", zh: "新建记忆" },
  "form.content": { en: "Content", zh: "内容" },
  "form.instruction": { en: "Instruction (optional)", zh: "指令（可选）" },
  "form.priority": { en: "Priority", zh: "优先级" },
  "form.type": { en: "Type", zh: "类型" },
  "form.namespace": { en: "Namespace", zh: "命名空间" },
  "form.expiresAt": { en: "Expires at (RFC3339)", zh: "过期时间（RFC3339）" },
  "form.expiresAtHint": {
    en: "When this fact stops being true, e.g. 2026-12-31T00:00:00Z. Leave empty for no expiry, or clear it to lift an existing one. Past the bound the memory leaves retrieval and injection but stays listed and restorable.",
    zh: "这条事实何时不再成立，例如 2026-12-31T00:00:00Z。留空表示永不过期；清空可解除已有的过期设置。超过该时刻后记忆会退出检索与注入，但仍可查看和恢复。",
  },
  "form.tags": { en: "Tags (comma-separated)", zh: "标签（逗号分隔）" },
  "form.visibility": { en: "Visibility", zh: "可见性" },
  "form.skillTrigger": { en: "Skill trigger", zh: "技能触发词" },
  "form.skillSteps": { en: "Skill steps (comma-separated)", zh: "技能步骤（逗号分隔）" },
  "form.skillVerification": { en: "Skill verification", zh: "技能校验" },
  "form.save": { en: "Save Changes", zh: "保存修改" },
  "form.create": { en: "Create", zh: "创建" },

  // Extract
  "extract.title": { en: "Extract from Text", zh: "从文本提取" },
  "extract.hint": {
    en: "Paste conversation text or notes; MemVault detects candidate preferences, facts, and skills. Review the extracted list below before saving.",
    zh: "粘贴对话文本或笔记；MemVault 会识别候选偏好、事实与技能。保存前请先核对下方的提取列表。",
  },
  "extract.text": { en: "Text", zh: "文本" },
  "extract.placeholder": { en: "I always prefer dark mode. The deploy script lives in scripts/deploy.sh...", zh: "我始终偏好暗色模式。部署脚本位于 scripts/deploy.sh..." },
  "extract.mode": { en: "Mode", zh: "模式" },
  "extract.modeRule": { en: "rule (keyword pattern matching)", zh: "rule（关键词模式匹配）" },
  "extract.modeLlm": { en: "llm (semantic, requires provider configured)", zh: "llm（语义，需配置提供方）" },
  "extract.namespace": { en: "Namespace for saved memories", zh: "保存记忆的命名空间" },
  "extract.running": { en: "Extracting…", zh: "提取中…" },
  "extract.run": { en: "Run Extraction", zh: "运行提取" },
  "extract.coverage": { en: "{input} line(s) in · {extracted} extracted · {noSignal} no signal · {empty} empty", zh: "输入 {input} 行 · 提取 {extracted} 行 · 无信号 {noSignal} 行 · 空行 {empty} 行" },
  "extract.empty": { en: "No candidates extracted from this text.", zh: "未从此文本提取到候选。" },
  "extract.saveSelected": { en: "Save Selected ({count})", zh: "保存选中 ({count})" },

  // Alerts
  "alert.promote": { en: "Promote: {l2} → L2, {l3} → L3", zh: "提升：{l2} → L2，{l3} → L3" },
  "alert.decay": { en: "Decay: {updated} updated, {archived} archived", zh: "衰减：更新 {updated} 条，归档 {archived} 条" },
  "alert.dedup": { en: "Dedup: {unique} unique, {duplicates} duplicates found", zh: "去重：唯一 {unique} 条，发现重复 {duplicates} 条" },
  "alert.saveFailed": { en: "Save failed: {error}", zh: "保存失败：{error}" },
  "alert.exportFailed": { en: "Export failed: {error}", zh: "导出失败：{error}" },
  "alert.backupFailed": { en: "Backup failed: {error}", zh: "备份失败：{error}" },
  "alert.restoreFailed": { en: "Restore failed: {error}", zh: "恢复失败：{error}" },

  // Header toggles
  "toggle.light": { en: "Switch to light theme", zh: "切换到白天模式" },
  "toggle.dark": { en: "Switch to dark theme", zh: "切换到夜间模式" },
  "toggle.lang": { en: "Switch language (中文/English)", zh: "切换语言（中文/English）" },
};

const en: Record<string, string> = {};
const zh: Record<string, string> = {};
for (const [key, entry] of Object.entries(MESSAGES)) {
  en[key] = entry.en;
  zh[key] = entry.zh;
}

export function translate(locale: Locale, key: string, vars?: Record<string, string | number>): string {
  const dict = locale === "zh" ? zh : en;
  let out = dict[key] ?? en[key] ?? key;
  if (vars) {
    for (const [k, v] of Object.entries(vars)) {
      out = out.split("{" + k + "}").join(String(v));
    }
  }
  return out;
}

/* ------------------------------------------------------------------ */
/* Tiny reactive store so every component re-renders on switch.        */
/* ------------------------------------------------------------------ */

function detectLocale(): Locale {
  try {
    const saved = localStorage.getItem(LOCALE_KEY);
    if (saved === "en" || saved === "zh") return saved;
  } catch {
    /* ignore */
  }
  try {
    return (navigator.language || "en").toLowerCase().startsWith("zh") ? "zh" : "en";
  } catch {
    return "en";
  }
}

function detectTheme(): Theme {
  try {
    const saved = localStorage.getItem(THEME_KEY);
    if (saved === "dark" || saved === "light") return saved;
  } catch {
    /* ignore */
  }
  return "dark";
}

interface State {
  locale: Locale;
  theme: Theme;
  version: number;
}

let state: State = { locale: detectLocale(), theme: detectTheme(), version: 0 };
const listeners = new Set<() => void>();

function setState(patch: Partial<State>): void {  state = { ...state, ...patch, version: state.version + 1 };
  listeners.forEach((l) => l());
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function getSnapshot(): number {
  return state.version;
}

export function useI18n() {
  useSyncExternalStore(subscribe, getSnapshot);
  const setLocale = (locale: Locale) => {
    setState({ locale });
    try {
      localStorage.setItem(LOCALE_KEY, locale);
    } catch {
      /* ignore */
    }
    document.documentElement.lang = locale === "zh" ? "zh-CN" : "en";
    const meta = document.querySelector('meta[name="theme-color"]');
    if (meta) meta.setAttribute("content", state.theme === "dark" ? "#0b1120" : "#f4f6fb");
  };
  const setTheme = (theme: Theme) => {
    setState({ theme });
    try {
      localStorage.setItem(THEME_KEY, theme);
    } catch {
      /* ignore */
    }
    document.documentElement.dataset.theme = theme;
    const meta = document.querySelector('meta[name="theme-color"]');
    if (meta) meta.setAttribute("content", theme === "dark" ? "#0b1120" : "#f4f6fb");
  };
  return {
    locale: state.locale,
    theme: state.theme,
    setLocale,
    setTheme,
    t: (key: string, vars?: Record<string, string | number>) => translate(state.locale, key, vars),
  };
}

/** Test helper: re-read persisted prefs without clearing them. */
export function __reloadI18n(): void {
  state = { locale: detectLocale(), theme: detectTheme(), version: state.version + 1 };
  listeners.forEach((l) => l());
}

/** Test helper: reset to environment defaults and clear persisted prefs. */
export function __resetI18n(): void {
  try {
    localStorage.removeItem(LOCALE_KEY);
    localStorage.removeItem(THEME_KEY);
  } catch {
    /* ignore */
  }
  state = { locale: detectLocale(), theme: detectTheme(), version: state.version + 1 };
  listeners.forEach((l) => l());
}

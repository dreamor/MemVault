<div align="center">

<img src="https://cdn.jsdelivr.net/gh/dreamor/memvault@master/assets/memvault-logo.png" alt="MemVault — 怀抱记忆坚果的蜜金仓鼠吉祥物" width="360" />

# MemVault

### 每个 AI Agent 的共享记忆层

> 不是让 Agent 学会查记忆,而是让记忆自动出现在 Agent 面前。

**MCP 原生 · 混合检索 · 自动注入 · 零配置同步**

**开源 · 自托管 · 私有 · MIT 许可**

[![Crates.io](https://img.shields.io/crates/v/memvault-cli.svg?style=flat-square)](https://crates.io/crates/memvault-cli) [![GitHub Release](https://img.shields.io/github/v/release/dreamor/memvault?style=flat-square)](https://github.com/dreamor/memvault/releases) [![CI](https://img.shields.io/github/actions/workflow/status/dreamor/memvault/ci.yml?style=flat-square&branch=master)](https://github.com/dreamor/memvault/actions) [![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg?style=flat-square)](LICENSE) [![Rust](https://img.shields.io/badge/Rust-stable-orange.svg?style=flat-square)](https://www.rust-lang.org) [![MCP](https://img.shields.io/badge/MCP-compatible-blue.svg?style=flat-square)](https://modelcontextprotocol.io) [![Glama](https://glama.ai/mcp/servers/dreamor/MemVault/badges/score.svg)](https://glama.ai/mcp/servers/dreamor/MemVault) [![Status](https://img.shields.io/badge/status-beta-yellow.svg?style=flat-square)](#项目状态)

[English](README.md) · **简体中文**

<div align="center">

如果 MemVault 确实帮你解决了实际问题,一颗 Star 就能帮到更多人。

**[⭐ 在 GitHub 上点亮](https://github.com/dreamor/memvault)** · **[报告 Bug](https://github.com/dreamor/memvault/issues/new)**

</div>

```bash
curl -fsSL https://raw.githubusercontent.com/dreamor/memvault/master/scripts/install.sh | bash
```

</div>

---

每个 AI Agent 的会话都是从零开始的。Claude Desktop 不知道 Cursor 刚刚学会了什么;DeepSeek Harness(dsh)也不知道你昨天跟 Claude Code 说过什么。不管你用的是国外的还是国内的 Agent、IDE 插件还是命令行 harness,它每次开启新对话都会忘记你的偏好。

你一直在手动重复上下文——项目约定、个人偏好、历史决策——而这些本应让已经认识你的 Agent 自动知晓。这并非模型的局限,而是一层缺失的基础设施。

MemVault 就是这一层。它是一个轻量、自托管的记忆路由器,位于你的 Agent 与它们的上下文之间。它说的是标准 MCP——没有 MemVault 专属 SDK,没有针对某个 Agent 的专门集成。**任何 MCP 兼容的 Agent,不管来自哪个厂商,一接入就自动共享同一份持久记忆。**

**适合谁用:**

- **任何在用支持 MCP 的 Agent 的人**——Claude Code、Claude Desktop、Cursor、Cline、Continue、DeepSeek Harness(dsh),或任何其它 MCP 客户端,不论国内国外——希望偏好、项目上下文和历史决策跨会话持久保存,无需重复
- **多 Agent 进阶用户**,同时在上面这些不同厂商、不同模型的 Agent 之间切换——全部共享同一份记忆,无需配置
- **平台团队**,在混合 Agent 环境里部署需要一致性的 AI 辅助工作流:代码评审约定、架构决策、项目专属偏好
- **任何不想把同一件事告诉 AI 两遍的人**——MemVault 的工作方式如同大脑本应的工作方式:你说一次,不管是哪个 Agent 在问,需要时它就在那儿

**[快速开始](#快速开始)** · **[工作原理](#工作原理)** · **[MemVault 能给你什么](#memvault-能给你什么)** · **[为什么选择 MemVault](#为什么选择-memvault)** · **[MCP 服务接入](#mcp-服务接入)** · **[CLI 命令](#cli-命令)** · **[集成](#集成)** · **[架构](#架构)** · **[项目状态](#项目状态)** · **[测试](#测试)** · **[文档](#文档)** · **[贡献与社区](#贡献与社区)** · **[许可证](#许可证)**

---

## 快速开始

不用手动装 MemVault——把下面这条 prompt 粘贴进 Claude Code、Codex、Cursor、dsh 或任何支持 MCP 的 Agent。它会把 Agent 指向一份机器可读的安装指南,让 Agent 自己完成整套接入:

```text
把 MemVault 装成你的长期记忆,并接入当前 Agent。抓取并遵循 https://raw.githubusercontent.com/dreamor/memvault/master/docs/AGENT-INSTALL.md —— 安装二进制、把 MemVault 注册为当前宿主的 MCP server、验证记忆召回可用。此后把每个会话里的偏好、项目决策和经验教训都保存下来,让我的下一个 Agent 一开始就带着它们,而不是从零开始。
```

或手动安装:

```bash
# 安装(推荐,Linux / macOS 官方脚本,自动校验 SHA-256)
curl -fsSL https://raw.githubusercontent.com/dreamor/memvault/master/scripts/install.sh | bash
export PATH="$HOME/.memvault/bin:$PATH"

# Windows(PowerShell):
#   $installer = "$env:TEMP\memvault-install.ps1"
#   Invoke-WebRequest -UseBasicParsing -Uri "https://raw.githubusercontent.com/dreamor/memvault/master/scripts/install.ps1" -OutFile $installer
#   powershell -ExecutionPolicy Bypass -File $installer

# Homebrew(Apple Silicon):
#   brew install dreamor/tap/memvault
#   brew services start memvault

# 或从 crates.io 安装:
#   cargo install memvault-cli memvault-mcp

# 打开内嵌控制台，必要时自动启动本地 REST 后端
memvault-cli dashboard

# 保存一条 MUST 级偏好(以指令形式注入,Agent 必须遵守)
memvault-cli save --content "用户偏好 Python" --priority MUST --type preference \
  --instruction "代码用 Python,不用 Java" --tags "coding,python"

# 跨全部记忆检索(混合检索,配置嵌入后可启用语义检索)
memvault-cli search --query "Python"

# 查看某个 Agent 接入时会注入哪些上下文
memvault-cli session-start --agent-id claude-desktop --context "帮我写代码"

# 从自由文本中抽取结构化记忆
memvault-cli extract --text "我喜欢深色模式。我们的项目用 Rust。" --save

# 根据记忆自动生成 Agent 指令文件
memvault-cli sync

# 一站式:去重、衰减、归档过期记忆
memvault-cli dedup && memvault-cli decay
```

> **系统要求:**
> - **Linux 预编译二进制**(安装脚本 / GitHub Release):需要 glibc ≥ 2.39 与 GLIBCXX_3.4.31(GCC 13 一代运行时——Ubuntu 24.04+ / Fedora 40+ / Arch)。发布构建固定在 Ubuntu 24.04 runner,且发布工作流会对每个二进制执行 glibc/GLIBCXX 符号版本上限门禁与启动冒烟测试,该基线不会再被静默抬高(0.6.9 的 x86_64 包就是这样带上了 glibc 2.43 依赖)。TLS 为 rustls,不依赖系统 OpenSSL。Ubuntu 22.04 及 RHEL/EL8/EL9 用户请使用 Docker 镜像(`dreamor/memvault`)或从源码编译。
> - **从源码编译**(`cargo install` / `cargo build`):需链接 fastembed 预编译 ONNX Runtime 静态库,要求 GCC 13 一代工具链;过老工具链(如 GCC 8、CentOS 7/8 时代 libstdc++)会在链接期因缺失 C++20/23 符号(`std::format`、`std::to_chars`)失败。macOS / Windows(MSVC)/ Homebrew / Docker 不受影响。

**5 秒验证安装是否成功:**

```bash
memvault-cli --version
# memvault 0.10.0

# 冒烟检查:列出已保存记忆(验证数据库正常)
memvault-cli list

# 交互式接入 Agent(↑/↓ 移动,空格选择,回车确认)
memvault-cli agents install
```

### 本地 Ollama 演示(零成本,不出本机)

MemVault 对本地 Ollama「发现即用」:LLM 提取(全文理解/失败反思/关系抽取)未配置时
自动探测本机 Ollama;嵌入用 `ollama` 或 `auto` provider 走本地模型。

```bash
# 1. 安装并启动 Ollama
brew install ollama && brew services start ollama    # 或官网安装包

# 2. 拉取模型
ollama pull nomic-embed-text        # 嵌入,768 维(ollama/auto 默认)
ollama pull qwen2.5:3b-instruct     # chat:LLM 提取/反思(默认 qwen2.5:7b,小机器用 3b)

# 3.(可选)显式固定 provider——持久化写进 ~/.memvault/.env
#    (shell export 也仍然有效——环境变量优先级高于文件——只是重启后就没了)
mkdir -p ~/.memvault
cat >> ~/.memvault/.env <<'EOF'
MEMVAULT_EMBEDDING_PROVIDER=ollama
MEMVAULT_LLM_EXTRACTION_PROVIDER=ollama
MEMVAULT_LLM_EXTRACTION_MODEL=qwen2.5:3b-instruct
EOF

# 4. 验证
memvault-cli status     # Embedding provider: configured and reachable
memvault-cli save --content "构建服务器 IP 是 10.20.30.40"   # 输出 (embedded int8)
memvault-cli outcome --task "部署交易服务" --status failure --cause "磁盘空间不足" --task-type deploy
#   → Lesson (Llm): ... 表示失败反思走了本地 LLM(而非规则回退)
```

不配置任何东西(环境变量和 `~/.memvault/.env` 都不设)时:LLM 提取自动探测到本机 Ollama 即启用
(默认模型 `qwen2.5:7b`,需提前 `ollama pull qwen2.5:7b`,或用 `MEMVAULT_LLM_EXTRACTION_MODEL` 指向已装模型);
嵌入默认仍是进程内 native,在 `~/.memvault/.env` 里设 `MEMVAULT_EMBEDDING_PROVIDER=auto`
即可让 Ollama 优先、未运行时回退 native。native 模型首次启动会**静默在后台**从 HuggingFace
下载权重 —— 服务与 Dashboard 立即就绪,下载完成后自动热切换到语义检索,新装环境不会被下载阻塞
(设 `MEMVAULT_EMBEDDING_PROVIDER=none` 可纯关键词运行并跳过下载)。

---

## 工作原理

MemVault 是一条流水线,而不是单个脚本。下面每一级都是一个已发布的模块:

```
Agent 连接 (MCP stdio/SSE)
        │
        ▼
┌───────────────────────┐
│  Agent 路由            │  ← 匹配 Agent 类型/标签 → 过滤相关记忆
│  (Agent 注册表)         │
└─────────┬────────────┘
          │
          ▼
┌───────────────────────┐
│  记忆检索               │  ← 关键词 (BM25) + 向量 (嵌入) + RRF 融合
│  (3 种搜索模式)         │     同义词扩展 · 打分 · 软过滤
└─────────┬──────────────┘
          │
          ▼
┌───────────────────────┐
│  自动注入               │  ← MUST 级 → 指令提示词
│                        │     REFERENCE → 上下文资源
│                        │     NORMAL    → 搜索结果
└─────────┬──────────────┘
          │
          ▼
  Agent 收到上下文 ──→ 做出更好的决策
```

- **存储:** SQLite,内置 FTS5(全文搜索);embedding 以 int8 量化存储(约为 f32 的 1/4 体积且排序质量几乎不变,旧 f32 行仍可读取)
- **检索:** 基于 FTS5 的 BM25 关键词搜索,带 CJK bigram 分词(中文两字词可正确命中)与三档匹配降级(严格→放宽单字→同义词 OR,放宽必上报、绝不静默);本地优先的 embedding(默认进程内 native,可切换本地 Ollama 或任意 OpenAI 兼容模型)、RRF 融合(每条结果附召回来源 kw#2/vec#5)、同义词扩展、相关度打分、软意图过滤
- **流水线:** 自动实体抽取、save 时 delta 写入(近重复跳过、相似项只吸收残差)、语义去重、基于时间的衰减、过期记忆归档
- **同步:** 零入侵文件生成——`memvault-cli sync` 直接从数据库内容生成 CLAUDE.md、AGENTS.md 等

---

## MemVault 能给你什么

- **自动注入上下文:** 会话开始即按 Agent 身份自动拉取相关记忆——MUST 级规则以指令形式落地,而非仅作为聊天历史
- **混合检索:** BM25 + 向量 + RRF 融合,带同义词扩展、相关度打分与逐条召回来源留痕(哪一路、第几名召回了它)——可通过 CLI、MCP 工具或 REST API 调用
- **可解释注入:** 注入链路上每一条被丢弃的候选都记录原因(预算/上限/意图与类型惩罚)——「为什么这条记忆没进 Agent 上下文」永远有答案
- **MUST 强制约束:** MUST 优先级的记忆永不被过滤或截断。始终在上下文中,始终被遵守——信任来自内容出处(人工撰写/已审核),可选地兜底为"被多个身份已验证的 Agent 独立印证"(`MEMVAULT_CORROBORATION_GATE`,默认关闭),避免单个被冒充/劫持的 Agent 就能单方面注入一条必须遵守的 MUST
- **多 Agent 感知:** Agent 注册表提供基于类型/标签的软过滤(降分,而非硬排除)
- **`agent_id` 只溯源、不筛选:** 检索绝不按 `agent_id` 过滤——该字段仅记录写入来源(`source_agent`)。所有 Agent 都在同一份共享记忆库中检索;按 Agent 的差异只在注入阶段生效(`agents.yaml` 的 `inject_rules` 类型/标签软降分)
- **MCP 代理:** 透明代理,可向**任意**上游 MCP 服务器的响应注入记忆——客户端零改动
- **合规追踪:** `inject_session_id` 记录注入了什么,并度量指令遵守率
- **跨平台:** CLI + MCP Server(stdio 与 SSE)+ Web Dashboard(浏览器)+ Obsidian 插件
- **零侵入同步:** 按需从记忆生成 AGENTS.md / CLAUDE.md——无需为每个 Agent 改配置。与会话注入应用**同一套排除规则**(受审核门约束的未审核草稿、已被取代的事实、待审修改提案、已过期记忆),并上报挡住了多少条、各是什么原因,所以「为什么这条规则没出现在我的 AGENTS.md 里」有答案
- **索引可丢弃,记忆不可丢:** MemVault 里每一种派生结构都可以扔掉重建,所以索引损坏或过期永远不等于数据丢失。
  - *markdown 后端* —— `.md` 文件**就是**记忆,`.memvault-cache.db` 是由它派生的影子索引。删掉缓存,下次启动即从 vault 重建。在 Obsidian、编辑器里手改,或 `git checkout` 回滚,`memvault-cli reindex`(或 `--watch`)都会对账——按内容与缓存行逐一 diff,有任何不一致即重新同步。你的记忆是纯文本,可以 `grep`、`git blame`,也可以带去任何别的工具
  - *sqlite 后端* —— `data.db` 是真相源,但其内部的派生部分同样自愈:FTS 索引在启动时若行数与 `memories` 不一致会自动重建;embedding 列可以清空后回填(换 embedding 模型,或先不配 provider 跑、之后再补向量)
  - 永不派生的部分:你的正文、审核状态、溯源信息,以及支撑回滚与 `as_of` 时间旅行的 `memory_history` 快照链。有一处不对称需要说明——历史快照存在缓存里,所以 markdown 后端重建缓存后版本链会丢失,时间点查询退化为返回实时行(`docs/DESIGN.md` §9.6)。过期设置及其它一切都能完整挺过重建
- **本地优先的上下文提取:** 默认纯规则关键词提取;可选让 LLM 理解完整的用户+助手对话,自动探测本机 Ollama 并优先免费本地跑,不会一上来就打远程 API
- **历史与回滚:** 每次更新/删除都会快照进 `memory_history`——`memvault-cli checkpoints` + `memvault-cli restore` 即可单条回滚,不影响其它记忆
- **时间旅行(`as_of`):** 追问 MemVault 在任意过去时刻「当时相信什么」——`memvault-cli as-of <id> --at 2026-08-01T00:00:00Z`、`list --as-of`、`search --as-of`、`search_memory`、`POST /api/search`。复用支撑回滚的同一条快照链,因此**没有引入新的版本 schema**。在那之后才被删除或取代的记忆照样能查回来,因为在**当时**它们就是现行真相。检索还会走**历史全文索引**,所以此后被改写过的记忆仍能按它当时的用词找到——这类命中带 `hist-kw#N` 标记,让「今天匹配上」与「当时匹配上」保持可区分。每个答案都会说明来源(实时行 vs 某个具名历史快照),所以很久以前的结果绝不会被误认为当前状态
- **两条时间轴,绝不折叠:** `as_of` 问的是*三月份 MemVault 相信什么*;`--occurred-from`/`--occurred-to` 问的是*三月份发生了什么*。同一条记忆可以同时是这两个答案,所以它们是两个独立参数而不是一个 `since`/`until` 区间——把它们折叠起来正是让其中一个问题永久不可答的原因。未标日期的记忆永不匹配事件时间窗,而且 CLI 在**每次使用该参数时**都会说明这一点,不是只在结果为空时才说
- **自动过期的事实(`expires_at`):** 临时性事实(「部署冻结持续到周五」)自己退休,而不是慢慢衰减、然后被当作陈旧真相反复注入。`save --expires-at <RFC3339>` 或 `--ttl 7d`。过期后它退出检索与注入,但仍可查看和恢复——**过期是让事实退休,只有 `forget` 才是擦除**。MUST 同样遵守:`must_exempt` 保护的是「因久未使用而推断出的」降权,而过期是**显式声明**,一条窗口已关闭的 MUST 是一条不再成立的强约束
- **待审的修改提案(`propose_memory_edit`):** Agent 可以提出对某条记忆的精确文本修改(在 `content` 或 `instruction` 字段中替换唯一的 `old_text`),但**它自己无法让任何修改生效**。提案作为一条待审记忆落地,目标记忆完全不动、继续注入;人工通过后才取代目标,拒绝则只丢弃提案。这样任何 Agent 都无法靠「提议修改某条 MUST」来让它失效。歧义锚点直接报错并给出出现次数,绝不猜测
- **先降级、后丢弃:** token 预算不够时,记忆会被**缩短**(先摘录、再摘要)而不是被砍掉,让更多排名靠后的记忆以更低单条成本保持可达。被缩短的文本永远带 ` […]` 标记,且降级级别与「被丢弃」分开上报——因为一个**看起来完整**的截断比丢弃更糟:Agent 会照着一条限定条件被悄悄删掉的规则行动。MUST 永不缩短:一条限定从句被摘要掉的强约束,比一条溢出预算的更危险
- **能力自检:** `memvault-cli status` 明确列出未配置 embedding provider 时哪些功能会降级,并输出 schema 指纹(迁移版本+checksum)便于跨库比对
- **情景记忆闭环:** `record_outcome` 上报任务结果(success / failure / partial),失败自动蒸馏为教训并注入后续同类任务(REFERENCE,升 MUST 必须人工确认)——不记同一个坑
- **程序记忆激活:** 技能 `trigger` 命中意图即按结构化 `[SKILL]` 块注入(带成功率,≥3 次样本才展示);失败自动打待修订标记、人工修订后 `version+1`;同类型 ≥3 次成功→自动沉淀技能草稿进审核队列
- **语义知识链接:** 轻量三元组关系,重复事实巩固为关联语义事实(带来源溯源),被取代事实归档并不再检索注入(列表可查、可回滚)
- **团队共享与 SOP 导入:** 标记 `shared` 的记忆注入任意会话(上限 20 条);支持从 Markdown SOP 批量导入可验证技能
- **save 时 delta 写入:** 每次保存先在同命名空间查重——近重复直接跳过,相似记忆只吸收**残差**(真正新增的部分)并刷新强度,让记忆库收敛而不是近义堆积;`--force` / `force_insert` 旁路
- **任务级评测:** `memvault-cli bench` 以你自己的失败历史(蒸馏出教训的 episode)为样本,度量教训检索率/注入率;加 `--judge` 后由 LLM 对照已知失败原因评分"无记忆方案 vs 带记忆方案"——看的是**任务成功率提升**,不只是检索召回率
- **两阶段注入(绝不阻塞):** MUST 规则走确定性解析(零 embedding 调用)即时可用;语义管线在后台预取,短时间内(250ms)落地;超时则直接用确定性基线放行,请求永不被 embedding 延迟劫持(两阶段设计)
- **会话 n-gram 检索:** 检索键由最近若干轮上下文构成、按新近度加权——当前焦点主导检索,而非一句平铺的查询
- **单一规范注入通路:** `agents.yaml` 中按 Agent 配置 `inject_channel`(mcp / proxy / sync),自动注入只走一条通路,同一记忆不会经多条路重复送达同一 Agent
- **数据属于你:** 单一 SQLite 文件,完整导出/导入,无云端依赖。你的数据,在你的机器上

---

## 为什么选择 MemVault

「存下来、找回来」这件事已经被解决了——十几个产品都做得不错,而且从 2025 年起 Code Agent 自己就原生带这个能力。**没有**被解决的是检索之后的那一段:把**同一份**语料送进你在用的**每一个** Agent、判定**一条记忆凭什么可以约束**某个 Agent、以及知道**它到底有没有遵守**。

下面这些结论来自 2026-11 刷新的 15 款产品调研([`docs/DESIGN.md` §2](docs/DESIGN.md#2-market-analysis-and-competitors))。它们是**可证伪的**——那张表里点名了每一个产品和每一条出处。

### 只有 MemVault 做的

| 能力 | 具体含义 | 还有谁有 |
|---|---|---|
| **遵循度追踪** | `inject_session_id` 记录什么被注入到了哪个会话,并度量 Agent 是否遵守。不是「有没有被检索到」,而是**有没有被照做** | **没有。** 最接近的是 agent-memory 的 `audit`,但它记录的是谁改了记忆,而不是 Agent 有没有听 |
| **指令层强约束** | MUST 记忆永不被过滤、永不被截断,并且以指令形式渲染而非作为上下文。一条记忆因此成为**约束**,而不是建议 | **没有。** agent-memory 的 `MemoryTier.CORE` 与 Letta 的 core block 意思是「常驻上下文」,那不是同一个主张 |
| **信任门控的绑定** | 一条记忆凭什么能约束 Agent:内容出处、身份校验,以及可选的佐证门——单个被冒充/被劫持的 Agent 无法单方面注入一条所有人都得遵守的 MUST | **没有。** 多租户 ACL 回答的是*谁可以访问*;这里回答的是*什么可以被相信*。不同的轴,而调研里根本没有这一列 |
| **注入可解释性** | 通往 Agent 上下文途中每一条被丢弃的候选都记录原因——预算、上限、意图惩罚、审核门。「为什么这条记忆没进 Agent 上下文」永远有答案 | agent-memory 有检索*轨迹*(召回了什么)。**没有人**报告丢了什么、以及为什么丢 |
| **审核门控的 Agent 修改** | Agent 可以对任意记忆(包括 MUST)提出修改——但作为一条待审提案,在人类决定之前目标记忆继续生效 | **没有。** Letta 让 Agent 直接自改记忆,而这正是它自己列出的弱点 |
| **任务级评测** | `bench --judge` 以你自己的失败历史为样本,对照已知失败原因给「无记忆方案 vs 带记忆方案」打分——看任务成功率,不是检索召回率 | **没有。** 这个领域所有公开数字都是召回指标 |

### MemVault 做法不同的

| | Claude Code Auto Memory | Codex Memories | Mem0 | Zilliz memSearch | **MemVault** |
|---|---|---|---|---|---|
| 哪些 Agent 能看到这条记忆 | 只有 Claude Code | 只有 Codex | 任何嵌了它 SDK 的 | 按工具的插件 | **你在用的每一个 Agent,共用一份存储** |
| 怎么送到 Agent 面前 | 平台加载自己的文件 | 平台加载自己的文件 | 你调 `search` | 你调 `search` | **自动注入**,走 MCP、proxy,*或*生成的 `AGENTS.md`/`CLAUDE.md` |
| 不支持 MCP 也能用吗 | ✅(它自己的文件) | ✅(它自己的文件) | ❌ | ❌ | ✅ —— `sync` 写的正是 Codex/Cursor/Aider/Jules 本来就会读的那些文件 |
| 真相源 | Agent 自己写的笔记 | 会话摘要 | 向量库 | **Markdown 文件** | **你选**:SQLite,或 Markdown 文件 + 可重建的影子索引 |
| 运行时 | 随宿主捆绑 | 随宿主捆绑 | Python + 向量库 | Python + Milvus | **单个 Rust 二进制**,无服务、无 Python |
| 注入延迟 | — | — | p50 ≤ 1.1 s(公开口径) | — | 确定性 MUST 路径 **p50 ≈ 1.2 ms**,且是在**完全没配 embedding provider** 的情况下实测的([§2.6](docs/DESIGN.md#26-benchmark-landscape-what-to-measure-and-what-not-to)) |

> **关于那个延迟对比,说实话。** 两个数字的测量口径不同,不该被读成同条件下的胜负。Mem0 公开的 p50 覆盖它整条检索管线;我们的只是 `/api/session` 这一次注入调用,来自 20 个探针的管线验证、本地 debug 构建、且完全没配 embedding provider。**站得住的主张更窄,但仍然值得说**:MUST 的解析**根本不碰 embedding 模型**,所以它的延迟不取决于模型是否安装、是否预热、是否可达——这就是 §6.1.2 的两阶段设计,也是 `edge-lite` 能关掉 embedding 而不丢 MUST 注入的原因。一个可比的端到端数字需要 BEAM 评分运行,而那还没有发生。

平台原生记忆现在才是真正的竞争对手,而且它做得不错——零基础设施、零配置。它的结构性天花板在于**每个平台只加载自己的孤岛**:Claude Code 的记忆目录对 Cursor 不可见,Codex 的 memories 也出不了 Codex。如果你不止跑一个 Agent,那就是缺口所在。

### MemVault 落后的地方

直说,因为一份只列赢面的对比不是对比:

| | 领先者 | MemVault 现状 |
|---|---|---|
| **多模态输入** | agent-memory(图像/音频/视频 + 文本投影) | 仅文本 |
| **图关系** | Zep/Graphiti(时序知识图谱、多跳) | 单表一跳三元组;真正的图库推迟到关系规模提出要求时再做 |
| **云端 / 团队托管档** | memSearch(Lite → Docker → Cloud)、Mem0 | 仅本地优先,这是**选择**——见 [§15](docs/DESIGN.md#15-delivery-ledger-shipped-deferred-not-doing) 里的定位约束 |
| **向量路径上的时间旅行** | Zep(双时间图谱) | `as_of` 召回覆盖**关键词**索引;被改写过的记忆能按它**当时的用词**找到,但还不能按它当时的**语义**找到 |
| **公开基准分数** | Mem0、memU、Zep(LoCoMo / DMR / LongMemEval) | harness 已建成并在 BEAM 上完成管线验证,**尚无评分运行**——刻意不去刷 LoCoMo,因为 1M 上下文窗口现在不用任何记忆系统也能拿到有竞争力的分数 |

上表每一项都在 [§15](docs/DESIGN.md#15-delivery-ledger-shipped-deferred-not-doing) 里有记录,附带计划或者「为什么不做」的理由。

与任何 Agent 现有设定共存,而非替代。你的 LLM、你的 IDE、你的工作流保持原样。MemVault 只是在底层补上记忆层——以及**检查它有没有被用上**的那一层。

---

## MCP 服务接入

> Tier-1 的 agent(Claude Code、OpenCode、dsh、Gemini CLI、Antigravity、Codex)有一条命令的原生插件安装——先看[「集成」](#集成)。以下内容是其它任意 MCP 客户端的通用兜底。

### stdio(任意标准 MCP 客户端)

MemVault 说的是标准 MCP stdio——同一份 `mcpServers` JSON 在 Claude Desktop、Cursor、Cline、Continue 以及任何读这种格式的客户端上都能原样用:

```json
{
  "mcpServers": {
    "memvault": {
      "command": "/path/to/memvault-mcp",
      "args": ["--db", "~/.memvault/data.db"],
      "env": { "OPENAI_API_KEY": "sk-..." }
    }
  }
}
```

个别客户端有自己的一行式命令,不用手改 JSON:

```bash
# Claude Code
claude mcp add memvault /path/to/memvault-mcp -- --db ~/.memvault/data.db
```

**DeepSeek Harness(dsh)**——一个国产 Agent Harness——享有比标准 stdio 配置更深的接入方式:仓库自带的原生 Cordis 插件(`dsh-plugin/`)能自动把记忆注入 system prompt、每轮结束自动抽取,不需要 agent 每轮主动配合。零代码接入和深度插件两种方式详见 [docs/INSTALL.md §2.5](docs/INSTALL.md#25-deepseek-harness-dsh)。

其它支持 MCP 的 Agent——不论国内国外、IDE 插件还是命令行 harness——理论上都能用同样的方式接入:任何实现标准 MCP stdio/SSE 的客户端,MemVault 侧都不需要改动。上面列的是我们实际验证过的;如果你在别的 Agent 上跑通了,欢迎提 PR 补充这个列表。

### SSE(多客户端、可网络访问)

```bash
memvault-mcp --transport sse --port 3777
# 客户端连接地址: http://127.0.0.1:3777/mcp
```

SSE 特性:多客户端同时连接、初始化时自动触发嵌入向量回填、HTTP 远程访问。

> **注意:** `--transport sse` 只挂载 MCP-over-HTTP 端点(`/mcp`),**不会**暴露 REST API(`/api/*`)。Web Dashboard 由 REST 后端托管(`memvault-mcp --transport http --serve-web <dist>`),Obsidian 插件同样走 REST API,必须改用 `--transport http`。详见 [docs/INSTALL.md §2.6](docs/INSTALL.md#26-rest-api-required-by-the-obsidian-plugin)。

### 需要审核的经验学习

使用 SQLite 时，通过 `propose_action` 提交一条明确的条件指令。在 `memvault-cli dashboard` 打开的「评审」页批准草稿后，Agent 可用 `learned_action` 按当前项目和任务事实选择规则。在「经验」页查看证据、暂停某个版本或提出修订。修订也需要审核。

检查通过不代表规则有用。重试时沿用同一个不含业务信息的 `task_id`（UUID），只在任务结束时填写 `task_success`；没有结果时保留未知状态。参见[调用示例](docs/experiments/MEMORY-REVIEW-INCREMENT.md#v47-agent-integration)、[任务结果](docs/experiments/MEMORY-REVIEW-INCREMENT.md#v62-task-outcomes-and-scale)和[升级与回滚](docs/RELEASING.md#native-learning-upgrade-and-rollback)。

显式调用不依赖钩子。自动生成草稿默认关闭，需要同时设置 `MEMVAULT_HOOK_EXTRACT=1` 和 `MEMVAULT_LEARN_ACTIONS=1`。Codex 用户还需在 `/hooks` 中授权 Stop 钩子，默认最低摩擦分为 `1`。

### 27 个 MCP 工具

| 工具 | 说明 |
|------|------|
| `save_memory` | 保存并自动生成嵌入向量;默认 delta 写入(近重复跳过、相似合并),`force_insert` 旁路 |
| `record_outcome` | 上报任务结果(情景记忆);失败自动反思生成教训 |
| `propose_action` | 从明确的条件指令创建待审核的项目规则草稿 |
| `learned_action` | 根据任务事实选择已审核的规则；命中时返回事件 ID，否则返回 `null` |
| `action_evidence` | 根据宿主提供的退出码与测试统计验证执行结果，不判定规则是否有用 |
| `action_feedback` | 每次选择可提交一次反馈。已有执行证据时省略 `check` 和 `observed`，详见[结果验证](docs/experiments/MEMORY-REVIEW-INCREMENT.md#v53-verified-action-results) |
| `infer_outcome` | 依据宿主提供的证据(摩擦计数、终态)而非原始转写文本来分类并记录任务结果——与 Stop 钩子 `outcome --infer` 相同的"规则下限 + 可选 LLM 裁判"逻辑;面向没有 Claude-Code 式 JSONL 转写的宿主(如 dsh/Cordis)。无可推断结果时返回 `skipped`(非错误) |
| `import_skills` | 从 Markdown SOP 导入技能(标题→技能,列表项→步骤) |
| `search_memory` | 关键词 / 语义 / 混合。在项目目录里启动的 stdio 服务上,不传 `namespace` 默认限定该项目范围(项目 namespace + `global` + shared 记忆);传 `namespace: "*"` 或 `all_namespaces: true` 显式跨项目搜索 |
| `session_start` | 按 Agent 身份注入上下文;遵循 Agent 的 `inject_channel`(另一通路为规范时跳过并说明);`disclosure=layered`(默认)带溢出摘要,`disclosure=flat` 与 CLI 全文逐字节一致 |
| `review_memory` | 批准 / 拒绝 / 编辑(批准一条**提案**时会同时取代其目标)。收件箱里的提案会带上目标当前文本,便于直接对比。配置了任何 agent key 后,**记忆的生产者不能批准/编辑自己的草稿**(需另一位注册 reviewer 或人工通过 dashboard / `memvault-cli review` 决定);`MEMVAULT_REVIEW_HUMAN_ONLY=1` 时本工具整体拒绝,审核决定完全交给人工界面 |
| `propose_memory_edit` | 提出记忆修改**待人工审核**——生成一条待审记忆承载该修改,目标记忆完全不动、继续注入。批准即取代目标,拒绝即丢弃提案。`old_text` 必须唯一匹配(歧义锚点直接报错,绝不猜测);`field` 选 `content` 或 `instruction`。修改别人写的记忆时用它,而不是 delete+save |
| `withdraw_memory_edit` | 提案人撤回自己仍在待审的修改提案:只删除提案,目标记忆从未改变且继续注入。仅限提案人本人、仅限 pending;审核者拒绝他人提案走 `review_memory` |
| `revert_approval` | 管理员撤销已批准的修改:原子恢复批准前的目标快照并软删除已批准的替代记忆。若替代记忆在批准后被编辑或目标已变化则拒绝;重复调用返回 `already_reverted` |
| `delete_memory` | 删除一条记忆(软删除,可通过 `restore` 还原) |
| `forget_memory` | 永久擦除单条或按条件批量匹配的记忆(类 GDPR,不可逆);`dry_run` 默认为 `true` |
| `extract_memories` | 从文本中结构化抽取 |
| `run_dedup` | 去重扫描 |
| `run_decay` | 衰减 + 自动归档 |
| `confirm_read` | 标记已读(更新 access_count) |
| `list_inbox` | 列出待人工审核的记忆 |
| `run_promote` | 提升流水线(L1→L2→L3),把来源归档到 L0 |
| `report_compliance` | 上报某次注入会话的遵循/违规状态 |
| `get_compliance_report` | 按会话或汇总的合规率 |
| `add_evidence` | 记录记忆间证据关系(supports / contradicts / sourced_from) |
| `get_memory_evidence` | 获取一条记忆蒸馏来源的原始证据链(L0 trace 行)及证据画像——只读溯源,让 Agent 能引用原始会话文本并注明来源 |
| `get_effectiveness_report` | 已注入记忆的自动效果判定(有用/中性/有害/上下文不足占比,由 `record_outcome` 自动判定)——独立于手动的 `report_compliance` 流程 |

`save_memory` 使用 `fact_write=resolve` 时需要五个 assertion 字段齐全,并且
producer 已在 `agents.yaml` 注册 key。可直接复制修改:

```json
{
  "content": "The document store uses JSONB",
  "agent_id": "codex",
  "api_key": "<registered-key>",
  "fact_write": "resolve",
  "fact_assertion": {
    "key": "database/supports",
    "value": "JSONB",
    "source_namespace": "global",
    "source_order": 1,
    "cardinality": "single"
  }
}
```

`cardinality` 取 `single`、`multi`、`event` 或 `unknown`。
`extract_memories` 的 `fact_assertions` 使用相同形状,按数组位置对应每个抽取
项,并要求 `auto_save=true` 与 keyed actor。

### 2 个 MCP 资源

| URI | 内容 |
|-----|------|
| `memory://user-profile` | MUST 级规则,连接时自动加载。过审核门禁:只服务已人工审核的规则,与 `session_start` 同一道门 |
| `memory://project-context` | REFERENCE 级项目上下文。**有意不过审核门禁**——可能包含未经人工批准的 AI 提取草稿,并在正文中标注为未审核。两个资源为何区别对待见 [`docs/DESIGN.md`](docs/DESIGN.md) §13.8 |

### 配置(.env 文件与环境变量)

推荐把 [.env.example](.env.example) 复制为 `~/.memvault/.env` 后按需取消注释——它同时是全部配置键的唯一事实来源文档。

取值优先级(高 → 低):**CLI flag > 进程环境变量 > `~/.memvault/.env` > `MEMVAULT_PROFILE` 场景预设 > 内置默认**。所有 binary 启动时最先加载 env 文件;`--env-file <路径>` 或 `MEMVAULT_ENV_FILE` 可指定其他文件,文件不存在则静默跳过(零配置即可用)。`memvault-cli status` 可打印每项配置的实际来源(env / file / profile / default)。

**不想逐个理解十几个开关?** `memvault-cli init --profile <名字>` 直接写入一整套自洽的组合——`coding-agent`、`assistant`、`team`、`edge-lite`——每一行都带理由注释(`init --list` 列出全部,`--dry-run` 预演)。预设是**最低**优先级层:只填 shell 环境和 env 文件都没设的键,所以长期留着也绝不会悄悄覆盖你自己的调整。它不写入任何密钥,只写 provider 名字。各预设具体设了什么、为什么,见 [.env.example](.env.example)。

两类东西刻意不在下表:宿主安装合同变量(`MEMVAULT_AGENT_ID`/`MEMVAULT_HOOK_EXTRACT` 等——per-agent 值,由各 agent 的 plugin/mcpServers env 注入);proxy 上游拓扑(`upstreams` 结构化列表,在 `~/.memvault/proxy.yaml`)。

| 变量 | 用途 | 默认值 |
|------|------|--------|
| `MEMVAULT_PROFILE` | 启动时套用的场景预设:`coding-agent` \| `assistant` \| `team` \| `edge-lite`。只填更高层没设的键。名字无法识别时**不套用任何设置**并告警——绝不回退到某个默认档,否则一个拼写错误就会静默应用另一档的十几个设置。`memvault-cli init --profile <名字>` 会把同样的设置写进 env 文件,通常那才是你想要的 | (无) |
| `MEMVAULT_EMBEDDING_PROVIDER` | 提供商:`native`(进程内推理,默认)、`auto`(Ollama 优先,native 兜底)、`ollama`/`local`、`openai`、`openai-compatible`(任意 OpenAI 兼容端点)、`none`(纯关键词,跳过下载) | `native` |
| `MEMVAULT_EMBEDDING_API_KEY`(旧名兜底:`OPENAI_API_KEY`) | 远端提供商的 API Key(本地 Ollama 不需要);默认 `native` 本地模型无需 key | (无需 — native 本地模型) |
| `MEMVAULT_EMBEDDING_API_BASE` | 任意 OpenAI 兼容端点(OpenAI / Azure / vLLM / 网关…)。`ollama`/`local` 时走 Ollama 原生端点 `http://localhost:11434/api` | `https://api.openai.com/v1` / `http://localhost:11434/api`(Ollama) |
| `MEMVAULT_EMBEDDING_MODEL` | 嵌入模型:native 用 `bge-small-zh`(中文,~95MB)/`multilingual`/`e5-base`;ollama 用 `nomic-embed-text`(768 维);API 提供商填具体模型名 | `bge-small-zh`(native)/ `nomic-embed-text`(Ollama)/ `text-embedding-3-small`(API) |
| `MEMVAULT_EMBEDDING_DIM` | 向量维度 | `768`(本地/Ollama)/ `1536`(API) |
| `MEMVAULT_EMBEDDING_CACHE_DIR` | 显式指定 native 模型缓存目录,独立于 vault,可在不共享记忆数据的前提下复用模型权重 | `$MEMVAULT_HOME/models` / `~/.memvault/models` |
| `MEMVAULT_LLM_EXTRACTION_PROVIDER` | 可选:开启基于 LLM 的**上下文**记忆提取(理解完整的用户+助手对话,而非逐行关键词匹配)。不设置或 `auto` → **本地优先**:自动探测本机是否跑着 Ollama,有就零配置直接用(免费、不出本机),没有则保持纯规则提取。`openai`/`openai-compatible`/自定义值 → 显式指定远程提供商(不会因为别处配了 API key 就自动启用远程——远程调用有真实成本和幻觉风险)。`off`/`disabled`/`none` → 强制纯规则提取,即使本机有 Ollama 在跑 | (未设置——本地优先,无本地 Ollama 时纯规则) |
| `MEMVAULT_LLM_EXTRACTION_API_KEY`(回退到 `OPENAI_API_KEY`)/ `MEMVAULT_LLM_EXTRACTION_API_BASE` / `MEMVAULT_LLM_EXTRACTION_MODEL` | LLM 提取所用 chat/completions 端点配置 | 本地:`http://localhost:11434/v1` / `qwen2.5:7b`(无需 key)——远程:`https://api.openai.com/v1` / `gpt-4o-mini` |
| `MEMVAULT_COMPLIANCE_JUDGE_PROVIDER` / `_API_BASE` / `_API_KEY` / `_MODEL` | 可选的合规 judge 专用模型。未设置时回退到提取 provider;配置更强的 thinking 模型可复现 held-out 校准;`off` 关闭自动判定(行记为 `unknown`) | 回退到 `MEMVAULT_LLM_EXTRACTION_*` |
| `MEMVAULT_COMPLIANCE_JUDGE_EXTRA_BODY` / `_MAX_TOKENS` / `_JSON_MODE` | 合并进 judge 请求的 provider 扩展(例如 `'{"enable_thinking":true}'`——在 `.env` 里用单引号包住 JSON,shell `source` 才会保留内层双引号)、单次 token 上限,以及是否请求 `response_format=json_object`。值写错会在 `memvault-cli status` 里显示 `Config check: ✗`,并让排队的合规任务保持不动,而不是把 pending 行直接关成 `unknown` | 无额外 body / `1200` / `false` |
| `MEMVAULT_RELATIONS` | 可选 LLM 关系抽取:`true` 时 `extract_memories`(mode=llm) 额外持久化 `supports`/`contradicts`/`sourced_from` 三元组 | (未设置/false) |
| `MEMVAULT_DELTA_WRITE` | save 时 delta 写入:同命名空间先查重,近重复跳过、相似项吸收残差。`false` 关闭(兼容 on/off/1/0 等别名);单次旁路用 `--force` / `force_insert` | true |
| `MEMVAULT_CONTEXT_NGRAM_WINDOW` | proxy 自动注入构造"按新近度加权检索键"所用的最近观察轮数 | `5` |
| `MEMVAULT_HYBRID_CANDIDATE_K` / `MEMVAULT_HYBRID_KEYWORD_ANCHORS` | 实验性混合检索调优:融合/重排前每路召回的候选数(默认等于查询的 `top_k`),以及重排时保留下来的关键词 top 结果数(默认 `0`)。不设置即保持历史行为 | `top_k` / `0` |
| `MEMVAULT_LEARN_ACTIONS` | 与 `MEMVAULT_HOOK_EXTRACT=1` 同时设为 `1`，Stop hook 才会从项目中的明确条件指令生成待审核草稿。Codex 需先在 `/hooks` 中授权，默认最低摩擦分为 `1`。 | 关闭 |
| `MEMVAULT_HOOK_ACTION_EVIDENCE` | Claude Code 独立选项，仅采集显式标记的 Cargo 测试证据，不自动判定规则是否有用。 | 关闭 |
| `MEMVAULT_HOOK_EXTRACT_MIN_FRICTION` | Stop hook 触发的 `extract` 落库所需的最低摩擦分(工具重试出错 / 拒绝工具调用 / 会话中纠正);设为 `0` 关闭门控,退回"每次 Stop 都抽取"的旧行为 | `1` |
| `MEMVAULT_HOOK_OUTCOME_MIN_FRICTION` | Stop hook 的 `outcome --infer` 记录 `Resolved` 所需的最低摩擦分;`0` 关闭该下限(与 `MEMVAULT_HOOK_EXTRACT_MIN_FRICTION` 同构) | `1` |
| `MEMVAULT_HOOK_OUTCOME_MIN_CONFIDENCE` | 接受 LLM 判定(而非规则下限)所需的 `outcome --infer` 最低置信度 | `0.6` |
| `MEMVAULT_HOOK_OUTCOME_MIN_TOOL_CALLS` / `_MIN_WORK_EVENTS` / `_MIN_TASK_CHARS` | 置信 LLM `success` 的"实质工作"门槛:请求至少满足其一——N 次工具调用(默认 1)、N 个 assistant 工作事件(默认 2)、任务文本至少 N 字符(默认 40)才记录为 episode,否则跳过;每项设 `0` 可单独关闭,显式宿主 API 上报的 outcome 不受影响 | `1` / `2` / `40` |
| `MEMVAULT_HOOK_OUTCOME_SHORT_TASK_CHARS` | 无摩擦的自动成功请求最少 Unicode 字符数，即使已调用工具；`0` 关闭此门槛 | `16` |
| `MEMVAULT_HOOK_COMPLIANCE` | 设为 `1` 时,`SessionEnd` 只把本次注入的 pending 合规行写入持久队列后立即返回;由常驻 REST server 的后台 worker 稍后判定。transcript 缺失、无 LLM、报错或超时都会把剩余行记为 `unknown`,绝不伪造 `followed` | `1` |
| `MEMVAULT_COMPLIANCE_WORKER_TIMEOUT_SECS` | 合规 worker 单个 job 的判定上限秒数;超时后剩余行记为 `unknown` | `300` |
| `MEMVAULT_COMPLIANCE_WORKER_POLL_MS` | 合规 worker 空闲时的轮询间隔(毫秒) | `1000` |
| `MEMVAULT_HOOK_DEBUG` | 设为 `1` 把宿主 hook 诊断写入 `${TMPDIR:-/tmp}/memvault-hook.log` | (关闭) |
| `MEMVAULT_IDENTITY_VERIFICATION` | 记录 `save_memory` 调用的 `agent_id` 是否真的通过了 `agents.yaml` 注册 key 的校验（`Memory.identity_verified`），而非处于未鉴权模式。`false` 关闭记录（兼容 on/off/1/0 等别名）;仅记录本身不改变信任判定 | true |
| `MEMVAULT_AUTH_SCOPE` | 注册任一 key 后的鉴权范围:`all`(默认)要求读写都使用已注册的 agent id + key,关闭旧的匿名搜索旁路;`writes` 只在写路径强制 key,只读 MCP 工具与 REST `/api/search`、`/api/session` 可无 key,但点名 keyed agent 时仍必须证明其 key;`producer` 把 key 仅当作 `fact_write=resolve` 的生产者能力证明——普通 MCP/REST 读写可无 key,显式传入的 key 仍会校验,未证明 key 的调用不能获得 `identity_verified` 或 fact 管理权。REST 的 admin/运维端点仍按 admin key 保护。未知值告警并回退 `all`;无任何注册 key 的本地模式不受影响 | `all` |
| `MEMVAULT_AGENT_<ID>_API_KEY` | 服务端为某个 agent id 绑定的 MCP 凭证(id 转大写,非字母数字转 `_`,例如 `codex` → `MEMVAULT_AGENT_CODEX_API_KEY`)。仅当调用方 `agent_id` 匹配时使用,且仍走正常 key 校验;用于宿主无法在每次工具调用中注入 `api_key` 的场景 | — |
| `MEMVAULT_AGENT_API_KEY` | 由 `MEMVAULT_AGENT_ID` 指定的单一 agent 的通用回退凭证;绝不能用于其他调用方提供的 id | — |
| `MEMVAULT_CORROBORATION_GATE` | 可选的 MUST 信任门槛:一条 MUST 记忆被足够多不同的已验证 Agent 独立印证（见下一项）即视为可信,即使未经人工审核。`true` 开启——默认关闭,不开启则 `is_trusted` 行为不变 | false |
| `MEMVAULT_CORROBORATION_MIN_AGENTS` | 上述印证门槛所需的最少不同已验证 Agent 数 | `2` |
| `MEMVAULT_INJECT_REQUIRE_REVIEW` | 注入门禁,**默认开启**:任何 AI 抽取、未经人工审核的记忆都从注入结果中整条剔除——不限优先级——覆盖 CLI/MCP 正文、MCP `[MORE - 摘要]` 溢出摘要、REST `/api/session` 与代理确定性快速路径,并记录 `unreviewed-gated` 跳过原因供审计。未审核草稿留在 review inbox,仍可用 `search_memory` 检索,人工审核通过后才会进入新会话。仅在刻意使用未审核/实验性记忆库时设�� `0`,此时未审核条目回退到 `[未审核]` 参考数据块 | true |
| `MEMVAULT_INJECT_REQUIRE_REVIEW_FOR_MUST` | 旧的"仅 MUST"渲染门禁,保留兼容,并在上面总门禁关闭时作纵深防御:当 `MEMVAULT_INJECT_REQUIRE_REVIEW=0` 时,设为 `true` 仍会把未审核 MUST 记忆整条剔除,而不是渲染成 `[未审核]` 参考数据(`unreviewed-must-gated` 跳过原因) | false |
| `MEMVAULT_REVIEW_HUMAN_ONLY` | 人工专属审核模式:MCP 侧审核动作(`review_memory` 批准/编辑/拒绝、`revert_approval`,含 proxy 的审核工具)整体拒绝并指向 dashboard / `memvault-cli review`;agent 保留 `propose_memory_edit`、`withdraw_memory_edit`、`list_inbox`。服务启动时读取一次。与此开关无关:只要配置了任何 agent key,**记忆生产者不能通过 MCP 批准/编辑自己的草稿**(拒绝自己的草稿仍允许) | false |
| `MEMVAULT_DB_POOL_SIZE` | SQLite 连接池大小 | `5` |
| `MEMVAULT_CORS_ORIGIN` | REST 允许的 CORS 来源(逗号分隔;未设置仅本机) | (仅本机) |
| `MEMVAULT_SERVER_START_TIMEOUT` | `server start`(及 SessionStart hook 拉起本地 server)等待新启动 REST server 健康的最长秒数 | `15` |
| `MEMVAULT_SERVE_WEB` | `--transport http` 时提供的 Web Dashboard 静态资源目录,覆盖二进制内嵌的 `dist/`(`--serve-web` 优先;stdio/sse 模式忽略) | 内嵌 `dist/` |
| `MEMVAULT_IMPORT_ROOTS` | Agent 导入(`/api/agents/import/*`)允许读取的根目录列表(path-list,Unix 用 `:` 分隔)。调用方传入的 `path` 会先 canonicalize 再校验,必须落在其中之一(`..`/软链逃逸会被拒);未设置 = 不限制(该端点本身需 admin 鉴权) | — |
| `MEMVAULT_FORGET_AUTO_ENABLED` | 后台自动遗忘:把归档超过保留天数的记忆永久清除(不可逆,不同于 decay 的可逆归档) | `false` |
| `MEMVAULT_FORGET_RETENTION_DAYS` | 自动遗忘的归档保留天数 | `90` |
| `MEMVAULT_FORGET_MUST_EXEMPT` | 保护 MUST 记忆:除非调用方显式覆盖(`allow_must`),否则不遗忘 MUST | `true` |
| `MEMVAULT_FORGET_SHARED_AUTO_EXEMPT` | 自动清扫排除 shared(团队共享)可见性的记忆(手动/批量遗忘仍可清理) | `true` |
| `MEMVAULT_DB` | 数据库路径 | 设了 `MEMVAULT_HOME` 时为 `$MEMVAULT_HOME/data.db`,否则 `~/.memvault/data.db` |
| `MEMVAULT_STORAGE_BACKEND` | 存储后端:`sqlite`(默认)或 `markdown`(别名 `md`)——markdown 模式下目录内 `{id}.md` 为唯一真相源,内部 `.memvault-cache.db` 为可重建索引(见 [`docs/DESIGN.md` §8.3](docs/DESIGN.md#83-storage-backends-and-consistency)) | `sqlite` |
| `MEMVAULT_MARKDOWN_DIR` | markdown 后端数据目录(cli/mcp/proxy 也支持 `--markdown-dir`);markdown 模式下必填。`backup`/`checkpoints`/`restore` 仍仅 sqlite 支持 | —(仅 markdown 模式) |
| `MEMVAULT_MARKDOWN_TRUST_MODE` | Markdown 文件信任模型。`owned`(默认)= 本地单用户;手写的 `human_reviewed`/`ai_generated`/`identity_verified`/priority/visibility 以文件为准,因此能写 vault 就等于能影响后续会话注入。`quarantine` = 共享/同步 vault 或低信任写入方;新文件默认未审核且标记 AI 生成,priority 上限 REFERENCE,layer 固定 L1,剔除 authority tags 与伪造的 ranking/freshness 字段,`visibility: shared` 降为 `scoped`,已有行不能提权,symlink `.md` 会被跳过。未知非空值 fail-closed 到 `quarantine` | `owned` |
| `RUST_LOG` | 日志级别 | `info` |
| `MEMVAULT_HOME` | 基础目录:`.env` 自身、模型缓存(`~/.memvault/models`)、agents.yaml 等的根。仅来自进程环境,不能写进 `.env` 文件(文件无法定义自己所在的目录) | `~/.memvault` |
| `MEMVAULT_ENV_FILE` | env 文件路径(也支持 `--env-file <路径>`);仅来自进程环境——文件无法定义自己所在的路径 | `$MEMVAULT_HOME/.env` / `~/.memvault/.env` |
| `HF_ENDPOINT` | native 模型下载的 HuggingFace 端点覆写(国内网络可设 `https://hf-mirror.com`) | (HuggingFace 默认) |
| `MEMVAULT_EXTRACT_ASSISTANT` | proxy 路径对 agent 产出的文本做上下文抽取:默认开启但降级保存(`review:required`、降低置信度——人工审核前不信任任何 agent 产出);`off`/`disabled`/`false`/`0` 完全关闭对 agent 响应的抽取 | (开启——降级保存) |
| `MEMVAULT_STATE_FACT_TTL_DAYS` | 抽取出的**当前状态类**事实(如“当前有…待修”“still needs…”)的有效期天数,让临时工作状态到期退出检索与注入,而不是永久可注入。仅对未显式设置 `expires_at` 的状态型或环境型 `Fact` 生效,并打上 `state:transient` 标签。非正数/非法值回退默认 | `14` |
| `MEMVAULT_ENVIRONMENT_ID`、`MEMVAULT_ENVIRONMENT_MODE`、`MEMVAULT_ENVIRONMENT_REVISION` | 仅在进程专用于单一执行环境时配置这三项；工具链或相关配置变化时更新 revision。不匹配的环境观察仍保留，但不会自动注入 | (未设置) |
| `MEMVAULT_AUTO_EPISODE_MAX_PER_HOUR` | **自动推断** episode 的每会话小时配额(Stop hook 的 `outcome --infer` / MCP `infer_outcome`)。达到配额后,同一会话本小时内的后续自动推断结果不再写入;显式 `record_outcome` 永不被限流。`0` 表示关闭限流 | `5` |

---

## CLI 命令

`save` · `outcome` · `search` · `list` · `as-of` · `init` · `agents` · `review` · `delete` · `learned-action` · `action-hook` · `action-evidence` · `action-feedback` · `session-start` · `compliance-enqueue` · `compliance-finalize` · `resource` · `extract` · `dedup` · `decay` · `forget` · `forget-log` · `doctor` · `promote` · `backup` · `export` · `export-skill` · `import` · `import-skills` · `import-agent` · `ingest` · `confirm-read` · `backfill-embeddings` · `sync` · `reindex` · `migrate-to-markdown` · `checkpoints` · `restore` · `supersede` · `propose-edit` · `withdraw-edit` · `revert-approval` · `update` · `status` · `bench` · `eval-history` · `server start|status|stop` · `dashboard`

```bash
memvault-cli <命令> --help   # 每个命令的详细用法
```

### 常用命令

| 命令 | 作用 |
|---------|--------------|
| `save` | 保存一条记忆,支持优先级、类型、可选指令。默认 delta 写入:近重复跳过、相似记忆吸收残差;`--force` 旁路。`--expires-at <RFC3339>`(或 `--ttl 30m\|12h\|7d`)设置有效期上界,让临时性事实自己退休 |
| `outcome` | 记录任务结果(success / failure / partial);失败自动蒸馏为教训注入后续同类任务 |
| `search` | 混合检索 + 相关度打分,参数:`--query`、`--top-k`、`--namespace`、`--as-of <RFC3339>`(时间点查询;召回也覆盖历史索引,所以被改写过的记忆仍能按它**当时**的用词找到——仅关键词路径)、`--occurred-from` / `--occurred-to`(事件时间窗,与 `--as-of` 是不同的轴) |
| `session-start` | 模拟 Agent 接入时会收到的上下文;多行 `--context` 视为轮次序列并按新近度加权。`--disclosure flat`(默认)为全文,`--disclosure layered` 与 MCP 溢出摘要一致 |
| `extract` | 解析自由文本,抽取结构化记忆 |
| `import-skills` | 从 Markdown SOP(`# / ##` 标题→技能,列表项→步骤)导入技能;默认进入审核收件箱,除非加 `--approve` |
| `import-agent` | 冷启动导入:读取其他 Agent 的原生记忆文件——Claude Code/Desktop(`CLAUDE.md`/auto-memory)、Codex CLI(`AGENTS.md`)、Hermes Agent(`USER.md`/`MEMORY.md`/skills)、Qoder(`.qoder/rules`)、OpenClaw(实验性);`--scan` 仅探测不写库,`--path` 手动指定路径,`--paste`/stdin 作为其他任意 Agent 的通用兜底,默认进入审核收件箱,除非加 `--approve` |
| `init` | 把场景预设写进 env 文件:`--profile {coding-agent\|assistant\|team\|edge-lite}`,`--list` 列出全部设置及理由,`--dry-run` 预演。预设是最低优先级层,已设的键一律不动、并逐条说明为什么不动 |
| `as-of` | 查看某条记忆在过去某时刻的状态(有效时间旅行):`as-of <id> --at <RFC3339>`。从 `memory_history` 快照链重建,并说明答案来源(实时行 vs 某个具名快照),所以很久以前的结果不会被误认为当前状态 |
| `propose-edit` | 提出对某条记忆的精确文本修改,**待人工审核**:`--old` 必须在目标字段中唯一匹配(歧义直接报错并给出次数),`--field content\|instruction` 选择改正文还是改指令。目标记忆不动、继续注入;`review --approve` 才取代它 |
| `withdraw-edit` | 撤回自己仍在待审的提案:`--id <提案id> --agent-id <提案人>`。只删除提案,目标不变;非提案人、已批准提案与普通待审草稿都会被拒绝 |
| `revert-approval` | 按替代记忆 id 撤销一次已批准的修改:`--id <已批准替代id>`。原子恢复批准前的目标快照并软删除替代记忆;替代记忆在批准后被编辑或目标已变化时拒绝,重复调用提示已回退 |
| `update` | 原地更新已有记忆:只改你传入的参数——`--content`、`--instruction` / `--clear-instruction`、`--priority`、`--type`、`--namespace`、`--tags`、`--expires-at` / `--clear-expires`、`--occurred-at` / `--clear-occurred`、`--review` / `--unreview`;省略时间戳则保持不变。改正文或指令会使已存 embedding 失效:有 provider 时重新嵌入,否则清空旧向量(`backfill-embeddings` 可回填) |
| `sync` | 根据记忆生成 Agent 指令文件(AGENTS.md / CLAUDE.md / MEMORY-INDEX.md 等,带 `--watch`)。应用与会话注入相同的排除规则,并上报挡住了多少条、各是什么原因 |
| `list` | 列出记忆;`--as-of <RFC3339>` 改为列出**当时生效**的记忆,每条重建到那时的状态(此后被取代/过期/删除的也会出现,因为在当时它们就是现行真相)。与 `search --as-of` 不同,这条路径是精确的 |
| `dedup` | 扫描并合并语义重复的记忆(配置了 embedding provider 时启用向量辅助去重) |
| `checkpoints` | 列出记忆历史快照(单条或全局);参数:`--memory-id`、`--limit` |
| `restore` | 按历史快照回滚单条记忆(`--history-id`) |
| `supersede` | 归档旧事实并指向替代事实(不删除任何东西;搜索跳过已取代记录,列表仍可见) |
| `status` | 显示 embedding provider 就绪状态(区分「未配置 / 显式禁用 / 已配置但不可用」三种情况),以及缺失时哪些功能会降级 |
| `dashboard` | 确保本地 REST 后端已运行(必要时后台拉起 `memvault-mcp --transport http`),并在浏览器打开 Web Dashboard |
| `server start` / `server status` / `server stop` | 管理同一个后端:幂等启动(先探活;3777 被外来进程占用时自动顺延到下一个空闲端口)、状态查询、停止;打印当前 URL(`--quiet` 只打印 URL) |
| `doctor` | 只读记忆卫生巡检:悬空/陈旧/重复/反证 + `--json` 机器可读;默认不写库,加 `--record` 才把本次运行追加到 eval history(会产生数据库写入) |
| `bench` | 任务级记忆基准:以你自己的 outcome 历史为样本,度量教训检索率/注入率;`--judge` 追加 LLM 评分的"无记忆方案 vs 带记忆方案"成功率差值;每次运行自动落库供 `eval-history` 查看 |
| `eval-history` | 历史 `bench`/`doctor` 运行的时间趋势视图——`bench` 每次运行自动落库,`doctor` 仅在 `--record` 时落库;此命令只负责列出累积结果 |
| `decay` | 基于访问新鲜度归档陈旧记忆;同时归档已过 `expires_at` 上界的记忆(不看衰减分,MUST 也不豁免),并把 `expired_archived` 与因分数归档的 `archived` 分开上报 |
| `backup` | 创建一致的 SQLite 时间点备份 |
| `export` / `import` | 备份与恢复——JSON 支持文件或目录(目录内写 `export.json`);Markdown 支持目录或单个 `.md` 文件;导入幂等(已存在的 id 跳过、绝不覆盖) |
| `confirm-read` | 标记记忆已读(更新 access_count) |

---

## 集成

MemVault 为大多数 agent 提供了原生适配器——共享同一个记忆库,各 host 用 `MEMVAULT_AGENT_ID` 区分身份,分四个层级(T1/T2/T3 细节见下文;各客户端注册片段在 [integrations/mcp-clients/](integrations/mcp-clients/))。

**核心包与版本:**

| 包 | 版本 | 安装 / 来源 |
|---|---|---|
| `memvault-core`(crates.io) | 0.10.0 | 库依赖 |
| `memvault-cli` · `memvault-mcp` · `memvault-proxy`(crates.io) | 0.10.0 | `cargo install memvault-cli memvault-mcp memvault-proxy` |
| `@dreamor/dsh-memvault`(npm) | 0.10.0 | npm registry(dsh Cordis 插件,见下表) |

**已发布插件与版本**——各自独立 bump 版本:

| 插件 | 版本 | 分发渠道 |
|---|---|---|
| Claude Code / Codex 插件包([`plugins/memvault/`](plugins/memvault/)) | 0.10.0 | `dreamor/memvault` marketplace |
| Gemini CLI 扩展(`gemini-extension.json`) | 0.10.0 | `gemini extensions install` |
| Antigravity 插件(`.antigravity-plugin/`) | 0.10.0 | `agy plugin install` |
| Qoder 插件(`.qoder-plugin/`) | 0.10.0 | 仓库内 manifest |
| Obsidian 插件([`obsidian-plugin/`](obsidian-plugin/)) | 0.3.8 | [`dreamor/memvault-obsidian`](https://github.com/dreamor/memvault-obsidian)(BRAT / 社区目录) |
| dsh Cordis 插件([`dsh-plugin/`](dsh-plugin/)) | 0.10.0 | npm [`@dreamor/dsh-memvault`](https://www.npmjs.com/package/@dreamor/dsh-memvault) |

**Tier 1 —— 一条命令装原生插件**(记忆由 hook 注入;host 有生命周期 hook 的,抽取默认关闭、按需开启):

| Agent | 安装 | 注入 | 抽取 |
|---|---|---|---|
| **Claude Code** | `/plugin marketplace add dreamor/memvault`,然后 `/plugin install memvault@memvault`(两条分开发送)——自带 MCP server、4 个 skills、4 个 slash commands | ✅ SessionStart hook | ✅ Stop hook,`MEMVAULT_HOOK_EXTRACT=1` 开启 |
| **OpenCode** | 把 [`integrations/opencode/opencode.json`](integrations/opencode/opencode.json) 合并进项目(OpenCode 2.x 用 `plugins` + 插件目录) | ✅ `context` hook | ✅ `session.idle` 时 |
| **DeepSeek Harness (dsh)** | 仓库自带 Cordis 插件 [`dsh-plugin/`](dsh-plugin/)——见 [docs/INSTALL.md §2.5](docs/INSTALL.md#25-deepseek-harness-dsh) | ✅ system prompt | ✅ 每轮结束 |
| **Gemini CLI** | `gemini extensions install https://github.com/dreamor/memvault` | ⚠️ 规则文件 + 工具 | ❌ |
| **Antigravity** | `agy plugin install https://github.com/dreamor/memvault`,再 `agy plugin enable memvault`——原生插件(`.antigravity-plugin/`、`mcp_config.json`、`rules/AGENTS.md`);Antigravity 不读仓库根 `AGENTS.md` | ⚠️ 插件规则 + 工具 | ❌ |
| **Codex CLI** | `codex plugin marketplace add dreamor/memvault`,然后在插件浏览器安装 `memvault@memvault`——复用同一个 [`plugins/memvault/`](plugins/memvault/) 打包;手动兜底见 [integrations/codex/](integrations/codex/) | ✅ SessionStart hook（需在 `/hooks` 里信任一次） | ✅ 自带 Stop hook,需在 `/hooks` 信任;`MEMVAULT_HOOK_EXTRACT=1` / `MEMVAULT_HOOK_OUTCOME=1` 开启 |
| **千问办公 (QwenWork)** | 原生插件:`cp -R integrations/qwenwork/plugin ~/.qwenworkcn/plugins-custom/memvault`,在 设置 → 专家套件 里打开 `memvault` 连接器,再跑 `sh integrations/qwenwork/install.sh` 装生命周期 hook(opencode 引擎走宿主级,qwencode 引擎走插件自带 hook)——见 [integrations/qwenwork/](integrations/qwenwork/) | ✅ SessionStart 宿主 hook | ✅ Stop 宿主 hook,`MEMVAULT_HOOK_EXTRACT=1` / `MEMVAULT_HOOK_OUTCOME=1` 开启 |
| **Qoder** | 把仓库作为 Qoder 插件安装([`.qoder-plugin/`](.qoder-plugin/plugin.json)——MCP server、4 个 skills、4 个 commands),再跑 `sh integrations/qoder/install.sh` 装生命周期 hook(刻意走宿主级:仓库根同时是 Grok Build 的插件根)——见 [integrations/qoder/](integrations/qoder/) | ✅ SessionStart 宿主 hook | ✅ Stop 宿主 hook,`MEMVAULT_HOOK_EXTRACT=1` / `MEMVAULT_HOOK_OUTCOME=1` 开启 |

⚠️ = 该 host 没有注入型 hook;注入靠自带的 canonical 规则文本驱动(agent 开场调一次 `session_start`)。

**Tier 2 —— 粘贴一段 MCP 配置。** [integrations/mcp-clients/](integrations/mcp-clients/) 里是经过 CI 严格 JSON 校验的注册片段,各 host 用独立身份(合并目标路径见其 [README](integrations/mcp-clients/README.md)):Cursor · Cline/Roo · Continue · Zed · JetBrains AI/Junie · VS Code (Copilot Chat) · Claude Desktop。千问办公的 `qwenwork.json` 仅作为不用原生插件时的兜底;受支持路径是 Tier 1 的原生插件。

**Tier 3 —— 原生清单,装后验证。** Grok Build(`grok plugin install dreamor/memvault --trust`)、Hermes Python 插件([integrations/hermes/](integrations/hermes/),原生 `pre_llm_call` 注入 + 可选 `on_session_end` 从 Hermes `state.db` 抽取;用 `hermes plugins install dreamor/memvault/integrations/hermes --force --enable` 安装)与 pi 扩展(`pi-extension/`,`pi install git:github.com/dreamor/memvault`)均已在仓库内。OpenClaw 需要逐个安装生成的 skill(`openclaw skills install ./skills/memvault-recall --as memvault-recall`)或复制到 workspace 的 `skills/`——它**不会**自动发现 `.openclaw/skills`;Swival 装进项目 `.swival/skills/`,`--global` 只是 staging。Devin Local 用 `.devin/mcp_config.json`,Devin Cloud 需要可达的(tunnel/局域网/公网)MCP URL;Windsurf 用户应改用 Devin 配置——详见 [integrations/README.md](integrations/README.md)。

**Tier 4 —— 纯规则文件兜底。** canonical 文本 + `scripts/gen-rule-copies.sh`(CI 里跑 parity 校验)生成 `AGENTS.md`/`CLAUDE.md` 块与 `.cursor/rules/`、`.clinerules/`、`.kiro/steering/`、Junie guidelines;`memvault-cli sync --watch` 让它们持续跟随记忆库更新。

其它任何说 MCP 的客户端(不论国内国外、IDE 插件还是命令行 harness)都可以用下方标准 stdio 配置零改动接入——未逐一验证过,欢迎提 PR 补充已验证的条目。

GUI 面与 agent 安装相互独立:**Web Dashboard**(10 个标签页，含「经验」) · **Obsidian 插件**(α —— Vault 同步 + 查看/搜索/选区捕获) · **MCP Proxy**(把记忆透明注入任意上游服务器的响应)。

---

## 架构

```
┌────────────────────────────────────────────────┐
│  客户端(任意 MCP 兼容 Agent)                     │
│  ┌────────────┐ ┌────────┐ ┌─────┐ ┌────────┐  │
│  │ Claude Code│ │ Cursor │ │ dsh │ │ 其它   │  │
│  └────────────┘ └────────┘ └─────┘ └────────┘  │
└──────────────────┬───────────────────────────────┘
                   │ MCP (stdio / SSE / HTTP)
┌──────────────────▼───────────────────────────────┐
│  memvault-mcp     (rmcp 3.1.1)                    │
│  ┌──────────────┐ ┌────────────────┐ ┌────────┐  │
│  │  27 个工具    │  │  2 个资源      │ │ SSE    │  │
│  │   + REST API │ │  + 自动注入     │ │ Server │  │
│  └──────┬───────┘ └──────┬─────────┘ └────────┘  │
│         └────────┬───────┘                        │
│              ┌───▼────────┐                       │
│              │ Agent      │ (Agent 注册表         │
│              │ 路由        │  类型/标签过滤)       │
│              └───┬────────┘                       │
├──────────────────┼────────────────────────────────┤
│  memvault-core    │                               │
│  ┌──────────┐  ┌─▼───────┐ ┌────────────┐ ┌───┐ │
│  │ 存储      │  │ 检索     │ │ 流水线      │ │同步│ │
│  │ SQLite   │  │BM25+向量│ │抽取器       │ │   │ │
│  │          │  │RRF+同义 │ │去重/衰减    │ │   │ │
│  │ 嵌入      │  │词       │ │导出/        │ │   │ │
│  │ 回填      │  │打分     │ │导入         │ │   │ │
│  └──────────┘  └─────────┘ └────────────┘ └───┘ │
└────────────────────────────────────────────────┘
```

---

## 项目状态

MemVault 处于 **beta** 阶段。Rust 核心(存储 / 检索 / 注入)受 CI 门禁、趋于稳定;插件适配器与 GUI 界面演进更快。所有配置均环境驱动(见 `.env.example`),每项变更都记录在 [CHANGELOG.md](CHANGELOG.md)。

## 测试

```bash
cargo test --workspace --all-features   # Rust 单元与集成测试
cargo clippy --all-targets      # 零告警
cargo fmt --all -- --check      # 格式检查
cargo llvm-cov --workspace --all-features   # CI 门禁:line ≥92% / region ≥90% / function ≥85%
cd dashboard && npm test        # Vitest(UI + API 层)
bash scripts/e2e-release-check.sh           # 端到端:真实二进制 + 真实 REST 服务
python3 docs/experiments/beam_adherence.py --dry-run --with-server   # 基准 harness 管线验证
```

单元与集成测试是主门禁,但 `e2e-release-check.sh` 之所以存在,是因为有几个缺陷**只有**跑真实二进制的端到端流程才看得见:一次批准干净、却完全没改变行为的修改;一条绕过审核门的第二注入通路;一个被 reranker 丢掉的溯源字段。它们全都出在层与层**之间的接线**上,而每一层自己的测试都是通过的。这个脚本不需要 LLM key、也不需要 embedding provider,所以可以安全地作为发布门禁,CI 每次 push 都会跑。

---

## 文档

| 文档 | 内容 |
|------|------|
| [docs/DESIGN.md](docs/DESIGN.md) | 产品与架构设计 |
| [docs/INSTALL.md](docs/INSTALL.md) | 安装指南(全平台) |
| [docs/AGENT-INSTALL.md](docs/AGENT-INSTALL.md) | 面向 Agent 的安装指南——快速开始一键 prompt 的目标(安装 → 注册 MCP → 验证召回) |
| [docs/DOCKER.md](docs/DOCKER.md) | Docker 部署 |
| [docs/RUNBOOK.md](docs/RUNBOOK.md) | 部署 / 健康检查 / 回滚手册 |
| [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md) | 症状 → 原因 → 解决 排查指南 |
| [docs/MIGRATION.md](docs/MIGRATION.md) | 升级说明:鉴权范围、session 端点与方法、priority→layer 变化、0.6.x CLI 命令改名 |
| [实验与基准](docs/experiments/README.md) | H1–H7 历史验收、运行时回归、BEAM 指令注入与 MAB 冲突召回。历史实验结果不代表当前版本的端到端任务表现。 |
| [经验学习实验](docs/experiments/MEMORY-REVIEW-INCREMENT.md) | 条件规则、执行证据、修订历史、暂停、任务结果与规模验证。 |
| [任务基准](docs/experiments/TASK-BENCH-PROTOCOL.md) | 评审模式、证据要求和隔离测试样本。另见[多跳仲裁](docs/experiments/MH-ANSWER-ARBITRATION.md)、[单跳仲裁](docs/experiments/SH-LATEST-SLOT.md)和[评判提示词](docs/experiments/JUDGE-PROMPT-V5.md)。 |
| [docs/RELEASING.md](docs/RELEASING.md) | Linux、macOS、Windows、Dashboard、容器镜像、crates.io、npm、Homebrew 和 MCP Registry 的 CI 发布流程；Obsidian 单独发布。 |
| [docs/DISTRIBUTION.md](docs/DISTRIBUTION.md) | 分发渠道全景——自动化 vs. 手动渠道、所需凭据、MCP 注册表、可选渠道 |
| [CHANGELOG.md](CHANGELOG.md) | 版本历史 |
| [CONTRIBUTING.md](CONTRIBUTING.md) | 贡献指南 |
| [SECURITY.md](SECURITY.md) | 安全公告 |
| [ACCESSIBILITY.md](ACCESSIBILITY.md) | 无障碍声明——承诺、支持环境、已知限制、如何反馈障碍 |
| [.env.example](.env.example) | 配置模板——所有配置项的唯一事实来源 |

---

## 贡献与社区

- 🐛 **Bug:** [提交 Issue](https://github.com/dreamor/memvault/issues/new)
- 💡 **想法:** [功能建议](https://github.com/dreamor/memvault/issues/new)
- 📖 **指南:** [CONTRIBUTING.md](CONTRIBUTING.md)
- 🔒 **安全:** [SECURITY.md](SECURITY.md)
- ♿ **无障碍:** [ACCESSIBILITY.md](ACCESSIBILITY.md)

---

## 许可证

MemVault 基于 [MIT 许可](LICENSE) 发布。

import { describe, it, expect, vi, beforeEach } from "vitest";
import {
  listMemories,
  searchMemories,
  createMemory,
  updateMemory,
  runDedup,
  getInbox,
  health,
  getApiKey,
  setApiKey,
  getAgentId,
  setAgentId,
  getStats,
  approveMemory,
  rejectMemory,
  runPromote,
  runDecay,
  getComplianceSummary,
  recordOutcome,
  listEpisodes,
  runDoctor,
  getCapabilities,
  getStorageBackend,
  getMetrics,
  exportMemories,
  importMemories,
  createBackup,
  listCheckpoints,
  restoreCheckpoint,
  importSkills,
  scanAgentImport,
  previewAgentImport,
  runAgentImport,
  getAgentProfiles,
  confirmRead,
  getEffectivenessReport,
  previewSession,
  getMemoryRelations,
  previewForget,
  executeForget,
  getForgottenLog,
  getForgetConfig,
} from "./api";

const fetchMock = vi.fn();

function jsonResponse(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

const restMemory = {
  id: "mem-1",
  content: "用 Rust 写",
  instruction: null,
  priority: "MUST",
  type: "preference",
  tags: ["coding"],
  namespace: "global",
  layer: "L1",
  human_reviewed: true,
  ai_generated: false,
  confidence: 0.9,
  access_count: 1,
  decay_score: 0.2,
  created_at: "2026-07-01T00:00:00Z",
  updated_at: "2026-07-01T00:00:00Z",
  source_agent: "alex-code",
  skill_meta: null,
};

function mockSuccess(body: unknown, status = 200) {
  fetchMock.mockResolvedValue(jsonResponse({ ok: true, data: body }, status));
}

/** Return the RequestInit of the fetch call whose URL matches `match`. */
function callFor(match: string | RegExp) {
  const found = fetchMock.mock.calls.find(([input]) => {
    const url = String(input);
    return typeof match === "string" ? url.includes(match) : match.test(url);
  });
  expect(found, `expected a fetch call matching ${match}`).toBeTruthy();
  return found![1] as RequestInit;
}

beforeEach(() => {
  fetchMock.mockReset();
  localStorage.clear();
  vi.stubGlobal("fetch", fetchMock);
});

describe("api.ts field mapping", () => {
  it("listMemories sends limit/offset/namespace and maps to MemoryView", async () => {
    mockSuccess([restMemory]);
    const views = await listMemories({ namespace: "global", limit: 3, offset: 5 });

    const [input, init] = fetchMock.mock.calls[0];
    const url = String(input);
    expect(url).toContain("/api/memories?");
    expect(url).toContain("limit=3");
    expect(url).toContain("offset=5");
    expect(url).toContain("namespace=global");
    expect(init?.method).toBe("GET");

    expect(views).toHaveLength(1);
    expect(views[0].memory_type).toBe("preference");
    expect(views[0].source_agent_id).toBe("alex-code");
  });

  it("searchMemories translates topK -> top_k and mode into the POST body", async () => {
    mockSuccess([{ memory: restMemory, score: 0.9 }]);
    const results = await searchMemories({ query: "rust", topK: 7, mode: "hybrid" });

    const init = callFor("/api/search");
    expect(init.method).toBe("POST");
    const body = JSON.parse(init.body as string);
    expect(body).toEqual({ query: "rust", top_k: 7, mode: "hybrid", expand_relations: false });
    expect(body).not.toHaveProperty("topK");

    expect(results[0].memory.memory_type).toBe("preference");
    expect(results[0].score).toBe(0.9);
  });

  it("searchMemories forwards namespace when provided", async () => {
    mockSuccess([]);
    await searchMemories({ query: "rust", namespace: "project:x" });

    const init = callFor("/api/search");
    const body = JSON.parse(init.body as string);
    expect(body.namespace).toBe("project:x");
  });

  it("searchMemories sends the time axes and omits them when unset", async () => {
    mockSuccess([]);
    await searchMemories({
      query: "rust",
      asOf: "2026-08-01T00:00:00.000Z",
      occurredFrom: "2026-03-01T00:00:00.000Z",
      occurredTo: "2026-03-31T00:00:00.000Z",
    });
    let body = JSON.parse(callFor("/api/search").body as string);
    expect(body.as_of).toBe("2026-08-01T00:00:00.000Z");
    expect(body.occurred_from).toBe("2026-03-01T00:00:00.000Z");
    expect(body.occurred_to).toBe("2026-03-31T00:00:00.000Z");

    // Unset means absent, not null: there is nothing to clear on a search filter,
    // and an empty string would be a 400 on the backend.
    fetchMock.mockClear();
    mockSuccess([]);
    await searchMemories({ query: "rust" });
    body = JSON.parse(callFor("/api/search").body as string);
    expect(body).not.toHaveProperty("as_of");
    expect(body).not.toHaveProperty("occurred_from");
    expect(body).not.toHaveProperty("occurred_to");

    fetchMock.mockClear();
    mockSuccess([]);
    await searchMemories({ query: "rust", asOf: "   ", occurredFrom: "" });
    body = JSON.parse(callFor("/api/search").body as string);
    expect(body).not.toHaveProperty("as_of");
    expect(body).not.toHaveProperty("occurred_from");
  });

  it("searchMemories surfaces as_of_source so a reconstructed state is not read as current", async () => {
    mockSuccess([
      {
        memory: restMemory,
        score: 0.9,
        hit_sources: ["hist-kw#1"],
        as_of_source: {
          source: "history",
          history_id: 7,
          replaced_at: "2026-08-02T00:00:00Z",
        },
      },
    ]);
    const results = await searchMemories({ query: "rust", asOf: "2026-08-01T00:00:00Z" });
    expect(results[0].hitSources).toEqual(["hist-kw#1"]);
    expect(results[0].asOfSource).toEqual({
      source: "history",
      history_id: 7,
      replaced_at: "2026-08-02T00:00:00Z",
    });
  });

  it("searchMemories maps a live as_of_source and defaults to null when absent", async () => {
    mockSuccess([{ memory: restMemory, score: 0.5, as_of_source: { source: "live" } }]);
    let results = await searchMemories({ query: "rust", asOf: "2026-08-01T00:00:00Z" });
    expect(results[0].asOfSource).toEqual({ source: "live" });

    fetchMock.mockClear();
    mockSuccess([{ memory: restMemory, score: 0.5 }]);
    results = await searchMemories({ query: "rust" });
    expect(results[0].asOfSource).toBeNull();
  });

  it("getInbox unwraps {memories, total} and maps to MemoryView", async () => {
    mockSuccess({ memories: [restMemory], total: 1 });
    const views = await getInbox(50);

    const url = String(fetchMock.mock.calls[0][0]);
    expect(url).toContain("/api/inbox");
    expect(url).toContain("limit=50");

    expect(views).toHaveLength(1);
    expect(views[0].id).toBe("mem-1");
    expect(views[0].memory_type).toBe("preference");
  });

  it("createMemory sends type (not memory_type) with human_reviewed + agent_id", async () => {
    mockSuccess({ id: "mem-2", embedded: false });
    await createMemory({
      content: "记住深色模式",
      priority: "REFERENCE",
      memory_type: "preference",
      namespace: "global",
      tags: ["ui"],
    });

    const init = callFor("/api/memories");
    expect(init.method).toBe("POST");
    const body = JSON.parse(init.body as string);
    expect(body.type).toBe("preference");
    expect(body.memory_type).toBeUndefined();
    expect(body.human_reviewed).toBe(true);
    expect(body.ai_generated).toBe(false);
    expect(body.agent_id).toBe("dashboard");
  });

  it("updateMemory sends type and keeps skill fields nullable", async () => {
    mockSuccess(restMemory);
    await updateMemory("mem-1", {
      content: "改文案",
      priority: "MUST",
      memory_type: "preference",
      namespace: "global",
      tags: [],
      skill_trigger: null,
      skill_steps: null,
      skill_verification: null,
    });

    const init = callFor("/api/memories/mem-1");
    expect(init.method).toBe("PUT");
    const body = JSON.parse(init.body as string);
    expect(body.type).toBe("preference");
    expect(body.memory_type).toBeUndefined();
    expect(body.skill_trigger).toBeNull();
  });

  it("runDedup reshapes {unique, duplicates} to unique_count/duplicate_count", async () => {
    mockSuccess({ unique: 3, duplicates: 1 });
    const result = await runDedup();
    expect(result).toEqual({ unique_count: 3, duplicate_count: 1 });
  });

  it("runDoctor GETs /api/doctor and returns the report as-is", async () => {
    mockSuccess({ total_memories: 5, findings: [{ check: "pending_review", severity: "info", count: 2, items: [] }] });
    const result = await runDoctor();
    expect(callFor("/api/doctor").method).toBe("GET");
    expect(result.total_memories).toBe(5);
    expect(result.findings[0].check).toBe("pending_review");
  });

  it("getCapabilities GETs /api/capabilities and returns the rows as-is", async () => {
    mockSuccess([{ name: "关键词检索", available: true, note: "始终可用" }]);
    const result = await getCapabilities();
    expect(callFor("/api/capabilities").method).toBe("GET");
    expect(result).toEqual([{ name: "关键词检索", available: true, note: "始终可用" }]);
  });

  it("getStorageBackend GETs /api/system/backend and returns the backend as-is", async () => {
    mockSuccess({ backend: "markdown" });
    const result = await getStorageBackend();
    expect(callFor("/api/system/backend").method).toBe("GET");
    expect(result).toEqual({ backend: "markdown" });
  });

  it("exportMemories forwards format/namespace as query params", async () => {
    mockSuccess({ format: "json", content: "[]" });
    await exportMemories({ format: "json", namespace: "project:x" });
    const url = String(fetchMock.mock.calls[0][0]);
    expect(url).toContain("/api/export?format=json&namespace=project%3Ax");
  });

  it("importMemories POSTs format/content to /api/import", async () => {
    mockSuccess({ imported: 3 });
    const result = await importMemories({ format: "json", content: "[...]" });
    expect(callFor("/api/import").method).toBe("POST");
    expect(result).toEqual({ imported: 3 });
  });

  it("createBackup returns the blob and parses the filename from Content-Disposition", async () => {
    fetchMock.mockResolvedValue(
      new Response(new Blob(["fake sqlite bytes"]), {
        status: 200,
        headers: { "content-disposition": 'attachment; filename="memvault-backup-20260101.db"' },
      }),
    );
    const { blob, filename } = await createBackup();
    expect(filename).toBe("memvault-backup-20260101.db");
    expect(blob.size).toBeGreaterThan(0);
  });

  it("createBackup throws with the envelope error on failure", async () => {
    fetchMock.mockResolvedValue(
      new Response(JSON.stringify({ ok: false, error: "boom" }), { status: 500 }),
    );
    await expect(createBackup()).rejects.toThrow("boom");
  });

  it("listCheckpoints hits the per-memory route when memoryId is given, global otherwise", async () => {
    mockSuccess([{ history_id: 1, memory_id: "mem-1", operation: "update", changed_at: "t" }]);
    await listCheckpoints("mem-1", 10);
    expect(String(fetchMock.mock.calls[0][0])).toContain("/api/memories/mem-1/checkpoints?limit=10");

    mockSuccess([]);
    await listCheckpoints();
    expect(String(fetchMock.mock.calls[1][0])).toContain("/api/checkpoints?limit=20");
  });

  it("restoreCheckpoint POSTs to /api/checkpoints/{id}/restore and maps the result", async () => {
    mockSuccess(restMemory);
    const result = await restoreCheckpoint(42);
    expect(callFor("/api/checkpoints/42/restore").method).toBe("POST");
    expect(result.memory_type).toBe("preference");
  });

  it("importSkills maps fallbackTitle -> fallback_title", async () => {
    mockSuccess({ imported: [{ title: "Deploy", id: "mem-1", steps: 2 }], skipped_no_steps: 0 });
    await importSkills({ markdown: "# Deploy\n1. a\n2. b\n", fallbackTitle: "manual" });
    const body = JSON.parse(callFor("/api/skills/import").body as string);
    expect(body.fallback_title).toBe("manual");
    expect(body.approve).toBe(false);
  });

  it("scanAgentImport GETs /api/agents/import/scan", async () => {
    mockSuccess([{ agent_key: "codex", display_name: "Codex", found: true, paths: ["/x"] }]);
    const result = await scanAgentImport();
    expect(callFor("/api/agents/import/scan").method).toBe("GET");
    expect(result[0].agent_key).toBe("codex");
  });

  it("previewAgentImport and runAgentImport POST the agent/path/namespace body", async () => {
    mockSuccess({
      agent_key: "codex",
      display_name: "Codex",
      files_scanned: 1,
      files_skipped: [],
      candidates: [],
    });
    await previewAgentImport({ agent: "codex", path: "/tmp/x", namespace: "global" });
    let body = JSON.parse(callFor("/api/agents/import/preview").body as string);
    expect(body).toEqual({ agent: "codex", path: "/tmp/x", namespace: "global" });

    mockSuccess({
      agent_key: "codex",
      display_name: "Codex",
      files_scanned: 1,
      files_skipped: [],
      imported: [],
      processed_candidate_ids: ["candidate-1"],
      duplicates_skipped: 0,
    });
    await runAgentImport({ agent: "codex", candidate_ids: ["candidate-1"] });
    body = JSON.parse(callFor("/api/agents/import/run").body as string);
    expect(body).toEqual({ agent: "codex", candidate_ids: ["candidate-1"] });
  });

  it("getAgentProfiles GETs /api/agents and returns the redacted rows as-is", async () => {
    mockSuccess([
      {
        id: "default",
        agent_type: "general-assistant",
        description: "Default agent profile",
        inject_rules: {
          max_memories: 8,
          token_budget: 1500,
          priority_order: ["MUST", "REFERENCE"],
          namespace_filter: ["global"],
          exclude_types: [],
        },
        has_api_key: false,
      },
    ]);
    const result = await getAgentProfiles();
    expect(callFor("/api/agents").method).toBe("GET");
    expect(result[0].id).toBe("default");
    expect(result[0].has_api_key).toBe(false);
  });

  it("getMetrics parses Prometheus text exposition into samples", async () => {
    const text = [
      "# HELP memvault_memories_saved_total total memories saved",
      "# TYPE memvault_memories_saved_total counter",
      "memvault_memories_saved_total 42",
      'memvault_searches_total{mode="keyword"} 7',
      "",
    ].join("\n");
    fetchMock.mockResolvedValue(new Response(text, { status: 200 }));
    const samples = await getMetrics();
    expect(samples).toEqual([
      { name: "memvault_memories_saved_total", labels: {}, value: 42 },
      { name: "memvault_searches_total", labels: { mode: "keyword" }, value: 7 },
    ]);
  });
});

describe("api.ts envelope and credential handling", () => {
  it("throws a readable error when the envelope reports ok=false", async () => {
    fetchMock.mockResolvedValue(jsonResponse({ ok: false, error: "db locked" }, 500));
    await expect(listMemories({ limit: 1, offset: 0 })).rejects.toThrow("db locked");
  });

  it("throws HTTP <status> when the response is not valid JSON", async () => {
    fetchMock.mockResolvedValue(new Response("boom", { status: 502 }));
    await expect(listMemories({ limit: 1, offset: 0 })).rejects.toThrow("HTTP 502");
  });

  it("exposes a default admin agent id and round-trips stored credentials", () => {
    expect(getAgentId()).toBe("admin");
    expect(getApiKey()).toBe("");
    setApiKey("sk-test");
    expect(getApiKey()).toBe("sk-test");
    setApiKey("");
    expect(getApiKey()).toBe("");
    setAgentId("my-agent");
    expect(getAgentId()).toBe("my-agent");
    setAgentId("");
    expect(getAgentId()).toBe("admin");
  });
});

describe("api.ts health", () => {
  it("resolves true on a plain-text ok /health", async () => {
    fetchMock.mockResolvedValue(new Response("ok", { status: 200 }));
    await expect(health()).resolves.toBe(true);
  });

  it("resolves false when the backend is unreachable", async () => {
    fetchMock.mockResolvedValue(new Response("", { status: 500 }));
    await expect(health()).resolves.toBe(false);
  });
});
describe("api.ts stats, review actions & compliance", () => {
  it("getStats GETs /api/stats and returns the StatsView verbatim", async () => {
    const stats = {
      total: 42,
      must_count: 7,
      reference_count: 35,
      reviewed_count: 10,
      agents: ["admin"],
      namespaces: ["global"],
      layers: { l0: 1, l1: 2, l2: 3, l3: 4 },
      skills: 5,
    };
    mockSuccess(stats);
    await expect(getStats()).resolves.toEqual(stats);

    const init = callFor("/api/stats");
    expect(init.method).toBe("GET");
  });

  it("approveMemory POSTs to /api/inbox/{id}/approve", async () => {
    mockSuccess(true);
    await approveMemory("mem-9");
    const init = callFor("/api/inbox/mem-9/approve");
    expect(init.method).toBe("POST");
    expect(JSON.parse(init.body as string)).toEqual({});
  });

  it("rejectMemory DELETEs /api/memories/{id}", async () => {
    mockSuccess(true);
    await rejectMemory("mem-10");
    const init = callFor("/api/memories/mem-10");
    expect(init.method).toBe("DELETE");
  });

  it("previewForget POSTs /api/forget with dry_run true and snake_cases criteria", async () => {
    mockSuccess({ dry_run: true, matched: [], excluded: [] });
    await previewForget({ id: "mem-11", namespacePrefix: "archived:" }, true);
    const init = callFor("/api/forget");
    expect(init.method).toBe("POST");
    const body = JSON.parse(init.body as string);
    expect(body).toMatchObject({
      id: "mem-11",
      namespace_prefix: "archived:",
      dry_run: true,
      allow_must: true,
    });
  });

  it("executeForget POSTs /api/forget with dry_run false", async () => {
    mockSuccess({
      dry_run: false,
      purged: ["mem-12"],
      excluded: [],
      failed: [],
      compliance_rows_purged: 0,
    });
    const report = await executeForget({ id: "mem-12" }, { reason: "test" });
    const init = callFor("/api/forget");
    const body = JSON.parse(init.body as string);
    expect(body).toMatchObject({ id: "mem-12", dry_run: false, reason: "test" });
    expect(report.purged).toEqual(["mem-12"]);
    expect(report.excluded).toEqual([]);
  });

  it("executeForget sends pinnedIds as `ids` so the server erases exactly the confirmed set (C13)", async () => {
    mockSuccess({
      dry_run: false,
      purged: ["mem-20", "mem-21"],
      excluded: [],
      failed: [],
      compliance_rows_purged: 0,
    });
    await executeForget(
      { namespacePrefix: "archived:", archivedBeforeDays: 30 },
      { pinnedIds: ["mem-20", "mem-21"] },
    );
    const init = callFor("/api/forget");
    const body = JSON.parse(init.body as string);
    expect(body).toMatchObject({
      ids: ["mem-20", "mem-21"],
      namespace_prefix: "archived:",
      archived_before_days: 30,
      dry_run: false,
    });
  });

  it("executeForget surfaces excluded candidates (e.g. must-protected) instead of a silent no-op", async () => {
    mockSuccess({
      dry_run: false,
      purged: [],
      excluded: [["mem-13", "must-protected"]],
      failed: [],
      compliance_rows_purged: 0,
    });
    const report = await executeForget({ id: "mem-13" });
    expect(report.purged).toEqual([]);
    expect(report.excluded).toEqual([["mem-13", "must-protected"]]);
  });

  it("getForgottenLog GETs /api/forgotten-log with limit and optional memory_id", async () => {
    mockSuccess([{ log_id: 1, memory_id: "mem-13" }]);
    await getForgottenLog(10, "mem-13");
    const url = String(fetchMock.mock.calls[0][0]);
    expect(url).toContain("/api/forgotten-log?memory_id=mem-13&limit=10");
  });

  it("getForgetConfig GETs /api/forget/config", async () => {
    mockSuccess({
      auto_forget_enabled: false,
      archived_retention_days: 90,
      must_exempt: true,
      shared_exempt_from_auto: true,
    });
    const config = await getForgetConfig();
    expect(String(fetchMock.mock.calls[0][0])).toContain("/api/forget/config");
    expect(config.archived_retention_days).toBe(90);
  });

  it("previewForget passes archivedBeforeDays as archived_before_days", async () => {
    mockSuccess({ dry_run: true, matched: [], excluded: [] });
    await previewForget({ namespacePrefix: "archived:", archivedBeforeDays: 90 });
    const init = callFor("/api/forget");
    const body = JSON.parse(init.body as string);
    expect(body).toMatchObject({ namespace_prefix: "archived:", archived_before_days: 90 });
  });

  it("runPromote POSTs /api/promote and returns the counters", async () => {
    mockSuccess({ promoted_to_l2: 1, promoted_to_l3: 0 });
    await expect(runPromote()).resolves.toEqual({ promoted_to_l2: 1, promoted_to_l3: 0 });
    const init = callFor("/api/promote");
    expect(init.method).toBe("POST");
  });

  it("runDecay POSTs /api/decay and returns the counters", async () => {
    mockSuccess({ updated: 2, archived: 1 });
    await expect(runDecay()).resolves.toEqual({ updated: 2, archived: 1 });
    const init = callFor("/api/decay");
    expect(init.method).toBe("POST");
  });

  it("getComplianceSummary GETs /api/compliance/summary with the limit", async () => {
    const summary = {
      total_sessions: 3,
      overall_rate: 0.9,
      must_rate: 1,
      recent_sessions: [
        {
          inject_session_id: "inj_abc",
          agent_id: "dsh",
          total_injected: 2,
          must_followed: 1,
          must_violated: 0,
          ref_followed: 1,
          ref_violated: 0,
          pending: 0,
          compliance_rate: 1,
        },
      ],
    };
    mockSuccess(summary);
    await expect(getComplianceSummary(10)).resolves.toEqual(summary);
    const url = String(fetchMock.mock.calls[0][0]);
    expect(url).toContain("/api/compliance/summary");
    expect(url).toContain("limit=10");
  });

  it("preserves null compliance rates when no verdict exists", async () => {
    const summary = {
      total_sessions: 1,
      overall_rate: null,
      must_rate: null,
      recent_sessions: [
        {
          inject_session_id: "inj_pending",
          agent_id: "codex",
          total_injected: 3,
          must_followed: 0,
          must_violated: 0,
          ref_followed: 0,
          ref_violated: 0,
          pending: 0,
          compliance_rate: null,
        },
      ],
    };
    mockSuccess(summary);
    await expect(getComplianceSummary(10)).resolves.toEqual(summary);
  });
});

describe("api.ts episodic memory", () => {
  it("recordOutcome posts the outcome with dashboard agent identity", async () => {
    mockSuccess({
      id: "mem_ep1",
      outcome: "[failure] deploy the api",
      embedded: false,
      lesson: {
        lesson: "check env vars",
        source: "rule",
        memory_id: "mem_lesson1",
        escalation_hint: null,
      },
    });
    const result = await recordOutcome({
      task: "deploy the api",
      status: "failure",
      cause: "missing env var",
      task_type: "deploy",
    });

    const init = callFor("/api/outcome");
    expect(init.method).toBe("POST");
    const body = JSON.parse(init.body as string);
    expect(body.task).toBe("deploy the api");
    expect(body.status).toBe("failure");
    expect(body.cause).toBe("missing env var");
    expect(body.task_type).toBe("deploy");
    expect(body.agent_id).toBe("dashboard");

    expect(result.id).toBe("mem_ep1");
    expect(result.lesson?.lesson).toBe("check env vars");
  });

  it("recordOutcome omits empty optional fields as null", async () => {
    mockSuccess({ id: "mem_ep2", outcome: "[success] done", embedded: false, lesson: null });
    await recordOutcome({ task: "fix test", status: "success" });

    const init = callFor("/api/outcome");
    const body = JSON.parse(init.body as string);
    expect(body.cause).toBeNull();
    expect(body.task_type).toBeNull();
    expect(body.namespace).toBe("global");
    expect(body.tags).toEqual([]);
  });

  it("listEpisodes builds query params from the filter", async () => {
    mockSuccess({ episodes: [], count: 0 });
    await listEpisodes({ task_type: "deploy", status: "failure", namespace: "global", limit: 25 });

    const url = String(fetchMock.mock.calls[0][0]);
    expect(url).toContain("/api/episodes?");
    expect(url).toContain("task_type=deploy");
    expect(url).toContain("status=failure");
    expect(url).toContain("namespace=global");
    expect(url).toContain("limit=25");
  });

  it("listEpisodes defaults limit to 100 and unwraps the episodes array", async () => {
    const episode = {
      memory_id: "mem_ep1",
      task: "deploy the api",
      task_type: "deploy",
      status: "failure",
      cause: "missing env var",
      lesson: "check env vars",
      lesson_memory_id: "mem_lesson1",
      occurred_at: "2026-08-26T00:00:00Z",
    };
    mockSuccess({ episodes: [episode], count: 1 });
    const episodes = await listEpisodes();

    const url = String(fetchMock.mock.calls[0][0]);
    expect(url).toContain("limit=100");
    expect(episodes).toHaveLength(1);
    expect(episodes[0].lesson).toBe("check env vars");
  });
});

describe("confirmRead", () => {
  it("POSTs memory_ids to /api/confirm-read and returns the confirmed count", async () => {
    // Arrange
    fetchMock.mockResolvedValueOnce(jsonResponse({ ok: true, data: { confirmed: 2 } }));

    // Act
    const result = await confirmRead(["mem-1", "mem-2"]);

    // Assert
    expect(result).toEqual({ confirmed: 2 });
    const init = callFor("/api/confirm-read");
    expect(init.method).toBe("POST");
    expect(JSON.parse(String(init.body))).toEqual({ memory_ids: ["mem-1", "mem-2"] });
  });
});

describe("getEffectivenessReport", () => {
  const summary = {
    useful: 3,
    neutral: 1,
    harmful: 0,
    insufficient: 2,
    unjudged: 4,
    usefulness_rate: 0.75,
    harmful_rate: 0,
    coverage: 0.6,
  };

  it("GETs /api/effectiveness with the default limit and returns the summary", async () => {
    // Arrange
    mockSuccess(summary);

    // Act
    const result = await getEffectivenessReport({});

    // Assert
    expect(result).toEqual(summary);
    const url = String(fetchMock.mock.calls[0][0]);
    expect(url).toContain("/api/effectiveness?");
    expect(url).toContain("limit=200");
    expect(url).not.toContain("agent_id");
  });

  it("forwards agent_id and limit when provided", async () => {
    // Arrange
    mockSuccess(summary);

    // Act
    await getEffectivenessReport({ agentId: "alex-code", limit: 10 });

    // Assert
    const url = String(fetchMock.mock.calls[0][0]);
    expect(url).toContain("agent_id=alex-code");
    expect(url).toContain("limit=10");
  });
});

describe("previewSession", () => {
  const raw = {
    results: [{ memory: { ...restMemory }, score: 0.9, search_mode: "hybrid", hit_sources: ["kw#1"] }],
    formatted: "[MUST] always use midnight blue",
    count: 1,
    format: "Markdown",
    agent_profile: "builtin-default",
    skipped: [{ id: "mem-9", reason: "budget" }],
    skipped_channel: null,
    note: null,
    mode: "preview",
    conflicts: [{ key: "fixture-conflict" }],
  };

  it("POSTs the preview target separately from operational auth and normalizes results", async () => {
    // Arrange
    mockSuccess(raw);

    // Act
    setAgentId("configured-operator");
    setApiKey("fixture-operator-key");
    const result = await previewSession({ agentId: "builtin-default", contextHint: "fix the tests" });

    // Assert
    expect(result.count).toBe(1);
    expect(result.injectSessionId).toBeNull();
    expect(result.mode).toBe("preview");
    expect(result.conflicts).toEqual(raw.conflicts);
    expect(result.formatted).toBe("[MUST] always use midnight blue");
    expect(result.results[0].memory.id).toBe("mem-1");
    expect(result.results[0].hitSources).toEqual(["kw#1"]);
    expect(result.results[0].memory.source_agent_id).toBe("alex-code");
    expect(result.skipped).toEqual([{ id: "mem-9", reason: "budget" }]);
    const init = callFor("/api/session/preview");
    expect(init.method).toBe("POST");
    expect(init.headers).toEqual({
      "Content-Type": "application/json",
      "X-MemVault-Agent-Id": "configured-operator",
      "X-MemVault-Api-Key": "fixture-operator-key",
    });
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual(["/api/session/preview"]);
    expect(JSON.parse(String(init.body))).toEqual({
      agent_id: "builtin-default",
      context_hint: "fix the tests",
      format: null,
    });
  });

  it("omits context_hint and format when not provided", async () => {
    // Arrange
    mockSuccess({ ...raw, results: [] });

    // Act
    await previewSession({ agentId: "builtin-default" });

    // Assert
    expect(JSON.parse(String(callFor("/api/session/preview").body))).toEqual({
      agent_id: "builtin-default",
      context_hint: null,
      format: null,
    });
  });

  it.each([401, 404, 500])("does not fall back to operational session when preview fails (%s)", async (status) => {
    fetchMock.mockResolvedValue(jsonResponse({ ok: false, error: "preview unavailable" }, status));
    await expect(previewSession({ agentId: "target" })).rejects.toThrow("preview unavailable");
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual(["/api/session/preview"]);
  });

  it("tolerates a partial preview response without results/formatted", async () => {
    // The v0.6.8 bug shape: count>0 and formatted text present, but the
    // server never sent `results` — and even older shapes may lack both.
    // The mapping must default safely so the UI can fall back to formatted.
    mockSuccess({ count: 8, format: "MustRef", agent_profile: "p" });

    const result = await previewSession({ agentId: "builtin-default" });

    expect(result.results).toEqual([]);
    expect(result.formatted).toBe("");
    expect(result.count).toBe(8);
    expect(result.skipped).toEqual([]);
  });
});

describe("getMemoryRelations", () => {
  it("GETs the relations of one memory and passes them through", async () => {
    // Arrange
    const rels = [{ subject_id: "mem-1", predicate: "contradicts", object_id: "mem-2", object_text: null, line: "contradicts memory mem-2" }];
    mockSuccess(rels);

    // Act
    const result = await getMemoryRelations("mem-1");

    // Assert
    expect(result).toEqual(rels);
    expect(String(fetchMock.mock.calls[0][0])).toContain("/api/memories/mem-1/relations");
  });
});

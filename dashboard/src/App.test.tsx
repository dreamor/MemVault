import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor, act, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import App from "./App";
import { __resetI18n, __reloadI18n } from "./i18n";

const fetchMock = vi.fn();

/** Return the RequestInit of the fetch call whose URL contains `match`. */
function callFor(match: string) {
  const found = fetchMock.mock.calls.find((call: unknown[]) => String(call[0]).includes(match));
  expect(found, `expected a fetch call matching ${match}`).toBeTruthy();
  return found![1] as RequestInit;
}

const emptyStats = {
  total: 0,
  must_count: 0,
  reference_count: 0,
  reviewed_count: 0,
  agents: [],
  namespaces: [],
  layers: { l0: 0, l1: 0, l2: 0, l3: 0 },
  skills: 0,
};

function pendingMemory(id: string, content: string) {
  return {
    id,
    content,
    instruction: null,
    priority: "REFERENCE",
    type: "fact",
    tags: [],
    namespace: "global",
    layer: "L1",
    human_reviewed: false,
    ai_generated: true,
    confidence: 0.5,
    access_count: 0,
    decay_score: 0,
    created_at: "2026-07-01T00:00:00Z",
    updated_at: "2026-07-01T00:00:00Z",
    source_agent: "claude-code",
    skill_meta: null,
  };
}

function jsonResponse(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function mockFetchDefaults() {
  fetchMock.mockImplementation((input: RequestInfo | URL) => {
    const url = String(input);
    if (url.endsWith("/health")) {
      return Promise.resolve(new Response("ok", { status: 200 }));
    }
    if (url.includes("/api/memories")) {
      return Promise.resolve(jsonResponse({ ok: true, data: [] }));
    }
    if (url.includes("/api/inbox")) {
      return Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }));
    }
    if (url.includes("/api/stats")) {
      return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
    }
    if (url.includes("/api/compliance/summary")) {
      return Promise.resolve(
        jsonResponse(
          { ok: false, error: "Compliance tracking is not enabled" },
          500,
        ),
      );
    }
    if (url.includes("/api/episodes")) {
      return Promise.resolve(jsonResponse({ ok: true, data: { episodes: [], count: 0 } }));
    }
    if (url.includes("/api/outcome")) {
      return Promise.resolve(
        jsonResponse({
          ok: true,
          data: { id: "mem_new", outcome: "[success] recorded", embedded: false, lesson: null },
        }),
      );
    }
    return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
  });
}

beforeEach(() => {
  fetchMock.mockReset();
  localStorage.clear();
  mockFetchDefaults();
  vi.stubGlobal("fetch", fetchMock);
});

describe("App", () => {
  it("renders the Memories tab with an empty state by default", async () => {
    render(<App />);
    expect(await screen.findByText(/No memories stored yet/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Memories/ })).toHaveClass("active");
  });

  it("switches to the Settings tab and shows the connection status", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);

    await user.click(screen.getByRole("button", { name: "Settings" }));
    expect(await screen.findByText(/Connected/)).toBeInTheDocument();
  });

  it("shows an Unreachable status when the backend /health fails", async () => {
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/health")) {
        return Promise.resolve(new Response("", { status: 503 }));
      }
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);

    await user.click(screen.getByRole("button", { name: "Settings" }));
    expect(await screen.findByText(/Unreachable/)).toBeInTheDocument();
  });

  it("submits the New Memory form via POST /api/memories", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);

    await user.click(screen.getByRole("button", { name: "+ New Memory" }));
    // The form's textareas aren't associated with their <label> via htmlFor/id,
    // so fall back to a DOM query instead of getByLabelText.
    const contentBox = document.querySelector(".detail-panel textarea");
    expect(contentBox).not.toBeNull();
    await user.type(contentBox as Element, "test memory");

    await user.click(screen.getByRole("button", { name: "Create" }));

    await waitFor(() => {
      const createCall = fetchMock.mock.calls.find(
        ([input, init]) =>
          String(input).endsWith("/api/memories") &&
          (init as RequestInit)?.method === "POST",
      );
      expect(createCall).toBeTruthy();
      const body = JSON.parse((createCall![1] as RequestInit).body as string);
      expect(body.content).toBe("test memory");
      expect(body.type).toBe("fact");
      expect(body.human_reviewed).toBe(true);
      expect(body.agent_id).toBe("dashboard");
    });
  });

  it("sends expires_at as null when the field is left empty", async () => {
    // `null` must be sent explicitly rather than the key omitted: the REST field
    // is clearable, so an absent key leaves an existing bound untouched while
    // `null` lifts it. A form that omitted the key could never remove an expiry.
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);

    await user.click(screen.getByRole("button", { name: "+ New Memory" }));
    const contentBox = document.querySelector(".detail-panel textarea");
    await user.type(contentBox as Element, "a permanent rule");
    await user.click(screen.getByRole("button", { name: "Create" }));

    await waitFor(() => {
      const createCall = fetchMock.mock.calls.find(
        ([input, init]) =>
          String(input).endsWith("/api/memories") &&
          (init as RequestInit)?.method === "POST",
      );
      const body = JSON.parse((createCall![1] as RequestInit).body as string);
      expect("expires_at" in body).toBe(true);
      expect(body.expires_at).toBeNull();
    });
  });

  it("sends the expires_at value when the field is filled", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);

    await user.click(screen.getByRole("button", { name: "+ New Memory" }));
    const contentBox = document.querySelector(".detail-panel textarea");
    await user.type(contentBox as Element, "the deploy freeze runs until friday");
    await user.type(
      screen.getByTestId("form-expires-at"),
      "2026-12-31T00:00:00Z",
    );
    await user.click(screen.getByRole("button", { name: "Create" }));

    await waitFor(() => {
      const createCall = fetchMock.mock.calls.find(
        ([input, init]) =>
          String(input).endsWith("/api/memories") &&
          (init as RequestInit)?.method === "POST",
      );
      const body = JSON.parse((createCall![1] as RequestInit).body as string);
      expect(body.expires_at).toBe("2026-12-31T00:00:00Z");
    });
  });

  it("discards a stale /api/memories response that resolves after a newer one", async () => {
    // Defer /api/memories fetches so we can resolve them out of order.
    const resolvers: Array<(r: Response) => void> = [];
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/api/memories")) {
        let resolve!: (r: Response) => void;
        const p = new Promise<Response>((res) => (resolve = res));
        resolvers.push(resolve);
        return p;
      }
      if (url.endsWith("/health")) {
        return Promise.resolve(new Response("ok", { status: 200 }));
      }
      if (url.includes("/api/inbox")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }));
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      }
      if (url.includes("/api/compliance/summary")) {
        return Promise.resolve(jsonResponse({ ok: false, error: "not enabled" }, 500));
      }
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    const memory = (id: string, content: string) => ({
      id,
      content,
      instruction: null,
      priority: "REFERENCE",
      type: "fact",
      tags: [],
      namespace: "global",
      layer: "L1",
      human_reviewed: true,
      ai_generated: false,
      confidence: 0.9,
      access_count: 0,
      decay_score: 0,
      created_at: "2026-07-01T00:00:00Z",
      updated_at: "2026-07-01T00:00:00Z",
      source_agent: "alex-code",
      skill_meta: null,
    });

    const user = userEvent.setup();
    render(<App />);

    // First loadMemories on mount.
    await waitFor(() => expect(resolvers.length).toBe(1));

    // Re-enter the Memories tab to trigger a second, newer request.
    await user.click(screen.getByRole("button", { name: /Review/ }));
    await user.click(screen.getByRole("button", { name: /Memories/ }));
    await waitFor(() => expect(resolvers.length).toBe(2));

    // The newer request resolves first.
    await act(async () => {
      resolvers[1](jsonResponse({ ok: true, data: [memory("mem-b", "最新记忆 B")] }));
    });
    expect(await screen.findByText("最新记忆 B")).toBeInTheDocument();

    // The older request resolves late — its result must NOT overwrite B.
    await act(async () => {
      resolvers[0](jsonResponse({ ok: true, data: [memory("mem-a", "过期记忆 A")] }));
    });
    expect(screen.queryByText("过期记忆 A")).not.toBeInTheDocument();
    expect(screen.getByText("最新记忆 B")).toBeInTheDocument();
  });
});

  it("refreshes the Review badge when the window regains focus", async () => {
    render(<App />);
    await screen.findByText(/No memories stored yet/);
    expect(await screen.findByRole("button", { name: /Review \(0\)/ })).toBeInTheDocument();

    // An agent writes a memory via CLI/MCP while this tab is in the background.
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/api/inbox")) {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            data: { memories: [pendingMemory("mem-p1", "待评审记忆")], total: 1 },
          }),
        );
      }
      if (url.endsWith("/health")) {
        return Promise.resolve(new Response("ok", { status: 200 }));
      }
      if (url.includes("/api/memories")) {
        return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      }
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    // Returning to the page triggers a focus event -> badge must refresh.
    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });

    expect(await screen.findByRole("button", { name: /Review \(1\)/ })).toBeInTheDocument();
  });

  it("polls the backend on an interval to keep header badges fresh", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    try {
      render(<App />);
      await screen.findByText(/No memories stored yet/);

      const inboxCalls = () =>
        fetchMock.mock.calls.filter(([u]) => String(u).includes("/api/inbox")).length;
      const before = inboxCalls();
      expect(before).toBeGreaterThanOrEqual(1);

      // One poll tick: inbox (Review badge) must be fetched again.
      await act(async () => {
        vi.advanceTimersByTime(30_000);
      });

      await waitFor(() => {
        expect(inboxCalls()).toBeGreaterThan(before);
      });
    } finally {
      vi.useRealTimers();
    }
  });

  it("sends the selected search mode to POST /api/search and shows hit sources", async () => {
    const user = userEvent.setup();
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/api/search")) {
        // Echo the requested mode so we can assert it was passed through (the
        // actual request body is asserted from fetchMock.mock.calls below).
        return Promise.resolve(
          jsonResponse({
            ok: true,
            data: [
              {
                memory: { ...pendingMemory("mem-s1", "deploy memvault via docker"), human_reviewed: true },
                score: 0.81,
                search_mode: "hybrid",
                hit_sources: ["kw#1", "vec#2"],
              },
            ],
          }),
        );
      }
      if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
      if (url.includes("/api/memories")) return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      if (url.includes("/api/inbox")) return Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }));
      if (url.includes("/api/stats")) return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    render(<App />);
    await screen.findByText(/No memories stored yet/);

    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.selectOptions(screen.getByLabelText("Search mode"), "hybrid");
    await user.type(screen.getByPlaceholderText("Search memories..."), "docker");
    await user.click(screen.getByRole("button", { name: "Run search" }));

    await waitFor(() => {
      const searchCall = fetchMock.mock.calls.find(
        ([input]) => String(input).endsWith("/api/search"),
      );
      expect(searchCall).toBeTruthy();
      const body = JSON.parse((searchCall![1] as RequestInit).body as string);
      expect(body.mode).toBe("hybrid");
      expect(body.query).toBe("docker");
    });

    // Backend-echoed mode and provenance tags are rendered on the card.
    expect(await screen.findByText("kw#1 vec#2")).toBeInTheDocument();
  });

  it("highlights matching query terms inside search results", async () => {
    const user = userEvent.setup();
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/api/search")) {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            data: [
              {
                memory: { ...pendingMemory("mem-h1", "run docker build, then deploy"), human_reviewed: true },
                score: 0.9,
                search_mode: "keyword",
                hit_sources: ["kw#1"],
              },
            ],
          }),
        );
      }
      if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
      if (url.includes("/api/memories")) return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      if (url.includes("/api/inbox")) return Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }));
      if (url.includes("/api/stats")) return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    render(<App />);
    await screen.findByText(/No memories stored yet/);

    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.type(screen.getByPlaceholderText("Search memories..."), "docker");
    await user.click(screen.getByRole("button", { name: "Run search" }));

    await waitFor(() => {
      const marks = document.querySelectorAll("mark");
      expect(marks.length).toBeGreaterThan(0);
      expect(marks[0].textContent).toBe("docker");
    });
  });


// Re-export for the module to stay a valid ESM test file.
export {};
describe("App — stats tab", () => {
  it("renders the stats grid and pipeline actions from /api/stats", async () => {
    render(<App />);
    await screen.findByText(/No memories stored yet/);

    await act(async () => {
      screen.getByRole("button", { name: /^Stats$/ }).click();
    });

    expect(await screen.findByText("Total Memories")).toBeInTheDocument();
    expect(screen.getByText("MUST Rules")).toBeInTheDocument();
    expect(screen.getByText("References")).toBeInTheDocument();
    expect(screen.getByText("Skills")).toBeInTheDocument();
    expect(screen.getByText(/No agents have written memories yet/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Run Promote (L1→L2→L3)" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Run Decay" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Run Dedup" })).toBeInTheDocument();
  });

  it("shows the compliance error message when tracking is disabled", async () => {
    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => {
      screen.getByRole("button", { name: /^Stats$/ }).click();
    });
    expect(
      await screen.findByText(/Compliance tracking is not enabled on this database/),
    ).toBeInTheDocument();
  });

  it("does not render percentages for an empty effectiveness window", async () => {
    const fallback = fetchMock.getMockImplementation()!;
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      if (String(input).includes("/api/effectiveness")) {
        return Promise.resolve(jsonResponse({ ok: true, data: {
          useful: 0, neutral: 0, harmful: 0, insufficient: 0, unjudged: 0,
          usefulness_rate: 0, harmful_rate: 0, coverage: 1, // legacy server
        } }));
      }
      return fallback(input);
    });
    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => { screen.getByRole("button", { name: /^Stats$/ }).click(); });
    const recent = (await screen.findByRole("heading", { name: /Recent.*200/ })).closest("section")!;
    expect(within(recent).getByText("Judged Coverage").closest(".stat-card")).toHaveTextContent("N/A");
    expect(within(recent).queryByText("100%")).not.toBeInTheDocument();
  });

  it("keeps recent and all-time report coverage distinct", async () => {
    const fallback = fetchMock.getMockImplementation()!;
    const compliance = { total_sessions: 1, total_injected: 1, followed: 0, violated: 0, pending: 1, unknown: 0, coverage: 0, must_rate: null };
    const effect = { useful: 0, neutral: 0, harmful: 0, insufficient: 0, unjudged: 1, usefulness_rate: 0, harmful_rate: 0, coverage: 0 };
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/api/compliance/summary")) {
        return Promise.resolve(jsonResponse({ ok: true, data: {
          total_sessions: 1, overall_rate: null, must_rate: null,
        recent_sessions: [{
          inject_session_id: "inj_pending", agent_id: "codex", total_injected: 1,
          must_followed: 0, must_violated: 0, ref_followed: 0, ref_violated: 0, pending: 1, compliance_rate: null,
        }],
          recent: compliance,
          all_time: { ...compliance, total_sessions: 2, total_injected: 2, followed: 1, coverage: 0.5, must_rate: 1 },
        } }));
      }
      if (url.includes("/api/effectiveness")) {
        return Promise.resolve(jsonResponse({ ok: true, data: {
          ...effect, recent_limit: 200,
          all_time: { ...effect, useful: 1, usefulness_rate: 1, coverage: 0.5 },
        } }));
      }
      return fallback(input);
    });

    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => { screen.getByRole("button", { name: /^Stats$/ }).click(); });
    const recent = (await screen.findByRole("heading", { name: /Recent.*200/ })).closest("section")!;
    const effectivenessAllTime = screen.getAllByRole("heading", { name: "All time" })[1].closest("section")!;
    expect(within(recent).getByText("Judged Coverage").closest(".stat-card")).toHaveTextContent("0%");
    expect(within(effectivenessAllTime).getByText("50%")).toBeInTheDocument();
    expect(screen.getByRole("columnheader", { name: "Pending" })).toBeInTheDocument();
    expect(screen.getByRole("columnheader", { name: "MUST Rate" })).toBeInTheDocument();
    expect(screen.getAllByText("Pending").length).toBeGreaterThanOrEqual(2);
  });

  it("calls the promote/decay/dedup endpoints from the pipeline actions", async () => {
    const alertSpy = vi.spyOn(window, "alert").mockImplementation(() => {});
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
      if (url.includes("/api/memories")) return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      if (url.includes("/api/inbox")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }));
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      }
      if (url.includes("/api/promote")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { promoted_to_l2: 1, promoted_to_l3: 2 } }));
      }
      if (url.includes("/api/decay")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { updated: 3, archived: 1 } }));
      }
      if (url.includes("/api/dedup")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { unique: 5, duplicates: 2 } }));
      }
      if (url.includes("/api/compliance/summary")) {
        return Promise.resolve(jsonResponse({ ok: false, error: "Compliance tracking is not enabled" }, 500));
      }
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => {
      screen.getByRole("button", { name: /^Stats$/ }).click();
    });
    await screen.findByText("Total Memories");

    await act(async () => {
      screen.getByRole("button", { name: "Run Promote (L1→L2→L3)" }).click();
    });
    await waitFor(() => expect(alertSpy).toHaveBeenCalledWith("Promote: 1 → L2, 2 → L3"));

    await act(async () => {
      screen.getByRole("button", { name: "Run Decay" }).click();
    });
    await waitFor(() => expect(alertSpy).toHaveBeenCalledWith("Decay: 3 updated, 1 archived"));

    await act(async () => {
      screen.getByRole("button", { name: "Run Dedup" }).click();
    });
    await waitFor(() =>
      expect(alertSpy).toHaveBeenCalledWith("Dedup: 5 unique, 2 duplicates found"),
    );

    const endpoints = fetchMock.mock.calls
      .map(([input]) => String(input))
      .filter((u) => /\/api\/(promote|decay|dedup)$/.test(u));
    expect(endpoints).toEqual(["/api/promote", "/api/decay", "/api/dedup"]);
    alertSpy.mockRestore();
  });
});

describe("App — system tab", () => {
  it("loads capabilities and metrics when the tab is opened", async () => {
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
      if (url.includes("/api/memories")) return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      if (url.includes("/api/inbox")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }));
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      }
      if (url.includes("/api/capabilities")) {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            data: [{ name: "关键词检索", available: true, note: "始终可用" }],
          }),
        );
      }
      if (url.endsWith("/metrics")) {
        return Promise.resolve(
          new Response("memvault_memories_saved_total 42\n", { status: 200 }),
        );
      }
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => {
      screen.getByRole("button", { name: "System" }).click();
    });

    expect(await screen.findByText("关键词检索")).toBeInTheDocument();
    expect(await screen.findByText("42")).toBeInTheDocument();
  });

  it("shows the active storage backend", async () => {
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
      if (url.includes("/api/memories")) return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      if (url.includes("/api/inbox")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }));
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      }
      if (url.includes("/api/system/backend")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { backend: "markdown" } }));
      }
      if (url.includes("/api/capabilities")) {
        return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      }
      if (url.endsWith("/metrics")) {
        return Promise.resolve(new Response("", { status: 200 }));
      }
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => {
      screen.getByRole("button", { name: "System" }).click();
    });

    expect(await screen.findByText("markdown")).toBeInTheDocument();
  });

  it("runs the doctor scan on button click and renders findings grouped by severity", async () => {
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
      if (url.includes("/api/memories")) return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      if (url.includes("/api/inbox")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }));
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      }
      if (url.includes("/api/capabilities")) {
        return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      }
      if (url.endsWith("/metrics")) {
        return Promise.resolve(new Response("", { status: 200 }));
      }
      if (url.includes("/api/doctor")) {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            data: {
              total_memories: 3,
              findings: [
                {
                  check: "dangling_superseded_by",
                  severity: "warn",
                  count: 1,
                  items: [{ id: "mem-x", detail: "points at a deleted memory" }],
                },
              ],
            },
          }),
        );
      }
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => {
      screen.getByRole("button", { name: "System" }).click();
    });
    await screen.findByRole("button", { name: "Run Doctor" });

    await act(async () => {
      screen.getByRole("button", { name: "Run Doctor" }).click();
    });

    expect(await screen.findByText("dangling_superseded_by")).toBeInTheDocument();
    expect(screen.getByText(/points at a deleted memory/)).toBeInTheDocument();
    expect(screen.getByText("warn")).toBeInTheDocument();
  });
});

describe("App — data tab", () => {
  function baseDataTabMock(extra: (url: string) => Response | Promise<Response> | null) {
    return (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
      if (url.includes("/api/memories")) return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      if (url.includes("/api/inbox")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }));
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      }
      const custom = extra(url);
      if (custom) return Promise.resolve(custom);
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    };
  }

  it("opens the file import picker from the keyboard", async () => {
    fetchMock.mockImplementation(baseDataTabMock(() => null));
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await user.click(screen.getByRole("button", { name: "Data" }));

    const picker = vi.spyOn(HTMLInputElement.prototype, "click");
    try {
      screen.getByRole("button", { name: "Import from file" }).focus();
      await user.keyboard("{Enter}");
      expect(picker).toHaveBeenCalledTimes(1);
      expect(picker.mock.contexts[0]).toHaveAttribute("type", "file");
    } finally {
      picker.mockRestore();
    }
  });

  it("imports skills from pasted markdown and renders the result", async () => {
    const user = userEvent.setup();
    fetchMock.mockImplementation(
      baseDataTabMock((url) => {
        if (url.includes("/api/skills/import")) {
          return jsonResponse({
            ok: true,
            data: { imported: [{ title: "Deploy", id: "mem-skill-1", steps: 2 }], skipped_no_steps: 0 },
          });
        }
        return null;
      }),
    );

    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => {
      screen.getByRole("button", { name: "Data" }).click();
    });

    const textarea = screen.getByPlaceholderText(/Deploy the dashboard/);
    await user.type(textarea, "# Deploy\n1. a\n2. b\n");
    await act(async () => {
      screen.getByRole("button", { name: "Import Skills" }).click();
    });

    expect(await screen.findByText(/Deploy \(2 steps\)/)).toBeInTheDocument();
    expect(callFor("/api/skills/import").method).toBe("POST");
  });

  it("exports memories and triggers a file download", async () => {
    const createObjectURL = vi.fn(() => "blob:mock-url");
    const revokeObjectURL = vi.fn();
    vi.stubGlobal("URL", { ...URL, createObjectURL, revokeObjectURL });
    const clickSpy = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});

    fetchMock.mockImplementation(
      baseDataTabMock((url) => {
        if (url.includes("/api/export")) {
          return jsonResponse({ ok: true, data: { format: "json", content: "[]" } });
        }
        return null;
      }),
    );

    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => {
      screen.getByRole("button", { name: "Data" }).click();
    });
    await act(async () => {
      screen.getByRole("button", { name: "Export" }).click();
    });

    await waitFor(() => expect(createObjectURL).toHaveBeenCalled());
    expect(clickSpy).toHaveBeenCalled();
    expect(revokeObjectURL).toHaveBeenCalledWith("blob:mock-url");

    clickSpy.mockRestore();
  });

  it("creates a backup and triggers a file download", async () => {
    const createObjectURL = vi.fn(() => "blob:mock-url");
    const revokeObjectURL = vi.fn();
    vi.stubGlobal("URL", { ...URL, createObjectURL, revokeObjectURL });
    const clickSpy = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});

    fetchMock.mockImplementation(
      baseDataTabMock((url) => {
        if (url.endsWith("/api/backup")) {
          return new Response(new Blob(["fake db bytes"]), {
            status: 200,
            headers: { "content-disposition": 'attachment; filename="memvault-backup-x.db"' },
          });
        }
        return null;
      }),
    );

    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => {
      screen.getByRole("button", { name: "Data" }).click();
    });
    await act(async () => {
      screen.getByRole("button", { name: "Create Backup" }).click();
    });

    await waitFor(() => expect(createObjectURL).toHaveBeenCalled());
    expect(clickSpy).toHaveBeenCalled();

    clickSpy.mockRestore();
  });

  it("scans, previews, and imports from a detected agent", async () => {
    let finishPreview!: () => void;
    const previewPending = new Promise<void>((resolve) => { finishPreview = resolve; });
    let previewFails = false;
    let legacyPreview = true;
    let importedFirst = false;
    fetchMock.mockImplementation(
      baseDataTabMock((url) => {
        if (url.includes("/api/agents/import/scan")) {
          return jsonResponse({
            ok: true,
            data: [
              { agent_key: "codex", display_name: "OpenAI Codex CLI", found: true, paths: ["/tmp/AGENTS.md"] },
              { agent_key: "claude", display_name: "Claude Code", found: false, paths: [] },
            ],
          });
        }
        if (url.includes("/api/agents/import/preview")) {
          if (previewFails) {
            return jsonResponse({ ok: false, error: "Source no longer exists" });
          }
          return previewPending.then(() => jsonResponse({
            ok: true,
            data: {
              agent_key: "codex",
              display_name: "OpenAI Codex CLI",
              files_scanned: 1,
              files_skipped: [],
              candidates: [
                ...(!importedFirst ? [{
                  candidate_id: legacyPreview ? undefined : "candidate-1",
                  content: "use 4-space indent",
                  instruction: null,
                  type: "fact",
                  priority: "REFERENCE",
                  tags: [],
                  confidence: 0.7,
                  namespace: "global",
                  raw_excerpt: "use 4-space indent",
                  parse_confidence: "SectionSplit",
                }] : []),
                {
                  candidate_id: legacyPreview ? undefined : "candidate-2",
                  content: "guessed from an unconfirmed memory file",
                  instruction: null,
                  type: "fact",
                  priority: "REFERENCE",
                  tags: [],
                  confidence: 0.5,
                  namespace: "global",
                  raw_excerpt: "guessed from an unconfirmed memory file",
                  parse_confidence: "Heuristic",
                },
              ],
            },
          }));
        }
        if (url.includes("/api/agents/import/run")) {
          importedFirst = true;
          return jsonResponse({
            ok: true,
            data: {
              agent_key: "codex",
              display_name: "OpenAI Codex CLI",
              files_scanned: 1,
              files_skipped: [],
              imported: [{ id: "mem-x", content: "use 4-space indent" }],
              processed_candidate_ids: ["candidate-1"],
              duplicates_skipped: 0,
            },
          });
        }
        return null;
      }),
    );

    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => {
      screen.getByRole("button", { name: "Data" }).click();
    });

    await act(async () => {
      screen.getByRole("button", { name: "Scan for Agents" }).click();
    });
    expect(await screen.findByText("OpenAI Codex CLI")).toBeInTheDocument();
    expect(screen.getByText("Claude Code")).toBeInTheDocument();
    expect(screen.getByText(/not detected on this machine/)).toBeInTheDocument();
    const sources = screen.getByText("Source files (1)").closest("details");
    expect(sources).not.toHaveAttribute("open");

    await act(async () => {
      screen.getByRole("button", { name: "Preview" }).click();
    });
    const previewing = screen.getByRole("button", { name: "Previewing…" });
    expect(previewing).toBeDisabled();
    expect(previewing).toHaveAttribute("aria-busy", "true");

    await act(async () => { finishPreview(); });
    expect(await screen.findByRole("alert")).toHaveTextContent("Update the MemVault server");
    expect(screen.queryByRole("button", { name: /Import selected/ })).not.toBeInTheDocument();

    legacyPreview = false;
    await act(async () => {
      screen.getByRole("button", { name: "Preview" }).click();
    });
    expect(screen.getByText(/OpenAI Codex CLI: 1 file\(s\) scanned, 2 candidate\(s\)/)).toHaveFocus();
    expect(await screen.findByText(/use 4-space indent/)).toBeInTheDocument();
    expect(screen.getByText(/guessed from an unconfirmed memory file/)).toBeInTheDocument();
    expect(screen.getByText("heuristic")).toBeInTheDocument();

    const user = userEvent.setup();
    const first = screen.getByRole("checkbox", { name: /use 4-space indent/ });
    const second = screen.getByRole("checkbox", { name: /guessed from an unconfirmed/ });
    expect(first).not.toBeChecked();
    expect(screen.getByRole("button", { name: "Import selected (0)" })).toBeDisabled();
    await user.click(first);
    expect(second).not.toBeChecked();
    await user.click(screen.getByRole("button", { name: "Import selected (1)" }));
    expect(await screen.findByText(/Imported 1 · skipped 0 duplicate/)).toBeInTheDocument();
    const run = callFor("/api/agents/import/run");
    expect(run.method).toBe("POST");
    expect(JSON.parse(run.body as string).candidate_ids).toEqual(["candidate-1"]);
    expect(screen.queryByText(/use 4-space indent/)).not.toBeInTheDocument();
    expect(second).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Preview" }));
    expect(screen.queryByText(/use 4-space indent/)).not.toBeInTheDocument();
    expect(await screen.findByRole("checkbox", { name: /guessed from an unconfirmed/ })).toBeInTheDocument();

    previewFails = true;
    await act(async () => {
      screen.getByRole("button", { name: "Preview" }).click();
    });
    const error = await screen.findByRole("alert");
    expect(error).toHaveTextContent("Source no longer exists");
    expect(error).toHaveFocus();
    expect(screen.queryByText(/use 4-space indent/)).not.toBeInTheDocument();
  });
});

describe("App — memory history / restore", () => {
  it("opens the History panel from the detail view and restores a checkpoint", async () => {
    const confirmSpy = vi.spyOn(window, "confirm").mockReturnValue(true);
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
      if (url.includes("/api/inbox")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }));
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      }
      if (url.includes("/checkpoints") && url.includes("mem-h1")) {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            data: [{ history_id: 7, memory_id: "mem-h1", operation: "update", changed_at: "2026-01-01T00:00:00Z" }],
          }),
        );
      }
      if (url.includes("/api/checkpoints/7/restore")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { ...pendingMemory("mem-h1", "old content") } }));
      }
      if (url.includes("/api/memories")) {
        return Promise.resolve(jsonResponse({ ok: true, data: [pendingMemory("mem-h1", "current content")] }));
      }
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    render(<App />);
    const card = await screen.findByText("current content");
    await act(async () => {
      card.click();
    });
    await act(async () => {
      screen.getByRole("button", { name: "History" }).click();
    });

    expect(await screen.findByText("update")).toBeInTheDocument();

    await act(async () => {
      screen.getByRole("button", { name: "Restore" }).click();
    });
    expect(callFor("/api/checkpoints/7/restore").method).toBe("POST");
    confirmSpy.mockRestore();
  });
});

describe("App — forget MUST confirmation gate", () => {
  /** Regression (v0.6.8 dashboard report): REST used to serialize priority
   * in Debug case ("Must") while the modal's extra-confirmation gate
   * compared against "MUST" — so for a real REST-served MUST memory the
   * override checkbox never appeared and typing the ID alone enabled the
   * delete button. REST now emits the serde wire casing ("MUST"), but the
   * gate stays case-insensitive on purpose: this test feeds it the legacy
   * "Must" so an older server (or any future casing drift) can never
   * silently disarm the MUST protection again. */
  it("shows the MUST override gate for a REST 'Must'-cased memory", async () => {
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
      if (url.includes("/api/inbox")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }));
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      }
      if (url.includes("/api/memories")) {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            data: [{ ...pendingMemory("mem-must1", "always ship tested code"), priority: "Must" }],
          }),
        );
      }
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    const user = userEvent.setup();
    render(<App />);
    const card = await screen.findByText("always ship tested code");
    await act(async () => {
      card.click();
    });
    await act(async () => {
      screen.getByRole("button", { name: "Forget Permanently" }).click();
    });

    const modal = screen
      .getByRole("heading", { name: "Forget Permanently" })
      .closest(".detail-panel") as HTMLElement;
    // The MUST override checkbox must be present for the "Must"-cased row.
    const checkbox = within(modal).getByRole("checkbox");
    expect(checkbox).toBeInTheDocument();

    // Typing the correct ID alone must NOT enable the confirm button...
    const confirmBtn = within(modal).getByRole("button", { name: "Forget Permanently" });
    await user.type(within(modal).getByPlaceholderText("mem-must1"), "mem-must1");
    expect(confirmBtn).toBeDisabled();

    // ...the override checkbox is required too.
    await user.click(checkbox);
    expect(confirmBtn).toBeEnabled();
  });
});

describe("App — agents tab", () => {
  it("loads agent profiles and namespace counts, and previews one profile at a time", async () => {
    let finishPreview!: (response: Response) => void;
    const pendingPreview = new Promise<Response>((resolve) => { finishPreview = resolve; });
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/api/session/preview")) return pendingPreview;
      if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
      if (url.includes("/api/inbox")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }));
      }
      if (url.includes("/api/agents")) {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            data: [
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
            ],
          }),
        );
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(
          jsonResponse({ ok: true, data: { ...emptyStats, namespaces: ["global", "project:x"] } }),
        );
      }
      if (url.includes("/api/memories?namespace=global")) {
        return Promise.resolve(jsonResponse({ ok: true, data: [pendingMemory("m1", "a"), pendingMemory("m2", "b")] }));
      }
      if (url.includes("/api/memories?namespace=project%3Ax")) {
        return Promise.resolve(jsonResponse({ ok: true, data: [pendingMemory("m3", "c")] }));
      }
      if (url.includes("/api/memories")) return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => {
      screen.getByRole("button", { name: "Agents" }).click();
    });

    expect(await screen.findByText("default")).toBeInTheDocument();
    expect(screen.getByText("general-assistant")).toBeInTheDocument();
    expect(screen.getByText("MUST, REFERENCE")).toBeInTheDocument();

    expect(await screen.findByText("project:x")).toBeInTheDocument();
    const globalLabels = screen.getAllByText("global");
    expect(globalLabels.length).toBeGreaterThanOrEqual(2); // namespace_filter cell + namespace overview card

    const profileTable = screen.getByRole("region", { name: "Agent Profiles" });
    const preview = within(profileTable).getByRole("button", { name: "Preview" });
    await userEvent.setup().click(preview);
    expect(preview).toBeDisabled();
    expect(JSON.parse(callFor("/api/session/preview").body as string).agent_id).toBe("default");
    await act(async () => {
      finishPreview(jsonResponse({
        ok: true,
        data: { agent_profile: "default", count: 0, format: "markdown", note: "Preview ready" },
      }));
    });
    expect(await screen.findByText("Preview ready")).toBeInTheDocument();
    expect(preview).toBeEnabled();
  });
});

describe("App — review tab", () => {
  it("approves a pending memory and refreshes the empty inbox", async () => {
    let approved = false;
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
      if (url.includes("/api/memories")) return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      if (url.includes("/api/inbox")) {
        if (url.includes("/approve")) {
          approved = true;
          return Promise.resolve(jsonResponse({ ok: true, data: true }));
        }
        return approved
          ? Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }))
          : Promise.resolve(
              jsonResponse({ ok: true, data: { memories: [pendingMemory("mem-p1", "待评审")], total: 1 } }),
            );
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      }
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    render(<App />);
    await screen.findByText(/No memories stored yet/);

    await act(async () => {
      screen.getByRole("button", { name: /Review \(1\)/ }).click();
    });
    expect(await screen.findByText("待评审")).toBeInTheDocument();

    await act(async () => {
      screen.getByRole("button", { name: "Approve" }).click();
    });

    await waitFor(() => {
      const approveCall = fetchMock.mock.calls.find(([u]) =>
        String(u).includes("/api/inbox/mem-p1/approve"),
      );
      expect(approveCall).toBeTruthy();
      expect((approveCall![1] as RequestInit).method).toBe("POST");
    });
    expect(await screen.findByText(/All memories have been reviewed/)).toBeInTheDocument();
  });

  it("rejects a pending memory via the dedicated inbox endpoint after confirming in the Reject modal", async () => {
    let rejectCalled = false;
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
      if (url.includes("/api/inbox/mem-p1/reject")) {
        rejectCalled = true;
        return Promise.resolve(jsonResponse({ ok: true, data: { rejected: "mem-p1" } }));
      }
      if (url.includes("/api/memories")) return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      if (url.includes("/api/inbox")) {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            data: { memories: rejectCalled ? [] : [pendingMemory("mem-p1", "待删除")], total: rejectCalled ? 0 : 1 },
          }),
        );
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      }
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await user.click(screen.getByRole("button", { name: /Review \(1\)/ }));
    await screen.findByText("待删除");

    await user.click(screen.getByRole("button", { name: "Reject" }));

    // Reject opens a confirmation modal (not a native confirm()) — the pending
    // item is untouched until the modal's own "Reject" button is clicked.
    expect(
      await screen.findByText(/Reject and remove this candidate memory/, {}, { timeout: 5000 }),
    ).toBeInTheDocument();
    expect(fetchMock.mock.calls.some(([u]) => String(u).includes("/api/inbox/mem-p1/reject"))).toBe(false);

    const modalPanel = screen.getByRole("heading", { name: "Reject Candidate" }).closest(".detail-panel")!;
    await user.click(modalPanel.querySelector<HTMLButtonElement>("button.reject")!);

    await waitFor(() => {
      const rejectCall = fetchMock.mock.calls.find(([u]) =>
        String(u).includes("/api/inbox/mem-p1/reject"),
      );
      expect(rejectCall).toBeTruthy();
      expect((rejectCall![1] as RequestInit).method).toBe("POST");
    });
  });

  it("refreshes the Memories tab and stats immediately after a Review-tab reject, not only on the next poll", async () => {
    let rejectCalled = false;
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
      if (url.includes("/api/inbox/mem-p1/reject")) {
        rejectCalled = true;
        return Promise.resolve(jsonResponse({ ok: true, data: { rejected: "mem-p1" } }));
      }
      if (url.includes("/api/memories")) return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      if (url.includes("/api/inbox")) {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            data: { memories: rejectCalled ? [] : [pendingMemory("mem-p1", "待删除")], total: rejectCalled ? 0 : 1 },
          }),
        );
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(
          jsonResponse({ ok: true, data: { ...emptyStats, total: rejectCalled ? 2 : 3 } }),
        );
      }
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });

    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await user.click(screen.getByRole("button", { name: /Review \(1\)/ }));
    await screen.findByText("待删除");

    const memoriesCallsBefore = fetchMock.mock.calls.filter(([u]) =>
      String(u).endsWith("/api/memories") || String(u).includes("/api/memories?"),
    ).length;
    const statsCallsBefore = fetchMock.mock.calls.filter(([u]) => String(u).includes("/api/stats")).length;

    await user.click(screen.getByRole("button", { name: "Reject" }));
    const modalPanel = screen.getByRole("heading", { name: "Reject Candidate" }).closest(".detail-panel")!;
    await user.click(modalPanel.querySelector<HTMLButtonElement>("button.reject")!);

    await waitFor(() => {
      const memoriesCallsAfter = fetchMock.mock.calls.filter(([u]) =>
        String(u).endsWith("/api/memories") || String(u).includes("/api/memories?"),
      ).length;
      const statsCallsAfter = fetchMock.mock.calls.filter(([u]) => String(u).includes("/api/stats")).length;
      expect(memoriesCallsAfter).toBeGreaterThan(memoriesCallsBefore);
      expect(statsCallsAfter).toBeGreaterThan(statsCallsBefore);
    });
  });
});

describe("Batch review", () => {
  type Candidate = ReturnType<typeof pendingMemory> & { proposal?: { target_id: string } };

  function mockInbox(candidates: Candidate[], write: (id: string, action: string) => Promise<Response>) {
    const fallback = fetchMock.getMockImplementation()!;
    fetchMock.mockImplementation((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const decision = url.match(/\/api\/inbox\/([^/]+)\/(approve|reject)$/);
      if (decision) return write(decision[1], decision[2]);
      if (url.includes("/api/inbox?")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { memories: candidates, total: candidates.length } }));
      }
      return fallback(input, init);
    });
  }

  async function openInbox(count: number) {
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: `Review (${count})` }));
    return user;
  }

  const approved = () => jsonResponse({ ok: true, data: {} });

  it("shows a load error instead of an empty queue and retries loading", async () => {
    const fallback = fetchMock.getMockImplementation()!;
    let recovered = false;
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      if (!String(input).includes("/api/inbox?")) return fallback(input);
      return Promise.resolve(recovered
        ? jsonResponse({ ok: true, data: { memories: [pendingMemory("mem-a", "Alpha")], total: 1 } })
        : jsonResponse({ ok: false, error: "Unauthorized" }, 401));
    });
    const user = userEvent.setup();
    render(<App />);
    await user.click(await screen.findByRole("button", { name: /^Review$/ }));
    expect(await screen.findByRole("alert")).toHaveTextContent(/Could not load pending review.*Unauthorized/);
    expect(screen.queryByText("All memories have been reviewed.")).not.toBeInTheDocument();
    recovered = true;
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("Alpha")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Review (1)" })).toBeInTheDocument();
  });

  it("allows rejecting a proposal with a missing target but not approving it", async () => {
    const write = vi.fn();
    const proposal = { target_id: "mem-gone", target_content: null };
    mockInbox([{ ...pendingMemory("mem-a", "Orphaned edit"), proposal }], write);
    const user = await openInbox(1);
    expect(screen.getByText(/This proposal cannot be approved/)).toBeInTheDocument();
    await user.click(screen.getByRole("checkbox", { name: "Select all loaded" }));
    expect(screen.getByRole("button", { name: "Approve" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Quick Edit" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Approve selected" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Reject selected" })).toBeEnabled();
    expect(write).not.toHaveBeenCalled();
  });

  it("supports mixed selection, selecting and clearing all, and cancelling without writes", async () => {
    const write = vi.fn();
    mockInbox([pendingMemory("mem-a", "Alpha"), pendingMemory("mem-b", "Beta")], write);
    const user = await openInbox(2);
    const all = screen.getByRole("checkbox", { name: "Select all loaded" });
    const alpha = screen.getByRole("checkbox", { name: /Select Alpha/ });
    const beta = screen.getByRole("checkbox", { name: /Select Beta/ });
    const approve = screen.getByRole("button", { name: "Approve selected" });
    expect(approve).toBeDisabled();
    await user.click(alpha);
    expect(all).toBePartiallyChecked();
    expect(beta).not.toBeChecked();
    expect(screen.getByText("1 selected")).toBeInTheDocument();
    await user.click(all);
    expect(all).toBeChecked();
    expect(beta).toBeChecked();
    await user.click(all);
    expect(alpha).not.toBeChecked();
    expect(beta).not.toBeChecked();
    await user.click(all);
    await user.click(approve);
    const dialog = screen.getByRole("dialog", { name: "Approve 2 selected?" });
    expect(within(dialog).getByRole("button", { name: "Cancel" })).toHaveFocus();
    await user.keyboard("{Escape}");
    expect(dialog).not.toBeInTheDocument();
    expect(approve).toHaveFocus();
    expect(all).toBeChecked();
    expect(write).not.toHaveBeenCalled();
  });

  it("processes approvals in order and retries only the pending failure", async () => {
    const candidates = [pendingMemory("mem-a", "Alpha"), pendingMemory("mem-b", "Beta")];
    let settleAlpha!: (response: Response) => void;
    const alpha = new Promise<Response>((resolve) => { settleAlpha = resolve; });
    let retry = false;
    const write = vi.fn(async (id: string) => {
      if (id === "mem-a") {
        const response = await alpha;
        candidates.shift();
        return response;
      }
      if (!retry) return jsonResponse({ ok: false, error: "Temporary store failure" }, 503);
      candidates.shift();
      return approved();
    });
    mockInbox(candidates, write);
    const user = await openInbox(2);
    await user.click(screen.getByRole("checkbox", { name: "Select all loaded" }));
    const approve = screen.getByRole("button", { name: "Approve selected" });
    await user.click(approve);
    const dialog = screen.getByRole("dialog", { name: "Approve 2 selected?" });
    const confirm = within(dialog).getByRole("button", { name: "Approve selected" });
    const refreshCalls = (path: string) => fetchMock.mock.calls.filter(([url]) => String(url).includes(path)).length;
    const refreshPaths = ["/api/inbox?", "/api/memories?", "/api/stats"];
    const before = refreshPaths.map(refreshCalls);
    await user.click(confirm);
    expect(write.mock.calls).toEqual([["mem-a", "approve"]]);
    expect(within(dialog).getByRole("status")).toHaveTextContent("0 of 2 processed");
    expect(confirm).toBeDisabled();
    expect(approve).toBeDisabled();
    await user.keyboard("{Escape}");
    expect(dialog).toBeInTheDocument();
    await act(async () => settleAlpha(approved()));
    expect(await screen.findByText("1 succeeded, 1 failed")).toBeInTheDocument();
    expect(refreshPaths.map(refreshCalls)).toEqual(before.map((count) => count + 1));
    expect(screen.queryByText("Alpha")).not.toBeInTheDocument();
    expect(screen.getByRole("checkbox", { name: /Select Beta/ })).toBeChecked();
    await user.click(screen.getByText("Failure details"));
    expect(screen.getByText(/Temporary store failure/)).toBeVisible();

    retry = true;
    await user.click(approve);
    await user.click(within(screen.getByRole("dialog", { name: "Approve 1 selected?" })).getByRole("button", { name: "Approve selected" }));
    expect(await screen.findByText("1 succeeded, 0 failed")).toBeInTheDocument();
    expect(screen.getByText("All memories have been reviewed.")).toBeInTheDocument();
    expect(write.mock.calls).toEqual([["mem-a", "approve"], ["mem-b", "approve"], ["mem-b", "approve"]]);
    expect(callFor("/api/inbox/mem-b/approve").method).toBe("POST");
  });

  it("blocks competing approvals but can reject the chosen candidates through the inbox API", async () => {
    const candidates = [
      { ...pendingMemory("mem-a", "First edit"), proposal: { target_id: "mem-target" } },
      { ...pendingMemory("mem-b", "Second edit"), proposal: { target_id: "mem-target" } },
      pendingMemory("mem-c", "Independent"),
    ];
    const write = vi.fn(async () => {
      candidates.shift();
      return approved();
    });
    mockInbox(candidates, write);
    const user = await openInbox(3);
    await user.click(screen.getByRole("checkbox", { name: /Select First edit/ }));
    await user.click(screen.getByRole("checkbox", { name: /Select Second edit/ }));
    expect(screen.getByRole("button", { name: "Approve selected" })).toBeDisabled();
    expect(screen.getByText(/Selection contains competing edits/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Reject selected" }));
    const dialog = screen.getByRole("dialog", { name: "Reject 2 selected?" });
    expect(dialog).toHaveAccessibleDescription(/target unchanged/);
    await user.click(within(dialog).getByRole("button", { name: "Reject selected" }));
    expect(await screen.findByText("2 succeeded, 0 failed")).toBeInTheDocument();
    expect(write.mock.calls).toEqual([["mem-a", "reject"], ["mem-b", "reject"]]);
    expect(callFor("/api/inbox/mem-b/reject").method).toBe("POST");
    expect(screen.getByRole("checkbox", { name: /Select Independent/ })).not.toBeChecked();
  });

  it("requires re-confirmation if a selected candidate disappears during confirmation", async () => {
    const candidates = [pendingMemory("mem-a", "Alpha"), pendingMemory("mem-b", "Beta")];
    const write = vi.fn();
    mockInbox(candidates, write);
    const user = await openInbox(2);
    await user.click(screen.getByRole("checkbox", { name: "Select all loaded" }));
    await user.click(screen.getByRole("button", { name: "Approve selected" }));
    const dialog = screen.getByRole("dialog", { name: "Approve 2 selected?" });
    candidates.shift();
    await act(async () => { window.dispatchEvent(new Event("focus")); });
    expect(within(dialog).getByRole("alert")).toHaveTextContent(/pending list changed/);
    expect(within(dialog).getByRole("button", { name: "Approve selected" })).toBeDisabled();
    expect(write).not.toHaveBeenCalled();
  });
});

describe("Episodic tab", () => {
  function episode(overrides: Partial<Record<string, unknown>> = {}) {
    return {
      memory_id: "mem_ep1",
      task: "deploy the dashboard",
      task_type: "deploy",
      status: "failure",
      cause: "missing env var",
      lesson: "Before 'deploy' tasks, verify: missing env var",
      lesson_memory_id: "mem_lesson1",
      occurred_at: "2026-08-26T10:00:00Z",
      ...overrides,
    };
  }

  it("shows an empty state when no outcomes are recorded", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);

    await user.click(screen.getByRole("button", { name: /Episodic/ }));
    expect(await screen.findByText(/No task outcomes recorded yet/)).toBeInTheDocument();
  });

  it("renders recorded episodes with status badges and lessons", async () => {
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/api/episodes")) {
        return Promise.resolve(
          jsonResponse({ ok: true, data: { episodes: [episode()], count: 1 } }),
        );
      }
      if (url.endsWith("/health")) {
        return Promise.resolve(new Response("ok", { status: 200 }));
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      }
      if (url.includes("/api/inbox")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }));
      }
      return Promise.resolve(jsonResponse({ ok: true, data: [] }));
    });

    const user = userEvent.setup();
    render(<App />);
    await user.click(screen.getByRole("button", { name: /Episodic/ }));

    expect(await screen.findByText("deploy the dashboard")).toBeInTheDocument();
    expect(screen.getByText("missing env var")).toBeInTheDocument();
    expect(screen.getByText(/verify: missing env var/)).toBeInTheDocument();
    const badge = document.querySelector(".status-badge.status-failure");
    expect(badge).not.toBeNull();
    expect(badge!.textContent).toBe("failure");
  });

  it("submits the outcome form via POST /api/outcome", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await user.click(screen.getByRole("button", { name: /Episodic/ }));
    await screen.findByText(/No task outcomes recorded yet/);

    const [taskInput] = screen.getAllByPlaceholderText("deploy the dashboard");
    await user.type(taskInput, "build the image");
    const causeInput = screen.getByPlaceholderText("missing env var");
    await user.type(causeInput, "registry timeout");

    await user.click(screen.getByRole("button", { name: "Record Outcome" }));

    await waitFor(() => {
      const call = fetchMock.mock.calls.find(
        ([input, init]) =>
          String(input).endsWith("/api/outcome") &&
          (init as RequestInit)?.method === "POST",
      );
      expect(call).toBeTruthy();
      const body = JSON.parse((call![1] as RequestInit).body as string);
      expect(body.task).toBe("build the image");
      expect(body.status).toBe("success");
      expect(body.cause).toBe("registry timeout");
      expect(body.agent_id).toBe("dashboard");
    });
  });
});

describe("App — i18n & theme", () => {
  beforeEach(() => {
    __resetI18n();
  });

  it("switches the UI language to Chinese and back to English", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);

    await user.click(screen.getByRole("button", { name: /Switch language/ }));
    expect(await screen.findByText(/暂无记忆/)).toBeInTheDocument();
    expect(localStorage.getItem("memvault.locale")).toBe("zh");
    expect(document.documentElement.lang).toBe("zh-CN");

    await user.click(screen.getByRole("button", { name: /切换语言/ }));
    expect(await screen.findByText(/No memories stored yet/)).toBeInTheDocument();
    expect(localStorage.getItem("memvault.locale")).toBe("en");
  });

  it("switches to light theme and persists the choice", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);
    expect(document.documentElement.dataset.theme).toBe("dark");

    await user.click(screen.getByRole("button", { name: /Switch to light theme/ }));
    expect(document.documentElement.dataset.theme).toBe("light");
    expect(localStorage.getItem("memvault.theme")).toBe("light");

    await user.click(screen.getByRole("button", { name: /Switch to dark theme/ }));
    expect(document.documentElement.dataset.theme).toBe("dark");
    expect(localStorage.getItem("memvault.theme")).toBe("dark");
  });

  it("remounts with persisted Chinese locale", async () => {
    localStorage.setItem("memvault.locale", "zh");
    __reloadI18n();
    render(<App />);
    expect(await screen.findByText(/暂无记忆/)).toBeInTheDocument();
  });
});

/** A pending **edit proposal** (§9.3.1) as `/api/inbox` returns it: the memory
 * itself plus a `proposal` block carrying the target's current text. */
function proposalMemory(id: string, targetId: string, proposed: string, current: string) {
  return {
    ...pendingMemory(id, proposed),
    proposes_supersede_of: targetId,
    proposal: {
      target_id: targetId,
      target_content: current,
      target_instruction: null,
      target_still_live: true,
      on_approve: "the target is superseded by this memory",
      on_reject: "this proposal is deleted; the target never changed",
    },
  };
}

function mockInbox(memories: unknown[]) {
  fetchMock.mockImplementation((input: RequestInfo | URL) => {
    const url = String(input);
    if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
    if (url.includes("/api/inbox")) {
      return Promise.resolve(
        jsonResponse({ ok: true, data: { memories, total: memories.length } }),
      );
    }
    if (url.includes("/api/memories")) {
      return Promise.resolve(jsonResponse({ ok: true, data: [] }));
    }
    if (url.includes("/api/stats")) {
      return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
    }
    return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
  });
}

describe("App — review tab, edit proposals", () => {
  beforeEach(() => {
    localStorage.removeItem("memvault.locale");
    __resetI18n();
  });

  it("shows the diff and the consequences for a proposal", async () => {
    // A proposal is indistinguishable from a near-duplicate draft without this
    // panel: same namespace, near-identical content, both unreviewed. The natural
    // action would be to reject it as a duplicate, silently discarding a
    // correction.
    mockInbox([
      proposalMemory(
        "mem-prop",
        "mem-target",
        "always run migrations only after approval",
        "always run migrations before deploy",
      ),
    ]);

    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => {
      screen.getByRole("button", { name: /Review \(1\)/ }).click();
    });

    const panel = await screen.findByTestId("proposal-panel");
    // Both sides of the change, so the reviewer judges the diff rather than the
    // proposed text in isolation.
    expect(within(panel).getByText("always run migrations before deploy")).toBeInTheDocument();
    expect(within(panel).getByText("always run migrations only after approval")).toBeInTheDocument();
    expect(within(panel).getByText("mem-target")).toBeInTheDocument();
    // The consequence of each action, stated rather than assumed known.
    expect(
      within(panel).getByText("the target is superseded by this memory"),
    ).toBeInTheDocument();
    expect(
      within(panel).getByText("this proposal is deleted; the target never changed"),
    ).toBeInTheDocument();
    expect(within(panel).getByText(/This is not a duplicate/)).toBeInTheDocument();
  });

  it("does not show a proposal panel for an ordinary draft", async () => {
    mockInbox([pendingMemory("mem-plain", "an ordinary draft")]);

    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => {
      screen.getByRole("button", { name: /Review \(1\)/ }).click();
    });

    expect(await screen.findByText("an ordinary draft")).toBeInTheDocument();
    expect(screen.queryByTestId("proposal-panel")).not.toBeInTheDocument();
  });

  it("warns when the proposal target no longer exists", async () => {
    // Built inline rather than by mutating `proposalMemory`'s result: its
    // `target_content` is inferred as `string`, and widening the helper's return
    // type just for one case would hide real type errors elsewhere.
    const gone = {
      ...pendingMemory("mem-prop", "new wording"),
      proposes_supersede_of: "mem-gone",
      proposal: {
        target_id: "mem-gone",
        target_content: null as string | null,
        target_instruction: null as string | null,
        target_still_live: false,
        on_approve: "the target is superseded by this memory",
        on_reject: "this proposal is deleted; the target never changed",
      },
    };
    mockInbox([gone]);

    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await act(async () => {
      screen.getByRole("button", { name: /Review \(1\)/ }).click();
    });

    const panel = await screen.findByTestId("proposal-panel");
    expect(within(panel).getByText(/no longer exists/)).toBeInTheDocument();
    // The diff is not rendered against a target that is gone.
    expect(within(panel).queryByText("old wording")).not.toBeInTheDocument();
  });
});

describe("App — search time filters", () => {
  function mockSearchResponse(results: unknown[] = []) {
    fetchMock.mockImplementation((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/health")) return Promise.resolve(new Response("ok", { status: 200 }));
      if (url.endsWith("/api/search")) {
        return Promise.resolve(jsonResponse({ ok: true, data: results }));
      }
      if (url.includes("/api/inbox")) {
        return Promise.resolve(jsonResponse({ ok: true, data: { memories: [], total: 0 } }));
      }
      if (url.includes("/api/memories")) {
        return Promise.resolve(jsonResponse({ ok: true, data: [] }));
      }
      if (url.includes("/api/stats")) {
        return Promise.resolve(jsonResponse({ ok: true, data: emptyStats }));
      }
      return Promise.resolve(jsonResponse({ ok: true, data: undefined }));
    });
  }

  function searchBody() {
    const call = fetchMock.mock.calls.find(([input]) => String(input).endsWith("/api/search"));
    expect(call, "expected a /api/search call").toBeTruthy();
    return JSON.parse((call![1] as RequestInit).body as string);
  }

  beforeEach(() => {
    localStorage.removeItem("memvault.locale");
    __resetI18n();
  });

  it("keeps the time filters collapsed until asked for", async () => {
    mockSearchResponse();
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await user.click(screen.getByRole("button", { name: "Search" }));

    // Three extra always-visible inputs would crowd the one field nearly every
    // search uses, so they start hidden.
    expect(screen.queryByTestId("time-filters")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /Time filters/ }));
    expect(await screen.findByTestId("time-filters")).toBeInTheDocument();
  });

  it("omits the time axes from the request when they are empty", async () => {
    mockSearchResponse();
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.type(screen.getByPlaceholderText("Search memories..."), "docker");
    await user.click(screen.getByRole("button", { name: "Run search" }));

    const body = searchBody();
    expect(body.query).toBe("docker");
    // Absent, not null and not "": an empty string would be a 400 on the backend.
    expect(body).not.toHaveProperty("as_of");
    expect(body).not.toHaveProperty("occurred_from");
    expect(body).not.toHaveProperty("occurred_to");
  });

  it("converts the local datetime inputs to UTC RFC3339", async () => {
    mockSearchResponse();
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(screen.getByRole("button", { name: /Time filters/ }));
    await user.type(screen.getByPlaceholderText("Search memories..."), "docker");

    // A fixed UTC instant, so the assertion does not depend on the runner's zone.
    await user.type(screen.getByTestId("search-as-of"), "2026-08-01T00:00");
    const sent = localToRfc3339ForTest("2026-08-01T00:00");
    await user.click(screen.getByRole("button", { name: "Run search" }));

    const body = searchBody();
    expect(body.as_of).toBe(sent);
    expect(body.as_of).toMatch(/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/);
  });

  it("flags an active filter while the panel is collapsed", async () => {
    mockSearchResponse();
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(screen.getByRole("button", { name: /Time filters/ }));
    await user.type(screen.getByTestId("search-as-of"), "2026-08-01T00:00");
    await user.click(screen.getByRole("button", { name: /Time filters/ }));

    // Without this a collapsed-but-active filter would silently change every
    // subsequent search with no visible indication.
    expect(await screen.findByText("(active)")).toBeInTheDocument();
  });

  it("renders as_of provenance on a time-travelled result", async () => {
    mockSearchResponse([
      {
        memory: { ...pendingMemory("mem-1", "the staging db is postgres 14"), human_reviewed: true },
        score: 0.8,
        hit_sources: ["hist-kw#1"],
        as_of_source: {
          source: "history",
          history_id: 3,
          replaced_at: "2026-08-02T00:00:00Z",
        },
      },
    ]);
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(/No memories stored yet/);
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.type(screen.getByPlaceholderText("Search memories..."), "postgres");
    await user.click(screen.getByRole("button", { name: "Run search" }));

    // The reconstructed state must not be readable as the current one.
    const provenance = await screen.findByTestId("as-of-source");
    expect(provenance.textContent).toContain("snapshot #3");
    expect(provenance.textContent).toContain("reconstructed");
  });
});

/** Mirror of App's `localToRfc3339`, so the assertion checks the conversion
 * rather than hard-coding an offset that depends on the runner's timezone. */
function localToRfc3339ForTest(v: string): string {
  return new Date(v).toISOString();
}

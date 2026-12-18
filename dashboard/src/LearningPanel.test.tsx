import { afterEach, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import LearningPanel from "./LearningPanel";

const empty = { deliveries: 0, verified: 0, failed: 0, coverage: null, pass_rate: null };
const row = {
  id: "current", namespace: "project:studio", status: "active", rule: "Run checks",
  scope: { environment: "ci", task: "build", required: ["changed"], exceptions: ["draft"] },
  review_signals: ["review_repeated_test_failure"], verification: "Inspect output",
  stats: { reports: 0, useful: 0, harmful: 0, evidence_previous_7d: empty, evidence_7d: empty,
    evidence_30d: { deliveries: 4, verified: 2, failed: 2, coverage: 0.5, pass_rate: 0 } },
};
const response = (data: unknown) => new Response(JSON.stringify({ ok: true, data }));

afterEach(() => { vi.unstubAllGlobals(); vi.restoreAllMocks(); });

it("filters by trigger and warning and distinguishes zero from no observations", async () => {
  const user = userEvent.setup();
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(response([row, { ...row, id: "other", rule: "Other", scope: null, review_signals: [] }])));
  render(<LearningPanel onChange={vi.fn()} />);
  await screen.findByText("Other");
  await user.type(screen.getByRole("searchbox"), "draft");
  expect(screen.queryByText("Other")).toBeNull();
  await user.clear(screen.getByRole("searchbox"));
  await user.click(screen.getByRole("button", { name: /Review signals/ }));
  expect(screen.queryByText("Other")).toBeNull();
  expect(screen.getByText(/Same test failure/)).toBeVisible();
  expect(screen.getByText("0%")).toBeVisible();
  expect(screen.getAllByText("—")).toHaveLength(4);
});

it("compares related versions and only submits the reviewed snapshot for a pending revision", async () => {
  const user = userEvent.setup();
  const candidate = { ...row, revision_preview: "Validate first\nRun checks", suggestions: [{ kind: "conflict", peer_id: "peer" }] };
  const peer = { ...row, id: "peer", rule: "Opposite requirement" };
  const draft = { ...row, id: "draft", status: "pending", rule: candidate.revision_preview, proposes_supersede_of: row.id };
  const fetch = vi.fn().mockResolvedValueOnce(response([candidate, peer])).mockResolvedValueOnce(response({ proposal_id: "draft" }))
    .mockResolvedValueOnce(response([row, peer, draft]));
  vi.stubGlobal("fetch", fetch);
  vi.spyOn(window, "confirm").mockReturnValue(true);
  render(<LearningPanel onChange={vi.fn()} />);
  await user.click(await screen.findByRole("button", { name: /Suggestions 1/ }));
  await user.click(screen.getByText(/View related version/));
  expect(screen.getByText(peer.rule)).toBeVisible();
  await user.click(screen.getByText("Submit for review"));
  await screen.findByText("Approve");
  expect(fetch.mock.calls[1][0]).toContain("/api/learned-actions/current/propose-revision");
  expect(JSON.parse(fetch.mock.calls[1][1].body)).toEqual({ snapshot: row.rule });
  expect(fetch).toHaveBeenCalledTimes(3);
  expect(screen.queryByText("Submit for review")).toBeNull();
});

it("confirms writes and reloads the authoritative pause state", async () => {
  const user = userEvent.setup();
  const fetch = vi.fn().mockResolvedValueOnce(response([row])).mockResolvedValueOnce(response({})).mockResolvedValueOnce(response([{ ...row, status: "paused" }]));
  vi.stubGlobal("fetch", fetch);
  vi.spyOn(window, "confirm").mockReturnValueOnce(false).mockReturnValueOnce(true);
  const changed = vi.fn();
  render(<LearningPanel onChange={changed} />);
  await user.click(await screen.findByText("Pause"));
  expect(fetch).toHaveBeenCalledTimes(1);
  await user.click(screen.getByText("Pause"));
  await screen.findByText("Resume");
  expect(fetch.mock.calls[1][0]).toContain("/api/learned-actions/current/pause");
  expect(JSON.parse(fetch.mock.calls[1][1].body)).toEqual({ paused: true });
  expect(changed).toHaveBeenCalledOnce();
});

it("shows endpoint and difficulty comparisons without offering historical rollbacks", async () => {
  const user = userEvent.setup();
  const before = { deliveries: 5, verified: 5, failed: 2, coverage: 1, pass_rate: 0.6 };
  const after = { ...before, failed: 0, pass_rate: 1 };
  const first = { previous_id: "first", replacement_id: "middle", approved_at: "2026-11-01T00:00:00Z",
    outcome: "improved", delta_pp: 40, before, after, by_difficulty: [] };
  const latest = { ...first, previous_id: "middle", replacement_id: row.id, approved_at: "2026-12-01T00:00:00Z",
    outcome: "stable", delta_pp: -10, by_difficulty: [{ level: "hard", before, after, delta_pp: 40 }] };
  const rows = [{ ...row, assessment: latest, revision_history: [first], baseline_delta_pp: 10 },
    { ...row, id: "middle", rule: "Second", status: "superseded", superseded_by: row.id },
    { ...row, id: "first", rule: "Original", status: "superseded", superseded_by: "middle" }];
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(response(rows)));
  render(<LearningPanel onChange={vi.fn()} />);
  await user.click(await screen.findByText(/Version history · 2 verified edits/));
  expect(screen.getByText("+10.0 pp")).toBeVisible();
  expect(screen.getByText(/Hard · 60% → 100%/)).toBeVisible();
  expect(screen.getByText("Insufficient matched difficulty data")).toBeVisible();
  expect(screen.getAllByText("Restore previous version")).toHaveLength(1);
});

it("shows retries and missing task IDs without inventing bounds", async () => {
  const w = { matched: 5, verified: 5, unrated: 0, metrics: {} };
  const task_summary = { tasks: 3, first_known: 2, first_passed: 1, closed: 0, succeeded: 0, retries: 2, timed_retries: 1, retry_ms: 120 };
  const reliability = { before: w, after: { ...w, task_summary }, task_retries: 3, unidentified: 2, advice: "observe", reason: "task_retries",
    adjusted: { delta_pp: 40, low_pp: null, high_pp: null }, follow_status: "pause_interrupted" };
  const assessment = { previous_id: "old", replacement_id: row.id, approved_at: "2026-12-01T00:00:00Z",
    outcome: "improved", delta_pp: 40, reliability };
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(response([{ ...row, assessment }])));
  render(<LearningPanel onChange={vi.fn()} />);
  await userEvent.click(await screen.findByText(/Version history/));
  expect(screen.getByText(/3 repeat runs, 2 without task IDs/)).toBeVisible();
  expect(screen.getByText(/First check passed: 50% \(1\/2\).*closed tasks: —.*120 ms \(1\/2 timed\)/)).toBeVisible();
  expect(screen.getByText(/Interrupted by a pause/)).toBeVisible();
  expect(screen.queryByText(/95% bounds/)).toBeNull();
});

it("keeps an uncertain mix reversal out of rollback suggestions", async () => {
  const sample = { matched: 9, verified: 10, unrated: 1, metrics: { timed: 8, mean_ms: 250, fingerprinted: 3, repeats: 2 } };
  const reliability = { before: sample, after: sample, adjusted: { delta_pp: 11, low_pp: -31, high_pp: 53 },
    advice: "observe", reason: "uncertain", follow_status: "pending", reversed: true };
  const assessment = { previous_id: "old", replacement_id: row.id, outcome: "regressed", delta_pp: -45, approved_at: "2026-12-01T00:00:00Z", reliability };
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(response([{ ...row, assessment }])));
  render(<LearningPanel onChange={vi.fn()} />);
  expect(await screen.findByText(/Observe · No clear sustained change/)).toBeVisible();
  expect(screen.queryByText(/Review rollback/)).toBeNull();
  expect(screen.getByRole("button", { name: /Suggestions 0/ })).toBeVisible();
  await userEvent.click(screen.getByText(/Version history/));
  expect(screen.getByText(/opposite directions/)).toBeVisible();
  expect(screen.getByText(/95% bounds/)).toHaveTextContent("+11.0 pp");
  expect(screen.getAllByText(/Mean 250 ms.*Repeats 2\/3/)).toHaveLength(2);
});

it("does not infer rollback authority from an ordinary supersede link", async () => {
  const retired = { ...row, id: "old", status: "superseded", superseded_by: row.id, rule: "Original" };
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(response([row, retired])));
  render(<LearningPanel onChange={vi.fn()} />);
  await screen.findByText("Previous version: Original");
  expect(screen.queryByText("Restore previous version")).toBeNull();
  expect(screen.getByRole("button", { name: /Revision outcomes 0/ })).toBeVisible();
});

it("shows the predecessor and disables stale writes until an error is refreshed", async () => {
  const user = userEvent.setup();
  const assessment = { previous_id: "old", approved_at: "2026-12-01T00:00:00Z", observation_end: "2026-12-08T00:00:00Z",
    outcome: "regressed", delta_pp: -20, before: { deliveries: 5, verified: 5, failed: 0, coverage: 1, pass_rate: 1 },
    after: { deliveries: 5, verified: 5, failed: 1, coverage: 1, pass_rate: 0.8 } };
  const fetch = vi.fn().mockResolvedValueOnce(response([{ ...row, assessment }, { ...row, id: "old", status: "superseded", superseded_by: row.id, rule: "Before" }]))
    .mockRejectedValueOnce(new Error("Changed since approval")).mockResolvedValueOnce(response([]));
  vi.stubGlobal("fetch", fetch);
  vi.spyOn(window, "confirm").mockReturnValue(true);
  render(<LearningPanel onChange={vi.fn()} />);
  await screen.findByText("Previous version: Before");
  await user.click(screen.getByRole("button", { name: /Revision outcomes 1/ }));
  expect(screen.getByText(/Review rollback/)).toHaveTextContent("-20.0 pp");
  expect(screen.getByText("7d before")).toBeVisible();
  expect(screen.getByText("80%")).toBeVisible();
  expect(fetch).toHaveBeenCalledTimes(1);
  await user.click(screen.getByText("Restore previous version"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Changed since approval");
  expect(fetch.mock.calls[1][0]).toContain("/api/memories/current/revert-approval");
  expect(screen.getByText("Pause")).toBeDisabled();
  await user.click(screen.getByText("Refresh"));
  await screen.findByText("No learned actions yet");
});

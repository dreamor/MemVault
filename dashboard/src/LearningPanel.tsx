import { useEffect, useRef, useState } from "react";
import { approveMemory, listLearnedActions, pauseAction, proposeActionRevision, rejectPendingMemory, revertAction } from "./api";
import type { ActionOverview, EvidenceWindow, RevisionAssessment } from "./api";
import { useI18n } from "./i18n";
import "./LearningPanel.css";

const percent = (n: number | null) => n === null ? "—" : `${Math.round(n * 1000) / 10}%`;

const signed = (value: number) => `${value > 0 ? "+" : ""}${value.toFixed(1)}`;

function Confidence({ data }: { data: NonNullable<RevisionAssessment["reliability"]> }) {
  const { t } = useI18n();
  function estimate(value: typeof data.adjusted) {
    if (!value) return null;
    if (value.low_pp == null || value.high_pp == null) return t("learning.points", { delta: signed(value.delta_pp) });
    return t("learning.interval", { delta: signed(value.delta_pp), low: signed(value.low_pp), high: signed(value.high_pp) });
  }
  function window(label: string, w: typeof data.before) {
    const m = w.metrics;
    return <p>{t(`learning.${label}`)} · {t("learning.matched", { matched: w.matched, total: w.verified, missing: w.unrated })}
      {m.timed > 0 && ` · ${t("learning.duration", { mean: m.mean_ms == null ? "—" : Math.round(m.mean_ms), n: m.timed })}`}
      {m.fingerprinted > 0 && ` · ${t("learning.repeats", { repeats: m.repeats, n: m.fingerprinted })}`}
      {w.task_summary && w.task_summary.tasks > 0 && <><br />{taskOutcomes(w.task_summary)}</>}</p>;
  }
  function taskOutcomes(s: NonNullable<typeof data.before.task_summary>) {
    const rate = (passed: number, known: number) => known ? `${percent(passed / known)} (${passed}/${known})` : "—";
    return <>{t("learning.window_tasks", { n: s.tasks, first: rate(s.first_passed, s.first_known), final: rate(s.succeeded, s.closed) })}
      {s.retries > 0 && ` · ${t("learning.retry_cost", { ms: s.timed_retries ? s.retry_ms : "—", timed: s.timed_retries, total: s.retries })}`}</>;
  }
  return <div className="revision-confidence">
    <p><b>{t("learning.adjusted")}</b> · {estimate(data.adjusted) ?? t("learning.mix_gap")}</p>
    {data.reversed && <p>{t("learning.reversed")}</p>}
    {!!(data.task_retries || data.unidentified) && <p>{t("learning.task_counts", { retries: data.task_retries ?? 0, missing: data.unidentified ?? 0 })}</p>}
    <p><b>{t("learning.follow")}</b> · {estimate(data.sustained) ?? t(`learning.follow_${data.follow_status}`)}</p>
    {window("before", data.before)}{window("after", data.after)}
    {data.follow_up && data.follow_up.verified > 0 && window("follow", data.follow_up)}
  </div>;
}

function RevisionHistory({ row, byId }: { row: ActionOverview; byId: Map<string, ActionOverview> }) {
  const { t, locale } = useI18n();
  if (!row.assessment) return null;
  const steps = [row.assessment, ...row.revision_history ?? []];
  const points = (delta: number) => t("learning.points", { delta: signed(delta) });
  function comparison(a: EvidenceWindow, b: EvidenceWindow) {
    return `${percent(a.pass_rate)} → ${percent(b.pass_rate)} · ${t("learning.samples", { before: a.verified, after: b.verified })}`;
  }
  function step(item: RevisionAssessment) {
    const previous = byId.get(item.previous_id);
    const current = byId.get(item.replacement_id);
    return <li key={item.previous_id}>
      <time dateTime={item.approved_at}>{new Date(item.approved_at).toLocaleString(locale)}</time>
      <strong data-trend={item.outcome}>{item.delta_pp == null
        ? t(`learning.${item.outcome}`, { date: new Date(item.observation_end).toLocaleString(locale) })
        : `${t("learning.raw")} · ${points(item.delta_pp)}`}</strong>
      {item.before && item.after && <p>{comparison(item.before, item.after)}</p>}
      {item.reliability && <Confidence data={item.reliability} />}
      {!!item.by_difficulty?.length && <p>{t("learning.strata")}</p>}
      {item.by_difficulty?.map(group => <p key={group.level}>{t(`learning.${group.level}`)} · {comparison(group.before, group.after)} · {points(group.delta_pp)}</p>)}
      {item.delta_pp != null && !item.by_difficulty?.length && <p>{t("learning.unmatched")}</p>}
      {previous && current && <details>
        <summary>{previous.id.slice(0, 12)} → {current.id.slice(0, 12)}</summary>
        <p>{previous.rule}</p><p>→ {current.rule}</p>
      </details>}
    </li>;
  }
  return <details className="revision-history">
    <summary>{t("learning.lineage")} · {steps.length === 1 ? t("learning.step") : t("learning.steps", { count: steps.length })}</summary>
    {row.baseline_delta_pp != null && <p>{t("learning.baseline")} · <b>{points(row.baseline_delta_pp)}</b></p>}
    <ol>{steps.map(step)}</ol>
  </details>;
}

export default function LearningPanel({ onChange }: { onChange: () => void }) {
  const { t } = useI18n();
  const [rows, setRows] = useState<ActionOverview[]>([]);
  const [filter, setFilter] = useState("all");
  const [query, setQuery] = useState("");
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState("");
  const sequence = useRef(0);

  async function refresh(write?: () => Promise<unknown>) {
    const request = ++sequence.current;
    setBusy(true);
    setError("");
    try {
      if (write) {
        await write();
        onChange();
      }
      const next = await listLearnedActions();
      if (sequence.current === request) setRows(next);
    } catch (e) {
      if (sequence.current === request) setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (sequence.current === request) setBusy(false);
    }
  }
  useEffect(() => {
    void refresh();
    return () => { sequence.current++; };
  }, []);

  const byId = new Map(rows.map(row => [row.id, row]));
  const prior = new Map(rows.flatMap(row => row.superseded_by ? [[row.superseded_by, row] as const] : []));
  const matches = (row: ActionOverview, key: string) => {
    if (key === "assessment") return !!row.assessment;
    if (key === "evolution") {
      const advice = row.assessment?.reliability?.advice;
      return !!row.suggestions?.length || !!row.revision_preview || (advice
        ? advice === "revise" || advice === "review_rollback" : row.assessment?.outcome === "regressed");
    }
    return key === "all" || (key === "alert" ? row.review_signals.length > 0 : row.status === key);
  };
  async function submitRevision(row: ActionOverview) {
    await proposeActionRevision(row.id, row.rule);
    setQuery("");
    setFilter("pending");
  }
  const visible = rows.filter(row => matches(row, filter) && [row.namespace, row.rule, row.scope?.environment, row.scope?.task,
    ...row.scope?.required ?? [], ...row.scope?.exceptions ?? []].join(" ").toLowerCase().includes(query.trim().toLowerCase()));
  const filters = new Set(["all", "pending", "active", "alert", "evolution", "assessment", ...rows.map(row => row.status), filter]);

  return <section className="learning" aria-busy={busy}>
    <div className="learning-tools">
      <h2>{t("learning.title")}</h2>
      <input type="search" placeholder={t("learning.search")} aria-label={t("learning.search")} value={query} onChange={e => setQuery(e.target.value)} />
      <button className="action-button" disabled={busy} onClick={() => refresh()}>{t("learning.refresh")}</button>
    </div>
    <div className="learning-filters">
      {[...filters].map(key => <button key={key} aria-pressed={filter === key} onClick={() => setFilter(key)}>
        {t(`learning.${key}`)} <b>{rows.filter(row => matches(row, key)).length}</b>
      </button>)}
    </div>
    {error && <p role="alert">{error}</p>}
    {busy && <p role="status">{t("history.loading")}</p>}
    {!busy && !error && !visible.length && <p className="empty">{t(rows.length ? "learning.noMatch" : "learning.empty")}</p>}
    {visible.map(row => {
      const { id, status, stats, scope, result_check: check } = row;
      const assessment = row.assessment;
      const previousId = row.proposes_supersede_of ?? assessment?.previous_id;
      const old = previousId ? byId.get(previousId) : prior.get(id);
      const windows: [string, EvidenceWindow][] = [["month", stats.evidence_30d], ["week", stats.evidence_7d], ["previous", stats.evidence_previous_7d]];
      if (assessment?.before && assessment.after) {
        windows.push(["before", assessment.before], [assessment.outcome === "observing" ? "partial" : "after", assessment.after]);
      }
      function action(label: string, write: () => Promise<unknown>, style = "action-button", preview = row.rule) {
        return <button disabled={busy || !!error} className={style} onClick={() => {
          if (window.confirm(`${t("learning.confirm", { action: label })}\n${row.namespace}\n${preview}${old ? `\n${t("learning.prior")}: ${old.rule}` : ""}`)) void refresh(write);
        }}>{label}</button>;
      }
      return <article key={id}>
        <div>
          <div className="learning-meta"><strong data-status={status}>{t(`learning.${status}`)}</strong> {row.namespace} {scope && ` / ${scope.environment} / ${scope.task}`}</div>
          <h3>{row.rule}</h3>
          {scope && <code>{[...scope.required.map(k => `${k}=true`), ...scope.exceptions.map(k => `${k}=false`)].join(" · ")}</code>}
          {row.review_signals.map(signal => <p className="learning-warning" key={signal}>{t(`learning.${signal}`)}</p>)}
          <details><summary>{check ? `${check.fact} = ${check.expected}` : row.evidence_kind || t("learning.verified")} · {id.slice(0, 8)}</summary>
            <p>{row.verification}</p><code>{id}</code>
          </details>
          {row.suggestions?.map(({ kind, peer_id }) => {
            const peer = peer_id && byId.get(peer_id);
            return <div key={kind} className="learning-suggestion" data-kind={kind}>
              <strong>{t(`learning.${kind}`)}</strong>
              {peer && <details>
                <summary>{t("learning.compare")} · {peer.namespace} · {peer.id.slice(0, 12)}</summary>
                <p>{peer.rule}</p>
                <p>{t("learning.feedback", { total: peer.stats.reports, useful: peer.stats.useful, harmful: peer.stats.harmful })}</p>
                <code>{peer.id}</code>
              </details>}
            </div>;
          })}
          {row.revision_preview && <div className="learning-suggestion">
            <strong>{t("learning.preview")}</strong>
            <p>{row.revision_preview}</p>
            {action(t("learning.propose"), () => submitRevision(row), "action-button", row.revision_preview)}
          </div>}
          {old && <p>{t("learning.prior")}: {old.rule}</p>}
          <div className="learning-buttons">
            {status === "pending" && (!row.proposes_supersede_of || (old && !old.superseded_by)) && action(t("review.approve"), () => approveMemory(id), "approve")}
            {status === "pending" && action(t("review.reject"), () => rejectPendingMemory(id), "reject")}
            {(status === "active" || status === "downranked") && action(t("learning.pause"), () => pauseAction(id, true))}
            {status === "paused" && action(t("learning.resume"), () => pauseAction(id, false))}
            {assessment && old && !row.superseded_by && action(t("learning.revert"), () => revertAction(id))}
          </div>
        </div>
        <div>
          {assessment && <div className="learning-suggestion" data-kind={assessment.reliability?.advice ?? assessment.outcome}>
            {assessment.reliability ? <>
              <strong>{t(`learning.${assessment.reliability.advice}`)} · {t(`learning.${assessment.reliability.reason}`)}</strong>
              <p>{t("learning.raw")} · {t("learning.points", { delta: signed(assessment.delta_pp ?? 0) })}</p>
            </> : <strong>{t(`learning.${assessment.outcome}`, { date: new Date(assessment.observation_end).toLocaleString() })}
              {assessment.delta_pp !== null && ` · ${t("learning.points", { delta: signed(assessment.delta_pp) })}`}
            </strong>}
            <time dateTime={assessment.approved_at}>{t("learning.approvedAt", { date: new Date(assessment.approved_at).toLocaleString() })}</time>
          </div>}
          <table><thead><tr>{["period", "deliveries", "verified", "failed", "coverage", "rate"].map(key => <th key={key}>{t(`learning.${key}`)}</th>)}</tr></thead>
            <tbody>{windows.map(([key, w]) => <tr key={key}><th>{t(`learning.${key}`)}</th><td>{w.deliveries}</td><td>{w.verified}</td><td>{w.failed}</td><td>{percent(w.coverage)}</td><td>{percent(w.pass_rate)}</td></tr>)}</tbody>
          </table>
          {assessment && <RevisionHistory row={row} byId={byId} />}
          <p>{t("learning.feedback", { total: stats.reports, useful: stats.useful, harmful: stats.harmful })}</p>
        </div>
      </article>;
    })}
  </section>;
}

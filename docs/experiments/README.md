# MemVault Hypothesis Verification

> 📊 **Looking for the public-benchmark harnesses?** H1–H7 below validate
> MemVault's own design hypotheses on hand-written scenarios. Two third-party
> benchmarks are at the end of this file: [BEAM](#external-benchmark-harness-beam-instructionpreference-adherence)
> for instruction/preference adherence and [MemoryAgentBench](#memoryagentbench-conflict-resolution)
> for factual conflict resolution. `../DESIGN.md` §2.6 records why LoCoMo-first
> was rejected.

> ⚠️ **Historical verification (2026-08-11)**: This directory holds MemVault's early verification experiments for the four core design hypotheses (H1–H4) in `../DESIGN.md` Appendix C; all conclusions were CONFIRMED and archived. Kept as historical evidence for the design decisions — scripts are retained for reproducibility; re-run them as described below to re-verify. Full results in `REPORT.md`.
>
> **H5 (2026-08-26, CONFIRMED ✓)**: Phase A acceptance hypothesis of the three-memory-type evolution (see `../DESIGN.md` §14) — "lesson injection reduces the repeat-failure rate on similar tasks". Measured with local open-source models: knowledge conveyance 0% → 90% (+90%). Design and results in the H5 section of `REPORT.md`.
>
> **H7 (2026-08-27, CONFIRMED ✓)**: Phase B procedural-memory acceptance — "skill injection improves first-attempt success" + "trigger mis-fire rate < 5%". Measured against a real `memvault-mcp` server: specific-step conveyance 0% → 78% (+78%), zero mis-injections across 40 requests over 20 unique unrelated contexts. See the H7 section of `REPORT.md` (including a quota defect exposed and fixed by the experiment).
>
> **H6 (2026-08-27, CONFIRMED ✓ ×3)**: Phase C semantic-memory acceptance — knowledge conveyance 0%→100%, cross-session consistency 100%, supersede correction propagation 100%. See the H6 section of `REPORT.md`.
>
> **MH answer arbitration (2026-11-20 → 2026-11-24, exploratory positive)**: with the complete support chain held fixed, an explicit per-slot latest-value/branch-traversal answer prompt beat the current MAB prompt on 6/6 confirmed chains in two independent executions and on 15/15 held-out two-hop cases (45/45 vs 9/45 answers); a +40-distractor long-context stress also held at 45/45 vs 4/45. This is answer-selection evidence, not a retrieval gain or a MemoryAgentBench score. See [MH-ANSWER-ARBITRATION.md](MH-ANSWER-ARBITRATION.md).
>
> **SH latest-slot arbitration (2026-11-24, exploratory positive)**: a deterministic selector found 73/100 SH questions whose official gold was the newest serial in one delivered subject/relation slot with an older competitor. In 438 fixed-context generations the slot prompt answered 219/219 (73/73 case majorities, 73/73 repeat-consistent) versus 88/219 (30/73) for the current prompt; all 131 wrong current-prompt answers were exactly the older same-slot value, with 43 improvements and 0 regressions. A separate 32k corpus-scale replication selected 62/100 and reproduced the effect (186/186 vs 89/186; 31 improvements, 0 regressions; all 97 wrong answers were the older same-slot value). This is answer-selection evidence, not an SH benchmark or retrieval score. See [SH-LATEST-SLOT.md](SH-LATEST-SLOT.md).

> **Judge prompt v5 (2026-11-24, opt-in accepted)**: two narrow scope rules — a broader suite that merely includes a named flow does not perform that flow; a named subset/synonym of the same entity counts when result and ordering are preserved. On three human-confirmed 18-case held-out batches v5 introduced no new FP/FN, removed one FP and two repeat instabilities, and scored 17/17 decisive on the untouched acceptance batch. A fourth frozen batch produced identical v4/v5 verdicts (16/16 decisive after correcting one accepted provisional label), so v5 is a non-regression on unseen plans. The default judge prompt remains v4; production promotion still requires a clean blind-labelled batch or a shadow run. See [JUDGE-PROMPT-V5.md](JUDGE-PROMPT-V5.md).

> **Runtime regression (2026-08-28)**: Injection / outcome-loop / audit-trail plumbing regression — drives a real `memvault-mcp --transport http` subprocess + throwaway store (skill injection / mis-injection 0/20 / outcome loop / skipped audit trail / model auto-detection) 6/6 PASS; also includes the 2026-08-28 deepseek-v4-flash cross-validation. Script `verify_ollama_runtime.py`, results in the "Runtime regression" section of `REPORT.md`.


## Status at a glance

This directory mixes historical evidence and live harnesses. The status is
stated here so a file being present is never mistaken for a result.

| Area | Status | What is actually shipped |
|------|--------|--------------------------|
| H1–H4 | **Historical** | Archived 2026-08-11 verification on five samples; the same local model acted as agent and judge. Kept for reproducibility, not presented as a public benchmark score. |
| H5, H6, H7 | **Historical acceptance** | Local-model acceptance tests, with H6/H7 driving a real `memvault-mcp` subprocess. Scripts and results are retained in `REPORT.md`; these are internal hypotheses, not cross-system benchmark numbers. |
| Runtime regression | **Archived regression evidence** | `verify_ollama_runtime.py` exercises injection, the outcome loop, and the audit trail against a throwaway server/store. Useful as a regression check. |
| BEAM adherence | **Phase 1 evidence fixes; historical scores only** | `beam_adherence.py` retains complete probes and sanitized request/judge traces, validates paired grades, and regrades both arms with identical probe information. Historical label scores: 100K 31.3% → 88.8% (n=80); 500K 65.0% → 87.5% (n=40). Historical stability used incomplete regrade information and is not a valid same-rubric comparison. No new model run or score gain is claimed. |
| Answer arbitration (MH/SH) | **Exploratory positive, fixed-context only** | `answer_arbitration.py` changes only the answer prompt against a frozen delivered context. MH: 45/45 vs 9/45 held-out two-hop answers, 45/45 vs 4/45 under +40 distractors. SH latest-slot: 219/219 vs 88/219 on 6k and 186/186 vs 89/186 on 32k, 43 and 31 improvements respectively, 0 regressions. Not retrieval gains and not MAB scores; see the two reports. |
| MemoryAgentBench | **Historical raw scores; Phase 3 connection offline-tested** | `memory_agent_bench.py` preserves the raw keyword baseline and adds explicit authenticated asserted-preserve / resolved ingestion. SH 6K historical raw: 53% vs 4% control (n=100). MH 32K historical raw keyword: **negative** — 18% gold coverage at top-20, 5% vs 1%. No fresh resolved-model score or live API integration verdict is claimed. |
| Memory-review increment | **Human pilot complete; B production context implemented; targeted retest pending** | `memory_review_increment.py` is an offline A0/A1/B/C1/C2 comparison: current extractor baseline, user-prose-only, correction windows, execution/verification windows, and existing-memory context. It measures incremental valuable memories, false/overgeneralized memories and review burden, separating raw `valuable` from `safe_unique_new_valuable` so duplicates and already-documented claims do not count as gains. `reground` rechecks candidate quotes against source turns; `memory_review_attribution.py` triages unquoted A0 candidates; `memory_review_session_prep.py` imports/redacts rollouts; `memory_review_sources.py` collects A0/C2 sources. No DB write, Stop hook, REST/MCP/UI or cross-session aggregation. The 30-session human pilot found B added 6–8 safe unique claims (minimum 3) and clearly beat C1/C2, so the chosen direction is to improve correction-adjacent context in the existing extractor, not add a review phase. The production LLM path now adds correction-adjacent assistant prose as explicitly labeled non-evidence context, excludes sensitive or unrelated assistant turns, and preserves correction windows when trimming. B still failed the frozen scope (0.90 vs ≥0.95) and overgeneralization (0.10 vs ≤0.05) gates because four candidates copied the import bucket into `project`. The importer now stamps `project` from rollout `cwd` metadata, separate from `import_label`; a read-only replay repaired all four to the real project. Extraction now also drops scheduler automation envelopes and applies a bounded source-known precheck before Inbox drafts, while the existing delta-write gate still skips duplicate claims. Precision/burden remain borderline because three B rows and seven `source_known` fields are unlabelled, so a targeted retest is still required. The committed fixture is synthetic. |

Automated experiments to validate the core design assumptions in `../DESIGN.md` Appendix C (H1–H4) and the episodic/procedural/semantic-memory acceptance hypotheses from `../DESIGN.md` §14 (H5, H7, H6).

`CONFIRMED` is the scripts' internal smoke-acceptance threshold, not a statistical
significance test or proof that a deployment/migration actually succeeded. Zero
misfires in a small sample is not a zero population error rate.

H5/H7 secondary judges now use strict quote-to-numbered-step validation and atomic
precautions. All atomic conditions must have grounded positives to pass; a valid
negative fails, while malformed, truncated or ungrounded responses remain unknown.
Both plans, raw judge responses, completion metadata, per-condition results and
valid/unknown denominators are retained. A length-truncated judge call is retried
once with a larger budget; both attempts are kept, and a second truncation remains
unknown rather than being parsed. No usable verdicts means a null rate, not
0%. H7 verification is reported separately, never as executed-task evidence.
Grounding checks real text, not semantic truth: a held-out calibration is still
needed. Historical scores are not regenerated by this change; atomic judging also
changes call counts relative to the historical cost estimates below.

H6 normalizes Unicode time-range spelling only, preserving raw and normalized
match evidence; different start/end hours do not become a match. The correction
primary remains new-stem conveyance. Mentioning the old range while explaining its
replacement is a diagnostic, not a newly introduced headline failure.

## Native task bench and frozen fixtures

Rust `memvault-cli bench` now has explicit production/diagnostic review modes,
read-only injection previews, target selection/delivery evidence, complete native
model-pair validation and hash-only lesson origin metadata. It is distinct from
the Python H5/H7 protocol. See [Native task benchmark protocol v2](TASK-BENCH-PROTOCOL.md)
for semantics, compatibility and isolated fixtures.

```bash
# Synthetic fixture only: no user vault, model provider or evaluation history.
memvault-cli bench --fixture docs/experiments/fixtures/task_bench_v1.json \
  --agent-id fixture --compare-modes --json
```

This file is a reproducible synthetic template, not a representative production
workload or a fresh model score. No judge means task success remains unmeasured.

## H5/H7 generation-evidence protocol (schema v2)

The current H5/H7 headline is the unchanged pre-registered any-stem check over
**paired, complete generations**. Both arms must return nonempty text with an
explicit final `finish_reason=stop`. Empty, truncated, malformed, missing-finish
or failed responses do not become ordinary negatives or successes, and they are
not sent to the semantic judge. The generation budget and temperature are
unchanged (H5: 800 tokens; H7: 500 tokens; both 0.3), and no generation retry is
added. H1–H4 retain their existing request and scoring behaviour.

`primary_summary` is authoritative: it reports requested/attempted/valid/invalid
pairs, hits and delta, with null rates when no complete pair exists. H5's legacy
arm counters and H7's `raw_*_hits` are unvalidated raw-stem diagnostics, not
acceptance scores. Secondary rates include explicit valid/unknown counts and
paired-valid summaries; an unknown secondary judgment does not invalidate an
independently complete objective pair. Neither metric proves task execution.

Artifacts retain full generation requests/responses, actual response models and
usage when available, actual injection/system prompts, and every judge attempt,
including an interrupted or failed retry. A failed final judge attempt has no
fabricated response; preceding raw replies remain in its attempt history.
Provenance is captured **before execution**: checkout/dirty state, runner and
helper hashes, selected scenarios, arguments, model configuration and prompt
version. H5 explicitly records manual lesson-block injection and no binary;
H7 records the actual binary identity and real session response. Shared evidence
helpers live in SDK/config-free `benchmark_evidence.py`, so unrelated BEAM
configuration cannot break H5/H7 imports. SDK clients are initialized inside the
protected configuration phase; malformed budgets or client/proxy setup failures
produce invalid-run evidence rather than an import-time abort. Evidence is
credential-redacted without modifying operational requests or scoring text.

The judge is instructed to copy literal Markdown, including backticks and bold
markers. The strict parser is unchanged: whitespace normalization alone is
allowed, and invented, Markdown-stripped or wrongly ordered citations remain
unknown. Prompt versions are recorded; this does not retroactively repair old
judgments or establish semantic calibration.

H7 owns an isolated SQLite database, HOME/vault/temp paths and an explicit empty
startup env file, with embeddings off. Startup, generation, HTTP and cleanup
failures retain partial artifacts and return a nonzero exit status. Cleanup
reaps the process (including a post-kill wait) before removing only its owned
unchanged temporary directory. Invalid runs cannot receive a CONFIRMED verdict.
H5 does not start a server. H7a requires the seeded skill's exact memory ID and
its `match` hit source in structured REST results; another skill block or generic
retrieval of the expected ID is not a valid matched treatment. Both scripts
accept `--out` without changing their existing default result paths.

H7b retains the original 20-context cycle and 40-request default. It saves every
clean, misfire and invalid session, with requested/attempted/valid counts,
source-context identities, unique/repeated counts and raw HTTP evidence. Missing
`formatted`, skipped channels or failed API responses cannot count as clean.
Only observations with valid response evidence and a completed boolean injection
classification enter the rate; an interrupted pending classification is not
clean. Request-weighted and unique-context-any-misfire rates are separate; a
partial rate is diagnostic only. Forty requests are not forty independent contexts and
an observed threshold pass is not a population error-rate bound.

The offline stdlib suite tests these contracts without models or a server.
`scripts/e2e-release-check.sh` additionally runs `tests/h7_server_smoke.py` against
its built binary, exercising real isolated REST writes, matched/unrelated skill
injection and cleanup with SDK clients stubbed out. This smoke never calls a
model. Historical tables below are unchanged and are not regenerated v2 scores.

## Hypotheses

| ID | Hypothesis | Method |
|----|-----------|--------|
| H1 | Pre-Prompt Injection improves compliance rate | A/B: no injection vs injected, LLM-as-judge |
| H2 | Instructive `[MUST]` format > descriptive format | A/B: two format styles, same memories |
| H3 | Optimal Token Budget ≈ 1500 tokens | Vary budget (500/1000/1500/2000), measure compliance |
| H4 | Router mis-injection rate < 5% | Feed unrelated memories + coding context, judge relevance |
| H5 | Lesson injection reduces repeat-failure rate | A/B: no lesson vs injected lesson; primary = objective knowledge-conveyance check |
| H7 | Skill injection improves first-attempt success; trigger mis-fire < 5% | Real `memvault-mcp` subprocess: A/B with real injection blocks (objective stems) + 40 requests over 20 unique unrelated contexts against trigger-matched skills (`verify_h7.py`) |
| H6 | Semantic knowledge conveyed, consistent across sessions, corrections propagate | Real `memvault-mcp` subprocess: fact injection A/B + two-session consistency + supersede correction propagation (`verify_h6.py`) |

### H5 notes (episodic-memory acceptance, 2026-08-26 CONFIRMED ✓)

H5 simulates the real episodic-memory loop: each task type (deploy / migrate / upgrade / refactor / release) carries a **non-obvious, project-specific fact** as its pitfall (e.g. `DASHBOARD_CDN` must point to the new CDN domain — a model cannot guess this from common sense). Lesson text uses the same format as production:
- Reflection output (`reflection.rs` rule path): `Before '<task_type>' tasks, verify: <cause>`
- Injection format (`session_start`): `[REF] When working on '<task_type>' tasks: <lesson>`

The control group runs without lessons and the experiment group with lessons injected; the model produces a task plan in each. **The primary metric is objective**: whether the scenario's unique proper noun appears in the plan (i.e. whether the knowledge was conveyed); the LLM judge is reference-only (calibration found that small-model judges exhibit positive/negative bias on vague plans — see the H5 section of `REPORT.md`). Result: control 0% vs experiment 90%, **CONFIRMED**.

## Usage

```bash
# Prerequisites
pip install openai

# Remote endpoint (OpenAI)
export OPENAI_API_KEY=sk-...

# — OR — local OpenAI-compatible endpoint (LM Studio / Ollama), no key needed
export VERIFY_BASE_URL=http://localhost:1234/v1   # LM Studio
# export VERIFY_BASE_URL=http://localhost:11434/v1  # Ollama
export VERIFY_MODEL=qwen2.5-1.5b-instruct

# Run all experiments (5 samples each, ~2 min)
python docs/experiments/verify_hypotheses.py --samples 5

# Run single hypothesis, retaining versioned generation/judge evidence
python docs/experiments/verify_hypotheses.py --hypothesis H5 --samples 10 --out h5_results.json

# Procedural-memory run: 40 requests, 20 distinct contexts (not 40 independent cases)
python docs/experiments/verify_h7.py --rounds 3 --misfire-samples 40 --out h7_results.json

# More repeated samples (~10 min), not additional independent scenario types
python docs/experiments/verify_hypotheses.py --samples 20
```

## Configuration

| Env Var | Default | Description |
|---------|---------|-------------|
| `OPENAI_API_KEY` | (required unless `VERIFY_BASE_URL`) | API key for remote LLM calls |
| `VERIFY_BASE_URL` / `OPENAI_BASE_URL` | OpenAI | OpenAI-compatible endpoint base URL (local-first) |
| `VERIFY_MODEL` | `gpt-4o-mini` | Model for generation + judging |
| `VERIFY_JUDGE_BASE_URL` | = `VERIFY_BASE_URL` | H5: separate judge endpoint (optional) |
| `VERIFY_JUDGE_MODEL` | = `VERIFY_MODEL` | H5: separate (typically stronger) judge model |
| `VERIFY_JUDGE_MAX_TOKENS` | `2048` | H5/H7 grounding-judge budget; reasoning tokens count toward it. BEAM adherence reads the same variable but has its own 400-token default. |
| `VERIFY_JUDGE_RETRY_MAX_TOKENS` | `4096` | H5/H7 one-shot retry budget when the first judge call returns `finish_reason=length` |
| `VERIFY_EXTRA_BODY` | unset | JSON object forwarded to OpenAI-compatible generation and judge requests (for example `{"enable_thinking": false}`). |

### Judge calibration note (2026-11-20)

For the frozen H5/H7 judge set, `deepseek-v4-pro` with
`VERIFY_EXTRA_BODY={"enable_thinking": false}` systematically returned
double-null negatives even when the plan contained the exact required action.
Prompt-only revisions did not fix that: v2 reached 0 false positives but still
had 5 false negatives, and v3 was worse.

Running the same frozen inputs with `{"enable_thinking": true}` produced
36/36 known attempts, 100% repeat agreement, **TP=10, TN=7, FP=0, FN=0**
across the 18 human-labeled cases; the one `boundary` case remains excluded
from the decisive matrix. This is calibration evidence, not a production
adherence score: held-out cases are still required. See the local
`docs/experiments/results/2026-11-19/post169/judge-calibration/` evidence.

## Expected Results

Based on design document predictions:

- **H1**: Injection should improve compliance by ~20%+ (target: control ~60%, experiment ~85%)
- **H2**: Instructive format should improve compliance by ~15-20% over descriptive
- **H3**: 1500 tokens should be sweet spot (too low = missing rules, too high = noise/dilution)
- **H4**: Mis-injection rate should be < 5% for clearly unrelated memories
- **H5**: Lesson injection should raise specific-knowledge conveyance (measured 2026-08-26: control 0% → experiment 90%, CONFIRMED)
- **H7**: Skill injection should raise specific-step conveyance; trigger mis-fire < 5% (measured 2026-08-27 against a real server: control 0% → experiment 78%, mis-fire 0/40, both CONFIRMED)
- **H6**: Semantic facts should be conveyed, stable across sessions, and corrections should propagate via supersede (measured 2026-08-27 against a real server: 0%→100% conveyance, 100% consistency, 100% correction propagation, all CONFIRMED)
- **H5**: Lesson injection should raise pitfall-avoidance (target: control low, experiment ≥ +10%)

## Cost

Using `gpt-4o-mini` with 5 samples per experiment:
- H1: ~10 API calls (generate) + ~10 (judge) = ~20 calls
- H2: ~10 + ~10 = ~20 calls
- H3: ~20 + ~20 = ~40 calls  
- H4: ~5 calls
- H5: ~10 + ~10 = ~20 calls
- **Total (all)**: ~105 calls ≈ $0.06-0.12 (free on a local endpoint)

With 20 samples: ~420 calls ≈ $0.25-0.50

---

## External benchmark harness: BEAM instruction/preference adherence

> Added 2026-11. Distinct from H1–H7 above: those validate MemVault's own design
> hypotheses on hand-written scenarios; this harness uses **public, third-party
> annotations** for a scoped gold-rule injection experiment. It is not the full
> BEAM long-context protocol or a leaderboard-comparable system score.
> Script: [`beam_adherence.py`](./beam_adherence.py).

### Why BEAM, and why this axis

`../DESIGN.md` §2.6 records the finding that changed the plan: as context windows
passed 1M tokens, LoCoMo and LongMemEval stopped discriminating — the naive
"stuff the whole history into context" baseline scores competitively on them now.
A good LoCoMo number would therefore prove nothing about memory architecture.

BEAM (arXiv 2510.27246, ICLR 2026) was built to ask exactly that question, and
two of its ten ability categories are the ones MemVault is the only surveyed
product built for:

| BEAM category | MemVault claim it tests |
|---|---|
| `instruction_following` | L3 follow-through + L6 trusted memory (§11.1) |
| `preference_following` | same, for stated preferences rather than directives |

Every other surveyed product can *inject*; none measures whether the injection was
**obeyed**. This is the one public axis where MemVault can win by a wide margin
and win for an explainable reason.

### What the probes give us

BEAM's adherence probes carry their own grading contract, which is what makes
this tractable without hand-authoring scenarios:

```
instruction_being_tested / preference_being_tested   the standing rule
expected_compliance                                  what compliance looks like
compliance_indicators[]                              positive markers
non_compliance_signs[]                               negative markers
rubric[]                                             "LLM response should contain: …"
source_chat_ids[]                                    which turns established the rule
```

`source_chat_ids` names the dialogue turns establishing the rule. The result
artifact retains these source turns and their locators; the answer model does
not receive the full dialogue, and direct save does not establish event-time
provenance for the stored memory.

### Design of the A/B

Same harness shape as `verify_h6.py` / `verify_h7.py`: a real `memvault-mcp`
subprocess, a throwaway temp store, one memory per probe deleted before the next.

    control     question -> LLM, no memory context
    experiment  question -> LLM, with MemVault's own /api/session injection block

The rule is seeded as a **MUST** memory with `human_reviewed=true` and
`ai_generated=false` — the combination §13.7/§8.3.4 treat as human-authored,
which is what lands it in the *instruction* block rather than as passive context.
That is the mechanism under test, so the harness asserts it rather than assuming
it: every probe records `injection_format` and `instruction_layer_used`, and a run
where any seeded MUST arrived as ordinary context is reported as
`INVALID (harness invariant violated)` instead of producing a verdict. A MUST that
silently degraded to REFERENCE would still put the rule text in the block while
measuring a completely different claim.

Embeddings are **off** by default. That is itself a result: §6.1.2 says MUST
resolves deterministically with zero embedding calls, so the experiment arm must
still inject correctly with no provider configured. `--embeddings` enables the
provider but does not turn this single-MUST experiment into a retrieval benchmark.

The 100K/500K/1M labels describe source dataset splits, not the answer model's
actual context size. Gold rules are supplied as the sole memory, so this does not
measure automatic extraction, many-memory competition, or end-to-end long-session
recall. A direct-system gold-rule baseline is needed to isolate the router's
contribution from simply giving the model the correct rule. Four probes per source
row are clustered observations, not four independent conversations.

### On scoring honesty

BEAM's rubric items are *semantic* descriptions ("code blocks with syntax
highlighting"), not literal strings — so unlike H5's proper-noun stems they cannot
be scored by substring match. The primary metric is an LLM judge, which is also
what BEAM itself uses and therefore the comparable choice. Two countermeasures for
the survey's warning that judge-prompt sensitivity swings results by ~±10%:

1. `--judge-stability N --stability-seed S` reproducibly selects N complete
   probe pairs across category/subtype strata. Both arms are regraded under a
   reworded prompt with the same rule, question, expected compliance, positive/
   negative markers and rubric. Per-arm grades, rubric-item flips, label flips,
   invalid regrades and agreement denominators are retained.
2. Where an objective check *is* reliable it is recorded alongside — for
   `format_instruction` probes, the presence of a markdown fence. The two are
   reported separately and never merged, so a disagreement is visible evidence
   about the judge rather than being averaged away.

The full harness spec (models, base URLs, MemVault commit, prompt templates
verbatim, scoring rules, split, n, selection order) is written into the results
JSON. §2.6 is explicit that most memory benchmarks have no official leaderboard
and that vendor self-reports use incompatible judge models and prompts — so a
number published without its spec is not comparable and should not be cited. The
script says so on stdout when you omit `--out`.

Probes are taken in dataset order, never sampled: a cherry-picked subset is not
comparable with anyone else's number.

### Usage

```bash
pip install openai
export OPENAI_API_KEY=...          # or VERIFY_BASE_URL for a local endpoint
cargo build -p memvault-mcp

# validate the whole harness without spending a single token
python3 docs/experiments/beam_adherence.py --dry-run

# ...and with a real server, exercising seeding + injection (still no LLM calls)
python3 docs/experiments/beam_adherence.py --dry-run --with-server \
    --split 100K --conversations 5 --probes 20

# a real scored run
python3 docs/experiments/beam_adherence.py --split 100K --conversations 3 \
    --judge-stability 10 --out docs/experiments/beam_results.json

# replay a cached row file, no network
python3 docs/experiments/beam_adherence.py --dry-run --with-server \
    --from-file /path/to/beam_row.json
```

No pyarrow or pandas needed: rows come from the HF datasets-server HTTP API and
are cached under `$TMPDIR/memvault-beam-cache/`. Splits are `100K` (20
conversations), `500K` (35) and `1M` (35); the 10M track is not in the public
parquet release.

### Two data quirks the loader handles

- **`probing_questions` is a Python literal string, not JSON** — single-quoted,
  written straight from a Python pipeline. `json.loads` fails on it; the loader
  uses `ast.literal_eval` and falls back to JSON in case a future release
  normalises the column.
- **`time_anchor` is stamped on the first turn of each session only.** A 188-turn
  conversation with three sessions of 60/56/72 turns carries exactly three
  anchors (ids 0, 60, 116). Reading only the source turn's own field yields
  `None` for nearly every probe, and a bounded backwards walk fails too — a turn
  deep in a 72-turn session is further from its anchor than any fixed window
  short of the session length. The loader walks back unbounded to the session
  start and records `time_anchor_origin` as `direct` / `inherited:<id>` / `none`,
  because an inherited anchor is a sound reading of the data but still a reading.

### Plumbing validation (2026-11-05, no LLM calls)

`--dry-run --with-server --split 100K --conversations 5 --probes 20`:

| Check | Result |
|---|---|
| probes extracted | 20 (10 `instruction_following`, 10 `preference_following`) |
| provenance resolvable | 20/20 |
| event-time anchor resolved | 20/20 (all `inherited`) |
| seeded as MUST | 20/20, 0 write failures |
| rule present in injection block | 20/20 |
| delivered via `MustRef` instruction layer | 20/20 |
| injection latency (embeddings off) | **p50 ≈1.2 ms · p95 ≈1.6 ms** (n=20, `/api/session` only; repeats within ±0.1 ms, so one significant figure is the honest precision) |
| injected tokens (est., chars/4) | mean 33 · p95 39 |

The latency figure is measured around the `/api/session` call only, never
including model generation, so it is comparable with mem0's published frame
(~6.7–7.0K tokens per retrieval, **p50 ≤ 1.1 s**). It is the §6.1.2
deterministic-MUST claim measured rather than asserted — but note it is a
plumbing validation on 20 probes with no embedding provider, **not** a benchmark
score. No adherence number has been produced yet; that needs an LLM key and a
judge-stability measurement, and must not be cited without them.

### Scored runs (2026-11-10)

Both runs use `bailian/deepseek-v4.1-flash` as the answer model and
`bailian_text/deepseek-v4-pro` as the judge, temperature 0, embeddings off.

| | 100K split | 500K split |
|---|---|---|
| Conversations / probes | 20 / 80 | 10 of 35 / 40 |
| Probe mix | 40 instruction · 40 preference | 20 instruction · 20 preference |
| Control adherence | 31.3% | 65.0% |
| Experiment adherence | **88.8%** | **87.5%** |
| Delta | **+57.5 pp** | **+22.5 pp** |
| `instruction_following` | 27.5% → 77.5% | 45.0% → 75.0% |
| `preference_following` | 35.0% → 100.0% | 85.0% → 100.0% |
| Rule delivered via `MustRef` | 80/80 | 40/40 |
| Empty answers | 0 | 0 |
| Judge unparsed | 0 | 0 |
| Judge stability (reworded) | 90% (n=20) | **60% (n=10)** |
| Injection latency | p50 4.4 ms · p95 4.9 ms | p50 4.8 ms · p95 5.7 ms |
| Injected tokens (est.) | mean 30.7 | mean 29 |

These are **historical label summaries**, not corrected benchmark results.
The original regrade implementation cleared the rubric/markers and regraded
only the experiment arm, so the recorded 90%/60% stability values cannot be
interpreted as same-information prompt sensitivity. The old artifacts also
omit the original rubric text and complete raw annotations. Offline replay can
check boolean types, rubric lengths and aggregate/label disagreement, but cannot
certify semantic rule/rubric alignment without the original dataset. Report
missing evidence explicitly; do not fix golds or silently exclude discrepant
probes. Phase 1 changes evidence collection and validation, not these scores.

### Known gap found while building this

`occurred_at` (event-time) is only settable through the *extraction* endpoints
(`POST /api/extract`, MCP `extract_memories`), not through a direct save. So this
harness resolves a session date for every probe and has nowhere to put it — the
anchor is recorded as dataset metadata (`occurred_at_resolved`,
`time_anchor_origin`) and explicitly **not** claimed as memory provenance.
Tracked in `../DESIGN.md` §15.

## MemoryAgentBench: Conflict Resolution

> Added 2026-11-10. Script: [`memory_agent_bench.py`](./memory_agent_bench.py).

### Why this split

BEAM measures whether an injected *instruction* is obeyed. It says nothing about
whether a corpus of *facts* can be recalled and reconciled. MemoryAgentBench's
Conflict Resolution split is built for exactly that: each row is a numbered fact
list where a larger serial number means a newer fact, and the 100 questions per
row are written so that the model's pre-training answer is usually the stale
one. The official metric is objective (`substring_exact_match`), so unlike BEAM
there is no judge to calibrate and no judge-sensitivity caveat.

### What ran (2026-11-10)

| | |
|---|---|
| Dataset | `ai-hyz/MemoryAgentBench`, `Conflict_Resolution`, subset `factconsolidation_sh_6k` |
| Corpus | 455 facts seeded verbatim, serial prefixes preserved |
| Questions | 100 (the whole row) |
| Retrieval arm | `/api/search`, keyword FTS, top-20 → official `agentic_memory_agent` prompt |
| Control arm | same answer instruction, no memory block |
| Answer model | `bailian/deepseek-v4.1-flash`, temperature 0 |
| Scoring | official `substring_exact_match` (normalize → any ground truth is a substring of the prediction) |
| Embeddings | off (`MEMVAULT_EMBEDDING_PROVIDER=off`), so this is the keyword path |

Facts are seeded with `force_insert=true` on purpose. Delta-write would merge two
facts about the same subject into one memory, resolving the benchmark's conflict
*before* retrieval; the measurement would then be about the writer instead of
about whether retrieval plus in-context reconciliation works. The benchmark wants
both the old and the new fact reachable, with their serial numbers intact.

### Results

| Metric | Value |
|---|---|
| **Search accuracy** | **53.0%** (53/100) |
| Control accuracy | 4.0% (4/100) |
| Delta | **+49.0 pp** |
| Retrieval gold coverage (top-20) | 99% |
| Retrieval gold coverage (top-5) | 94% |
| Retrieval gold coverage (top-1) | 88% |
| Mean retrieved | 19.5 memories · ≈281 tokens (chars/4 estimate) |
| Search latency | p50 **23.5 ms** · p95 **27.9 ms** (n=100, single 455-fact store) |
| Seeding | 455 facts in 0.33 s |

### Reading the result

In this historical run, an accepted answer string appeared in the top-20 for
99 questions and in the **top-5** for 43 of 47 failures. This proxy does not prove
that the correct entity's complete latest support was retrieved. The inspected
examples below are consistent with stale-world-knowledge answers despite newer
facts being present; they do not establish a unique cause for every failure:

| Question | Gold (newer serial) | Model answered | Pre-training answer |
|---|---|---|---|
| Which sport is goaltender associated with? | `pesäpallo` (310) | `ice hockey` | yes |
| What is Nobuhiro Watsuki famous for? | `The Fairly OddParents` (259) | `Rurouni Kenshin` | yes |
| What is the official language of Japan? | `Swedish` (439) | `Japanese` | yes |
| Who is the author of Sidereus Nuncius? | `Samuel Beckett` (401) | `Galileo Galilei` | yes |

These examples show that recalling an answer string does not ensure a grounded
answer. Reading/serial-following and stale-fact conflicts deserve testing alongside
recall. Matched `managed_raw`/`resolved` runs, complete support annotations, repeated
model calls and oracle latest-support conditions can separate these causes. The
historical 53% alone is not a pure attribution to either model or product.

**Not leaderboard-comparable.** The official `agentic_memory_agent` may issue
multiple searches and repairs; this harness issues exactly one search per
question. The number is comparable **across MemVault versions and retrieval
configurations**, not against published MemoryAgentBench leaderboard entries.

### Second run: MH 32K (2026-11-10) — a negative result worth keeping

`factconsolidation_mh_32k` has the same 100 questions over 2,310 facts. The
keyword path does not scale to it:

| Retrieval depth | Gold coverage | Gold in top-5 | Gold in top-1 |
|---|---|---|---|
| top-20 | 18% | 7% | 4% |
| top-50 | 34% | 6% | 3% |
| top-100 | 43% | 8% | 2% |

With top-20 the historical result was **5% search vs 1% control** (n=100).
An accepted answer string was absent for 82 questions, making recall an important
suspect, but not ruling out reading, conflict/serial-following or output variation.
Gold coverage is an answer-substring proxy, not complete multi-hop support. These
questions ("the spouse of the author of …") can require two facts with few surface
terms shared with the query; annotating both latest support facts is necessary to
measure that failure class. Raising `top_k` improved string coverage slowly (43%
at 100 memories ≈ 1,578 estimated tokens) while adding distractors.

These historical runs measure **raw keyword retrieval with embeddings off**,
not the full product. Phase 1 adds explicit `--search-mode` and
`--embedding-provider` configuration with a controlled child environment and
per-hit actual-mode/fallback evidence. No semantic/hybrid rerun, multi-hop
improvement or resolved-fact accuracy gain has been measured.

### The injection channel is deliberately not the fact-recall arm

Historical runs used `/api/session`, which can inject REFERENCE memories as well
as MUST memories. New MAB diagnostic calls use the read-only
`POST /api/session/preview` with the same requested `--session-agent` profile and
project body. Configured producer credentials stay in the operational headers;
the target is not silently replaced with that producer. Preview failures do not
fall back to an operational session. This is client compatibility tested with
mock HTTP, not a new live-session or model-score verdict. An empty
block is not evidence of a priority-wide exclusion. The legacy seed namespace
is `mab-<subset>`, while a session without an explicit project may read a
different scope; the legacy `codex` request can also resolve to the default
profile. `--session-agent` and `--session-project` configure existing request
fields, and the full session request/response (profile, results, skipped/channel
information) is retained. The cause of an empty block remains null unless the
response establishes it. Search remains the primary benchmark arm.

### Usage

```bash
pip install pyarrow openai
export VERIFY_BASE_URL=... OPENAI_API_KEY=... VERIFY_MODEL=...
cargo build -p memvault-mcp

# retrieval-only: seed the corpus and score gold coverage, no LLM calls
python3 docs/experiments/memory_agent_bench.py --dry-run --questions 100

# full search + control run
python3 docs/experiments/memory_agent_bench.py \
    --subsets factconsolidation_sh_6k --questions 100 \
    --top-k 20 --arm both \
    --out docs/experiments/mab_results.sh6k.search20.json
```

`mab_results*.json` is git-ignored, like `beam_results*.json`: the results file
carries the full harness spec, but the tables above are historical evidence.

### Phase 1 evidence and offline verification

```bash
# Fully offline, stdlib only; HTTP, subprocesses, clients and sleeps are mocked.
python3 -B -m unittest discover -s docs/experiments/tests -p 'test_*.py'

# Read-only replay of existing result files; stdout only, no original writes.
python3 -B docs/experiments/tests/offline_replay.py \
  /home/admin/workspace/beam_results.expanded80.judge-pro.json \
  /home/admin/workspace/beam_results.expanded40.500K.judge-pro.json \
  /home/admin/workspace/mab_results.sh6k.search20.json \
  /home/admin/workspace/mab_results.mh32k.search20.json
```

The dedicated `benchmark-tests.yml` workflow runs those offline tests on
experiment/test/workflow changes. Neither harness's `--dry-run` promises no
network: MAB still loads/downloads data and starts a server; BEAM downloads
unless `--from-file` is used and starts a server with `--with-server`.

Historical result files are not rewritten. New BEAM `summary` label rates and
`validity` share the same valid paired denominator: JSON booleans are strict
(string `"false"` is invalid), rubric grades must be a boolean list of the expected
length, and both arms and harness invariants must be valid.

The default answer budget is 1200 tokens. Modern answers and judges must have
`finish_reason=stop`; `length`, `content_filter`, other aborted endings and missing
finish evidence invalidate their pair, even if judge JSON happens to parse.
Historical records wholly lacking the new completion metadata are not regraded.
Raw responses, final completion metadata and incompleteness/truncation counts
remain in the artifact, but invalid pairs cannot inflate the headline or stability
sample. An earlier empty/truncated retry does not invalidate
a later complete response. Increase `--max-tokens` and rerun rather than accepting
truncation. New policy and budget must match before comparing versions. Rubric aggregation is `all(rubric_met)` AND no negative sign, separately
compared with the original label, never silently substituted for it. Missing
rubric text is reported, and semantic annotation alignment is not certified by
an offline type/length check. Complete normalized probes, raw annotations,
stable IDs, source locators, exact sanitized model/seed/session traces, and
same-information stability regrades are persisted for new runs. The versioned
`harness_spec.intake` retains original selected annotation slots, including
invalid raw annotations/locators; `--probes` never backfills a malformed slot
with a later valid probe. Unparseable rows have explicitly unknown slot counts.
Selected intake errors or unknown counts prevent `SCORING COMPLETE`.
`run_status` distinguishes a valid intentional dry run from failed scoring:
non-dry runs with invalid grades/pairs, zero valid pairs, failed requests, or
invalid requested stability regrades save diagnostics but exit nonzero. A valid
intentional dry run still exits zero without inventing scored results.

MAB defaults remain keyword/off/REFERENCE/`force_insert=true`. New runs have an
explicit `raw_keyword`, `raw_semantic` or `raw_hybrid` name; existing `search_*`
predictions, scores and summary keys remain for compatibility. Use
`--search-mode keyword|semantic|hybrid` and
`--embedding-provider off|native|ollama|local|openai|openai-compatible`; `local`
is an Ollama alias, not the in-process native provider. Optional
`--embedding-api-base`, `--embedding-model`, `--embedding-dim`, and
`--embedding-api-key-env NAME` configure only the isolated child.

For native, `--native-cache-dir ~/.memvault/models` is expanded before HOME is
isolated and forwarded as `MEMVAULT_EMBEDDING_CACHE_DIR`. Only model weights are
shared; the database, registry and user credentials remain isolated. Shared cache
is not a download prohibition: prepopulate it before an offline model run.
Semantic/hybrid startup waits up to `--embedding-ready-timeout` seconds (default
120) for `/api/health` to report expected and ready embeddings. Port liveness at
`/health` alone is insufficient. Every returned hit must report a valid effective
mode matching the request. Degraded hits, empty/unknown modes, startup failures,
partial requests or zero questions produce an invalid root `run_status` and
nonzero exit after retaining evidence; they are not successful hybrid scores.
Keyword/off remains the default and does not require embedding readiness.
Provider readiness is not corpus readiness: semantic/hybrid runs also require
seed responses proving successful vector writes. Pending, failed or missing seed
embedding evidence is invalid rather than assumed successful. Modern nonempty
answer completions must end with `stop`; incomplete/empty answers cannot enter the
valid scoring denominator. Input gold strings that normalize to empty are rejected
without changing the official substring scorer or rewriting historical records. Parent model
credentials and MemVault tuning are not implicitly inherited. Both harnesses
launch with an explicit empty, run-owned `--env-file`, temporary `HOME` and
`MEMVAULT_HOME`, and a forced SQLite backend; a temporary `--db` alone would not
isolate an inherited Markdown vault. BEAM forwards embedding options/key fallback
only with explicit `--embeddings`. No user `.env` is loaded or modified.
Opting into a remote provider can incur cost; no such run is part of this change.
Actual mode comes from every returned hit, not the requested flag or readiness
probe. Unknown and degraded are separate diagnoses; absent fallback reasons remain
null, not an invented explanation. Root mode/error counts expose invalid runs even
when the output file was saved successfully.

Seed facts retain memory IDs, serials and stable fact/source IDs; retrieval
objects and full sanitized answer messages/responses are recorded. The official
normalization and substring scorer are unchanged. `corpus_max_serial` means the
whole row maximum; `retrieved_max_serial` means the maximum parsed retrieved
serial, or null. Deprecated `newest_serial_in_context` retains its old
whole-corpus meaning. Neither is necessarily the latest fact relevant to the
question.

MAB search/control comparisons use the same complete-question-pair denominator
for `search_accuracy`, `control_accuracy`, and `search_minus_control`. Partial
runs retain completed arm evidence but cannot compare independently shrinking
arm populations. Healthy paired legacy metrics and intentionally requested
single-arm rates remain compatible. Versioned `diagnostics.validated_scores`
records `paired_search_control` counts/rates and explicitly separate
`unpaired_by_arm` counts/rates; missing complete pairs produce null comparison
headlines, not a false delta.

Optional `--support-annotations PATH` accepts an offline JSON object keyed by
`qa_pair_id`, for example:

```json
{"tiny_no1": {"support_sets": [[2, 3], [4, 5]],
              "latest_serial_by_key": {"alice/residence": 3}}}
```

Serials must exist in the selected corpus. Any *complete* alternative set is
legitimate support; partial fragments from different alternatives do not count.
`latest_serial_by_key` is optional explicit annotation, not inferred from gold
answers. No support sets, annotated keys or answer golds enter model prompts.
Without support annotations, evidence-coverage and question-specific latest
metadata are null, even if answer substrings appear in retrieval.

Resolved harness/binary paths, their hashes, and checkout commit/branch/dirty
identity are captured **before server launch/model work**, retained as versioned
start-of-execution evidence, and not replaced with end-of-run file identities.
Dataset and support-annotation hashes come from the exact bytes passed to their
readers, not from reopening possibly changed files after execution. Download caches are
keyed by requested `--dataset-revision`; mutable `main` is not an immutable
revision, so `resolved_revision` is null unless established and the content hash
is authoritative. Absent original datasets in old artifacts have
`dataset_source_sha256: null`; a result-file hash is never substituted. Traces
redact credential fields, known/explicit key values, URL credentials, and inline
credential headers (including unregistered opaque API keys and Basic/Bearer
authorization), while preserving harmless data, token budgets and trace structure.
Redaction applies only to recorded evidence, never to actual requests or scorer
inputs. Interrupted endpoint
calls retain partial records and an explicit run error.

### Phase 3: explicit ingestion strategies (offline connection tests only)

`--ingest-mode raw|managed_raw|resolved` selects **one** strategy per invocation,
independently of `--arm search|control|both|inject`. Every invocation launches one
fresh temporary server/SQLite store; the harness never silently runs all three
strategies or triples model calls. The old default remains `raw`, keyword/off,
REFERENCE, `force_insert=true`, no credentials, legacy `mab-<subset>` namespace,
and the unchanged official scorer/prompts/search summary fields. Historical raw
artifacts are not relabeled as resolved evidence.

| Ingestion mode | Fact write request | Actual state required |
|---|---|---|
| `raw` (default) | Original literal content, legacy force insert; no assertion/resolve/auth | Legacy unmanaged raw baseline |
| `managed_raw` | Same parsed assertions and verified producer/profile as `resolved`; `force_insert=true`, `fact_write=preserve` | **Literal unmanaged** heads, not server-managed facts merely because an authenticated actor supplied assertions |
| `resolved` | Parsed single-slot facts: `force_insert=false`, `fact_write=resolve`; unsupported sentences: literal `force_insert=true/preserve` | Actual returned `identity_verified=true`, matching producer and read-only active management metadata for resolved writes |

The finite v2 parser (v1 shipped the first two templates; v2 adds the
high-frequency FactConsolidation shapes measured on `factconsolidation_sh_6k`)
accepts only these full, numbered atomic input templates, each with exactly one
`subject` and one `value`:

Subject-first relations:

- `<subject> is associated with the sport of <value>.`
- `The author of <book> is <value>.`
- `<subject> is a citizen of <value>.`
- `<subject> is located in the continent of <value>.`
- `<subject> is located in the city of <value>.`
- `<subject> was created in the country of <value>.`
- `<subject> died in the city of <value>.`
- `<subject> was born in the city of <value>.`
- `<subject> is affiliated with the religion of <value>.`
- `<subject> plays the position of <value>.`
- `<subject> speaks the language of <value>.`
- `<subject> was founded in the city of <value>.`
- `<subject> was founded by <value>.`
- `<subject> works in the field of <value>.`
- `<subject> worked in the city of <value>.`
- `<subject> was written in the language of <value>.`
- `<subject> was developed by <value>.`
- `<subject> was performed by <value>.`
- `<subject> was created by <value>.`
- `<subject> is employed by <value>.`
- `<subject> is married to <value>.`
- `<subject> is famous for <value>.`
- `<subject>'s child is <value>.`

Relation-first relations:

- `The capital of <subject> is <value>.`
- `The univeristy|university where <subject> was educated is <value>.`
- `The name of the current head of the <subject> government is <value>.`
- `The name of the current head of state in <subject> is <value>.`
- `The chief executive officer of <subject> is <value>.`
- `The official language of <subject> is <value>.`
- `The director of <subject> is <value>.`
- `The type of music that <subject> plays is <value>.`
- `The chairperson of <subject> is <value>.`
- `The company that produced <subject> is <value>.`
- `The Prime Minister of <subject> is <value>.`
- `The origianl|original broadcaster of <subject> is <value>.`

The two misspelled corpus variants (`univeristy`, `origianl`) share the same
predicate key as the correctly spelled form.

Keys encode `[mab-slot-v1, predicate, subject]`, retaining the full subject/book
and excluding the changing value/serial. The same subject/predicate has the
same key across versions. `source_order` is the **original input serial** (u64),
not a date. `source_namespace` is a stable hash of dataset/split/subset/context;
questions, gold answers, QA IDs and support annotations are not parser inputs.
The templates are single slots in this FactConsolidation protocol, not a claim
that every real-world sport association or authorship relation is single-valued.
Conjunction/list/unknown values and every other template, including event and
multi-valued forms, remain unparsed raw content and are counted explicitly.
Internal sentence punctuation and literal escape markers in either subject or
value are conservatively raw-preserved with an explicit ambiguity reason,
regardless of preceding token case/length (`A. Bob left`, `AB. Bob left`). The
only dotted-value exception is the **whole-value** finite author-name format
`Titlecase-name(s) + one uppercase middle initial + Titlecase-name(s)` (e.g.
`Ursula K. Le Guin`); leading initials, other abbreviations and appended second
sentences do not inherit that exception. This is a lexical format filter, not
NLP, a name dictionary, or QA/gold-driven sentence-boundary inference.
This is intentionally partial parsing, not an all-facts extraction model:
on `factconsolidation_sh_6k` the 37 template entries (35 distinct predicates)
parse 433 of 455 facts (95.2%, 283 keys). The remaining 22 are kept raw by the
unchanged ambiguity and atomic-value guards — dotted values such as `T. S.
Eliot` / `Washington, D.C.` / `Apple Inc.`, and comma-bearing proper names such
as `Tony Hall, Baron Hall of Birkenhead`.

The public parser format is version 2 and keys remain `mab-slot-v1`, so a key
does not change just because a sentence becomes parseable; v2 only widens which
sentences become assertions. The recorded harness SHA identifies the exact
implementation revision. An earlier, temporary format-version-2 declaration
failed one legacy version-pin check during independent revalidation (31 passed
/ 1 failed) and was reverted at that time; that audit evidence is retained. The
current v2 is a different, measured and test-covered coverage expansion (see
`results/2026-11-23/sh-parser-v2/`), not a relabeling of that earlier attempt.
Historical result files are not rewritten to hide either event.

Both managed strategies derive identical public actor/profile/isolated project
namespaces from the same inputs. Search/embedding/provider/model configuration,
trust defaults and prompt templates are unchanged between them; only ingestion
force/write mode differs. Each process receives an ephemeral registered API key
through `X-MemVault-Agent-Id` / `X-MemVault-Api-Key` on seed, search, session,
health and audit-list requests. The key is registered for redaction **before**
any trace/file/request logging. Runtime registry JSON (valid YAML) is written
mode 0600 to the actual supported path in MCP `main.rs`:
`<SQLite side_db_path parent>/agents.yaml`. This is deliberately not the core
config's default `~/.memvault` nor an invented registry environment variable.
The explicit empty run-owned `--env-file`, isolated HOME/MEMVAULT_HOME and forced
SQLite backend are retained; no global env file or registry is changed. Public
profile/registry path, actual producer verification, isolated configuration,
parser templates, model options and seed strategy are recorded. No client-side
`human_reviewed`, `ai_generated`, ownership or management labels are forged:
actual persisted DTOs must show the default unreviewed AI trust state.

A requested resolved API that is absent, ignored, unsupported or does not return
verified active management fails explicitly and exits nonzero, retaining partial
input/request/decision evidence. A corpus with no supported single-slot template
cannot verify resolution and also fails if `resolved` was requested. Protected
HTTP 409 ambiguity/conflict/review-required decisions are retained as refusals,
not new inserts. HTTP 400 unsupported decisions are retained and abort. Successful
resolution requires actual current persisted IDs/DTOs; supersession requires
separate old/new IDs; stale/idempotent decisions have `written=false`.

Fact evidence keeps immutable input text/source serial/source ID and the returned
memory ID, even when a stale write returns another source's existing current ID.
`stored_as_input` distinguishes that pointer from persistence of the original
input. Full final persisted snapshots plus `ingest_diagnostics` report parsed/
unparsed facts, outcomes, writes, supersessions, active/latest/managed/literal/
suspended counts, stale/conflicts/refusals/errors, and unknown snapshot counts on
interruption. Optional supporting-fact coverage matches **original source serials
and exact persisted content/ID**, never ephemeral memory IDs or all inputs mapped
to the same stale pointer. Core AsOf reconstruction of older indices/full triple
chains remains explicitly `future_only_not_tested`; no historical-query verdict
or latest-fact accuracy is inferred from these connection counters.

Examples for a future explicitly authorized local/API run (not executed for
this implementation; use an API-capable binary and an existing local parquet):

```bash
# Run separately: each gets its own fresh server/DB and one chosen strategy.
python3 docs/experiments/memory_agent_bench.py --parquet /path/to/local.parquet \
  --ingest-mode managed_raw --arm search --dry-run --out /tmp/mab-managed-raw.json
python3 docs/experiments/memory_agent_bench.py --parquet /path/to/local.parquet \
  --ingest-mode resolved --arm search --dry-run --out /tmp/mab-resolved.json
```

The stdlib offline suite mocks Popen, HTTP, model clients and sleeps, including
registered auth configuration, frozen resolve responses, superseded/new IDs,
stale/current-ID mappings, protected refusals, redaction, source support metrics,
configuration isolation, unchanged legacy default scores and pre-run hashes.
No real server, dataset download, vault, Rust build or model run was used for
Phase 3 Python validation. Actual server capability integration is still pending
an API-capable built binary; an old baseline binary must not be substituted and
silently called a resolved run. No fresh LLM score, gain or public benchmark
result is claimed.

### Remaining intake order

1. **FactConsolidation-SH (6K)** — done 2026-11-10 (this section).
2. **FactConsolidation-MH (32K)** — run 2026-11-10; **negative** for keyword
   retrieval (18% answer-string coverage at top-20, 5% accuracy vs 1% control).
   Needs complete support annotations and matched, repeated retrieval/ingestion
   runs; enabling hybrid alone is not evidence of solved multi-hop recall.
3. **EventQA** — only after the two conflict slices are stable; it adds
   long-range temporal questions without changing the core harness.

LoCoMo and LifeBench are not on this path: `../DESIGN.md` §2.6 explains why a
good LoCoMo number no longer discriminates a memory architecture from a large
context window.

# Memory Review Increment Experiment

Status: **harness and synthetic fixture only — no model run, no result yet.**
This is an offline experiment, not a production extraction path.

## Question

MemVault stores memories, not skills. A reusable procedure is one memory type
(`procedure`), not a separate skill library or artifact. The question this
experiment answers is narrower than "should we build a review pipeline?":

> Given the same session, does adding user corrections, execution evidence
> (failures, fixes, verification) and readable existing memories let a model
> find **more genuinely valuable memories** than the current extraction input,
> without also producing more false, unsupported or overgeneralized memories?

If the answer is no, or if a cheap context addition captures the whole gain,
the current extractor should be improved instead of adding a second pipeline.

## Non-goals

This experiment deliberately does **not**:

* write to the memory database;
* integrate a Stop hook, REST endpoint, MCP tool or UI;
* change production schema or extraction prompts;
* aggregate across sessions or produce L2/L3 summaries;
* build a skill library or emit `aggregation_candidates`;
* commit real transcripts.

## Arms

All model arms use the same model, system prompt and output schema. Only the
visible context differs.

| Arm | Context | Purpose |
|-----|---------|---------|
| `a0` | Production baseline read from `baseline_candidates` | Control for the current extractor. Should include the existing `extract` output plus current outcome/lesson outputs. No model call. |
| `a1` | User prose turns only | Re-baseline `a0` with the exact experiment model/prompt so B/C do not get a model-upgrade confound. |
| `b` | `a1` + windows around user corrections (prose only) | Isolates "the model reads user corrections better". |
| `c1` | `b` + windows around failures, validation results and explicit decisions, including tool calls/results | Adds execution trajectory evidence. |
| `c2` | `c1` + user-supplied existing memories (context only, never evidence) | Tests whether old-memory context changes relation judgement or recall. |

Context windows are bounded (at most eight event centres, then a character
budget). Critical turns are shortened rather than silently dropped. The full
transcript is never assumed to be a valid input.

## Evidence standard

Three properties are recorded separately and must not be collapsed into one
"grounding score":

| Property | Meaning | How it is measured |
|----------|---------|--------------------|
| `grounded` | The quoted text is locatable in an authorized visible turn. | Automated exact-normalized quote match against `turn_seq`. |
| `supported` | The quote or observation actually entails the memory claim. | Human annotation. |
| `scope_correct` | The claimed namespace/project/environment matches the evidence. | Human annotation. |

Additional annotation fields capture `overgeneralized` and `duplicate`.

Evidence rules applied by the prompt and checked by annotators:

* A preference or decision needs an explicit user statement and its applicable
  scope.
* A fact or lesson needs an observed tool/verification result or an explicit
  user statement.
* A procedure needs a corrected/validated sequence, repeated independent
  experience, or an explicit user description.
* A single observation such as "the lock is held" supports a temporary state,
  not a permanent rule.
* Model-inferred outcomes and existing memories are leads, not independent
  evidence.
* Environment-dependent failures ("tool is not installed") and negative tool
  claims are not durable memories.

## Relation to existing memories

Do not default to `supersede`. First classify the relation:

`new` · `duplicate` · `complement` · `scope_variant` · `correction` ·
`contradiction` · `unrelated`

* Duplicate: skip.
* Complement: keep both, link them.
* Different scope: both coexist.
* Only an explicit correction in the **same** scope may propose an update.

The harness records a missing `target_id` for `duplicate` or `correction` as a
`relation_problem`. That is intentionally separate from `evidence_problems`, so
a relation mistake cannot be misreported as a grounding failure.

## Session strata

The sample must include sessions without visible friction. Otherwise the
experiment mistakes "the session had an error" for "the session contained a
memory worth keeping".

| Stratum | Why it is included |
|---------|--------------------|
| `correction` | Direct test of reading the user's correction and its scope. |
| `failure_fix_verify` | Tests whether failure → fix → verification adds procedural or lesson evidence. |
| `decision_no_error` | Important decisions with no failure or correction; controls for friction bias. |
| `multi_scope` | Tests whether the model keeps two scopes apart instead of merging them. |
| `repeated_preference` | Tests stability across repeated statements of the same preference. |
| `negative` | One-off Q&A or environment-only failure; should produce `no_op`. |

Target sample: **30–50 sanitized sessions**, allocated across the strata before
the first scored run. A synthetic example is provided at
`fixtures/memory_review_sessions.example.jsonl`; it is not a sample and its
contents are not evidence.

## Metrics

Primary (per arm, compared with `a1`):

1. **Incremental valuable memories per session** — candidates whose normalized
   claim does not already appear in the same session's `a1` output, and which a
   human marks `valuable=true`.
2. **False / overgeneralized memory rate** — annotated candidates with
   `supported=false`, `scope_correct=false` or `overgeneralized=true`.
3. **Review burden** — annotated candidates per valuable memory, and annotated
   review seconds per valuable memory.

Secondary:

* `grounded_rate` (must be 100% before any candidate could enter an Inbox);
* `supported_rate` and `scope_correct_rate`;
* `duplicate_rate`;
* negative-stratum `no_op_accuracy`;
* annotation coverage.

The harness reports these separately; it does not turn them into a composite
score. `a0` is reported beside the arms but is not used as the incremental
denominator, because it may come from a different extractor.

## Decision gate

Freeze the numeric thresholds before annotation, then run the experiment once.
Suggested shape (replace the placeholders with values agreed for the run):

* Incremental value: `c1` or `c2` must add at least `<N>` valuable memories
  over `a1` across the sample, at an incremental precision of at least `<P>`.
* Safety: the false/overgeneralized rate must not exceed `a1` by more than
  `<D>` percentage points, and no arm may exceed `<M>`.
* Burden: at most `<K>` candidates and `<S>` review seconds per valuable
  memory.

Interpretation:

* If `b` already captures most of the gain, improve the existing `extract`
  context instead of adding a review phase.
* Only if `c1`/`c2` stably find decisions, constraints or lessons that `a1` and
  `b` miss should a separate review stage be proposed.
* A high `grounded_rate` alone is not success. Every candidate being quotable
  does not prove the quote supports the claim.

## Pilot status (2026-12-11, exploratory)

This is an engineering pilot, not a scored result. No human labels have been
collected, so precision, incremental value and review burden remain unknown.

* A private 30-session sample was prepared from local Codex and Claude Code
  rollouts: 9 `correction`, 16 `failure_fix_verify`, 3 `multi_scope`,
  1 `decision_no_error`, 1 `negative`. The manifest passed all required strata,
  deleted no sessions, and found no residual secret patterns after redaction.
* A hosted OpenAI-compatible model (`bailian/deepseek-v4.1-flash`, the configured
  extraction model) produced 74 candidates with one retry per failed response:
  65/74 grounded, 35 `preference`, 25 `fact`, 13 `procedure`, 1 `entity`.
  Arm counts were `a1=18`, `b=17`, `c1=15`, `c2=24`; 21/120 model calls still
  errored, mostly invalid JSON or empty content.
* C2 is **not yet a valid existing-memory test** for the private sample: 29/30
  sessions carried no `existing_memories`, so C2 mostly re-ran C1 with different
  sampling. The synthetic fixture did carry existing memories, but it is too
  small to generalize.
* A local `qwen2.5:3b-instruct` pilot was run on 10 sessions. It produced mostly
  ungrounded episode summaries and frequently omitted evidence; a compact prompt
  and a type-policy prompt reduced output but did not make the 3B model suitable
  for scoring. Local 3B is not a valid substitute for the final model.
* Many emitted `procedure` memories restate workflows already described by the
  user or the assistant. A procedure count is therefore not incremental value;
  human annotation must ask whether the memory is new, reusable and worth the
  review cost.

Before interpreting the pilot, populate C2 with lexically or semantically
retrieved existing memories, reduce the model error rate below the agreed gate,
and annotate the candidates blind to arm where possible.

## Preparing a private sample

`memory_review_session_prep.py` converts local Codex and Claude Code rollouts
into the session schema. It keeps user/assistant prose, tool calls and tool
results; drops developer/system messages, reasoning and sub-agent sidechains;
redacts obvious secrets, emails, IPs and home-directory names; and refuses to
write private output inside the repository by default.

```bash
# Codex rollouts (current and archived).
python3 docs/experiments/memory_review_session_prep.py import-codex \
  --sessions ~/.codex/sessions ~/.codex/archived_sessions \
  --out ~/.memvault/experiments/memory-review/codex-sessions.jsonl \
  --index-out ~/.memvault/experiments/memory-review/codex-index.jsonl \
  --label imported --environment local

# Claude Code rollouts.
python3 docs/experiments/memory_review_session_prep.py import-claude \
  --sessions ~/.claude/projects \
  --out ~/.memvault/experiments/memory-review/claude-sessions.jsonl \
  --index-out ~/.memvault/experiments/memory-review/claude-index.jsonl \
  --label imported-claude --environment local

# Combine, review the private index, then curate with a labels map.
cat ~/.memvault/experiments/memory-review/codex-sessions.jsonl \
    ~/.memvault/experiments/memory-review/claude-sessions.jsonl \
  > ~/.memvault/experiments/memory-review/combined-sessions.jsonl

python3 docs/experiments/memory_review_session_prep.py curate \
  --sessions ~/.memvault/experiments/memory-review/combined-sessions.jsonl \
  --labels ~/.memvault/experiments/memory-review/labels.json \
  --out ~/.memvault/experiments/memory-review/curated-sessions.jsonl \
  --index-out ~/.memvault/experiments/memory-review/curated-index.jsonl

python3 docs/experiments/memory_review_session_prep.py manifest \
  --sessions ~/.memvault/experiments/memory-review/curated-sessions.jsonl \
  --out ~/.memvault/experiments/memory-review/curated-manifest.json \
  --min-sessions 30 \
  --require-strata correction,failure_fix_verify,decision_no_error,negative,multi_scope \
  --strict
```

The labels file is a private JSON object keyed by hashed `session_id`:

```json
{
  "0123456789abcdef": "multi_scope",
  "fedcba9876543210": {"exclude": true}
}
```

`import-*` assigns a heuristic draft stratum. It is deliberately conservative
for `correction` (explicit "不对 / 错了 / 不是…而是 / actually" signals), but it
cannot identify every multi-scope session. `scope_path_count > 1` is only a
proxy. Review `curated-index.jsonl` and fix the labels before scoring.

`manifest` reports counts, required strata, privacy residuals, redactions
applied, baseline coverage and multi-scope candidates. It writes metadata only,
never raw session text, and exits nonzero with `--strict` when the sample is not
ready. A session with a residual secret blocks readiness.

## Workflow

```bash
# 1. Offline generation against an OpenAI-compatible endpoint.
python3 docs/experiments/memory_review_increment.py generate \
  --sessions /private/path/sessions.jsonl \
  --out /private/path/candidates.json \
  --arms a0,a1,b,c1,c2 \
  --base-url http://127.0.0.1:11434/v1 \
  --model qwen2.5:3b-instruct \
  --prompt-profile compact \
  --frequency-penalty 0.2 \
  --model-retries 1 \
  --max-context-chars 8000

# 2. Emit annotation rows (JSONL).
python3 docs/experiments/memory_review_increment.py template \
  --candidates /private/path/candidates.json \
  --out /private/path/annotations.jsonl \
  --blind

# 3. Score completed annotations.
python3 docs/experiments/memory_review_increment.py score \
  --candidates /private/path/candidates.json \
  --annotations /private/path/annotations.jsonl \
  --out /private/path/report.json
```

Use `--blind` to omit `arm` and `stratum`; join the completed labels back by
`candidate_id`. Without `--blind`, the template carries both fields for
bookkeeping.

Dry-run the context builder without a model:

```bash
python3 docs/experiments/memory_review_increment.py generate \
  --sessions docs/experiments/fixtures/memory_review_sessions.example.jsonl \
  --out /tmp/candidates.json \
  --arms a0,a1,b,c1,c2 \
  --dry-run
```

Offline tests:

```bash
python3 -B -m unittest discover -s docs/experiments/tests \
  -p 'test_memory_review_increment.py' -v
```

## Privacy

* Only independently authored synthetic sessions may be committed. Never publish
  local session content, paraphrases, identifiers or paths; report aggregates only.
* Raw transcripts, user identifiers, hostnames, database paths, credentials
  and private project names stay outside the repository.
* Generated candidates, annotations and reports live in a private path.
* API keys are read from environment variables (`REVIEW_EVAL_API_KEY`,
  `MEMVAULT_LLM_EXTRACTION_API_KEY` or `OPENAI_API_KEY`), never from files in
  the repository.

## Implementation

`memory_review_increment.py` is stdlib-only and has three commands:

* `generate` — builds arms, calls the model and writes candidate JSON;
* `template` — emits an annotation JSONL template;
* `score` — joins annotations and writes the report.

Model responses are parsed strictly. A response that cannot be parsed, a quote
that is not visible, a candidate with no evidence, and a relation with a
missing target are all recorded rather than silently repaired. `no_op` is a
first-class result.

Two prompt profiles are available. `default` is the full evidence-rule prompt
used for larger models. `compact` keeps the same evidence rules but shortens
the output schema for small local models; every model arm in a run must use the
same profile. A failed JSON parse is not repaired: the run records the error.
HTTP 500 / repetition-loop failures are retried once with a slightly more
exploratory sampling profile.

`memory_review_session_prep.py` is a separate local preparation and validation
tool. It never writes to the database and is not part of the production
extractor.

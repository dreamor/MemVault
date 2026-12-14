# Memory Review Increment Experiment

Status: **offline harness plus a completed 30-session human pilot (2026-12-14).
The pilot selected the cheaper B direction — improve correction-adjacent context
in the existing extractor — and rejected a separate review stage. B's
correction-context behavior is now implemented in the production LLM path, but
is not production-ready until a targeted retest validates the fixed scope and
safety gates.** This remains an offline experiment; only the bounded context
handling has been promoted.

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
   human marks `valuable=true`. Two stricter variants are reported because a
   true statement can still be redundant:
   * `unique_new_valuable` = `valuable=true` **and** `duplicate=false` **and**
     `source_known=false`;
   * `safe_unique_new_valuable` = `unique_new_valuable` plus `grounded=true`,
     `supported=true`, `scope_correct=true` and `overgeneralized=false`.
2. **False / overgeneralized memory rate** — annotated candidates with
   `supported=false`, `scope_correct=false` or `overgeneralized=true`.
3. **Review burden** — annotated candidates per valuable memory, and annotated
   review seconds per valuable memory.

Secondary:

* `grounded_rate` (must be 100% before any candidate could enter an Inbox);
* `supported_rate` and `scope_correct_rate`;
* `duplicate_rate` and `source_known_rate` (`source_known` means the claim
  already exists in repository docs, `AGENTS.md` or another readable source);
* negative-stratum `no_op_accuracy`;
* annotation coverage.

Rates are computed over the rows where a human actually answered that field,
not over every touched row. An annotator may stop after `valuable=false` or
`duplicate=true`, and an unanswered `grounded`/`supported`/`scope_correct` must
not be scored as a failure. The report therefore carries an `answered_counts`
block per arm; read a rate next to its denominator, especially on small arms
where one row moves the rate by 10 points.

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

This is an engineering pilot, not a scored result. The numbers below are
**assistant pre-annotations**, not human labels; they exist only to expose
obvious noise and calibrate the annotation rubric. Precision, incremental value
and review burden remain undecided until a human labels the blind template.

### Sample and run

* A private 30-session sample was prepared from local Codex and Claude Code
  rollouts: 9 `correction`, 16 `failure_fix_verify`, 3 `multi_scope`,
  1 `decision_no_error`, 1 `negative`. The manifest passed all required strata,
  deleted no sessions, and found no residual secret patterns after redaction.
* A hosted OpenAI-compatible model (`bailian/deepseek-v4.1-flash`, the configured
  extraction model) produced the A1/B/C1/C2 candidates. A1/B/C1 come from the
  same run; C2 was regenerated after existing-memory enrichment. One retry was
  allowed per failed response.

### C2 is now a valid existing-memory arm

The previous pilot left 29/30 sessions with an empty `existing_memories` list,
so C2 was mostly a repeat of C1. The second pass exported the store read-only,
ranked memories with offline TF-IDF lexical retrieval, and excluded memories
created on or after the session's own date to avoid injecting that session's
own outcome back into the context.

* 27/30 sessions received related memories (110 associations total; median 4,
  maximum 8).
* The three empty sessions are two October sessions that predate every stored
  memory and the one-sentence negative control.
* Existing memories remain context only. They are never counted as independent
  evidence for a candidate.

### A0 now has a production baseline

A0 was collected by running the production `memvault-cli extract` hook path
against a reconstructed prose transcript, with a scratch database so the real
store was never written. The friction gate was disabled only for baseline
collection (`MEMVAULT_HOOK_EXTRACT_MIN_FRICTION=0`); the transcript was bounded
to the same tail budget the hook uses.

* 30/30 runs succeeded, producing 74 baseline candidates.
* Production output does not carry evidence quotes. A0 candidates therefore
  cannot pass the Inbox grounding gate without a separate attribution step, and
  `grounded`/`supported` are recorded as not evaluable for A0.

### Grounding recompute (2026-12-14)

Candidate reports can be assembled from several runs, so a stored
`grounded`/`evidence_problems` value may be stale even when the evidence list is
correct. `reground` rechecks each quote against the original session turns and
writes every change to a separate audit file:

* a quote found in the declared turn stays as-is;
* a quote found in exactly one other turn is retargeted and recorded;
* a quote found in several turns is rejected as ambiguous;
* a model candidate with no evidence is `unresolved`;
* an A0 candidate with no evidence stays `grounded=null` and is not evaluable.

It never silently repairs a quote. On the 30-session pilot it changed 8 model
candidates from `false` to `true`, changed none in the other direction,
retargeted no quotes, and left one model candidate unresolved (missing
evidence). All 74 A0 candidates remain not evaluable because production output
carries no quotes. Human annotation and scoring must use the regrounded candidate
file and the regenerated blind template.

### Assistant pre-annotation (not human labels)

| Arm | Runs | Error runs | Candidates | Pre-annotated valuable | Precision | Candidates per valuable |
|-----|------|-----------|------------|------------------------|-----------|--------------------------|
| `a0` production | 30 | 0 | 74 | 45 | 0.61 | 1.64 |
| `a1` user prose | 30 | 2 | 18 | 10 | 0.56 | 1.80 |
| `b` + corrections | 30 | 7 | 17 | 9 | 0.53 | 1.89 |
| `c1` + tool evidence | 30 | 8 | 15 | 2 | 0.13 | 7.50 |
| `c2` + existing memories | 30 | 6 | 19 | 14 | 0.74 | 1.36 |

The directional signals are:

* **A0 found far more candidate value than any experiment arm.** It also has
  the advantage of a different, recall-oriented production prompt and no
  evidence schema, so this is not a controlled prompt comparison. It does show
  that the existing extractor is not obviously short of material.
* **B adds a small amount over A1.** Estimated 4 B claims are not present in A1;
  the rest overlap. This is the cheapest place to improve the current extractor.
* **C1 is the weakest arm.** Tool/failure context mostly produced repo facts,
  code structure and workflow restatements. Only 2/15 were pre-annotated as
  valuable, and both also appear in another arm.
* **C2 improves precision but not much unique recall.** 14/19 were pre-annotated
  as valuable, but most overlap A1 or A0. Estimated 3 C2 claims are absent from
  A0 (Finance/MemVault task separation, the git orphan-branch lesson, and the
  release version guard), and the first two are the clearest genuinely new
  memories.

### Interpretation

The evidence does **not** yet justify a second review pipeline. The current
bottleneck is not "the extractor sees too little context"; it is evidence
attribution and precision. The next iteration should:

1. Attach locatable evidence to the production extractor's output.
2. Add correction-adjacent context to the existing extract path (the B signal).
3. Keep C2-style existing-memory retrieval for relation judgement, but do not
   treat it as a recall source or as independent evidence.
4. Complete blind human annotation before freezing thresholds.

The private assistant-preannotation file is explicitly marked
`human_confirmed: false`. It must not be scored as human data.

### Human calibration (2026-12-14, n=20)

A human labelled five candidates from each of `a1`, `b`, `c1` and `c2`. This is
a rubric-calibration subset, not the final score. It changed how three fields
must be interpreted:

* `supported` asks whether **any authorized evidence in the case** entails the
  claim. A model citation that points at assistant prose while the user's own
  turn is visible is a citation-quality problem, not automatically
  `supported=false`.
* `valuable` asks whether the statement itself is worth remembering. A true but
  duplicated or source-known statement can remain `valuable=true`; it is
  excluded from incremental value by `duplicate` and `source_known` instead.
* `duplicate` means "already covered by another candidate or an existing
  memory". `duplicate=true` is valid only with `relation=duplicate`; it is not
  a synonym for "already present in repository docs" (that is `source_known`).

Results on the calibration subset:

* `grounded`: human 20/20, assistant 20/20.
* `supported`: human 20/20, assistant 14/20. On all six disagreements the human
  label was consistent with the case context; the assistant had conflated
  citation quality and one-off facts with lack of support.
* `scope_correct`: the human caught two proposals stamped with an import
  bucket name instead of the real project that the assistant had passed.
* `valuable`: human 19/20, assistant 10/20. Three disagreements were
  source-known claims, three were cross-candidate duplicates, and three were
  assistant over-strictness.
* After excluding four cross-candidate duplicates and three source-known
  claims, the 20 candidates contain **12 unique new valuable claims**; two of
  those still need a scope correction, leaving **10 safe unique new valuable
  claims**.

Per-arm counts are from the five sampled candidates per arm, not the full arm:
`a1` 3 unique / 2 safe, `b` 4 / 4, `c1` 2 / 2, `c2` 3 / 2. This calibration
was not the final score; the full pilot is reported below.

`source_known` was added to the annotation schema and scoring report after this
calibration. The harness now reports `unique_new_valuable` and
`safe_unique_new_valuable` separately from raw `valuable`.

### Full human pilot (2026-12-14)

The 30-session pilot was labelled after the gate was frozen. The human run
covered all candidates in `a1`, `c1` and `c2`, 14/17 in `b`, and 22/74 in
`a0`; `a0` is a recall reference and does not participate in the gate. Three
`b` rows remained unlabelled, and seven of its `source_known` fields were left
blank. The `strict .. loose` ranges below reflect that uncertainty: strict
counts only explicit `source_known=false`, while loose treats an unanswered
field as false.

| Arm | Labelled / candidates | Unique new valuable | Safe unique new valuable |
|-----|----------------------:|--------------------:|-------------------------:|
| `a1` user prose | 18 / 18 | 3 .. 8 | 2 .. 6 |
| `b` + corrections | 14 / 17 | 6 .. 8 | 6 .. 8 |
| `c1` + tool evidence | 15 / 15 | 2 .. 2 | 2 .. 2 |
| `c2` + existing memories | 19 / 19 | 3 .. 10 | 2 .. 8 |

Evidence rates, computed over answered rows:

| Arm | Grounded | Supported | Scope correct | Overgeneralized |
|-----|---------:|----------:|--------------:|----------------:|
| `a1` | 1.00 | 1.00 | 0.88 | 0.12 |
| `b` | 1.00 | 1.00 | 0.90 | 0.10 |
| `c1` | 1.00 | 1.00 | 1.00 | 0.00 |
| `c2` | 1.00 | 1.00 | 0.94 | 0.12 |

The frozen safety gate required scope ≥0.95 and overgeneralization ≤0.05.
`b` failed both. It did clear the incremental-count gate (6–8 safe claims vs a
minimum of 3), but its precision (0.43–0.57 against a 0.50 minimum) and review
burden (1.75–2.33 candidates per safe claim against a 2.0 maximum) sit on
opposite sides of their thresholds once the unresolved `source_known` fields are
taken into account. `c1` and `c2` found only 2 safe claims each under the strict
count and did not beat `b`.

**Decision:** do not add a separate review phase. Improve correction-adjacent
context in the existing extractor instead. The project continues to store
memories, with reusable procedures remaining a `procedure` memory type rather
than a skill library.

#### Scope root cause and fix

All four scope failures had the same cause: the model echoed the import bucket
as `scope.project`. The session had no independent project hint, so the harness
accepted the bucket name as the project scope. This was a scope-stamping bug,
not a model failure to understand the evidence.

The importer now records `import_label` separately, derives `project_hint` from
the rollout's `cwd` records and `<cwd>` / `<root>` context, and sets `project`
to that hint rather than the import label. Candidate normalization also repairs
a project that is empty or exactly equal to the namespace/import label. A
read-only replay of the four failing candidates after the fix stamped all four
with the real project name and marked them `scope_repaired=true`.

This replay verifies the mechanism, not the final score. A targeted retest is
still required on the three unlabelled `b` rows plus fresh sessions before the
scope and overgeneralization gates can be considered passed.

#### Inbox precheck follow-ups

Extraction now recognizes the Codex desktop
`<external_automation_run>` envelope, including the
`<external_automation_run><heartbeat>` form that the earlier `<heartbeat>`-only
filter missed. Real user text appended after the closing envelope is retained;
only the scheduler instructions are removed.

Hook extraction also checks each candidate before it becomes an Inbox draft. The
check is deliberately lexical and bounded: it reads conventional project root
instruction files and up to 64 Markdown files under `docs/` (four directory
levels, 256 KB per file, 4 MB total), skips symlinks and dependency/build
directories, and requires at least 16 normalized characters plus either exact
containment or trigram recall ≥ 0.88. A hit is skipped rather than approved, and
the check runs only when the hook payload carries a trustworthy project `cwd`.
Repeated claims continue to be stopped by the existing delta-write duplicate
gate before insertion. This is a precision filter, not evidence that a memory is
supported or appropriately scoped; the targeted pilot retest remains required.

#### Production B context

The production extraction path now carries the B-arm mechanism forward without
reopening a separate review pipeline. A lexical correction check runs over the
user turns in the bounded hook window. When a user turn looks like a correction,
the immediately adjacent assistant prose is added with an explicit
`Assistant context (not evidence; included only beside a user correction):`
label. The extraction system prompt says that this context may only disambiguate
what the user corrected and may never be used as evidence or as the sole source
of a memory.

Assistant context is still excluded when it is unrelated to a correction, when
the correction turn contains credential-shaped text, or when the assistant turn
itself is sensitive. It does not increase the reported user-turn count. When an
oversized context must be trimmed, correction turns and their labeled windows
are retained before older ordinary user turns; the remainder is cut at a
character boundary. This implementation is intentionally deterministic and
does not add another model call.

## Filling the A0 and C2 sources

The generator never invents production-extractor output or existing memories.
Use `memory_review_sources.py` to collect both, keeping every private artifact
outside the repository.

Export the real store read-only. This file is sensitive even after redaction;
do not place it in the checkout.

```bash
mkdir -p ~/.memvault/experiments/memory-review

target/debug/memvault-cli export --format json \
  --output ~/.memvault/experiments/memory-review/memories.json
```

Attach date-bounded lexical retrievals for C2. `--candidates` is optional; it
accepts either the generator's report JSON or a JSONL file and only broadens
the retrieval query. Memories created on or after a session's own date are
excluded so the session's extraction outcome cannot become its own context.

```bash
python3 docs/experiments/memory_review_sources.py enrich-existing \
  --sessions ~/.memvault/experiments/memory-review/curated-sessions.jsonl \
  --memories ~/.memvault/experiments/memory-review/memories.json \
  --candidates ~/.memvault/experiments/memory-review/candidates.json \
  --out ~/.memvault/experiments/memory-review/curated-sessions-c2.jsonl
```

Collect A0 from the production `extract` hook path. The command always writes
to the supplied scratch database, under the private work directory by default;
never point `--scratch-db` at the real store. Build the binary first
(`cargo build --bin memvault-cli`). `--min-friction 0` exists only for baseline
collection.

```bash
python3 docs/experiments/memory_review_sources.py baseline \
  --sessions ~/.memvault/experiments/memory-review/curated-sessions-c2.jsonl \
  --out ~/.memvault/experiments/memory-review/curated-sessions-c2-a0.jsonl \
  --memvault-bin target/debug/memvault-cli \
  --work-dir ~/.memvault/experiments/memory-review/a0-work \
  --scratch-db ~/.memvault/experiments/memory-review/a0-scratch.db
```

A0 candidates come from the production human-readable extractor output and do
not contain evidence quotes. They are useful as a recall baseline, but cannot
enter an Inbox until a separate attribution step locates supporting evidence.
Existing memories attached for C2 are context only and are never independent
evidence.

## A0 attribution prototype (read-only)

`memory_review_attribution.py` narrows the manual search for A0 evidence. For
each candidate it lexically ranks user statements and tool results from the
same sanitized session, and reports the best snippets plus alternatives. It
never edits the candidate file, never writes to the database and never sets
`grounded=true`.

The output statuses are deliberately weak claims:

* `located` — the snippet shares enough terms to be worth reading;
* `weak` — there is a partial match, but below the score gate;
* `not_found` — no eligible user statement or tool result matched;
* `skipped_existing_evidence` — the candidate already carries a quote.

`supported` and `scope_correct` stay unset. A located snippet is a lead, not
proof that the quote supports the memory. User-role host instructions
(`AGENTS.md`, environment context) are excluded, and snippets containing
heartbeat/automation markers are flagged rather than treated as personal
preferences.

```bash
python3 docs/experiments/memory_review_attribution.py \
  --candidates ~/.memvault/experiments/memory-review/pilot30-hub-v4-candidates-regrounded.json \
  --sessions ~/.memvault/experiments/memory-review/curated-sessions-c2-a0.jsonl \
  --out ~/.memvault/experiments/memory-review/pilot30-a0-attribution.json \
  --jsonl-out ~/.memvault/experiments/memory-review/pilot30-a0-attribution.jsonl \
  --arms a0
```

On the 30-session pilot (score gate 0.35), 29/74 A0 candidates were `located`,
44 were `weak` and 1 was `not_found`. Ten located rows were flagged as
possible automation instructions; all ten point at one heartbeat tool result
that ten candidates reused. That is evidence that the production baseline
conflates automation instructions with user preferences/facts, not evidence
that those memories are valid. These counts are a triage signal only; every
row still needs human review.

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
  --label imported-bucket --environment local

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

# 2. Recompute grounding against the source sessions and audit every change.
python3 docs/experiments/memory_review_increment.py reground \
  --candidates /private/path/candidates.json \
  --sessions /private/path/sessions.jsonl \
  --out /private/path/candidates-regrounded.json \
  --audit-out /private/path/regrounding-audit.json

# 3. Emit annotation rows (JSONL) from the regrounded candidates.
python3 docs/experiments/memory_review_increment.py template \
  --candidates /private/path/candidates-regrounded.json \
  --out /private/path/annotations.jsonl \
  --blind

# 4. Score completed annotations against the same regrounded candidates.
python3 docs/experiments/memory_review_increment.py score \
  --candidates /private/path/candidates-regrounded.json \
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

* Only synthetic or sanitized sessions may be committed. The fixture in this
  repository is synthetic.
* Raw transcripts, user identifiers, hostnames, database paths, credentials
  and private project names stay outside the repository.
* Generated candidates, annotations and reports live in a private path.
* API keys are read from environment variables (`REVIEW_EVAL_API_KEY`,
  `MEMVAULT_LLM_EXTRACTION_API_KEY` or `OPENAI_API_KEY`), never from files in
  the repository.

## Implementation

`memory_review_increment.py` is stdlib-only and has four commands:

* `generate` — builds arms, calls the model and writes candidate JSON;
* `reground` — rechecks evidence against the source sessions and writes both
  corrected candidates and a grounding audit;
* `template` — emits an annotation JSONL template;
* `score` — joins annotations and writes the report.

Annotation and scoring should always use the regrounded candidate file: a stale
`grounded=false` would otherwise be counted as a model error even when the quote
is valid.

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

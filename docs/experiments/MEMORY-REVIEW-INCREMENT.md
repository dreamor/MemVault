# Memory Review Increment Experiment

Status (2026-12-18): [v6.2 task outcomes and scale](#v62-task-outcomes-and-scale) separates first checks, final task outcomes and retry time. Automatic Inbox suppression remains offline.

Earlier status (2026-12-16): **Offline only.** The [v4.3 historical replay](#v43-historical-replay)
recovered global context for 13/30 sessions, but no verified same-scope targets.
Do not enable Inbox gating. Collect scoped snapshots before the frozen holdout.

Earlier status: **offline harness plus completed human pilots (2026-12-14). The pilots
selected the cheaper B direction — improve correction-adjacent context in the
existing extractor — and rejected a separate review stage. B's correction-
context behavior is implemented in the production LLM path. A targeted
25-session retest retained the incremental-recall signal but still failed the
precision, support and review-burden gates, so B is not production-ready.**
This remains an offline experiment; only the bounded context handling and the
grounding/dedup fixes below have been promoted. A post-run candidate audit now
adds lexical relation clustering, current-source conflict checks and claim
support-risk flags. A controlled 25-session v3 replay exercised these checks:
the relation and source checks found real problems. An independent relabel of
the 42 non-P0 rows found one possibility-to-actuality widening miss; a generic
modal guard moved it back to `review_required` without retuning the coverage
thresholds. Failure attribution showed that the P0 review sample was
risk-enriched: B had 9/15 evidence-risk rows there but 0/8 in the independent
non-P0 sample, which is too small to clear the gate. B still fails the
overgeneralization and review-burden gates on the observed sample, and the
lexical score remains a review pre-filter, not an Inbox gate.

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
  as valuable, but most overlap A1 or A0. An estimated three C2 claims were absent from A0.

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

#### Targeted retest (2026-12-14)

A private targeted retest replayed 25 sessions (7 correction, 12
failure→fix→verify, 1 decision-without-error, 4 uncategorized, 1 negative) and
produced 39 candidates under the A1 and B contexts. The user reviewed the
assistant pre-annotation set and explicitly accepted it as the working
annotation; this is not an independent row-by-row human relabel.

| Metric | A1 | B | Gate |
|--------|----:|---:|-----:|
| Candidates | 18 | 21 | — |
| Valuable precision | 0.444 | 0.476 | ≥ 0.50 |
| Safe unique new memories | 6 | 4 | — |
| B safe increment over A1 | — | 4 | ≥ 3 |
| Grounded | 0.944 | 1.000 | = 1.00 |
| Supported | 0.833 | 0.762 | ≥ 0.90 |
| Scope correct | 0.944 | 1.000 | ≥ 0.95 |
| Overgeneralized | 0.000 | 0.000 | ≤ 0.05 |
| Duplicate rate | 0.000 | 0.714 | — |
| Candidates per unique new memory | 2.25 | 5.25 | ≤ 2.0 |

The scope and overgeneralization failures from the 30-session pilot did not
recur, and B still found four safe claims that A1 did not. B nevertheless fails
the precision, supported and review-burden gates, so the retest does **not**
promote B to production. The dominant failure modes were:

* assistant explanations (especially inferred root causes) being treated as
  evidence;
* a final fix being described incorrectly even though a supporting quote was
  locatable;
* old distribution/install policies that the current repository docs had
  already superseded; and
* user-level preferences stamped with a project namespace.

Two production fixes landed from this retest. First, the LLM extractor now
parses an evidence list on every model candidate and validates each quote
against the non-assistant portion of the context. Assistant-labelled sources,
assistant-only quotes, and evidence-free candidates are dropped whenever an
assistant block is present. Second, delta-write dedup now tokenizes CJK prose by
character instead of as one unspaced token, improving same-claim matching while
retaining the ordered-token guard for role-reversed facts. A fresh targeted run
is still required before changing the experiment status to passed.

The harness now applies the same role boundary retrospectively. Regrounding the
39 existing candidates rejected four candidates whose only quotes came from
assistant prose (three B rows and one A1 row). Replaying the score after
dropping those candidates moves B's valuable precision to exactly 0.50 but
leaves supported at 0.833 and review burden at 4.5 candidates per safe unique
claim, so the result is still below the support and burden gates. This replay
only measures the filter against already-labelled candidates; it is not a new
model run and does not validate recall after the schema change.

#### Fresh evidence-role rerun (2026-12-14, AI pre-annotation)

A fresh run used the same 25-session targeted sample and the same model as the
earlier retest, but with the new evidence-role prompt and schema. The first
attempt retained the harness's 2,000-token completion default; 21 of 50 cells
then exhausted the budget on reasoning tokens and produced empty or truncated
JSON. A second run with an 8,000-token completion budget completed all 50 cells
with zero errors and produced 63 candidates (A1 26, B 37). Regrounding left one
B candidate unresolved for missing evidence; the rest were grounded.

The rows were reviewed by an assistant pre-annotation pass, not by an
independent human label pass. Claims already stated in current repository
documentation or code were marked `source_known`; claims whose historical
Atlas-Cli installer/publish policy has since been superseded by the npm-based
documented policy were marked not valuable, so they cannot inflate incremental
value. The user subsequently reviewed and accepted the AI pre-annotation as
the working annotation; this is recorded privately as
`user_accepted_assistant_preannotation=true` with
`row_by_row_human_relabel=false`, **not** as `human_confirmed=true`. After
dropping the one ungrounded candidate:

| Metric | A1 | B | Gate |
|--------|----:|---:|-----:|
| Candidates | 26 | 36 | — |
| Valuable precision | 0.615 | 0.639 | ≥ 0.50 |
| Safe unique new memories | 4 | 4 | — |
| B safe increment over A1 | — | 4 | ≥ 3 |
| Grounded | 1.000 | 1.000 | = 1.00 |
| Supported | 0.923 | 0.861 | ≥ 0.90 |
| Scope correct | 0.962 | 1.000 | ≥ 0.95 |
| Overgeneralized | 0.077 | 0.139 | ≤ 0.05 |
| Duplicate rate | 0.038 | 0.500 | — |
| Source-known rate | 0.462 | 0.500 | — |
| Candidates per safe unique memory | 5.2 | 9.0 | ≤ 2.0 |

B again clears the incremental-count signal (four safe claims absent from A1)
but fails supported, overgeneralization and review burden; A1 also fails the
same safety and burden gates. The evidence-role schema fixes the specific
assistant-quote path, but it does not yet turn a locatable citation into a
supported, current, non-redundant memory. The dominant remaining failure modes
are historical project state being restated as current policy, source-known
project facts being re-emitted, inferred causal claims, and heavy semantic
overlap between B and A1. A further fresh run is not justified until relation
filtering, current-state/source-known handling and cross-arm semantic dedup are
strengthened.

#### Post-run candidate audit and controlled v3 replay

The v2 result showed three separate problems that a higher `grounded` rate
cannot solve. The harness now has an `audit` stage between `reground` and
`template`. It is deterministic, stdlib-only and never drops a candidate:

1. **Cross-candidate relations.** Same-session candidates are compared with
   normalized English/CJK tokens. Exact evidence plus high lexical overlap, or
   high paraphrase overlap in the same scope and memory type, marks the later
   candidate as `semantic_duplicate` with a `duplicate_of` target. Similar
   claims under different scopes become `scope_variant` and are not merged;
   related but non-equivalent claims can become `complement`. This is a
   lexical screen, not an embedding or entailment judgement.
2. **Current-source conflict.** `memory_review_sources.py collect-current`
   snapshots readable repository docs and optional `git ls-files` state.
   The audit marks a candidate `source_known` when it already matches a source,
   and `source_conflict` when a high-topic-overlap source expresses the
   opposite polarity or marks the old behavior as superseded. A conflict is a
   review flag, never an automatic correction.
3. **Claim-support risk.** Each candidate sentence is compared with its
   authorized quotes after removing a leading qualifier already represented by
   `scope`. Commas no longer split a claim, path/identifier components are
   matched separately, and a claim token can match inside a longer URL or code
   token. Low lexical coverage, missing concrete identifiers, causal/universal
   wording absent from the quote, and narrow polarity mismatch produce
   `review_required` or `high_risk`. A model-written `supports` note can bridge
   languages for review, but it is not independent evidence and can never yield
   `plausible`. These labels are explicitly marked `not_entailment`; they are a
   pre-filter for human review, not a claim that the model has proved support.

The prompt schema is now v3: every memory must be one claim, each evidence item
may carry a `supports` note naming the exact claim part it establishes, and the
model is told not to infer causes, turn questions into decisions, universalize
one occurrence, or widen project scope. It is also told to write the claim in
the same language as the quote rather than translating it, so quote-support
review does not fail merely because the model changed languages.

The score report keeps the original human-label metrics and adds
`audit_clear_supported_rate`, `audit_clear_safe_unique_new_valuable_count` and
an audit review-burden metric. `audit_clear_for_inbox` requires grounded
evidence, no semantic duplicate, no current-source conflict or source-known
match, and no high-risk/review-required claim-support flag. Existing older
candidate files without audit fields remain readable, but they should be
re-audited before any new gate decision.

`score` also writes a `claim_support_eval` block with aggregate confusion
matrices for `all_answered` and `p0_human_reviewed`. Each matrix records the
risk definition, frozen thresholds, status counts, high-risk precision,
risk-items-outside-`plausible`, and annotation provenance counts. It contains
no candidate text or IDs, and it skips rows missing any of `supported`,
`overgeneralized` or `scope_correct` rather than treating an unanswered field
as a failure.

A controlled v3 replay ran on the same 25-session targeted sample with `A1` and
`B`, the same model and the v3 prompt. All 50 model calls completed without an
error and produced 69 candidates (A1 33, B 36). Regrounding left all 69
grounded, with no unresolved evidence. The deterministic audit then found 11
cross-candidate semantic duplicates, 11 source-known claims and two
source-conflict claims. The claim-support heuristic was much more conservative:
13 candidates were `high_risk`, 55 were `review_required`, and only one was
`audit_clear_for_inbox`.

The user reviewed all 27 P0 rows, edited eight rows, and accepted the AI
pre-annotation for the remaining fields. This is recorded as a P0 review plus
AI acceptance, not as an independent row-by-row relabel of all 69 candidates;
`human_confirmed` therefore remains false. The resulting comparison is:

| Metric | A1 | B | Gate |
|--------|----:|---:|-----:|
| Candidates | 33 | 36 | — |
| Valuable precision | 0.879 | 0.889 | ≥ 0.50 |
| Safe unique new memories | 12 | 11 | — |
| B safe increment over A1 | — | 11 | ≥ 3 |
| Grounded | 1.000 | 1.000 | = 1.00 |
| Supported | 0.818 | 0.750 | ≥ 0.90 |
| Scope correct | 1.000 | 0.972 | ≥ 0.95 |
| Overgeneralized | 0.030 | 0.083 | ≤ 0.05 |
| Duplicate rate | 0.212 | 0.472 | — |
| Source-known rate | 0.212 | 0.167 | — |
| Candidates per unique new memory | 2.06 | 2.25 | ≤ 2.0 |
| Audit-clear safe unique new memories | 0 | 0 | — |

B clears the incremental-count gate again (11 safe unique claims absent from
A1) and its valuable precision and scope rates are acceptable. It still fails
the supported gate, the overgeneralization gate and the review-burden gate; A1
fails supported and burden as well. The run therefore does **not** justify
promoting B or the session-review path to production.

The claim-support filter was then calibrated on the same 69 candidates without
calling the model again. The changes above reduced over-escalation while
keeping every observed risk item out of `plausible`:

| Audit status | Before | Calibrated |
|--------------|-------:|-----------:|
| `high_risk` | 13 | 3 |
| `review_required` | 55 | 50 |
| `plausible` | 1 | 16 |
| `audit_clear_for_inbox` | 1 | 7 |

The P0 confusion matrix is more informative than the overall totals because
the 27 P0 rows were the ones the user actually checked:

| P0 label group | Before: high / review / plausible | Calibrated: high / review / plausible |
|----------------|-----------------------------------|---------------------------------------|
| Risk (`supported=false` or `overgeneralized=true` or `scope_correct=false`) | 5 / 10 / 0 | 3 / 12 / 0 |
| Non-risk | 8 / 4 / 0 | 0 / 11 / 1 |

All 15 risk candidates remain outside `plausible`; the three calibrated
`high_risk` items are all P0 risk items. Across all 69 rows, 16 are
`plausible` and none of them is a risk item. However, only 27 rows were
human-checked; the remaining rows and fields were accepted from AI
pre-annotation (`human_confirmed=false`). This is calibration evidence, not
independent validation.

Re-scoring with the calibrated audit changes only the audit-derived metrics:
`audit_clear_safe_unique_new_valuable_count` is A1=1 and B=2, so B's
audit-clear increment is 2 rather than the 11 safe unique claims found by the
broader human-label metric. The model-output support, overgeneralization and
review-burden gates are unchanged. The calibration therefore makes the
pre-filter less noisy, but it does not make the run production-ready and does
not turn lexical coverage into entailment.

Two audit results are actionable. First, the cross-arm semantic relation and
current-source checks found concrete duplicates, repository-known claims and
one current-state conflict that the v2 output had mixed into the pool. Second,
the initial claim-support score marked almost every compound but lexically
paraphrased claim as `review_required`; the calibrated version removes that
observed over-escalation but is still tuned on the same P0 sample. It remains a
review pre-filter, not an entailment judge. Before any Inbox use, the next step
must be independent labels on a held-out sample (or a complete row-by-row
relabel), with the threshold frozen in advance. An independent relabel of the
42 non-P0 rows is recorded below. It exposed and fixed one real modality miss,
but it is not a fresh-session holdout: the thresholds had previously been
calibrated on accepted AI labels for those same rows. A fresh model/session run
alone will not fix that measurement limitation.

#### Independent holdout relabel (2026-12-15)

The 42 non-P0 v3 candidates were exported in a blind sheet with the AI
pre-annotation, arm, tier, audit status and block reasons hidden. The returned
file contained 42 unique candidate IDs and matched the expected non-P0 set
exactly: zero missing and zero extra rows.

The annotator stopped early on 27 rows: 15 were not valuable, 15 were already
covered (`duplicate=true`), and three satisfied both conditions. Stopping is a
valid label for this rubric and those rows are excluded from claim-support
confusion counts. The remaining 15 rows had complete evidence fields:

* `supported=true`: 15/15;
* `scope_correct=true`: 15/15;
* `overgeneralized=true`: 1/15.

One row exhibited possibility-to-actuality widening. The previous lexical audit rated it
`plausible`. The harness now detects possibility markers in the evidence
(`can`, `may`, `could`, `可以`, `可能`, and related forms) combined with
actuality markers in the claim (`is used to`, `用于`, and related forms), and
emits `possibility_narrowed_to_actuality`. The candidate becomes
`review_required`. No coverage threshold was changed for this row; the guard is
generic and covered by a unit test.

After the guard, the holdout and combined confusion matrices are:

| Evaluated rows | Status | Before (risk / non-risk) | After (risk / non-risk) |
|----------------|--------|--------------------------|--------------------------|
| 42-candidate holdout (15 complete) | `high_risk` | 0 / 0 | 0 / 0 |
| | `review_required` | 0 / 8 | 1 / 8 |
| | `plausible` | 1 / 6 | 0 / 6 |
| All complete rows (27 P0 + 15 holdout = 42) | `high_risk` | 3 / 0 | 3 / 0 |
| | `review_required` | 12 / 19 | 13 / 19 |
| | `plausible` | 1 / 7 | 0 / 7 |

Before the fix one risk item was in `plausible`; after it none are, while the
three `high_risk` items remain true risks. The holdout therefore found a real
gap in the lexical pre-filter, but also demonstrates why the filter is not an
entailment judge: it needed a hand-reviewed counterexample to expose the rule.

Replacing the accepted AI labels for the 42 rows with this independent relabel
changes the A1/B comparison as follows. The 27 P0 rows are still P0 review plus
accepted AI fields, so the whole run is not a complete independent relabel and
`human_confirmed` remains false. The 42 returned rows also carry
`human_confirmed=false` because `source_known` was left unanswered; the fields
used in the claim-support matrix are complete, but the run must not be described
as fully human-confirmed.

| Metric | A1 | B | Gate |
|--------|----:|---:|-----:|
| Candidates | 33 | 36 | — |
| Valuable precision | 0.667 | 0.694 | ≥ 0.50 |
| Supported | 0.700 | 0.625 | ≥ 0.90 |
| Scope correct | 1.000 | 0.958 | ≥ 0.95 |
| Overgeneralized | 0.105 | 0.130 | ≤ 0.05 |
| Duplicate rate | 0.450 | 0.643 | — |
| Unique new valuable | 9 | 12 | — |
| Safe unique new valuable | 4 | 7 | — |
| Audit-clear safe unique new valuable | 0 | 2 | — |
| Candidates per unique new valuable | 3.67 | 3.00 | ≤ 2.0 |

B still clears the incremental-count signal and its valuable precision and scope
rates pass, but it fails the support, overgeneralization and review-burden
gates. Only two B candidates survive the full audit. The run therefore still
does **not** justify opening an Inbox gate or promoting a separate session-review
pipeline.

The measurement caveat is important: this was an independent relabel of the
same candidate rows whose AI labels had previously been used to calibrate the
thresholds, not a fresh-session holdout. It is useful as an adversarial check
of the pre-filter and as a correction to the model-output metrics, but it does
not establish generalization. A new held-out set of sessions and candidates is
still required before any production decision.

#### Failure attribution and v4 prompt (2026-12-15)

The 27 P0 rows were priority-selected for human review and are therefore
risk-enriched; they are not a random sample of model output. The independent
non-P0 sample must be reported separately. On the v3 annotations:

| Sample | Arm | Fully evaluable | Evidence-risk rows | Audit-clear candidates |
|--------|-----|----------------:|-------------------:|-----------------------:|
| Priority P0 | A1 | 12 | 6 | 0 |
| Priority P0 | B | 15 | 9 | 0 |
| Independent non-P0 | A1 | 7 | 1 | 4 |
| Independent non-P0 | B | 8 | 0 | 2 |

The pooled B `supported=0.625` is therefore a stress-sample rate, not a
population estimate. The independent B sample had no observed evidence risk,
but only eight rows were fully evaluable, so it is far too small to clear the
safety gate. The new `score` output includes a `non_p0_answered` confusion
matrix next to `all_answered` and `p0_human_reviewed`, so future reports cannot
silently turn a sample-mix artifact into a gate estimate.

All nine B risks in the P0 sample fell into recurring generation patterns:

* three promoted one observation or one request into a universal rule;
* two imported later assistant plan detail that the cited user turn did not state;
* one added an unsupported interpretation;
* one inflated a request with an unstated contrast or motive;
* one converted a negative evidence rule ("do not use X as evidence") into a
  positive prescription ("must use Y");
* one inferred a concrete path from partial logs.

The next experiment prompt is version `memory-review-increment-v4`. It adds a
quote-closed atomic-claim rule: every path, contrast, purpose, causal link,
universal quantifier, mandatory step and implementation detail must be stated
by the cited quote, and user requests may not be merged with assistant-proposed
plan details. The compact profile carries the same rule. This is an offline
prompt change only; the production extractor prompt is not changed until a new
session sample validates it.

The obvious remaining burden problem is duplication. In the independent B
sample, 10 of 21 candidates were semantic duplicates and 11 were marked
duplicate by the annotator; six were source-known and only two passed the full
audit. Duplicate suppression must happen before review in the next run, but it
will be evaluated as part of that run rather than inferred from these 21 rows.

#### Fresh-session holdout v4 (2026-12-16)

A 40-session fresh holdout (including 2 negative controls) compared A1, the
current extraction context, against B, which adds the user correction and the
failure/fix/verification window. Both arms used the frozen v4 prompt, model and
thresholds; no threshold was tuned on this sample. All 101 candidates were
annotated (47 A1, 54 B). P0 rows were reviewed first, and seven ambiguous rows
were re-checked before scoring: four `source_known` flips and one cross-arm
duplicate were applied. The duplicate shared its session, turn and quote with
its A1 twin, so it is excluded from B's increment.

| Metric | A1 | B | Frozen gate |
|--------|----|---|-------------|
| Candidates | 47 | 54 | n/a |
| Valuable precision | 0.447 | 0.296 | descriptive |
| Supported | 1.000 | 1.000 | >= 0.90 (pass) |
| Scope correct | 0.957 | 0.963 | >= 0.95 (pass) |
| Overgeneralized | 0.043 | **0.148** | <= 0.05 (B fails) |
| Duplicate rate | 0.532 | 0.556 | descriptive |
| Source-known count | 31 | 25 | descriptive |
| Unique new valuable | 4 | 5 | descriptive |
| Safe unique new valuable | 3 | 5 | descriptive |
| Audit-clear safe unique | 0 | 1 | descriptive |
| Candidates per unique new valuable | 11.75 | **10.8** | <= 2.0 (B fails) |

B found **5 safe unique new valuable memories** against A1's output (the
incremental gate is >= 3), including **1 audit-clear** candidate. Both arms
returned no candidates on the two negative-control sessions
(`no_op_accuracy = 1.0`). However, B failed two frozen gates:
overgeneralization at 14.8% versus <= 5%, and review burden at 10.8 candidates
per safe unique new memory versus <= 2.0. The production extractor, the Inbox
path and the Stop hook remain unchanged, and no separate review stage is added.

The dominant B failure mode is a single event or request promoted to a durable
rule. The next round should test a one-off-versus-durable check before
generation or as a post-filter, on a new sample; it must not be tuned against
this holdout. The `source_known` rate is also not a repository-document hit
rate: the annotator used it as "already covered", and the field correlates
almost perfectly with the human duplicate label. Repository-document hits must
be read from the automatic source audit plus the small manual re-check.

All annotation files, session fixtures and candidate text remain private under
`~/.memvault/experiments/memory-review/`; only the aggregate counts above are
recorded in the repository.

## v4.1 development recheck (2026-12-16)

The 103 merged dev30 rows cover A1, v4 and v4.1. The 19 filtered rows are
part of v4, not another sample. All 20 rechecks accepted AI preannotation;
four had field edits (three dropped rows changed to valuable/durable, one
retained row to not valuable/one-off). None rechecked v4.1. This is screening,
not independent human ground truth.

Historical `score_candidates` results with standalone labels:

| Arm | Rows | Valuable | Unique | Safe unique | Audit-clear safe | Overgeneralized | Rows/unique |
|---|---:|---:|---:|---:|---:|---:|---:|
| A1 | 32 | 26 | 18 | 14 | 1 | 9.4% | 1.78 |
| v4 | 33 | 23 | 13 | 12 | 5 | 9.1% | 2.54 |
| v4 filtered | 19 | 15 | 8 | 8 | 5 | 0% | 2.38 |
| v4.1 prompt | 38 | 24 | 9 | 7 | 6 | 0% | 4.22 |

**Reject the separate durability filter.** It kept 14 durable and five one-off
rows, dropping eight durable and six one-off rows. Precision 73.7%, recall
63.6%, accuracy 60.6% vs 66.7% keeping everything. All three overgeneralizations
were removed, but audit-clear safe yield stayed at five. Seven dropped rows
were safe by labels alone, four by the harness. Retain v4.1 as the preferred
experiment and v4 as challenger, not as production defaults.

The historical simulation (19/13, 10/8, 14/9 rows per unique for v4,
filtered and prompt) used labels and automatic flags. All 11 v4 and 12
v4.1 automatic duplicate pointers referenced A1. Standalone annotation
reconciliation did not remove these machine flags from scoring. This is
not a deployable suppression estimate or a measured incremental gain.

## v4.2 runtime replay

`memory_review_runtime.py` is a separate offline replay, not a change to
legacy scores. It selects one arm, rechecks sources, and sees only earlier
survivors in that session plus supplied `existing_memories` and optional
`pending_memories`. Supply only authorized pre-session snapshots. Entries
need `id` or `memory_id`, `content`, `memory_type`, optional `instruction`
and a matching `namespace`, `project`, `environment` (flat or under `scope`).
Only exact trimmed content with matching type and instruction can suppress.
Explicit corrections, other protected relations and source conflicts stay
in review. Similarity and document matches are advisory, never proof of
entailment. No earlier sessions are implicitly considered approved memories.

Reproduce locally (omit `--annotations` for decision-only output):

```bash
P="$HOME/.memvault/experiments/memory-review/v41-20261216"
replay() {
  python3 -B docs/experiments/memory_review_runtime.py \
    --sessions "$P/v41-dev30-sessions.jsonl" --sources "$P/v41-current-sources.jsonl" \
    --candidates "$P/v41-dev30-$1-audited.json" --arm "$2" \
    --annotations "$P/v41-dev30-ann-merged-standalone.jsonl" \
    --out "$P/v42-dev30-$3.json" ${4:+"$4"}
}
replay prompt a1 a1
replay allv4 b v4 --dev30-v4-ids
replay prompt b v41
```

The historical d-/f- alias is resolved only after decisions. Scoring uses
complete standalone label booleans, not detector predictions. Known means
`duplicate OR source_known`; safe requires valuable, not known, grounded,
supported, correct scope and no overgeneralization. The oracle removes all
label-known rows, even those without a recoverable target. It is not a gate.

| Arm | Rows | Label-known | Suppressed | Safe before/after | Rows/safe before and after | Oracle rows/safe |
|---|---:|---:|---:|---:|---:|---:|
| A1-D | 32 | 10 | 0 | 14/14 | 2.29 | 1.57 |
| B4-D | 33 | 5 | 0 | 17/17 | 1.94 | 1.65 |
| B42 | 38 | 12 | 0 | 16/16 | 2.38 | 1.63 |

All 30 sessions lacked populated memory and Inbox snapshots. Suppression
precision is undefined, recall zero; retention is trivially 100%. No positive
correction labels were present. None of seven batch similarity hints across
arms was label-known. Of B42's 12 known rows, two matched documents, four
had source conflicts and six had no hit. Even dropping the two matches would
leave 36/16 = 2.25. Six correct suppressions with no safe loss are required
for 2.0. Do not lower similarity thresholds based on this sample.

### Frozen next holdout

1. Before generation, freeze a manifest of 80 unseen sessions across multiple
   projects, including at least ten negative controls and ten explicit
   corrections. Cover preferences, one-off requests, verified fixes and
   documented facts. Require at least 20 sessions with populated pre-session
   memory or Inbox snapshots. Record empty vs unavailable separately. Use
   project-authorized, time-matched source snapshots; replay different source
   snapshots separately. No future documents or other arms as lookup targets.
2. Freeze model, prompts, source versions and detector revision. Generate A1,
   v4 and v4.1 once; replay A1-D, B4-D and B42 on identical inputs. Archive
   decisions before labeling. Blindly label every row, including suppressed
   rows, before showing AI suggestions. Require target IDs for duplicates and
   source citations for known claims. Record AI assistance and edits separately.
3. Report standalone counts, paired semantic gains AND losses vs A1-D, and
   runtime burden separately. Match claims within session and scope, not by
   text alone. Report denominators and 95% session-bootstrap intervals. Count
   failed extractions separately, never as successful no-ops.
4. Gates: grounded 100%, supported >=90%, scope correct >=95%, overgeneralized
   <=5%, negative no-op >=90%, suppression precision >=95%, safe retention
   >=90%, zero lost explicit corrections, <=2 reviewed rows per retained safe
   unique claim and positive net safe gain vs A1-D. Undefined gates are
   inconclusive. No production shadow rollout until all gates pass. If the
   run fails, keep it as evaluation history; tune only on development data.

## v4.3 historical replay

The dev30 diagnostic uses the archive `session_meta` timestamp (verified by
hashed ID), not a fallback date. One read-only SQLite transaction loads live
rows and before-images. Select the first replacement at or after the session
start, otherwise the surviving live version. Exclude future creations/edits,
expired, archived, superseded and same-session rows. Missing start times and
sessions at/before the earliest retained creation are unavailable, not empty.
Retention gaps and purges cannot be reconstructed. Do not infer complete
historical visibility or use these counts as independent ground truth.

Only scoped records with a matching non-import namespace, or explicitly
allowed global records, enter local cosine ranking. No present-day documents,
labels or prefilled context are read for decisions. The vault lacks the full
experiment scope tuple, so historical matches are advisory only; only the
v4.2 within-batch rule can suppress. Top three hits at cosine >=0.80 get
review hints, not entailment labels. The private report omits bodies and vectors.

```bash
cargo build --locked --offline -p memvault-core --example review_embed
P="$HOME/.memvault/experiments/memory-review/v41-20261216"
MODEL="$HOME/.memvault/models/models--Xenova--bge-small-zh-v1.5/snapshots/75c43b069aac4d136ba6bc1122f995fedcfd2781"
python3 -B docs/experiments/memory_review_history.py \
  --db ~/.memvault/data.db --sessions "$P/v41-dev30-sessions.jsonl" \
  --rollouts ~/.codex/archived_sessions --allow-global \
  --helper target/debug/examples/review_embed --model "$MODEL" \
  --run a1 a1 "$P/v41-dev30-allv4-audited.json" \
  --run v4 b "$P/v41-dev30-allv4-audited.json" \
  --run v41 b "$P/v41-dev30-prompt-audited.json" \
  --out "$P/v43-dev30-history.json"
```

All 30 starts resolved. Thirteen sessions had both reviewed and pending global
records; 17 predated retained history. No arm produced a hint or suppression.
The last column joins standalone labels **after** retrieval, not target truth.

| Arm | Candidates with history | Median best cosine | Max | Label duplicate or known in subset |
|---|---:|---:|---:|---:|
| A1 | 11/32 | 0.598 | 0.752 | 4 |
| v4 | 12/33 | 0.588 | 0.753 | 3 |
| v4.1 | 12/38 | 0.625 | 0.796 | 2 |

Both v4.1 labels in that last column were source-known only, not duplicates.
A synthetic CI requirement scored 0.864 against a paraphrase, 0.931 against
its negation and 0.566 against an unrelated billing task. Keep similarity
advisory. Before using the holdout, collect consented pre-session snapshots
with explicit scope bindings and verified duplicate, correction and unrelated
pairs. This replay establishes neither recall nor suppression precision.

## v4.4 synthetic learning loop

No transcripts, database exports or live agent inputs are used. The Rust test
runs eight scenarios across five independently authored topics. Each starts
with an empty in-memory SQLite store and uses fixed candidates and review
choices. A fresh router checks the next session's selection before and after
review. All 40 cases passed under the default broad review gate. This verifies
storage, review, duplicate handling, correction replacement and scope isolation,
not automatic extraction, classification or tool execution.

The optional choice probe runs the same test binary and sends only synthetic
questions and selected memory text to a loopback-only Ollama instance. Each pair
uses the same shuffled choices, with either no notes or the router's results.
Only the exact expected letter scores. No answer key is included in the request.

```bash
cargo test --locked --offline -p memvault-core --test learning_loop
# Separate terminal, with the model already cached locally:
OLLAMA_HOST=127.0.0.1:11487 OLLAMA_NO_CLOUD=1 ollama serve
python3 -B docs/experiments/memory_review_behavior.py --model qwen2.5:3b-instruct
```

| Synthetic group | No notes | Recalled notes |
|---|---:|---:|
| Preference | 0/5 | 5/5 |
| Project rule | 0/5 | 5/5 |
| Lesson | 0/5 | 1/5 |
| Procedure | 0/5 | 1/5 |
| Duplicate | 0/5 | 4/5 |
| Correction | 0/5 | 3/5 |
| Rejected one-off | 5/5 | 5/5 |
| Other project | 5/5 | 5/5 |
| Total | 10/40 | 29/40 |

The no-notes instruction explicitly asks for abstention when information is
absent. This is a controlled note-use probe, not a real-world success-rate
estimate. Five topics are reused; rows are correlated. No paired regressions
were observed. Next separate answer-format failures from interpretation errors
and test held-out action-oriented tasks before considering a rollout.

## v4.5 actionable memory

Run `python3 -B docs/experiments/memory_review_actionable.py` with the same
loopback server and cached `qwen2.5:3b-instruct` as above. Five new synthetic
subjects each have a pre-approved rule and six queries: applicable, corrected,
condition false, condition unknown, different project, and an explicit exception.
Each query rotates through three answer positions, matched across arms. These
are 30 distinct queries, not 90 independent samples. The test supplies notes
directly, including irrelevant ones; it does not test retrieval or infer rules
from observations. The prose control is newly matched, not the v4.4 corpus.

| Representation | Apply /15 | Corrected /15 | Misuse /60 | Total correct /90 | Gains/losses vs prose | Mean prompt tokens |
|---|---:|---:|---:|---:|---:|---:|
| No notes | 0 | 0 | 1 | 59 | 32/23 | 92.2 |
| Prose | 10 | 13 | 33 | 50 | 0/0 | 110.3 |
| Instruction | 13 | 15 | 41 | 47 | 9/12 | 108.3 |
| Trigger/action/verification | 12 | 14 | 43 | 43 | 5/12 | 114.3 |
| Conditional | 9 | 12 | 27 | 54 | 7/3 | 116.3 |

All 450 responses were valid letters. Misuse counts concrete choices when
abstention was required. Prompt counts are Ollama's `prompt_eval_count`, not
latency estimates. Two thirds of queries require abstention, so no notes can
score well overall while failing every positive. Conditional notes reduced
misuse but still failed 10/15 project mismatches and 10/15 exceptions. Do not
roll out a format change. Next test explicit scope and exception checks before
injection, measuring missed applicable rules separately from misuse. Use
independently supplied task state, not reference answers, to drive checks.

## v4.6 conditional actions

2026-12-17: opt-in CLI only. No automatic promotion of extracted drafts or
changes to Inbox gates. A trusted caller supplies task state independently of
candidate text. Example for a disposable vault, with the CLI on PATH:

```bash
export MEMVAULT_HOME="$(mktemp -d)" MEMVAULT_EMBEDDING_PROVIDER=off MEMVAULT_STORAGE_BACKEND=sqlite
export MEMVAULT_DB="$MEMVAULT_HOME/test.db"
memvault-cli save --namespace project:studio --content 'For Studio print labels with barcode and not a draft, use uppercase.' --tags 'learn:print:label:+barcode:-draft'
memvault-cli learned-action --agent-id fixture --state - <<'JSON'
{"project":"Studio","environment":"print","task":"label","facts":{"barcode":true,"draft":false}}
JSON
# After checking the result, substitute the returned event_id:
memvault-cli action-feedback --agent-id fixture --event-id EVENT_ID --verdict useful
```

A reviewed memory must have exactly one `learn:environment:task:+required:-exception`
tag. At least one positive trigger is required; all signed facts must be
explicit booleans matching their signs. Missing or null facts abstain.
Project uses the router's canonical namespace; environment and task match
exactly. Ordinary router injection withholds tagged rows, including in
layered overflow. This is not an access control on browsing or exports.
The command returns `null` or one JSON action (`memory_id`, `rule`, `event_id`,
`verification`, `scope`, `downranked`; see [v5.2](#v52-structured-constraints)).
It records delivery, not execution. The caller verifies outcomes and reports
`useful`, `harmful`, `neutral` or `insufficient_context` once per event.
Do not attribute unrelated failures to the rule. For the same memory ID and
rendered text, the last 30 days score min(useful, 3) minus 4 per harmful
verdict, with router order breaking ties. Two harmful verdicts suspend that
text until fewer than two remain in the window. This is separate from generic
LLM outcome matching and decay. Revision remains a human review decision.

Build `cargo build --locked --offline -p memvault-cli` and use the v4.4
local server. Run `python3 -B docs/experiments/memory_review_execution.py`
with and without `--concise`. Each run pairs unfiltered prose with CLI
selection in temporary SQLite vaults. Five new subjects x seven states x
three answer rotations = 105 trials per arm, only 35 distinct tasks.
The local model selects a fixed transform; the harness checks the resulting
file and reports feedback. No model-generated command is executed.

| Arm | Correct artifacts /105 | Applied /15 | Misuse /90 | Invalid |
|---|---:|---:|---:|---:|
| Unfiltered prose | 26 | 9 | 73 | 0 |
| Gated prose | 99 | 9 | 0 | 0 |
| Gated short instruction | 90 | 0 | 0 | 6 |

Both gated runs delivered all 15 applicable notes and no others. With
qwen2.5:3b-instruct this reduced misuse, not missed applications. Reject
shortening as a default. These controlled tasks do not measure real-world
agent success, automatic condition extraction or a causal gain from ranking.
`cargo test --locked --offline -p memvault-core --test learned_action` covers
feedback persistence, replacement text, ranking, isolation and deduplication.

## v4.7 agent integration

2026-12-17: MCP can propose, select and receive feedback on conditional
rules. These tools are explicit calls, not automatic tool execution. A host
can also set `MEMVAULT_LEARN_ACTIONS=1` for CLI Stop-hook extraction. The
existing friction threshold, transcript watermark and source precheck still
apply. The opt-in path consumes a matching whole user turn before generic
extraction and saves it under the hook cwd, never as an approved action.
Unmatched turns use the pre-existing extraction path. Set the flag back to
`0` to stop proposing; this does not remove previously reviewed rules.

Examples of supported complete sentences (the exception is optional):

- `When running label in print with barcode unless draft, always use uppercase.`
- `在print环境运行label时，如果barcode且不是draft，始终使用大写。`

The grammar supports one positive flag and at most one exception. Identifiers
use lowercase ASCII, digits and underscores. This is not open-ended language
understanding. Check both the original text and the resulting tag in Inbox;
reject and re-propose if the scope or conditions are wrong. Do not approve a
proposal automatically. The MCP caller is responsible for supplying actual
user text and observed task state, not model-generated guesses.

1. `propose_action`: pass `agent_id`, `project` and the verbatim `sentence`.
   No match returns `null`. Inspect drafts with `list_inbox`, then use the
   existing `review_memory` workflow after a human decision.
2. `learned_action`: pass `agent_id` and the four v4.6 task state fields as
   top-level arguments. Use the same full cwd for a hook-generated rule.
   Return `null` means no applicable action. Do not retry by guessing flags.
3. `action_feedback`: pass the same `agent_id`, returned `event_id` and a
   v4.6 `verdict` after verification. Use `insufficient_context` if uncertain.

### Isolated coding probe

Build `cargo build --locked --offline -p memvault-cli -p memvault-mcp`.
On macOS/Linux run `python3 -B docs/experiments/memory_review_coding.py --smoke`
without a model, or omit `--smoke` with the v4.4 loopback Ollama server.
The harness uses a temporary SQLite vault and synthetic review decisions.
It replays a Stop hook twice (fixture friction threshold 0), proposes four
more drafts over MCP stdio, checks pre-approval abstention, restarts the
server after review, checks unknown/exception cases, and reports paired
outcomes. Each task has two fixed Python implementations. Only a predefined
implementation runs under isolated Python; the model selects a letter, never
writes executable code. Tests use independent expected values and are not
shown to the model.

Five tasks with two answer orders are ten correlated comparisons. Fixed-A
smoke: 5/10 both arms. Local `qwen2.5:3b-instruct`: 7/10 without notes and
7/10 with notes, one gain, one loss, eight ties, no invalid answers. This
verifies the integration, not a net coding improvement. It does not evaluate
free-form repository edits or establish a basis for a default rollout.

## v4.8 verified revisions

The opt-in Stop hook and MCP `propose_action` recognize a bounded set of
recurring test reminders, e.g. `又犯这个错误了，以后改完这里记得跑集成测试`
or `Next time, after editing this, run the unit tests.` The draft preserves
the original sentence. This is not general intent extraction. The rule needs
its own project, `environment=local`, `task=edit`, `changes=true` and
`same_context=true`. A host must independently confirm the same component;
if it cannot resolve “here”, omit that flag. A project match alone is not proof.

`learned_action` now includes `verification`: a stored skill check, the
recognized test suite's acceptance criteria, or generic guidance. The host
performs checks; MemVault does not run shell text or retry operations itself.
To report through CLI use `action-feedback --agent-id AGENT --event-id ID
--verdict harmful --check failed --cause wrong_scope`. MCP `action_feedback`
uses the same fields with underscores. Without `check`, legacy responses are
unchanged. A check returns `next_step` and optional `proposal_id`:

- `passed`: recorded. `unknown`: collect evidence. Neither a failed nor an
  unknown check can be claimed as useful.
- `failed`: correct and recheck only if appropriate. A harmful verdict takes
  precedence: stop and review. A failed test is not evidence of causality.
- Only `harmful` plus `failed` accepts a cause: `wrong_scope` or
  `failed_validation`. Two matching reports for the same memory and exact
  rule text within 30 days trigger a proposed scope confirmation or isolated
  regression check. Causes are caller attributions, not inferred diagnoses.
  Existing pending edits and changed snapshots are left alone. Mixed harmful
  causes still suspend selection without generating an edit. Review the diff
  before approving. If proposal storage fails after feedback was committed,
  `recorded_revision_unavailable` means inspect manually, not replay the event.

Run `python3 -B docs/experiments/memory_review_verification.py` after the
v4.7 build with the v4.4 loopback model. The temporary-vault lifecycle test
covers Stop-hook capture, review, unknown context, two simulated harmful
reports, restart, suspension and explicit approval of the replacement.
The paired coding probe reuses five v4.7 tasks with three fixed Python
implementations and three answer rotations. Both arms see only pass/fail,
never expected outputs, and get at most one retry on a valid failing choice.
Final credit requires passing a second input too. No generated code runs.

| qwen2.5:3b-instruct | First /15 | Retried | Final /15 | Invalid |
|---|---:|---:|---:|---:|
| No notes | 10 | 5 | 11 | 0 |
| Reviewed note | 10 | 5 | 13 | 0 |

These are five correlated tasks, not 15 independent projects. The retry
policy is identical in both arms; the probe does not establish a benefit
from the verification text, autonomous revisions or real repository editing.

## v4.9 regression replay

Run `python3 -B docs/experiments/memory_review_replay.py` from the repository
root with the pinned Git history available. This materializes only the relevant
Python module and regression test in a temporary directory, not a checkout.
It runs the fix commit's test against both the first parent and fixed module
using separate isolated Python processes. A shallow or rewritten checkout
without those exact objects cannot reproduce this experiment.

| Commit | Test subject | Parent | Fixed |
|---|---|---|---|
| 2c56a634 | Per-field denominators | Missing answered_counts, excluded | Pass |
| 3971dce3 | Project vs import bucket | Assertion failure | Pass |
| 854633f2 | Assistant prose as evidence | Assertion failure | Pass |
| 01cb33b9 | Possibility vs actuality | Assertion failure | Pass |
| 8e1cee75 | Tool automation flags | Pass, excluded | Pass |
| 81fa9ee1 | Path component matching | Assertion failure | Pass |

For the model comparison, build the v4.7 MCP binary, start the v4.4 loopback
server and append `--model`. Only the four fail/pass pairs qualify. The model
sees two hand-written descriptions of the implementations, not the tests,
commit messages or code. Each pair is presented in both orders. The notes are
retrospective human-authored lessons. Two simulated failed-validation reports
trigger the actual v4.8 proposal template in a temporary MCP vault. A scripted
reviewer approves each original and each revision (eight decisions total,
not a measurement of human time). These reports are not observed failures.

| qwen2.5:3b-instruct | Correct /8 | Invalid | Total prompt tokens | Median request ms |
|---|---:|---:|---:|---:|
| No note | 4 | 1 | 734 | 135 |
| Original | 5 | 1 | 864 | 163 |
| Revised | 7 | 0 | 1056 | 146 |

Invalid letters count as misses. Original vs none gained two and lost one;
revised vs original gained two and lost none, costing 24 extra prompt tokens
per request on average. Timing is local wall time for inference calls only,
not end-to-end latency. One proposed sentence was rejected for a nested
`when` clause during setup and rephrased before the complete run. These are
four correlated historical cases, not a blind benchmark or autonomous patch
writing. The revision adds a generic testing instruction; the probe cannot
separate that prompt effect from learning. Keep automatic rollout disabled.

## v5.0 bounded predicate repair

Run `python3 -B docs/experiments/memory_review_repair.py` to verify the three
parent failures, fixed snapshots and hand-written reference repairs. With the
same MCP binary and loopback Ollama setup as v4.9, append `--model` for a
category-only retry or `--model --recall` to also show the previous valid
expression. Each arm gets at most two attempts per case. The second protocol
was added after seeing the first results; it is exploratory, not independent.

Scope, grounding and modality fit one condition. Path matching also requires
changes to sentence splitting and tokenization, so it is excluded. A human
provides the patch location, features, action and a code sketch. The model
gets the question and one of the same three note variants as v4.9, not the
fixed code, tests, reference predicate or alternative answers. Reviews and
negative feedback are simulated in a temporary vault. This tests predicate
synthesis, not fault localization or unconstrained repository editing.

The harness interprets only known Boolean names, `and`, `or` and `not` via
an AST allowlist. Only Boolean tuples enter the temporary parent module;
model source is never run. Each legal repair must pass the original regression,
then companion tests (explicit narrower project, tool and user evidence,
directly supported claim), then match the experiment author's truth table
on every Boolean combination. That last check is stricter than historical
coverage and includes synthetic combinations that may not occur in practice.
The modality scaffold uses limited English markers, not a general parser.

| qwen2.5:3b-instruct | First pass /3 | Category retry final /3 | Recall retry final /3 | Total tokens category / recall |
|---|---:|---:|---:|---:|
| No note | 0 | 0 | 0 | 762 / 801 |
| Original | 0 | 0 | 0 | 869 / 902 |
| Revised | 0 | 0 | 0 | 1015 / 1053 |

Each token total includes input and output over six calls. For example, the
no-note scope repair passed the historical and companion tests but failed the
truth table in both protocols. All three hand-written controls passed. The
v4.9 choice scores did not translate into full repairs here. Three cases and
one small model cannot separate model limitations from ambiguous instructions
or the stricter oracle. No production behavior or rollout settings changed.

## v5.1 counterexample feedback

With the v4.7 MCP binary and pinned history, run
`python3 -B docs/experiments/memory_review_diagnosis.py` for scripted positive
controls. Append `--model` with the v4.4 loopback server running for inference.
Each subject starts with its own temporary SQLite vault and the original
reviewed v4.9 lesson, without simulated harmful reports. The first attempt is
shared. A generic retry reports format or behavior failure. A paired retry
adds only the first mismatched public example to the note, using a fixed
template with Boolean inputs and the expected decision. A format error or
no public mismatch yields no proposed edit. Diagnostics describe observed
errors, not the model's internal reasoning.

The public examples cover 4/8 scope, 2/4 grounding and 4/16 modality rows.
Other combinations remain hidden. No raw model output, private row, test
name or traceback is included in a revision. Scoring still requires all v5.0
checks. A passing targeted retry also needs a passing fresh request with the
revised note and no retry cue. This is the same task, not a transfer test.
The harness submits a pending MCP edit, verifies that the old rule remains
active, scripts approval only on both passes, and checks the exact recalled
rule and ID after approval or rejection. This is not a production auto-reviewer.

| qwen2.5:3b-instruct | First failure | Generic retry | Targeted retry | Scripted decision |
|---|---|---|---|---|
| Scope | Missed positive | Invalid | Regression failed | Reject |
| Grounding | Invalid format | Companion failed | Not eligible | Abstain |
| Modality | False positive | Regression failed | Companion failed | Reject |

Both paired arms passed 0/2 (312 generic vs 347 targeted input + output tokens).
Initial attempts used 419 tokens; the unpaired grounding retry used 141.
Neither targeted retry corrected the displayed example. Modality introduced
one new public error; its generic retry corrected the original example but
introduced another error too. Two runs agreed. All three scripted controls
passed the approval and recall path using supplied reference answers; these
are infrastructure checks only. This small experiment provides no evidence
for promoting counterexample notes to live memory.

## v5.2 structured constraints

CLI `learned-action` and MCP `learned_action` now expose the reviewed rule's
matched `scope` and `downranked` alongside `rule` and `verification`. For
`learn:print:label:+barcode:-draft` in project Studio the added fields are:

```json
{"scope":{"namespace":"project:studio","environment":"print","task":"label","required":["barcode"],"exceptions":["draft"]},"downranked":false}
```

All required flags must be explicitly true and exceptions explicitly false.
Unrelated caller facts are not echoed. `downranked` means a negative v4.6
score for the selected snapshot, not a rejection. Suspended actions remain
ineligible. No new database columns or automatic review decisions are needed.

The following constraint checks are **offline only**. Rebuild the MCP binary
and run `python3 -B docs/experiments/memory_review_constraints.py` for scripted
controls; add `--model all` with both local models on the v4.4 loopback server.
Each task/model pair uses an isolated vault. Within one scope, identical public
Boolean examples deduplicate; unknown values or opposite labels on identical
inputs abort the merge. This does not detect arbitrary prose contradictions.

Three arms use the same reviewed lesson, alone or with all v5.1 public rows
in prose or JSON. Each gets one generation. Reject invalid expressions and
public mismatches before v5.0 historical and hidden checks. Only a structured
pass over a failed original qualifies for a reverse-order retest and scripted
MCP review. Reordering checks sensitivity, not independent task transfer.

| Qwen2.5 Instruct | Original pass / tokens | Prose pass / tokens | JSON pass / tokens |
|---|---:|---:|---:|
| 1.5B | 1 of 3 / 409 | 0 of 3 / 594 | 0 of 3 / 649 |
| 3B | 0 of 3 / 419 | 0 of 3 / 612 | 0 of 3 / 658 |

Tokens include input and output. The 1.5B original passed grounding; all its
JSON outputs were invalid. The 3B JSON grounding repair met public constraints
but failed a companion test. No model edit qualified. All three scripted
reference controls exercised approval and recall. These are three shared
subjects, not evidence for model rankings or a production example rollout.

## v5.3 verified action results

The existing approval flow accepts these equivalent examples (use one):

```text
When running build in ci with changes unless draft, always verify result tested is true.
在ci环境运行build时，如果changes且不是draft，始终验证结果tested为真。
```

Use `false` or `假` for a prohibited outcome. The result key must match
`[a-z][a-z0-9_]*`. Only these complete forms, optionally preceded by the
built-in reviewed safeguards, produce `result_check`. Ordinary prose still
returns `result_check: null` and accepts manual `check`. Existing reviewed
rules already matching this exact syntax now require observed feedback.

Preflight uses the v5.2 scope: here `changes=true` and `draft=false` are
required. Contradictory expectations on the same output among eligible,
unsuspended router hits stop selection before an event is created. Compiled
checks also stop on trigger/tag drift or a known quota, count or budget cut.
This is a single-action selector, not an exhaustive policy engine: retrieval
may omit other rules. It does not run commands or prevent host actions.

For `result_check: {"fact":"tested","expected":true}`, report the independently
observed fact using MCP `action_feedback` with `observed: {"tested":true}`
or the CLI equivalent (replace the event ID):

```sh
printf '%s\n' '{"tested":true}' | memvault-cli action-feedback --agent-id fixture --event-id EVENT_ID --verdict neutral --observed -
```

The original delivery snapshot determines `check`: match means `passed`,
mismatch `failed`, missing or null in the observed map `unknown`. Never send
both `check` and `observed`. A failed or unknown check cannot earn `useful`;
a failure alone does not establish harm. The host supplies observations, not
an authenticated execution trace. Only the check or failure category is
stored, not the observed map. Feedback remains single-use and agent-bound.

`stats` counts previous reports for this memory ID and rendered snapshot
judged in the last 30 days: `reports`, `useful`, `harmful`, `passed`, `failed`
(including attributed failures) and `unknown`. Reports without a check do
not count as unknown. Use `passed / (passed + failed)` only with a nonzero
denominator. These are feedback counts, not task hit rates or proof of use.

## v5.4 execution evidence

`learned_action` and `learned-action` now return `evidence_kind`. A host
can submit a completed execution summary for the selected rule before giving
an optional effectiveness verdict. A null kind means there is no automatic
mapping; use the v5.3 feedback flow instead. Supported positive checks:

| Rule or result fact | Kind | Required observations |
|---|---|---|
| `command_succeeded` | `command` | Process exit code only |
| `tests_passed` | `tests` | Exit code, passing and failing counts |
| Unit test reminder or `unit_tests_passed` | `unit` | Same, for the unit suite |
| Integration test reminder or `integration_tests_passed` | `integration` | Same, for the integration suite |

For example, for `When running build in ci with changes, always verify result unit_tests_passed is true.`
submit the actual exit code and counts, excluding skipped tests and counting
errors as failures. Example CLI input for a completed suite:

```sh
printf '%s\n' '{"kind":"unit","exit_code":0,"passed":12,"failed":0}' | memvault-cli action-evidence --agent-id fixture --event-id EVENT_ID --report -
```

MCP `action_evidence` takes those same fields plus `agent_id` and `event_id`
at the top level. Use the agent that received the action. Submit only the
matching suite, not a different command that happened to succeed. This API
does not intercept tools, launch commands or authenticate the host's counts.
The host must bind the observed process to the task. No stdout, paths or
individual test names are required or saved.

A command passes on zero exit. A test suite requires at least one executed
test, zero failures and zero exit. Missing exit code, missing counts or all
skipped returns `unknown` with `recorded=false`; retry with complete evidence.
Wrong kinds, duplicate results and closed events are rejected. The first
complete check is stored in the nullable `compliance_events.action_result`
column, without judging the rule. After that, `action_feedback` accepts a
verdict **without** `observed` or `check` and uses the saved result. It cannot
override a failure with `useful`. A corrected run needs a new selection.
Existing manual feedback remains available before evidence is submitted.

`stats.evidence_30d`, `stats.evidence_7d` and `stats.evidence_previous_7d`
count prior deliveries of the same ID and rendered rule by delivery time,
not verdict time. The last two windows are disjoint. `coverage` is verified
executions divided by deliveries; `pass_rate` is successful executions divided
by verified executions. Empty denominators yield null. Only the evidence API
counts toward these metrics, not manual flags or verdicts. A delivery is not
proof of execution. Comparing windows does not establish a causal effect.

After building CLI and MCP, run `python3 -B docs/experiments/memory_review_evidence.py`.
This probe starts real Python unittest subprocesses with synthetic pass, fail
and skip cases and sends their summaries through both transports in a temporary
vault. A skip was retried, two deliveries had one pass and one failure, and one
neutral verdict left both useful and harmful counts at zero.

## v5.5 Cargo completion hooks

This adapter is off by default. Export `MEMVAULT_HOOK_ACTION_EVIDENCE=1`
in the host environment before launching Claude Code with the updated
`plugins/memvault` bundle. The shell gate runs before CLI environment-file
loading. The plugin CLI and MCP server must share a local database. The hook
uses `MEMVAULT_AGENT_ID` (default `claude-code`); use the same agent ID in
`learned_action`. This is not a general shell monitor or automatic approval.

1. Select an approved unit or integration action through the MemVault MCP
   tool. A `PostToolUse` response with the event ID and original rule binds
   the pending event once, within two minutes of delivery. The hook accepts
   direct JSON, JSON text or a single MCP text block.
2. In the same host session and absolute working directory, run one matching
   Bash command within two hours of selection, replacing `EVENT_UUID` with
   the exact returned ID. Do not use a pipeline or append another command.

```sh
MEMVAULT_EVENT_ID=EVENT_UUID cargo test --lib
MEMVAULT_EVENT_ID=EVENT_UUID cargo test --locked --offline -p memvault-core --test learned_action
```

3. On `PostToolUse` or `PostToolUseFailure`, `action-hook` matches the event,
   agent, session, directory and suite. It accepts optional `--locked`,
   `--offline`, `-p NAME` in that order, then `--lib` or `--test NAME`.
   It requires a tool use ID, a numeric `tool_response.exit_code` or `exitCode`
   and a complete, plain-text single-target libtest `stdout`. Test rows must
   agree with the final counts. Missing exit status, error-only payloads,
   interruptions, truncation, multiple suites, filtered runs, empty suites
   and envelopes over 1 MiB do not record a result. The hook never evaluates
   the command or guesses success from the hook event name. On hosts without
   these fields use [explicit summaries](#v54-execution-evidence) instead.
4. The first complete result wins. A later `action_feedback` may give an
   independent verdict; omit `observed` and `check` after evidence was saved.

Only digests of the session/directory binding and failing test set plus Cargo
command (without event ID) are added to the compliance row, not raw test
output, test names or host paths. Hashes are for correlation, not proof of
origin. The event marker associates a run with a selected task; it does not
prove that the selected suite covers the right component.

The next selection exposes `review_signals` for the exact ID and rule text:

- `review_repeated_test_failure`: the two latest verified deliveries in the
  30-day window have identical nonempty failure fingerprints. An intervening
  pass or an explicit result without a fingerprint breaks the sequence.
- `review_pass_rate_drop`: each 7-day window has at least four verified
  deliveries, at least two failed this week and pass rate fell by at least
  25 percentage points. These thresholds are heuristics, not significance tests.

Neither warning assigns blame, changes rank, creates an Inbox edit or approves
one. Follow the existing explicit feedback and review process if warranted.

After building the CLI and MCP binaries, run
`python3 -B docs/experiments/memory_review_hook.py`. The probe replays host
envelopes through the actual shell hook in a temporary vault. One real Cargo
integration target passed; two synthetic failures triggered the repeated-test
signal without a harmful verdict. Disabled capture, missing exit code, foreign
sessions, changed directories and duplicates were ignored. This is envelope
replay, not a live Claude Code compatibility test.

## v5.6 Dashboard Learning

Open **Learning / 经验** with an admin identity and compliance tracking enabled.
`GET /api/learned-actions` lists conditional versions from SQLite or the
Markdown cache, including pending edits and retired targets. It reads the
rendered rule and its matching evidence without calling the selector or
creating events. Eligible means the version is available for consideration,
not that any particular task, agent or budget will select it. Execution
coverage and pass rates use delivery cohorts; a dash means no denominator.
Review signals are advisory, separate from useful/harmful feedback.

`POST /api/learned-actions/{id}/pause` takes `{"paused":true}` or
`{"paused":false}`. The pause belongs to this memory ID in the local
compliance database, not to a project, a successor version or a synced tag.
It affects future selections, not previously delivered actions. Resuming
does not reset verdicts or override suspension. Purging the compliance record
also clears the pause. Inbox approval/rejection and edit rollback use the
existing admin endpoints; rollback may refuse a modified replacement.
No automatic approval, new extraction default or live host capture is enabled.

## v5.7 Evolution suggestions

**Learning → Suggestions** compares active and downranked versions. The admin
list returns at most one example peer per suggestion kind per version. It
neither selects an action nor writes a proposal. Rules are deterministic:

- Duplicate: identical rendered text, verification, environment, task and
  required/exception sets in one project. No fuzzy or semantic merge.
- Conflict: same project, environment, task and result fact, opposite boolean
  expectations, and satisfiable joint triggers. A fact required by one and
  excluded by the other rules out a conflict.
- Shared template: the same signature across projects, each with at least
  three verified executions, zero verified failures, at least one useful
  verdict and no harmful verdicts in the 30-day windows.
- Retirement review: already suspended by two or more harmful verdicts.
  Absence of deliveries alone is not evidence of harm.

A repeated test failure or supported weekly regression can preview a fixed
validation prefix. `POST /api/learned-actions/{id}/propose-revision` accepts
only `{"snapshot":"<current rendered rule>"}`. The server checks admin access,
recomputes eligibility, rejects stale text and checks for an existing draft.
It builds the edit itself. Approval remains a separate Inbox operation;
rejecting a draft leaves the original untouched. No feedback is inferred,
no cross-project rule is published and no version is automatically deleted.

## v5.8 Revision outcomes

SQLite edit approvals define half-open 7-day delivery windows before and
following approval. Only matching version IDs and rendered rule snapshots
count. Each side needs at least five verified results and 60% coverage.
After a full week, a change of at least 20 percentage points in either
direction is flagged. Regression suggests review, not automatic rollback.
Missing evidence is not a failed execution. Delayed results can change the
figures because delivery time, not submission time, defines membership.

## v5.9 Revision history

In **Learning → Revision outcomes → Version history**, the current head owns
`assessment` and the older `revision_history` entries, newest first. Follow
only unreverted SQLite edit approvals with matching before-images and approved
fingerprints. A plain supersede, missing record or modified version cannot
supply a link. The log describes the surviving chain, not deleted branches.
Only the current approval offers rollback. Successive edits less than seven
days apart have incomplete windows. When all observed steps are comparable,
`baseline_delta_pp` compares the earliest before and latest after directly;
it is not the sum of adjacent changes or a lifetime average.

MCP `learned_action` and CLI `learned-action` state accept optional
`difficulty` (`easy`, `medium`, `hard`), rated before execution. This neither
changes selection nor stores arbitrary task descriptions. `by_difficulty`
compares only matching groups meeting the same gates independently. Unknown
ratings count only in the overall rate. These are descriptive comparisons,
not a causal estimate or a correction for unmeasured differences.

Run `cargo build --locked --offline -p memvault-mcp` then
`python3 -B docs/experiments/memory_review_history.py` from the repository root.
The replay uses an isolated SQLite vault, MCP and REST, synthetic evidence and
shifted timestamps. The three-version case has adjacent changes of +40 and
-10 points but an endpoint change of +10 points. It also tests late results,
short windows, rollback, out-of-band edits and unrelated replacements.

## v6.0 Revision reliability

For an eligible first week, `assessment.reliability` supplements the raw
comparison. Standardize pass-rate differences to verified, rated pre-edit
shares. Every such baseline level must qualify in both windows (at least
5 verified executions and 60% delivery coverage); matched runs must cover at
least 80% of all verified runs on each side. Unknown ratings are never imputed.
Compare days 8–28 `[T+7d,T+28d)` to the same baseline after day 28. Replacement
or a recorded rollback overlapping a window interrupts observation. Past manual
pauses are not reconstructible. Late results can still change these estimates.

For each comparison, the two-sided 95% Hoeffding radius in percentage points
is `100 sqrt(ln(40)/2 * sum(w_i² (1/n_before_i + 1/n_after_i)))`, clipped at
physical bounds after adding/subtracting it. This assumes independent runs
conditional on the mix. Repeated tasks, selective reporting and unmeasured
changes can invalidate that assumption. These are individual descriptive
intervals, not simultaneous guarantees, sequential tests or causal estimates.

Keep or review rollback requires adjusted changes of at least 20 points in
the same direction in both periods with each interval excluding zero. A
supported decline in one period, harmful feedback or an execution alert can
prompt revision review. Missing first-week overlap or inconclusive evidence
alone means observe. No advice changes approval, selection or rollback.

Optional `duration_ms` on MCP `action_evidence`, CLI report JSON or the
opt-in hook's tool response measures completed command wall time, not tokens,
money or feedback latency. The unadjusted mean requires at least 5 timed runs
covering 60% of verified runs. Repeats count fingerprinted failures beyond the
first per distinct fingerprint per window, across levels. No fingerprint is
exposed; missing measurements are not zero. Neither metric proves usefulness.

The v5.9 replay now includes synthetic `Mix` (raw −36 points, adjusted +12,
interval spans zero), `Durable` (sustained improvement), timing, cross-level
repeat counts and interrupted follow-up. These fixtures do not measure real
user outcomes.

## v6.1 Task identity and pauses

MCP `learned_action` and CLI `learned-action` state accept an optional
`task_id`. Generate an opaque UUID once per logical task, **not per delivery**.
Reuse it for all retries, even after an edit. Leave it out when unavailable.
Only the SHA-256 digest of the parsed UUID bytes goes into the compliance
event. It is not a trigger or a ranking feature. The dashboard never receives
the digest. In each comparison, `task_retries` counts identified verified
runs beyond the first per UUID across the baseline, first week and eligible
follow-up combined. `unidentified` counts verified runs lacking an ID.
If either is nonzero, adjusted deltas remain descriptive but `low_pp` and
`high_pp` are null. Neither keep nor rollback review is inferred. Independent
feedback or execution alerts can still prompt review. Distinct IDs do not
prove statistical independence; the host must preserve identity honestly.

Manual pauses are half-open intervals. Repeated pause/resume requests are
idempotent. A pause overlapping the baseline or first week suppresses the
comparison even after resume. A follow-up-only interruption leaves the first
week intact. Existing open pauses are tracked from upgrade; older closed
pauses cannot be reconstructed. Erasure removes open and closed intervals,
events and task digests. Missing approval links are never bridged.

Revision reads fetch the relevant approval journal and pause history in bulk,
then aggregate windows per verified chain using an indexed delivery range.
The ordinary action summaries still run per version with cached statements.
Run `python3 -B docs/experiments/memory_review_history.py` for functional
coverage and `python3 -B docs/experiments/memory_review_scale.py` for a local
40-edit, empty-cohort timing check after building the MCP binary. This is a
synthetic latency probe, not a production throughput benchmark.

## v6.2 Task outcomes and scale

MCP `action_evidence` and CLI `action-evidence` reports may include a boolean
`task_success` with valid check evidence for an identified task. Omit it while
open. It is independent of command success and usefulness. Hooks do not infer it.
Older events have no final outcome. No additional task identifiers are stored.

Each reliability window reports `task_summary` for identified deliveries only.
A task spanning versions or periods counts once **in each window**; do not sum
these task counts. Order by delivery time, then batch sequence and event ID.
Late evidence updates the original delivery on the next read. First-check rate
is `first_passed / first_known`, never substituting a retry for a missing first
result. Final success is `succeeded / closed`: only an explicit outcome on the
last delivery in that window closes a task. A subsequent delivery without one
reopens it. Zero denominators show no rate. `retries` counts all deliveries
beyond the first per task in that window. `retry_ms` sums only `timed_retries`;
it is not end-to-end task duration. These descriptive counts do not change
execution rates, advice or the v6.1 cross-window verified retry rule.

The two queries share a read transaction. SQLite orders identified deliveries
by revision and task; Rust streams one task at a time instead of decoding arrays
of all distinct digests. SQLite sorting still consumes memory or temporary space.
After `cargo build -p memvault-mcp`, run:

```bash
python3 -B docs/experiments/memory_review_scale.py --chains 3 --depth 4 --events 500 --retry .5
```

`--events` is per window. The generator rounds the unique count per revision
(minimum one for nonempty samples). Two warmups precede 20 measured GETs;
p95 is nearest rank. RSS is sampled with `ps` after GETs, not peak allocation.
Local debug measurements on 18,000 synthetic events (old binary vs new):

| Retry share | p50 ms | p95 ms | Max sampled RSS MiB |
| --- | --- | --- | --- |
| 0% | 116.94 to 107.97 | 143.60 to 111.56 | 34.98 to 32.88 |
| 50% | 112.84 to 109.61 | 120.10 to 111.58 | 35.70 to 32.92 |

Single runs, not a production budget or evidence of improved task outcomes.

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
# Codex rollouts (current and archived, including .jsonl.zst archives).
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

* Only independently authored synthetic sessions may be committed. Never publish
  local session content, paraphrases, identifiers or paths; report aggregates only.
* Raw transcripts, user identifiers, hostnames, database paths, credentials
  and private project names stay outside the repository.
* Generated candidates, annotations and reports live in a private path.
* API keys are read from environment variables (`REVIEW_EVAL_API_KEY`,
  `MEMVAULT_LLM_EXTRACTION_API_KEY` or `OPENAI_API_KEY`), never from files in
  the repository.

## Implementation

`memory_review_increment.py` is stdlib-only and has five commands:

* `generate` — builds arms, calls the model and writes candidate JSON;
* `reground` — rechecks evidence against the source sessions and writes both
  corrected candidates and a grounding audit;
* `audit` — adds cross-candidate relation clusters, claim-support risk flags
  and optional current-source known/conflict matches;
* `template` — emits an annotation JSONL template;
* `score` — joins annotations and writes the report.

Annotation and scoring should always use the audited, regrounded candidate
file: a stale `grounded=false` would otherwise be counted as a model error even
when the quote is valid, and the audit fields are the machine-readable basis
for the additional safety metrics.

To build the optional current-source file:

```bash
python3 docs/experiments/memory_review_sources.py collect-current \
  --root . \
  --paths AGENTS.md README.md CONTRIBUTING.md CHANGELOG.md docs \
  --git-tracked-prefix maintainers \
  --out ~/.memvault/experiments/memory-review/current-sources.jsonl
```

The output is private. Add `--git-tracked-prefix` for each current-state fact
that must be checked against repository tracking, not just file prose.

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

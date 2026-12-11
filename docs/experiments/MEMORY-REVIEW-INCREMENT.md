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

## Workflow

```bash
# 1. Offline generation against an OpenAI-compatible endpoint.
python3 docs/experiments/memory_review_increment.py generate \
  --sessions /private/path/sessions.jsonl \
  --out /private/path/candidates.json \
  --arms a0,a1,b,c1,c2 \
  --base-url http://127.0.0.1:11434/v1 \
  --model qwen2.5:7b

# 2. Emit annotation rows (JSONL).
python3 docs/experiments/memory_review_increment.py template \
  --candidates /private/path/candidates.json \
  --out /private/path/annotations.jsonl

# 3. Score completed annotations.
python3 docs/experiments/memory_review_increment.py score \
  --candidates /private/path/candidates.json \
  --annotations /private/path/annotations.jsonl \
  --out /private/path/report.json
```

The annotation template carries `arm` for bookkeeping. For a blind pass, strip
the `arm` field before sending rows to annotators and join the labels back by
`candidate_id`.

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

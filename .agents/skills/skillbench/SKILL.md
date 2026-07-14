---
name: skillbench
description: Install, configure, and use the SkillBench CLI to evaluate Codex skill variants with frozen workspaces, deterministic verifiers, isolated runs, and evidence-backed comparisons. Use when asked to benchmark, A/B test, validate, optimize, compare, or regression-test a SKILL.md; create a CasePack; inspect run, comparison, or analysis evidence; or reduce skill latency, token use, and cost without losing outcome quality.
---

# SkillBench

## Outcome

Produce a reproducible comparison that answers whether a skill change preserves required outcomes and safety while improving the intended behavior or resource use.

Treat verifier results and artifacts as quality gates. Treat token, time, tool, and estimated-cost metrics as secondary evidence, never as a single quality score.

## Locate or install the CLI

1. Run `command -v skillbench` and `skillbench --help`.
2. If the user explicitly asks to install SkillBench, use one of these paths:

```sh
cargo install --locked --git https://github.com/SunChJ/skillbench.git
```

From a cloned SkillBench source tree:

```sh
cargo install --locked --path .
```

For a checkout-local build that does not change global installation:

```sh
cargo build --locked --bin skillbench
target/debug/skillbench --version
```

3. Require `codex`, `git`, `curl`, and a POSIX `sh`. A real run also requires `codex login` or `CODEX_API_KEY`.
4. If installation was not requested and the binary is missing, report the exact install command instead of changing global state.

Never display, copy into a fixture, or persist an API key.

## Choose the operation

- For a new benchmark, follow the workflow below.
- For an existing comparison, start with `skillbench show cmp_...` and inspect its referenced run evidence.
- For a prior run output, use `skillbench materialize run_... DESTINATION`; never overwrite a non-empty destination without explicit intent.
- For case fields or path rules, read [references/case-format.md](references/case-format.md).
- For interpretation, read the `analysis-guide.md` copied into an `ana_*` evidence directory, when available.

## Build a benchmark

1. Define one decision and one controlled skill change. Do not mix unrelated prompt, fixture, model, or tool changes.
2. Create the smallest representative workspace. Remove credentials, personal data, `.env` files, build outputs, and unrelated repository history.
3. Create baseline and candidate skill directories. Keep the same frontmatter `name` in every variant and invoke that name explicitly in the case prompt, for example `$review-pr`.
4. Encode success in deterministic `verify` commands. Capture only decision-relevant `artifacts`. Include negative cases when false positives matter.
5. Initialize the benchmark root once:

```sh
skillbench init
```

If the benchmark root is a Git repository, add `/.skillbench/` to its `.gitignore`. Dry runs and real runs both persist frozen evidence there.

6. Freeze and inspect the plan before any model call:

```sh
skillbench bench cases/example.json \
  --variant baseline=variants/baseline \
  --variant candidate=variants/candidate \
  --runs 1 \
  --model gpt-5.6-sol \
  --reasoning medium \
  --sandbox workspace-write \
  --dry-run \
  --root .
```

Require the expected CasePack, both SkillPacks, one repetition, and intended model settings. `--dry-run` makes zero Codex model calls, but it writes frozen packs under `.skillbench`.

7. Before a real run, state the session count as `variants × runs`, the model, reasoning level, sandbox, and external side effects. Run only after the user has authorized that cost and scope. Promote the exact frozen IDs printed by the dry run:

```sh
skillbench bench cpk_FROM_DRY_RUN \
  --variant baseline=spk_BASELINE_FROM_DRY_RUN \
  --variant candidate=spk_CANDIDATE_FROM_DRY_RUN \
  --runs 1 \
  --model gpt-5.6-sol \
  --reasoning medium \
  --sandbox workspace-write \
  --root .
```

Do not rerun from source paths after approval; that would repack possibly changed files. Repeat the model settings because they are not part of a CasePack or SkillPack. Keep using the same `--root`; pack IDs are local to that evidence store and stop resolving if it is moved or deleted.
8. Use `read-only` for audits and `workspace-write` only when the expected artifact requires edits. Avoid `danger-full-access` unless the benchmark itself requires and authorizes external effects.
9. Start with one sentinel repetition at `medium`. Increase repetitions or reasoning only when the first result is valid and the added evidence can change the decision.

## Compare and inspect

`bench` creates a comparison automatically. For archived runs, compare explicitly and put the intended baseline first:

```sh
skillbench compare run_BASELINE run_CANDIDATE
skillbench show cmp_...
```

Inspect, in order:

1. Case, model, reasoning, sandbox, Codex version, run status, and verifier validity.
2. Final artifacts, patch, final tree, and unsupported or unsafe behavior.
3. Tool trace for redundant reads, retries, errors, and context inflation.
4. Active time, wall time, input, cached input, output, and estimated cost.
5. Repetition stability and order effects.

Explain the causal chain as `skill change -> execution behavior -> outcome -> metric`. Label unsupported causal claims as hypotheses.

## Analyze without hidden cost

Create a human analysis by default:

```sh
skillbench analyze cmp_...
skillbench analyze note ana_... --file review.md --author NAME
```

Use `--by codex` only when the user explicitly wants another model call. Each Codex analysis or resume is an additional model session.

## Safety and cost boundaries

- `--offline` only disables downloading a missing LiteLLM price snapshot. It does not disable Codex or make a run free.
- Cost values are estimates from a pinned LiteLLM snapshot, not billing records.
- Case `verify` commands execute with host `sh -c`, outside the Codex sandbox. Run only trusted case files.
- Case workspaces and session logs are frozen under `.skillbench`; exclude secrets before packing and review evidence before sharing it.
- A sandbox constrains Codex filesystem access, not necessarily commands that call remote services from the fixture.
- Preserve unrelated worktree changes. Benchmark disposable fixtures rather than a live production checkout.

## Completion report

Return:

- case and variant paths;
- run and comparison IDs;
- model, reasoning, sandbox, repetitions, and total model sessions;
- verifier and artifact results before efficiency metrics;
- measured deltas and estimated cost;
- validity limits, confidence, and the smallest next experiment.

Do not claim a skill is better solely because its prompt, answer, runtime, or token count is smaller.

# Case file reference

Read this reference when creating or reviewing a SkillBench case.

## Shape

```json
{
  "name": "focused review",
  "workspace": "workspace",
  "prompt": "Use $review-skill to review target.md and write report.md.",
  "exclude": [".env", "node_modules", "target"],
  "artifacts": ["report.md", "results/**"],
  "verify": [
    "test -f report.md",
    "python3 verify.py"
  ],
  "external_wait": [
    {
      "name": "deployment polling",
      "command_regex": "curl .*example\\.com",
      "min_duration_ms": 1000
    }
  ],
  "metadata": {
    "decision": "candidate must preserve recall and reduce cost"
  }
}
```

## Fields

- `name` is required and must be non-empty.
- `workspace` is optional and defaults to the case file directory. Relative paths resolve from the case file.
- `prompt` or `prompt_file` is required. If both exist, a non-empty `prompt` wins.
- `exclude` removes matching files or directories before the workspace is frozen. `.git` and `.skillbench` are always excluded. A plain name such as `.env` matches that name at any depth; glob patterns match relative paths.
- `artifacts` selects files copied into the run evidence. `*`, `?`, and `**` globs are supported.
- `verify` accepts one shell string or an array. Commands run sequentially from the isolated final workspace; all must exit zero for verification to pass.
- `external_wait` labels expected waiting time so active time can be separated from wall time. Each rule needs `name`, either `tool_regex` or `command_regex`, and a non-negative `min_duration_ms`.
- `metadata` accepts any JSON object for experiment notes. It does not affect execution.

## Path layout

Keep cases, fixtures, and variants explicit:

```text
benchmarks/my-skill/
├── case.json
├── workspace/
├── variants/
│   ├── baseline/SKILL.md
│   └── candidate/SKILL.md
└── verify.py
```

When `verify.py` must run inside the isolated workspace, place it under `workspace/`, not beside `case.json`.

## Verifier rules

- Test observable completion and safety properties, not writing style by proxy.
- Prefer exact files, schemas, exit codes, and gold labels over another model judge.
- Check forbidden changes when scope matters, for example `test -z "$(git status --porcelain Canon/)"`.
- Keep commands deterministic and non-interactive.
- Treat every verifier as trusted code because SkillBench executes it through host `sh -c`.

## Comparability checklist

Hold these constant across variants:

- case definition and frozen workspace;
- skill frontmatter name and explicit invocation;
- model, reasoning effort, sandbox, Codex version, and price snapshot;
- verifier, artifacts, repetition count, and external dependencies.

Use the first variant as the baseline for reported deltas. For incremental comparisons against archived runs, require an identical CasePack definition and manually confirm the remaining conditions.

## Promote a dry run

A dry run prints one `cpk_*` ID and one `spk_*` ID per variant. Use those IDs as the real run inputs:

```sh
skillbench bench cpk_... \
  --variant baseline=spk_... \
  --variant candidate=spk_... \
  --runs 1 \
  --model MODEL \
  --reasoning LEVEL \
  --sandbox MODE
```

This reuses the frozen case, workspace, and skill trees. Passing source paths again creates new packs and can silently include edits made after preflight. Pack IDs resolve only inside the `.skillbench` root that created them, so preserve and reuse the same `--root`. Model, reasoning, sandbox, repetitions, Codex version, and external dependencies are not frozen by the packs; hold them constant separately.

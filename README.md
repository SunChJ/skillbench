# SkillBench

`skillbench` is a single Rust binary that compares frozen skill versions in fresh Codex sessions
and keeps the evidence needed for later AI or human analysis. It uses the filesystem and JSONL
only; no service or database is required.

## Install

```sh
git clone https://github.com/SunChJ/skillbench.git
cd skillbench
cargo install --path .
skillbench init
```

Runtime commands: `codex`, `git`, `curl`, and a POSIX `sh` for case verification commands.

The default model is `gpt-5.6-sol` with `xhigh` reasoning. Configuration lives in
`.skillbench/config.json`.

## Case file

```json
{
  "name": "translate and publish",
  "workspace": "fixtures/transcrab",
  "prompt": "crab: https://example.com/article",
  "exclude": ["node_modules"],
  "artifacts": ["content/articles/**"],
  "verify": ["npm test", "npm run build"],
  "external_wait": [
    {
      "name": "deployment polling",
      "command_regex": "curl .*transcrab\\.samsoncj\\.link",
      "min_duration_ms": 1000
    }
  ]
}
```

Paths are resolved relative to the case file. The workspace and every skill variant are copied to
content-addressed storage before any run starts.

## Compare variants

```sh
skillbench bench cases/transcrab.json \
  --variant old=versions/transcrab-old \
  --variant new1=versions/transcrab-new1 \
  --variant new2=.agents/skills/transcrab \
  --runs 3
```

Each run gets an isolated workspace, Git baseline, `CODEX_HOME`, and Codex session. SkillBench keeps:

- official `codex exec --json` events and the matching local session JSONL;
- input, cached input, output, timing, declared external waits, and estimated LiteLLM cost;
- verifier logs, patch, final message, selected artifacts, and a full final-tree snapshot;
- immutable `run_*`, `cmp_*`, and `ana_*` identifiers.

Restore any frozen output without touching the original source:

```sh
skillbench materialize run_... ./restored-run
```

## Analyze

Human analysis is the cost-safe default:

```sh
skillbench analyze cmp_...
skillbench analyze note ana_... --file review.md --author samson
```

Start and resume a structured Codex analysis:

```sh
skillbench analyze cmp_... --by codex
skillbench analyze resume ana_... "Focus on whether cache savings are causal."
```

The stable `ana_*` ID is the source of truth. A Codex session ID is stored as an optional resume
adapter. Analysis history is append-only in `events.jsonl`; `summary.md` is a regenerated view.

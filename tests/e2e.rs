use serde_json::Value;
use skillbench_cli::util::new_id;
use std::fs;
use std::process::Command;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[test]
fn bench_runs_two_isolated_fake_codex_sessions() {
    let root = std::env::temp_dir().join(new_id("e2e"));
    let workspace = root.join("workspace");
    let old = root.join("old");
    let new = root.join("new");
    let bin = root.join("bin");
    for directory in [&workspace, &old, &new, &bin] {
        fs::create_dir_all(directory).unwrap();
    }
    fs::write(workspace.join("input.txt"), "input\n").unwrap();
    for (directory, label) in [(&old, "old"), (&new, "new")] {
        fs::write(
            directory.join("SKILL.md"),
            format!("---\nname: demo\ndescription: {label}\n---\n\n# {label}\n"),
        )
        .unwrap();
    }
    let case_file = root.join("case.json");
    fs::write(
        &case_file,
        r#"{
          "name": "fake run",
          "workspace": "workspace",
          "prompt": "Create output.txt.",
          "artifacts": ["output.txt"],
          "verify": ["test -f output.txt"]
        }"#,
    )
    .unwrap();
    let fake_codex = bin.join("codex");
    fs::write(
        &fake_codex,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "codex-cli fake"
  exit 0
fi
last_message=""
structured='false'
previous=""
for argument in "$@"; do
  if [ "$previous" = "--output-last-message" ]; then
    last_message="$argument"
  fi
  if [ "$previous" = "--output-schema" ]; then
    structured='true'
  fi
  previous="$argument"
done
cat >/dev/null
if [ "$structured" = 'true' ]; then
  printf '%s\n' '{"overview":"The runs are comparable.","findings":[{"lens":"validity","kind":"observation","severity":"info","claim":"Both variants passed.","evidence":["comparison/report.json"],"confidence":0.9}],"recommendation":"Keep testing.","confidence":0.8,"next_experiment":"Add repetitions."}' > "$last_message"
else
  printf 'done\n' > output.txt
  printf 'Completed.\n' > "$last_message"
fi
thread='01900000-0000-7000-8000-000000000001'
session_dir="$CODEX_HOME/sessions/2026/01/01"
mkdir -p "$session_dir"
printf '%s\n' \
  '{"timestamp":"2026-01-01T00:00:00.000Z","type":"session_meta","payload":{"id":"01900000-0000-7000-8000-000000000001"}}' \
  '{"timestamp":"2026-01-01T00:00:01.000Z","type":"event_msg","payload":{"type":"task_complete","duration_ms":1000,"time_to_first_token_ms":100}}' \
  > "$session_dir/rollout-$thread.jsonl"
printf '%s\n' \
  '{"type":"thread.started","thread_id":"01900000-0000-7000-8000-000000000001"}' \
  '{"type":"turn.started"}' \
  '{"type":"turn.completed","usage":{"input_tokens":100,"cached_input_tokens":50,"output_tokens":20,"reasoning_output_tokens":5}}'
"#,
    )
    .unwrap();
    #[cfg(unix)]
    fs::set_permissions(&fake_codex, fs::Permissions::from_mode(0o755)).unwrap();

    let mut path = bin.into_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    let output = Command::new(env!("CARGO_BIN_EXE_skillbench"))
        .args([
            "bench",
            case_file.to_str().unwrap(),
            "--variant",
            &format!("old={}", old.display()),
            "--variant",
            &format!("new={}", new.display()),
            "--runs",
            "1",
            "--offline",
            "--root",
            root.to_str().unwrap(),
        ])
        .env("PATH", &path)
        .env("CODEX_API_KEY", "test-only")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let comparisons = root.join(".skillbench/comparisons");
    let comparison = fs::read_dir(&comparisons)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let report: Value =
        serde_json::from_slice(&fs::read(comparison.join("report.json")).unwrap()).unwrap();
    assert_eq!(report["run_count"], 2);
    assert_eq!(report["variants"][0]["pass_rate"], 1.0);
    assert_eq!(report["variants"][1]["pass_rate"], 1.0);

    let comparison_id = comparison.file_name().unwrap().to_str().unwrap();
    let analysis_output = Command::new(env!("CARGO_BIN_EXE_skillbench"))
        .args([
            "analyze",
            comparison_id,
            "--by",
            "codex",
            "--root",
            root.to_str().unwrap(),
        ])
        .env("PATH", &path)
        .env("CODEX_API_KEY", "test-only")
        .output()
        .unwrap();
    assert!(
        analysis_output.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&analysis_output.stdout),
        String::from_utf8_lossy(&analysis_output.stderr)
    );
    let analysis_id = String::from_utf8_lossy(&analysis_output.stdout)
        .trim()
        .to_string();
    let analysis = root.join(".skillbench/analyses").join(&analysis_id);
    let analysis_manifest: Value =
        serde_json::from_slice(&fs::read(analysis.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(
        analysis_manifest["codex_session_id"],
        "01900000-0000-7000-8000-000000000001"
    );
    assert!(analysis.join("findings.jsonl").is_file());

    let resume_output = Command::new(env!("CARGO_BIN_EXE_skillbench"))
        .args([
            "analyze",
            "resume",
            &analysis_id,
            "Focus on stability.",
            "--root",
            root.to_str().unwrap(),
        ])
        .env("PATH", &path)
        .env("CODEX_API_KEY", "test-only")
        .output()
        .unwrap();
    assert!(
        resume_output.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&resume_output.stdout),
        String::from_utf8_lossy(&resume_output.stderr)
    );

    let runs = root.join(".skillbench/runs");
    for entry in fs::read_dir(runs).unwrap() {
        let run = entry.unwrap().path();
        let manifest: Value =
            serde_json::from_slice(&fs::read(run.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["status"], "passed");
        assert_eq!(manifest["codex"]["version"], "codex-cli fake");
        assert!(run.join("session.jsonl").is_file());
        assert!(run.join("artifacts/output.txt").is_file());
    }
    fs::remove_dir_all(root).unwrap();
}

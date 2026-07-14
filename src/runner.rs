use crate::codex::{
    CodexRequest, check_interrupted, command_version, is_interrupted, run_codex, run_command,
    run_shell,
};
use crate::metrics::{Metrics, Verification, VerifyResult, collect_metrics};
use crate::prices::PriceSnapshot;
use crate::state::Paths;
use crate::store::{
    CasePack, SkillPack, list_files, matches_artifact, materialize_tree, pack_directory,
};
use crate::util::{iso_now, new_id, sha256_file, write_json};
use crate::{Result, error};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexInfo {
    pub version: Option<String>,
    pub thread_id: Option<String>,
    pub exit_code: i32,
    pub signal: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshots {
    pub workspace: String,
    pub skill: String,
    pub final_tree: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectedArtifact {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifacts {
    pub tree_sha256: String,
    pub selected: Vec<SelectedArtifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunManifest {
    pub schema_version: u32,
    pub run_id: String,
    pub created_at: String,
    pub completed_at: Option<String>,
    pub status: String,
    pub variant: String,
    pub repetition: usize,
    pub casepack_id: String,
    pub skillpack_id: String,
    pub model: String,
    pub reasoning_effort: String,
    pub sandbox: String,
    pub codex: Option<CodexInfo>,
    pub price_snapshot_sha256: Option<String>,
    pub snapshots: Option<Snapshots>,
    pub artifacts: Option<Artifacts>,
    pub error: Option<String>,
}

#[derive(Debug)]
pub struct RunOutcome {
    pub manifest: RunManifest,
    pub metrics: Option<Metrics>,
}

pub struct RunRequest<'a> {
    pub paths: &'a Paths,
    pub casepack: &'a CasePack,
    pub skillpack: &'a SkillPack,
    pub variant: &'a str,
    pub repetition: usize,
    pub model: &'a str,
    pub reasoning_effort: &'a str,
    pub sandbox: &'a str,
    pub price_snapshot: Option<&'a PriceSnapshot>,
}

pub fn execute(request: RunRequest<'_>) -> Result<RunOutcome> {
    let run_id = new_id("run");
    let run_dir = request.paths.runs.join(&run_id);
    fs::create_dir_all(&run_dir)?;
    let mut manifest = RunManifest {
        schema_version: 1,
        run_id: run_id.clone(),
        created_at: iso_now(),
        completed_at: None,
        status: "running".into(),
        variant: request.variant.into(),
        repetition: request.repetition,
        casepack_id: request.casepack.casepack_id.clone(),
        skillpack_id: request.skillpack.skillpack_id.clone(),
        model: request.model.into(),
        reasoning_effort: request.reasoning_effort.into(),
        sandbox: request.sandbox.into(),
        codex: None,
        price_snapshot_sha256: request
            .price_snapshot
            .map(|snapshot| snapshot.pointer.sha256.clone()),
        snapshots: None,
        artifacts: None,
        error: None,
    };
    write_json(&run_dir.join("manifest.json"), &manifest)?;
    let temp = TempDirectory::new(&run_id)?;
    let worktree = temp.path.join("worktree");
    let codex_home = temp.path.join("codex-home");

    let result = execute_inner(&request, &run_dir, &worktree, &codex_home, &mut manifest);
    match result {
        Ok(metrics) => {
            manifest.completed_at = Some(iso_now());
            manifest.status = if manifest
                .codex
                .as_ref()
                .is_some_and(|codex| codex.exit_code == 0)
                && metrics
                    .verification
                    .as_ref()
                    .is_none_or(|verify| verify.passed)
            {
                "passed".into()
            } else {
                "failed".into()
            };
            write_json(&run_dir.join("metrics.json"), &metrics)?;
            write_json(&run_dir.join("manifest.json"), &manifest)?;
            Ok(RunOutcome {
                manifest,
                metrics: Some(metrics),
            })
        }
        Err(failure) => {
            let interrupted = is_interrupted(failure.as_ref());
            manifest.completed_at = Some(iso_now());
            manifest.status = if interrupted { "aborted" } else { "error" }.into();
            manifest.error = Some(failure.to_string());
            write_json(&run_dir.join("manifest.json"), &manifest)?;
            if interrupted {
                Err(failure)
            } else {
                Ok(RunOutcome {
                    manifest,
                    metrics: None,
                })
            }
        }
    }
}

fn execute_inner(
    request: &RunRequest<'_>,
    run_dir: &Path,
    worktree: &Path,
    codex_home: &Path,
    manifest: &mut RunManifest,
) -> Result<Metrics> {
    check_interrupted()?;
    materialize_tree(request.paths, &request.casepack.workspace_sha256, worktree)?;
    let skill_target = worktree
        .join(".agents/skills")
        .join(&request.skillpack.skill_name);
    if skill_target.exists() {
        fs::remove_dir_all(&skill_target)?;
    }
    materialize_tree(request.paths, &request.skillpack.tree_sha256, &skill_target)?;
    initialize_git(worktree)?;

    let codex = run_codex(CodexRequest {
        cwd: worktree,
        codex_home,
        output_dir: run_dir,
        prompt: &request.casepack.prompt,
        model: request.model,
        reasoning_effort: request.reasoning_effort,
        sandbox: request.sandbox,
        output_schema: None,
        resume_session_id: None,
    })?;
    manifest.codex = Some(CodexInfo {
        version: command_version("codex"),
        thread_id: codex.thread_id.clone(),
        exit_code: codex.exit_code,
        signal: codex.signal.clone(),
    });

    check_interrupted()?;
    let verification = run_verifications(&request.casepack.verify, worktree, run_dir)?;
    check_interrupted()?;
    capture_git(worktree, run_dir)?;
    let final_tree = pack_directory(worktree, request.paths, &[])?;
    let artifacts = capture_artifacts(
        request.paths,
        &final_tree.sha256,
        &request.casepack.artifacts,
        run_dir,
    )?;
    manifest.snapshots = Some(Snapshots {
        workspace: request.casepack.workspace_sha256.clone(),
        skill: request.skillpack.tree_sha256.clone(),
        final_tree: final_tree.sha256,
    });
    manifest.artifacts = Some(artifacts);

    let mut metrics = collect_metrics(
        &codex.events_path,
        codex.session_path.as_deref(),
        codex.wall_ms,
        &request.casepack.external_wait,
        request.price_snapshot.map(|snapshot| &snapshot.data),
        request.model,
    )?;
    metrics.verification = Some(verification);
    Ok(metrics)
}

fn initialize_git(cwd: &Path) -> Result<()> {
    let envs = [
        ("GIT_AUTHOR_NAME", "SkillBench"),
        ("GIT_AUTHOR_EMAIL", "skillbench@local"),
        ("GIT_COMMITTER_NAME", "SkillBench"),
        ("GIT_COMMITTER_EMAIL", "skillbench@local"),
        ("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z"),
        ("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z"),
    ];
    for args in [
        &["init", "-q"][..],
        &["add", "-A"][..],
        &["commit", "-q", "--allow-empty", "-m", "skillbench baseline"][..],
    ] {
        let output = run_command("git", args, cwd, &envs)?;
        if output.exit_code != 0 {
            return Err(error(format!(
                "git {} failed: {}",
                args[0],
                output.stderr.trim()
            )));
        }
    }
    Ok(())
}

fn run_verifications(commands: &[String], cwd: &Path, run_dir: &Path) -> Result<Verification> {
    let directory = run_dir.join("verify");
    fs::create_dir_all(&directory)?;
    let mut results = Vec::new();
    for (index, command) in commands.iter().enumerate() {
        check_interrupted()?;
        let stdout = directory.join(format!("{}.stdout.log", index + 1));
        let stderr = directory.join(format!("{}.stderr.log", index + 1));
        let (exit_code, duration_ms) = run_shell(command, cwd, &stdout, &stderr)?;
        results.push(VerifyResult {
            command: command.clone(),
            exit_code,
            duration_ms,
        });
    }
    Ok(Verification {
        passed: results.iter().all(|result| result.exit_code == 0),
        commands: results,
    })
}

fn capture_git(cwd: &Path, run_dir: &Path) -> Result<()> {
    let diff = run_command("git", &["diff", "--binary", "HEAD"], cwd, &[])?;
    let status = run_command("git", &["status", "--short"], cwd, &[])?;
    fs::write(run_dir.join("changes.patch"), diff.stdout)?;
    fs::write(run_dir.join("status.txt"), status.stdout)?;
    Ok(())
}

fn capture_artifacts(
    paths: &Paths,
    tree_sha: &str,
    patterns: &[String],
    run_dir: &Path,
) -> Result<Artifacts> {
    let tree = paths.store.join(tree_sha).join("tree");
    let mut selected = Vec::new();
    if !patterns.is_empty() {
        let destination = run_dir.join("artifacts");
        fs::create_dir_all(&destination)?;
        for relative in list_files(&tree)? {
            let name = relative.to_string_lossy().replace('\\', "/");
            if !matches_artifact(&name, patterns)? {
                continue;
            }
            let source = tree.join(&relative);
            let target = destination.join(&relative);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&source, &target)?;
            selected.push(SelectedArtifact {
                path: name,
                sha256: sha256_file(&source)?,
            });
        }
        write_json(
            &destination.join("manifest.json"),
            &serde_json::json!({ "tree_sha256": tree_sha, "selected": selected }),
        )?;
    }
    Ok(Artifacts {
        tree_sha256: tree_sha.into(),
        selected,
    })
}

struct TempDirectory {
    path: PathBuf,
}

impl TempDirectory {
    fn new(run_id: &str) -> Result<Self> {
        let path = env::temp_dir().join(format!("skillbench-{run_id}"));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TempDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

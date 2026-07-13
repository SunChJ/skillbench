use crate::codex::{CodexRequest, run_codex, run_command};
use crate::comparison::ComparisonManifest;
use crate::metrics::collect_metrics;
use crate::prices::load_pinned;
use crate::state::Paths;
use crate::store::pack_directory;
use crate::util::{
    append_jsonl, iso_now, new_id, read_json, sha256_bytes, sha256_file, write_atomic, write_json,
};
use crate::{Result, error};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

const ANALYSIS_GUIDE: &str = include_str!("../analysis-guide.md");
const ANALYSIS_SCHEMA: &str = include_str!("../schemas/analysis-output.schema.json");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisSubject {
    pub comparison_id: String,
    pub comparison_manifest_sha256: String,
    pub run_ids: Vec<String>,
    pub evidence_tree_sha256: String,
    pub price_snapshot_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuideReference {
    pub version: u32,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisManifest {
    pub schema_version: u32,
    pub analysis_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub status: String,
    pub analyst: String,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub codex_session_id: Option<String>,
    pub parent_analysis_id: Option<String>,
    pub subject: AnalysisSubject,
    pub guide: GuideReference,
}

pub struct CreateAnalysis<'a> {
    pub by: &'a str,
    pub model: Option<&'a str>,
    pub reasoning_effort: Option<&'a str>,
    pub parent_analysis_id: Option<&'a str>,
    pub start: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisResponse {
    pub overview: String,
    pub findings: Vec<Finding>,
    pub recommendation: String,
    pub confidence: f64,
    pub next_experiment: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Finding {
    pub lens: String,
    pub kind: String,
    pub severity: String,
    pub claim: String,
    pub evidence: Vec<String>,
    pub confidence: f64,
}

#[derive(Serialize)]
struct FindingRecord<'a> {
    finding_id: String,
    event_id: &'a str,
    analysis_id: &'a str,
    created_at: String,
    #[serde(flatten)]
    finding: &'a Finding,
}

pub fn create(
    paths: &Paths,
    comparison_id: &str,
    request: CreateAnalysis<'_>,
) -> Result<AnalysisManifest> {
    if !matches!(request.by, "human" | "codex") {
        return Err(error("--by must be human or codex"));
    }
    let comparison_dir = paths.comparisons.join(comparison_id);
    let comparison: ComparisonManifest = read_json(&comparison_dir.join("manifest.json"))?;
    let analysis_id = new_id("ana");
    let directory = paths.analyses.join(&analysis_id);
    let evidence = directory.join("evidence");
    fs::create_dir_all(&evidence)?;
    copy_evidence(paths, &comparison, &comparison_dir, &evidence)?;
    write_atomic(
        &evidence.join("ANALYSIS_GUIDE.md"),
        ANALYSIS_GUIDE.as_bytes(),
    )?;
    if let Some(parent_id) = request.parent_analysis_id {
        fs::copy(
            paths.analyses.join(parent_id).join("summary.md"),
            evidence.join("PARENT_ANALYSIS.md"),
        )?;
    }
    initialize_evidence_git(&evidence)?;
    let snapshot = pack_directory(&evidence, paths, &[])?;
    let mut manifest = AnalysisManifest {
        schema_version: 1,
        analysis_id: analysis_id.clone(),
        created_at: iso_now(),
        updated_at: iso_now(),
        status: "open".into(),
        analyst: request.by.into(),
        model: (request.by == "codex").then(|| request.model.unwrap_or("gpt-5.6-sol").to_string()),
        reasoning_effort: (request.by == "codex")
            .then(|| request.reasoning_effort.unwrap_or("xhigh").to_string()),
        codex_session_id: None,
        parent_analysis_id: request.parent_analysis_id.map(str::to_string),
        subject: AnalysisSubject {
            comparison_id: comparison_id.into(),
            comparison_manifest_sha256: sha256_file(&comparison_dir.join("manifest.json"))?,
            run_ids: comparison.run_ids,
            evidence_tree_sha256: snapshot.sha256,
            price_snapshot_sha256: comparison.price_snapshot_sha256,
        },
        guide: GuideReference {
            version: 1,
            sha256: sha256_bytes(ANALYSIS_GUIDE.as_bytes()),
        },
    };
    write_json(&directory.join("manifest.json"), &manifest)?;
    append_jsonl(
        &directory.join("events.jsonl"),
        &json!({
            "event_id": new_id("evt"),
            "analysis_id": analysis_id,
            "type": "analysis.created",
            "author": request.by,
            "created_at": iso_now(),
            "subject": manifest.subject,
            "parent_analysis_id": request.parent_analysis_id,
        }),
    )?;
    if request.by == "human" || !request.start {
        let command = if request.by == "human" {
            "note"
        } else {
            "resume"
        };
        write_atomic(
            &directory.join("summary.md"),
            format!(
                "# Analysis {}\n\nSubject: `{comparison_id}`\n\nFollow `evidence/ANALYSIS_GUIDE.md` and continue with `skillbench analyze {command}`.\n",
                manifest.analysis_id
            )
            .as_bytes(),
        )?;
        return Ok(manifest);
    }
    let prompt = initial_prompt(comparison_id);
    run_turn(paths, &mut manifest, &prompt, false)?;
    Ok(manifest)
}

pub fn resume(paths: &Paths, analysis_id: &str, prompt: &str) -> Result<AnalysisManifest> {
    if prompt.trim().is_empty() {
        return Err(error("resume requires a follow-up prompt"));
    }
    let directory = paths.analyses.join(analysis_id);
    let mut manifest: AnalysisManifest = read_json(&directory.join("manifest.json"))?;
    if manifest.analyst != "codex" {
        return Err(error("human analysis sessions use `analyze note`"));
    }
    let continuing = manifest.codex_session_id.is_some();
    let turn_prompt = if continuing {
        prompt.to_string()
    } else {
        format!(
            "{}\n\nFollow-up request:\n{prompt}",
            initial_prompt(&manifest.subject.comparison_id)
        )
    };
    run_turn(paths, &mut manifest, &turn_prompt, continuing)?;
    Ok(manifest)
}

pub fn note(paths: &Paths, analysis_id: &str, text: &str, author: &str) -> Result<String> {
    if text.trim().is_empty() {
        return Err(error("note is empty"));
    }
    let directory = paths.analyses.join(analysis_id);
    let mut manifest: AnalysisManifest = read_json(&directory.join("manifest.json"))?;
    let event_id = new_id("evt");
    let relative = format!("notes/{event_id}.md");
    write_atomic(&directory.join(&relative), text.as_bytes())?;
    append_jsonl(
        &directory.join("events.jsonl"),
        &json!({
            "event_id": event_id,
            "analysis_id": analysis_id,
            "type": "analysis.note",
            "author": author,
            "created_at": iso_now(),
            "content_path": relative,
            "content_sha256": sha256_bytes(text.as_bytes()),
        }),
    )?;
    manifest.updated_at = iso_now();
    write_json(&directory.join("manifest.json"), &manifest)?;
    let mut summary = OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join("summary.md"))?;
    writeln!(summary, "\n## Note {event_id}\n\n{}\n", text.trim())?;
    Ok(event_id)
}

pub fn fork(paths: &Paths, analysis_id: &str, by: Option<&str>) -> Result<AnalysisManifest> {
    let parent: AnalysisManifest =
        read_json(&paths.analyses.join(analysis_id).join("manifest.json"))?;
    let child = create(
        paths,
        &parent.subject.comparison_id,
        CreateAnalysis {
            by: by.unwrap_or(&parent.analyst),
            model: parent.model.as_deref(),
            reasoning_effort: parent.reasoning_effort.as_deref(),
            parent_analysis_id: Some(analysis_id),
            start: false,
        },
    )?;
    append_jsonl(
        &paths.analyses.join(&child.analysis_id).join("events.jsonl"),
        &json!({
            "event_id": new_id("evt"),
            "analysis_id": child.analysis_id,
            "type": "analysis.forked",
            "author": "skillbench",
            "created_at": iso_now(),
            "parent_analysis_id": analysis_id,
        }),
    )?;
    Ok(child)
}

fn run_turn(
    paths: &Paths,
    manifest: &mut AnalysisManifest,
    prompt: &str,
    continuing: bool,
) -> Result<()> {
    let directory = paths.analyses.join(&manifest.analysis_id);
    let event_id = new_id("evt");
    let turn_dir = directory.join("turns").join(&event_id);
    fs::create_dir_all(&turn_dir)?;
    let schema_path = turn_dir.join("analysis-output.schema.json");
    write_atomic(&schema_path, ANALYSIS_SCHEMA.as_bytes())?;
    let codex = run_codex(CodexRequest {
        cwd: &directory.join("evidence"),
        codex_home: &directory.join("codex-home"),
        output_dir: &turn_dir,
        prompt,
        model: manifest.model.as_deref().unwrap_or("gpt-5.6-sol"),
        reasoning_effort: manifest.reasoning_effort.as_deref().unwrap_or("xhigh"),
        sandbox: "read-only",
        output_schema: Some(&schema_path),
        resume_session_id: continuing
            .then_some(manifest.codex_session_id.as_deref())
            .flatten(),
    })?;
    let response: Option<AnalysisResponse> =
        if codex.exit_code == 0 && codex.last_message_path.is_file() {
            read_json(&codex.last_message_path).ok()
        } else {
            None
        };
    let price = load_pinned(paths, manifest.subject.price_snapshot_sha256.as_deref())?;
    let metrics = collect_metrics(
        &codex.events_path,
        codex.session_path.as_deref(),
        codex.wall_ms,
        &[],
        price.as_ref().map(|snapshot| &snapshot.data),
        manifest.model.as_deref().unwrap_or("gpt-5.6-sol"),
    )?;
    write_json(&turn_dir.join("metrics.json"), &metrics)?;
    append_jsonl(
        &directory.join("events.jsonl"),
        &json!({
            "event_id": event_id,
            "analysis_id": manifest.analysis_id,
            "type": if response.is_some() { "analysis.turn.completed" } else { "analysis.turn.failed" },
            "author": "codex",
            "created_at": iso_now(),
            "prompt": prompt,
            "response_path": response.as_ref().map(|_| format!("turns/{event_id}/response.json")),
            "codex_session_id": codex.thread_id,
            "metrics_path": format!("turns/{event_id}/metrics.json"),
            "exit_code": codex.exit_code,
        }),
    )?;
    if let Some(response) = response {
        for finding in &response.findings {
            append_jsonl(
                &directory.join("findings.jsonl"),
                &FindingRecord {
                    finding_id: new_id("fnd"),
                    event_id: &event_id,
                    analysis_id: &manifest.analysis_id,
                    created_at: iso_now(),
                    finding,
                },
            )?;
        }
        write_atomic(
            &directory.join("summary.md"),
            render_response(&manifest.analysis_id, &response).as_bytes(),
        )?;
        manifest.status = "open".into();
    } else {
        manifest.status = "error".into();
    }
    manifest.updated_at = iso_now();
    manifest.codex_session_id = codex
        .thread_id
        .or_else(|| manifest.codex_session_id.clone());
    write_json(&directory.join("manifest.json"), manifest)?;
    if manifest.status == "error" {
        return Err(error(format!(
            "analysis {} failed; inspect {}",
            manifest.analysis_id,
            turn_dir.display()
        )));
    }
    Ok(())
}

fn copy_evidence(
    paths: &Paths,
    comparison: &ComparisonManifest,
    comparison_dir: &Path,
    evidence: &Path,
) -> Result<()> {
    let comparison_target = evidence.join("comparison");
    fs::create_dir_all(&comparison_target)?;
    for name in ["manifest.json", "report.json", "report.md"] {
        fs::copy(comparison_dir.join(name), comparison_target.join(name))?;
    }
    let mut index = Vec::new();
    for run_id in &comparison.run_ids {
        let source = paths.runs.join(run_id);
        let target = evidence.join("runs").join(run_id);
        fs::create_dir_all(&target)?;
        for name in [
            "manifest.json",
            "metrics.json",
            "events.jsonl",
            "session.jsonl",
            "last-message.md",
            "changes.patch",
            "status.txt",
        ] {
            let from = source.join(name);
            if from.is_file() {
                fs::copy(from, target.join(name))?;
            }
        }
        for name in ["verify", "artifacts"] {
            let from = source.join(name);
            if from.is_dir() {
                copy_tree(&from, &target.join(name))?;
            }
        }
        index.push(json!({ "run_id": run_id, "path": format!("runs/{run_id}") }));
    }
    write_json(
        &evidence.join("index.json"),
        &json!({
            "comparison_id": comparison.comparison_id,
            "comparison": "comparison/report.json",
            "runs": index,
        }),
    )?;
    Ok(())
}

fn initialize_evidence_git(cwd: &Path) -> Result<()> {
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
        &["commit", "-q", "--allow-empty", "-m", "analysis evidence"][..],
    ] {
        let result = run_command("git", args, cwd, &envs)?;
        if result.exit_code != 0 {
            return Err(error(format!(
                "failed to initialize analysis evidence: {}",
                result.stderr.trim()
            )));
        }
    }
    Ok(())
}

fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if entry.file_type()?.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn initial_prompt(comparison_id: &str) -> String {
    format!(
        "Analyze SkillBench comparison {comparison_id}. Read ANALYSIS_GUIDE.md and index.json first. Inspect raw run evidence as needed. Treat metrics as reference evidence, not a final score. Cite relative evidence paths for every material claim. Distinguish observations, inferences, and recommendations. Return the requested structured analysis."
    )
}

fn render_response(analysis_id: &str, response: &AnalysisResponse) -> String {
    let mut lines = vec![
        format!("# Analysis {analysis_id}"),
        String::new(),
        response.overview.clone(),
        String::new(),
        "## Findings".into(),
        String::new(),
    ];
    for finding in &response.findings {
        lines.push(format!(
            "- **{} · {} · {}** ({:.0}%): {}",
            finding.lens,
            finding.kind,
            finding.severity,
            finding.confidence * 100.0,
            finding.claim
        ));
        for evidence in &finding.evidence {
            lines.push(format!("  - Evidence: `{evidence}`"));
        }
    }
    lines.extend([
        String::new(),
        "## Recommendation".into(),
        String::new(),
        response.recommendation.clone(),
        String::new(),
        format!("Confidence: {:.0}%", response.confidence * 100.0),
        String::new(),
        "## Next experiment".into(),
        String::new(),
        response.next_experiment.clone(),
        String::new(),
    ]);
    format!("{}\n", lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comparison::VariantReference;
    use crate::state;
    use crate::util::new_id;

    #[test]
    fn human_sessions_support_notes_and_forks() {
        let root = std::env::temp_dir().join(new_id("analysis"));
        fs::create_dir_all(&root).unwrap();
        let paths = state::init(&root, false).unwrap();
        let comparison_id = "cmp_TEST";
        let directory = paths.comparisons.join(comparison_id);
        fs::create_dir_all(&directory).unwrap();
        let comparison = ComparisonManifest {
            schema_version: 1,
            comparison_id: comparison_id.into(),
            created_at: String::new(),
            name: "test".into(),
            casepack_id: "cpk_TEST".into(),
            run_ids: Vec::new(),
            variants: Vec::<VariantReference>::new(),
            price_snapshot_sha256: None,
        };
        write_json(&directory.join("manifest.json"), &comparison).unwrap();
        write_json(&directory.join("report.json"), &json!({"variants": []})).unwrap();
        write_atomic(&directory.join("report.md"), b"# Empty\n").unwrap();
        let analysis = create(
            &paths,
            comparison_id,
            CreateAnalysis {
                by: "human",
                model: None,
                reasoning_effort: None,
                parent_analysis_id: None,
                start: false,
            },
        )
        .unwrap();
        let event = note(&paths, &analysis.analysis_id, "Small sample.", "reviewer").unwrap();
        assert!(event.starts_with("evt_"));
        let child = fork(&paths, &analysis.analysis_id, Some("human")).unwrap();
        assert_eq!(
            child.parent_analysis_id.as_deref(),
            Some(analysis.analysis_id.as_str())
        );
        assert!(
            paths
                .analyses
                .join(child.analysis_id)
                .join("evidence/PARENT_ANALYSIS.md")
                .is_file()
        );
        fs::remove_dir_all(root).unwrap();
    }
}

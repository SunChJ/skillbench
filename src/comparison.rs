use crate::metrics::Metrics;
use crate::runner::RunManifest;
use crate::state::Paths;
use crate::store::CasePack;
use crate::util::{
    format_ms, format_usd, iso_now, mean, median, new_id, percent_delta, read_json, round,
    write_atomic, write_json,
};
use crate::{Result, error};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComparisonManifest {
    pub schema_version: u32,
    pub comparison_id: String,
    pub created_at: String,
    pub name: String,
    pub casepack_id: String,
    pub run_ids: Vec<String>,
    pub variants: Vec<VariantReference>,
    pub price_snapshot_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VariantReference {
    pub name: String,
    pub skillpack_id: String,
    pub run_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComparisonReport {
    pub schema_version: u32,
    pub comparison_id: String,
    pub created_at: String,
    pub name: String,
    pub baseline: String,
    pub run_count: usize,
    pub variants: Vec<VariantSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VariantSummary {
    pub name: String,
    pub skillpack_id: String,
    pub run_ids: Vec<String>,
    pub runs: usize,
    pub passed: usize,
    pub pass_rate: f64,
    pub verification_pass_rate: f64,
    pub distinct_final_trees: usize,
    pub median: SummaryStats,
    pub mean: MeanStats,
    pub delta_vs_baseline: DeltaStats,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SummaryStats {
    pub active_ms: Option<f64>,
    pub wall_ms: Option<f64>,
    pub external_wait_ms: Option<f64>,
    pub input_tokens: Option<f64>,
    pub cached_input_tokens: Option<f64>,
    pub output_tokens: Option<f64>,
    pub cache_hit_ratio: Option<f64>,
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MeanStats {
    pub active_ms: Option<f64>,
    pub wall_ms: Option<f64>,
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeltaStats {
    pub active_ms_pct: Option<f64>,
    pub wall_ms_pct: Option<f64>,
    pub input_tokens_pct: Option<f64>,
    pub output_tokens_pct: Option<f64>,
    pub cost_pct: Option<f64>,
}

pub struct ComparisonResult {
    pub manifest: ComparisonManifest,
    pub report: ComparisonReport,
}

struct LoadedRun {
    manifest: RunManifest,
    metrics: Option<Metrics>,
}

pub fn create(paths: &Paths, run_ids: &[String], name: Option<&str>) -> Result<ComparisonResult> {
    if run_ids.is_empty() {
        return Err(error("comparison requires at least one run"));
    }
    let mut runs = Vec::new();
    for run_id in run_ids {
        let directory = paths.runs.join(run_id);
        let manifest = read_json(&directory.join("manifest.json"))?;
        let metrics = if directory.join("metrics.json").is_file() {
            Some(read_json(&directory.join("metrics.json"))?)
        } else {
            None
        };
        runs.push(LoadedRun { manifest, metrics });
    }
    let casepack_id = runs[0].manifest.casepack_id.clone();
    if runs
        .iter()
        .any(|run| run.manifest.casepack_id != casepack_id)
    {
        let baseline: CasePack =
            read_json(&paths.casepacks.join(&casepack_id).join("manifest.json"))?;
        for run in runs
            .iter()
            .filter(|run| run.manifest.casepack_id != casepack_id)
        {
            let candidate: CasePack = read_json(
                &paths
                    .casepacks
                    .join(&run.manifest.casepack_id)
                    .join("manifest.json"),
            )?;
            if candidate.definition_sha256 != baseline.definition_sha256 {
                return Err(error(
                    "all runs in a comparison must use the same CasePack definition",
                ));
            }
        }
    }
    let comparison_id = new_id("cmp");
    let report = build_report(&comparison_id, &runs, name.unwrap_or(&casepack_id));
    let manifest = ComparisonManifest {
        schema_version: 1,
        comparison_id: comparison_id.clone(),
        created_at: iso_now(),
        name: report.name.clone(),
        casepack_id,
        run_ids: run_ids.to_vec(),
        variants: report
            .variants
            .iter()
            .map(|variant| VariantReference {
                name: variant.name.clone(),
                skillpack_id: variant.skillpack_id.clone(),
                run_ids: variant.run_ids.clone(),
            })
            .collect(),
        price_snapshot_sha256: runs
            .iter()
            .find_map(|run| run.manifest.price_snapshot_sha256.clone()),
    };
    let directory = paths.comparisons.join(&comparison_id);
    fs::create_dir_all(&directory)?;
    write_json(&directory.join("manifest.json"), &manifest)?;
    write_json(&directory.join("report.json"), &report)?;
    write_atomic(
        &directory.join("report.md"),
        render_markdown(&report).as_bytes(),
    )?;
    Ok(ComparisonResult { manifest, report })
}

pub fn render_table(report: &ComparisonReport) -> String {
    let headers = [
        "variant",
        "pass",
        "active",
        "wall",
        "input",
        "cache",
        "output",
        "cost",
        "Δ active",
    ];
    let rows: Vec<Vec<String>> = report
        .variants
        .iter()
        .map(|variant| {
            vec![
                variant.name.clone(),
                format!("{}%", (variant.pass_rate * 100.0).round()),
                format_ms(variant.median.active_ms),
                format_ms(variant.median.wall_ms),
                format_integer(variant.median.input_tokens),
                format_integer(variant.median.cached_input_tokens),
                format_integer(variant.median.output_tokens),
                format_usd(variant.median.cost_usd),
                format_delta(variant.delta_vs_baseline.active_ms_pct),
            ]
        })
        .collect();
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(index, header)| {
            rows.iter()
                .map(|row| row[index].chars().count())
                .max()
                .unwrap_or_default()
                .max(header.len())
        })
        .collect();
    let line = |row: &[String]| {
        row.iter()
            .enumerate()
            .map(|(index, cell)| format!("{cell:<width$}", width = widths[index]))
            .collect::<Vec<_>>()
            .join("  ")
    };
    let header_row = headers
        .iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>();
    let separator = widths
        .iter()
        .map(|width| "-".repeat(*width))
        .collect::<Vec<_>>();
    std::iter::once(line(&header_row))
        .chain(std::iter::once(line(&separator)))
        .chain(rows.iter().map(|row| line(row)))
        .collect::<Vec<_>>()
        .join("\n")
}

fn build_report(comparison_id: &str, runs: &[LoadedRun], name: &str) -> ComparisonReport {
    let mut groups: Vec<(String, Vec<&LoadedRun>)> = Vec::new();
    for run in runs {
        if let Some((_, group)) = groups
            .iter_mut()
            .find(|(variant, _)| variant == &run.manifest.variant)
        {
            group.push(run);
        } else {
            groups.push((run.manifest.variant.clone(), vec![run]));
        }
    }
    let mut variants: Vec<_> = groups
        .into_iter()
        .map(|(variant, runs)| summarize_variant(&variant, &runs))
        .collect();
    let baseline = variants[0].median.clone();
    for variant in &mut variants {
        variant.delta_vs_baseline = DeltaStats {
            active_ms_pct: percent_delta(variant.median.active_ms, baseline.active_ms),
            wall_ms_pct: percent_delta(variant.median.wall_ms, baseline.wall_ms),
            input_tokens_pct: percent_delta(variant.median.input_tokens, baseline.input_tokens),
            output_tokens_pct: percent_delta(variant.median.output_tokens, baseline.output_tokens),
            cost_pct: percent_delta(variant.median.cost_usd, baseline.cost_usd),
        };
    }
    ComparisonReport {
        schema_version: 1,
        comparison_id: comparison_id.into(),
        created_at: iso_now(),
        name: name.into(),
        baseline: variants[0].name.clone(),
        run_count: runs.len(),
        variants,
    }
}

fn summarize_variant(name: &str, runs: &[&LoadedRun]) -> VariantSummary {
    let metrics: Vec<&Metrics> = runs.iter().filter_map(|run| run.metrics.as_ref()).collect();
    let values = |selector: fn(&Metrics) -> Option<f64>| {
        metrics
            .iter()
            .filter_map(|metrics| selector(metrics))
            .collect::<Vec<_>>()
    };
    let active = values(|metrics| Some(metrics.active_ms));
    let wall = values(|metrics| Some(metrics.wall_ms));
    let costs = values(|metrics| {
        metrics
            .cost
            .as_ref()
            .filter(|cost| cost.available)
            .and_then(|cost| cost.total)
    });
    let passed = runs
        .iter()
        .filter(|run| run.manifest.status == "passed")
        .count();
    let final_trees: HashSet<_> = runs
        .iter()
        .filter_map(|run| {
            run.manifest
                .snapshots
                .as_ref()
                .map(|snapshot| &snapshot.final_tree)
        })
        .collect();
    VariantSummary {
        name: name.into(),
        skillpack_id: runs[0].manifest.skillpack_id.clone(),
        run_ids: runs.iter().map(|run| run.manifest.run_id.clone()).collect(),
        runs: runs.len(),
        passed,
        pass_rate: round(passed as f64 / runs.len() as f64, 4),
        verification_pass_rate: round(
            runs.iter()
                .filter(|run| {
                    run.metrics
                        .as_ref()
                        .and_then(|metrics| metrics.verification.as_ref())
                        .is_some_and(|verification| verification.passed)
                })
                .count() as f64
                / runs.len() as f64,
            4,
        ),
        distinct_final_trees: final_trees.len(),
        median: SummaryStats {
            active_ms: median(active.clone()),
            wall_ms: median(wall.clone()),
            external_wait_ms: median(values(|metrics| Some(metrics.external_wait_ms))),
            input_tokens: median(values(|metrics| {
                metrics
                    .tokens
                    .as_ref()
                    .map(|usage| usage.input_tokens as f64)
            })),
            cached_input_tokens: median(values(|metrics| {
                metrics
                    .tokens
                    .as_ref()
                    .map(|usage| usage.cached_input_tokens as f64)
            })),
            output_tokens: median(values(|metrics| {
                metrics
                    .tokens
                    .as_ref()
                    .map(|usage| usage.output_tokens as f64)
            })),
            cache_hit_ratio: median(values(|metrics| metrics.cache_hit_ratio)),
            cost_usd: median(costs.clone()),
        },
        mean: MeanStats {
            active_ms: mean(&active).map(|value| round(value, 1)),
            wall_ms: mean(&wall).map(|value| round(value, 1)),
            cost_usd: mean(&costs).map(|value| round(value, 8)),
        },
        delta_vs_baseline: DeltaStats::default(),
    }
}

fn render_markdown(report: &ComparisonReport) -> String {
    let mut lines = vec![
        format!("# {}", report.name),
        String::new(),
        format!("Comparison: `{}`  ", report.comparison_id),
        format!("Baseline: `{}`  ", report.baseline),
        format!("Runs: {}", report.run_count),
        String::new(),
        "| variant | pass | active | wall | input | cached | output | cost | final trees |".into(),
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|".into(),
    ];
    for variant in &report.variants {
        lines.push(format!(
            "| {} | {:.0}% | {} | {} | {} | {} | {} | {} | {} |",
            variant.name,
            variant.pass_rate * 100.0,
            format_ms(variant.median.active_ms),
            format_ms(variant.median.wall_ms),
            format_integer(variant.median.input_tokens),
            format_integer(variant.median.cached_input_tokens),
            format_integer(variant.median.output_tokens),
            format_usd(variant.median.cost_usd),
            variant.distinct_final_trees,
        ));
    }
    lines.extend([
        String::new(),
        "Deltas are available in `report.json`; lower time, token, and cost deltas are better."
            .into(),
        String::new(),
    ]);
    format!("{}\n", lines.join("\n"))
}

fn format_integer(value: Option<f64>) -> String {
    value
        .map(|value| format!("{}", value.round() as u64))
        .unwrap_or_else(|| "-".into())
}

fn format_delta(value: Option<f64>) -> String {
    value
        .map(|value| format!("{}{value:.1}%", if value > 0.0 { "+" } else { "" }))
        .unwrap_or_else(|| "-".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{CostEstimate, ParserMetrics, ToolMetrics, Usage, Verification};
    use crate::runner::Snapshots;
    use crate::state;
    use crate::store::create_case_pack;
    use crate::util::new_id;

    #[test]
    fn reports_medians_stability_and_deltas() {
        let root = std::env::temp_dir().join(new_id("comparison"));
        fs::create_dir_all(&root).unwrap();
        let paths = state::init(&root, false).unwrap();
        let specs = [
            ("run_A", "old", "spk_old", 1000.0, 0.010, "tree-old"),
            ("run_B", "old", "spk_old", 1200.0, 0.012, "tree-old"),
            ("run_C", "new", "spk_new", 800.0, 0.008, "tree-new-a"),
            ("run_D", "new", "spk_new", 900.0, 0.009, "tree-new-b"),
        ];
        for (id, variant, skillpack, active, cost, tree) in specs {
            let directory = paths.runs.join(id);
            fs::create_dir_all(&directory).unwrap();
            let manifest = RunManifest {
                schema_version: 1,
                run_id: id.into(),
                created_at: String::new(),
                completed_at: None,
                status: "passed".into(),
                variant: variant.into(),
                repetition: 1,
                casepack_id: "cpk_case".into(),
                skillpack_id: skillpack.into(),
                model: "model".into(),
                reasoning_effort: "xhigh".into(),
                sandbox: "workspace-write".into(),
                codex: None,
                price_snapshot_sha256: None,
                snapshots: Some(Snapshots {
                    workspace: "w".into(),
                    skill: "s".into(),
                    final_tree: tree.into(),
                }),
                artifacts: None,
                error: None,
            };
            let metrics = Metrics {
                wall_ms: active,
                active_ms: active,
                external_wait_ms: 0.0,
                external_wait: Vec::new(),
                agent_ms: None,
                time_to_first_token_ms: None,
                tokens: Some(Usage {
                    input_tokens: active as u64,
                    cached_input_tokens: active as u64 / 2,
                    output_tokens: 10,
                    reasoning_output_tokens: 0,
                }),
                cache_hit_ratio: Some(0.5),
                cost: Some(CostEstimate {
                    available: true,
                    model: "model".into(),
                    reason: None,
                    currency: Some("USD".into()),
                    input: None,
                    cache_read: None,
                    output: None,
                    total: Some(cost),
                    rates: None,
                }),
                tools: ToolMetrics::default(),
                parser: ParserMetrics::default(),
                verification: Some(Verification {
                    passed: true,
                    commands: Vec::new(),
                }),
            };
            write_json(&directory.join("manifest.json"), &manifest).unwrap();
            write_json(&directory.join("metrics.json"), &metrics).unwrap();
        }
        let ids = specs
            .iter()
            .map(|spec| spec.0.to_string())
            .collect::<Vec<_>>();
        let result = create(&paths, &ids, Some("demo")).unwrap();
        assert_eq!(result.report.variants[0].median.active_ms, Some(1100.0));
        assert_eq!(result.report.variants[1].median.active_ms, Some(850.0));
        assert_eq!(result.report.variants[1].distinct_final_trees, 2);
        assert_eq!(
            result.report.variants[1].delta_vs_baseline.active_ms_pct,
            Some(-22.7)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn compares_runs_from_identical_repacked_cases() {
        let root = std::env::temp_dir().join(new_id("repacked-case"));
        fs::create_dir_all(root.join("workspace")).unwrap();
        fs::write(root.join("workspace/input.txt"), "input\n").unwrap();
        let case_file = root.join("case.json");
        fs::write(
            &case_file,
            r#"{"name":"same","workspace":"workspace","prompt":"Run."}"#,
        )
        .unwrap();
        let paths = state::init(&root, false).unwrap();
        let first = create_case_pack(&case_file, &paths).unwrap();
        let second = create_case_pack(&case_file, &paths).unwrap();
        assert_ne!(first.casepack_id, second.casepack_id);
        assert_eq!(first.definition_sha256, second.definition_sha256);

        for (id, casepack_id, variant) in [
            ("run_first", first.casepack_id, "old"),
            ("run_second", second.casepack_id, "new"),
        ] {
            let directory = paths.runs.join(id);
            fs::create_dir_all(&directory).unwrap();
            write_json(
                &directory.join("manifest.json"),
                &RunManifest {
                    schema_version: 1,
                    run_id: id.into(),
                    created_at: String::new(),
                    completed_at: None,
                    status: "passed".into(),
                    variant: variant.into(),
                    repetition: 1,
                    casepack_id,
                    skillpack_id: format!("spk_{variant}"),
                    model: "model".into(),
                    reasoning_effort: "xhigh".into(),
                    sandbox: "workspace-write".into(),
                    codex: None,
                    price_snapshot_sha256: None,
                    snapshots: None,
                    artifacts: None,
                    error: None,
                },
            )
            .unwrap();
        }

        let result = create(
            &paths,
            &["run_first".into(), "run_second".into()],
            Some("repacked"),
        )
        .unwrap();
        assert_eq!(result.report.run_count, 2);
        fs::remove_dir_all(root).unwrap();
    }
}

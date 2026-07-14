use crate::analysis::{self, CreateAnalysis};
use crate::comparison::{self, ComparisonReport};
use crate::prices;
use crate::runner::{self, RunManifest, RunRequest};
use crate::state::{self, Paths};
use crate::store::{CasePack, SkillPack, create_case_pack, create_skill_pack, materialize_tree};
use crate::util::{parse_positive, read_json};
use crate::{Result, error};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub fn main(args: Vec<String>) -> Result<()> {
    let Some((command, rest)) = args.split_first() else {
        print_help();
        return Ok(());
    };
    if rest
        .iter()
        .any(|argument| matches!(argument.as_str(), "--help" | "-h"))
    {
        print_help();
        return Ok(());
    }
    match command.as_str() {
        "help" | "--help" | "-h" => print_help(),
        "version" | "--version" | "-V" => {
            println!("skillbench {}", env!("CARGO_PKG_VERSION"));
        }
        "init" => cmd_init(rest)?,
        "pack" => cmd_pack(rest)?,
        "bench" => cmd_bench(rest)?,
        "compare" => cmd_compare(rest)?,
        "analyze" => cmd_analyze(rest)?,
        "show" => cmd_show(rest)?,
        "list" => cmd_list(rest)?,
        "materialize" => cmd_materialize(rest)?,
        "prices" => cmd_prices(rest)?,
        _ => return Err(error(format!("unknown command: {command}"))),
    }
    Ok(())
}

fn cmd_init(args: &[String]) -> Result<()> {
    let args = ParsedArgs::parse(args)?;
    let root = root_option(&args, args.positionals.first())?;
    let paths = state::init(&root, args.flag("force"))?;
    println!("{}", paths.root.display());
    Ok(())
}

fn cmd_pack(args: &[String]) -> Result<()> {
    let Some((kind, rest)) = args.split_first() else {
        return Err(error("usage: skillbench pack <skill|case> PATH"));
    };
    let args = ParsedArgs::parse(rest)?;
    let source = args
        .positionals
        .first()
        .ok_or_else(|| error("usage: skillbench pack <skill|case> PATH"))?;
    let root = root_option(&args, None)?;
    let (paths, _) = state::load(&root)?;
    let value = match kind.as_str() {
        "skill" => serde_json::to_value(create_skill_pack(
            Path::new(source),
            &paths,
            args.option("label"),
        )?)?,
        "case" => serde_json::to_value(create_case_pack(Path::new(source), &paths)?)?,
        _ => return Err(error("usage: skillbench pack <skill|case> PATH")),
    };
    if args.flag("json") {
        print_json(&value)?;
    } else {
        let key = format!("{kind}pack_id");
        println!(
            "{}",
            value.get(key).and_then(Value::as_str).unwrap_or_default()
        );
    }
    Ok(())
}

fn cmd_bench(args: &[String]) -> Result<()> {
    let args = ParsedArgs::parse(args)?;
    let case_source = args
        .positionals
        .first()
        .ok_or_else(|| error("usage: skillbench bench CASE_OR_PACK --variant NAME=PATH_OR_PACK"))?;
    let variants = args
        .options("variant")
        .iter()
        .map(|value| parse_variant(value))
        .collect::<Result<Vec<_>>>()?;
    if variants.is_empty() {
        return Err(error(
            "usage: skillbench bench CASE_OR_PACK --variant NAME=PATH_OR_PACK",
        ));
    }
    let root = root_option(&args, None)?;
    let (paths, config) = state::load(&root)?;
    let runs_value = args
        .option("runs")
        .map(str::to_string)
        .unwrap_or_else(|| config.runs.to_string());
    let repetitions = parse_positive(&runs_value, "--runs")?;
    let model = args.option("model").unwrap_or(&config.model).to_string();
    let reasoning = args
        .option("reasoning")
        .unwrap_or(&config.reasoning_effort)
        .to_string();
    let sandbox = args
        .option("sandbox")
        .unwrap_or(&config.sandbox)
        .to_string();
    let casepack = resolve_case_pack(case_source, &paths)?;
    let mut skillpacks = Vec::<(String, SkillPack)>::new();
    for (name, source) in variants {
        skillpacks.push((
            name.clone(),
            resolve_skill_pack(&source, &paths, Some(&name))?,
        ));
    }
    if args.flag("dry-run") {
        print_json(&json!({
            "casepack_id": casepack.casepack_id,
            "variants": skillpacks.iter().map(|(name, pack)| json!({"name": name, "skillpack_id": pack.skillpack_id})).collect::<Vec<_>>(),
            "repetitions": repetitions,
            "model": model,
            "reasoning_effort": reasoning,
            "sandbox": sandbox,
        }))?;
        return Ok(());
    }
    let price_snapshot = prices::ensure(&paths, &config.pricing_url, args.flag("offline"))?;
    if price_snapshot.is_none() {
        eprintln!("skillbench: no price snapshot; cost will be unavailable");
    }
    let mut run_ids = Vec::new();
    for repetition in 1..=repetitions {
        let offset = (repetition - 1) % skillpacks.len();
        for index in 0..skillpacks.len() {
            let (variant, skillpack) = &skillpacks[(index + offset) % skillpacks.len()];
            eprintln!("skillbench: {variant} run {repetition}/{repetitions}");
            let outcome = runner::execute(RunRequest {
                paths: &paths,
                casepack: &casepack,
                skillpack,
                variant,
                repetition,
                model: &model,
                reasoning_effort: &reasoning,
                sandbox: &sandbox,
                price_snapshot: price_snapshot.as_ref(),
            })?;
            eprintln!(
                "skillbench: {} {}",
                outcome.manifest.run_id, outcome.manifest.status
            );
            run_ids.push(outcome.manifest.run_id);
        }
    }
    let result = comparison::create(&paths, &run_ids, Some(&casepack.name))?;
    println!("\n{}\n", comparison::render_table(&result.report));
    println!("{}", result.manifest.comparison_id);
    Ok(())
}

fn cmd_compare(args: &[String]) -> Result<()> {
    let args = ParsedArgs::parse(args)?;
    if args.positionals.is_empty() {
        return Err(error("usage: skillbench compare RUN_ID..."));
    }
    let root = root_option(&args, None)?;
    let (paths, _) = state::load(&root)?;
    let result = comparison::create(&paths, &args.positionals, args.option("name"))?;
    if args.flag("json") {
        print_json(&result.report)?;
    } else {
        println!(
            "{}\n\n{}",
            comparison::render_table(&result.report),
            result.manifest.comparison_id
        );
    }
    Ok(())
}

fn cmd_analyze(args: &[String]) -> Result<()> {
    if let Some((action, rest)) = args.split_first()
        && matches!(action.as_str(), "resume" | "note" | "fork")
    {
        let args = ParsedArgs::parse(rest)?;
        let analysis_id = args
            .positionals
            .first()
            .ok_or_else(|| error(format!("usage: skillbench analyze {action} ANALYSIS_ID")))?;
        let root = root_option(&args, None)?;
        let (paths, _) = state::load(&root)?;
        match action.as_str() {
            "resume" => {
                let prompt = args
                    .positionals
                    .iter()
                    .skip(1)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ");
                let manifest = analysis::resume(&paths, analysis_id, &prompt)?;
                println!("{}", manifest.analysis_id);
            }
            "note" => {
                let text = if let Some(file) = args.option("file") {
                    read_input(file)?
                } else {
                    args.positionals
                        .iter()
                        .skip(1)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                let event = analysis::note(
                    &paths,
                    analysis_id,
                    &text,
                    args.option("author").unwrap_or("human"),
                )?;
                println!("{event}");
            }
            "fork" => {
                let manifest = analysis::fork(&paths, analysis_id, args.option("by"))?;
                println!("{}", manifest.analysis_id);
            }
            _ => unreachable!(),
        }
        return Ok(());
    }
    let args = ParsedArgs::parse(args)?;
    let comparison_id = args
        .positionals
        .first()
        .ok_or_else(|| error("usage: skillbench analyze COMPARISON_ID [--by human|codex]"))?;
    let root = root_option(&args, None)?;
    let (paths, config) = state::load(&root)?;
    let manifest = analysis::create(
        &paths,
        comparison_id,
        CreateAnalysis {
            by: args.option("by").unwrap_or("human"),
            model: Some(args.option("model").unwrap_or(&config.model)),
            reasoning_effort: Some(args.option("reasoning").unwrap_or(&config.reasoning_effort)),
            parent_analysis_id: None,
            start: true,
        },
    )?;
    println!("{}", manifest.analysis_id);
    Ok(())
}

fn cmd_show(args: &[String]) -> Result<()> {
    let args = ParsedArgs::parse(args)?;
    let id = args
        .positionals
        .first()
        .ok_or_else(|| error("usage: skillbench show ID"))?;
    let root = root_option(&args, None)?;
    let (paths, _) = state::load(&root)?;
    if id.starts_with("cmp_") && !args.flag("json") {
        let report: ComparisonReport = read_json(&paths.comparisons.join(id).join("report.json"))?;
        println!("{}", comparison::render_table(&report));
    } else if id.starts_with("ana_") && !args.flag("json") {
        print!(
            "{}",
            fs::read_to_string(paths.analyses.join(id).join("summary.md"))?
        );
    } else {
        print_json(&load_object(&paths, id)?)?;
    }
    Ok(())
}

fn cmd_list(args: &[String]) -> Result<()> {
    let args = ParsedArgs::parse(args)?;
    let kind = args
        .positionals
        .first()
        .map(String::as_str)
        .unwrap_or("comparisons");
    let root = root_option(&args, None)?;
    let (paths, _) = state::load(&root)?;
    let directory = match kind {
        "runs" => &paths.runs,
        "comparisons" => &paths.comparisons,
        "analyses" => &paths.analyses,
        "skillpacks" => &paths.skillpacks,
        "casepacks" => &paths.casepacks,
        _ => {
            return Err(error(
                "list kind must be runs, comparisons, analyses, skillpacks, or casepacks",
            ));
        }
    };
    let mut ids = fs::read_dir(directory)?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect::<Vec<_>>();
    ids.sort();
    ids.reverse();
    println!("{}", ids.join("\n"));
    Ok(())
}

fn cmd_materialize(args: &[String]) -> Result<()> {
    let args = ParsedArgs::parse(args)?;
    let id = args
        .positionals
        .first()
        .ok_or_else(|| error("usage: skillbench materialize ID DESTINATION"))?;
    let destination = args
        .positionals
        .get(1)
        .map(PathBuf::from)
        .ok_or_else(|| error("usage: skillbench materialize ID DESTINATION"))?;
    let root = root_option(&args, None)?;
    let (paths, _) = state::load(&root)?;
    if destination.exists()
        && (destination.is_file() || fs::read_dir(&destination)?.next().is_some())
    {
        if !args.flag("force") {
            return Err(error(format!(
                "destination is not empty: {}",
                destination.display()
            )));
        }
        if destination.is_dir() {
            fs::remove_dir_all(&destination)?;
        } else {
            fs::remove_file(&destination)?;
        }
    }
    let digest = object_tree_sha(&paths, id)?;
    materialize_tree(&paths, &digest, &destination)?;
    println!("{}", destination.display());
    Ok(())
}

fn cmd_prices(args: &[String]) -> Result<()> {
    let Some((action, rest)) = args.split_first() else {
        return Err(error("usage: skillbench prices update"));
    };
    if action != "update" {
        return Err(error("usage: skillbench prices update"));
    }
    let args = ParsedArgs::parse(rest)?;
    let root = root_option(&args, None)?;
    let (paths, config) = state::load(&root)?;
    let snapshot = prices::update(&paths, args.option("url").unwrap_or(&config.pricing_url))?;
    println!("{}", snapshot.pointer.sha256);
    Ok(())
}

fn load_object(paths: &Paths, id: &str) -> Result<Value> {
    if id.starts_with("run_") {
        let directory = paths.runs.join(id);
        let manifest: Value = read_json(&directory.join("manifest.json"))?;
        let metrics = if directory.join("metrics.json").is_file() {
            read_json(&directory.join("metrics.json"))?
        } else {
            Value::Null
        };
        Ok(json!({ "manifest": manifest, "metrics": metrics }))
    } else if id.starts_with("cmp_") {
        Ok(json!({
            "manifest": read_json::<Value>(&paths.comparisons.join(id).join("manifest.json"))?,
            "report": read_json::<Value>(&paths.comparisons.join(id).join("report.json"))?,
        }))
    } else if id.starts_with("ana_") {
        Ok(
            json!({ "manifest": read_json::<Value>(&paths.analyses.join(id).join("manifest.json"))? }),
        )
    } else if id.starts_with("spk_") {
        Ok(
            json!({ "manifest": read_json::<Value>(&paths.skillpacks.join(id).join("manifest.json"))? }),
        )
    } else if id.starts_with("cpk_") {
        Ok(
            json!({ "manifest": read_json::<Value>(&paths.casepacks.join(id).join("manifest.json"))? }),
        )
    } else {
        Err(error(format!("unknown ID type: {id}")))
    }
}

fn object_tree_sha(paths: &Paths, id: &str) -> Result<String> {
    if id.starts_with("run_") {
        let manifest: RunManifest = read_json(&paths.runs.join(id).join("manifest.json"))?;
        manifest
            .snapshots
            .map(|snapshots| snapshots.final_tree)
            .ok_or_else(|| error("run has no final snapshot"))
    } else if id.starts_with("spk_") {
        Ok(read_json::<SkillPack>(&paths.skillpacks.join(id).join("manifest.json"))?.tree_sha256)
    } else if id.starts_with("cpk_") {
        Ok(
            read_json::<CasePack>(&paths.casepacks.join(id).join("manifest.json"))?
                .workspace_sha256,
        )
    } else if id.starts_with("ana_") {
        Ok(
            read_json::<analysis::AnalysisManifest>(
                &paths.analyses.join(id).join("manifest.json"),
            )?
            .subject
            .evidence_tree_sha256,
        )
    } else {
        Err(error(format!("ID cannot be materialized: {id}")))
    }
}

fn root_option(args: &ParsedArgs, positional: Option<&String>) -> Result<PathBuf> {
    let path = args
        .option("root")
        .map(PathBuf::from)
        .or_else(|| positional.map(PathBuf::from))
        .unwrap_or(env::current_dir()?);
    Ok(if path.is_absolute() {
        path
    } else {
        env::current_dir()?.join(path)
    })
}

fn parse_variant(value: &str) -> Result<(String, String)> {
    let (name, path) = value
        .split_once('=')
        .ok_or_else(|| error(format!("invalid --variant {value}; expected NAME=PATH")))?;
    if name.is_empty() || path.is_empty() {
        return Err(error(format!(
            "invalid --variant {value}; expected NAME=PATH"
        )));
    }
    Ok((name.into(), path.into()))
}

fn resolve_case_pack(source: &str, paths: &Paths) -> Result<CasePack> {
    let path = Path::new(source);
    if path.exists() || !source.starts_with("cpk_") {
        return create_case_pack(path, paths);
    }
    read_json(&paths.casepacks.join(source).join("manifest.json"))
        .map_err(|failure| error(format!("cannot load CasePack {source}: {failure}")))
}

fn resolve_skill_pack(source: &str, paths: &Paths, label: Option<&str>) -> Result<SkillPack> {
    let path = Path::new(source);
    if path.exists() || !source.starts_with("spk_") {
        return create_skill_pack(path, paths, label);
    }
    read_json(&paths.skillpacks.join(source).join("manifest.json"))
        .map_err(|failure| error(format!("cannot load SkillPack {source}: {failure}")))
}

fn print_json(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn read_input(path: &str) -> Result<String> {
    if path != "-" {
        return Ok(fs::read_to_string(path)?);
    }
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    Ok(input)
}

struct ParsedArgs {
    positionals: Vec<String>,
    options: HashMap<String, Vec<String>>,
    flags: HashSet<String>,
}

impl ParsedArgs {
    fn parse(args: &[String]) -> Result<Self> {
        let booleans = ["help", "json", "offline", "dry-run", "force"];
        let values = [
            "root",
            "label",
            "variant",
            "runs",
            "model",
            "reasoning",
            "sandbox",
            "name",
            "by",
            "file",
            "author",
            "url",
        ];
        let mut positionals = Vec::new();
        let mut options: HashMap<String, Vec<String>> = HashMap::new();
        let mut flags = HashSet::new();
        let mut index = 0;
        while index < args.len() {
            let token = &args[index];
            if token == "-h" {
                flags.insert("help".into());
            } else if let Some(option) = token.strip_prefix("--") {
                if let Some((key, value)) = option.split_once('=') {
                    if booleans.contains(&key) {
                        return Err(error(format!("--{key} does not take a value")));
                    }
                    if !values.contains(&key) {
                        return Err(error(format!("unknown option: --{key}")));
                    }
                    options.entry(key.into()).or_default().push(value.into());
                } else if booleans.contains(&option) {
                    flags.insert(option.into());
                } else {
                    if !values.contains(&option) {
                        return Err(error(format!("unknown option: --{option}")));
                    }
                    index += 1;
                    let value = args
                        .get(index)
                        .filter(|value| !value.starts_with("--"))
                        .ok_or_else(|| error(format!("--{option} requires a value")))?;
                    options
                        .entry(option.into())
                        .or_default()
                        .push(value.clone());
                }
            } else {
                positionals.push(token.clone());
            }
            index += 1;
        }
        Ok(Self {
            positionals,
            options,
            flags,
        })
    }

    fn option(&self, name: &str) -> Option<&str> {
        self.options
            .get(name)
            .and_then(|values| values.last())
            .map(String::as_str)
    }

    fn options(&self, name: &str) -> &[String] {
        self.options
            .get(name)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }
}

fn print_help() {
    println!(
        r#"skillbench — reproducible Codex skill benchmarks

Usage:
  skillbench --version
  skillbench init [DIR]
  skillbench pack skill PATH [--label NAME]
  skillbench pack case CASE.json
  skillbench bench CASE.json|CPK_ID --variant NAME=PATH|SPK_ID [...] [--runs N]
  skillbench compare RUN_ID...
  skillbench analyze COMPARISON_ID [--by human|codex]
  skillbench analyze resume ANALYSIS_ID "follow-up"
  skillbench analyze note ANALYSIS_ID --file note.md [--author NAME]
  skillbench analyze fork ANALYSIS_ID [--by human|codex]
  skillbench show ID [--json]
  skillbench list [runs|comparisons|analyses|skillpacks|casepacks]
  skillbench materialize ID DESTINATION
  skillbench prices update

Common options:
  --root DIR        project containing .skillbench (default: current directory)
  --model MODEL     Codex model (default: gpt-5.6-sol)
  --reasoning LEVEL reasoning effort (default: medium)
  --sandbox MODE    read-only, workspace-write, or danger-full-access
  --runs N          repetitions per variant (default: 1)
  --dry-run         freeze inputs and print the plan; zero Codex calls
  --offline         do not fetch a missing price snapshot; Codex still runs"#
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_repeated_variants() {
        let args = ParsedArgs::parse(&[
            "case.json".into(),
            "--variant".into(),
            "old=one".into(),
            "--variant=new=two".into(),
            "--dry-run".into(),
        ])
        .unwrap();
        assert_eq!(args.options("variant"), &["old=one", "new=two"]);
        assert!(args.flag("dry-run"));
    }

    #[test]
    fn rejects_unknown_options() {
        let error = ParsedArgs::parse(&["--run".into(), "3".into()])
            .err()
            .expect("unknown option should fail");
        assert_eq!(error.to_string(), "unknown option: --run");
    }

    #[test]
    fn subcommand_help_does_not_execute_the_command() {
        let root = std::env::temp_dir().join(crate::util::new_id("help"));
        main(vec![
            "init".into(),
            root.to_string_lossy().into_owned(),
            "--help".into(),
        ])
        .unwrap();
        assert!(!root.join(".skillbench").exists());
    }

    #[test]
    fn resolves_previously_frozen_pack_ids() {
        let root = std::env::temp_dir().join(crate::util::new_id("frozen-inputs"));
        let workspace = root.join("workspace");
        let skill = root.join("skill");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(&skill).unwrap();
        fs::write(workspace.join("input.txt"), "input\n").unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: frozen\ndescription: frozen\n---\n\n# Frozen\n",
        )
        .unwrap();
        fs::write(
            root.join("case.json"),
            r#"{"name":"frozen","workspace":"workspace","prompt":"Use $frozen."}"#,
        )
        .unwrap();
        let paths = state::init(&root, false).unwrap();
        let casepack = create_case_pack(&root.join("case.json"), &paths).unwrap();
        let skillpack = create_skill_pack(&skill, &paths, Some("baseline")).unwrap();

        let resolved_case = resolve_case_pack(&casepack.casepack_id, &paths).unwrap();
        let resolved_skill =
            resolve_skill_pack(&skillpack.skillpack_id, &paths, Some("ignored")).unwrap();
        assert_eq!(resolved_case.workspace_sha256, casepack.workspace_sha256);
        assert_eq!(resolved_skill.tree_sha256, skillpack.tree_sha256);
        assert_eq!(resolved_case.casepack_id, casepack.casepack_id);
        assert_eq!(resolved_skill.skillpack_id, skillpack.skillpack_id);
        fs::remove_dir_all(root).unwrap();
    }
}

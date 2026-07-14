use crate::Result;
use crate::util::{read_json, write_json};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub schema_version: u32,
    pub model: String,
    pub reasoning_effort: String,
    pub runs: usize,
    pub sandbox: String,
    pub pricing_url: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: 1,
            model: "gpt-5.6-sol".into(),
            reasoning_effort: "medium".into(),
            runs: 1,
            sandbox: "workspace-write".into(),
            pricing_url: "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Paths {
    pub project_root: PathBuf,
    pub root: PathBuf,
    pub config: PathBuf,
    pub store: PathBuf,
    pub skillpacks: PathBuf,
    pub casepacks: PathBuf,
    pub runs: PathBuf,
    pub comparisons: PathBuf,
    pub analyses: PathBuf,
    pub prices: PathBuf,
}

impl Paths {
    pub fn new(project_root: &Path) -> Self {
        let root = project_root.join(".skillbench");
        Self {
            project_root: project_root.to_path_buf(),
            config: root.join("config.json"),
            store: root.join("store/sha256"),
            skillpacks: root.join("skillpacks"),
            casepacks: root.join("casepacks"),
            runs: root.join("runs"),
            comparisons: root.join("comparisons"),
            analyses: root.join("analyses"),
            prices: root.join("prices"),
            root,
        }
    }
}

pub fn init(project_root: &Path, force: bool) -> Result<Paths> {
    let paths = Paths::new(
        &project_root
            .canonicalize()
            .unwrap_or_else(|_| project_root.to_path_buf()),
    );
    for directory in [
        &paths.store,
        &paths.skillpacks,
        &paths.casepacks,
        &paths.runs,
        &paths.comparisons,
        &paths.analyses,
        &paths.prices,
    ] {
        fs::create_dir_all(directory)?;
    }
    if force || !paths.config.exists() {
        write_json(&paths.config, &Config::default())?;
    }
    Ok(paths)
}

pub fn load(project_root: &Path) -> Result<(Paths, Config)> {
    let paths = init(project_root, false)?;
    let config = read_json(&paths.config)?;
    Ok((paths, config))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_projects_use_cost_safe_defaults() {
        let config = Config::default();
        assert_eq!(config.reasoning_effort, "medium");
        assert_eq!(config.runs, 1);
    }
}

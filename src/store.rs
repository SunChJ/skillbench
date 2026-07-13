use crate::state::Paths;
use crate::util::{iso_now, new_id, read_json, sha256_bytes, write_json};
use crate::{Result, error};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TreeManifest {
    pub schema_version: u32,
    pub sha256: String,
    pub files: usize,
    pub directories: usize,
    pub symlinks: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillPack {
    pub schema_version: u32,
    pub skillpack_id: String,
    pub created_at: String,
    pub label: String,
    pub skill_name: String,
    pub source_name: String,
    pub tree_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CasePack {
    pub schema_version: u32,
    pub casepack_id: String,
    pub created_at: String,
    pub definition_sha256: String,
    pub name: String,
    pub prompt: String,
    pub workspace_sha256: String,
    pub artifacts: Vec<String>,
    pub verify: Vec<String>,
    pub external_wait: Vec<WaitRule>,
    pub metadata: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitRule {
    pub name: String,
    #[serde(default)]
    pub tool_regex: Option<String>,
    #[serde(default)]
    pub command_regex: Option<String>,
    #[serde(default)]
    pub min_duration_ms: f64,
}

#[derive(Debug)]
struct SnapshotEntry {
    relative: String,
    path: PathBuf,
    kind: EntryKind,
    mode: u32,
    target: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    File,
    Directory,
    Symlink,
}

impl EntryKind {
    fn name(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
            Self::Symlink => "symlink",
        }
    }
}

#[derive(Debug, Deserialize)]
struct CaseSource {
    name: String,
    workspace: Option<String>,
    prompt: Option<String>,
    prompt_file: Option<String>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    artifacts: Vec<String>,
    verify: Option<VerifySource>,
    #[serde(default)]
    external_wait: Vec<WaitRule>,
    #[serde(default = "empty_object")]
    metadata: Value,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum VerifySource {
    One(String),
    Many(Vec<String>),
}

#[derive(Serialize)]
struct CaseDefinition<'a> {
    name: &'a str,
    prompt: &'a str,
    workspace_sha256: &'a str,
    artifacts: &'a [String],
    verify: &'a [String],
    external_wait: &'a [WaitRule],
    metadata: &'a Value,
}

pub fn pack_directory(source: &Path, paths: &Paths, exclude: &[String]) -> Result<TreeManifest> {
    let source = source.canonicalize()?;
    if !source.is_dir() {
        return Err(error(format!("not a directory: {}", source.display())));
    }
    let mut patterns = vec![".git".to_string(), ".skillbench".to_string()];
    patterns.extend(exclude.iter().cloned());
    let mut entries = Vec::new();
    walk(&source, &source, &patterns, &mut entries)?;
    entries.sort_by(|left, right| left.relative.cmp(&right.relative));

    let mut hasher = Sha256::new();
    let mut bytes = 0_u64;
    hasher.update(b"skillbench-tree-v1\0");
    for entry in &entries {
        hasher.update(entry.kind.name().as_bytes());
        hasher.update(b"\0");
        hasher.update(entry.mode.to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(entry.relative.as_bytes());
        hasher.update(b"\0");
        match entry.kind {
            EntryKind::File => {
                let mut file = File::open(&entry.path)?;
                let mut buffer = [0_u8; 64 * 1024];
                loop {
                    let count = file.read(&mut buffer)?;
                    if count == 0 {
                        break;
                    }
                    hasher.update(&buffer[..count]);
                    bytes += count as u64;
                }
            }
            EntryKind::Symlink => {
                hasher.update(entry.target.as_deref().unwrap_or_default().as_bytes())
            }
            EntryKind::Directory => {}
        }
        hasher.update(b"\0");
    }
    let digest = format!("{:x}", hasher.finalize());
    let destination = paths.store.join(&digest);
    let manifest_path = destination.join("manifest.json");
    if manifest_path.exists() {
        return read_json(&manifest_path);
    }

    let temp = paths
        .store
        .join(format!(".{digest}.tmp-{}", std::process::id()));
    if temp.exists() {
        fs::remove_dir_all(&temp)?;
    }
    let tree = temp.join("tree");
    fs::create_dir_all(&tree)?;
    for entry in &entries {
        let target = tree.join(&entry.relative);
        match entry.kind {
            EntryKind::Directory => fs::create_dir_all(&target)?,
            EntryKind::File => {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(&entry.path, &target)?;
                set_mode(&target, entry.mode)?;
            }
            EntryKind::Symlink => {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                create_symlink(entry.target.as_deref().unwrap_or_default(), &target)?;
            }
        }
    }
    let manifest = TreeManifest {
        schema_version: 1,
        sha256: digest.clone(),
        files: entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::File)
            .count(),
        directories: entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::Directory)
            .count(),
        symlinks: entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::Symlink)
            .count(),
        bytes,
    };
    write_json(&temp.join("manifest.json"), &manifest)?;
    match fs::rename(&temp, &destination) {
        Ok(()) => {}
        Err(_error) if destination.exists() => {
            fs::remove_dir_all(&temp)?;
            return read_json(&manifest_path);
        }
        Err(error) => return Err(error.into()),
    }
    Ok(manifest)
}

pub fn materialize_tree(paths: &Paths, digest: &str, destination: &Path) -> Result<()> {
    let source = paths.store.join(digest).join("tree");
    if !source.is_dir() {
        return Err(error(format!("snapshot not found: {digest}")));
    }
    fs::create_dir_all(destination)?;
    copy_tree(&source, destination)
}

pub fn create_skill_pack(
    skill_path: &Path,
    paths: &Paths,
    label: Option<&str>,
) -> Result<SkillPack> {
    let absolute = skill_path.canonicalize()?;
    let skill_file = absolute.join("SKILL.md");
    let content = fs::read_to_string(&skill_file)
        .map_err(|_| error(format!("missing SKILL.md: {}", absolute.display())))?;
    let skill_name = read_skill_name(&content)
        .or_else(|| {
            absolute
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_string)
        })
        .ok_or_else(|| error("skill path has no name"))?;
    let snapshot = pack_directory(&absolute, paths, &[])?;
    let manifest = SkillPack {
        schema_version: 1,
        skillpack_id: new_id("spk"),
        created_at: iso_now(),
        label: label.unwrap_or(&skill_name).to_string(),
        skill_name,
        source_name: absolute
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("skill")
            .to_string(),
        tree_sha256: snapshot.sha256,
    };
    let directory = paths.skillpacks.join(&manifest.skillpack_id);
    fs::create_dir_all(&directory)?;
    write_json(&directory.join("manifest.json"), &manifest)?;
    Ok(manifest)
}

pub fn create_case_pack(case_file: &Path, paths: &Paths) -> Result<CasePack> {
    let absolute = case_file.canonicalize()?;
    let source: CaseSource = read_json(&absolute)?;
    if source.name.trim().is_empty() {
        return Err(error("case name must be non-empty"));
    }
    let base = absolute
        .parent()
        .ok_or_else(|| error("case file has no parent"))?;
    let workspace_path = base.join(source.workspace.as_deref().unwrap_or("."));
    let prompt = match (source.prompt, source.prompt_file) {
        (Some(prompt), _) if !prompt.trim().is_empty() => prompt,
        (_, Some(path)) => fs::read_to_string(base.join(path))?,
        _ => return Err(error("case requires prompt or prompt_file")),
    };
    for (index, rule) in source.external_wait.iter().enumerate() {
        if rule.name.trim().is_empty() {
            return Err(error(format!("external_wait[{index}] requires a name")));
        }
        if rule.tool_regex.is_none() && rule.command_regex.is_none() {
            return Err(error(format!(
                "external_wait[{index}] requires tool_regex or command_regex"
            )));
        }
        if let Some(expression) = &rule.tool_regex {
            Regex::new(expression)?;
        }
        if let Some(expression) = &rule.command_regex {
            Regex::new(expression)?;
        }
        if rule.min_duration_ms < 0.0 {
            return Err(error(format!(
                "external_wait[{index}].min_duration_ms must be non-negative"
            )));
        }
    }
    let workspace = pack_directory(&workspace_path, paths, &source.exclude)?;
    let verify = match source.verify {
        None => Vec::new(),
        Some(VerifySource::One(command)) => vec![command],
        Some(VerifySource::Many(commands)) => commands,
    };
    let definition = CaseDefinition {
        name: &source.name,
        prompt: &prompt,
        workspace_sha256: &workspace.sha256,
        artifacts: &source.artifacts,
        verify: &verify,
        external_wait: &source.external_wait,
        metadata: &source.metadata,
    };
    let manifest = CasePack {
        schema_version: 1,
        casepack_id: new_id("cpk"),
        created_at: iso_now(),
        definition_sha256: sha256_bytes(&serde_json::to_vec(&definition)?),
        name: source.name,
        prompt,
        workspace_sha256: workspace.sha256,
        artifacts: source.artifacts,
        verify,
        external_wait: source.external_wait,
        metadata: source.metadata,
    };
    let directory = paths.casepacks.join(&manifest.casepack_id);
    fs::create_dir_all(&directory)?;
    write_json(&directory.join("manifest.json"), &manifest)?;
    Ok(manifest)
}

pub fn list_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut output = Vec::new();
    fn visit(root: &Path, directory: &Path, output: &mut Vec<PathBuf>) -> Result<()> {
        let mut entries = fs::read_dir(directory)?.collect::<std::result::Result<Vec<_>, _>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                visit(root, &path, output)?;
            } else if entry.file_type()?.is_file() {
                output.push(path.strip_prefix(root)?.to_path_buf());
            }
        }
        Ok(())
    }
    visit(root, root, &mut output)?;
    Ok(output)
}

pub fn matches_artifact(path: &str, patterns: &[String]) -> Result<bool> {
    for pattern in patterns {
        if glob_regex(pattern)?.is_match(path) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn walk(
    root: &Path,
    directory: &Path,
    exclude: &[String],
    output: &mut Vec<SnapshotEntry>,
) -> Result<()> {
    let mut entries = fs::read_dir(directory)?.collect::<std::result::Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let relative_path = path.strip_prefix(root)?;
        let relative = relative_path.to_string_lossy().replace('\\', "/");
        let name = entry.file_name().to_string_lossy().to_string();
        if is_excluded(&relative, &name, exclude)? {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)?;
        let file_type = metadata.file_type();
        if file_type.is_dir() {
            output.push(SnapshotEntry {
                relative: relative.clone(),
                path: path.clone(),
                kind: EntryKind::Directory,
                mode: 0o755,
                target: None,
            });
            walk(root, &path, exclude, output)?;
        } else if file_type.is_file() {
            output.push(SnapshotEntry {
                relative,
                path,
                kind: EntryKind::File,
                mode: executable_mode(&metadata),
                target: None,
            });
        } else if file_type.is_symlink() {
            let target = fs::read_link(&path)?;
            let resolved = path.parent().unwrap_or(root).join(&target).canonicalize()?;
            if !resolved.starts_with(root) {
                return Err(error(format!(
                    "external symlink cannot be frozen: {relative} -> {}",
                    target.display()
                )));
            }
            output.push(SnapshotEntry {
                relative,
                path,
                kind: EntryKind::Symlink,
                mode: 0o777,
                target: Some(target.to_string_lossy().to_string()),
            });
        } else {
            return Err(error(format!("unsupported filesystem entry: {relative}")));
        }
    }
    Ok(())
}

fn is_excluded(relative: &str, name: &str, patterns: &[String]) -> Result<bool> {
    for pattern in patterns {
        if !pattern.contains('/') && !pattern.contains('*') && !pattern.contains('?') {
            if name == pattern {
                return Ok(true);
            }
        } else if glob_regex(pattern)?.is_match(relative) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn glob_regex(pattern: &str) -> Result<Regex> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut output = String::from("^");
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '*' if chars.get(index + 1) == Some(&'*') => {
                index += 1;
                if chars.get(index + 1) == Some(&'/') {
                    output.push_str("(?:.*/)?");
                    index += 1;
                } else {
                    output.push_str(".*");
                }
            }
            '*' => output.push_str("[^/]*"),
            '?' => output.push_str("[^/]"),
            character => output.push_str(&regex::escape(&character.to_string())),
        }
        index += 1;
    }
    output.push('$');
    Ok(Regex::new(&output)?)
}

fn read_skill_name(content: &str) -> Option<String> {
    let mut lines = content.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if let Some(value) = line.strip_prefix("name:") {
            return Some(value.trim().trim_matches(['"', '\'']).to_string());
        }
    }
    None
}

fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)?;
    let mut entries = fs::read_dir(source)?.collect::<std::result::Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_tree(&from, &to)?;
        } else if file_type.is_file() {
            fs::copy(&from, &to)?;
            set_mode(&to, executable_mode(&fs::metadata(&from)?))?;
        } else if file_type.is_symlink() {
            create_symlink(&fs::read_link(&from)?.to_string_lossy(), &to)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn executable_mode(metadata: &fs::Metadata) -> u32 {
    if metadata.permissions().mode() & 0o111 != 0 {
        0o755
    } else {
        0o644
    }
}

#[cfg(not(unix))]
fn executable_mode(_: &fs::Metadata) -> u32 {
    0o644
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_mode(_: &Path, _: u32) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn create_symlink(target: &str, destination: &Path) -> Result<()> {
    symlink(target, destination)?;
    Ok(())
}

#[cfg(not(unix))]
fn create_symlink(_: &str, _: &Path) -> Result<()> {
    Err(error(
        "symlink snapshots are not supported on this platform",
    ))
}

fn empty_object() -> Value {
    Value::Object(Default::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state;
    use std::time::Duration;

    fn temp_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("skillbench-{name}-{}", new_id("test")));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn snapshots_are_content_addressed() {
        let root = temp_dir("store");
        let paths = state::init(&root, false).unwrap();
        let source = root.join("source");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("nested/value.txt"), "one\n").unwrap();
        let first = pack_directory(&source, &paths, &[]).unwrap();
        std::thread::sleep(Duration::from_millis(2));
        fs::write(source.join("nested/value.txt"), "one\n").unwrap();
        let second = pack_directory(&source, &paths, &[]).unwrap();
        assert_eq!(first.sha256, second.sha256);
        fs::write(source.join("nested/value.txt"), "two\n").unwrap();
        let third = pack_directory(&source, &paths, &[]).unwrap();
        assert_ne!(first.sha256, third.sha256);
        let restored = root.join("restored");
        materialize_tree(&paths, &first.sha256, &restored).unwrap();
        assert_eq!(
            fs::read_to_string(restored.join("nested/value.txt")).unwrap(),
            "one\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn packs_pin_skill_and_case_inputs() {
        let root = temp_dir("packs");
        let paths = state::init(&root, false).unwrap();
        let skill = root.join("skill");
        let workspace = root.join("workspace");
        fs::create_dir_all(&skill).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: demo\n---\n\n# Demo\n",
        )
        .unwrap();
        fs::write(workspace.join("input.txt"), "input\n").unwrap();
        let case_file = root.join("case.json");
        fs::write(
            &case_file,
            r#"{"name":"demo","workspace":"workspace","prompt":"Do it.","artifacts":["output.txt"]}"#,
        )
        .unwrap();
        let skillpack = create_skill_pack(&skill, &paths, Some("old")).unwrap();
        let casepack = create_case_pack(&case_file, &paths).unwrap();
        assert_eq!(skillpack.skill_name, "demo-skill");
        assert_eq!(casepack.prompt, "Do it.");
        assert!(skillpack.skillpack_id.starts_with("spk_"));
        assert!(casepack.casepack_id.starts_with("cpk_"));
        fs::remove_dir_all(root).unwrap();
    }
}

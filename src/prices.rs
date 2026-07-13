use crate::state::Paths;
use crate::util::{iso_now, read_json, sha256_bytes, write_atomic, write_json};
use crate::{Result, error};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PricePointer {
    pub schema_version: u32,
    pub sha256: String,
    pub fetched_at: String,
    pub source_url: String,
}

#[derive(Debug, Clone)]
pub struct PriceSnapshot {
    pub pointer: PricePointer,
    pub data: Value,
}

pub fn update(paths: &Paths, url: &str) -> Result<PriceSnapshot> {
    let output = Command::new("curl").args(["-fsSL", url]).output()?;
    if !output.status.success() {
        return Err(error(format!(
            "price download failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let data: Value = serde_json::from_slice(&output.stdout)?;
    let digest = sha256_bytes(&output.stdout);
    fs::create_dir_all(&paths.prices)?;
    let snapshot_path = paths.prices.join(format!("{digest}.json"));
    if !snapshot_path.exists() {
        write_atomic(&snapshot_path, &output.stdout)?;
    }
    let pointer = PricePointer {
        schema_version: 1,
        sha256: digest,
        fetched_at: iso_now(),
        source_url: url.into(),
    };
    write_json(&paths.prices.join("current.json"), &pointer)?;
    Ok(PriceSnapshot { pointer, data })
}

pub fn load_current(paths: &Paths) -> Result<Option<PriceSnapshot>> {
    let pointer_path = paths.prices.join("current.json");
    if !pointer_path.is_file() {
        return Ok(None);
    }
    let pointer: PricePointer = read_json(&pointer_path)?;
    let data = read_json(&paths.prices.join(format!("{}.json", pointer.sha256)))?;
    Ok(Some(PriceSnapshot { pointer, data }))
}

pub fn load_pinned(paths: &Paths, digest: Option<&str>) -> Result<Option<PriceSnapshot>> {
    let Some(digest) = digest else {
        return Ok(None);
    };
    let path = paths.prices.join(format!("{digest}.json"));
    if !path.is_file() {
        return Ok(None);
    }
    let data = read_json(&path)?;
    Ok(Some(PriceSnapshot {
        pointer: PricePointer {
            schema_version: 1,
            sha256: digest.into(),
            fetched_at: String::new(),
            source_url: String::new(),
        },
        data,
    }))
}

pub fn ensure(paths: &Paths, url: &str, offline: bool) -> Result<Option<PriceSnapshot>> {
    if let Some(snapshot) = load_current(paths)? {
        return Ok(Some(snapshot));
    }
    if offline {
        Ok(None)
    } else {
        update(paths, url).map(Some)
    }
}

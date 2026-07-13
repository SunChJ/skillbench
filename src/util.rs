use crate::{Result, error};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn new_id(prefix: &str) -> String {
    let millis = unix_ms() as u128;
    let mut bytes = [0_u8; 16];
    for (index, byte) in bytes[..6].iter_mut().enumerate() {
        *byte = ((millis >> (8 * (5 - index))) & 0xff) as u8;
    }
    if File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes[6..]))
        .is_err()
    {
        let mut hasher = Sha256::new();
        hasher.update(millis.to_be_bytes());
        hasher.update(std::process::id().to_be_bytes());
        hasher.update(
            FALLBACK_COUNTER
                .fetch_add(1, Ordering::Relaxed)
                .to_be_bytes(),
        );
        bytes[6..].copy_from_slice(&hasher.finalize()[..10]);
    }
    let value = u128::from_be_bytes(bytes);
    let mut encoded = [b'0'; 26];
    for (index, slot) in encoded.iter_mut().enumerate() {
        let shift = 125_i32 - (index as i32 * 5);
        let digit = if shift >= 0 {
            ((value >> shift) & 31) as usize
        } else {
            ((value << -shift) & 31) as usize
        };
        *slot = CROCKFORD[digit];
    }
    format!("{prefix}_{}", String::from_utf8_lossy(&encoded))
}

pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn iso_now() -> String {
    let millis = unix_ms() as i64;
    let seconds = millis / 1000;
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = day_seconds / 3600;
    let minute = (day_seconds % 3600) / 60;
    let second = day_seconds % 60;
    format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{:03}Z",
        millis.rem_euclid(1000)
    )
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_reader(File::open(path)?)?)
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    write_atomic(path, &bytes)
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&temp, bytes)?;
    fs::rename(&temp, path)?;
    Ok(())
}

pub fn append_jsonl<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    serde_json::to_writer(&mut file, value)?;
    file.write_all(b"\n")?;
    Ok(())
}

pub fn parse_positive(value: &str, label: &str) -> Result<usize> {
    let parsed = value.parse::<usize>()?;
    if parsed == 0 {
        return Err(error(format!("{label} must be a positive integer")));
    }
    Ok(parsed)
}

pub fn median(mut values: Vec<f64>) -> Option<f64> {
    values.retain(|value| value.is_finite());
    values.sort_by(f64::total_cmp);
    if values.is_empty() {
        None
    } else if values.len() % 2 == 1 {
        Some(values[values.len() / 2])
    } else {
        let middle = values.len() / 2;
        Some((values[middle - 1] + values[middle]) / 2.0)
    }
}

pub fn mean(values: &[f64]) -> Option<f64> {
    let values: Vec<_> = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .collect();
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

pub fn round(value: f64, digits: i32) -> f64 {
    let scale = 10_f64.powi(digits);
    (value * scale).round() / scale
}

pub fn percent_delta(value: Option<f64>, baseline: Option<f64>) -> Option<f64> {
    match (value, baseline) {
        (Some(value), Some(baseline)) if baseline != 0.0 => {
            Some(round((value - baseline) / baseline * 100.0, 1))
        }
        _ => None,
    }
}

pub fn format_ms(value: Option<f64>) -> String {
    match value {
        None => "-".into(),
        Some(value) if value < 1000.0 => format!("{}ms", value.round()),
        Some(value) if value < 10_000.0 => format!("{:.2}s", value / 1000.0),
        Some(value) => format!("{:.1}s", value / 1000.0),
    }
}

pub fn format_usd(value: Option<f64>) -> String {
    match value {
        None => "-".into(),
        Some(value) if value < 0.01 => format!("${value:.5}"),
        Some(value) => format!("${value:.3}"),
    }
}

fn civil_from_days(days_since_epoch: i64) -> (i64, i64, i64) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_prefixed_ulids() {
        let id = new_id("run");
        assert_eq!(id.len(), 30);
        assert!(id.starts_with("run_"));
    }

    #[test]
    fn epoch_date_conversion_is_correct() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_000), (2024, 10, 4));
    }
}

//! Bounded on-disk observations for secondary AXFR troubleshooting.
use std::{
    fs, io,
    path::Path,
    sync::Mutex,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;

const DIR: &str = ".secondary-status";

#[derive(Serialize)]
struct Observation {
    replica: String,
    attempted_at: u64,
    duration_ms: u64,
    outcome: &'static str,
    last_success_at: Option<u64>,
    error: Option<String>,
}

pub(super) fn telemetry_path(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str() == DIR)
}

pub(super) fn record(file: &Path, started: Instant, result: Result<bool, &str>) -> io::Result<()> {
    static WRITE: Mutex<()> = Mutex::new(());
    let Some(parent) = file.parent() else {
        return Ok(());
    };
    let Some(name) = file.file_name().and_then(|name| name.to_str()) else {
        return Ok(());
    };
    let replica = match std::env::var("DNS_REPLICA_ID") {
        Ok(value) => value,
        Err(_) => hostname::get()?.to_string_lossy().into_owned(),
    };
    if replica.is_empty()
        || replica.len() > 253
        || !replica
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    {
        return Err(io::Error::other("invalid secondary telemetry replica name"));
    }
    let dir = parent.join(DIR).join(name);
    fs::create_dir_all(&dir)?;
    let target = dir.join(format!("{replica}.toml"));
    let _guard = WRITE
        .lock()
        .map_err(|_| io::Error::other("secondary telemetry lock poisoned"))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    let last_success_at = if result.is_ok() {
        Some(now)
    } else {
        fs::read_to_string(&target)
            .ok()
            .and_then(|value| toml::from_str::<toml::Value>(&value).ok())
            .and_then(|value| value.get("last_success_at")?.as_integer()?.try_into().ok())
    };
    let outcome = match result {
        Ok(true) => "installed",
        Ok(false) => "unchanged",
        Err(_) => "failed",
    };
    let observation = Observation {
        replica,
        attempted_at: now,
        duration_ms: started.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
        outcome,
        last_success_at,
        error: result.err().map(|message| {
            message
                .chars()
                .filter(|ch| !ch.is_control())
                .take(256)
                .collect()
        }),
    };
    let temporary = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let data = toml::to_string(&observation).map_err(io::Error::other)?;
    let write = fs::write(&temporary, data).and_then(|_| fs::rename(&temporary, target));
    if write.is_err() {
        let _ = fs::remove_file(temporary);
    }
    write
}

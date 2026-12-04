//! Bounded on-disk observations for secondary AXFR troubleshooting.
use std::{
    fs, io,
    path::Path,
    sync::Mutex,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

const DIR: &str = ".secondary-status";

// This also bounds the amount read by the control plane.
const MAX_ATTEMPTS: usize = 16;
const MAX_FILE_BYTES: u64 = 64 * 1024;

#[derive(Clone, Deserialize, Serialize)]
struct Attempt {
    attempted_at: u64,
    duration_ms: u64,
    outcome: String,
    error: Option<String>,
    peer: Option<String>,
    key_name: Option<String>,
    serial: Option<u32>,
    snapshot_mac: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Observation {
    replica: String,
    attempted_at: u64,
    duration_ms: u64,
    outcome: String,
    last_success_at: Option<u64>,
    error: Option<String>,
    #[serde(default)]
    history: Vec<Attempt>,
}

fn outcome(result: Result<bool, &str>) -> &'static str {
    match result {
        Ok(true) => "installed",
        Ok(false) => "unchanged",
        Err(_) => "failed",
    }
}

#[cfg(feature = "prometheus-metrics")]
pub(super) fn record_metrics(started: Instant, result: Result<bool, &str>) {
    metrics::describe_counter!(
        "hickory_secondary_axfr_attempts_total",
        "Secondary AXFR attempts by validated outcome."
    );
    metrics::describe_histogram!(
        "hickory_secondary_axfr_duration_seconds",
        "Secondary AXFR attempt duration including validation and installation."
    );
    let result = outcome(result);
    metrics::counter!("hickory_secondary_axfr_attempts_total", "result" => result).increment(1);
    metrics::histogram!("hickory_secondary_axfr_duration_seconds", "result" => result)
        .record(started.elapsed().as_secs_f64());
}

pub(super) fn telemetry_path(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str() == DIR)
}

pub(super) fn record(
    file: &Path,
    started: Instant,
    peer: std::net::SocketAddr,
    key_name: Option<String>,
    serial: Option<u32>,
    observed_at: u64,
    snapshot_mac: Option<String>,
    result: Result<bool, &str>,
) -> io::Result<()> {
    use io::Read;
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
    let previous: Option<Observation> = (|| {
        let mut data = String::new();
        fs::File::open(&target)
            .ok()?
            .take(MAX_FILE_BYTES + 1)
            .read_to_string(&mut data)
            .ok()?;
        if data.len() as u64 > MAX_FILE_BYTES {
            return None;
        }
        toml::from_str(&data).ok()
    })();
    let last_success_at = if result.is_ok() {
        Some(now)
    } else {
        previous.as_ref().and_then(|value| value.last_success_at)
    };
    let attempt = Attempt {
        attempted_at: observed_at,
        duration_ms: started.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
        outcome: outcome(result).into(),
        error: result.err().map(|message| {
            message
                .chars()
                .filter(|ch| !ch.is_control())
                .take(256)
                .collect()
        }),
        peer: Some(peer.to_string()),
        key_name,
        serial,
        snapshot_mac,
    };
    let mut history = previous.map_or_else(Vec::new, |value| {
        if value.history.is_empty() {
            vec![Attempt {
                attempted_at: value.attempted_at,
                duration_ms: value.duration_ms,
                outcome: value.outcome,
                error: value.error,
                peer: None,
                key_name: None,
                serial: None,
                snapshot_mac: None,
            }]
        } else {
            value.history
        }
    });
    history.truncate(MAX_ATTEMPTS - 1);
    history.insert(0, attempt.clone());
    let observation = Observation {
        replica,
        attempted_at: attempt.attempted_at,
        duration_ms: attempt.duration_ms,
        outcome: attempt.outcome,
        last_success_at,
        error: attempt.error,
        history,
    };
    let temporary = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let data = toml::to_string(&observation).map_err(io::Error::other)?;
    let write = fs::write(&temporary, data).and_then(|_| fs::rename(&temporary, target));
    if write.is_err() {
        let _ = fs::remove_file(temporary);
    }
    write
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_preserves_success_and_bounds_failed_attempts() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("secondary.zone");
        let peer = "192.0.2.10:5353".parse().unwrap();
        record(
            &file,
            Instant::now(),
            peer,
            None,
            Some(42),
            42,
            None,
            Ok(true),
        )
        .unwrap();
        let error = format!("denied\n{}", "x".repeat(300));
        for _ in 0..MAX_ATTEMPTS + 1 {
            record(
                &file,
                Instant::now(),
                peer,
                Some("peer.example.".into()),
                None,
                43,
                None,
                Err(&error),
            )
            .unwrap();
        }
        let status_dir = directory.path().join(DIR).join(file.file_name().unwrap());
        let target = fs::read_dir(status_dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let data = fs::read_to_string(target).unwrap();
        assert!((data.len() as u64) < MAX_FILE_BYTES);
        let observation: Observation = toml::from_str(&data).unwrap();
        assert!(observation.last_success_at.is_some());
        assert_eq!(observation.history.len(), MAX_ATTEMPTS);
        let latest = &observation.history[0];
        assert_eq!(latest.outcome, "failed");
        assert_eq!(latest.peer.as_deref(), Some("192.0.2.10:5353"));
        assert_eq!(latest.key_name.as_deref(), Some("peer.example."));
        assert_eq!(latest.error.as_ref().unwrap().len(), 256);
        assert!(!latest.error.as_ref().unwrap().contains('\n'));
    }
}

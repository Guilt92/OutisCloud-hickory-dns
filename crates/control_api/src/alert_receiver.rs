use super::*;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

#[derive(Deserialize)]
struct Notification {
    version: String,
    alerts: Vec<Alert>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Alert {
    fingerprint: String,
    status: String,
    starts_at: chrono::DateTime<chrono::Utc>,
    labels: std::collections::BTreeMap<String, String>,
    annotations: std::collections::BTreeMap<String, String>,
}

async fn configured_token() -> Option<Vec<u8>> {
    let path = std::env::var_os("ALERTMANAGER_WEBHOOK_TOKEN_FILE")?;
    use std::os::unix::fs::PermissionsExt;
    let file = tokio::fs::File::open(path).await.ok()?;
    let metadata = file.metadata().await.ok()?;
    if !metadata.is_file()
        || !(32..=257).contains(&metadata.len())
        || metadata.permissions().mode() & 0o037 != 0
    {
        return None;
    }
    let mut buffer = String::new();
    file.take(257).read_to_string(&mut buffer).await.ok()?;
    let token = buffer.trim().as_bytes();
    if !(32..=256).contains(&token.len()) || !token.iter().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    Some(token.to_vec())
}

pub(crate) async fn receive(
    data: web::Data<AppState>,
    req: HttpRequest,
    bytes: web::Bytes,
) -> impl Responder {
    let Some(want) = configured_token().await else {
        return HttpResponse::ServiceUnavailable().finish();
    };
    let got = bearer_token(&req).unwrap_or_default().as_bytes();
    if got.len() != want.len() || got.iter().zip(want).fold(0, |diff, (a, b)| diff | (a ^ b)) != 0 {
        return HttpResponse::Unauthorized().finish();
    }
    if bytes.len() > 128 * 1024 {
        return HttpResponse::PayloadTooLarge().finish();
    }
    let Ok(payload) = serde_json::from_slice::<Notification>(&bytes) else {
        return HttpResponse::BadRequest().finish();
    };
    if payload.version != "4" || payload.alerts.is_empty() || payload.alerts.len() > 100 {
        return HttpResponse::BadRequest().finish();
    }
    let mut events = Vec::with_capacity(payload.alerts.len());
    for alert in payload.alerts {
        if alert.fingerprint.is_empty()
            || alert.fingerprint.len() > 64
            || !alert.fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
            || alert
                .labels
                .get("alertname")
                .is_none_or(|name| name.is_empty() || name.len() > 200)
        {
            return HttpResponse::BadRequest().finish();
        }
        let action = match alert.status.as_str() {
            "firing" => "monitoring_alert_firing",
            "resolved" => "monitoring_alert_resolved",
            _ => return HttpResponse::BadRequest().finish(),
        };
        let id = Uuid::from_bytes(
            Sha256::digest(
                format!(
                    "outis-alertmanager:v4:{}:{}:{action}",
                    alert.fingerprint,
                    alert.starts_at.to_rfc3339()
                )
                .as_bytes(),
            )[..16]
                .try_into()
                .expect("SHA256 prefix"),
        )
        .to_string();
        let details = serde_json::json!({
            "starts_at":alert.starts_at, "labels":alert.labels, "annotations":alert.annotations,
        });
        events.push((id, action, alert.fingerprint, details));
    }
    let events = &events;
    match data
        .db
        .run_transaction(3, |client| async move {
            for (id, action, fingerprint, details) in events {
                client
                    .execute(
                        "INSERT INTO audit_logs (id, action, resource_type, resource_id, details)
                 VALUES ($1::text::uuid, $2, 'monitoring_alert', $3, $4)
                 ON CONFLICT (id) DO NOTHING",
                        &[id, action, fingerprint, details],
                    )
                    .await?;
            }
            Ok(())
        })
        .await
    {
        Ok(()) => HttpResponse::NoContent().finish(),
        Err(error) => {
            warn!(
                "Alertmanager delivery could not be stored: {}",
                full_error_string(&error)
            );
            HttpResponse::ServiceUnavailable().finish()
        }
    }
}

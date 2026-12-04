//! Automatic retirement uses a separate, explicitly trusted validating resolver.

use super::*;
use chrono::{DateTime, Utc};
use hickory_proto::{
    dnssec::{Verifier, rdata::DNSSECRData},
    op::{Message, ResponseCode},
    rr::{RData, RecordType},
};
use std::net::SocketAddr;

struct RetirementCandidate {
    zone: String,
    domain: String,
    old_id: String,
    new_id: String,
    old_ds: Vec<serde_json::Value>,
    new_ds: Vec<serde_json::Value>,
    sampled_at: DateTime<Utc>,
}

impl RetirementCandidate {
    fn from_row(row: tokio_postgres::Row) -> Result<Self, String> {
        let domain: String = row.get(1);
        let old_ds = expected_key_ds(&domain, row.get(4), row.get(5), row.get(6), "active")?;
        let new_ds = expected_key_ds(&domain, row.get(7), row.get(8), row.get(9), "new")?;
        Ok(Self {
            zone: row.get(0),
            domain,
            old_id: row.get(2),
            new_id: row.get(3),
            old_ds,
            new_ds,
            sampled_at: row.get(10),
        })
    }

    async fn observe(&self, resolver: SocketAddr, cache_seconds: i32) -> Result<bool, String> {
        let (parent, child) = tokio::try_join!(
            ext::query_message(resolver, &self.domain, RecordType::DS),
            ext::query_message(resolver, &self.domain, RecordType::DNSKEY),
        )?;
        let parent = authenticated_answers(&parent, cache_seconds)
            .ok_or("parent DS is absent, unauthenticated, or has a TTL above the ceiling")?;
        let child = authenticated_answers(&child, cache_seconds)
            .ok_or("child DNSKEY is absent, unauthenticated, or has a TTL above the ceiling")?;

        // Require only supported DS records for the replacement. A stale,
        // unrelated or unknown DS makes the observation ineligible.
        let replacement_present = parent.iter().all(|record| {
            let RData::DNSSEC(DNSSECRData::DS(ds)) = record.data() else {
                return false;
            };
            let found = serde_json::json!({
                "key_tag": ds.key_tag(), "algorithm": u8::from(ds.algorithm()),
                "digest_type": u8::from(ds.digest_type()),
                "digest": data_encoding::HEXLOWER.encode(ds.digest()),
            });
            self.new_ds
                .iter()
                .any(|expected| ds_equal(expected, &found))
                && !self
                    .old_ds
                    .iter()
                    .any(|expected| ds_equal(expected, &found))
        });

        let serving_both = [&self.old_ds, &self.new_ds].into_iter().all(|expected| {
            child.iter().any(|record| {
                let RData::DNSSEC(DNSSECRData::DNSKEY(key)) = record.data() else {
                    return false;
                };
                [DigestType::SHA256, DigestType::SHA384]
                    .into_iter()
                    .any(|digest_type| {
                        let Ok(digest) = key.to_digest(record.name(), digest_type) else {
                            return false;
                        };
                        let found = serde_json::json!({
                            "key_tag": key.calculate_key_tag().ok(),
                            "algorithm": u8::from(key.algorithm()),
                            "digest_type": u8::from(digest_type),
                            "digest": data_encoding::HEXLOWER.encode(digest.as_ref()),
                        });
                        expected.iter().any(|expected| ds_equal(expected, &found))
                    })
            })
        });
        Ok(replacement_present && serving_both)
    }

    async fn record_and_retire(
        &self,
        data: &AppState,
        eligible: bool,
        resolver: SocketAddr,
        cache_seconds: i32,
    ) -> Result<bool, tokio_postgres::Error> {
        let resolver = resolver.to_string();
        let resolver = &resolver;
        data.db.run_transaction(3, |client| async move {
            let current = client.query_opt(
                "SELECT id FROM zones WHERE id = $1::text::uuid AND domain = $2
                   AND dnssec_enabled FOR UPDATE",
                &[&self.zone, &self.domain],
            ).await?;
            if current.is_none() {
                return Ok(false);
            }
            let keys = client.query(
                "SELECT id::text, status FROM dnssec_keys
                 WHERE zone_id = $1::text::uuid AND status IN ('active', 'new')
                 ORDER BY status FOR UPDATE",
                &[&self.zone],
            ).await?;
            if keys.len() != 2 || keys[0].get::<_, &str>(0) != self.old_id
                || keys[1].get::<_, &str>(0) != self.new_id {
                return Ok(false);
            }
            let observation = client.query_opt(
                "INSERT INTO dnssec_retirement_observations AS o
                   (zone_id, domain, active_key_id, replacement_key_id, checked_at, eligible_since, resolver, cache_seconds)
                 VALUES ($1::text::uuid, $2, $3::text::uuid, $4::text::uuid, $5,
                         CASE WHEN $6 THEN $5::timestamptz END, $8, $7)
                 ON CONFLICT (zone_id) DO UPDATE SET
                   domain = EXCLUDED.domain, active_key_id = EXCLUDED.active_key_id,
                   replacement_key_id = EXCLUDED.replacement_key_id, checked_at = EXCLUDED.checked_at,
                   resolver = EXCLUDED.resolver, cache_seconds = EXCLUDED.cache_seconds,
                   eligible_since = CASE WHEN NOT $6 THEN NULL
                     WHEN o.domain = EXCLUDED.domain
                      AND o.active_key_id = EXCLUDED.active_key_id
                      AND o.replacement_key_id = EXCLUDED.replacement_key_id
                      AND o.resolver = EXCLUDED.resolver AND o.cache_seconds = EXCLUDED.cache_seconds
                      AND o.checked_at >= EXCLUDED.checked_at - interval '10 minutes'
                     THEN COALESCE(o.eligible_since, EXCLUDED.checked_at)
                     ELSE EXCLUDED.checked_at END
                 WHERE o.checked_at < EXCLUDED.checked_at
                 RETURNING COALESCE(eligible_since <= checked_at - ($7::int * interval '1 second'), false)
                   AND checked_at >= transaction_timestamp() - interval '1 minute'",
                &[&self.zone, &self.domain, &self.old_id, &self.new_id,
                  &self.sampled_at, &eligible, &cache_seconds, &resolver],
            ).await?;
            if !observation.is_some_and(|row| row.get::<_, bool>(0)) {
                return Ok(false);
            }
            client.execute(
                "UPDATE dnssec_keys SET status = 'retired', retired_at = now() WHERE id = $1::text::uuid",
                &[&self.old_id],
            ).await?;
            client.execute(
                "UPDATE dnssec_keys SET status = 'active' WHERE id = $1::text::uuid",
                &[&self.new_id],
            ).await?;
            client.execute(
                "INSERT INTO publication_outbox (zone_domain, last_error)
                 VALUES ($1, 'scheduled DNSSEC retirement pending publication')
                 ON CONFLICT (zone_domain) DO UPDATE SET status = 'pending', attempts = 0,
                   next_attempt = now(), updated_at = clock_timestamp(), last_error = EXCLUDED.last_error",
                &[&self.domain],
            ).await?;
            client.execute(
                "INSERT INTO audit_logs (id, action, resource_type, resource_id, details)
                 VALUES ($1::text::uuid, 'dnssec_rollover_auto_retire', 'zone', $2, $3)",
                &[&Uuid::new_v4().to_string(), &self.zone,
                  &serde_json::json!({"retired_key_id":self.old_id,"active_key_id":self.new_id})],
            ).await?;
            Ok(true)
        }).await
    }
}

fn authenticated_answers(
    message: &Message,
    cache_seconds: i32,
) -> Option<Vec<&hickory_proto::rr::Record>> {
    if !message.authentic_data() || message.response_code() != ResponseCode::NoError {
        return None;
    }
    let question = message.queries().first()?;
    let answers: Vec<_> = message
        .answers()
        .iter()
        .filter(|record| {
            record.name() == question.name()
                && record.dns_class() == question.query_class()
                && record.record_type() == question.query_type()
        })
        .collect();
    (!answers.is_empty() && answers.iter().all(|r| r.ttl() <= cache_seconds as u32))
        .then_some(answers)
}

pub fn spawn_retirement_worker(data: AppState) {
    let Some(resolver) = std::env::var("DNSSEC_RETIRE_RESOLVER")
        .ok()
        .and_then(|value| value.parse::<SocketAddr>().ok())
        .filter(|resolver| resolver.ip().is_loopback() && resolver.port() != 0)
    else {
        return;
    };
    let Some(cache_seconds) = std::env::var("DNSSEC_RETIRE_CACHE_SECONDS")
        .ok()
        .and_then(|value| value.parse::<i32>().ok())
        .filter(|seconds| *seconds >= 3600)
    else {
        warn!(
            "DNSSEC_RETIRE_CACHE_SECONDS must be an explicit TTL ceiling of at least 3600 seconds"
        );
        return;
    };
    tokio::spawn(async move {
        loop {
            if let Err(error) = retire_due_keys(&data, resolver, cache_seconds).await {
                warn!(
                    "scheduled DNSSEC retirement scan failed: {}",
                    full_error_string(&error)
                );
            }
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    });
}

pub(super) async fn retire_due_keys(
    data: &AppState,
    resolver: SocketAddr,
    cache_seconds: i32,
) -> Result<(), tokio_postgres::Error> {
    let rows = data
        .db
        .query(
            "SELECT z.id::text, z.domain, a.id::text, n.id::text,
                a.key_tag, a.algorithm, a.public_key, n.key_tag, n.algorithm, n.public_key,
                clock_timestamp()
         FROM zones z
         JOIN dnssec_keys a ON a.zone_id = z.id AND a.status = 'active'
         JOIN dnssec_keys n ON n.zone_id = z.id AND n.status = 'new'
         LEFT JOIN dnssec_retirement_observations o ON o.zone_id = z.id
         WHERE z.dnssec_enabled
           AND (o.checked_at IS NULL OR o.checked_at < now() - interval '5 minutes')
         ORDER BY o.checked_at NULLS FIRST, z.id LIMIT 10",
            &[],
        )
        .await?;
    for row in rows {
        let candidate = match RetirementCandidate::from_row(row) {
            Ok(candidate) => candidate,
            Err(error) => {
                warn!("invalid DNSSEC retirement key metadata: {}", error);
                continue;
            }
        };
        let eligible = match candidate.observe(resolver, cache_seconds).await {
            Ok(eligible) => eligible,
            Err(error) => {
                log::debug!(
                    "DNSSEC retirement observation for {} ineligible: {}",
                    candidate.zone,
                    error
                );
                false
            }
        };
        candidate
            .record_and_retire(data, eligible, resolver, cache_seconds)
            .await?;
    }
    Ok(())
}

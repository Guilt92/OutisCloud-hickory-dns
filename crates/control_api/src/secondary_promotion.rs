use super::*;
use tokio::io::AsyncReadExt;

#[derive(Deserialize)]
pub(crate) struct Promotion {
    expected_serial: u32,
    confirm_primary_fenced: bool,
}

pub(crate) async fn promote(
    id: web::Path<String>,
    body: web::Json<Promotion>,
    data: web::Data<AppState>,
    request: HttpRequest,
) -> impl Responder {
    let Some(token) = auth_from_header(&request, &data.jwt_secret) else {
        return unauthorized();
    };
    if token.claims.role != "admin" {
        return HttpResponse::Forbidden().finish();
    }
    let id = id.into_inner();
    let access = match zone_access_at(&data.db, &id, &token, Level::Owner).await {
        Ok(access) => access,
        Err(response) => return response,
    };
    let conflict = |error| HttpResponse::Conflict().json(serde_json::json!({"error":error}));
    if !body.confirm_primary_fenced || !access.secondary || access.status != "active" {
        return conflict("promotion requires an active secondary and a fenced former primary");
    }
    let policy = match data.db.query_opt(
        "SELECT secondary_masters, secondary_tsig_name FROM zones WHERE id=$1::text::uuid AND zone_type='secondary'",
        &[&id],
    ).await {
        Ok(Some(row)) => row,
        Ok(None) => return conflict("secondary changed before promotion"),
        Err(_) => return HttpResponse::ServiceUnavailable().finish(),
    };
    let peers: Vec<String> = policy.get(0);
    let key_name: Option<String> = policy.get(1);
    let file = zone_file_generator::secondary_zone_path(
        std::path::Path::new(data.dns_manager.zone_dir()),
        &id,
    );
    let Ok(source) = tokio::fs::File::open(&file).await else {
        return conflict("secondary transfer file unavailable");
    };
    let Ok(last_modified) = source.metadata().await.and_then(|m| m.modified()) else {
        return conflict("secondary snapshot timestamp unavailable");
    };
    let mut snapshot = String::new();
    if source
        .take((zone_ops::MAX_BIND_IMPORT_BYTES + 1) as u64)
        .read_to_string(&mut snapshot)
        .await
        .is_err()
    {
        return conflict("cannot read secondary snapshot");
    }
    if snapshot.lines().any(|line| {
        matches!(
            line.split_whitespace().nth(3),
            Some("RRSIG" | "DNSKEY" | "CDS" | "CDNSKEY")
        )
    }) {
        return conflict("signed secondary promotion requires a coordinated DNSSEC transition");
    }
    let Ok(records) = zone_ops::parse_bind_zone(&access.domain, &snapshot) else {
        return conflict("secondary snapshot cannot be imported");
    };
    let Some(soa) = records
        .iter()
        .find(|row| row.name == "@" && row.record_type == "SOA")
    else {
        return conflict("secondary snapshot lacks an apex SOA");
    };
    let mut soa_fields: Vec<_> = soa.value.split_whitespace().map(str::to_owned).collect();
    if soa_fields.len() != 7 || soa_fields[2].parse::<u32>().ok() != Some(body.expected_serial) {
        return conflict("secondary SOA serial does not match the confirmed serial");
    }
    let expire = soa_fields[5].parse::<u64>().unwrap_or_default();
    if let Some(key_name) = &key_name {
        if !zone_file_generator::verify_secondary_snapshot(
            &file,
            &snapshot,
            key_name,
            &peers,
            body.expected_serial,
            expire,
        )
        .await
        {
            return conflict("secondary snapshot lacks current TSIG transfer verification");
        }
    } else if last_modified
        .elapsed()
        .map_or(true, |age| age.as_secs() >= expire)
    {
        return conflict("secondary snapshot has expired");
    }
    let Some(next_serial) = body.expected_serial.checked_add(1) else {
        return conflict("secondary serial cannot safely advance in the publication model");
    };
    soa_fields[2] = next_serial.to_string();
    let mut candidate = Vec::with_capacity(records.len());
    for row in records {
        let ttl = row.ttl.unwrap_or(3600);
        let Ok(ttl) = i32::try_from(ttl) else {
            return conflict("secondary record TTL is outside the publication model");
        };
        let value = if row.record_type == "SOA" {
            soa_fields.join(" ")
        } else {
            row.value
        };
        candidate.push(RecordRow {
            name: row.name,
            rtype: row.record_type,
            value,
            ttl,
            priority: row.priority.unwrap_or(0),
        });
    }
    let mut delegated: Vec<_> = candidate
        .iter()
        .filter(|row| row.name == "@" && row.rtype == "NS")
        .map(|row| row.value.trim_end_matches('.').to_ascii_lowercase())
        .collect();
    delegated.sort();
    delegated.dedup();
    let mut configured: Vec<_> = match allowed_nameservers(&data.db).await {
        Ok(value) => value
            .into_iter()
            .map(|name| name.trim_end_matches('.').to_ascii_lowercase())
            .collect(),
        Err(_) => return HttpResponse::ServiceUnavailable().finish(),
    };
    configured.sort();
    configured.dedup();
    if delegated.is_empty() || delegated != configured {
        return conflict("secondary apex NS does not match the configured primary nameservers");
    }
    if precheck_zone_change(&data.db, &access.domain, candidate.clone())
        .await
        .is_err()
    {
        return conflict("secondary snapshot cannot be served as a managed primary");
    }

    let names: Vec<_> = candidate.iter().map(|row| row.name.as_str()).collect();
    let kinds: Vec<_> = candidate.iter().map(|row| row.rtype.as_str()).collect();
    let values: Vec<_> = candidate.iter().map(|row| row.value.as_str()).collect();
    let ttls: Vec<_> = candidate.iter().map(|row| row.ttl).collect();
    let priorities: Vec<_> = candidate.iter().map(|row| row.priority).collect();
    let ids: Vec<_> = candidate
        .iter()
        .map(|_| Uuid::new_v4().to_string())
        .collect();
    let domain = &access.domain;
    let zone_id = &id;
    let (names, kinds, values, ttls, priorities, ids) =
        (&names, &kinds, &values, &ttls, &priorities, &ids);
    let (peers, key_name) = (&peers, &key_name);
    let promoted = data.db.run_transaction(3, |client| async move {
        let changed = client.execute(
            "UPDATE zones SET zone_type='primary', secondary_masters='{}', secondary_tsig_name=NULL, updated_at=now()
             WHERE id=$1::text::uuid AND domain=$2 AND zone_type='secondary' AND status='active'
             AND secondary_masters = $3 AND secondary_tsig_name IS NOT DISTINCT FROM $4
             AND NOT EXISTS (SELECT 1 FROM records WHERE zone_id=$1::text::uuid)",
            &[zone_id, domain, peers, key_name],
        ).await?;
        if changed != 1 {
            return Ok(false);
        }
        client.execute(
            "INSERT INTO records (id, zone_id, name, record_type, value, ttl, priority)
             SELECT r.id::uuid, $1::text::uuid, r.name, r.kind, r.value, r.ttl, r.priority
             FROM unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::int4[], $7::int4[])
               AS r(id, name, kind, value, ttl, priority)",
            &[zone_id, ids, names, kinds, values, ttls, priorities],
        ).await?;
        client.execute(
            "INSERT INTO publication_outbox (zone_domain,last_error) VALUES ($1,'secondary promotion pending publication')
             ON CONFLICT (zone_domain) DO UPDATE SET status='pending', attempts=0,
                 next_attempt=now(), updated_at=clock_timestamp(), last_error=EXCLUDED.last_error",
            &[domain],
        ).await?;
        Ok(true)
    }).await;
    match promoted {
        Ok(true) => {}
        Ok(false) => return conflict("secondary changed before promotion"),
        Err(error) => {
            warn!("secondary promotion failed: {}", full_error_string(&error));
            return HttpResponse::ServiceUnavailable().finish();
        }
    }
    let pending = publish(&data.dns_manager, &data.db, Some(domain))
        .await
        .is_err();
    audit(
        &data.db,
        Some(&token.claims.sub),
        "promote_secondary",
        "zone",
        Some(id),
        &request,
        serde_json::json!({"previous_serial":body.expected_serial,"publication_pending":pending}),
    )
    .await;
    HttpResponse::Accepted()
        .json(serde_json::json!({"zone_type":"primary","publication_pending":pending}))
}

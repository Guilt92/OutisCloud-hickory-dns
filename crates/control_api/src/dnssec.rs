//! DNSSEC key management and DS records.
//!
//! Each signed zone uses one combined signing key (CSK, flags 257: zone key +
//! secure entry point) per generation. The DNS server loads the private key
//! files named in `named.toml` and signs the zone when it loads; this module
//! generates the keys, remembers them in the database, derives the DS records
//! the operator must publish at the registrar, and implements a safe
//! double-signing key rollover:
//!
//!   enable    -> one active key; publish its DS at the parent
//!   rollover  -> a second key joins ("new"); both sign; publish the new DS,
//!                keep the old DS until its TTL has expired
//!   complete  -> the old key is retired and removed from the zone
//!   disable   -> keys are retired; requires `confirm_ds_removed` because a DS
//!                without a matching DNSKEY makes the zone BOGUS for validators
//!
//! Private keys are PKCS#8 PEM files (mode `DNSSEC_KEY_MODE`, default 0640)
//! under `<zone dir>/dnssec-keys/`, never stored in the database or returned
//! by the API. Back this directory up together with the database.
//!
//! GeoDNS and DNSSEC are mutually exclusive per zone: geo answers are
//! synthesised per client and cannot carry a valid pre-computed signature.

#[path = "dnssec_retirement.rs"]
mod retirement;
pub use retirement::spawn_retirement_worker;
#[cfg(test)]
pub(crate) async fn scan_retirement_for_test(
    data: &AppState,
    resolver: std::net::SocketAddr,
    ceiling: i32,
) -> Result<(), tokio_postgres::Error> {
    retirement::retire_due_keys(data, resolver, ceiling).await
}

use super::*;
use hickory_proto::dnssec::{
    Algorithm, DigestType, PublicKey, PublicKeyBuf, SigningKey,
    crypto::{EcdsaSigningKey, Ed25519SigningKey},
    rdata::{DNSKEY, DS},
};
use hickory_proto::rr::Name;
use rustls_pki_types::PrivatePkcs8KeyDer;
use std::str::FromStr;

pub const DEFAULT_ALGORITHM: &str = "ECDSAP256SHA256";

pub fn parse_algorithm(s: &str) -> Option<Algorithm> {
    match s.trim().to_ascii_uppercase().as_str() {
        "ECDSAP256SHA256" | "13" => Some(Algorithm::ECDSAP256SHA256),
        "ECDSAP384SHA384" | "14" => Some(Algorithm::ECDSAP384SHA384),
        "ED25519" | "15" => Some(Algorithm::ED25519),
        _ => None,
    }
}

pub fn algorithm_name(a: Algorithm) -> &'static str {
    match a {
        Algorithm::ECDSAP256SHA256 => "ECDSAP256SHA256",
        Algorithm::ECDSAP384SHA384 => "ECDSAP384SHA384",
        Algorithm::ED25519 => "ED25519",
        _ => "UNSUPPORTED",
    }
}

/// A freshly generated key: the private PEM (to be written once, then never
/// shown again) and the public data stored in the database.
pub struct NewKey {
    material: Vec<u8>,
    pub key_tag: u16,
    pub algorithm: Algorithm,
    pub public_key: Vec<u8>,
}

fn pem_encode(der: &[u8]) -> String {
    let b64 = data_encoding::BASE64.encode(der);
    let mut out = String::from("-----BEGIN PRIVATE KEY-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap());
        out.push('\n');
    }
    out.push_str("-----END PRIVATE KEY-----\n");
    out
}

pub fn dnskey_for(algorithm: Algorithm, public_key: &[u8]) -> DNSKEY {
    // flags 257 = zone key + secure entry point, exactly what the server publishes
    DNSKEY::new(
        true,
        true,
        false,
        PublicKeyBuf::new(public_key.to_vec(), algorithm),
    )
}

pub fn generate_key(algorithm: Algorithm) -> Result<NewKey, String> {
    let (der, public): (PrivatePkcs8KeyDer<'static>, Vec<u8>) =
        match algorithm {
            Algorithm::ECDSAP256SHA256 | Algorithm::ECDSAP384SHA384 => {
                let der = EcdsaSigningKey::generate_pkcs8(algorithm)
                    .map_err(|e| format!("key generation failed: {e}"))?;
                let key = EcdsaSigningKey::from_pkcs8(&der, algorithm)
                    .map_err(|e| format!("generated key unusable: {e}"))?;
                let public = key
                    .to_public_key()
                    .map_err(|e| e.to_string())?
                    .public_bytes()
                    .to_vec();
                (der, public)
            }
            Algorithm::ED25519 => {
                let der = Ed25519SigningKey::generate_pkcs8()
                    .map_err(|e| format!("key generation failed: {e}"))?;
                let key = Ed25519SigningKey::from_pkcs8(&der)
                    .map_err(|e| format!("generated key unusable: {e}"))?;
                let public = key
                    .to_public_key()
                    .map_err(|e| e.to_string())?
                    .public_bytes()
                    .to_vec();
                (der, public)
            }
            _ => return Err(
                "unsupported DNSSEC algorithm (use ECDSAP256SHA256, ECDSAP384SHA384 or ED25519)"
                    .into(),
            ),
        };
    let key_tag = dnskey_for(algorithm, &public)
        .calculate_key_tag()
        .map_err(|e| e.to_string())?;
    Ok(NewKey {
        material: pem_encode(der.secret_pkcs8_der()).into_bytes(),
        key_tag,
        algorithm,
        public_key: public,
    })
}

fn provision_key(domain: &str, algorithm: Algorithm) -> Result<NewKey, String> {
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};
    let Some(directory) = std::env::var_os("DNSSEC_SIGNING_REFERENCES_DIR") else {
        return generate_key(algorithm);
    };
    let directory = PathBuf::from(directory);
    let metadata = fs::symlink_metadata(&directory).map_err(|e| e.to_string())?;
    if !directory.is_absolute() || !metadata.is_dir() || metadata.permissions().mode() & 0o022 != 0
    {
        return Err("DNSSEC signing references require a protected absolute directory".into());
    }
    let path = directory.join(format!(
        "{}.{}.reference",
        domain.trim_end_matches('.'),
        u8::from(algorithm)
    ));
    if path.parent() != Some(directory.as_path()) {
        return Err("invalid DNSSEC signing reference path".into());
    }
    let metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.len() > 1024 || metadata.permissions().mode() & 0o022 != 0 {
        return Err("DNSSEC signing reference must be a protected regular file".into());
    }
    let material = fs::read(path).map_err(|e| e.to_string())?;
    let reference = hickory_key_store::SigningReference::parse(&material)
        .map_err(|e| e.to_string())?
        .ok_or("provider signing reference required")?;
    if reference.algorithm != u8::from(algorithm) {
        return Err("DNSSEC signing reference algorithm mismatch".into());
    }
    let mut challenge = [0u8; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut challenge)
        .map_err(|_| "DNSSEC signing challenge generation failed")?;
    let signature = reference.sign(&challenge).map_err(|e| e.to_string())?;
    PublicKeyBuf::new(reference.public_key.clone(), algorithm)
        .verify(&challenge, &signature)
        .map_err(|_| "DNSSEC provider signing proof failed")?;
    let key_tag = dnskey_for(algorithm, &reference.public_key)
        .calculate_key_tag()
        .map_err(|e| e.to_string())?;
    Ok(NewKey {
        material,
        key_tag,
        algorithm,
        public_key: reference.public_key,
    })
}

/// `zone. IN DNSKEY 257 3 13 <base64>`
pub fn dnskey_text(zone: &str, algorithm: Algorithm, public_key: &[u8]) -> String {
    format!(
        "{}. IN DNSKEY {}",
        zone.trim_end_matches('.'),
        dnskey_for(algorithm, public_key)
    )
}

/// DS records (SHA-256 and SHA-384 digests) for the key, in presentation form.
pub fn ds_records(
    zone: &str,
    algorithm: Algorithm,
    public_key: &[u8],
) -> Result<Vec<serde_json::Value>, String> {
    let name =
        Name::from_str(&format!("{}.", zone.trim_end_matches('.'))).map_err(|e| e.to_string())?;
    let dnskey = dnskey_for(algorithm, public_key);
    let tag = dnskey.calculate_key_tag().map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (dt, label) in [
        (DigestType::SHA256, "SHA-256"),
        (DigestType::SHA384, "SHA-384"),
    ] {
        let digest = dnskey.to_digest(&name, dt).map_err(|e| e.to_string())?;
        let ds = DS::new(tag, algorithm, dt, digest.as_ref().to_vec());
        out.push(serde_json::json!({
            "key_tag": tag, "algorithm": u8::from(algorithm), "digest_type": u8::from(dt), "digest_name": label,
            "digest": data_encoding::HEXUPPER.encode(digest.as_ref()),
            "text": format!("{}. IN DS {}", zone.trim_end_matches('.'), ds),
        }));
    }
    Ok(out)
}

pub fn key_dir(zone_dir: &str) -> std::path::PathBuf {
    std::path::Path::new(zone_dir).join("dnssec-keys")
}

fn install_new_key_file(tmp: &std::path::Path, path: &std::path::Path) -> std::io::Result<()> {
    // A hard link into the same directory is atomic and refuses an existing
    // target. The temporary file is unlinked only after the new name exists.
    let result = std::fs::hard_link(tmp, path);
    let _ = std::fs::remove_file(tmp);
    result
}

/// Write the private key atomically with restrictive permissions.
fn write_key_file(path: &std::path::Path, material: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let stored = if material.starts_with(hickory_key_store::SIGNING_REFERENCE_MAGIC) {
        material.to_vec()
    } else {
        hickory_key_store::encrypt_configured(material)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?
    };
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let tmp = path.with_file_name(tmp_name);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    if let Err(error) = f.write_all(&stored).and_then(|_| f.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    drop(f);
    // rename() replaces an existing destination. Two writers can both pass
    // the earlier path.exists() check; replacing then deleting on a losing
    // database insert would destroy the winner's private key. hard_link() is
    // atomic and fails if another writer already installed this key tag.
    install_new_key_file(&tmp, path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    if let Some(dir) = path.parent() {
        if let Ok(dir) = std::fs::File::open(dir) {
            dir.sync_all()?;
        }
    }
    Ok(())
}

pub fn key_file_name(zone: &str, key_tag: u16) -> String {
    format!(
        "{}.{}.pem",
        zone.trim_end_matches('.').to_ascii_lowercase(),
        key_tag
    )
}

// ---------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------

pub const SCHEMA: &str = "
    ALTER TABLE zones ADD COLUMN IF NOT EXISTS dnssec_enabled BOOLEAN NOT NULL DEFAULT false;
    ALTER TABLE zones ADD COLUMN IF NOT EXISTS dnssec_proof_type TEXT NOT NULL DEFAULT 'nsec';
    ALTER TABLE zones ADD COLUMN IF NOT EXISTS dnssec_nsec3_salt TEXT NOT NULL DEFAULT '';
    ALTER TABLE zones ADD COLUMN IF NOT EXISTS dnssec_nsec3_iterations INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE zones ADD COLUMN IF NOT EXISTS dnssec_nsec3_opt_out BOOLEAN NOT NULL DEFAULT false;
    DO $$ BEGIN
        IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname='zones_dnssec_proof_type_check') THEN
            ALTER TABLE zones ADD CONSTRAINT zones_dnssec_proof_type_check CHECK (dnssec_proof_type IN ('nsec', 'nsec3'));
        END IF;
        IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname='zones_dnssec_nsec3_iterations_check') THEN
            ALTER TABLE zones ADD CONSTRAINT zones_dnssec_nsec3_iterations_check CHECK (dnssec_nsec3_iterations BETWEEN 0 AND 150);
        END IF;
        IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname='zones_dnssec_nsec3_salt_hex_check') THEN
            ALTER TABLE zones ADD CONSTRAINT zones_dnssec_nsec3_salt_hex_check CHECK (dnssec_nsec3_salt ~ '^([0-9a-fA-F]{2}){0,32}$');
        END IF;
    END $$;
    CREATE TABLE IF NOT EXISTS dnssec_keys (
        id UUID PRIMARY KEY,
        zone_id UUID NOT NULL REFERENCES zones(id) ON DELETE CASCADE,
        key_tag INTEGER NOT NULL,
        algorithm TEXT NOT NULL,
        public_key TEXT NOT NULL,
        key_file TEXT NOT NULL,
        status TEXT NOT NULL DEFAULT 'active',
        created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
        retired_at TIMESTAMPTZ
    );
    CREATE INDEX IF NOT EXISTS idx_dnssec_keys_zone ON dnssec_keys(zone_id);
    CREATE UNIQUE INDEX IF NOT EXISTS idx_dnssec_keys_one_active_per_zone
        ON dnssec_keys(zone_id) WHERE status = 'active';
    CREATE UNIQUE INDEX IF NOT EXISTS idx_dnssec_keys_one_new_per_zone
        ON dnssec_keys(zone_id) WHERE status = 'new';
    CREATE TABLE IF NOT EXISTS dnssec_parent_observations (
        zone_id UUID PRIMARY KEY REFERENCES zones(id) ON DELETE CASCADE,
        domain TEXT NOT NULL,
        expected_ds JSONB NOT NULL,
        found_ds JSONB,
        state TEXT NOT NULL CHECK (state IN ('matched', 'mismatch', 'unavailable')),
        checked_at TIMESTAMPTZ NOT NULL,
        state_since TIMESTAMPTZ NOT NULL
    );
    CREATE TABLE IF NOT EXISTS dnssec_retirement_observations (
        zone_id UUID PRIMARY KEY REFERENCES zones(id) ON DELETE CASCADE,
        domain TEXT NOT NULL,
        active_key_id UUID NOT NULL,
        replacement_key_id UUID NOT NULL,
        resolver TEXT NOT NULL,
        cache_seconds INTEGER NOT NULL,
        checked_at TIMESTAMPTZ NOT NULL,
        eligible_since TIMESTAMPTZ
    );
";

// ---------------------------------------------------------------------------
// Endpoints
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct EnableReq {
    pub algorithm: Option<String>,
}

#[derive(Deserialize)]
pub struct RolloverReq {
    algorithm: Option<String>,
    emergency: Option<EmergencyRollover>,
}

#[derive(Deserialize)]
struct EmergencyRollover {
    compromised_key_tag: i32,
    incident_reference: String,
}

#[derive(Deserialize, Default)]
pub struct DisableReq {
    #[serde(default)]
    pub confirm_ds_removed: bool,
}

#[derive(Deserialize)]
pub struct CompleteReq {
    pub retire_key_tag: i32,
}

#[derive(Deserialize)]
pub struct NxProofReq {
    pub proof_type: String,
    #[serde(default)]
    pub nsec3_salt: String,
    #[serde(default)]
    pub nsec3_iterations: i32,
    #[serde(default)]
    pub nsec3_opt_out: bool,
}

fn db_err(what: &str, e: &tokio_postgres::Error) -> HttpResponse {
    warn!("dnssec {}: {}", what, full_error_string(e));
    HttpResponse::InternalServerError().json(serde_json::json!({"error": "database error"}))
}

async fn describe(
    db: &Pool,
    zone_id: &str,
    domain: &str,
) -> Result<serde_json::Value, HttpResponse> {
    let zone: tokio_postgres::Row = match db
        .query_one(
            "SELECT dnssec_enabled, COALESCE(dnssec_proof_type, 'nsec'), COALESCE(dnssec_nsec3_salt, ''), COALESCE(dnssec_nsec3_iterations, 0), COALESCE(dnssec_nsec3_opt_out, false) FROM zones WHERE CAST(id AS varchar) = $1",
            &[&zone_id],
        )
        .await
    {
        Ok(r) => r,
        Err(e) => return Err(db_err("describe", &e)),
    };
    let enabled: bool = zone.get(0);
    let proof_type: String = zone.get(1);
    let nsec3_salt: String = zone.get(2);
    let nsec3_iterations: i32 = zone.get(3);
    let nsec3_opt_out: bool = zone.get(4);
    let rows = db
        .query(
            "SELECT key_tag, algorithm, public_key, status, created_at::text FROM dnssec_keys \
             WHERE CAST(zone_id AS varchar) = $1 AND status <> 'retired' ORDER BY created_at, key_tag",
            &[&zone_id],
        )
        .await
        .map_err(|e| db_err("describe keys", &e))?;
    let mut keys = Vec::new();
    for r in rows {
        let tag: i32 = r.get(0);
        let alg_s: String = r.get(1);
        let pk_b64: String = r.get(2);
        let alg = parse_algorithm(&alg_s).unwrap_or(Algorithm::ECDSAP256SHA256);
        let pk = data_encoding::BASE64
            .decode(pk_b64.as_bytes())
            .unwrap_or_default();
        keys.push(serde_json::json!({
            "key_tag": tag, "algorithm": alg_s, "algorithm_number": u8::from(alg), "flags": 257,
            "status": r.get::<_, String>(3), "created_at": r.get::<_, String>(4),
            "dnskey": dnskey_text(domain, alg, &pk),
            "ds": ds_records(domain, alg, &pk).unwrap_or_default(),
        }));
    }
    let next_steps = if !enabled {
        "DNSSEC is off. Enable it, then publish the returned DS record at your registrar (or parent zone)."
    } else if keys.len() > 1 {
        "Rollover in progress: publish the DS of the new key at the registrar, wait for the old DS TTL to expire, then complete the rollover to retire the old key."
    } else {
        "Publish the DS record at your registrar (or parent zone). Until the DS is published the zone is signed but not validated; do not remove it while DNSSEC is enabled."
    };
    Ok(
        serde_json::json!({ "enabled": enabled, "domain": domain, "keys": keys, "next_steps": next_steps,
            "proof": { "type": proof_type, "nsec3_salt": nsec3_salt,
                "nsec3_iterations": nsec3_iterations, "nsec3_opt_out": nsec3_opt_out } }),
    )
}

pub async fn get_dnssec(
    path: web::Path<String>,
    data: web::Data<AppState>,
    req: HttpRequest,
) -> impl Responder {
    let tok = match auth_from_header(&req, &data.jwt_secret) {
        Some(t) => t,
        None => return unauthorized(),
    };
    let zone_id = path.into_inner();
    let access = match zone_access_at(&data.db, &zone_id, &tok, Level::Read).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    match describe(&data.db, &zone_id, &access.domain).await {
        Ok(v) => HttpResponse::Ok().json(v),
        Err(r) => r,
    }
}

pub async fn set_nx_proof(
    path: web::Path<String>,
    body: web::Json<NxProofReq>,
    data: web::Data<AppState>,
    req: HttpRequest,
) -> impl Responder {
    let token = match auth_from_header(&req, &data.jwt_secret) {
        Some(token) => token,
        None => return unauthorized(),
    };
    let zone_id = path.into_inner();
    let access = match zone_access_at(&data.db, &zone_id, &token, Level::Owner).await {
        Ok(access) => access,
        Err(response) => return response,
    };
    let proof_type = body.proof_type.trim().to_ascii_lowercase();
    let (salt, iterations, opt_out) = match proof_type.as_str() {
        "nsec"
            if body.nsec3_salt.is_empty() && body.nsec3_iterations == 0 && !body.nsec3_opt_out =>
        {
            (String::new(), 0, false)
        }
        "nsec3" => {
            let encoded = body.nsec3_salt.trim();
            if encoded.len() > 64
                || encoded.len() % 2 != 0
                || data_encoding::HEXLOWER
                    .decode(encoded.to_ascii_lowercase().as_bytes())
                    .is_err()
            {
                return HttpResponse::BadRequest().json(serde_json::json!({
                    "error": "nsec3_salt must be 0 to 32 bytes encoded as hexadecimal"
                }));
            }
            if !(0..=150).contains(&body.nsec3_iterations) {
                return HttpResponse::BadRequest().json(serde_json::json!({
                    "error": "nsec3_iterations must be between 0 and 150"
                }));
            }
            (
                encoded.to_ascii_lowercase(),
                body.nsec3_iterations,
                body.nsec3_opt_out,
            )
        }
        "nsec" => {
            return HttpResponse::BadRequest().json(serde_json::json!({
                "error": "NSEC does not accept NSEC3 parameters"
            }));
        }
        _ => {
            return HttpResponse::BadRequest().json(serde_json::json!({
                "error": "proof_type must be nsec or nsec3"
            }));
        }
    };
    let previous = match data.db.query_opt(
        "SELECT dnssec_enabled, COALESCE(dnssec_proof_type, 'nsec'), COALESCE(dnssec_nsec3_salt, ''), COALESCE(dnssec_nsec3_iterations, 0), COALESCE(dnssec_nsec3_opt_out, false) FROM zones WHERE CAST(id AS varchar) = $1",
        &[&zone_id],
    ).await {
        Ok(Some(row)) => row,
        Ok(None) => return HttpResponse::NotFound().json(serde_json::json!({"error":"zone not found"})),
        Err(error) => return db_err("read denial proof settings", &error),
    };
    if !previous.get::<_, bool>(0) {
        return HttpResponse::Conflict().json(serde_json::json!({"error":"DNSSEC must be enabled before changing denial proof settings"}));
    }
    let old_type: String = previous.get(1);
    let old_salt: String = previous.get(2);
    let old_iterations: i32 = previous.get(3);
    let old_opt_out: bool = previous.get(4);
    if let Err(error) = data.db.execute(
        "UPDATE zones SET dnssec_proof_type=$2, dnssec_nsec3_salt=$3, dnssec_nsec3_iterations=$4, dnssec_nsec3_opt_out=$5, updated_at=now() WHERE CAST(id AS varchar)=$1",
        &[&zone_id, &proof_type, &salt, &iterations, &opt_out],
    ).await {
        return db_err("update denial proof settings", &error);
    }
    if let Some(error) = publish(&data, &access.domain).await {
        if let Err(restore_error) = data.db.execute(
            "UPDATE zones SET dnssec_proof_type=$2, dnssec_nsec3_salt=$3, dnssec_nsec3_iterations=$4, dnssec_nsec3_opt_out=$5, updated_at=now() WHERE CAST(id AS varchar)=$1",
            &[&zone_id, &old_type, &old_salt, &old_iterations, &old_opt_out],
        ).await {
            warn!("failed to restore denial proof settings for {}: {}", zone_id, full_error_string(&restore_error));
            return HttpResponse::InternalServerError().json(serde_json::json!({
                "error":"publish_failed_rollback_failed", "saved":false, "published":false
            }));
        }
        let _ = data.dns_manager.regenerate_zones(data.db.clone()).await;
        return publish_failed_rolled_back(&error);
    }
    audit(
        &data.db,
        Some(&token.claims.sub),
        "dnssec_denial_proof_updated",
        "zone",
        Some(zone_id.clone()),
        &req,
        serde_json::json!({"proof_type":proof_type,"nsec3_salt":salt,"nsec3_iterations":iterations,"nsec3_opt_out":opt_out}),
    ).await;
    match describe(&data.db, &zone_id, &access.domain).await {
        Ok(description) => HttpResponse::Ok().json(description),
        Err(response) => response,
    }
}

/// Multi-signer DNSSEC requires coordinated signer and CDS/DNSKEY state across
/// independently operated providers. This deployment only owns one CSK, so
/// reject attempts explicitly instead of silently creating an unsafe partial
/// configuration.
pub async fn reject_multi_signer(
    path: web::Path<String>,
    data: web::Data<AppState>,
    req: HttpRequest,
) -> impl Responder {
    let token = match auth_from_header(&req, &data.jwt_secret) {
        Some(token) => token,
        None => return unauthorized(),
    };
    let zone_id = path.into_inner();
    if let Err(response) = zone_access_at(&data.db, &zone_id, &token, Level::Owner).await {
        return response;
    }
    HttpResponse::NotImplemented().json(serde_json::json!({
        "error": "multi_signer_unsupported",
        "supported": false,
        "details": "This control plane supports a single-operator CSK signer only. Multi-signer DNSSEC requires coordinated DNSKEY/CDS state and is not enabled. No DNSSEC state was changed."
    }))
}

fn ds_equal(expected: &serde_json::Value, found: &serde_json::Value) -> bool {
    expected["key_tag"] == found["key_tag"]
        && expected["algorithm"] == found["algorithm"]
        && expected["digest_type"] == found["digest_type"]
        && expected["digest"]
            .as_str()
            .zip(found["digest"].as_str())
            .map(|(a, b)| a.eq_ignore_ascii_case(b))
            .unwrap_or(false)
}

// A parent may publish either supported digest for a key. Match the complete
// DS tuple first, then use an exact match to establish coverage for that key.
fn missing_ds_keys(
    expected: &[serde_json::Value],
    found: &[serde_json::Value],
) -> Vec<serde_json::Value> {
    expected
        .iter()
        .filter(|candidate| {
            !expected.iter().any(|alternative| {
                candidate["key_tag"] == alternative["key_tag"]
                    && candidate["algorithm"] == alternative["algorithm"]
                    && candidate["key_status"] == alternative["key_status"]
                    && found.iter().any(|record| ds_equal(alternative, record))
            })
        })
        .cloned()
        .collect()
}

fn expected_key_ds(
    domain: &str,
    tag: i32,
    algorithm: &str,
    public_key: &str,
    status: &str,
) -> Result<Vec<serde_json::Value>, String> {
    let algorithm = parse_algorithm(algorithm).ok_or("unsupported algorithm")?;
    let key = data_encoding::BASE64
        .decode(public_key.as_bytes())
        .map_err(|_| "invalid public key encoding")?;
    let expected_len = match algorithm {
        Algorithm::ECDSAP256SHA256 => 64,
        Algorithm::ECDSAP384SHA384 => 96,
        Algorithm::ED25519 => 32,
        _ => return Err("unsupported algorithm".into()),
    };
    if key.len() != expected_len {
        return Err("invalid public key length".into());
    }
    let mut records = ds_records(domain, algorithm, &key)?;
    for record in &mut records {
        if record["key_tag"].as_i64() != Some(i64::from(tag)) {
            return Err("stored key tag does not match public key".into());
        }
        record["key_status"] = serde_json::json!(status);
    }
    Ok(records)
}

async fn load_expected_ds(
    data: &AppState,
    zone_id: &str,
    domain: &str,
) -> Result<Vec<serde_json::Value>, String> {
    let rows = data
        .db
        .query(
            "SELECT key_tag, algorithm, public_key, status FROM dnssec_keys
         WHERE zone_id = $1::text::uuid AND status IN ('active', 'new')
         ORDER BY status, id",
            &[&zone_id],
        )
        .await
        .map_err(|error| full_error_string(&error))?;
    let mut expected = Vec::new();
    for row in rows {
        expected.extend(expected_key_ds(
            domain,
            row.get(0),
            row.get::<_, &str>(1),
            row.get::<_, &str>(2),
            row.get::<_, &str>(3),
        )?);
    }
    Ok(expected)
}

fn compare_ds(
    expected: &[serde_json::Value],
    found: &[serde_json::Value],
) -> (Vec<serde_json::Value>, Vec<serde_json::Value>, bool) {
    let missing = missing_ds_keys(expected, found);
    let stale: Vec<_> = found
        .iter()
        .filter(|record| !expected.iter().any(|key| ds_equal(key, record)))
        .cloned()
        .collect();
    let published = !found.is_empty() && missing.is_empty() && stale.is_empty();
    (missing, stale, published)
}

pub(crate) async fn poll_parent_ds(data: &AppState) -> Result<(), tokio_postgres::Error> {
    let zones = data
        .db
        .query(
            "SELECT z.id::text, z.domain FROM zones z
         LEFT JOIN dnssec_parent_observations o ON o.zone_id = z.id
         WHERE z.dnssec_enabled
           AND (o.checked_at IS NULL OR o.checked_at < now() - interval '5 minutes')
         ORDER BY o.checked_at NULLS FIRST, z.id LIMIT 50",
            &[],
        )
        .await?;
    for zone in zones {
        let id: &str = zone.get(0);
        let domain: &str = zone.get(1);
        let checked_at = chrono::Utc::now();
        let (expected, found) = match load_expected_ds(data, id, domain).await {
            Ok(expected) => {
                let found = ext::lookup_ds(data.verify_resolver, domain).await;
                (expected, found)
            }
            Err(error) => (Vec::new(), Err(error)),
        };
        let (state, found, mismatch) = match found {
            Ok(found) => {
                let (missing, stale, published) = compare_ds(&expected, &found);
                (
                    if published { "matched" } else { "mismatch" },
                    Some(serde_json::json!(found)),
                    (!published).then_some((missing, stale)),
                )
            }
            Err(error) => {
                warn!(
                    "DNSSEC parent observation failed for zone {}: {}",
                    id, error
                );
                ("unavailable", None, None)
            }
        };
        let expected = serde_json::json!(expected);
        let saved = data
            .db
            .query_opt(
                "INSERT INTO dnssec_parent_observations AS o
               (zone_id, domain, expected_ds, found_ds, state, checked_at, state_since)
             SELECT z.id, z.domain, $3, $4, $5, $6, $6 FROM zones z
             WHERE z.id = $1::text::uuid AND z.domain = $2 AND z.dnssec_enabled
             ON CONFLICT (zone_id) DO UPDATE SET
               domain = EXCLUDED.domain, expected_ds = EXCLUDED.expected_ds,
               found_ds = EXCLUDED.found_ds, state = EXCLUDED.state,
               checked_at = EXCLUDED.checked_at,
               state_since = CASE WHEN o.domain = EXCLUDED.domain
                                  AND o.expected_ds = EXCLUDED.expected_ds
                                  AND o.state = EXCLUDED.state
                                  AND o.checked_at >= EXCLUDED.checked_at - interval '10 minutes'
                                  THEN o.state_since ELSE EXCLUDED.checked_at END
             WHERE o.checked_at < EXCLUDED.checked_at
             RETURNING state_since = checked_at",
                &[&id, &domain, &expected, &found, &state, &checked_at],
            )
            .await?;
        if let (Some((missing, stale)), true) =
            (mismatch, saved.is_some_and(|row| row.get::<_, bool>(0)))
        {
            dispatch_ds_mismatch(data, id, domain, &missing, &stale).await;
        }
    }
    Ok(())
}

pub fn spawn_parent_ds_worker(data: AppState) {
    if std::env::var("DNSSEC_PARENT_POLL").as_deref() != Ok("true") {
        return;
    }
    tokio::spawn(async move {
        loop {
            if let Err(error) = poll_parent_ds(&data).await {
                warn!(
                    "DNSSEC parent polling failed: {}",
                    full_error_string(&error)
                );
            }
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    });
}

/// Verify that the parent publishes the DS records for every live key and
/// report missing/stale entries (DNSSEC-006). Read-only: no state is changed.
pub async fn ds_status(
    path: web::Path<String>,
    data: web::Data<AppState>,
    req: HttpRequest,
) -> impl Responder {
    let tok = match auth_from_header(&req, &data.jwt_secret) {
        Some(t) => t,
        None => return unauthorized(),
    };
    let zone_id = path.into_inner();
    let access = match zone_access_at(&data.db, &zone_id, &tok, Level::Read).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let enabled: bool = match data
        .db
        .query_one(
            "SELECT COALESCE(dnssec_enabled, false) FROM zones WHERE CAST(id AS varchar) = $1",
            &[&zone_id],
        )
        .await
    {
        Ok(r) => r.get(0),
        Err(e) => return db_err("ds-status", &e),
    };
    if !enabled {
        return HttpResponse::Ok().json(serde_json::json!({
            "enabled": false, "domain": access.domain, "published": false,
            "message": "DNSSEC is not enabled for this zone"
        }));
    }
    let expected = match load_expected_ds(&data, &zone_id, &access.domain).await {
        Ok(records) => records,
        Err(error) => {
            warn!(
                "cannot load DNSSEC expectations for zone {}: {}",
                zone_id, error
            );
            return HttpResponse::InternalServerError()
                .json(serde_json::json!({"error": "dnssec_expectations_unavailable"}));
        }
    };
    let found = match ext::lookup_ds(data.verify_resolver, &access.domain).await {
        Ok(v) => v,
        Err(e) => {
            return HttpResponse::BadGateway().json(serde_json::json!({
                "error": "parent DS lookup failed", "details": e
            }));
        }
    };
    let (missing, stale, published) = compare_ds(&expected, &found);
    if !published {
        dispatch_ds_mismatch(&data, &zone_id, &access.domain, &missing, &stale).await;
    }
    HttpResponse::Ok().json(serde_json::json!({
        "enabled": true,
        "domain": access.domain,
        "published": published,
        "expected": expected,
        "found": found,
        "missing": missing,
        "stale": stale,
        "checked_at": chrono::Utc::now().to_rfc3339(),
    }))
}

async fn dispatch_ds_mismatch(
    data: &AppState,
    zone_id: &str,
    domain: &str,
    missing: &[serde_json::Value],
    stale: &[serde_json::Value],
) {
    automation::dispatch_event(
        &data.db,
        "dnssec.ds_mismatch",
        "zone",
        Some(zone_id),
        &serde_json::json!({
            "zone_id": zone_id, "domain": domain,
            "missing": missing, "stale": stale,
        }),
    )
    .await;
}

async fn publish(data: &AppState, zone_domain: &str) -> Option<String> {
    let warning = match data.dns_manager.regenerate_zones(data.db.clone()).await {
        Ok(rep) if rep.failed.is_empty() => None,
        Ok(rep) => Some(format!(
            "publication reported failed zones: {:?}",
            rep.failed
        )),
        Err(e) => Some(format!("publication failed: {e}")),
    };
    if let Some(error) = warning.as_deref() {
        if let Err(queue_error) = data
            .db
            .execute(
                "INSERT INTO publication_outbox(zone_domain, attempts, next_attempt, last_error) \
                 VALUES($1, 0, now(), $2) ON CONFLICT(zone_domain) DO UPDATE SET \
                 attempts=0, status='pending', next_attempt=now(), last_error=EXCLUDED.last_error, updated_at=now()",
                &[&zone_domain, &error],
            )
            .await
        {
            warn!(
                "dnssec publication retry could not be queued for {}: {}",
                zone_domain,
                full_error_string(&queue_error)
            );
        }
    }
    warning
}

/// Store a new key (file first, then the row) for the zone.
async fn add_key(
    data: &AppState,
    zone_id: &str,
    domain: &str,
    algorithm: Algorithm,
    status: &str,
) -> Result<NewKey, HttpResponse> {
    let provision_domain = domain.to_owned();
    let key = match tokio::task::spawn_blocking(move || provision_key(&provision_domain, algorithm))
        .await
    {
        Ok(Ok(key)) => key,
        error => {
            if let Ok(Err(detail)) = error {
                warn!("DNSSEC key provisioning failed for {}: {}", zone_id, detail);
            }
            return Err(HttpResponse::ServiceUnavailable()
                .json(serde_json::json!({"error":"dnssec_key_provisioning_failed"})));
        }
    };
    let file = key_file_name(domain, key.key_tag);
    let path = key_dir(data.dns_manager.zone_dir()).join(&file);
    // a (tiny) tag collision with an existing key of this zone would make two keys indistinguishable
    let clash = data.db.query_one("SELECT count(*) FROM dnssec_keys WHERE CAST(zone_id AS varchar) = $1 AND key_tag = $2 AND (status <> 'retired' OR $3)", &[&zone_id, &(key.key_tag as i32), &key.material.starts_with(hickory_key_store::SIGNING_REFERENCE_MAGIC)]).await
        .map(|r| r.get::<_, i64>(0)).unwrap_or(0);
    if clash > 0 || path.exists() {
        return Err(
            HttpResponse::Conflict().json(serde_json::json!({"error": "key tag collision, retry"}))
        );
    }
    write_key_file(&path, &key.material).map_err(|e| {
        warn!("dnssec: cannot write key file {:?}: {}", path, e);
        HttpResponse::InternalServerError().json(serde_json::json!({"error": "cannot write the key file; check DNS directory permissions"}))
    })?;
    let res = data
        .db
        .query_one(
            "WITH eligible AS (
             SELECT id, domain FROM zones WHERE id = $2::text::uuid AND domain = $8
               AND ($7 <> 'new' OR dnssec_enabled) FOR UPDATE
         ), inserted AS (
             INSERT INTO dnssec_keys (id, zone_id, key_tag, algorithm, public_key, key_file, status)
             SELECT $1::text::uuid, id, $3, $4, $5, $6, $7 FROM eligible RETURNING zone_id
         ), queued AS (
         INSERT INTO publication_outbox (zone_domain, last_error)
         SELECT domain, 'DNSSEC replacement key pending publication'
         FROM eligible JOIN inserted ON inserted.zone_id = eligible.id WHERE $7 = 'new'
         ON CONFLICT (zone_domain) DO UPDATE SET status = 'pending', attempts = 0,
             next_attempt = now(), updated_at = clock_timestamp(), last_error = EXCLUDED.last_error
         ) SELECT count(*) FROM inserted",
            &[
                &Uuid::new_v4().to_string(),
                &zone_id,
                &(key.key_tag as i32),
                &algorithm_name(algorithm),
                &data_encoding::BASE64.encode(&key.public_key),
                &file,
                &status,
                &domain,
            ],
        )
        .await;
    if res.as_ref().is_ok_and(|row| row.get::<_, i64>(0) == 0) {
        let _ = std::fs::remove_file(&path);
        return Err(
            HttpResponse::Conflict().json(serde_json::json!({"error": "dnssec_key_state_changed"}))
        );
    }
    if let Err(e) = res {
        // A lost connection can leave the commit outcome unknown.
        if e.code().is_some() {
            let _ = std::fs::remove_file(&path);
        }
        if e.code() == Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION) {
            return Err(HttpResponse::Conflict().json(serde_json::json!({"error": "dnssec_key_state_changed", "details": "another key operation completed first; refresh the zone and retry"})));
        }
        return Err(db_err("insert key", &e));
    }
    Ok(key)
}

/// Start replacement CSKs on an operator-configured age threshold. Both keys
/// remain in service until the operator confirms the parent DS transition.
pub(crate) async fn prepublish_due_keys(
    data: &AppState,
    days: i32,
) -> Result<(), tokio_postgres::Error> {
    let rows = data
        .db
        .query(
            "SELECT z.id::text, z.domain, k.algorithm
         FROM zones z JOIN dnssec_keys k ON k.zone_id = z.id
         WHERE z.dnssec_enabled AND k.status = 'active'
           AND k.created_at <= now() - ($1::int * interval '1 day')
           AND NOT EXISTS (SELECT 1 FROM dnssec_keys n WHERE n.zone_id = z.id AND n.status = 'new')
         ORDER BY k.created_at, z.id LIMIT 50",
            &[&days],
        )
        .await?;
    for row in rows {
        let (id, domain, algorithm): (String, String, String) =
            (row.get(0), row.get(1), row.get(2));
        if let Some(algorithm) = parse_algorithm(&algorithm) {
            if let Err(response) = add_key(data, &id, &domain, algorithm, "new").await {
                warn!(
                    "scheduled DNSSEC prepublication for {} returned {}",
                    id,
                    response.status()
                );
            }
        }
    }
    Ok(())
}

pub fn spawn_rollover_worker(data: AppState) {
    let Ok(value) = std::env::var("DNSSEC_ROLLOVER_DAYS") else {
        return;
    };
    let Some(days) = value
        .parse::<i32>()
        .ok()
        .filter(|days| (1..=36500).contains(days))
    else {
        warn!("DNSSEC_ROLLOVER_DAYS must be between 1 and 36500");
        return;
    };
    tokio::spawn(async move {
        loop {
            if let Err(error) = prepublish_due_keys(&data, days).await {
                warn!(
                    "scheduled DNSSEC prepublication failed: {}",
                    full_error_string(&error)
                );
            }
            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
        }
    });
}

pub async fn enable_dnssec(
    path: web::Path<String>,
    body: Option<web::Json<EnableReq>>,
    data: web::Data<AppState>,
    req: HttpRequest,
) -> impl Responder {
    let tok = match auth_from_header(&req, &data.jwt_secret) {
        Some(t) => t,
        None => return unauthorized(),
    };
    let zone_id = path.into_inner();
    let access = match zone_access_at(&data.db, &zone_id, &tok, Level::Owner).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    if access.secondary {
        return HttpResponse::Conflict()
            .json(serde_json::json!({"error":"secondary_dnssec_managed_by_primary"}));
    }
    let alg_s = match body.and_then(|b| b.algorithm.clone()) {
        Some(algorithm) => algorithm,
        None => data.db.query_opt(
            "SELECT algorithm FROM dnssec_keys WHERE CAST(zone_id AS varchar) = $1 AND status <> 'retired' ORDER BY created_at DESC LIMIT 1",
            &[&zone_id],
        ).await.ok().flatten().map(|r| r.get::<_, String>(0)).unwrap_or_else(|| DEFAULT_ALGORITHM.to_string()),
    };
    let Some(algorithm) = parse_algorithm(&alg_s) else {
        return HttpResponse::BadRequest().json(serde_json::json!({"error": "algorithm must be ECDSAP256SHA256, ECDSAP384SHA384 or ED25519"}));
    };
    let enabled: bool = match data
        .db
        .query_one(
            "SELECT dnssec_enabled FROM zones WHERE CAST(id AS varchar) = $1",
            &[&zone_id],
        )
        .await
    {
        Ok(r) => r.get(0),
        Err(e) => return db_err("enable", &e),
    };
    if enabled {
        return HttpResponse::Conflict()
            .json(serde_json::json!({"error": "DNSSEC is already enabled for this zone"}));
    }
    let active_rules: i64 = data
        .db
        .query_one(
            "SELECT count(*) FROM georules WHERE CAST(zone_id AS varchar) = $1 AND enabled",
            &[&zone_id],
        )
        .await
        .map(|r| r.get(0))
        .unwrap_or(0);
    if active_rules > 0 {
        return HttpResponse::Conflict().json(serde_json::json!({
            "error": "geodns_rules_present",
            "details": "GeoDNS answers are synthesised per client and cannot carry a valid signature. Delete or disable this zone's GeoDNS rules before enabling DNSSEC."
        }));
    }
    if let Err(r) = add_key(&data, &zone_id, &access.domain, algorithm, "active").await {
        return r;
    }
    if let Err(e) = data.db.execute("UPDATE zones SET dnssec_enabled = true, geodns_enabled = false, updated_at = now() WHERE CAST(id AS varchar) = $1", &[&zone_id]).await { return db_err("enable flag", &e); }
    let warn_pub = publish(&data, &access.domain).await;
    audit(
        &data.db,
        Some(&tok.claims.sub),
        "dnssec_enable",
        "zone",
        Some(zone_id.clone()),
        &req,
        serde_json::json!({"algorithm": algorithm_name(algorithm)}),
    )
    .await;
    match describe(&data.db, &zone_id, &access.domain).await {
        Ok(mut v) => {
            if let Some(w) = warn_pub {
                v["publish_warning"] = serde_json::json!(w);
            }
            HttpResponse::Created().json(v)
        }
        Err(r) => r,
    }
}

pub async fn rollover_dnssec(
    path: web::Path<String>,
    body: Option<web::Json<RolloverReq>>,
    data: web::Data<AppState>,
    req: HttpRequest,
) -> impl Responder {
    let tok = match auth_from_header(&req, &data.jwt_secret) {
        Some(t) => t,
        None => return unauthorized(),
    };
    let zone_id = path.into_inner();
    let access = match zone_access_at(&data.db, &zone_id, &tok, Level::Owner).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let enabled: bool = match data
        .db
        .query_one(
            "SELECT dnssec_enabled FROM zones WHERE CAST(id AS varchar) = $1",
            &[&zone_id],
        )
        .await
    {
        Ok(r) => r.get(0),
        Err(e) => return db_err("rollover", &e),
    };
    if !enabled {
        return HttpResponse::Conflict()
            .json(serde_json::json!({"error": "DNSSEC is not enabled for this zone"}));
    }
    let keys = match data
        .db
        .query(
            "SELECT key_tag, algorithm, status FROM dnssec_keys
         WHERE zone_id = $1::text::uuid AND status IN ('active', 'new') ORDER BY status",
            &[&zone_id],
        )
        .await
    {
        Ok(keys) => keys,
        Err(error) => return db_err("read DNSSEC rollover keys", &error),
    };
    let Some(active) = keys.first().filter(|row| row.get::<_, &str>(2) == "active") else {
        return HttpResponse::Conflict()
            .json(serde_json::json!({"error":"dnssec_active_key_missing"}));
    };
    let emergency = body.as_ref().and_then(|body| body.emergency.as_ref());
    let active_tag: i32 = active.get(0);
    if let Some(incident) = emergency {
        let reference = incident.incident_reference.trim();
        if reference.is_empty() || reference.len() > 200 || reference.chars().any(char::is_control)
        {
            return HttpResponse::BadRequest()
                .json(serde_json::json!({"error":"invalid_dnssec_incident_reference"}));
        }
        if incident.compromised_key_tag != active_tag {
            return HttpResponse::Conflict()
                .json(serde_json::json!({"error":"dnssec_compromised_key_must_be_active"}));
        }
    } else if keys.len() >= 2 {
        return HttpResponse::Conflict().json(
            serde_json::json!({"error": "a rollover is already in progress; complete it first"}),
        );
    }

    let existing_replacement = keys.get(1);
    let algorithm = body
        .as_ref()
        .and_then(|body| body.algorithm.as_deref())
        .unwrap_or_else(|| existing_replacement.unwrap_or(active).get(1));
    let Some(algorithm) = parse_algorithm(algorithm) else {
        return HttpResponse::BadRequest()
            .json(serde_json::json!({"error": "unsupported algorithm"}));
    };
    if let Some(replacement) = existing_replacement {
        if parse_algorithm(replacement.get(1)) != Some(algorithm) {
            return HttpResponse::Conflict()
                .json(serde_json::json!({"error":"dnssec_replacement_algorithm_already_set"}));
        }
    } else if let Err(response) = add_key(&data, &zone_id, &access.domain, algorithm, "new").await {
        return response;
    }

    let warn_pub = publish(&data, &access.domain).await;
    let (action, details) = match emergency {
        Some(incident) => (
            "dnssec_emergency_rollover",
            serde_json::json!({
                "algorithm": algorithm_name(algorithm),
                "compromised_key_tag": active_tag,
                "incident_reference": incident.incident_reference.trim(),
                "replacement_reused": existing_replacement.is_some(),
            }),
        ),
        None => (
            "dnssec_rollover",
            serde_json::json!({"algorithm": algorithm_name(algorithm)}),
        ),
    };
    audit(
        &data.db,
        Some(&tok.claims.sub),
        action,
        "zone",
        Some(zone_id.clone()),
        &req,
        details,
    )
    .await;
    match describe(&data.db, &zone_id, &access.domain).await {
        Ok(mut v) => {
            if let Some(w) = warn_pub {
                v["publish_warning"] = serde_json::json!(w);
            }
            if existing_replacement.is_some() {
                HttpResponse::Ok().json(v)
            } else {
                HttpResponse::Created().json(v)
            }
        }
        Err(r) => r,
    }
}

pub async fn complete_rollover(
    path: web::Path<String>,
    body: web::Json<CompleteReq>,
    data: web::Data<AppState>,
    req: HttpRequest,
) -> impl Responder {
    let tok = match auth_from_header(&req, &data.jwt_secret) {
        Some(t) => t,
        None => return unauthorized(),
    };
    let zone_id = path.into_inner();
    let access = match zone_access_at(&data.db, &zone_id, &tok, Level::Owner).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let live = match data.db.query("SELECT key_tag, key_file, status FROM dnssec_keys WHERE CAST(zone_id AS varchar) = $1 AND status <> 'retired'", &[&zone_id]).await { Ok(r) => r, Err(e) => return db_err("complete", &e) };
    if live.len() < 2 {
        return HttpResponse::Conflict()
            .json(serde_json::json!({"error": "no rollover in progress (only one key)"}));
    }
    let Some(victim) = live
        .iter()
        .find(|r| r.get::<_, i32>(0) == body.retire_key_tag)
    else {
        return HttpResponse::NotFound()
            .json(serde_json::json!({"error": "no such active key tag"}));
    };
    let victim_status: String = victim.get(2);
    if victim_status == "new" {
        return HttpResponse::Conflict()
            .json(serde_json::json!({"error": "cannot_retire_new_key"}));
    }
    let file: String = victim.get(1);
    let tag = body.retire_key_tag;
    let domain = &access.domain;
    let id = &zone_id;
    let transition = data.db.run_transaction(3, |client| async move {
        let retired = client.execute(
            "UPDATE dnssec_keys SET status = 'retired', retired_at = now()
             WHERE zone_id = $1::text::uuid AND key_tag = $2 AND status = 'active'
               AND EXISTS (SELECT 1 FROM dnssec_keys WHERE zone_id = $1::text::uuid AND status = 'new')",
            &[id, &tag],
        ).await?;
        if retired == 0 {
            return Ok(false);
        }
        client.execute(
            "UPDATE dnssec_keys SET status = 'active' WHERE zone_id = $1::text::uuid AND status = 'new'",
            &[id],
        ).await?;
        client.execute(
            "INSERT INTO publication_outbox (zone_domain, last_error)
             VALUES ($1, 'DNSSEC retirement pending publication')
             ON CONFLICT (zone_domain) DO UPDATE SET status = 'pending', attempts = 0,
               next_attempt = now(), updated_at = clock_timestamp(), last_error = EXCLUDED.last_error",
            &[domain],
        ).await?;
        Ok(true)
    }).await;
    match transition {
        Ok(true) => {}
        Ok(false) => {
            return HttpResponse::Conflict()
                .json(serde_json::json!({"error": "dnssec_key_state_changed"}));
        }
        Err(error) => return db_err("complete rollover", &error),
    }
    let warn_pub = publish(&data, &access.domain).await;
    // keep the retired private key (renamed) rather than deleting it: it may be needed to explain old signatures / undo
    if warn_pub.is_none() {
        let dir = key_dir(data.dns_manager.zone_dir());
        if let Err(e) = std::fs::create_dir_all(dir.join("retired")) {
            warn!("dnssec: cannot create retired key directory: {}", e);
        } else if let Err(e) = std::fs::rename(dir.join(&file), dir.join("retired").join(&file)) {
            warn!("dnssec: cannot archive retired key {}: {}", file, e);
        }
    }
    audit(
        &data.db,
        Some(&tok.claims.sub),
        "dnssec_rollover_complete",
        "zone",
        Some(zone_id.clone()),
        &req,
        serde_json::json!({"retired_key_tag": body.retire_key_tag}),
    )
    .await;
    match describe(&data.db, &zone_id, &access.domain).await {
        Ok(mut v) => {
            if let Some(w) = warn_pub {
                v["publish_warning"] = serde_json::json!(w);
            }
            HttpResponse::Ok().json(v)
        }
        Err(r) => r,
    }
}

pub async fn disable_dnssec(
    path: web::Path<String>,
    body: Option<web::Json<DisableReq>>,
    data: web::Data<AppState>,
    req: HttpRequest,
) -> impl Responder {
    let tok = match auth_from_header(&req, &data.jwt_secret) {
        Some(t) => t,
        None => return unauthorized(),
    };
    let zone_id = path.into_inner();
    let access = match zone_access_at(&data.db, &zone_id, &tok, Level::Owner).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let enabled: bool = match data
        .db
        .query_one(
            "SELECT dnssec_enabled FROM zones WHERE CAST(id AS varchar) = $1",
            &[&zone_id],
        )
        .await
    {
        Ok(r) => r.get(0),
        Err(e) => return db_err("disable", &e),
    };
    if !enabled {
        return HttpResponse::Conflict()
            .json(serde_json::json!({"error": "DNSSEC is not enabled for this zone"}));
    }
    if !body.map(|b| b.confirm_ds_removed).unwrap_or(false) {
        return HttpResponse::Conflict().json(serde_json::json!({
            "error": "ds_not_confirmed",
            "details": "Remove the DS record at the registrar first and wait for its TTL to expire. Turning DNSSEC off while a DS is still published makes the zone fail validation (SERVFAIL for validating resolvers). Retry with {\"confirm_ds_removed\": true}."
        }));
    }
    let files = data.db.query("SELECT key_file FROM dnssec_keys WHERE CAST(zone_id AS varchar) = $1 AND status <> 'retired'", &[&zone_id]).await.unwrap_or_default();
    if let Err(e) = data.db.execute("UPDATE dnssec_keys SET status = 'retired', retired_at = now() WHERE CAST(zone_id AS varchar) = $1 AND status <> 'retired'", &[&zone_id]).await { return db_err("disable keys", &e); }
    if let Err(e) = data.db.execute("UPDATE zones SET dnssec_enabled = false, updated_at = now() WHERE CAST(id AS varchar) = $1", &[&zone_id]).await { return db_err("disable flag", &e); }
    let warn_pub = publish(&data, &access.domain).await;
    if warn_pub.is_none() {
        let dir = key_dir(data.dns_manager.zone_dir());
        if let Err(e) = std::fs::create_dir_all(dir.join("retired")) {
            warn!("dnssec: cannot create retired key directory: {}", e);
        } else {
            for f in files {
                let f: String = f.get(0);
                if let Err(e) = std::fs::rename(dir.join(&f), dir.join("retired").join(&f)) {
                    warn!("dnssec: cannot archive retired key {}: {}", f, e);
                }
            }
        }
    }
    audit(
        &data.db,
        Some(&tok.claims.sub),
        "dnssec_disable",
        "zone",
        Some(zone_id.clone()),
        &req,
        serde_json::json!({}),
    )
    .await;
    match describe(&data.db, &zone_id, &access.domain).await {
        Ok(mut v) => {
            if let Some(w) = warn_pub {
                v["publish_warning"] = serde_json::json!(w);
            }
            HttpResponse::Ok().json(v)
        }
        Err(r) => r,
    }
}

/// Active key files per zone id for the generator: `(file path, algorithm name)`.
pub async fn load_key_paths(
    db: &Pool,
    zone_dir: &str,
) -> anyhow::Result<HashMap<String, Vec<(String, String)>>> {
    let rows = db.query(
        "SELECT CAST(k.zone_id AS varchar), k.key_file, k.algorithm FROM dnssec_keys k JOIN zones z ON z.id = k.zone_id \
         WHERE z.dnssec_enabled AND k.status <> 'retired' ORDER BY k.created_at, k.key_tag", &[]).await?;
    let dir = key_dir(zone_dir);
    let mut out: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for r in rows {
        let id: String = r.get(0);
        let file: String = r.get(1);
        out.entry(id)
            .or_default()
            .push((dir.join(file).to_string_lossy().to_string(), r.get(2)));
    }
    Ok(out)
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn generated_keys_have_consistent_tag_and_ds() {
        for alg in [
            Algorithm::ECDSAP256SHA256,
            Algorithm::ECDSAP384SHA384,
            Algorithm::ED25519,
        ] {
            let k = generate_key(alg).unwrap();
            assert!(
                k.material.starts_with(b"-----BEGIN PRIVATE KEY-----\n")
                    && k.material.ends_with(b"-----END PRIVATE KEY-----\n")
            );
            let ds = ds_records("Example.COM.", alg, &k.public_key).unwrap();
            assert_eq!(ds.len(), 2);
            assert_eq!(ds[0]["key_tag"].as_u64().unwrap(), k.key_tag as u64);
            assert_eq!(ds[0]["digest"].as_str().unwrap().len(), 64); // SHA-256
            assert_eq!(ds[1]["digest"].as_str().unwrap().len(), 96); // SHA-384
            // owner name is case-insensitive: same digest for any spelling
            let ds2 = ds_records("example.com", alg, &k.public_key).unwrap();
            assert_eq!(ds[0]["digest"], ds2[0]["digest"]);
            assert!(
                ds[0]["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("Example.COM. IN DS ")
            );
        }
    }

    #[test]
    fn parent_ds_expectations_reject_corrupt_key_metadata() {
        let key = generate_key(Algorithm::ED25519).unwrap();
        let public = data_encoding::BASE64.encode(&key.public_key);
        let tag = i32::from(key.key_tag);
        assert!(expected_key_ds("example.test", tag, "ED25519", &public, "new").is_ok());
        assert!(expected_key_ds("example.test", tag ^ 1, "ED25519", &public, "new").is_err());
        assert!(expected_key_ds("example.test", tag, "unknown", &public, "new").is_err());
        assert!(expected_key_ds("example.test", tag, "ED25519", "", "new").is_err());
    }

    #[test]
    fn one_matching_parent_digest_per_key_is_sufficient() {
        let first = serde_json::json!({"key_tag":1,"algorithm":13,"digest_type":2,"digest":"AA"});
        let alternative =
            serde_json::json!({"key_tag":1,"algorithm":13,"digest_type":4,"digest":"BB"});
        let replacement =
            serde_json::json!({"key_tag":2,"algorithm":13,"digest_type":2,"digest":"CC"});
        let expected = [first, alternative.clone(), replacement.clone()];
        assert_eq!(
            missing_ds_keys(&expected, &[alternative.clone()]),
            vec![replacement.clone()]
        );
        let mut wrong = replacement.clone();
        wrong["digest"] = serde_json::json!("DD");
        assert_eq!(
            missing_ds_keys(&expected, &[alternative.clone(), wrong]),
            vec![replacement.clone()]
        );
        assert!(missing_ds_keys(&expected, &[alternative, replacement]).is_empty());
    }

    #[test]
    fn ds_comparison_is_case_insensitive_and_checks_all_fields() {
        let a =
            serde_json::json!({"key_tag": 1, "algorithm": 13, "digest_type": 2, "digest": "ABcd"});
        let b =
            serde_json::json!({"key_tag": 1, "algorithm": 13, "digest_type": 2, "digest": "abcd"});
        assert!(ds_equal(&a, &b));
        let mut c = b.clone();
        c["key_tag"] = serde_json::json!(2);
        assert!(!ds_equal(&a, &c));
    }

    #[test]
    fn known_vector_ds_matches_rfc_4509_style_computation() {
        // digest = SHA-256( lowercase-wire(owner) | DNSKEY RDATA ); recompute independently with sha2
        let k = generate_key(Algorithm::ECDSAP256SHA256).unwrap();
        let mut rdata = vec![0x01, 0x01, 3, 13];
        rdata.extend(&k.public_key);
        let mut wire = Vec::new();
        for l in ["example", "com"] {
            wire.push(l.len() as u8);
            wire.extend(l.as_bytes());
        }
        wire.push(0);
        let want = data_encoding::HEXUPPER.encode(&Sha256::digest([wire, rdata].concat()));
        let got = ds_records("example.com", Algorithm::ECDSAP256SHA256, &k.public_key).unwrap();
        assert_eq!(got[0]["digest"].as_str().unwrap(), want);
        // key tag by RFC 4034 appendix B, independently
        let mut r = vec![0x01, 0x01, 3, 13];
        r.extend(&k.public_key);
        let mut ac: u32 = 0;
        for (i, b) in r.iter().enumerate() {
            ac += if i & 1 == 1 {
                *b as u32
            } else {
                (*b as u32) << 8
            };
        }
        ac += (ac >> 16) & 0xFFFF;
        assert_eq!((ac & 0xFFFF) as u16, k.key_tag);
    }

    #[test]
    fn algorithm_parsing() {
        assert_eq!(parse_algorithm("ed25519"), Some(Algorithm::ED25519));
        assert_eq!(parse_algorithm("13"), Some(Algorithm::ECDSAP256SHA256));
        assert_eq!(parse_algorithm("RSASHA1"), None);
        assert_eq!(parse_algorithm("md5"), None);
    }

    #[test]
    fn key_install_never_replaces_existing_private_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("zone.pem");
        let first = dir.path().join("first.tmp");
        let second = dir.path().join("second.tmp");
        std::fs::write(&first, b"first private key").unwrap();
        std::fs::write(&second, b"second private key").unwrap();
        install_new_key_file(&first, &path).unwrap();
        assert_eq!(
            install_new_key_file(&second, &path).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"first private key");
        assert!(!first.exists() && !second.exists());
    }
}

/// Is DNSSEC on for this zone? (GeoDNS may not be turned on for signed zones.)
pub async fn zone_is_signed(db: &Pool, zone_id: &str) -> bool {
    db.query_opt(
        "SELECT dnssec_enabled FROM zones WHERE CAST(id AS varchar) = $1",
        &[&zone_id],
    )
    .await
    .ok()
    .flatten()
    .map(|r| r.get::<_, bool>(0))
    .unwrap_or(false)
}

pub fn geo_conflict() -> HttpResponse {
    HttpResponse::Conflict().json(serde_json::json!({
        "error": "dnssec_enabled",
        "details": "This zone is DNSSEC-signed. GeoDNS answers cannot carry a valid signature; disable DNSSEC first (remove the DS at the registrar, then POST /dnssec/disable)."
    }))
}

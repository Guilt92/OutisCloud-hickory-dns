use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use actix_web::{HttpRequest, HttpResponse, web};
use rand_core::{OsRng, RngCore};

use super::{AppState, audit, auth_from_header, unauthorized};

pub(crate) fn canonical_names(names: &[String]) -> Result<Vec<String>, &'static str> {
    if names.len() > 8 {
        return Err("at most eight transfer signing keys may be assigned");
    }
    let mut result = Vec::new();
    for input in names {
        let name = input.trim().trim_end_matches('.').to_ascii_lowercase();
        if name.is_empty()
            || name.len() > 240
            || name.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return Err("invalid transfer signing key name");
        }
        let name = format!("{name}.");
        if !result.contains(&name) {
            result.push(name);
        }
    }
    Ok(result)
}

fn key_directory() -> anyhow::Result<PathBuf> {
    let dir = PathBuf::from(
        std::env::var_os("TSIG_KEY_DIRECTORY")
            .ok_or_else(|| anyhow::anyhow!("TSIG_KEY_DIRECTORY is not configured"))?,
    );
    let meta = fs::symlink_metadata(&dir)?;
    anyhow::ensure!(
        dir.is_absolute() && meta.is_dir() && meta.permissions().mode() & 0o022 == 0,
        "TSIG directory must be protected and absolute"
    );
    Ok(dir)
}

fn key_file(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{}.key", name.trim_end_matches('.')))
}

pub(crate) fn mounted_keys(names: &[String]) -> anyhow::Result<Vec<(String, String)>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let canonical = canonical_names(names).map_err(anyhow::Error::msg)?;
    let dir = key_directory()?;
    canonical
        .into_iter()
        .map(|name| {
            let path = key_file(&dir, &name);
            let meta = fs::symlink_metadata(&path)?;
            anyhow::ensure!(
                meta.is_file() && meta.permissions().mode() & 0o037 == 0 && meta.len() == 32,
                "TSIG key must be a protected regular file containing 32 raw bytes"
            );
            Ok((
                name,
                path.to_str()
                    .ok_or_else(|| anyhow::anyhow!("TSIG key path must be UTF-8"))?
                    .to_owned(),
            ))
        })
        .collect()
}

pub(crate) async fn list(data: web::Data<AppState>, request: HttpRequest) -> HttpResponse {
    let Some(token) = auth_from_header(&request, &data.jwt_secret) else {
        return unauthorized();
    };
    if token.claims.role != "admin" {
        return HttpResponse::Forbidden().finish();
    }
    let names = web::block(|| -> anyhow::Result<Vec<String>> {
        let directory = key_directory()?;
        let mut names = Vec::new();
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let entry_name = entry.file_name();
            let Some(name) = entry_name
                .to_str()
                .and_then(|value| value.strip_suffix(".key"))
            else {
                continue;
            };
            let Ok(canonical) = canonical_names(&[name.into()]) else {
                continue;
            };
            if canonical[0].strip_suffix('.') != Some(name) || !entry.file_type()?.is_file() {
                continue;
            }
            let metadata = entry.metadata()?;
            if metadata.permissions().mode() & 0o037 == 0 && metadata.len() == 32 {
                names.push(canonical[0].clone());
            }
        }
        names.sort_unstable();
        Ok(names)
    })
    .await;
    match names {
        Ok(Ok(names)) => HttpResponse::Ok()
            .insert_header(("Cache-Control", "no-store"))
            .json(serde_json::json!({"names":names})),
        _ => HttpResponse::ServiceUnavailable()
            .json(serde_json::json!({"error":"transfer key storage unavailable"})),
    }
}

fn install_key(dir: &Path, name: &str, secret: &[u8; 32]) -> io::Result<()> {
    let temporary = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| {
        file.write_all(secret)?;
        file.set_permissions(fs::Permissions::from_mode(0o440))?;
        file.sync_all()?;
        // Never overwrite an existing identity. Rotate by adding a new name.
        fs::hard_link(&temporary, key_file(dir, name))?;
        fs::File::open(dir)?.sync_all()
    })();
    let _ = fs::remove_file(temporary);
    result
}

#[derive(serde::Deserialize)]
pub(crate) struct CreateTransferKey {
    name: String,
}

pub(crate) async fn create(
    data: web::Data<AppState>,
    request: HttpRequest,
    body: web::Json<CreateTransferKey>,
) -> HttpResponse {
    use base64::Engine;
    let Some(token) = auth_from_header(&request, &data.jwt_secret) else {
        return unauthorized();
    };
    if token.claims.role != "admin" {
        return HttpResponse::Forbidden().finish();
    }
    if std::env::var("TSIG_ALLOW_API_KEY_GENERATION").as_deref() != Ok("true") {
        return HttpResponse::ServiceUnavailable()
            .json(serde_json::json!({"error":"transfer key generation is disabled"}));
    }
    let name = match canonical_names(std::slice::from_ref(&body.name)) {
        Ok(mut names) => names.remove(0),
        Err(error) => return HttpResponse::BadRequest().json(serde_json::json!({"error":error})),
    };
    let key_name = name.clone();
    let result = web::block(move || -> anyhow::Result<String> {
        let directory = key_directory()?;
        let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
        OsRng
            .try_fill_bytes(bytes.as_mut())
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        install_key(&directory, &key_name, &bytes)?;
        Ok(base64::engine::general_purpose::STANDARD.encode(bytes.as_ref()))
    })
    .await;
    let secret = match result {
        Ok(Ok(secret)) => secret,
        Ok(Err(error))
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|io| io.kind() == io::ErrorKind::AlreadyExists) =>
        {
            return HttpResponse::Conflict()
                .json(serde_json::json!({"error":"transfer key name already exists"}));
        }
        _ => {
            return HttpResponse::ServiceUnavailable()
                .json(serde_json::json!({"error":"transfer key storage unavailable"}));
        }
    };
    audit(
        &data.db,
        Some(&token.claims.sub),
        "create_transfer_key",
        "transfer_key",
        Some(name.clone()),
        &request,
        serde_json::json!({}),
    )
    .await;
    HttpResponse::Created()
        .insert_header(("Cache-Control", "no-store"))
        .json(serde_json::json!({"name":name,"algorithm":"hmac-sha256","secret":secret}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_are_canonical_and_cannot_address_other_files() {
        assert_eq!(
            canonical_names(&["PEER.Example.".into(), "peer.example".into()]).unwrap(),
            vec!["peer.example."]
        );
        for name in ["../key", "/root/key", "peer..example", ".", "peer\\key"] {
            assert!(canonical_names(&[name.into()]).is_err());
        }
    }
}

use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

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

pub(crate) fn mounted_keys(names: &[String]) -> anyhow::Result<Vec<(String, String)>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let canonical = canonical_names(names).map_err(anyhow::Error::msg)?;
    let dir = PathBuf::from(
        std::env::var_os("TSIG_KEY_DIRECTORY")
            .ok_or_else(|| anyhow::anyhow!("TSIG_KEY_DIRECTORY is not configured"))?,
    );
    let meta = fs::symlink_metadata(&dir)?;
    anyhow::ensure!(
        dir.is_absolute() && meta.is_dir() && meta.permissions().mode() & 0o022 == 0,
        "TSIG directory must be protected and absolute"
    );
    canonical
        .into_iter()
        .map(|name| {
            let path = dir.join(format!("{}.key", name.trim_end_matches('.')));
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

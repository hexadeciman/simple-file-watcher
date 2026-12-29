use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{env, net::SocketAddr, path::PathBuf};

pub struct Config {
    pub path: PathBuf,
    pub issuer: String,
    pub audience: String,
    pub user: String,
    pub listen: SocketAddr,
    pub max_json_bytes: u64,
}

impl Config {
    pub fn load() -> Result<Self> {
        let mut json = serde_json::json!({});
        for file in ["appsettings.json", "appsettings.Local.json"] {
            match std::fs::read(file) {
                Ok(bytes) => merge(&mut json, serde_json::from_slice(&bytes).context(file)?),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).context(file),
            }
        }
        let setting = |section: &str, key: &str, default: &str| {
            env::var(format!("{section}__{key}"))
                .unwrap_or_else(|_| json[section][key].as_str().unwrap_or(default).to_owned())
        };
        let url = setting("Supabase", "Url", "");
        let url = reqwest::Url::parse(url.trim_end_matches('/'))
            .context("Supabase__Url must be an HTTPS project URL")?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            bail!("Supabase__Url must be an HTTPS project URL");
        }
        let user = setting("Supabase", "AllowedUserId", "");
        let audience = setting("Supabase", "Audience", "authenticated");
        if user.trim().is_empty() || audience.trim().is_empty() {
            bail!("Supabase__AllowedUserId and audience must not be empty");
        }
        let listen = match env::var("LISTEN_ADDR") {
            Ok(value) => value.parse().context("Invalid LISTEN_ADDR")?,
            Err(_) => {
                let value =
                    env::var("ASPNETCORE_URLS").unwrap_or_else(|_| "http://+:8080".to_owned());
                legacy_listen(&value)?
            }
        };
        let path = PathBuf::from(setting("JsonFile", "Path", "/data/live.json"));
        let path = if path.is_absolute() {
            path
        } else {
            env::current_dir()?.join(path)
        };
        let parent = path
            .parent()
            .context("JsonFile__Path must point to a file")?
            .canonicalize()
            .context("JSON parent directory must exist")?;
        let path = parent.join(
            path.file_name()
                .context("JsonFile__Path must point to a file")?,
        );
        let max_json_bytes = env::var("MAX_JSON_BYTES")
            .unwrap_or_else(|_| "1048576".into())
            .parse::<u64>()
            .context("Invalid MAX_JSON_BYTES")?;
        if max_json_bytes == 0 || max_json_bytes > 64 * 1024 * 1024 {
            bail!("MAX_JSON_BYTES must be between 1 and 67108864");
        }
        Ok(Self {
            path,
            issuer: format!("{}/auth/v1", url.as_str().trim_end_matches('/')),
            audience,
            user,
            listen,
            max_json_bytes,
        })
    }
}

fn merge(target: &mut Value, value: Value) {
    if let (Some(target), Some(source)) = (target.as_object_mut(), value.as_object()) {
        for (key, value) in source {
            merge(target.entry(key).or_insert(Value::Null), value.clone());
        }
    } else {
        *target = value;
    }
}

fn legacy_listen(value: &str) -> Result<SocketAddr> {
    let address = value
        .strip_prefix("http://")
        .context("ASPNETCORE_URLS must contain one HTTP listener; use LISTEN_ADDR for Rust")?;
    let address = address
        .strip_prefix("+:")
        .or_else(|| address.strip_prefix("*:"))
        .map(|port| format!("0.0.0.0:{port}"))
        .unwrap_or_else(|| address.replace("localhost:", "127.0.0.1:"));
    address.parse().context("Invalid HTTP listener")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_configuration_formats() {
        assert_eq!(legacy_listen("http://+:8080").unwrap().port(), 8080);
        assert!(legacy_listen("https://+:8080").is_err());
        let mut value =
            serde_json::json!({"Supabase": {"Url": "original", "Audience": "authenticated"}});
        merge(
            &mut value,
            serde_json::json!({"Supabase": {"Url": "local"}}),
        );
        assert_eq!(value["Supabase"]["Url"], "local");
        assert_eq!(value["Supabase"]["Audience"], "authenticated");
    }
}

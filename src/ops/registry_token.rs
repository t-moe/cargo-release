//Duplicating
// https://github.com/release-plz/release-plz/blob/main/crates/cargo_utils/src/registry.rs
// and
// https://github.com/release-plz/release-plz/blob/main/crates/cargo_utils/src/token.rs
// because cargo_utils::registry_token does not support reading tokens from <PROJDIR>/.cargo/config.toml
use std::{collections::HashMap, path::PathBuf, path::Path};

use secrecy::SecretString;
use serde::Deserialize;
use anyhow::Context;
use url::Url;

const CRATES_IO_INDEX: &str = "https://github.com/rust-lang/crates.io-index";
const CRATES_IO_REGISTRY: &str = "crates-io";

/// Read index for a specific registry using environment variables.
/// <https://doc.rust-lang.org/cargo/reference/environment-variables.html>
///
/// Returns:
/// - [`Result::Err`] if the registry name is invalid.
/// - [`Result::Ok`] with [`Option::None`] if the environment variable is not set.
pub (super) fn registry_index_url_from_env(registry: &str) -> anyhow::Result<Option<String>> {
    let env_var = get_registry_env_var_name(registry)
        .with_context(|| format!("registry name {registry} is invalid."))?;
    Ok(std::env::var(env_var).ok())
}

/// Sanitizes the registry name to construct a valid environment variable name.
/// Mirrors Cargo's behavior:
/// - Alphanumeric characters and underscores (`_`) are preserved.
/// - Hyphens (`-`) are converted to underscores (`_`).
/// - Any other non-alphanumeric character is invalid and will cause an error.
fn get_registry_env_var_name(registry: &str) -> anyhow::Result<String> {
    let mut sanitized_name = String::with_capacity(registry.len());

    for ch in registry.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            sanitized_name.push(ch);
        } else if ch == '-' {
            sanitized_name.push('_');
        } else {
            anyhow::bail!("Invalid character in registry name: '{ch}'");
        }
    }

    let sanitized_name = sanitized_name.to_uppercase();
    Ok(format!("CARGO_REGISTRIES_{sanitized_name}_INDEX"))
}

/// Find the URL of a registry
pub (super) fn registry_url(manifest_path: &Path, registry: Option<&str>) -> anyhow::Result<Url> {
    fn read_config(
        registries: &mut HashMap<String, Source>,
        path: impl AsRef<Path>,
    ) -> anyhow::Result<()> {
        // TODO unit test for source replacement
        let content = fs_err::read_to_string(path).context("failed to read cargo config file")?;
        let config = toml::from_str::<CargoConfig>(&content).context("Invalid cargo config")?;
        for (key, value) in config.registries {
            registries.entry(key).or_insert(Source {
                registry: value.index,
                replace_with: None,
            });
        }
        for (key, value) in config.source {
            registries.entry(key).or_insert(value);
        }
        Ok(())
    }
    // registry might be replaced with another source
    // it's looks like a singly linked list
    // put relations in this map.
    let mut registries: HashMap<String, Source> = HashMap::new();

    // set top-level env var override if it exists.
    if let Some(registry_name) = registry
        && let Some(env_var_override) = registry_index_url_from_env(registry_name)?
    {
        registries
            .entry(registry_name.to_string())
            .or_insert(Source {
                registry: Some(env_var_override),
                replace_with: None,
            });
    }

    // ref: https://doc.rust-lang.org/cargo/reference/config.html#hierarchical-structure
    for work_dir in manifest_path
        .parent()
        .expect("there must be a parent directory")
        .ancestors()
    {
        let work_cargo_dir = work_dir.join(".cargo");
        let config_path = work_cargo_dir.join("config");
        if config_path.is_file() {
            read_config(&mut registries, config_path)?;
        } else {
            let config_path = work_cargo_dir.join("config.toml");
            if config_path.is_file() {
                read_config(&mut registries, config_path)?;
            }
        }
    }

    let default_cargo_home = cargo_home()?;
    let default_config_path = default_cargo_home.join("config");
    if default_config_path.is_file() {
        read_config(&mut registries, default_config_path)?;
    } else {
        let default_config_path = default_cargo_home.join("config.toml");
        if default_config_path.is_file() {
            read_config(&mut registries, default_config_path)?;
        }
    }

    // find head of the relevant linked list
    let mut source = match registry {
        Some(CRATES_IO_INDEX) | None => {
            let mut source = registries.remove(CRATES_IO_REGISTRY).unwrap_or_default();
            source
                .registry
                .get_or_insert_with(|| CRATES_IO_INDEX.to_string());
            source
        }
        Some(r) => registries
            .remove(r)
            .with_context(|| anyhow::anyhow!("The registry '{r}' could not be found"))?,
    };

    // search this linked list and find the tail
    while let Some(replace_with) = &source.replace_with {
        let is_crates_io = replace_with == CRATES_IO_INDEX;
        source = registries
            .remove(replace_with)
            .with_context(|| anyhow::anyhow!("The source '{replace_with}' could not be found"))?;
        if is_crates_io {
            source
                .registry
                .get_or_insert_with(|| CRATES_IO_INDEX.to_string());
        }
    }

    let registry_url = source
        .registry
        .and_then(|x| Url::parse(&x).ok())
        .context("Invalid cargo config")?;

    Ok(registry_url)
}

#[derive(Debug, Deserialize)]
struct CargoConfig {
    #[serde(default)]
    registries: HashMap<String, Registry>,
    #[serde(default)]
    source: HashMap<String, Source>,
}

#[derive(Default, Debug, Deserialize)]
struct Source {
    #[serde(rename = "replace-with")]
    replace_with: Option<String>,
    registry: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Registry {
    index: Option<String>,
    token: Option<String>,
}

pub (super) fn cargo_home() -> anyhow::Result<PathBuf> {
    let default_cargo_home = dirs::home_dir()
        .map(|x| x.join(".cargo"))
        .context("Failed to read home directory")?;
    let cargo_home = std::env::var("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or(default_cargo_home);
    Ok(cargo_home)
}



pub (super) fn registry_token(manifest_path: &Path, registry: Option<&str>) -> anyhow::Result<Option<SecretString>> {
    let mut token = registry_token_from_env(registry);
    if token.is_none() {
        token = registry_token_from_credential_file(registry).with_context(|| {
            format!(
                "can't retreive token from credential file for registry `{}`",
                registry.unwrap_or("crates.io"),
            )
        })?;
    }
    if token.is_none() {
        token = registry_token_from_cargo_config(manifest_path, registry).with_context(|| {
            format!(
                "can't retreive token from cargo config file for registry `{}`",
                registry.unwrap_or("crates.io"),
            )
        })?;
    }
    Ok(token)
}

/// Read credentials for a specific registry using environment variables.
/// <https://doc.rust-lang.org/cargo/reference/registry-authentication.html#cargotoken>
pub (super) fn registry_token_from_env(registry: Option<&str>) -> Option<SecretString> {
    let token = if let Some(r) = registry {
        let env_var = format!("CARGO_REGISTRIES_{}_TOKEN", r.to_uppercase());
        std::env::var(env_var)
    } else {
        std::env::var("CARGO_REGISTRY_TOKEN")
    };
    token.ok().map(|t| t.into())
}

/// Read credentials for a specific registry using file cargo/credentials.toml.
/// <https://doc.rust-lang.org/cargo/reference/config.html#credentials>
pub (super) fn registry_token_from_credential_file(
    registry: Option<&str>,
) -> anyhow::Result<Option<SecretString>> {
    let credentials = read_cargo_credentials()?;
    let token = credentials
        .and_then(|c| {
            let token: Option<RegistryToken> = if let Some(r) = registry {
                c.registries.get(r).cloned()
            } else {
                c.registry.as_ref().cloned()
            };
            token
        })
        .and_then(|r| r.token.clone())
        .map(|t| t.into());
    Ok(token)
}

pub (super) fn registry_token_from_cargo_config(
    manifest_path: &Path,
    registry: Option<&str>,
) -> anyhow::Result<Option<SecretString>> {

    fn read_config(
        path: impl AsRef<Path>,
        registry: Option<&str>,
    ) -> anyhow::Result<Option<SecretString>> {
        let content = fs_err::read_to_string(path).context("failed to read cargo config file")?;
        let config = toml::from_str::<CargoConfig>(&content).context("Invalid cargo config")?;
        for (key, value) in config.registries {
            if let Some(token) = value.token {
                if let Some(reg) = registry && reg == key {
                    return Ok(Some(token.to_string().into()))
                }
                if registry.is_none() && key == CRATES_IO_REGISTRY {
                    return Ok(Some(token.to_string().into()))
                }
            }
        }
        Ok(None)
    }


    // ref: https://doc.rust-lang.org/cargo/reference/config.html#hierarchical-structure
    for work_dir in manifest_path
        .parent()
        .expect("there must be a parent directory")
        .ancestors()
    {
        let work_cargo_dir = work_dir.join(".cargo");
        let config_path = work_cargo_dir.join("config");
        if config_path.is_file() {
            if let Some(token) = read_config(&config_path, registry)? {
                return Ok(Some(token));
            }
        } else {
            let config_path = work_cargo_dir.join("config.toml");
            if config_path.is_file() {
                if let Some(token) = read_config(&config_path, registry)? {
                    return Ok(Some(token));
                }
            }
        }
    }

    Ok(None)
}

fn read_cargo_credentials() -> anyhow::Result<Option<CargoCredentials>> {
    let credentials_path = credentials_path()?;
    let credentials = if let Some(credentials_path) = credentials_path {
        let content = fs_err::read_to_string(&credentials_path)
            .context("failed to read cargo credentials file")?;
        let credentials = toml::from_str::<CargoCredentials>(&content)
            .context("Invalid cargo credentials file")?;
        Some(credentials)
    } else {
        None
    };
    Ok(credentials)
}

fn credentials_path() -> anyhow::Result<Option<PathBuf>> {
    let cargo_home = cargo_home()?;
    let mut path = cargo_home.join("credentials.toml");
    if !path.exists() {
        path = cargo_home.join("credentials");
    }
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(path))
}

#[derive(Debug, Deserialize, Default, PartialEq)]
struct CargoCredentials {
    #[serde(default)]
    registry: Option<RegistryToken>,
    #[serde(default)]
    registries: HashMap<String, RegistryToken>,
}

#[derive(Debug, Deserialize, Default, PartialEq, Clone)]
struct RegistryToken {
    token: Option<String>,
}

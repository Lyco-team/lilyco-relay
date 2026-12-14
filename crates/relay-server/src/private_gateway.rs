//! Operator-only private proxy bootstrap. The public portal is not used.
//! Requires a dedicated directory and an independently configured model catalog.
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use crate::state::AppState;
use relay_core::{GatewayConfig, KeyFallbackReq, KeyIssueReq, KeyScope, ModelsCatalog, RelayError};

const ACCOUNT: &str = "private-gateway";

fn config_error(message: impl Into<String>) -> RelayError {
    RelayError::Config(message.into())
}

/// Optional operator-supplied fixed key for the private instance.
/// The ledger still stores only a hash; the plaintext goes to `api-key` (0600).
fn fixed_key_override() -> Option<String> {
    std::env::var("RELAY_PRIVATE_FIXED_KEY")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub struct PrivateGateway {
    root: PathBuf,
    config: GatewayConfig,
    models: Vec<String>,
    catalog: relay_core::ModelsCatalog,
}

impl PrivateGateway {
    pub fn load(root: &Path) -> Result<Self, RelayError> {
        let root = root
            .canonicalize()
            .map_err(|_| config_error("private instance directory not found"))?;
        verify_directory(&root)?;
        let config = GatewayConfig::load(&regular_file(&root, "gateway.toml")?)?;
        let catalog_path = regular_file(&root, "models.toml")?;
        if Path::new(&config.storage.db_path) != root.join("personal.db")
            || Path::new(&config.storage.models_file) != catalog_path
        {
            return Err(config_error(
                "private instance must use its own personal.db and models.toml",
            ));
        }
        let bind = config
            .server
            .bind
            .parse::<SocketAddr>()
            .map_err(|_| config_error("invalid private gateway bind address"))?;
        // LAN opt-in: an operator may explicitly allow a private instance to
        // bind a non-loopback interface (e.g. a phone on the same Wi-Fi).
        // Default behavior remains loopback-only and is unchanged.
        let allow_lan = std::env::var_os("RELAY_PRIVATE_ALLOW_LAN")
            .is_some_and(|v| v == "1" || v == "true" || v == "yes");
        if (!allow_lan && !bind.ip().is_loopback())
            || !config.security.trusted_proxies.is_empty()
            || !config.security.require_paid_wallet
            || config.risk.max_rpm_per_ip == 0
            || config.risk.max_rpm_per_ip > 6000
        {
            return Err(config_error(
                "private gateway requires loopback, no trusted proxies, wallet isolation and valid RPM",
            ));
        }
        let catalog = ModelsCatalog::load(&catalog_path)?;
        let models = verify_catalog(&catalog)?;
        Ok(Self {
            root,
            config,
            models,
            catalog,
        })
    }

    pub fn bind(&self) -> &str {
        &self.config.server.bind
    }

    /// Refuse an existing database or key file. Never load a previous user DB.
    pub async fn bootstrap(&self) -> Result<(), RelayError> {
        for name in [
            "personal.db",
            "personal.db-wal",
            "personal.db-shm",
            "api-key",
        ] {
            match fs::symlink_metadata(self.root.join(name)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => {
                    return Err(config_error(
                        "private bootstrap requires fresh database and key paths",
                    ));
                }
            }
        }
        let ledger = relay_engine::RelayLedger::open(&self.config.storage.db_path).await?;
        ledger.sync_portal_wallet(ACCOUNT, 0).await?;

        // Optional: seed TOML channels into the local ledger so startup sync can
        // discover the upstream catalog ( LAN relay use case ). Default off.
        let allow_all = std::env::var("RELAY_PRIVATE_ALLOW_ALL_MODELS")
            .is_ok_and(|v| v == "1" || v == "true" || v == "yes");
        if allow_all {
            for ch in &self.catalog.channels {
                if let Ok(key) = std::env::var(&ch.api_key_env)
                    && !key.trim().is_empty()
                {
                    let req = relay_core::ChannelUpsertReq {
                        id: ch.id.clone(),
                        provider: ch.provider.clone(),
                        endpoint: relay_core::ChannelEndpoint {
                            name: ch.id.clone(),
                            base_url: ch.base_url.clone(),
                            api_key: key.trim().to_string(),
                            policy: relay_core::ChannelPolicy::default(),
                        },
                        routing: relay_core::ChannelRouting {
                            models: Vec::new(),
                            priority: ch.weight as i32,
                            weight: ch.weight,
                            enabled: ch.enabled,
                        },
                    };
                    ledger.upsert_channel(&req).await?;
                }
            }
        }
        let req = KeyIssueReq {
            name: "private-api".into(),
            quota_limit: 0,
            rpm_limit: self.config.risk.max_rpm_per_ip,
            scope: KeyScope {
                allowed_models: if allow_all {
                    Vec::new()
                } else {
                    self.models.clone()
                },
                ..Default::default()
            },
        };
        let (secret, record) = ledger
            .issue_key_with_secret(ACCOUNT, &req, fixed_key_override().as_deref())
            .await?;
        if self.models.len() > 1 {
            let models: Vec<String> = self.models.iter().take(4).cloned().collect();
            ledger
                .set_key_fallback(ACCOUNT, &record.id, &KeyFallbackReq { models })
                .await?;
        }
        write_secret(&self.root.join("api-key"), &secret)?;
        Ok(())
    }

    pub async fn init_state(&self) -> Result<AppState, RelayError> {
        regular_file(&self.root, "personal.db")?;
        regular_file(&self.root, "api-key")?;
        crate::init_state(&self.root.join("gateway.toml")).await
    }
}

fn verify_catalog(catalog: &ModelsCatalog) -> Result<Vec<String>, RelayError> {
    let mut seen = HashSet::new();
    let mut ordered = Vec::new();
    if catalog.models.is_empty() {
        return Err(config_error(
            "private catalog requires an independently configured model",
        ));
    }
    for model in &catalog.models {
        if !model.is_free_fallback_candidate()
            || model.id.contains(',')
            || model.id.trim() != model.id
            || !seen.insert(model.id.clone())
        {
            return Err(config_error(
                "private catalog must contain unique, explicitly zero-rated free token models",
            ));
        }
        let channel = catalog
            .find_channel(&model.channel_id)
            .ok_or_else(|| config_error("private model requires an enabled channel"))?;
        if channel.api_key_env.trim().is_empty()
            || std::env::var_os(&channel.api_key_env).is_none_or(|key| key.is_empty())
        {
            return Err(config_error(format!(
                "missing independently configured credential for {}",
                channel.id
            )));
        }
        ordered.push(model.id.clone());
    }
    Ok(ordered)
}

fn regular_file(root: &Path, name: &str) -> Result<PathBuf, RelayError> {
    let file = root.join(name);
    let metadata = fs::symlink_metadata(&file)
        .map_err(|_| config_error(format!("private instance file missing: {name}")))?;
    if !metadata.file_type().is_file() {
        return Err(config_error(format!(
            "private instance requires regular file: {name}"
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(config_error(format!(
                "private instance must not share file: {name}"
            )));
        }
    }
    Ok(file)
}

#[cfg(unix)]
fn verify_directory(root: &Path) -> Result<(), RelayError> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = fs::metadata(root)
        .map_err(|_| config_error("cannot inspect private instance directory"))?;
    if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(config_error(
            "private instance directory must be owner-only (0700)",
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_directory(_: &Path) -> Result<(), RelayError> {
    Err(config_error(
        "private instance bootstrap currently requires Unix owner-only permissions",
    ))
}

#[cfg(unix)]
fn write_secret(file: &Path, secret: &str) -> Result<(), RelayError> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(file)
        .map_err(|_| config_error("cannot create private API key file"))?;
    output
        .write_all(secret.as_bytes())
        .and_then(|_| output.write_all(b"\n"))
        .and_then(|_| output.sync_all())
        .map_err(|_| config_error("cannot persist private API key file"))?;
    Ok(())
}

#[cfg(not(unix))]
fn write_secret(_: &Path, _: &str) -> Result<(), RelayError> {
    Err(config_error(
        "private key file requires Unix owner-only permissions",
    ))
}

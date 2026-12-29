use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{msg, Result};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Config {
    pub chip: Option<String>,
    pub bdt_home: Option<PathBuf>,
    pub firmware: Option<PathBuf>,
    pub address: Option<String>,
}

pub fn config_path() -> PathBuf {
    if let Ok(dir) = env::var("TELINKBDT_CONFIG") {
        return PathBuf::from(dir).join("config.json");
    }
    let base = env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    base.join("telinkbdt").join("config.json")
}

pub fn load() -> Config {
    let path = config_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return Config::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn save(config: &Config) -> Result<()> {
    let path = config_path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let text =
        serde_json::to_string_pretty(config).map_err(|err| msg(format!("写配置失败: {err}")))?;
    fs::write(path, text)?;
    Ok(())
}

/// Official BDT tree. Config, then `TELINKBDT_HOME`, then the usual Desktop install.
pub fn bdt_home(config: &Config, explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_path_buf());
    }
    if let Some(path) = &config.bdt_home {
        if path.exists() {
            return Some(path.clone());
        }
    }
    if let Ok(path) = env::var("TELINKBDT_HOME") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Some(path);
        }
    }
    let Ok(profile) = env::var("USERPROFILE") else {
        return None;
    };
    let guess = PathBuf::from(profile)
        .join("Desktop")
        .join("BDT")
        .join("release_v5.9.6");
    if guess.exists() {
        Some(guess)
    } else {
        None
    }
}

pub fn find_dut(home: &Path, name: &str) -> Option<PathBuf> {
    [
        home.join("config").join("bin").join(name),
        home.join("TGui").join("cmd_tool").join("bin").join(name),
        home.join("bin").join(name),
        home.join("cmd_tool").join("bin").join(name),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

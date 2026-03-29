use serde::Deserialize;
use std::fs;
use anyhow::Result;

#[derive(Deserialize, Debug, Clone)]
pub struct AppConfig {
    pub target_url: String,
    pub listen_addr: String,
}

impl AppConfig {
    pub fn load(path: &str) -> Result<Self> {
        let config_str = fs::read_to_string(path)?;
        let config: AppConfig = serde_yaml::from_str(&config_str)?;
        Ok(config)
    }
}
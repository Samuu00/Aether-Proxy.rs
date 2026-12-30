use serde::Deserialize;
use std::fs;
use anyhow::{bail, Result};

#[derive(Deserialize, Debug, Clone)]
pub struct AppConfig {
    pub target_url: String,
    pub listen_addr: String,
}

impl AppConfig {
    pub fn load(path: &str) -> Result<Self> {
        let config_str = fs::read_to_string(path)?;
        let config: AppConfig = serde_saphyr::from_str(&config_str)?;
        config.validate()?;
        Ok(config)
    }

    /// Un target_url errato deve fermare l'avvio, non produrre 502 a ogni richiesta.
    pub(crate) fn validate(&self) -> Result<()> {
        let uri: hyper::Uri = self.target_url.parse()?;
        if !matches!(uri.scheme_str(), Some("http" | "https")) || uri.authority().is_none() {
            bail!("target_url deve essere un URL http(s) assoluto, trovato: {}", self.target_url);
        }
        if uri.query().is_some() {
            bail!("target_url non può contenere una query string");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(url: &str) -> AppConfig {
        AppConfig { target_url: url.into(), listen_addr: "127.0.0.1:0".into() }
    }

    #[test]
    fn bundled_config_loads() {
        let config = AppConfig::load(concat!(env!("CARGO_MANIFEST_DIR"), "/config.yaml")).unwrap();
        assert_eq!(config.target_url, "https://httpbin.org");
        assert_eq!(config.listen_addr, "127.0.0.1:8080");
    }

    #[test]
    fn target_url_validation() {
        assert!(cfg("https://httpbin.org").validate().is_ok());
        assert!(cfg("http://127.0.0.1:9000/api/").validate().is_ok());
        assert!(cfg("httpbin.org").validate().is_err());
        assert!(cfg("ftp://host").validate().is_err());
        assert!(cfg("http://host/?a=1").validate().is_err());
    }
}

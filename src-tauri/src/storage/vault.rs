//! Windows Credential Manager (`CredWriteW` / `CredReadW` / `CredDeleteW`, DPAPI-protected).
//! The only place secrets are stored: API keys and the webhook URL (PRD §2.1, §11.2). Owner: WS-3.
//!
//! Credentials are generic credentials named `Snipa/<name>`; under tests a `SnipaTest/` prefix
//! keeps them apart. Names in use: `gemini`, `claude`, `openai_compat`, `webhook`, `mcp_token`.

use crate::inference::KeySource;

#[derive(Debug, Clone)]
pub struct Vault {
    prefix: String,
}

impl Vault {
    /// Production vault (`Snipa/`).
    pub fn new() -> Self {
        Self::with_prefix("Snipa/")
    }

    pub fn with_prefix(prefix: &str) -> Self {
        Self { prefix: prefix.to_string() }
    }

    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    pub fn set(&self, _name: &str, _secret: &str) -> anyhow::Result<()> {
        todo!("WS-3")
    }

    pub fn get_secret(&self, _name: &str) -> Option<String> {
        todo!("WS-3")
    }

    pub fn has(&self, name: &str) -> bool {
        self.get_secret(name).is_some()
    }

    /// Deleting a missing credential is not an error.
    pub fn delete(&self, _name: &str) -> anyhow::Result<()> {
        todo!("WS-3")
    }
}

impl Default for Vault {
    fn default() -> Self {
        Self::new()
    }
}

impl KeySource for Vault {
    fn get(&self, name: &str) -> Option<String> {
        self.get_secret(name)
    }
}

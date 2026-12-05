//! Windows Credential Manager (`CredWriteW` / `CredReadW` / `CredDeleteW`, DPAPI-protected).
//! The only place secrets are stored: API keys and the webhook URL (PRD §2.1, §11.2). Owner: WS-3.
//!
//! Credentials are generic credentials named `Snipa/<name>`; under tests a `SnipaTest/` prefix
//! keeps them apart. Names in use: `gemini`, `claude`, `openai_compat`, `webhook`, `mcp_token`.

use anyhow::{anyhow, bail, Context};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{
    CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
};

use crate::inference::KeySource;

/// `CRED_MAX_CREDENTIAL_BLOB_SIZE` (5 * 512 bytes): the largest secret Windows will store.
const MAX_SECRET_BYTES: usize = 2560;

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

    /// The Credential Manager target for `name`, or `None` when the name is not made of
    /// `[a-z0-9_]` (which keeps wildcards and path tricks out of target names).
    fn target(&self, name: &str) -> Option<HSTRING> {
        let valid = !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        valid.then(|| HSTRING::from(format!("{}{}", self.prefix, name)))
    }

    /// Store `secret` under `name`, replacing any previous value. An empty secret deletes.
    pub fn set(&self, name: &str, secret: &str) -> anyhow::Result<()> {
        if secret.is_empty() {
            return self.delete(name);
        }
        let target = self.target(name).ok_or_else(|| anyhow!("invalid secret name `{name}`"))?;
        if secret.len() > MAX_SECRET_BYTES {
            bail!("the secret is too long for Windows Credential Manager ({} bytes, limit {MAX_SECRET_BYTES})", secret.len());
        }
        let user = HSTRING::from("Snipa");
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            // The API takes mutable pointers but only reads through them.
            TargetName: PWSTR(target.as_ptr() as *mut u16),
            CredentialBlobSize: secret.len() as u32,
            CredentialBlob: secret.as_ptr() as *mut u8,
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(user.as_ptr() as *mut u16),
            ..Default::default()
        };
        // SAFETY: every pointer in `credential` outlives the call and Windows copies the data.
        unsafe { CredWriteW(&credential, 0) }.with_context(|| format!("could not store the `{name}` secret"))
    }

    pub fn get_secret(&self, name: &str) -> Option<String> {
        let target = self.target(name)?;
        let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: on success Windows hands back one allocation that is read, copied out of and
        // released with `CredFree` before returning.
        unsafe {
            CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut credential).ok()?;
            if credential.is_null() {
                return None;
            }
            let blob = (*credential).CredentialBlob;
            let size = (*credential).CredentialBlobSize as usize;
            let secret = if blob.is_null() || size == 0 {
                None
            } else {
                String::from_utf8(std::slice::from_raw_parts(blob, size).to_vec()).ok()
            };
            CredFree(credential as *const core::ffi::c_void);
            secret.filter(|s| !s.is_empty())
        }
    }

    pub fn has(&self, name: &str) -> bool {
        self.get_secret(name).is_some()
    }

    /// Deleting a missing credential is not an error.
    pub fn delete(&self, name: &str) -> anyhow::Result<()> {
        let target = self.target(name).ok_or_else(|| anyhow!("invalid secret name `{name}`"))?;
        // SAFETY: `target` is a valid NUL-terminated wide string for the duration of the call.
        match unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) } {
            Ok(()) => Ok(()),
            Err(error) if error.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
            Err(error) => Err(error).with_context(|| format!("could not delete the `{name}` secret")),
        }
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

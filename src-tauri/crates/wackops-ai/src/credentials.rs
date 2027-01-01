use crate::AiError;
use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use zeroize::Zeroizing;

pub const MAX_API_KEY_BYTES: usize = 2048;
const CRED_TARGET_PREFIX: &str = "app.isakoso.desktop/ai-profile/";

/// Secret wrapper backed by `Zeroizing<String>`.
/// Intentionally does NOT implement `Serialize` and always redacts `Debug`.
#[derive(Clone)]
pub struct ApiKeySecret(Zeroizing<String>);

impl ApiKeySecret {
    pub fn new(raw: String) -> Result<Self, AiError> {
        let raw_guard = Zeroizing::new(raw);
        let trimmed = raw_guard.trim();
        if trimmed.is_empty() {
            return Err(AiError::InvalidConfig("API key cannot be empty.".into()));
        }
        if trimmed.len() > MAX_API_KEY_BYTES {
            return Err(AiError::InvalidConfig(format!(
                "API key exceeds maximum allowed length of {MAX_API_KEY_BYTES} bytes."
            )));
        }
        if trimmed.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
            return Err(AiError::InvalidConfig(
                "API key contains invalid control characters (CR, LF, or NUL).".into(),
            ));
        }
        Ok(Self(Zeroizing::new(trimmed.to_string())))
    }

    pub fn expose_secret(&self) -> &str {
        self.0.as_str()
    }

    /// Exposes the last 4 characters ONLY when the secret is at least 16 characters long.
    pub fn last4(&self) -> Option<String> {
        let chars: Vec<char> = self.0.chars().collect();
        if chars.len() >= 16 {
            Some(chars[chars.len() - 4..].iter().collect())
        } else {
            None
        }
    }
}

impl fmt::Debug for ApiKeySecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKeySecret([REDACTED])")
    }
}

pub trait SecretStore: Send + Sync {
    fn store_secret(&self, profile_id: &str, secret: &ApiKeySecret) -> Result<(), AiError>;
    fn load_secret(&self, profile_id: &str) -> Result<Option<ApiKeySecret>, AiError>;
    fn delete_secret(&self, profile_id: &str) -> Result<(), AiError>;
}

pub async fn store_secret_async(
    store: std::sync::Arc<dyn SecretStore>,
    profile_id: String,
    secret: ApiKeySecret,
) -> Result<(), AiError> {
    tokio::task::spawn_blocking(move || store.store_secret(&profile_id, &secret))
        .await
        .map_err(|e| AiError::Credential(format!("Credential task failed: {e}")))?
}

pub async fn load_secret_async(
    store: std::sync::Arc<dyn SecretStore>,
    profile_id: String,
) -> Result<Option<ApiKeySecret>, AiError> {
    tokio::task::spawn_blocking(move || store.load_secret(&profile_id))
        .await
        .map_err(|e| AiError::Credential(format!("Credential task failed: {e}")))?
}

pub async fn delete_secret_async(
    store: std::sync::Arc<dyn SecretStore>,
    profile_id: String,
) -> Result<(), AiError> {
    tokio::task::spawn_blocking(move || store.delete_secret(&profile_id))
        .await
        .map_err(|e| AiError::Credential(format!("Credential task failed: {e}")))?
}

/// Deterministic in-memory secret store for tests.
#[derive(Default)]
pub struct InMemorySecretStore {
    map: Mutex<HashMap<String, ApiKeySecret>>,
}

impl InMemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for InMemorySecretStore {
    fn store_secret(&self, profile_id: &str, secret: &ApiKeySecret) -> Result<(), AiError> {
        self.map
            .lock()
            .map_err(|_| AiError::Credential("In-memory secret lock poisoned".into()))?
            .insert(profile_id.to_string(), secret.clone());
        Ok(())
    }

    fn load_secret(&self, profile_id: &str) -> Result<Option<ApiKeySecret>, AiError> {
        Ok(self
            .map
            .lock()
            .map_err(|_| AiError::Credential("In-memory secret lock poisoned".into()))?
            .get(profile_id)
            .cloned())
    }

    fn delete_secret(&self, profile_id: &str) -> Result<(), AiError> {
        self.map
            .lock()
            .map_err(|_| AiError::Credential("In-memory secret lock poisoned".into()))?
            .remove(profile_id);
        Ok(())
    }
}

fn target_name(profile_id: &str) -> Result<String, AiError> {
    let trimmed = profile_id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(AiError::InvalidConfig(
            "Invalid AI profile identifier for Credential Manager.".into(),
        ));
    }
    Ok(format!("{CRED_TARGET_PREFIX}{trimmed}"))
}

#[cfg(windows)]
pub struct WindowsCredentialStore;

#[cfg(windows)]
impl WindowsCredentialStore {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(windows)]
impl Default for WindowsCredentialStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
struct CredPtrGuard(*mut windows_sys::Win32::Security::Credentials::CREDENTIALW);

#[cfg(windows)]
impl Drop for CredPtrGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let cred = &*self.0;
                if !cred.CredentialBlob.is_null() && cred.CredentialBlobSize > 0 {
                    std::ptr::write_bytes(cred.CredentialBlob, 0, cred.CredentialBlobSize as usize);
                }
                windows_sys::Win32::Security::Credentials::CredFree(self.0.cast());
            }
        }
    }
}

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
impl SecretStore for WindowsCredentialStore {
    fn store_secret(&self, profile_id: &str, secret: &ApiKeySecret) -> Result<(), AiError> {
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::Security::Credentials::{
            CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredWriteW,
        };

        let target = target_name(profile_id)?;
        let mut target_w = to_wide_null(&target);
        let mut user_w = to_wide_null("isakoso-ai");
        let mut blob = Zeroizing::new(secret.expose_secret().as_bytes().to_vec());

        let cred = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: target_w.as_mut_ptr(),
            Comment: std::ptr::null_mut(),
            LastWritten: windows_sys::Win32::Foundation::FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: std::ptr::null_mut(),
            UserName: user_w.as_mut_ptr(),
        };

        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            return Err(AiError::Credential(format!(
                "Windows Credential Manager CredWriteW failed (error code {code})."
            )));
        }
        Ok(())
    }

    fn load_secret(&self, profile_id: &str) -> Result<Option<ApiKeySecret>, AiError> {
        use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
        use windows_sys::Win32::Security::Credentials::{
            CRED_TYPE_GENERIC, CREDENTIALW, CredReadW,
        };

        let target = target_name(profile_id)?;
        let target_w = to_wide_null(&target);
        let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();

        let ok = unsafe { CredReadW(target_w.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            if code == ERROR_NOT_FOUND {
                return Ok(None);
            }
            return Err(AiError::Credential(format!(
                "Windows Credential Manager CredReadW failed (error code {code})."
            )));
        }

        let guard = CredPtrGuard(cred_ptr);
        let slice = unsafe {
            let cred = &*guard.0;
            if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
                return Ok(None);
            }
            std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
        };
        let raw_bytes = Zeroizing::new(slice.to_vec());
        let decoded = Zeroizing::new(
            String::from_utf8(raw_bytes.to_vec()).map_err(|_| {
                AiError::Credential(
                    "Stored credential in Windows Credential Manager is not valid UTF-8.".into(),
                )
            })?,
        );
        Ok(Some(ApiKeySecret::new(decoded.as_str().to_string())?))
    }

    fn delete_secret(&self, profile_id: &str) -> Result<(), AiError> {
        use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
        use windows_sys::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW};

        let target = target_name(profile_id)?;
        let target_w = to_wide_null(&target);
        let ok = unsafe { CredDeleteW(target_w.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            if code == ERROR_NOT_FOUND {
                return Ok(());
            }
            return Err(AiError::Credential(format!(
                "Windows Credential Manager CredDeleteW failed (error code {code})."
            )));
        }
        Ok(())
    }
}

pub fn default_secret_store() -> std::sync::Arc<dyn SecretStore> {
    #[cfg(windows)]
    {
        std::sync::Arc::new(WindowsCredentialStore::new())
    }
    #[cfg(not(windows))]
    {
        std::sync::Arc::new(InMemorySecretStore::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_secret_redacts_debug_and_validates_bounds() {
        let key = ApiKeySecret::new("sk-test-1234567890abcdef".into()).unwrap();
        assert_eq!(format!("{key:?}"), "ApiKeySecret([REDACTED])");
        assert_eq!(key.last4().as_deref(), Some("cdef"));

        let short = ApiKeySecret::new("short-key".into()).unwrap();
        assert_eq!(short.last4(), None);

        assert!(ApiKeySecret::new("bad\nkey".into()).is_err());
        assert!(ApiKeySecret::new("   ".into()).is_err());
        assert!(ApiKeySecret::new("a".repeat(MAX_API_KEY_BYTES + 1)).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_credential_manager_round_trip_and_cleanup() {
        let store = WindowsCredentialStore::new();
        let test_profile = format!("test-unit-{}", uuid::Uuid::new_v4());
        let secret = ApiKeySecret::new("sk-wackops-credman-roundtrip-9876".into()).unwrap();

        store.store_secret(&test_profile, &secret).unwrap();
        let loaded = store.load_secret(&test_profile).unwrap().expect("stored key");
        assert_eq!(loaded.expose_secret(), secret.expose_secret());
        assert_eq!(loaded.last4().as_deref(), Some("9876"));

        store.delete_secret(&test_profile).unwrap();
        assert!(store.load_secret(&test_profile).unwrap().is_none());
        // Deleting a second time is idempotent
        store.delete_secret(&test_profile).unwrap();
    }
}

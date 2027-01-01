use crate::AiError;
use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use zeroize::Zeroizing;

pub const MAX_API_KEY_BYTES: usize = 2048;
const TARGET_PREFIX: &str = "com.wackops.desktop/ai-profile/";
/// Used before the product was renamed.
const LEGACY_TARGET_PREFIX: &str = "app.isakoso.desktop/ai-profile/";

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
    /// Takes over the key that was saved before the product was renamed. Only for a profile that
    /// was copied at the same moment: later on, the old key may belong to another server.
    /// Returns whether there was one.
    fn import_legacy_secret(&self, _profile_id: &str) -> Result<bool, AiError> {
        Ok(false)
    }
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

fn target_names(profile_id: &str) -> Result<(String, String), AiError> {
    let trimmed = profile_id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(AiError::InvalidConfig(
            "Invalid AI profile identifier.".into(),
        ));
    }
    Ok((
        format!("{TARGET_PREFIX}{trimmed}"),
        format!("{LEGACY_TARGET_PREFIX}{trimmed}"),
    ))
}

/// The system's own storage for secrets, addressed by full target name.
trait CredentialVault: Send + Sync {
    /// Whether the app saved keys here before it was renamed.
    const HAS_LEGACY_KEYS: bool;
    fn write(&self, target: &str, secret: &ApiKeySecret) -> Result<(), AiError>;
    fn read(&self, target: &str) -> Result<Option<ApiKeySecret>, AiError>;
    /// Succeeds if there is nothing to delete.
    fn delete(&self, target: &str) -> Result<(), AiError>;
}

struct VaultSecretStore<V>(V);

impl<V: CredentialVault> SecretStore for VaultSecretStore<V> {
    fn store_secret(&self, profile_id: &str, secret: &ApiKeySecret) -> Result<(), AiError> {
        let (target, _) = target_names(profile_id)?;
        self.0.write(&target, secret)
    }

    fn load_secret(&self, profile_id: &str) -> Result<Option<ApiKeySecret>, AiError> {
        let (target, _) = target_names(profile_id)?;
        self.0.read(&target)
    }

    fn delete_secret(&self, profile_id: &str) -> Result<(), AiError> {
        let (target, legacy) = target_names(profile_id)?;
        if V::HAS_LEGACY_KEYS {
            self.0.delete(&legacy)?;
        }
        self.0.delete(&target)
    }

    fn import_legacy_secret(&self, profile_id: &str) -> Result<bool, AiError> {
        if !V::HAS_LEGACY_KEYS {
            return Ok(false);
        }
        let (target, legacy) = target_names(profile_id)?;
        // A key that is already here belongs to an earlier copy of the profile, so it must go
        match self.0.read(&legacy)? {
            Some(secret) => self.0.write(&target, &secret).map(|()| true),
            None => self.0.delete(&target).map(|()| false),
        }
    }
}

#[cfg(windows)]
struct WindowsCredentialManager;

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
impl CredentialVault for WindowsCredentialManager {
    const HAS_LEGACY_KEYS: bool = true;

    fn write(&self, target: &str, secret: &ApiKeySecret) -> Result<(), AiError> {
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::Security::Credentials::{
            CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredWriteW,
        };

        let mut target_w = to_wide_null(target);
        let mut user_w = to_wide_null("wackops-ai");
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

    fn read(&self, target: &str) -> Result<Option<ApiKeySecret>, AiError> {
        use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
        use windows_sys::Win32::Security::Credentials::{
            CRED_TYPE_GENERIC, CREDENTIALW, CredReadW,
        };

        let target_w = to_wide_null(target);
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

    fn delete(&self, target: &str) -> Result<(), AiError> {
        use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
        use windows_sys::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW};

        let target_w = to_wide_null(target);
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

#[cfg(target_os = "macos")]
struct Keychain;

#[cfg(target_os = "macos")]
impl Keychain {
    const ACCOUNT: &str = "wackops-ai";

    /// `None` if there is no such entry.
    fn found<T>(result: security_framework::base::Result<T>) -> Result<Option<T>, AiError> {
        const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
        match result {
            Ok(value) => Ok(Some(value)),
            Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(err) => Err(AiError::Credential(format!("macOS Keychain failed: {err}"))),
        }
    }
}

#[cfg(target_os = "macos")]
impl CredentialVault for Keychain {
    const HAS_LEGACY_KEYS: bool = false;

    fn write(&self, target: &str, secret: &ApiKeySecret) -> Result<(), AiError> {
        use security_framework::passwords::set_generic_password;
        let raw = secret.expose_secret().as_bytes();
        Self::found(set_generic_password(target, Self::ACCOUNT, raw))?
            .ok_or_else(|| AiError::Credential("macOS Keychain did not store the key.".into()))
    }

    fn read(&self, target: &str) -> Result<Option<ApiKeySecret>, AiError> {
        use security_framework::passwords::{PasswordOptions, generic_password};
        let options = PasswordOptions::new_generic_password(target, Self::ACCOUNT);
        let Some(bytes) = Self::found(generic_password(options))? else {
            return Ok(None);
        };
        let bytes = Zeroizing::new(bytes);
        let raw = std::str::from_utf8(&bytes).map_err(|_| {
            AiError::Credential("Stored key in macOS Keychain is not valid UTF-8.".into())
        })?;
        ApiKeySecret::new(raw.to_string()).map(Some)
    }

    fn delete(&self, target: &str) -> Result<(), AiError> {
        use security_framework::passwords::delete_generic_password;
        Self::found(delete_generic_password(target, Self::ACCOUNT)).map(|_| ())
    }
}

/// The Secret Service, such as GNOME Keyring or KWallet.
#[cfg(not(any(windows, target_os = "macos")))]
struct SecretService;

#[cfg(not(any(windows, target_os = "macos")))]
impl SecretService {
    fn entry(target: &str) -> Result<keyring::Entry, AiError> {
        keyring::Entry::new(target, "wackops-ai").map_err(Self::error)
    }

    fn error(err: keyring::Error) -> AiError {
        AiError::Credential(format!(
            "The system keyring failed: {err}. WackOps needs a running and unlocked keyring, such as GNOME Keyring or KWallet."
        ))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
impl CredentialVault for SecretService {
    const HAS_LEGACY_KEYS: bool = false;

    fn write(&self, target: &str, secret: &ApiKeySecret) -> Result<(), AiError> {
        Self::entry(target)?
            .set_password(secret.expose_secret())
            .map_err(Self::error)
    }

    fn read(&self, target: &str) -> Result<Option<ApiKeySecret>, AiError> {
        match Self::entry(target)?.get_password() {
            Ok(raw) => ApiKeySecret::new(raw).map(Some),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(Self::error(err)),
        }
    }

    fn delete(&self, target: &str) -> Result<(), AiError> {
        match Self::entry(target)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(Self::error(err)),
        }
    }
}

pub fn default_secret_store() -> std::sync::Arc<dyn SecretStore> {
    #[cfg(windows)]
    let vault = WindowsCredentialManager;
    #[cfg(target_os = "macos")]
    let vault = Keychain;
    #[cfg(not(any(windows, target_os = "macos")))]
    let vault = SecretService;
    std::sync::Arc::new(VaultSecretStore(vault))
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

    #[derive(Default)]
    struct FakeVault {
        entries: Mutex<HashMap<String, ApiKeySecret>>,
        fail_delete_of: Option<&'static str>,
    }

    impl CredentialVault for FakeVault {
        const HAS_LEGACY_KEYS: bool = true;

        fn write(&self, target: &str, secret: &ApiKeySecret) -> Result<(), AiError> {
            self.entries
                .lock()
                .unwrap()
                .insert(target.into(), secret.clone());
            Ok(())
        }
        fn read(&self, target: &str) -> Result<Option<ApiKeySecret>, AiError> {
            Ok(self.entries.lock().unwrap().get(target).cloned())
        }
        fn delete(&self, target: &str) -> Result<(), AiError> {
            if self.fail_delete_of == Some(target) {
                return Err(AiError::Credential("locked".into()));
            }
            self.entries.lock().unwrap().remove(target);
            Ok(())
        }
    }

    const NEW: &str = "com.wackops.desktop/ai-profile/p";
    const OLD: &str = "app.isakoso.desktop/ai-profile/p";

    fn key(raw: &str) -> ApiKeySecret {
        ApiKeySecret::new(raw.into()).unwrap()
    }

    fn loaded(store: &impl SecretStore) -> Option<String> {
        let secret = store.load_secret("p").unwrap();
        secret.map(|s| s.expose_secret().to_string())
    }

    #[test]
    fn a_key_from_before_the_rename_is_only_taken_over_together_with_its_profile() {
        let store = VaultSecretStore(FakeVault::default());
        store.0.write(OLD, &key("key-for-server-a")).unwrap();
        assert_eq!(loaded(&store), None, "not without an import");
        assert!(store.import_legacy_secret("p").unwrap());
        assert_eq!(loaded(&store).as_deref(), Some("key-for-server-a"));

        // The old app is still used, and moves its own profile to another server
        store.0.write(OLD, &key("key-for-server-b")).unwrap();
        assert_eq!(loaded(&store).as_deref(), Some("key-for-server-a"));
        store.0.delete(NEW).unwrap();
        assert_eq!(loaded(&store), None);
    }

    #[test]
    fn importing_again_replaces_what_an_earlier_import_left() {
        let store = VaultSecretStore(FakeVault::default());
        store.store_secret("p", &key("key-for-server-c")).unwrap();
        assert!(!store.import_legacy_secret("p").unwrap());
        assert_eq!(loaded(&store), None, "there is no key to import");

        let stuck = VaultSecretStore(FakeVault {
            fail_delete_of: Some(NEW),
            ..Default::default()
        });
        stuck.store_secret("p", &key("key-for-server-c")).unwrap();
        assert!(stuck.import_legacy_secret("p").is_err());
    }

    #[test]
    fn deleting_a_key_also_deletes_the_copy_from_before_the_rename() {
        let store = VaultSecretStore(FakeVault::default());
        store.0.write(OLD, &key("old-key")).unwrap();
        store.import_legacy_secret("p").unwrap();
        store.delete_secret("p").unwrap();
        assert_eq!(loaded(&store), None);
        assert!(store.0.read(OLD).unwrap().is_none());
        store.delete_secret("p").unwrap();

        let stuck = VaultSecretStore(FakeVault {
            fail_delete_of: Some(OLD),
            ..Default::default()
        });
        stuck.0.write(OLD, &key("old-key")).unwrap();
        assert!(stuck.delete_secret("p").is_err());
    }

    /// Uses the real key store. Outside Windows it can be locked or ask the user, so it only runs
    /// with `--ignored`.
    #[cfg_attr(not(windows), ignore)]
    #[test]
    fn system_key_store_round_trip_and_cleanup() {
        let store = default_secret_store();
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

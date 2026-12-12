//! API key storage with optional build-time bundled defaults.
//!
//! - On Windows, user keys live in the Windows Credential Manager (via `keyring`).
//! - On macOS and Linux, user keys live in a private JSON file readable only by the current user
//!   (`secrets.json`, mode `0600`), avoiding macOS Keychain password prompts on dev builds and
//!   unsigned/ad-hoc `.app` distributions.
//! - Builds can optionally bake in default API keys at compile time via environment variables or a
//!   gitignored `.env.keys` file (`crates/core/build.rs`). End users automatically inherit those
//!   keys and can delete/disable them or save their own keys at any time.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// Sentinel stored in the user's secret store when they explicitly remove a build-time bundled
/// key so the app stops falling back to the built-in default until they enter a custom key or
/// restore the built-in key.
const BUILTIN_DISABLED: &str = "__hephzibah_builtin_disabled__";

/// Where an API key is currently coming from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiKeySource {
    /// User entered and saved their own key.
    Custom,
    /// Using the key bundled into this build at compile time.
    BuiltIn,
    /// This build has a bundled key, but the user explicitly removed/disabled it.
    DisabledBuiltIn,
    /// No custom key and no bundled key.
    Missing,
}

/// Returns the optional API key baked into this binary at compile time (via env vars or `.env.keys`).
pub fn bundled_api_key(name: &str) -> Option<&'static str> {
    if std::env::var_os("BIBLE_RS_KEYCHAIN_SERVICE").is_some()
        || std::env::var_os("BIBLE_RS_NO_BUNDLED_KEYS").is_some()
    {
        return None;
    }
    let raw = match name {
        "youversion-api-key" => option_env!("HEPHZIBAH_YOUVERSION_API_KEY"),
        "esv-api-key" => option_env!("HEPHZIBAH_ESV_API_KEY"),
        "nlt-api-key" => option_env!("HEPHZIBAH_NLT_API_KEY"),
        "api-bible-key" => option_env!("HEPHZIBAH_API_BIBLE_KEY"),
        _ => None,
    }?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

#[derive(Debug, Clone)]
pub struct SecretStore {
    file: PathBuf,
}

impl SecretStore {
    pub fn new(data_dir: &Path) -> Self {
        Self { file: data_dir.join("secrets.json") }
    }

    pub fn backend_name(&self) -> &'static str {
        if cfg!(windows) {
            "Windows Credential Manager"
        } else {
            "local secrets file (mode 0600)"
        }
    }

    /// Returns the effective API key: user's saved key, `None` if they disabled the built-in key,
    /// or the compile-time bundled key if present.
    pub fn get(&self, key: &str) -> Option<String> {
        self.get_with_builtin(key, bundled_api_key(key))
    }

    /// Reports whether `key` is coming from a custom user entry, a build-time bundled default,
    /// a user-disabled built-in key, or nothing.
    pub fn source(&self, key: &str) -> ApiKeySource {
        self.source_with_builtin(key, bundled_api_key(key))
    }

    /// Stores a custom key, or removes/disables the key when `value` is empty.
    pub fn put(&self, key: &str, value: &str) -> Result<()> {
        self.put_with_builtin(key, value, bundled_api_key(key))
    }

    /// Removes any user override or disabled marker so the build-time bundled key (if any) applies.
    pub fn restore_builtin(&self, key: &str) -> Result<()> {
        self.delete_raw(key)
    }

    fn get_with_builtin(&self, key: &str, builtin: Option<&str>) -> Option<String> {
        match self.get_raw(key) {
            Some(v) if v == BUILTIN_DISABLED => None,
            Some(v) if !v.trim().is_empty() => Some(v),
            _ => builtin.map(str::to_string),
        }
    }

    fn source_with_builtin(&self, key: &str, builtin: Option<&str>) -> ApiKeySource {
        match self.get_raw(key) {
            Some(v) if v == BUILTIN_DISABLED => {
                if builtin.is_some() {
                    ApiKeySource::DisabledBuiltIn
                } else {
                    ApiKeySource::Missing
                }
            }
            Some(v) if !v.trim().is_empty() => ApiKeySource::Custom,
            _ => {
                if builtin.is_some() {
                    ApiKeySource::BuiltIn
                } else {
                    ApiKeySource::Missing
                }
            }
        }
    }

    fn put_with_builtin(&self, key: &str, value: &str, builtin: Option<&str>) -> Result<()> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            if builtin.is_some() {
                self.set_raw(key, BUILTIN_DISABLED)
            } else {
                self.delete_raw(key)
            }
        } else {
            self.set_raw(key, trimmed)
        }
    }
}

#[cfg(windows)]
mod backend {
    use super::*;

    /// Windows Credential Manager service (`<key>.<service>`). Tests use their own service.
    fn service() -> String {
        std::env::var("BIBLE_RS_KEYCHAIN_SERVICE")
            .unwrap_or_else(|_| if cfg!(test) { "bible-rs-tests" } else { "bible-rs" }.into())
    }

    impl SecretStore {
        pub(super) fn get_raw(&self, key: &str) -> Option<String> {
            match keyring::Entry::new(&service(), key).ok()?.get_password() {
                Ok(value) => Some(value),
                Err(keyring::Error::NoEntry) => self.move_from_file(key),
                Err(_) => None,
            }
        }

        pub(super) fn set_raw(&self, key: &str, value: &str) -> Result<()> {
            keyring::Entry::new(&service(), key)?.set_password(value)?;
            let _ = self.remove_from_file(key);
            Ok(())
        }

        pub(super) fn delete_raw(&self, key: &str) -> Result<()> {
            match keyring::Entry::new(&service(), key)?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => {}
                Err(e) => return Err(e.into()),
            }
            self.remove_from_file(key)?;
            Ok(())
        }

        /// A key that an earlier Windows build kept in the file: saved to the Credential Manager,
        /// then taken out of the file (which keeps it if saving fails).
        fn move_from_file(&self, key: &str) -> Option<String> {
            let value = self.load().remove(key)?;
            let _ = self.set_raw(key, &value);
            Some(value)
        }

        fn remove_from_file(&self, key: &str) -> Result<()> {
            let mut map = self.load();
            if map.remove(key).is_some() {
                if map.is_empty() { std::fs::remove_file(&self.file)? } else { self.save(&map)? }
            }
            Ok(())
        }
    }
}

/// The private user-only JSON file of keys (`0600` on Unix): primary store on macOS and Linux,
/// and legacy migration source on Windows.
mod file {
    use std::collections::BTreeMap;

    use super::*;

    impl SecretStore {
        pub(super) fn load(&self) -> BTreeMap<String, String> {
            std::fs::read(&self.file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
        }

        pub(super) fn save(&self, map: &BTreeMap<String, String>) -> Result<()> {
            if let Some(dir) = self.file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = self.file.with_extension("json.tmp");
            {
                use std::io::Write;
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create(true).truncate(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
                let mut f = opts.open(&tmp)?;
                f.write_all(&serde_json::to_vec_pretty(map)?)?;
            }
            std::fs::rename(&tmp, &self.file)?;
            Ok(())
        }
    }
}

#[cfg(not(windows))]
mod backend {
    use super::*;

    impl SecretStore {
        pub(super) fn get_raw(&self, key: &str) -> Option<String> {
            self.load().remove(key)
        }

        pub(super) fn set_raw(&self, key: &str, value: &str) -> Result<()> {
            let mut map = self.load();
            map.insert(key.to_string(), value.to_string());
            self.save(&map)
        }

        pub(super) fn delete_raw(&self, key: &str) -> Result<()> {
            let mut map = self.load();
            if map.remove(key).is_some() {
                if map.is_empty() {
                    let _ = std::fs::remove_file(&self.file);
                } else {
                    self.save(&map)?;
                }
            }
            Ok(())
        }
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn file_store_round_trip_with_private_permissions() {
        let dir = std::env::temp_dir().join(format!("bible-rs-secrets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = SecretStore::new(&dir);
        assert_eq!(store.get_with_builtin("esv-api-key", None), None);
        store.put_with_builtin("esv-api-key", " abc123 ", None).unwrap();
        assert_eq!(store.get_with_builtin("esv-api-key", None).as_deref(), Some("abc123"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("secrets.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        store.put_with_builtin("esv-api-key", "", None).unwrap();
        assert_eq!(store.get_with_builtin("esv-api-key", None), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bundled_key_can_be_disabled_overridden_and_restored() {
        let dir = std::env::temp_dir().join(format!("bible-rs-secrets-builtin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = SecretStore::new(&dir);
        let builtin = Some("bundled-yv-key");

        // Falls back to bundled key by default.
        assert_eq!(store.get_with_builtin("youversion-api-key", builtin).as_deref(), Some("bundled-yv-key"));
        assert_eq!(store.source_with_builtin("youversion-api-key", builtin), ApiKeySource::BuiltIn);

        // User deletes the bundled key -> becomes None (DisabledBuiltIn), does NOT fall back.
        store.put_with_builtin("youversion-api-key", "", builtin).unwrap();
        assert_eq!(store.get_with_builtin("youversion-api-key", builtin), None);
        assert_eq!(store.source_with_builtin("youversion-api-key", builtin), ApiKeySource::DisabledBuiltIn);

        // User enters their own key -> overrides bundled key.
        store.put_with_builtin("youversion-api-key", "my-own-key", builtin).unwrap();
        assert_eq!(store.get_with_builtin("youversion-api-key", builtin).as_deref(), Some("my-own-key"));
        assert_eq!(store.source_with_builtin("youversion-api-key", builtin), ApiKeySource::Custom);

        // User restores built-in key -> bundled key becomes active again.
        store.restore_builtin("youversion-api-key").unwrap();
        assert_eq!(store.get_with_builtin("youversion-api-key", builtin).as_deref(), Some("bundled-yv-key"));
        assert_eq!(store.source_with_builtin("youversion-api-key", builtin), ApiKeySource::BuiltIn);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The Credential Manager round trip, under the tests' own service name.
#[cfg(all(test, windows))]
mod credential_manager_tests {
    use super::*;

    #[test]
    fn keys_left_in_the_file_move_to_the_credential_manager() {
        let dir = std::env::temp_dir().join(format!("bible-rs-secrets-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (moved, cleared) =
            (format!("moved-{}", std::process::id()), format!("cleared-{}", std::process::id()));
        let json = format!(r#"{{"{moved}": "from-the-file", "{cleared}": "old"}}"#);
        std::fs::write(dir.join("secrets.json"), json).unwrap();
        let store = SecretStore::new(&dir);

        assert_eq!(store.get(&moved).as_deref(), Some("from-the-file"));
        assert!(!store.load().contains_key(&moved), "moved out of the file");
        let fresh = SecretStore::new(&std::env::temp_dir().join("bible-rs-secrets-none"));
        assert_eq!(fresh.get(&moved).as_deref(), Some("from-the-file"), "now in the Credential Manager");

        // Clearing a key that is only in the file doesn't let it come back.
        store.put(&cleared, "").unwrap();
        assert_eq!(store.get(&cleared), None);
        assert!(!dir.join("secrets.json").exists(), "the emptied file is removed");

        store.put(&moved, "").unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn credential_manager_round_trip() {
        let store = SecretStore::new(Path::new("unused"));
        let key = format!("round-trip-{}", std::process::id());
        assert_eq!(store.get(&key), None);
        store.put(&key, " abc123 ").unwrap();
        assert_eq!(store.get(&key).as_deref(), Some("abc123"));
        store.put(&key, "").unwrap();
        assert_eq!(store.get(&key), None);
        assert_eq!(store.backend_name(), "Windows Credential Manager");
    }
}

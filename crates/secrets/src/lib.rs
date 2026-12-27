//! Secret references and where their values come from.
//!
//! A spec names a secret by reference (`keychain://<service>/<account>` or
//! `env://<VAR>`), never by value. The daemon resolves references here, hands the
//! values to the egress proxy, and gives the sandbox only [`placeholder`]s.
//!
//! Backends: the macOS Keychain, the Linux Secret Service (GNOME Keyring, KWallet,
//! KeePassXC...) through the same `keychain://` scheme, and the daemon's own
//! environment for `env://` (weaker, intended for CI and tests).

use std::fmt;
use std::str::FromStr;

/// Prefix of every placeholder, so they are easy to recognise in logs and code.
pub const PLACEHOLDER_PREFIX: &str = "agp_placeholder_";

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error(
        "invalid secret reference '{0}' (expected keychain://<service>/<account> or env://<VAR>)"
    )]
    Invalid(String),
    #[error("{0} not found")]
    NotFound(String),
    #[error("{uri}: {reason}")]
    Unavailable { uri: String, reason: String },
    #[error("{0} is read-only: set the variable in the daemon's environment instead")]
    ReadOnly(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SecretRef {
    Keychain { service: String, account: String },
    Env(String),
}

impl FromStr for SecretRef {
    type Err = SecretError;

    fn from_str(s: &str) -> Result<Self, SecretError> {
        let bad = || SecretError::Invalid(s.to_string());
        if let Some(rest) = s.strip_prefix("keychain://") {
            let (service, account) = rest.split_once('/').ok_or_else(bad)?;
            let clean = |x: &str| !x.is_empty() && !x.chars().any(char::is_whitespace);
            if !clean(service) || !clean(account) {
                return Err(bad());
            }
            return Ok(SecretRef::Keychain {
                service: service.into(),
                account: account.into(),
            });
        }
        if let Some(var) = s.strip_prefix("env://") {
            let mut chars = var.chars();
            let first_ok = chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
            if !first_ok || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(bad());
            }
            return Ok(SecretRef::Env(var.into()));
        }
        Err(bad())
    }
}

impl fmt::Display for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretRef::Keychain { service, account } => write!(f, "keychain://{service}/{account}"),
            SecretRef::Env(v) => write!(f, "env://{v}"),
        }
    }
}

/// A secret value. Its `Debug` never prints it.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(String);

impl SecretValue {
    pub fn new(v: impl Into<String>) -> Self {
        SecretValue(v.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue(<redacted>)")
    }
}

/// Where values come from. Blocking: call from a blocking context.
pub trait SecretStore: Send + Sync {
    fn get(&self, r: &SecretRef) -> Result<SecretValue, SecretError>;
    fn set(&self, r: &SecretRef, value: &SecretValue) -> Result<(), SecretError>;

    /// Whether a value is stored, without reading it where the backend
    /// allows: on macOS this asks the keychain for the item's attributes only,
    /// which does not need (or prompt for) access to the secret.
    fn exists(&self, r: &SecretRef) -> Result<bool, SecretError> {
        match self.get(r) {
            Ok(_) => Ok(true),
            Err(SecretError::NotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// The OS keychain for `keychain://`, the process environment for `env://`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemStore;

impl SecretStore for SystemStore {
    fn get(&self, r: &SecretRef) -> Result<SecretValue, SecretError> {
        match r {
            SecretRef::Env(var) => match std::env::var(var) {
                Ok(v) if !v.is_empty() => Ok(SecretValue(v)),
                _ => Err(SecretError::NotFound(r.to_string())),
            },
            SecretRef::Keychain { service, account } => keychain::get(r, service, account),
        }
    }

    fn set(&self, r: &SecretRef, value: &SecretValue) -> Result<(), SecretError> {
        match r {
            SecretRef::Env(_) => Err(SecretError::ReadOnly(r.to_string())),
            SecretRef::Keychain { service, account } => keychain::set(r, service, account, value),
        }
    }

    fn exists(&self, r: &SecretRef) -> Result<bool, SecretError> {
        match r {
            SecretRef::Env(var) => Ok(std::env::var(var).is_ok_and(|v| !v.is_empty())),
            SecretRef::Keychain { service, account } => keychain::exists(r, service, account),
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod keychain {
    use super::*;

    fn entry(r: &SecretRef, service: &str, account: &str) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(service, account).map_err(|e| unavailable(r, e))
    }

    fn unavailable(r: &SecretRef, e: keyring::Error) -> SecretError {
        match e {
            keyring::Error::NoEntry => SecretError::NotFound(r.to_string()),
            e => SecretError::Unavailable {
                uri: r.to_string(),
                reason: reason(&e),
            },
        }
    }

    /// The macOS status code behind a keyring error.
    #[cfg(target_os = "macos")]
    fn os_status(e: &keyring::Error) -> Option<i32> {
        match e {
            keyring::Error::PlatformFailure(e) => e
                .downcast_ref::<security_framework::base::Error>()
                .map(|e| e.code()),
            _ => None,
        }
    }

    /// macOS reports a refused read (errSecAuthFailed) as a wrong user name or
    /// passphrase, so say what to do about it.
    #[cfg(target_os = "macos")]
    fn reason(e: &keyring::Error) -> String {
        const AUTH_FAILED: i32 = -25293; // errSecAuthFailed
        if os_status(e) == Some(AUTH_FAILED) {
            return format!(
                "macOS refused access to this item ({e}). Run `fortling daemon restart` \
                 and allow access when asked, or save the token or key again to replace it"
            );
        }
        e.to_string()
    }

    #[cfg(target_os = "linux")]
    fn reason(e: &keyring::Error) -> String {
        e.to_string()
    }

    pub fn get(r: &SecretRef, service: &str, account: &str) -> Result<SecretValue, SecretError> {
        entry(r, service, account)?
            .get_password()
            .map(SecretValue)
            .map_err(|e| unavailable(r, e))
    }

    pub fn set(
        r: &SecretRef,
        service: &str,
        account: &str,
        v: &SecretValue,
    ) -> Result<(), SecretError> {
        let entry = entry(r, service, account)?;
        let stored = entry.set_password(v.expose());
        // keyring updates an item only if it can read it first, and otherwise
        // adds one. An item this build may not read (saved by an earlier build,
        // say) therefore fails as a duplicate: replace it.
        #[cfg(target_os = "macos")]
        let stored = match stored {
            Err(e) if os_status(&e) == Some(DUPLICATE_ITEM) => {
                delete(r, service, account)?;
                entry.set_password(v.expose())
            }
            other => other,
        };
        stored.map_err(|e| unavailable(r, e))
    }

    #[cfg(target_os = "macos")]
    const DUPLICATE_ITEM: i32 = -25299; // errSecDuplicateItem

    /// A search for one item in the login keychain, where keyring stores it.
    #[cfg(target_os = "macos")]
    fn search(
        service: &str,
        account: &str,
    ) -> Result<security_framework::item::ItemSearchOptions, security_framework::base::Error> {
        use security_framework::item::{ItemClass, ItemSearchOptions};
        use security_framework::os::macos::keychain::{SecKeychain, SecPreferencesDomain};
        let keychain = SecKeychain::default_for_domain(SecPreferencesDomain::User)?;
        let mut search = ItemSearchOptions::new();
        search
            .class(ItemClass::generic_password())
            .keychains(&[keychain])
            .service(service)
            .account(account);
        Ok(search)
    }

    /// Delete an item without reading its value.
    #[cfg(target_os = "macos")]
    fn delete(r: &SecretRef, service: &str, account: &str) -> Result<(), SecretError> {
        search(service, account)
            .and_then(|s| s.delete())
            .map_err(|e| SecretError::Unavailable {
                uri: r.to_string(),
                reason: format!(
                    "could not replace the stored item ({e}); delete it in Keychain Access \
                     and save again"
                ),
            })
    }

    /// macOS: a search for the generic password's attributes only. Without
    /// `kSecReturnData` the keychain does not check the item's access list, so
    /// this never shows the "wants to use your confidential information" prompt.
    #[cfg(target_os = "macos")]
    pub fn exists(r: &SecretRef, service: &str, account: &str) -> Result<bool, SecretError> {
        use security_framework::item::Limit;
        const NOT_FOUND: i32 = -25300; // errSecItemNotFound
        let found = search(service, account).and_then(|mut s| {
            s.load_attributes(true)
                .load_data(false)
                .limit(Limit::Max(1))
                .search()
        });
        match found {
            Ok(items) => Ok(!items.is_empty()),
            Err(e) if e.code() == NOT_FOUND => Ok(false),
            Err(e) => Err(SecretError::Unavailable {
                uri: r.to_string(),
                reason: e.to_string(),
            }),
        }
    }

    /// Linux (Secret Service): reading the item is the only portable check.
    #[cfg(target_os = "linux")]
    pub fn exists(r: &SecretRef, service: &str, account: &str) -> Result<bool, SecretError> {
        match get(r, service, account) {
            Ok(_) => Ok(true),
            Err(SecretError::NotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod keychain {
    use super::*;

    pub fn get(r: &SecretRef, _: &str, _: &str) -> Result<SecretValue, SecretError> {
        Err(SecretError::Unavailable {
            uri: r.to_string(),
            reason: "no keychain backend on this platform".into(),
        })
    }

    pub fn set(r: &SecretRef, _: &str, _: &str, _: &SecretValue) -> Result<(), SecretError> {
        get(r, "", "").map(|_| ())
    }

    pub fn exists(r: &SecretRef, _: &str, _: &str) -> Result<bool, SecretError> {
        get(r, "", "").map(|_| true)
    }
}

/// A fresh, random placeholder: `agp_placeholder_` + 32 hex digits (128 bits), so
/// it cannot be guessed and never collides with real content.
pub fn placeholder() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("OS random source");
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{PLACEHOLDER_PREFIX}{hex}")
}

/// An in-memory store for tests. Counts value reads (`reads`): each would be
/// a keychain prompt on macOS.
#[derive(Debug, Default)]
pub struct MemoryStore(
    std::sync::Mutex<std::collections::HashMap<String, String>>,
    std::sync::atomic::AtomicUsize,
);

impl MemoryStore {
    /// How many times a value was read with `get`.
    pub fn reads(&self) -> usize {
        self.1.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, r: &SecretRef) -> Result<SecretValue, SecretError> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.0
            .lock()
            .unwrap()
            .get(&r.to_string())
            .cloned()
            .map(SecretValue)
            .ok_or_else(|| SecretError::NotFound(r.to_string()))
    }

    fn set(&self, r: &SecretRef, value: &SecretValue) -> Result<(), SecretError> {
        self.0
            .lock()
            .unwrap()
            .insert(r.to_string(), value.expose().to_string());
        Ok(())
    }

    fn exists(&self, r: &SecretRef) -> Result<bool, SecretError> {
        Ok(self.0.lock().unwrap().contains_key(&r.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_references() {
        assert_eq!(
            "keychain://fortling/anthropic-api-key"
                .parse::<SecretRef>()
                .unwrap(),
            SecretRef::Keychain {
                service: "fortling".into(),
                account: "anthropic-api-key".into()
            }
        );
        assert_eq!(
            "env://ANTHROPIC_API_KEY".parse::<SecretRef>().unwrap(),
            SecretRef::Env("ANTHROPIC_API_KEY".into())
        );
        for bad in [
            "sk-ant-literal",
            "keychain://only-service",
            "keychain:///acct",
            "keychain://svc/ ",
            "env://",
            "env://1X",
            "env://A-B",
            "file:///etc/passwd",
        ] {
            assert!(bad.parse::<SecretRef>().is_err(), "{bad}");
        }
        let r: SecretRef = "keychain://a/b/c".parse().unwrap();
        assert_eq!(r.to_string(), "keychain://a/b/c");
    }

    #[test]
    fn env_backend() {
        // SAFETY: test-only, unique variable name.
        unsafe { std::env::set_var("FORTLING_TEST_SECRET_ENV_BACKEND", "v1") };
        let r: SecretRef = "env://FORTLING_TEST_SECRET_ENV_BACKEND".parse().unwrap();
        assert_eq!(SystemStore.get(&r).unwrap().expose(), "v1");
        assert!(matches!(
            SystemStore.get(&"env://FORTLING_TEST_UNSET_X".parse().unwrap()),
            Err(SecretError::NotFound(_))
        ));
        assert!(matches!(
            SystemStore.set(&r, &SecretValue::new("x")),
            Err(SecretError::ReadOnly(_))
        ));
        assert!(SystemStore.exists(&r).unwrap());
        assert!(
            !SystemStore
                .exists(&"env://FORTLING_TEST_UNSET_X".parse().unwrap())
                .unwrap()
        );
        let m = MemoryStore::default();
        assert!(!m.exists(&r).unwrap());
        m.set(&r, &SecretValue::new("v")).unwrap();
        assert!(m.exists(&r).unwrap());
    }

    #[test]
    fn placeholders_are_random_and_recognisable() {
        let (a, b) = (placeholder(), placeholder());
        assert_ne!(a, b);
        assert!(a.starts_with(PLACEHOLDER_PREFIX));
        assert_eq!(a.len(), PLACEHOLDER_PREFIX.len() + 32);
        assert_eq!(
            format!("{:?}", SecretValue::new("sk")),
            "SecretValue(<redacted>)"
        );
    }
}

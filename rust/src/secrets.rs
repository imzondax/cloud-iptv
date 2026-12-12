//! Source passwords outside the database, ported from `lib/services/secrets.dart`.
//!
//! On Windows this is the Flutter app's own store: `flutter_secure_storage.dat`
//! next to the database, a JSON map encrypted for the user with DPAPI. Both
//! apps read and write the same logins.

use std::collections::HashMap;
#[cfg(windows)]
use std::path::PathBuf;

use crate::db::{self, Database};
use crate::models::Source;
use crate::xtream::{LOGIN_PLACEHOLDER, with_login};

/// The plugin's key-value store, read and written whole.
pub trait KeyStore: Send + Sync {
    fn load(&self) -> Result<HashMap<String, String>, ()>;
    fn save(&self, data: &HashMap<String, String>) -> Result<(), ()>;
}

pub struct Secrets(pub Box<dyn KeyStore>);

impl Default for Secrets {
    /// The system store, or none where it is not ported (Linux, until a
    /// libsecret store lands): passwords then stay in the database, as on a
    /// Linux system without a keyring.
    fn default() -> Self {
        #[cfg(windows)]
        if let Some(dir) = Database::app_support_dir() {
            return Self(Box::new(DpapiFile(dir.join("flutter_secure_storage.dat"))));
        }
        Self(Box::new(NoStore))
    }
}

fn key(source_id: i64) -> String {
    format!("source_{source_id}_password")
}

impl Secrets {
    /// The database only holds a password the keychain could not take, so that
    /// copy is the newer one.
    pub fn password(&self, source: &Source) -> Option<String> {
        if source.password.is_some() {
            return source.password.clone();
        }
        // No keychain, or one restored from another device.
        self.0.load().ok()?.remove(&key(source.id))
    }

    /// False when the keychain is unavailable.
    pub fn save_password(&self, source_id: i64, password: Option<&str>) -> bool {
        let Ok(mut data) = self.0.load() else { return false };
        match password {
            Some(p) => data.insert(key(source_id), p.to_string()),
            None => data.remove(&key(source_id)),
        };
        self.0.save(&data).is_ok()
    }

    /// `source` with its password filled in, for the backends.
    pub fn with_password(&self, source: &Source) -> Source {
        Source { password: self.password(source), ..source.clone() }
    }
}

/// `urls` ready for the player: stored Xtream URLs hold [`LOGIN_PLACEHOLDER`]
/// instead of the login.
pub fn playable_urls(db: &Database, secrets: &Secrets, source_id: i64, urls: Vec<String>) -> db::Result<Vec<String>> {
    if !urls.iter().any(|u| u.contains(LOGIN_PLACEHOLDER)) {
        return Ok(urls);
    }
    let source = db.source(source_id)?;
    let password = secrets.password(&source).unwrap_or_default();
    let username = source.username.unwrap_or_default();
    Ok(urls.iter().map(|u| with_login(u, &username, &password)).collect())
}

/// Moves passwords out of the database, with the logins inside stored stream
/// URLs. Runs at each start, and does nothing once they are moved.
pub fn move_logins_to_keychain(db: &Database, secrets: &Secrets) -> db::Result<()> {
    for source in db.all_sources()? {
        let Some(password) = &source.password else { continue };
        if !secrets.save_password(source.id, Some(password)) {
            return Ok(());
        }
        db.forget_login(&source, password)?;
    }
    Ok(())
}

struct NoStore;

impl KeyStore for NoStore {
    fn load(&self) -> Result<HashMap<String, String>, ()> {
        Err(())
    }
    fn save(&self, _: &HashMap<String, String>) -> Result<(), ()> {
        Err(())
    }
}

#[cfg(windows)]
pub struct DpapiFile(pub PathBuf);

#[cfg(windows)]
impl KeyStore for DpapiFile {
    fn load(&self) -> Result<HashMap<String, String>, ()> {
        let encrypted = match std::fs::read(&self.0) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
            Err(_) => return Err(()),
        };
        let plain = dpapi::unprotect(&encrypted)?;
        let json: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&plain).map_err(|_| ())?;
        Ok(json.into_iter().filter_map(|(k, v)| Some((k, v.as_str()?.to_string()))).collect())
    }

    fn save(&self, data: &HashMap<String, String>) -> Result<(), ()> {
        let encrypted = dpapi::protect(&serde_json::to_vec(data).map_err(|_| ())?)?;
        // Written aside then moved, so a crash cannot leave half a file.
        let temp = self.0.with_extension("dat.tmp");
        std::fs::create_dir_all(self.0.parent().ok_or(())?).map_err(|_| ())?;
        std::fs::write(&temp, encrypted).map_err(|_| ())?;
        std::fs::rename(&temp, &self.0).map_err(|_| ())
    }
}

#[cfg(windows)]
mod dpapi {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{HLOCAL, LocalFree};
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CryptProtectData, CryptUnprotectData};

    fn run(
        input: &[u8],
        call: unsafe fn(*const CRYPT_INTEGER_BLOB, *mut CRYPT_INTEGER_BLOB) -> i32,
    ) -> Result<Vec<u8>, ()> {
        let blob_in = CRYPT_INTEGER_BLOB { cbData: input.len() as u32, pbData: input.as_ptr() as *mut u8 };
        let mut blob_out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        // SAFETY: the input blob borrows `input` for the call; the output is
        // allocated by Windows, copied out, then freed with LocalFree.
        unsafe {
            if call(&blob_in, &mut blob_out) == 0 {
                return Err(());
            }
            let out = std::slice::from_raw_parts(blob_out.pbData, blob_out.cbData as usize).to_vec();
            LocalFree(blob_out.pbData as HLOCAL);
            Ok(out)
        }
    }

    pub fn protect(plain: &[u8]) -> Result<Vec<u8>, ()> {
        unsafe fn call(i: *const CRYPT_INTEGER_BLOB, o: *mut CRYPT_INTEGER_BLOB) -> i32 {
            unsafe { CryptProtectData(i, null(), null(), null(), null(), 0, o) }
        }
        run(plain, call)
    }

    pub fn unprotect(encrypted: &[u8]) -> Result<Vec<u8>, ()> {
        unsafe fn call(i: *const CRYPT_INTEGER_BLOB, o: *mut CRYPT_INTEGER_BLOB) -> i32 {
            unsafe { CryptUnprotectData(i, null_mut(), null(), null(), null(), 0, o) }
        }
        run(encrypted, call)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::Mutex;

    /// An in-memory keychain, like `FlutterSecureStorage.setMockInitialValues`.
    #[derive(Default)]
    pub struct MemoryStore(pub Mutex<HashMap<String, String>>);

    impl KeyStore for MemoryStore {
        fn load(&self) -> Result<HashMap<String, String>, ()> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn save(&self, data: &HashMap<String, String>) -> Result<(), ()> {
            *self.0.lock().unwrap() = data.clone();
            Ok(())
        }
    }

    pub fn memory() -> Secrets {
        Secrets(Box::new(MemoryStore::default()))
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_file_round_trips_and_starts_empty() {
        let dir = std::env::temp_dir().join(format!("dpapi_test_{}", std::process::id()));
        let store = DpapiFile(dir.join("flutter_secure_storage.dat"));
        assert!(store.load().unwrap().is_empty());
        let data = HashMap::from([("source_1_password".to_string(), "p/w æøå".to_string())]);
        store.save(&data).unwrap();
        assert!(!std::fs::read(&store.0).unwrap().windows(3).any(|w| w == b"p/w"));
        assert_eq!(store.load().unwrap(), data);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn without_a_keychain_passwords_stay_in_the_database() {
        let secrets = Secrets(Box::new(NoStore));
        assert!(!secrets.save_password(1, Some("p")));
        let db = Database::open_in_memory().unwrap();
        let id = db
            .add_source(&db::NewSource {
                kind: crate::models::BackendType::Xtream,
                name: "X".into(),
                url: "http://x.test".into(),
                username: Some("u".into()),
                password: Some("p".into()),
                epg_url: None,
            })
            .unwrap();
        move_logins_to_keychain(&db, &secrets).unwrap();
        assert_eq!(secrets.password(&db.source(id).unwrap()).as_deref(), Some("p"));
    }
}

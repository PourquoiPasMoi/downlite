//! Remembered logins, encrypted with Windows DPAPI.
//!
//! The file `credentials.json` holds, per server (`host:port`), a blob that
//! only this Windows user on this PC can decrypt (user name and password
//! together). Nothing readable is ever written to `settings.json`,
//! `downloads.json` or an export file. The key `@proxy` holds the proxy login.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// Key of the proxy login (not a possible host name).
pub const PROXY_KEY: &str = "@proxy";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    pub user: String,
    pub password: String,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    entries: BTreeMap<String, String>,
}

pub struct CredStore {
    path: PathBuf,
    entries: Mutex<BTreeMap<String, String>>,
}

impl CredStore {
    pub fn open(path: PathBuf) -> Self {
        let file: File = super::store::load(&path).unwrap_or_default();
        Self { path, entries: Mutex::new(file.entries) }
    }

    fn save(&self, entries: &BTreeMap<String, String>) -> Result<(), String> {
        super::store::save(&self.path, &File { entries: entries.clone() })
            .map_err(|e| format!("Could not save the login: {e}"))
    }

    pub fn set(&self, key: &str, login: &Login) -> Result<(), String> {
        let blob = seal(format!("{}\0{}", login.user, login.password).as_bytes())?;
        let mut entries = self.entries.lock().unwrap();
        entries.insert(key.to_string(), to_hex(&blob));
        self.save(&entries)
    }

    pub fn get(&self, key: &str) -> Option<Login> {
        let hex = self.entries.lock().unwrap().get(key).cloned()?;
        let plain = unseal(&from_hex(&hex)?)?;
        let text = String::from_utf8(plain).ok()?;
        let (user, password) = text.split_once('\0')?;
        Some(Login { user: user.to_string(), password: password.to_string() })
    }

    pub fn has(&self, key: &str) -> bool {
        self.entries.lock().unwrap().contains_key(key)
    }

    pub fn remove(&self, key: &str) {
        let mut entries = self.entries.lock().unwrap();
        if entries.remove(key).is_some() {
            let _ = self.save(&entries);
        }
    }

    /// Every remembered server with its user name (the proxy is not listed).
    pub fn list(&self) -> Vec<(String, String)> {
        let keys: Vec<String> = self.entries.lock().unwrap().keys().filter(|k| *k != PROXY_KEY).cloned().collect();
        keys.into_iter().filter_map(|k| self.get(&k).map(|l| (k, l.user))).collect()
    }
}

fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// Extra bytes mixed into the encryption, so another program's DPAPI blob
/// cannot be swapped in.
const ENTROPY: &[u8] = b"DownLite saved logins v1";

#[cfg(windows)]
fn seal(plain: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB};
    let input = CRYPT_INTEGER_BLOB { cbData: plain.len() as u32, pbData: plain.as_ptr() as *mut u8 };
    let entropy = CRYPT_INTEGER_BLOB { cbData: ENTROPY.len() as u32, pbData: ENTROPY.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: the blobs point at live slices for the duration of the call; the
    // output buffer is allocated by Windows and freed with LocalFree below.
    unsafe {
        let ok = CryptProtectData(&input, std::ptr::null(), &entropy, std::ptr::null(), std::ptr::null(), 0, &mut out);
        if ok == 0 || out.pbData.is_null() {
            return Err("Windows could not encrypt the login".into());
        }
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData as _);
        Ok(bytes)
    }
}

#[cfg(windows)]
fn unseal(blob: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};
    let input = CRYPT_INTEGER_BLOB { cbData: blob.len() as u32, pbData: blob.as_ptr() as *mut u8 };
    let entropy = CRYPT_INTEGER_BLOB { cbData: ENTROPY.len() as u32, pbData: ENTROPY.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: as in `seal`.
    unsafe {
        let ok = CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            &entropy,
            std::ptr::null(),
            std::ptr::null(),
            0,
            &mut out,
        );
        if ok == 0 || out.pbData.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData as _);
        Some(bytes)
    }
}

// Logins are only ever stored with Windows' own encryption: elsewhere nothing is kept.
#[cfg(not(windows))]
fn seal(_plain: &[u8]) -> Result<Vec<u8>, String> {
    Err("Saving logins needs Windows".into())
}

#[cfg(not(windows))]
fn unseal(_blob: &[u8]) -> Option<Vec<u8>> {
    None
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn logins_are_encrypted_on_disk_and_come_back() {
        let dir = std::env::temp_dir().join(format!("downlite-creds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("credentials.json");
        let store = CredStore::open(path.clone());
        let login = Login { user: "alice".into(), password: "correct horse battery staple".into() };
        store.set("files.example.com:443", &login).unwrap();
        store.set(PROXY_KEY, &Login { user: "p".into(), password: "proxy-secret-99".into() }).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        for secret in ["alice", "correct horse", "battery", "proxy-secret-99"] {
            assert!(!text.contains(secret), "{secret} is readable in the file");
        }
        // A new store reads the same file.
        let again = CredStore::open(path.clone());
        assert_eq!(again.get("files.example.com:443"), Some(login));
        assert_eq!(again.get("nope"), None);
        assert_eq!(again.list(), vec![("files.example.com:443".to_string(), "alice".to_string())]);
        again.remove("files.example.com:443");
        assert!(CredStore::open(path.clone()).get("files.example.com:443").is_none());
        // A damaged entry is ignored, not trusted.
        let mut entries = BTreeMap::new();
        entries.insert("x".to_string(), "00ff00ff".to_string());
        std::fs::write(&path, serde_json::to_vec(&File { entries }).unwrap()).unwrap();
        assert_eq!(CredStore::open(path).get("x"), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}

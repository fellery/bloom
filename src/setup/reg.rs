//! A small wrapper over the registry calls the installer needs.
//!
//! Every key lives under HKEY_CURRENT_USER. A `Hive` carries a prefix that is
//! put in front of every path: empty for the real install, and a throwaway
//! key under Software for the tests, so they exercise the same writes without
//! touching the user's real file associations.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_EXPAND_SZ,
    REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RRF_NOEXPAND, RRF_RT_REG_DWORD,
    RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW,
    RegDeleteTreeW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegQueryInfoKeyW, RegSetValueExW,
};

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[derive(Debug, Clone)]
pub struct Hive {
    prefix: String,
}

impl Hive {
    pub fn user() -> Self {
        Self {
            prefix: String::new(),
        }
    }

    #[cfg(test)]
    pub fn scratch(name: &str) -> Self {
        let prefix = format!("Software\\BloomSetupTest\\{name}-{}\\", std::process::id());
        let hive = Self { prefix };
        hive.delete_tree("");
        hive
    }

    fn full(&self, path: &str) -> String {
        if path.is_empty() {
            self.prefix.trim_end_matches('\\').to_owned()
        } else {
            format!("{}{path}", self.prefix)
        }
    }

    pub fn create(&self, path: &str) -> Result<Key, String> {
        let mut key: HKEY = null_mut();
        let err = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                wide(&self.full(path)).as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE,
                null(),
                &mut key,
                null_mut(),
            )
        };
        if err == ERROR_SUCCESS {
            Ok(Key(key))
        } else {
            Err(format!("could not write registry key {path} (error {err})"))
        }
    }

    pub fn open(&self, path: &str) -> Option<Key> {
        let mut key: HKEY = null_mut();
        let err = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                wide(&self.full(path)).as_ptr(),
                0,
                KEY_READ | KEY_WRITE,
                &mut key,
            )
        };
        (err == ERROR_SUCCESS).then_some(Key(key))
    }

    pub fn exists(&self, path: &str) -> bool {
        self.open(path).is_some()
    }

    /// Deletes the key and everything under it. A missing key is not an error.
    pub fn delete_tree(&self, path: &str) {
        let full = self.full(path);
        let full = full.trim_end_matches('\\');
        if full.is_empty() {
            return;
        }
        unsafe {
            RegDeleteTreeW(HKEY_CURRENT_USER, wide(full).as_ptr());
        }
        remove_empty(full);
    }

    /// Deletes the key if it holds no subkeys and no values. A key another
    /// program also writes to, like a file extension's, is therefore safe to
    /// pass: it is only removed once nothing is left in it.
    pub fn remove_if_empty(&self, path: &str) {
        let full = self.full(path);
        let full = full.trim_end_matches('\\');
        let Some(key) = self.open(path) else {
            return;
        };
        let (mut subkeys, mut values) = (0u32, 0u32);
        let err = unsafe {
            RegQueryInfoKeyW(
                key.0,
                null_mut(),
                null_mut(),
                null(),
                &mut subkeys,
                null_mut(),
                null_mut(),
                &mut values,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        drop(key);
        if err == ERROR_SUCCESS && subkeys == 0 && values == 0 {
            remove_empty(full);
        }
    }
}

/// RegDeleteKeyW refuses a key with subkeys but not one with values, so
/// callers check for values first or have just cleared them.
fn remove_empty(full: &str) {
    if !full.is_empty() {
        unsafe {
            RegDeleteKeyW(HKEY_CURRENT_USER, wide(full).as_ptr());
        }
    }
}

#[cfg(test)]
impl Hive {
    /// Every value under path, as "key\\name", for checking that an uninstall
    /// left nothing behind. Empty keys are not counted: a real profile has
    /// the parents (Classes, App Paths, ...) whether Bloom is installed or not.
    pub fn values_under(&self, path: &str) -> Vec<String> {
        use windows_sys::Win32::System::Registry::{RegEnumKeyExW, RegEnumValueW};
        let mut found = Vec::new();
        let Some(key) = self.open(path) else {
            return found;
        };
        let mut name = [0u16; 512];
        for i in 0.. {
            let mut len = name.len() as u32;
            let err = unsafe {
                RegEnumValueW(
                    key.0,
                    i,
                    name.as_mut_ptr(),
                    &mut len,
                    null(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            if err != ERROR_SUCCESS {
                break;
            }
            found.push(format!(
                "{path}\\{}",
                String::from_utf16_lossy(&name[..len as usize])
            ));
        }
        let mut subkeys = Vec::new();
        for i in 0.. {
            let mut len = name.len() as u32;
            let err = unsafe {
                RegEnumKeyExW(
                    key.0,
                    i,
                    name.as_mut_ptr(),
                    &mut len,
                    null(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            if err != ERROR_SUCCESS {
                break;
            }
            subkeys.push(String::from_utf16_lossy(&name[..len as usize]));
        }
        drop(key);
        for sub in subkeys {
            let child = if path.is_empty() {
                sub
            } else {
                format!("{path}\\{sub}")
            };
            found.extend(self.values_under(&child));
        }
        found
    }
}

pub struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

impl Key {
    fn set(&self, name: &str, kind: REG_VALUE_TYPE, data: &[u8]) -> Result<(), String> {
        let err = unsafe {
            RegSetValueExW(
                self.0,
                wide(name).as_ptr(),
                0,
                kind,
                data.as_ptr(),
                data.len() as u32,
            )
        };
        if err == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!(
                "could not write registry value {name} (error {err})"
            ))
        }
    }

    /// Writes a string value; an empty name is the key's default value.
    pub fn set_str(&self, name: &str, value: &str) -> Result<(), String> {
        self.set(name, REG_SZ, bytemuck::cast_slice(&wide(value)))
    }

    pub fn set_expand_str(&self, name: &str, value: &str) -> Result<(), String> {
        self.set(name, REG_EXPAND_SZ, bytemuck::cast_slice(&wide(value)))
    }

    pub fn set_dword(&self, name: &str, value: u32) -> Result<(), String> {
        self.set(name, REG_DWORD, &value.to_le_bytes())
    }

    /// Reads a string value as stored, without expanding %VARIABLES%, and
    /// whether it was stored as an expandable string.
    pub fn get_str(&self, name: &str) -> Option<(String, bool)> {
        let name = wide(name);
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        let mut len = 0u32;
        let mut kind: REG_VALUE_TYPE = 0;
        let err = unsafe {
            RegGetValueW(
                self.0,
                null(),
                name.as_ptr(),
                flags,
                &mut kind,
                null_mut(),
                &mut len,
            )
        };
        if err != ERROR_SUCCESS {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2) + 1];
        len = (buf.len() * 2) as u32;
        let err = unsafe {
            RegGetValueW(
                self.0,
                null(),
                name.as_ptr(),
                flags,
                &mut kind,
                buf.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if err != ERROR_SUCCESS {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some((String::from_utf16_lossy(&buf[..end]), kind == REG_EXPAND_SZ))
    }

    pub fn get_dword(&self, name: &str) -> Option<u32> {
        let mut value = 0u32;
        let mut len = 4u32;
        let err = unsafe {
            RegGetValueW(
                self.0,
                null(),
                wide(name).as_ptr(),
                RRF_RT_REG_DWORD,
                null_mut(),
                (&mut value as *mut u32).cast(),
                &mut len,
            )
        };
        (err == ERROR_SUCCESS).then_some(value)
    }

    pub fn delete_value(&self, name: &str) -> Result<(), String> {
        let err = unsafe { RegDeleteValueW(self.0, wide(name).as_ptr()) };
        if err == ERROR_SUCCESS || err == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!(
                "could not remove registry value {name} (error {err})"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip_and_a_tree_deletes_whole() {
        let hive = Hive::scratch("reg");
        let key = hive.create("A\\B").unwrap();
        key.set_str("", "default").unwrap();
        key.set_expand_str("Path", "%USERPROFILE%\\bin").unwrap();
        key.set_dword("N", 7).unwrap();
        assert_eq!(key.get_str(""), Some(("default".into(), false)));
        assert_eq!(
            key.get_str("Path"),
            Some(("%USERPROFILE%\\bin".into(), true))
        );
        assert_eq!(key.get_dword("N"), Some(7));
        key.delete_value("N").unwrap();
        key.delete_value("N").unwrap();
        assert_eq!(key.get_dword("N"), None);
        drop(key);
        hive.delete_tree("");
        assert!(!hive.exists("A"));
        assert!(!Hive::user().exists(&hive.prefix));
        Hive::user().remove_if_empty("Software\\BloomSetupTest");
    }

    #[test]
    fn a_key_holding_a_value_is_not_removed_as_empty() {
        let hive = Hive::scratch("empty");
        hive.create("Ext\\Sub").unwrap();
        hive.create("Ext")
            .unwrap()
            .set_str("", "other app")
            .unwrap();
        hive.remove_if_empty("Ext");
        assert!(hive.exists("Ext\\Sub"), "a key with subkeys stays");
        hive.remove_if_empty("Ext\\Sub");
        assert!(!hive.exists("Ext\\Sub"));
        hive.remove_if_empty("Ext");
        assert!(hive.exists("Ext"), "a key with a value stays");
        hive.delete_tree("");
        Hive::user().remove_if_empty("Software\\BloomSetupTest");
    }
}

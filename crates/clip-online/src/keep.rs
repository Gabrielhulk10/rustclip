//! Where the session is kept: Windows Credential Manager, encrypted for this user.
//! It never goes in the settings file or in a log.

#[cfg(windows)]
mod system {
    use std::io;

    use windows::core::{HRESULT, PCWSTR, PWSTR};
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn missing(e: &windows::core::Error) -> bool {
        e.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0)
    }

    pub fn load(name: &str) -> io::Result<Option<String>> {
        let name = wide(name);
        let mut found: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `name` ends with zero and outlives the call. On success Windows gives
        // a valid credential, whose bytes are copied before it is freed once.
        unsafe {
            match CredReadW(PCWSTR(name.as_ptr()), CRED_TYPE_GENERIC, 0, &mut found) {
                Err(e) if missing(&e) => return Ok(None),
                other => other?,
            }
            let (blob, size) = ((*found).CredentialBlob, (*found).CredentialBlobSize as usize);
            let bytes = if blob.is_null() { Vec::new() } else { std::slice::from_raw_parts(blob, size).to_vec() };
            CredFree(found.cast());
            Ok(String::from_utf8(bytes).ok())
        }
    }

    pub fn save(name: &str, secret: &str) -> io::Result<()> {
        let (mut name, mut user, mut blob) = (wide(name), wide("session"), secret.as_bytes().to_vec());
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(name.as_mut_ptr()),
            UserName: PWSTR(user.as_mut_ptr()),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // SAFETY: every pointer refers to a buffer above that outlives the call.
        unsafe { CredWriteW(&credential, 0)? };
        Ok(())
    }

    pub fn forget(name: &str) -> io::Result<()> {
        let name = wide(name);
        // SAFETY: `name` ends with zero and outlives the call.
        match unsafe { CredDeleteW(PCWSTR(name.as_ptr()), CRED_TYPE_GENERIC, 0) } {
            Err(e) if missing(&e) => Ok(()),
            other => Ok(other?),
        }
    }
}

/// Elsewhere it is kept as long as the program runs. Used by the tests.
#[cfg(not(windows))]
mod system {
    use std::collections::BTreeMap;
    use std::io;
    use std::sync::{Mutex, MutexGuard};

    static KEPT: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

    fn kept() -> MutexGuard<'static, BTreeMap<String, String>> {
        KEPT.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn load(name: &str) -> io::Result<Option<String>> {
        Ok(kept().get(name).cloned())
    }
    pub fn save(name: &str, secret: &str) -> io::Result<()> {
        kept().insert(name.to_owned(), secret.to_owned());
        Ok(())
    }
    pub fn forget(name: &str) -> io::Result<()> {
        kept().remove(name);
        Ok(())
    }
}

pub use system::{forget, load, save};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_replaces_and_forgets() {
        let name = format!("clip-online test {}", std::process::id());
        assert_eq!(load(&name).unwrap(), None);
        save(&name, "one").unwrap();
        save(&name, "two").unwrap();
        assert_eq!(load(&name).unwrap().as_deref(), Some("two"));
        forget(&name).unwrap();
        forget(&name).unwrap();
        assert_eq!(load(&name).unwrap(), None);
    }
}

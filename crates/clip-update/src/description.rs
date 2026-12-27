//! `update.txt`: a signature on the first line, then the JSON that it signs.

use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::Result;

/// Signed too, so that a signature made for anything else is worth nothing here.
const PURPOSE: &[u8] = b"rustclip update 1\n";
const MAX_BYTES: u64 = 100 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl Version {
    /// Three numbers, such as `0.2.0`.
    pub fn read(text: &str) -> Result<Self> {
        let numbers: Option<Vec<u32>> =
            text.split('.').map(|n| n.parse().ok().filter(|_| n.bytes().all(|b| b.is_ascii_digit()))).collect();
        let numbers = numbers.and_then(|n| n.try_into().ok());
        numbers.map(Self).ok_or_else(|| format!("not a version: {text:?}"))
    }
}

/// An installer that was published.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Description {
    pub version: String,
    /// Its name in the release.
    pub file: String,
    pub bytes: u64,
    pub sha256: String,
}

fn signed(json: &str) -> Vec<u8> {
    [PURPOSE, json.as_bytes()].concat()
}

/// What goes in `update.txt`.
pub fn sign(description: &Description, key: &SigningKey) -> String {
    let json = serde_json::to_string(description).expect("plain fields");
    format!("{}\n{json}", STANDARD.encode(key.sign(&signed(&json)).to_bytes()))
}

impl Description {
    /// Reads `update.txt`. Fails unless `key`, the public one in base64, signed it.
    pub fn read(text: &str, key: &str) -> Result<Self> {
        let key = STANDARD.decode(key.trim()).ok().and_then(|k| k.try_into().ok());
        let key = key.and_then(|k| VerifyingKey::from_bytes(&k).ok()).ok_or("bad public key")?;
        let (signature, json) = text.split_once('\n').ok_or("bad description")?;
        let signature = STANDARD.decode(signature.trim()).ok().and_then(|s| Signature::from_slice(&s).ok());
        let signature = signature.ok_or("bad signature")?;
        key.verify_strict(&signed(json), &signature).map_err(|_| "the description is not signed by us")?;
        let description: Self = serde_json::from_str(json).map_err(|e| format!("bad description: {e}"))?;
        // Signed by us, so only mistakes are left to find.
        Version::read(&description.version)?;
        let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'.';
        if !description.file.bytes().all(plain) || description.bytes > MAX_BYTES {
            return Err("bad description".into());
        }
        Ok(description)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u8) -> (SigningKey, String) {
        let key = SigningKey::from_bytes(&[n; 32]);
        let public = STANDARD.encode(key.verifying_key().as_bytes());
        (key, public)
    }

    fn description() -> Description {
        Description { version: "0.2.0".into(), file: "Ciak-Setup-0.2.0.exe".into(), bytes: 5, sha256: "ab".into() }
    }

    #[test]
    fn versions_are_compared_as_numbers() {
        let v = |t| Version::read(t).unwrap();
        assert!(v("0.10.0") > v("0.9.9") && v("1.0.0") > v("0.10.0") && v("0.2.0") == v("0.2.0"));
        for bad in ["", "1", "1.2", "1.2.3.4", "1.2.x", "1.2.+3", "1.2.-3", "v1.2.3", "1.2.3-beta", "1.2.99999999999"] {
            assert!(Version::read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_our_signature_counts() {
        let (ours, public) = key(1);
        let text = sign(&description(), &ours);
        assert_eq!(Description::read(&text, &public), Ok(description()));
        assert_eq!(Description::read(&text, &format!("{public}\r\n")), Ok(description()));
        assert!(Description::read(&sign(&description(), &key(2).0), &public).is_err());
        assert!(Description::read(&text.replace("0.2.0", "0.3.0"), &public).is_err());
        for bad in ["", "\n", "{}", "AAAA\n{}"] {
            assert!(Description::read(bad, &public).is_err(), "{bad}");
        }
        assert!(Description::read(&text, "").is_err());
    }

    #[test]
    fn a_name_cannot_lead_elsewhere() {
        let (ours, public) = key(1);
        for file in ["../x.exe", "a/b.exe", "a b.exe", "a?b"] {
            let text = sign(&Description { file: file.into(), ..description() }, &ours);
            assert!(Description::read(&text, &public).is_err(), "{file}");
        }
    }
}

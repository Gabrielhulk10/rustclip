//! For who publishes a version. Not part of the app.
//!
//! - `sign new <file>`: makes a key. The secret half goes in `<file>`, the public one is printed, for `key.pub`.
//! - `sign <installer> <version> <file>`: writes `update.txt` in `<file>`. The secret key is in `UPDATE_KEY`.

use std::io::Write;
use std::path::Path;

use base64::{engine::general_purpose::STANDARD, Engine};
use clip_update::{sign, Description, KEY};
use ed25519_dalek::SigningKey;
use sha2::{Digest, Sha256};

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["new", file] => {
            let mut secret = [0; 32];
            getrandom::fill(&mut secret).expect("random numbers");
            // Never over another key: without it no app out there would update any more.
            let mut out = std::fs::File::create_new(file).expect("a new file");
            out.write_all(STANDARD.encode(secret).as_bytes()).expect("the file is written");
            println!("{}", STANDARD.encode(SigningKey::from_bytes(&secret).verifying_key().as_bytes()));
        }
        [installer, version, file] => {
            let secret = std::env::var("UPDATE_KEY").expect("UPDATE_KEY");
            let secret = STANDARD.decode(secret.trim()).ok().and_then(|s| s.try_into().ok());
            let key = SigningKey::from_bytes(&secret.expect("a key made by `sign new`"));
            let bytes = std::fs::read(installer).expect("the installer");
            let name = Path::new(installer).file_name().and_then(|n| n.to_str()).expect("a plain name");
            let description = Description {
                version: version.into(),
                file: name.into(),
                bytes: bytes.len() as u64,
                sha256: Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect(),
            };
            let text = sign(&description, &key);
            // What the apps out there will do. It fails when the secret key is not the one of `key.pub`.
            Description::read(&text, KEY).expect("the apps accept it");
            std::fs::write(file, text).expect("the file is written");
        }
        _ => panic!("see the top of examples/sign.rs"),
    }
}

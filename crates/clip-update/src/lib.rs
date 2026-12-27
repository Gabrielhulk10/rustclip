//! New versions of the app. They are the installers published on GitHub, each with a small signed description:
//! nothing runs unless the description carries our signature and the installer is exactly the one it describes.

mod description;
mod updates;

pub use description::{sign, Description, Version};
pub use updates::{Found, Updates};

pub type Result<T> = std::result::Result<T, String>;

/// The public half of the key that signs the versions, made by `examples/sign.rs`. While it is empty the app never
/// looks for new versions. Only the test of the installer sets the other three, for a server and a key of its own.
pub const KEY: &str = match option_env!("CIAK_TEST_KEY") {
    Some(key) => key,
    None => include_str!("../key.pub"),
};
pub const ADDRESS: &str = match option_env!("CIAK_TEST_ADDRESS") {
    Some(address) => address,
    None => "https://github.com/Gabrielhulk10/rustclip/releases",
};
pub const THIS_VERSION: &str = match option_env!("CIAK_TEST_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

//! Joins the modules. `main.rs` plugs in the Windows ones, the tests plug in fakes.

#[cfg(windows)]
mod com;
mod engine;
mod export;
mod hub;
pub mod log;
#[cfg(windows)]
mod memory;
mod windows;

#[cfg(windows)]
pub use com::keep_com;
pub use engine::{Engine, Files, Message, Modules, Outside};
pub use export::{ExportProgram, Exporter};
pub use hub::Failure;
#[cfg(windows)]
pub use memory::give_back;
pub use windows::Windows;

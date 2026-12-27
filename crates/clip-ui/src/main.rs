//! Window: library, editor and settings. Runs only while it is open.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod montage_page;
mod export;
mod format;
mod list;
mod montage;
mod preferences;
mod preview;
mod shortcut;
mod social;
mod thumbs;
mod windows_api;

use slint::ComponentHandle;

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    let window = Finestra::new()?;
    app::start(&window, &app::target(std::env::args().skip(1)));
    let result = window.run();
    app::stop();
    result
}

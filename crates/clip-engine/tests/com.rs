//! One session after another, each with its own COM, as clip-video does. A crash here ends the whole test program.
//! Only real Windows can fail this: Wine keeps the classes loaded.
#![cfg(windows)]

use windows::core::h;
use windows::Foundation::Metadata::ApiInformation;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

#[test]
fn windows_runtime_classes_survive_the_end_of_a_session() {
    clip_engine::keep_com();
    for _ in 0..3 {
        let session = std::thread::spawn(|| unsafe {
            RoInitialize(RO_INIT_MULTITHREADED).unwrap();
            let found = ApiInformation::IsTypePresent(h!("Windows.Foundation.Uri"));
            RoUninitialize();
            found
        });
        let _ = session.join().unwrap();
    }
}

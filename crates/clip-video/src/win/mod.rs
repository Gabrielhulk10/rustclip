mod capture;
mod convert;
mod device;
mod encoder;
mod events;
mod measure;
mod pipeline;
mod scaling_trial;
mod signal;
mod tonemap;
mod trial;

pub use measure::memory_steps;
pub use pipeline::{diagnostics, tune, GpuVideoPipeline, Tuning};
pub use scaling_trial::shrink_on_gpu;
pub use trial::{encoder_trial, Outcome};

use clip_core::Error;
use windows::Win32::Foundation::E_POINTER;
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR,
};

type WinResult<T> = windows::core::Result<T>;

/// Adds what we were doing to a Windows error, and tells a lost GPU from the rest.
fn explain(doing: &str) -> impl FnOnce(windows::core::Error) -> Error + '_ {
    move |e| {
        let text = format!("{doing}: {} (0x{:08X})", e.message(), e.code().0);
        let lost = [
            DXGI_ERROR_DEVICE_REMOVED,
            DXGI_ERROR_DEVICE_RESET,
            DXGI_ERROR_DEVICE_HUNG,
            DXGI_ERROR_DRIVER_INTERNAL_ERROR,
        ];
        if lost.contains(&e.code()) {
            Error::DeviceLost(text)
        } else {
            Error::Other(text)
        }
    }
}

/// For calls that fill an `Option` and can, in theory, succeed without doing it.
fn filled<T>(value: Option<T>) -> WinResult<T> {
    value.ok_or_else(|| E_POINTER.into())
}

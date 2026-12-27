//! Decoding, encoding and playback through Media Foundation.

mod audio;
mod encode;
mod letters;
mod measure;
mod montage;
mod music;
mod player;
mod speaker;
mod transform;
mod video;

pub use audio::peaks;
pub use encode::{encode_mix, encode_video};
pub use measure::{decoder_pictures, DecoderPictures};
pub use montage::{encode_montage, montage_sound};
pub use music::song_length;
pub use player::{Player, PlayerEvent};
pub use video::{Frame, Thumbnails};

use std::marker::PhantomData;

use clip_core::Error;
use windows::Win32::Foundation::{E_POINTER, HMODULE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Multithread, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET};
use windows::Win32::Media::MediaFoundation::{
    IMFDXGIDeviceManager, MFCreateDXGIDeviceManager, MFShutdown, MFStartup, MFSTARTUP_LITE, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

type WinResult<T> = windows::core::Result<T>;

/// Adds what we were doing to a Windows error, and tells a lost GPU from the rest.
fn explain(doing: &str) -> impl FnOnce(windows::core::Error) -> Error + '_ {
    move |e| {
        let text = format!("{doing}: {} (0x{:08X})", e.message(), e.code().0);
        if [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DEVICE_HUNG].contains(&e.code()) {
            Error::DeviceLost(text)
        } else {
            Error::Unsupported(text)
        }
    }
}

/// For calls that fill an `Option` and can, in theory, succeed without doing it.
fn filled<T>(value: Option<T>) -> WinResult<T> {
    value.ok_or_else(|| E_POINTER.into())
}

/// Media Foundation, ready on this thread. Keep it alive longer than any object that comes from there.
struct Session {
    com: bool,
    /// COM is released on the thread that asked for it.
    _here: PhantomData<*const ()>,
}

impl Session {
    fn start() -> WinResult<Self> {
        // SAFETY: each call has its opposite in `drop`. COM may already be on in another mode, which is fine too.
        unsafe {
            let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            let session = Self { com, _here: PhantomData };
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                std::mem::forget(session);
                if com {
                    CoUninitialize();
                }
                return Err(e);
            }
            Ok(session)
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: see `start`.
        unsafe {
            let _ = MFShutdown();
            if self.com {
                CoUninitialize();
            }
        }
    }
}

/// The GPU, shared by decoder, scaler and encoder, so that frames never leave it.
fn gpu() -> WinResult<IMFDXGIDeviceManager> {
    let mut device = None;
    // SAFETY: the out pointers are local variables.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device = filled(device)?;
        let threads: ID3D11Multithread = windows::core::Interface::cast(&device)?;
        let _ = threads.SetMultithreadProtected(true);
        let (mut token, mut manager) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = filled(manager)?;
        manager.ResetDevice(&device, token)?;
        Ok(manager)
    }
}

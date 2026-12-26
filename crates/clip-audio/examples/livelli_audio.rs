//! Dice quanto è forte il suono di ogni programma e com'è fatta ogni uscita audio. **Non registra niente**: legge gli
//! stessi indicatori di livello che mostra il mixer di Windows, senza aprire nessun flusso audio né il microfono.
//!
//! `livelli_audio [secondi]`, 10 se non si dice altro. Scrive `livelli-audio.txt` accanto al programma.

#[cfg(not(windows))]
fn main() {
    eprintln!("Questo programma funziona solo su Windows.");
}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let seconds = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(10);
    let report = livelli::run(seconds)?;
    println!("{report}");
    std::fs::write(std::env::current_exe()?.with_file_name("livelli-audio.txt"), report)?;
    Ok(())
}

#[cfg(windows)]
mod livelli {
    use std::fmt::Write;
    use std::time::{Duration, Instant};

    use windows::core::{Interface, Result};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioMeterInformation};
    use windows::Win32::Media::Audio::{
        eCapture, eConsole, eRender, IAudioClient, IAudioSessionControl2, IAudioSessionManager2, IMMDevice,
        IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, DEVICE_STATE_ACTIVE, WAVEFORMATEXTENSIBLE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
    };
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };

    struct Session {
        name: String,
        volume: f32,
        muted: bool,
        meter: IAudioMeterInformation,
        peaks: Vec<f32>,
    }

    pub fn run(seconds: u64) -> Result<String> {
        let mut out = String::from("Livelli da 0 a 1. Non è stato registrato niente.\n");
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let names = processes();
            let mut open = Vec::new();
            for (flow, kind) in [(eRender, "uscita"), (eCapture, "microfono")] {
                let default = devices.GetDefaultAudioEndpoint(flow, eConsole).and_then(|d| id(&d)).ok();
                let all = devices.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
                for i in 0..all.GetCount()? {
                    let device = all.Item(i)?;
                    let mark = if id(&device).ok() == default { " (predefinita)" } else { "" };
                    let title = format!(
                        "{kind}{mark}: {}\n{}",
                        name(&device).unwrap_or_else(|_| "senza nome".into()),
                        describe(&device)
                    );
                    let mut sessions = Vec::new();
                    if flow == eRender {
                        sessions = list(&device, &names).unwrap_or_default();
                    }
                    let meter = device.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None).ok();
                    open.push((title, meter.filter(|_| flow == eRender), 0.0_f32, sessions));
                }
            }
            let end = Instant::now() + Duration::from_secs(seconds);
            while Instant::now() < end {
                for (_, meter, peak, sessions) in &mut open {
                    if let Some(meter) = meter {
                        *peak = peak.max(meter.GetPeakValue().unwrap_or(0.0));
                    }
                    for s in sessions {
                        let mut now = vec![0.0; s.peaks.len()];
                        if s.meter.GetChannelsPeakValues(&mut now).is_ok() {
                            s.peaks.iter_mut().zip(now).for_each(|(p, n)| *p = p.max(n));
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            for (title, meter, peak, sessions) in open {
                let _ = write!(out, "\n{title}");
                if meter.is_some() {
                    let _ = writeln!(out, "  livello massimo in {seconds} s: {peak:.4}");
                }
                for Session { name, volume, muted, peaks, .. } in sessions {
                    let muted = if muted { ", muto" } else { "" };
                    let _ = writeln!(out, "  {name}: volume {volume:.2}{muted}, massimo per canale {peaks:.4?}");
                }
            }
        }
        Ok(out)
    }

    unsafe fn describe(device: &IMMDevice) -> String {
        let mut out = String::new();
        if let Ok(client) = device.Activate::<IAudioClient>(CLSCTX_ALL, None) {
            if let Ok(format) = client.GetMixFormat() {
                let f = *format;
                let (channels, rate, bits) = (f.nChannels, f.nSamplesPerSec, f.wBitsPerSample);
                let mask = if f.cbSize >= 22 { (*format.cast::<WAVEFORMATEXTENSIBLE>()).dwChannelMask } else { 0 };
                let _ = writeln!(out, "  formato: {channels} canali (0x{mask:x}), {rate} Hz, {bits} bit");
                CoTaskMemFree(Some(format.cast()));
            }
        }
        if let Ok(volume) = device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
            let _ = writeln!(
                out,
                "  volume di Windows: {:.0}% ({:.1} dB), controlli del dispositivo 0x{:x}",
                volume.GetMasterVolumeLevelScalar().unwrap_or(-1.0) * 100.0,
                volume.GetMasterVolumeLevel().unwrap_or(0.0),
                volume.QueryHardwareSupport().unwrap_or(0),
            );
        }
        out
    }

    unsafe fn list(device: &IMMDevice, names: &[(u32, String)]) -> Result<Vec<Session>> {
        let all = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)?.GetSessionEnumerator()?;
        let mut found = Vec::new();
        for i in 0..all.GetCount()? {
            let session = all.GetSession(i)?;
            let pid = session.cast::<IAudioSessionControl2>()?.GetProcessId().unwrap_or(0);
            let volume: ISimpleAudioVolume = session.cast()?;
            let meter: IAudioMeterInformation = session.cast()?;
            let channels = meter.GetMeteringChannelCount().unwrap_or(0);
            let name = names.iter().find(|(p, _)| *p == pid).map_or("suoni di sistema", |(_, n)| n);
            found.push(Session {
                name: format!("{name} ({pid})"),
                volume: volume.GetMasterVolume()?,
                muted: volume.GetMute()?.as_bool(),
                meter,
                peaks: vec![0.0; channels as usize],
            });
        }
        Ok(found)
    }

    unsafe fn id(device: &IMMDevice) -> Result<String> {
        let id = device.GetId()?;
        let text = id.to_string();
        CoTaskMemFree(Some(id.0.cast()));
        Ok(text?)
    }

    unsafe fn name(device: &IMMDevice) -> Result<String> {
        Ok(device.OpenPropertyStore(STGM_READ)?.GetValue(&PKEY_Device_FriendlyName)?.to_string())
    }

    /// Names only: no process is opened.
    unsafe fn processes() -> Vec<(u32, String)> {
        let mut found = Vec::new();
        let Ok(list) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return found };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(list, &mut entry);
        while more.is_ok() {
            let name = &entry.szExeFile;
            let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            found.push((entry.th32ProcessID, String::from_utf16_lossy(&name[..len])));
            more = Process32NextW(list, &mut entry);
        }
        let _ = CloseHandle(list);
        found
    }
}

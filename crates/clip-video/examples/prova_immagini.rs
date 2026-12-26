//! What the pictures on the graphics card cost in memory, and whether sharing them costs less.
//!
//! It works on pictures made by the program itself, captures nothing and writes only `prova-immagini.txt` next to
//! itself. Each measure runs in a new process. The messages are in Italian, for the person who runs it.

#[cfg(not(windows))]
fn main() {
    eprintln!("Questa prova funziona solo su Windows.");
}

#[cfg(windows)]
fn main() {
    windows_only::main();
}

#[cfg(windows)]
mod windows_only {
    use std::fs::File;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use clip_core::{CaptureTarget, Codec, RateControl, VideoConfig};
    use windows::core::{Interface, Result};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::{
        IDXGIAdapter3, IDXGIDevice, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
    };
    use windows::Win32::System::ProcessStatus::{
        GetPerformanceInfo, GetProcessMemoryInfo, PERFORMANCE_INFORMATION, PROCESS_MEMORY_COUNTERS,
        PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;

    const SIZE: (u32, u32) = (2580, 1080);
    /// Enough for the difference to stand out from what the other programs do meanwhile.
    const PICTURES: usize = 8;
    const SECONDS: u32 = 3;
    /// For one measure.
    const LIMIT: Duration = Duration::from_secs(20);
    const MB: f64 = 1048576.0;

    const RUNS: [&[&str]; 9] = [
        &["immagini", "nv12"],
        &["immagini", "nv12", "condivise"],
        &["immagini", "nv12", "encoder"],
        &["immagini", "bgra"],
        &["immagini", "bgra", "condivise"],
        &["codificatore"],
        &["codificatore", "condivise"],
        // Again, to see how much two equal runs differ.
        &["codificatore"],
        &["codificatore", "condivise"],
    ];

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let has = |word: &str| args.iter().any(|a| a == word);
        if has("codificatore") {
            return encoder(has("condivise"));
        }
        if has("immagini") {
            if let Err(e) = pictures(has("bgra"), has("condivise"), has("encoder")) {
                println!("  errore: {e}");
            }
            return;
        }
        let Ok(exe) = std::env::current_exe() else { return };
        let mut report = String::from("Prova delle immagini: non cattura e non registra nulla. Meno di un minuto.\r\n");
        println!("{report}");
        for run in RUNS {
            let title = format!("=== {} ===", run.join(" "));
            let text = run_alone(&exe, run).unwrap_or_else(|e| format!("  errore: {e}\n"));
            println!("{title}\n{text}");
            report += &format!("\r\n{title}\r\n{}", text.replace('\n', "\r\n"));
        }
        if let Err(e) = std::fs::write(exe.with_file_name("prova-immagini.txt"), report) {
            println!("Non riesco a scrivere il risultato: {e}");
        }
    }

    /// Runs one measure in its own process, and stops it if it takes too long.
    fn run_alone(exe: &Path, args: &[&str]) -> std::io::Result<String> {
        // A file and not a pipe: whatever a stopped process leaves running could keep a pipe open for ever.
        let path = exe.with_file_name("prova-immagini.tmp");
        let mut child = Command::new(exe).args(args).stdin(Stdio::null()).stdout(File::create(&path)?).spawn()?;
        let begin = Instant::now();
        let mut stopped = "";
        while child.try_wait()?.is_none() {
            if begin.elapsed() > LIMIT {
                stopped = "  FERMATA: troppo lenta\n";
                child.kill()?;
                child.wait()?;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let output = std::fs::read(&path)?;
        let _ = std::fs::remove_file(&path);
        Ok(String::from_utf8_lossy(&output).into_owned() + stopped)
    }

    /// In MB: private and physical memory of this process, and memory promised by Windows to all programs. The last
    /// one tells a real saving from a cost that only moves elsewhere.
    #[derive(Clone, Copy)]
    struct Memory {
        private: f64,
        physical: f64,
        system: f64,
    }

    fn memory() -> Memory {
        let mut p = PROCESS_MEMORY_COUNTERS_EX::default();
        let mut s = PERFORMANCE_INFORMATION::default();
        // SAFETY: each structure is passed with its own size. On failure they stay at zero.
        unsafe {
            let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            let _ = GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut p).cast::<PROCESS_MEMORY_COUNTERS>(), size);
            let _ = GetPerformanceInfo(&mut s, size_of::<PERFORMANCE_INFORMATION>() as u32);
        }
        Memory {
            private: p.PrivateUsage as f64 / MB,
            physical: p.WorkingSetSize as f64 / MB,
            system: s.CommitTotal as f64 * s.PageSize as f64 / MB,
        }
    }

    /// The middle of several readings: other programs keep changing the total of the system.
    fn settled() -> Memory {
        let mut all: Vec<Memory> = Vec::new();
        for _ in 0..15 {
            std::thread::sleep(Duration::from_millis(40));
            all.push(memory());
        }
        let middle = |of: fn(&Memory) -> f64| {
            let mut values: Vec<f64> = all.iter().map(of).collect();
            values.sort_by(f64::total_cmp);
            values[values.len() / 2]
        };
        Memory { private: middle(|m| m.private), physical: middle(|m| m.physical), system: middle(|m| m.system) }
    }

    fn pictures(rgb: bool, shared: bool, encoder: bool) -> Result<()> {
        let (mut device, mut context) = (None, None);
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
                Some(&mut context),
            )?;
        }
        let (Some(device), Some(context)) = (device, context) else { return Ok(()) };
        let bind = D3D11_BIND_RENDER_TARGET.0 | if encoder { D3D11_BIND_VIDEO_ENCODER.0 } else { 0 };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: SIZE.0,
            Height: SIZE.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: if rgb { DXGI_FORMAT_B8G8R8A8_UNORM } else { DXGI_FORMAT_NV12 },
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind as u32,
            MiscFlags: if shared { D3D11_RESOURCE_MISC_SHARED.0 as u32 } else { 0 },
            ..Default::default()
        };
        let view = D3D11_RENDER_TARGET_VIEW_DESC {
            Format: if rgb { DXGI_FORMAT_B8G8R8A8_UNORM } else { DXGI_FORMAT_R8_UNORM },
            ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut kept = Vec::new();
        let mut add = || -> Result<()> {
            let (mut texture, mut target) = (None, None);
            // SAFETY: the descriptions are complete and the out pointers are local variables. The picture is written
            // once, so that the graphics card really has it.
            unsafe {
                device.CreateTexture2D(&desc, None, Some(&mut texture))?;
                if let Some(t) = &texture {
                    device.CreateRenderTargetView(t, Some(&view), Some(&mut target))?;
                }
                if let Some(t) = &target {
                    context.ClearRenderTargetView(t, &[0.5; 4]);
                }
                context.Flush();
            }
            kept.push((texture, target));
            Ok(())
        };
        // The first one also pays for what the driver prepares once.
        add()?;
        let (before, card) = (settled(), on_card(&device)?);
        for _ in 0..PICTURES {
            add()?;
        }
        let (after, card_after) = (settled(), on_card(&device)?);
        let each = |a: f64, b: f64| (b - a) / PICTURES as f64;
        println!(
            "  MB per immagine: privati {:.2}, fisici {:.2}, tutto il sistema {:.2}, scheda video {:.2}, memoria del PC \
             usata dalla scheda {:.2}",
            each(before.private, after.private),
            each(before.physical, after.physical),
            each(before.system, after.system),
            each(card.0, card_after.0),
            each(card.1, card_after.1),
        );
        Ok(())
    }

    /// Memory of the graphics card, and of the PC for the graphics card, used by this process.
    fn on_card(device: &ID3D11Device) -> Result<(f64, f64)> {
        // SAFETY: plain queries on live objects.
        unsafe {
            let adapter: IDXGIAdapter3 = device.cast::<IDXGIDevice>()?.GetAdapter()?.cast()?;
            let used = |group| -> Result<f64> {
                let mut info = Default::default();
                adapter.QueryVideoMemoryInfo(0, group, &mut info)?;
                Ok(info.CurrentUsage as f64 / MB)
            };
            Ok((used(DXGI_MEMORY_SEGMENT_GROUP_LOCAL)?, used(DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL)?))
        }
    }

    fn encoder(shared: bool) {
        clip_video::tune(clip_video::Tuning { shared_pictures: shared, ..Default::default() });
        let config = VideoConfig {
            target: CaptureTarget::Monitor(None),
            height: None,
            fps: 60,
            codec: Codec::H264,
            // High enough that the ceiling never acts: only the way of keeping the pictures changes.
            rate: RateControl::Quality { level: 72, max_millibits_per_pixel: 20_000 },
            keyframe_secs: 2,
            show_cursor: false,
        };
        let before = settled();
        let mut after = before;
        let result = clip_video::encoder_trial(&config, SIZE, true, 50, false, SECONDS, &mut || after = memory());
        match result {
            Ok(o) => println!(
                "  {:.0} fotogrammi al secondo, {:.1} ms l'uno, {:.4} bit per pixel, QP {:?}{}\n  MB: privati {:.1}, \
                 fisici {:.1}, aumento di tutto il sistema {:.1}",
                o.fps,
                o.mean_encode_ms,
                o.bits_per_pixel,
                o.qp,
                if o.reordered { ", ORDINE CAMBIATO" } else { "" },
                after.private,
                after.physical,
                after.system - before.system,
            ),
            Err(e) => println!("  errore: {e}"),
        }
    }
}

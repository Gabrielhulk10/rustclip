//! Measures the memory of the player and the pictures that the decoder keeps, on the clips given as arguments. It
//! records nothing. The sound is at zero.
//!
//! `LARGO` and `ALTO` are the size of the picture, as in the window (1280x720). `PAUSA` is how many seconds of pause
//! before the player rests (3).

#[cfg(windows)]
fn main() {
    windows_only::main();
}

#[cfg(windows)]
mod windows_only {
    use std::path::Path;
    use std::sync::mpsc::{channel, Receiver};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    use clip_core::TICKS_PER_SEC;
    use clip_media::{decoder_pictures, DecoderPictures, Player, PlayerEvent};
    use clip_shared::TrackVolume;
    use windows::Win32::System::ProcessStatus::{
        GetPerformanceInfo, GetProcessMemoryInfo, PERFORMANCE_INFORMATION, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;

    /// Enough for the decoder to have all the pictures that it wants.
    const PICTURES: usize = 180;

    pub fn main() {
        let number = |name, usual| std::env::var(name).ok().and_then(|s| s.parse().ok()).unwrap_or(usual);
        let size = (number("LARGO", 1280), number("ALTO", 720));
        let pause = Duration::from_secs(number("PAUSA", 3).into());
        for path in std::env::args().skip(1) {
            // Not the whole path: the result may be shared.
            println!("\n{}", path.rsplit(['/', '\\']).next().unwrap_or(""));
            memory("start");
            if let Err(e) = player(path.as_ref(), size, pause) {
                println!("  FAILED {e}");
            }
            let normal = decoder(path.as_ref(), false);
            let fast = decoder(path.as_ref(), true);
            let same = normal.zip(fast).is_some_and(|(normal, fast)| normal.same_as(&fast));
            println!("  same pictures in the same order: {same}");
        }
    }

    fn player(path: &Path, size: (u32, u32), pause: Duration) -> Result<(), String> {
        let (tx, events) = channel();
        let player = Player::open(path, size, Box::new(move |e| drop(tx.send(e)))).map_err(|e| e.to_string())?;
        picture(&events)?;
        player.set_volumes(&[TrackVolume { track: 0, percent: 0 }]);
        sleep(Duration::from_millis(500));
        memory("player open");
        player.play();
        sleep(Duration::from_secs(4));
        memory("playing");
        player.rest_after(pause);
        player.pause();
        sleep(Duration::from_millis(500));
        memory("paused");
        let start = Instant::now();
        while !player.is_resting() {
            if start.elapsed() > pause + Duration::from_secs(10) {
                return Err("the player does not rest".into());
            }
            sleep(Duration::from_millis(50));
        }
        sleep(Duration::from_secs(1));
        memory("resting");
        events.try_iter().for_each(drop);
        for (what, at) in [("first picture after the rest", TICKS_PER_SEC), ("the next one", 2 * TICKS_PER_SEC)] {
            let start = Instant::now();
            player.seek(at);
            picture(&events)?;
            println!("  {what}: {} ms", start.elapsed().as_millis());
        }
        sleep(Duration::from_millis(500));
        memory("open again");
        drop(player);
        sleep(Duration::from_millis(500));
        memory("closed");
        Ok(())
    }

    fn picture(events: &Receiver<PlayerEvent>) -> Result<(), String> {
        match events.recv_timeout(Duration::from_secs(10)) {
            Ok(PlayerEvent::Frame(_)) => Ok(()),
            Ok(PlayerEvent::Ended) => Err("ended".into()),
            Ok(PlayerEvent::Failed(e)) => Err(e),
            Err(_) => Err("no picture".into()),
        }
    }

    fn decoder(path: &Path, low_latency: bool) -> Option<DecoderPictures> {
        let name = if low_latency { "decoder, low latency" } else { "decoder" };
        match decoder_pictures(path, PICTURES, low_latency, || memory(name)) {
            Ok(p) => {
                let place = if p.on_gpu { "GPU" } else { "processor" };
                println!(
                    "  {name}: {place}, {}x{}, room for {:?} pictures, {} used, first after {} packets, {} read, {} out \
                     of order",
                    p.size.0, p.size.1, p.rooms, p.used, p.before_first, p.count, p.out_of_order
                );
                Some(p)
            }
            Err(e) => {
                println!("  {name}: FAILED {e}");
                None
            }
        }
    }

    /// Of this process, and promised by Windows to the whole system: what a driver moves elsewhere still counts there.
    fn memory(when: &str) {
        let mut own = PROCESS_MEMORY_COUNTERS_EX::default();
        let mut all = PERFORMANCE_INFORMATION::default();
        // SAFETY: writes to local variables of the given sizes. The first call takes the longer structure too.
        let read = unsafe {
            GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut own).cast(), size_of_val(&own) as u32)
                .and_then(|()| GetPerformanceInfo(&mut all, size_of_val(&all) as u32))
        };
        if let Err(e) = read {
            return println!("  {when}: {e}");
        }
        let mb = |bytes: usize| bytes as f64 / 1048576.0;
        println!(
            "  {when:<22} private {:6.1} MB, physical {:6.1} MB, whole system {:8.1} MB",
            mb(own.PrivateUsage),
            mb(own.WorkingSetSize),
            mb(all.CommitTotal * all.PageSize)
        );
    }
}

#[cfg(not(windows))]
fn main() {}

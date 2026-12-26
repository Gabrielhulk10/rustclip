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
    use windows::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
    use windows::Win32::System::ProcessStatus::{
        GetPerformanceInfo, GetProcessMemoryInfo, PERFORMANCE_INFORMATION, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;

    /// Enough for the decoder to have all the pictures that it wants.
    const PICTURES: usize = 180;
    /// Enough to see whether each one leaves something behind.
    const OPENINGS: usize = 6;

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
            for i in 1..=OPENINGS {
                if let Err(e) = open_and_close(path.as_ref(), size) {
                    println!("  FAILED {e}");
                }
                memory(&format!("closed, time {i}"));
            }
            let normal = decoder(path.as_ref(), false);
            let fast = decoder(path.as_ref(), true);
            let same = normal.zip(fast).is_some_and(|(normal, fast)| normal.same_as(&fast));
            println!("  same pictures in the same order: {same}");
            give_back();
            memory("free memory given back");
        }
    }

    fn player(path: &Path, size: (u32, u32), pause: Duration) -> Result<(), String> {
        let (player, events) = open(path, size)?;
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
        wait_for_rest(&player, pause)?;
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
        // Where the peak after a rest comes from: from opening, from going through many pictures, or from playing.
        for (what, at, play) in [("at 0 s", 0, false), ("at 1.9 s", 19 * TICKS_PER_SEC / 10, false), ("play", 0, true)]
        {
            player.pause();
            player.seek(at);
            player.rest_after(Duration::from_millis(500));
            wait_for_rest(&player, Duration::from_millis(500))?;
            sleep(Duration::from_millis(500));
            events.try_iter().for_each(drop);
            player.rest_after(Duration::from_secs(60));
            if play {
                player.play();
            } else {
                player.seek(at);
            }
            let start = Instant::now();
            let mut found = vec![];
            while start.elapsed() < Duration::from_millis(3000) {
                found.push(private());
                sleep(Duration::from_millis(100));
            }
            println!("  private MB every 100 ms after the rest, {what}: {found:.0?}");
        }
        drop(player);
        sleep(Duration::from_millis(500));
        memory("closed");
        Ok(())
    }

    fn wait_for_rest(player: &Player, pause: Duration) -> Result<(), String> {
        let start = Instant::now();
        while !player.is_resting() {
            if start.elapsed() > pause + Duration::from_secs(10) {
                return Err("the player does not rest".into());
            }
            sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    /// The pictures are thrown away at once, or they would be counted too. Only the news that they came is kept.
    fn open(path: &Path, size: (u32, u32)) -> Result<(Player, Receiver<Result<(), String>>), String> {
        let (tx, events) = channel();
        let event = move |event| {
            let news = match event {
                PlayerEvent::Frame(_) => Ok(()),
                PlayerEvent::Ended => Err("ended".into()),
                PlayerEvent::Failed(e) => Err(e),
            };
            let _ = tx.send(news);
        };
        let player = Player::open(path, size, Box::new(event)).map_err(|e| e.to_string())?;
        Ok((player, events))
    }

    fn picture(events: &Receiver<Result<(), String>>) -> Result<(), String> {
        events.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| Err("no picture".into()))
    }

    fn open_and_close(path: &Path, size: (u32, u32)) -> Result<(), String> {
        let (player, events) = open(path, size)?;
        picture(&events)?;
        player.seek(TICKS_PER_SEC);
        picture(&events)?;
        drop(player);
        sleep(Duration::from_millis(500));
        Ok(())
    }

    fn decoder(path: &Path, low_latency: bool) -> Option<DecoderPictures> {
        let name = if low_latency { "decoder, low latency" } else { "decoder" };
        match decoder_pictures(path, PICTURES, low_latency, |step| memory(&format!("{name}: {step}"))) {
            Ok(p) => {
                let place = if p.on_gpu { "GPU" } else { "processor" };
                println!(
                    "  {name}: {place}, {}x{}, room for {:?} pictures, {} used, first after {} packets, {} read, {} out \
                     of order, 8 jumps in {} ms, GPU held by {} at once and by {} after {} ms",
                    p.size.0, p.size.1, p.rooms, p.used, p.before_first, p.count, p.out_of_order,
                    p.jumping.as_millis(), p.left_at_once, p.left, p.leaving.as_millis()
                );
                Some(p)
            }
            Err(e) => {
                println!("  {name}: FAILED {e}");
                None
            }
        }
    }

    /// What was freed but Windows keeps ready for this process. What is left after this is really in use.
    fn give_back() {
        // Version and flags of HEAP_OPTIMIZE_RESOURCES_INFORMATION, which the `windows` crate does not have.
        let how = [1_u32, 0];
        // SAFETY: reads a local variable of the given size.
        let done = unsafe {
            HeapSetInformation(None, HeapOptimizeResources, Some((&raw const how).cast()), size_of_val(&how))
        };
        if let Err(e) = done {
            println!("  giving back: {e}");
        }
    }

    fn private() -> f64 {
        let mut own = PROCESS_MEMORY_COUNTERS_EX::default();
        // SAFETY: writes to a local variable of the given size.
        let _ = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut own).cast(), size_of_val(&own) as u32) };
        own.PrivateUsage as f64 / 1048576.0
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
            "  {when:<36} private {:6.1} MB, physical {:6.1} MB, whole system {:8.1} MB",
            mb(own.PrivateUsage),
            mb(own.WorkingSetSize),
            mb(all.CommitTotal * all.PageSize)
        );
    }
}

#[cfg(not(windows))]
fn main() {}

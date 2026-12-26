//! Plays the clips given as arguments, without sound, and says how many pictures arrive.
#[cfg(windows)]
fn main() {
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};
    use clip_media::{Player, PlayerEvent};
    use clip_shared::TrackVolume;
    let seconds: f32 = std::env::var("SECONDI").ok().and_then(|s| s.parse().ok()).unwrap_or(10.0);
    let side = |name, usual| std::env::var(name).ok().and_then(|s| s.parse().ok()).unwrap_or(usual);
    let size: (u32, u32) = (side("LARGO", 896), side("ALTO", 540));
    std::thread::scope(|scope| {
        for path in std::env::args().skip(1) {
            scope.spawn(move || {
                let (tx, rx) = channel();
                let player = Player::open(path.as_ref(), size, Box::new(move |e| drop(tx.send(e)))).expect("open");
                player.set_volumes(&[TrackVolume { track: 0, percent: 0 }]);
                player.play();
                let (start, mut frames, mut last, mut end) = (Instant::now(), 0, 0, "stopped by the test".to_string());
                while start.elapsed().as_secs_f32() < seconds {
                    match rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(PlayerEvent::Frame(f)) => (frames, last) = (frames + 1, f.pts),
                        Ok(PlayerEvent::Ended) => { end = "end of the clip".into(); break }
                        Ok(PlayerEvent::Failed(e)) => { end = format!("FAILED {e}"); break }
                        Err(_) => {}
                    }
                }
                let name = path.rsplit(['/', '\\']).next().unwrap_or("").to_string();
                println!("{name}: {frames} pictures, at {:.2} s, {end}", last as f64 / 1e7);
            });
        }
    });
}
#[cfg(not(windows))]
fn main() {}

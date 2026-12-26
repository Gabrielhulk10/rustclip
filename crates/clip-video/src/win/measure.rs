//! Switches the pieces of this module on one at a time, for the program that measures memory.

use std::sync::Arc;

use clip_core::{CaptureTarget, Error, Result, TrackId, VideoConfig, TICKS_PER_SEC};

use super::capture::Capture;
use super::convert::Converter;
use super::device::{self, Monitor};
use super::encoder::Encoder;
use super::explain;
use super::pipeline::{open_device, Platform};
use super::signal::{now, Signal, Timer};
use crate::geometry::output_size;
use crate::pacing::Pacer;
use crate::quality::Effort;
use crate::stats::Stats;

const TRACK: TrackId = 0;

/// Calls `step` after each piece. The pictures to compress are black and made here. The screen is captured only if
/// `screen` is true, and what it shows is never compressed nor kept.
pub fn memory_steps(config: &VideoConfig, screen: bool, step: &mut dyn FnMut(&str)) -> Result<()> {
    step("start");
    let platform = Platform::start()?;
    step("Media Foundation");
    let monitor = Monitor::of(&CaptureTarget::Monitor(None))?;
    let adapter = device::adapters(&monitor)?.into_iter().next();
    let adapter = adapter.ok_or_else(|| Error::Unsupported("no graphics card found".into()))?;
    step("list of graphics cards");
    let (device, context) = open_device(&adapter)?;
    step("graphics card opened");

    let area = monitor.area;
    let source = ((area.right - area.left).max(2) as u32, (area.bottom - area.top).max(2) as u32);
    let out = output_size(source, config.height);
    let mut converter =
        Converter::new(&device, &context, out, config.fps, 1.0).map_err(explain("preparing the converter"))?;
    let picture = converter.black().map_err(explain("making a picture"))?;
    let picture = picture.ok_or_else(|| Error::Other("no picture".into()))?;
    step("converter");

    let signal = Arc::new(Signal::new().map_err(explain("making the signal"))?);
    let effort = Effort::new(out, config.fps);
    let mut encoder = Encoder::open(&device, &adapter, config, out, effort, TRACK, &signal)?;
    step("encoder opened");
    let timer = Timer::new().map_err(explain("making the timer"))?;
    let mut stats = Stats::default();
    let (begin, mut packets) = (now(), 0);
    let mut pacer = Pacer::new(begin, config.fps);
    while now() - begin < 3 * TICKS_PER_SEC {
        let t = now();
        if t >= pacer.due() {
            let (pts, _) = pacer.take(t);
            if encoder.has_room() {
                if let Some(copy) = converter.duplicate(&picture).map_err(explain("copying a picture"))? {
                    encoder.submit(copy, pts, pacer.frame_duration());
                }
            }
        }
        encoder.pump(&mut stats, &mut |_| packets += 1)?;
        timer.wait(&signal, encoder.unfinished(), pacer.due()).map_err(explain("waiting"))?;
    }
    step(&format!("3 s encoded ({packets} frames)"));

    if screen {
        let mut capture = Capture::open(&device, &adapter, &config.target, &monitor, config.show_cursor)?;
        let begin = now();
        while now() - begin < 2 * TICKS_PER_SEC {
            capture.look(|_, _| Ok(()))?;
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        step(capture.method());
        drop(capture);
        step("capture closed");
    }
    drop(encoder);
    step("encoder closed");
    drop((picture, converter, context, device, adapter));
    step("graphics card closed");
    drop(platform);
    step("all closed");
    Ok(())
}

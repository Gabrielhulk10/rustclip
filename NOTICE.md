# Code from other projects

This program is licensed under GPL-3.0-only (see `LICENSE`).

Parts are adapted from [Rewind](https://github.com/BioBuch/Rewind) by BioBuch and contributors, GPL-3.0-only,
commit `02d9de7` (v1.7.3).

When you bring in a file, add a line here with the original file, our file and the date, and say at the top of our
file that it was adapted from Rewind.

| Rewind file | Our file | Date |
|---|---|---|
| `src/capture.rs` | `crates/clip-video/src/bitstream.rs`, `pacing.rs`, `win/capture.rs`, `win/convert.rs`, `win/device.rs`, `win/encoder.rs` | 2026-12-25 |
| `src/enhance.rs` | `crates/clip-video/src/win/tonemap.rs` | 2026-12-25 |
| `src/game_detector.rs` | `crates/clip-video/src/win/device.rs` | 2026-12-25 |
| `src/win_ffi.rs` | `crates/clip-video/src/win/signal.rs` | 2026-12-25 |
| `src/ipc.rs` (security and overlapped pipe calls) | `crates/clip-shared/src/pipe.rs` | 2026-12-25 |
| `src/remuxer.rs` (MP4 boxes) | `crates/clip-storage/src/mp4/boxes.rs` | 2026-12-25 |
| `src/remuxer.rs` (Annex B, avcC, hvcC) | `crates/clip-storage/src/mp4/codec.rs` | 2026-12-25 |
| `src/remuxer.rs` (mdat header) | `crates/clip-storage/src/mp4/mod.rs` | 2026-12-25 |
| `src/audio.rs` | `crates/clip-audio/src/windows/stream.rs` | 2026-12-25 |
| `src/remuxer.rs` (AAC) | `crates/clip-audio/src/windows/aac.rs` | 2026-12-25 |
| `src/game_detector.rs` | `crates/clip-system/src/rules.rs`, `games.rs` | 2026-12-25 |
| `src/overlay/mod.rs`, `src/overlay/win32_toast.rs` | `crates/clip-system/src/canvas.rs`, `notify.rs` | 2026-12-25 |
| `src/bin/rewind_daemon.rs` (tray) | `crates/clip-system/src/tray.rs` | 2026-12-25 |
| `src/win_ffi.rs` (`parse_hotkey_combo`, `parse_vk`) | `crates/clip-system/src/keys.rs` | 2026-12-25 |
| `src/win_ffi.rs` (`copy_file_to_clipboard`) | `crates/clip-system/src/clipboard.rs` | 2026-12-25 |
| `src/auto_clip.rs` | `crates/clip-highlights/src/sources/gsi.rs`, `league.rs`, `minecraft.rs` | 2026-12-25 |

//! Works on clips that are already saved.
//!
//! - [`export`] cuts, shrinks and changes volumes. The window and the engine run it through `clip-export.exe`.
//! - [`export_edit`] does the same for a montage: several pieces, texts, music, another shape.
//! - [`Thumbnails`], [`peaks`] and [`Player`] are for the preview in the window. Only on Windows.

mod edit;
mod export;
mod mux;
mod plan;
#[cfg(windows)]
mod win;

pub use edit::{export_edit, montage_kbps};
pub use export::{clip_info, export, ClipInfo};
#[cfg(windows)]
pub use win::{
    decoder_pictures, peaks, song_length, DecoderPictures, Frame, Player, PlayerEvent, Thumbnails,
};

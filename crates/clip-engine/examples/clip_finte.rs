//! Fills a test library with old clips, to try the deletion without touching anybody's own:
//! `clip_finte <folder>`, with LOCALAPPDATA set inside that folder. Refuses any other library.
//! Six files of 300 MB: four automatic clips, one of them a favourite, one saved by hand and one automatic of today.
use std::path::{Path, PathBuf};
use std::time::Duration;

use clip_core::SaveOrigin;
use clip_shared::{paths, Library, NewClip};

fn main() {
    let folder = std::env::args().nth(1).map(PathBuf::from).expect("usage: clip_finte <folder>");
    let folder = std::path::absolute(folder).expect("folder");
    let file = paths::library_file();
    assert!(file.starts_with(&folder), "set LOCALAPPDATA inside {}", folder.display());
    let library = Library::open(&file).expect("library");
    assert!(library.clips().expect("clips").is_empty(), "the library is not empty: use a new folder");
    let clips = folder.join("clip-finte");
    std::fs::create_dir_all(&clips).expect("folder");

    let day = 86_400;
    let now = i64::try_from(std::time::UNIX_EPOCH.elapsed().expect("clock").as_secs()).expect("clock");
    add(&library, &file, &clips.join("a-mano.mp4"), SaveOrigin::Hotkey, now - 40 * day);
    let favourite = add(&library, &file, &clips.join("auto-preferita.mp4"), SaveOrigin::Auto, now - 30 * day);
    library.set_favorite(favourite, true).expect("favourite");
    for (name, days) in [("auto-1.mp4", 20), ("auto-2.mp4", 10), ("auto-3.mp4", 5)] {
        add(&library, &file, &clips.join(name), SaveOrigin::Auto, now - days * day);
    }
    add(&library, &file, &clips.join("auto-oggi.mp4"), SaveOrigin::Auto, now);
    println!("6 clips of 300 MB in {}", clips.display());
}

fn add(library: &Library, file: &Path, path: &Path, origin: SaveOrigin, created: i64) -> i64 {
    std::fs::File::create_new(path).and_then(|f| f.set_len(300 << 20)).expect("file");
    let clip = NewClip {
        path: path.to_owned(),
        game: "Prova".into(),
        duration: Duration::from_secs(30),
        width: 1920,
        height: 1080,
        fps: 60,
        origin,
    };
    let id = library.add(&clip).expect("clip");
    let db = rusqlite::Connection::open(file).expect("library");
    db.execute("UPDATE clips SET created = ?2 WHERE id = ?1", [id, created]).expect("date");
    id
}

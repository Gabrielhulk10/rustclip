use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clip_core::{Error, Result, SaveOrigin};
use rusqlite::{params, Connection, OptionalExtension, Row};

pub(crate) fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn db(e: rusqlite::Error) -> Error {
    Error::Io(format!("library: {e}"))
}

fn millis(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewClip {
    pub path: PathBuf,
    pub game: String,
    pub duration: Duration,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub origin: SaveOrigin,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub id: i64,
    pub path: PathBuf,
    pub title: String,
    pub game: String,
    pub duration: Duration,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bytes: u64,
    /// Seconds since 1970, UTC.
    pub created: i64,
    pub favorite: bool,
    pub origin: SaveOrigin,
    /// How many bookmarks it has. [`Library::bookmarks`] lists them.
    pub bookmarks: u32,
}

/// A moment that the player marked in a long recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    pub id: i64,
    /// From the start of the clip. People press the key just after the moment, so start playing a little earlier.
    pub at: Duration,
    /// What happened, when the app marked it by itself.
    pub label: Option<String>,
}

/// Automatic clips newer than this are never deleted, so that there is time to watch them and keep the good ones.
const KEEP_AUTO: Duration = Duration::from_secs(24 * 3600);

const COLUMNS: &str = "id, path, title, game, duration_ms, width, height, fps, bytes, created, favorite, origin,
    (SELECT COUNT(*) FROM bookmarks b WHERE b.path = clips.path)";

/// The clip list. Engine and window each open it; SQLite keeps the two in step.
pub struct Library {
    conn: Connection,
}

impl Library {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path).map_err(db)?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.busy_timeout(Duration::from_secs(5)).map_err(db)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA cache_size = -512;
             CREATE TABLE IF NOT EXISTS clips (
                 id INTEGER PRIMARY KEY,
                 path TEXT NOT NULL UNIQUE,
                 title TEXT NOT NULL,
                 game TEXT NOT NULL,
                 duration_ms INTEGER NOT NULL,
                 width INTEGER NOT NULL,
                 height INTEGER NOT NULL,
                 fps INTEGER NOT NULL,
                 bytes INTEGER NOT NULL,
                 created INTEGER NOT NULL,
                 favorite INTEGER NOT NULL DEFAULT 0,
                 origin INTEGER NOT NULL,
                 deleted INTEGER
             );
             CREATE INDEX IF NOT EXISTS clips_by_date ON clips (deleted, created DESC);
             -- By path, because a bookmark is written while its recording is not a clip yet.
             CREATE TABLE IF NOT EXISTS bookmarks (
                 id INTEGER PRIMARY KEY,
                 path TEXT NOT NULL,
                 at_ms INTEGER NOT NULL,
                 label TEXT
             );
             CREATE INDEX IF NOT EXISTS bookmarks_by_clip ON bookmarks (path, at_ms);",
        )
        .map_err(db)?;
        Ok(Self { conn })
    }

    /// Adds a finished file, with the bookmarks already made for its path. Its size is read from disk.
    pub fn add(&self, clip: &NewClip) -> Result<i64> {
        let bytes = std::fs::metadata(&clip.path)?.len();
        let title = clip.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        self.conn
            .execute(
                "INSERT INTO clips (path, title, game, duration_ms, width, height, fps, bytes, created, origin)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    clip.path.to_string_lossy(),
                    title,
                    clip.game,
                    millis(clip.duration),
                    clip.width,
                    clip.height,
                    clip.fps,
                    i64::try_from(bytes).unwrap_or(i64::MAX),
                    unix_now(),
                    match clip.origin {
                        SaveOrigin::Hotkey => 0,
                        SaveOrigin::Interface => 1,
                        SaveOrigin::Auto => 2,
                    },
                ],
            )
            .map_err(db)?;
        let id = self.conn.last_insert_rowid();
        // A recording saved after a crash can miss its last seconds.
        self.conn
            .execute(
                "UPDATE bookmarks SET at_ms = MIN(at_ms, ?2) WHERE path = ?1",
                params![clip.path.to_string_lossy(), millis(clip.duration)],
            )
            .map_err(db)?;
        Ok(id)
    }

    /// `path` is the final path of a clip or of a recording that is still running. On return the bookmark is on the
    /// disk, so that even a power cut does not lose it.
    pub fn add_bookmark(&self, path: &Path, at: Duration, label: Option<&str>) -> Result<i64> {
        self.conn.execute_batch("PRAGMA synchronous = FULL").map_err(db)?;
        let added = self.conn.execute(
            "INSERT INTO bookmarks (path, at_ms, label) VALUES (?1, ?2, ?3)",
            params![path.to_string_lossy(), millis(at), label],
        );
        let id = self.conn.last_insert_rowid();
        self.conn.execute_batch("PRAGMA synchronous = NORMAL").map_err(db)?;
        added.map(|_| id).map_err(db)
    }

    /// In order of time.
    pub fn bookmarks(&self, path: &Path) -> Result<Vec<Bookmark>> {
        let mut q = self
            .conn
            .prepare("SELECT id, at_ms, label FROM bookmarks WHERE path = ?1 ORDER BY at_ms, id")
            .map_err(db)?;
        let rows = q.query_map([path.to_string_lossy()], |r| {
            let at = Duration::from_millis(u64::try_from(r.get::<_, i64>(1)?).unwrap_or(0));
            Ok(Bookmark { id: r.get(0)?, at, label: r.get(2)? })
        });
        let rows = rows.map_err(db)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db)
    }

    pub fn remove_bookmark(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM bookmarks WHERE id = ?1", [id]).map_err(db).map(drop)
    }

    /// Newest first, without the deleted ones.
    pub fn clips(&self) -> Result<Vec<Clip>> {
        let mut q = self
            .conn
            .prepare(&format!("SELECT {COLUMNS} FROM clips WHERE deleted IS NULL ORDER BY created DESC, id DESC"))
            .map_err(db)?;
        let rows = q.query_map([], read_clip).map_err(db)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db)
    }

    pub fn latest(&self) -> Result<Option<Clip>> {
        self.conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM clips WHERE deleted IS NULL ORDER BY created DESC, id DESC LIMIT 1"),
                [],
                read_clip,
            )
            .optional()
            .map_err(db)
    }

    pub fn total_bytes(&self) -> Result<u64> {
        self.conn
            .query_row("SELECT COALESCE(SUM(bytes), 0) FROM clips WHERE deleted IS NULL", [], |r| r.get::<_, i64>(0))
            .map(|n| u64::try_from(n).unwrap_or(0))
            .map_err(db)
    }

    /// The automatic clips that [`Library::delete_old_auto_clips`] would delete to bring all the clips under `limit`
    /// bytes, oldest first. Never favourites, clips of the last day, clips saved by hand, or recordings: when those
    /// alone are over the limit, the clips stay over it.
    pub fn old_auto_clips(&self, limit: u64) -> Result<Vec<Clip>> {
        if self.total_bytes()? <= limit {
            return Ok(Vec::new());
        }
        // Files that were moved away or are on an unplugged disk take no space here. Counting them would delete too much.
        let mut clips = self.clips()?;
        clips.retain_mut(|c| match std::fs::metadata(&c.path) {
            Ok(file) => {
                c.bytes = file.len();
                true
            }
            Err(_) => false,
        });
        let mut total: u64 = clips.iter().map(|c| c.bytes).sum();
        let newest = unix_now() - i64::try_from(KEEP_AUTO.as_secs()).unwrap_or(i64::MAX);
        let mut old = Vec::new();
        for clip in clips.into_iter().rev() {
            if total <= limit {
                break;
            }
            if clip.origin == SaveOrigin::Auto && !clip.favorite && clip.created < newest {
                total -= clip.bytes;
                old.push(clip);
            }
        }
        Ok(old)
    }

    /// Deletes their files for good and returns how many. One that cannot be deleted, because it is open somewhere,
    /// stays in the library. Only one thread at a time may do this.
    pub fn delete_old_auto_clips(&self, limit: u64) -> Result<usize> {
        let mut deleted = 0;
        for clip in self.old_auto_clips(limit)? {
            // The window may have made it a favourite, or deleted it, since the list was read.
            let hidden = self
                .conn
                .execute(
                    "UPDATE clips SET deleted = ?2 WHERE id = ?1 AND deleted IS NULL AND favorite = 0 AND origin = 2",
                    params![clip.id, unix_now()],
                )
                .map_err(db)?;
            if hidden == 0 {
                continue;
            }
            if std::fs::remove_file(&clip.path).is_err() {
                self.undo_delete(clip.id)?;
                continue;
            }
            // If this fails, the next purge does it.
            self.forget(clip.id, &clip.path.to_string_lossy())?;
            deleted += 1;
        }
        Ok(deleted)
    }

    fn forget(&self, id: i64, path: &str) -> Result<()> {
        self.conn.execute("DELETE FROM bookmarks WHERE path = ?1", [path]).map_err(db)?;
        self.conn.execute("DELETE FROM clips WHERE id = ?1", [id]).map_err(db)?;
        Ok(())
    }

    /// Changes the title only. The file keeps its name.
    pub fn rename(&self, id: i64, title: &str) -> Result<()> {
        self.set("title", id, title)
    }

    pub fn set_favorite(&self, id: i64, favorite: bool) -> Result<()> {
        self.set("favorite", id, favorite)
    }

    /// Hides the clip. The file stays until [`Library::purge`], so this can be undone.
    pub fn delete(&self, id: i64) -> Result<()> {
        self.set("deleted", id, unix_now())
    }

    pub fn undo_delete(&self, id: i64) -> Result<()> {
        self.set("deleted", id, Option::<i64>::None)
    }

    fn set(&self, column: &str, id: i64, value: impl rusqlite::ToSql) -> Result<()> {
        self.conn
            .execute(&format!("UPDATE clips SET {column} = ?2 WHERE id = ?1"), params![id, value])
            .map_err(db)
            .map(drop)
    }

    /// Removes for good the files of clips deleted at least `older_than` ago. A file in use is tried again next time.
    pub fn purge(&self, older_than: Duration) -> Result<()> {
        let limit = unix_now() - i64::try_from(older_than.as_secs()).unwrap_or(i64::MAX);
        let mut q = self.conn.prepare("SELECT id, path FROM clips WHERE deleted <= ?1").map_err(db)?;
        let rows = q.query_map([limit], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).map_err(db)?;
        let old: Vec<_> = rows.collect::<rusqlite::Result<_>>().map_err(db)?;
        for (id, path) in old {
            let gone = match std::fs::remove_file(&path) {
                Ok(()) => true,
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            };
            if gone {
                self.forget(id, &path)?;
            }
        }
        Ok(())
    }
}

fn read_clip(r: &Row<'_>) -> rusqlite::Result<Clip> {
    let unsigned = |i: usize| r.get::<_, i64>(i).map(|n| u64::try_from(n).unwrap_or(0));
    Ok(Clip {
        id: r.get(0)?,
        path: PathBuf::from(r.get::<_, String>(1)?),
        title: r.get(2)?,
        game: r.get(3)?,
        duration: Duration::from_millis(unsigned(4)?),
        width: r.get(5)?,
        height: r.get(6)?,
        fps: r.get(7)?,
        bytes: unsigned(8)?,
        created: r.get(9)?,
        favorite: r.get(10)?,
        origin: match r.get::<_, i64>(11)? {
            1 => SaveOrigin::Interface,
            2 => SaveOrigin::Auto,
            _ => SaveOrigin::Hotkey,
        },
        bookmarks: r.get(12)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(name: &str) -> (Library, PathBuf) {
        let dir = std::env::temp_dir().join(format!("ciak-lib-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir); // left by a failed run
        std::fs::create_dir_all(&dir).unwrap();
        (Library::open(&dir.join("library.db")).unwrap(), dir)
    }

    fn add(lib: &Library, dir: &Path, name: &str) -> (i64, PathBuf) {
        let path = dir.join(name);
        std::fs::write(&path, vec![0; 1000]).unwrap();
        let clip = NewClip {
            path: path.clone(),
            game: "CS2".into(),
            duration: Duration::from_millis(60_500),
            width: 1920,
            height: 1080,
            fps: 60,
            origin: SaveOrigin::Interface,
        };
        (lib.add(&clip).unwrap(), path)
    }

    #[test]
    fn clips_are_listed_newest_first() {
        let (lib, dir) = library("list");
        add(&lib, &dir, "a.mp4");
        let (b, path) = add(&lib, &dir, "b.mp4");
        lib.rename(b, "Ace").unwrap();
        lib.set_favorite(b, true).unwrap();
        let clips = lib.clips().unwrap();
        assert_eq!(clips.len(), 2);
        let first = &clips[0];
        assert_eq!((first.id, first.title.as_str(), first.favorite), (b, "Ace", true));
        assert_eq!((&first.path, first.bytes, first.origin), (&path, 1000, SaveOrigin::Interface));
        assert_eq!(first.duration, Duration::from_millis(60_500));
        assert_eq!(lib.latest().unwrap().as_ref(), Some(first));
        assert_eq!(lib.total_bytes().unwrap(), 2000);
        drop(lib); // Windows does not delete open files
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn delete_can_be_undone_until_the_purge() {
        let (lib, dir) = library("delete");
        let (id, path) = add(&lib, &dir, "a.mp4");
        lib.delete(id).unwrap();
        assert!(lib.latest().unwrap().is_none());
        lib.purge(Duration::from_secs(60)).unwrap();
        assert!(path.exists());
        lib.undo_delete(id).unwrap();
        assert_eq!(lib.clips().unwrap().len(), 1);
        lib.purge(Duration::ZERO).unwrap();
        assert!(path.exists(), "only deleted clips are purged");
        lib.delete(id).unwrap();
        lib.purge(Duration::ZERO).unwrap();
        assert!(!path.exists());
        drop(lib); // Windows does not delete open files
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bookmarks_wait_for_their_recording_and_end_with_it() {
        let (lib, dir) = library("marks");
        let path = dir.join("a.mp4");
        lib.add_bookmark(&path, Duration::from_secs(70), Some("Uccisione")).unwrap();
        let first = lib.add_bookmark(&path, Duration::from_secs(12), None).unwrap();
        lib.add_bookmark(&dir.join("other.mp4"), Duration::ZERO, None).unwrap();
        let (id, _) = add(&lib, &dir, "a.mp4");
        let marks = lib.bookmarks(&path).unwrap();
        assert_eq!((marks[0].id, marks[0].at, marks[0].label.as_deref()), (first, Duration::from_secs(12), None));
        // The file ended earlier than the bookmark.
        assert_eq!((marks[1].at, marks[1].label.as_deref()), (Duration::from_millis(60_500), Some("Uccisione")));
        assert_eq!(lib.clips().unwrap()[0].bookmarks, 2);
        lib.remove_bookmark(first).unwrap();
        assert_eq!(lib.latest().unwrap().unwrap().bookmarks, 1);
        lib.delete(id).unwrap();
        lib.purge(Duration::ZERO).unwrap();
        assert!(lib.bookmarks(&path).unwrap().is_empty());
        assert_eq!(lib.bookmarks(&dir.join("other.mp4")).unwrap().len(), 1);
        drop(lib); // Windows does not delete open files
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 1000 bytes, saved some hours ago.
    fn add_old(lib: &Library, dir: &Path, name: &str, origin: SaveOrigin, hours: i64) -> (i64, PathBuf) {
        let (id, path) = add(lib, dir, name);
        let origin = if origin == SaveOrigin::Auto { 2 } else { i64::from(origin == SaveOrigin::Interface) };
        lib.set("origin", id, origin).unwrap();
        lib.set("created", id, unix_now() - hours * 3600).unwrap();
        (id, path)
    }

    #[test]
    fn only_old_automatic_clips_make_room() {
        let (lib, dir) = library("room");
        let (_, by_key) = add_old(&lib, &dir, "key.mp4", SaveOrigin::Hotkey, 900);
        let (_, recording) = add_old(&lib, &dir, "recording.mp4", SaveOrigin::Interface, 800);
        let (id, favourite) = add_old(&lib, &dir, "favourite.mp4", SaveOrigin::Auto, 700);
        lib.set_favorite(id, true).unwrap();
        // Added in another order than their dates.
        let (_, second) = add_old(&lib, &dir, "second.mp4", SaveOrigin::Auto, 50);
        let (_, first) = add_old(&lib, &dir, "first.mp4", SaveOrigin::Auto, 60);
        let (_, today) = add_old(&lib, &dir, "today.mp4", SaveOrigin::Auto, 23);
        let there = || [&by_key, &recording, &favourite, &today, &second, &first].map(|p| p.exists());

        assert_eq!(lib.delete_old_auto_clips(6000).unwrap(), 0);
        assert_eq!(lib.old_auto_clips(5999).unwrap().iter().map(|c| &c.path).collect::<Vec<_>>(), [&first]);
        assert_eq!(there(), [true; 6], "the list alone deletes nothing");
        assert_eq!(lib.delete_old_auto_clips(5000).unwrap(), 1);
        assert_eq!(there(), [true, true, true, true, true, false]);
        // Whatever the limit is, the others stay.
        assert_eq!(lib.delete_old_auto_clips(0).unwrap(), 1);
        assert_eq!(lib.delete_old_auto_clips(0).unwrap(), 0);
        assert_eq!(there(), [true, true, true, true, false, false]);
        assert_eq!(lib.clips().unwrap().len(), 4);
        drop(lib); // Windows does not delete open files
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_files_do_not_cost_other_clips() {
        let (lib, dir) = library("moved");
        for name in ["a.mp4", "b.mp4"] {
            let (_, moved) = add_old(&lib, &dir, name, SaveOrigin::Hotkey, 90);
            std::fs::remove_file(moved).unwrap();
        }
        let (_, gone) = add_old(&lib, &dir, "gone.mp4", SaveOrigin::Auto, 80);
        std::fs::remove_file(gone).unwrap();
        let (_, auto) = add_old(&lib, &dir, "auto.mp4", SaveOrigin::Auto, 70);
        assert_eq!(lib.delete_old_auto_clips(1000).unwrap(), 0);
        assert!(auto.exists());
        // The disk may come back.
        assert_eq!(lib.clips().unwrap().len(), 4);
        drop(lib); // Windows does not delete open files
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_clip_that_cannot_be_deleted_stays_in_the_library() {
        let (lib, dir) = library("stuck");
        let (_, path) = add_old(&lib, &dir, "a.mp4", SaveOrigin::Auto, 70);
        // A folder with something in it: `remove_file` refuses it on every system.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(lib.old_auto_clips(0).unwrap().len(), usize::from(std::fs::metadata(&path).unwrap().len() > 0));
        assert_eq!(lib.delete_old_auto_clips(0).unwrap(), 0);
        assert_eq!(lib.clips().unwrap().len(), 1);
        drop(lib); // Windows does not delete open files
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn two_programs_share_the_library() {
        let (lib, dir) = library("shared");
        let other = Library::open(&dir.join("library.db")).unwrap();
        add(&lib, &dir, "a.mp4");
        assert_eq!(other.clips().unwrap().len(), 1);
        drop(other);
        drop(lib); // Windows does not delete open files
        std::fs::remove_dir_all(dir).unwrap();
    }
}

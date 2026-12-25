//! Loads the pictures of the clips in view, on one thread that exists only once there is a real library.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use crate::windows_api;

/// Twice the size of a card on a normal screen would be sharper, but every picture stays in memory.
const WIDTH: i32 = 480;
const HEIGHT: i32 = 270;

pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Default)]
struct Queue {
    wanted: Mutex<Vec<(i32, PathBuf)>>,
    more: Condvar,
}

pub struct Loader(Arc<Queue>);

impl Loader {
    /// `on_loaded` runs on the loader's thread; `None` means that the file has no picture.
    pub fn new(on_loaded: impl Fn(i32, Option<Picture>) + Send + 'static) -> Self {
        let queue = Arc::<Queue>::default();
        let shared = queue.clone();
        std::thread::spawn(move || {
            windows_api::init_com();
            loop {
                let mut wanted = shared.wanted.lock().unwrap_or_else(PoisonError::into_inner);
                while wanted.is_empty() {
                    wanted = shared.more.wait(wanted).unwrap_or_else(PoisonError::into_inner);
                }
                let (id, path) = wanted.remove(0);
                drop(wanted);
                let picture = windows_api::thumbnail(&path, WIDTH, HEIGHT);
                on_loaded(id, picture.map(|(width, height, rgba)| Picture { width, height, rgba }));
            }
        });
        Self(queue)
    }

    /// Replaces what was still waiting: only the clips in view matter.
    pub fn load(&self, clips: Vec<(i32, PathBuf)>) {
        *self.0.wanted.lock().unwrap_or_else(PoisonError::into_inner) = clips;
        self.0.more.notify_one();
    }
}

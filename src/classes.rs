//! reads the class of unreal packages in the background, for the type filters and the search

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
};

use crate::library::File;
use crate::unreal;

/// how often what was read is handed over, each time the library is published again
const BATCH: Duration = Duration::from_secs(2);

/// each file with its class, empty when the package cannot be made sense of
pub type Classes = Vec<(Arc<File>, String)>;

/// reads what is sent to it until the sender is dropped or `stop` is set
pub fn start(
    stop: Arc<AtomicBool>,
    done: impl Fn(Classes) + Send + 'static,
) -> mpsc::Sender<Arc<File>> {
    let (tx, jobs) = mpsc::channel();
    // not joined: a read from a dead network drive can take very long
    thread::spawn(move || work(&jobs, &stop, done));
    tx
}

fn work(jobs: &Receiver<Arc<File>>, stop: &AtomicBool, done: impl Fn(Classes)) {
    // SAFETY: only changes the priority of this thread
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
    while let Ok(first) = jobs.recv() {
        let mut found = Classes::new();
        let mut since = Instant::now();
        for file in std::iter::once(first).chain(jobs.try_iter()) {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            // one that cannot be opened now is tried again at the next start
            let Ok(mut open) = std::fs::File::open(&file.path) else {
                continue;
            };
            let stem = file.name().rsplit_once('.').map_or("", |n| n.0);
            let class = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                unreal::read_from(&mut open, stem).map(|p| p.class).ok()
            }))
            .ok()
            .flatten();
            found.push((file, class.unwrap_or_default()));
            if since.elapsed() >= BATCH {
                done(std::mem::take(&mut found));
                since = Instant::now();
            }
        }
        if !found.is_empty() {
            done(found);
        }
    }
}

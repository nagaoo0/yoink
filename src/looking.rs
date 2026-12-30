//! the window's side of search by look: its button and chip, and the child
//! that looks at the pictures while there is time

use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use rune::{El, icon, text};
use rune_kit::glyphs::CLOSE;
use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, IDLE_PRIORITY_CLASS};
use yoink::library::{File, Hits, Library, Query, SortBy};
use yoink::look::Looks;

use crate::format::grouped;
use crate::state::{Place, State};
use crate::theme;
use crate::widgets::filled_button;

// tinyclip. here and not in the library, which yoink-cli.exe shares and which would carry it too
pub static IMAGE: &[u8] = include_bytes!("../assets/look/image.onnx");
static TEXT: &[u8] = include_bytes!("../assets/look/text.onnx");

/// how many files a ranked list shows
const MOST: usize = 500;
/// the least time between two runs of the worker, which reads through all thumbnails
const AGAIN: Duration = Duration::from_secs(600);
/// after this long without a search the memory for it is given back
const IDLE: Duration = Duration::from_secs(180);

#[derive(Clone, Default)]
pub enum Mode {
    #[default]
    Off,
    Words,
    Like(Arc<File>),
}

pub struct Looking {
    pub mode: Mode,
    pub looks: Arc<Looks>,
    worker: Option<(Child, Receiver<(usize, usize)>)>,
    progress: Option<(usize, usize)>,
    /// there may be pictures the worker has not seen
    pub stale: bool,
    ended: Option<Instant>,
    // none in tests and demo scenes, which start no worker
    exe: Option<PathBuf>,
}

impl Default for Looking {
    fn default() -> Self {
        Looking {
            mode: Mode::Off,
            looks: Arc::new(Looks::new(PathBuf::new(), TEXT)),
            worker: None,
            progress: None,
            stale: true,
            ended: None,
            exe: None,
        }
    }
}

impl Looking {
    pub fn open(&mut self, data_dir: &Path) {
        self.looks = Arc::new(Looks::new(data_dir.to_path_buf(), TEXT));
        self.exe = std::env::current_exe().ok();
    }

    fn stop(&mut self) {
        if let Some((mut child, _)) = self.worker.take() {
            let _ = child.kill();
            let _ = child.wait();
            self.progress = None;
            self.stale = true;
            // cut short, so the next one need not wait
            self.ended = None;
        }
    }
}

/// what a search ranks by
enum By {
    Words { typed: String, saved: String },
    Like(Arc<File>),
}

/// taken along to the search thread
pub struct Ask {
    by: Option<By>,
    looks: Arc<Looks>,
    most: usize,
}

impl Ask {
    pub fn search(&self, lib: &Library, mut query: Query) -> Result<Hits, String> {
        if self.by.is_some() {
            self.looks.forget_after(IDLE);
        }
        let wanted = match &self.by {
            None => return Ok(lib.search(&query)),
            Some(By::Words { typed, saved }) => {
                query.text.clone_from(saved);
                self.looks.words(typed)?
            }
            Some(By::Like(file)) => self.looks.like(file)?,
        };
        let mut hits = lib.search(&query);
        if query.sort.by != SortBy::Relevance {
            let best = self.looks.rank(hits.files.clone(), &wanted, self.most);
            let best: HashSet<*const File> = best.iter().map(Arc::as_ptr).collect();
            hits.files.retain(|f| best.contains(&Arc::as_ptr(f)));
            return Ok(hits);
        }
        // the file asked about comes first, even before its copies
        let own = match &self.by {
            Some(By::Like(file)) => hits.files.iter().find(|f| f.path == file.path).cloned(),
            _ => None,
        };
        hits.files = self.looks.rank(hits.files, &wanted, self.most);
        if let Some(own) = own {
            hits.files.retain(|f| f.path != own.path);
            hits.files.insert(0, own);
            hits.files.truncate(self.most);
        }
        Ok(hits)
    }
}

impl State {
    /// whether the list is ranked by look
    pub fn look_showing(&self) -> bool {
        match self.looking.mode {
            Mode::Off => false,
            Mode::Words => !self.query.text.trim().is_empty(),
            Mode::Like(_) => true,
        }
    }

    pub fn similar_to(&self) -> Option<&Arc<File>> {
        match &self.looking.mode {
            Mode::Like(file) => Some(file),
            _ => None,
        }
    }

    pub fn look_ask(&self) -> Ask {
        let by = match &self.looking.mode {
            Mode::Words if self.look_showing() => {
                // a saved search keeps its own words as a filter
                let saved = match self.place {
                    Place::Collection(id) => self.collection(id).and_then(|c| c.query.as_ref()),
                    _ => None,
                };
                Some(By::Words {
                    typed: self.query.text.clone(),
                    saved: saved.map_or_else(String::new, |q| q.text.clone()),
                })
            }
            Mode::Like(file) => Some(By::Like(file.clone())),
            _ => None,
        };
        // the git filter comes after the search, so it needs all of them
        let most = if self.git_filter.is_some() {
            usize::MAX
        } else {
            MOST
        };
        Ask {
            by,
            looks: self.looking.looks.clone(),
            most,
        }
    }

    pub fn toggle_look(&mut self) {
        self.looking.mode = match self.looking.mode {
            Mode::Words => Mode::Off,
            _ => Mode::Words,
        };
        self.query_changed();
    }

    pub fn find_similar(&mut self, file: Arc<File>) {
        // a description would now filter by name and hide everything
        if matches!(self.looking.mode, Mode::Words) {
            self.query.clear();
        }
        self.looking.mode = Mode::Like(file);
        self.browse.search_sort = None;
        self.query_changed();
    }

    /// whether there was a "similar to" to end; the caller searches again
    pub fn drop_similar(&mut self) -> bool {
        let similar = self.similar_to().is_some();
        if similar {
            self.looking.mode = Mode::Off;
        }
        similar
    }

    /// takes in what the worker says, and starts or stops the worker
    pub fn poll_looking(&mut self) -> bool {
        let mut changed = false;
        let looking = &mut self.looking;
        if let Some((child, lines)) = &mut looking.worker {
            loop {
                match lines.try_recv() {
                    Ok(progress) => looking.progress = Some(progress),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        let _ = child.wait();
                        looking.worker = None;
                        looking.progress = None;
                        looking.ended = Some(Instant::now());
                        break;
                    }
                }
                changed = true;
            }
        }
        let busy = self.thumbs.as_ref().and_then(|t| t.progress()).is_some();
        looking.stale |= busy;
        if self.background.paused() {
            looking.stop();
        } else if looking.stale
            && looking.worker.is_none()
            && self.loaded
            && looking.ended.is_none_or(|at| at.elapsed() >= AGAIN)
        {
            self.start_looking();
        }
        changed
    }

    fn start_looking(&mut self) {
        let looking = &mut self.looking;
        let (Some(exe), Some(dir)) = (&looking.exe, &self.data_dir) else {
            return;
        };
        looking.stale = false;
        let child = Command::new(exe)
            .arg("--look-worker")
            .arg(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | IDLE_PRIORITY_CLASS)
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(e) => {
                self.error = Some(format!("Could not start looking at pictures: {e}"));
                return;
            }
        };
        let job = yoink::thumbs::worker::job();
        // SAFETY: both handles are live
        unsafe { AssignProcessToJobObject(job as _, child.as_raw_handle() as _) };
        let Some(stdout) = child.stdout.take() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let waker = self.waker.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let Some((done, total)) = line.split_once(' ') else {
                    continue;
                };
                if let (Ok(done), Ok(total)) = (done.parse(), total.parse()) {
                    let _ = tx.send((done, total));
                    waker.iter().for_each(|wake| wake());
                }
            }
            // gone before the window wakes, so that it sees the end
            drop(tx);
            waker.iter().for_each(|wake| wake());
        });
        looking.worker = Some((child, rx));
    }
}

pub fn button(s: &State) -> El {
    let on = matches!(s.looking.mode, Mode::Words);
    filled_button("by-look", "By look")
        .checked(on)
        .h(theme::SEARCH_H)
        .px(theme::GAP_WIDE)
        .fill(if on { theme::hover() } else { theme::control() })
        .on_press(State::toggle_look)
}

/// in the filter bar while files are ranked by another
pub fn chip(s: &State) -> Option<El> {
    let name = s.similar_to()?.name().to_owned();
    let label = format!("Similar to {name}");
    let chip = crate::toolbar::chip("similar".into(), &format!("Remove {label}"), true)
        .child(
            text(label.clone())
                .max_w(theme::TAG_CHIP_MAX_W)
                .truncate_middle()
                .help_when_truncated(label)
                .font(theme::LABEL)
                .color(theme::window()),
        )
        .child(icon(&CLOSE, theme::ICON_SMALL).color(theme::window()));
    Some(chip.on_press(|s: &mut State| {
        s.drop_similar();
        s.query_changed();
    }))
}

/// in the status bar
pub fn status(s: &State) -> Option<El> {
    let (done, total) = s.looking.progress?;
    let progress = format!("Looked at {} of {} pictures", grouped(done), grouped(total));
    let line = text(progress)
        .font(theme::CAPTION)
        .shrink()
        .min_w(0.0)
        .truncate_middle();
    Some(line.key("looks").color(theme::text_dim()))
}

/// the demo library, similar to one of its files
pub fn scene(s: &mut State) {
    crate::demo::demo(s);
    s.looking.mode = Mode::Like(s.hits[0].clone());
    s.looking.progress = Some((1_200, 90_000));
}

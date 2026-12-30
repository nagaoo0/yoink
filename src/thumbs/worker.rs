//! makers run in a child process, so that one bad file cannot take the app with it.
//! the parent writes a path per line, the child answers each with a status byte,
//! a u32 length and that many bytes: the encoded picture or the reason as text.
//! a line `<side><tab><path>` asks for a large picture instead, answered with raw rgba
//! and after it its width and height and those of the file, as u32.
//! a line `measure<tab><path>` asks what a model holds, answered with json

use std::io::{self, BufRead, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use super::measure::Measured;
use crate::packed;

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, GetCurrentThread, GetProcessTimes,
    IDLE_PRIORITY_CLASS, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};

/// per child
const MEMORY: usize = 4 << 30;
const PICTURE: u8 = 0;
const FAILED: u8 = 1;
const UNAVAILABLE: u8 = 2;
/// in place of a side length, for a model to be measured
const MEASURE: &str = "measure";
/// tells a child that nobody is waiting at the screen for its work
const BACKGROUND: &str = "--background";
const UNREADABLE_NAME: &str = "the file name has characters that cannot be read";

#[derive(Debug)]
pub enum Answer {
    Picture(Vec<u8>),
    Failed(String),
    /// nothing is known about the file, so this is not worth remembering
    Unavailable(String),
}

/// the child end, run by `--thumb-worker`
pub fn serve() {
    quiet_crashes();
    // low disk and memory priority too. of the thread, not the process: in that mode windows
    // also keeps the working set tiny, and a large picture would page all the way
    if std::env::args().any(|a| a == BACKGROUND) {
        // SAFETY: only changes the priority of the calling thread
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
    }
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        // no path on windows holds a tab
        let (what, path) = line.split_once('\t').unwrap_or(("", &line));
        let (status, payload) = answer(Path::new(path), what);
        let sent = out
            .write_all(&[status])
            .and_then(|()| out.write_all(&(payload.len() as u32).to_le_bytes()))
            .and_then(|()| out.write_all(&payload))
            .and_then(|()| out.flush());
        if sent.is_err() {
            break;
        }
    }
}

/// a crash should end the process, not wait behind a dialog
pub(crate) fn quiet_crashes() {
    // SAFETY: only sets a flag of this process
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX) };
}

fn answer(path: &Path, what: &str) -> (u8, Vec<u8>) {
    // a drive that is gone or a file another program has locked
    let readable = || {
        std::fs::File::open(
            path.to_str()
                .map_or(path, |p| Path::new(packed::container(p))),
        )
        .and_then(|mut f| f.read(&mut [0]))
        .is_ok()
    };
    let unavailable = || (UNAVAILABLE, b"could not open the file".to_vec());
    if !readable() {
        return unavailable();
    }
    let real = match packed::open(path) {
        Ok(real) => real,
        Err(e) if e.kind() == io::ErrorKind::StorageFull => {
            return (UNAVAILABLE, e.to_string().into_bytes());
        }
        Err(e) => return (FAILED, e.to_string().into_bytes()),
    };
    let path = real.path();
    let made = if what == MEASURE {
        super::measure::measure(path)
            .and_then(|m| serde_json::to_vec(&m).map_err(|e| e.to_string()))
    } else if let Ok(side) = what.parse() {
        large(path, side)
    } else {
        super::make(path).and_then(super::picture::encode)
    };
    match made {
        Ok(picture) => (PICTURE, picture),
        Err(_) if !readable() => unavailable(),
        Err(reason) => (FAILED, reason.into_bytes()),
    }
}

fn large(path: &Path, side: u32) -> Result<Vec<u8>, String> {
    let (image, [width, height]) = super::picture::picture(path, side)?;
    let sizes = [image.width(), image.height(), width, height];
    let mut bytes = image.into_raw();
    bytes.reserve_exact(16);
    bytes.extend(sizes.iter().flat_map(|n| n.to_le_bytes()));
    Ok(bytes)
}

/// the parent end: one child, restarted when it dies
pub struct Worker {
    exe: PathBuf,
    /// of processor time: a child below normal priority can wait long for its turn
    timeout: Duration,
    /// on the clock, for a busy machine or a slow drive
    pub patience: Duration,
    /// for work nobody is waiting at the screen for
    background: bool,
    child: Option<(Child, ChildStdin, Receiver<Answer>)>,
}

impl Worker {
    pub fn new(exe: PathBuf, timeout: Duration) -> Worker {
        Worker {
            exe,
            timeout,
            patience: timeout * 10,
            background: false,
            child: None,
        }
    }

    pub fn background(mut self) -> Worker {
        self.background = true;
        self
    }

    pub fn make(&mut self, path: &str) -> Answer {
        if path.contains(['\n', '\r', '\t']) {
            return Answer::Failed(UNREADABLE_NAME.into());
        }
        self.ask(path)
    }

    /// `Answer::Picture` holds what `large` wrote
    pub fn picture(&mut self, path: &str, side: u32) -> Answer {
        if path.contains(['\n', '\r', '\t']) {
            return Answer::Failed(UNREADABLE_NAME.into());
        }
        self.ask(&format!("{side}\t{path}"))
    }

    /// what a model holds, or why it cannot be read. none says nothing about
    /// the file, so it is not worth remembering
    pub fn measure(&mut self, path: &str) -> Option<Result<Measured, String>> {
        if path.contains(['\n', '\r', '\t']) {
            return Some(Err(UNREADABLE_NAME.into()));
        }
        match self.ask(&format!("{MEASURE}\t{path}")) {
            Answer::Picture(json) => serde_json::from_slice(&json).ok().map(Ok),
            Answer::Failed(reason) => Some(Err(reason)),
            Answer::Unavailable(_) => None,
        }
    }

    fn ask(&mut self, line: &str) -> Answer {
        // twice: a child that died while idle says nothing about this file
        for _ in 0..2 {
            if self.child.is_none() {
                self.child = spawn(&self.exe, self.background).ok();
            }
            let Some((child, stdin, answers)) = &mut self.child else {
                break;
            };
            if writeln!(stdin, "{line}").is_err() {
                self.stop();
                continue;
            }
            let (started, used) = (Instant::now(), cpu_time(child));
            let answer = loop {
                match answers.recv_timeout(Duration::from_millis(200)) {
                    Ok(answer) => return answer,
                    Err(RecvTimeoutError::Disconnected) => {
                        break Answer::Failed("crashed or ran out of memory".into());
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
                if cpu_time(child).saturating_sub(used) > self.timeout {
                    break Answer::Failed("took too long".into());
                }
                // waiting without working says nothing about the file, so try again later
                if started.elapsed() > self.patience {
                    break Answer::Unavailable("no answer yet, will be tried again".into());
                }
            };
            self.stop();
            return answer;
        }
        Answer::Unavailable("could not start the thumbnail process".into())
    }

    /// ends the child, the next request starts another
    pub fn stop(&mut self) {
        if let Some((mut child, ..)) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn(exe: &Path, background: bool) -> io::Result<(Child, ChildStdin, Receiver<Answer>)> {
    let priority = if background {
        IDLE_PRIORITY_CLASS
    } else {
        BELOW_NORMAL_PRIORITY_CLASS
    };
    let mut child = Command::new(exe)
        .arg("--thumb-worker")
        .args(background.then_some(BACKGROUND))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | priority)
        .spawn()?;
    // SAFETY: both handles are live
    unsafe { AssignProcessToJobObject(job() as _, child.as_raw_handle() as _) };
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(io::Error::other("no pipes"));
    };
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut stdout = stdout;
        while let Ok(answer) = read(&mut stdout) {
            if tx.send(answer).is_err() {
                break;
            }
        }
    });
    Ok((child, stdin, rx))
}

/// processor time the child has used so far
fn cpu_time(child: &Child) -> Duration {
    let mut times = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: a live handle and four values for windows to write
    unsafe { GetProcessTimes(child.as_raw_handle() as _, created, exited, kernel, user) };
    // in ticks of 100 ns
    let ticks = |t: &FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
}

fn read(from: &mut ChildStdout) -> io::Result<Answer> {
    let mut head = [0; 5];
    from.read_exact(&mut head)?;
    let [status, length @ ..] = head;
    let length = u64::from(u32::from_le_bytes(length));
    // a large picture is read without growing into twice its size
    let mut payload = Vec::with_capacity(length.min(512 << 20) as usize);
    if from.take(length).read_to_end(&mut payload)? as u64 != length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    Ok(match status {
        PICTURE => Answer::Picture(payload),
        FAILED => Answer::Failed(text(payload)),
        _ => Answer::Unavailable(text(payload)),
    })
}

// one job for all children: windows ends them when this process does, however it does
pub fn job() -> usize {
    static JOB: OnceLock<usize> = OnceLock::new();
    // SAFETY: the info is a live value of the size passed
    *JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        limits.ProcessMemoryLimit = MEMORY;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        );
        job as usize
    })
}

/// the most memory one child has held, and all of them together
pub fn peak_memory() -> (usize, usize) {
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: windows writes at most the size passed into a live value
    unsafe {
        QueryInformationJobObject(
            job() as _,
            JobObjectExtendedLimitInformation,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            std::ptr::null_mut(),
        );
    }
    (info.PeakProcessMemoryUsed, info.PeakJobMemoryUsed)
}

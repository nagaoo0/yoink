//! usd and alembic files turned into glb by the installed blender,
//! and a middle frame of videos that windows cannot read.
//! one hidden blender stays running and is handed one file after another.
//! it runs at low integrity, so windows itself keeps it from writing beside them

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetVolumeInformationW, GetVolumePathNameW,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, GetProcessTimes, IDLE_PRIORITY_CLASS,
};

const SCRIPT: &str = include_str!("blender.py");
const MEMORY: usize = 8 << 30;
const IDLE: Duration = Duration::from_secs(60);
// so that leaks cannot build up
const FILES_PER_START: u32 = 200;
/// a file is too slow once this much time has passed, on the clock and on the processor
const LIMIT: Duration = Duration::from_secs(60);
/// gives up without blaming the file: a busy machine or a slow drive
const PATIENCE: Duration = Duration::from_secs(600);
// seen to take over a minute on a busy machine
const STARTUP: Duration = Duration::from_secs(300);
/// an alembic file is copied before blender sees it
const LARGEST_COPY: u64 = 4 << 30;
// from the windows headers
const DRIVE_REMOTE: u32 = 4;
const FILE_PERSISTENT_ACLS: u32 = 8;

#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// about this file, worth remembering
    File(String),
    /// blender could not be used this time, says nothing about the file
    Unavailable(String),
    /// blender did not get as far as ready
    Start(String),
}

pub struct Blender {
    exe: PathBuf,
    folder: PathBuf,
    session: Option<Session>,
}

struct Session {
    child: Child,
    stdin: ChildStdin,
    answers: Receiver<String>,
    files: u32,
    used: Instant,
    // closing it makes windows end the child, also when this process dies
    _job: OwnedHandle,
}

impl Blender {
    /// `folder` is ours, for the script and the temporary model
    pub fn new(exe: PathBuf, folder: &Path) -> Blender {
        // the child runs in another directory
        let folder = std::path::absolute(folder).unwrap_or_else(|_| folder.into());
        Blender {
            exe,
            folder,
            session: None,
        }
    }

    /// the model as a glb, or a middle frame as a png, in our folder until the next call
    pub fn convert(&mut self, path: &Path) -> Result<PathBuf, Failure> {
        if !readable(path) {
            return Err(unreadable());
        }
        guarded(path)?;
        // alembic needs no other file, so blender gets a copy and never learns where from
        let copied = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("abc"));
        if copied && fs::metadata(path).map_err(|_| unreadable())?.len() > LARGEST_COPY {
            return Err(Failure::File("too large".into()));
        }
        let source = if copied {
            self.folder.join("low").join("source.abc")
        } else {
            path.into()
        };
        let result = self.ask(path, &source, copied);
        if copied {
            let _ = fs::remove_file(source);
        }
        result
    }

    fn ask(&mut self, path: &Path, source: &Path, copied: bool) -> Result<PathBuf, Failure> {
        let name = if is_video(path) {
            "frame.png"
        } else {
            "model.glb"
        };
        let result = self.folder.join("low").join(name);
        let text = source
            .to_str()
            .ok_or_else(|| Failure::File("the file name cannot be opened".into()))?;
        let request = format!("{text}\t{}\n", result.display());

        // twice: a blender that died while idle says nothing about this file
        for _ in 0..2 {
            let session = match &mut self.session {
                Some(session) => session,
                none => none.insert(start(&self.exe, &self.folder, SCRIPT)?),
            };
            if !matches!(session.child.try_wait(), Ok(None)) {
                self.stop();
                continue;
            }
            // only now: a start empties the folder
            let _ = fs::remove_file(&result);
            if copied {
                fs::copy(path, source)
                    .map_err(|e| Failure::Unavailable(format!("could not copy the file: {e}")))?;
            }
            if session.stdin.write_all(request.as_bytes()).is_err() {
                self.stop();
                continue;
            }
            let answer = wait(session, LIMIT, PATIENCE);
            session.files += 1;
            session.used = Instant::now();
            if answer.is_err() || session.files >= FILES_PER_START {
                self.stop();
            }
            return match answer {
                Ok(answer) if answer == "ok" => Ok(result),
                Err(failure) => Err(failure),
                Ok(_) if !readable(path) => Err(unreadable()),
                Ok(answer) => Err(Failure::File(
                    answer.strip_prefix("err ").unwrap_or(&answer).into(),
                )),
            };
        }
        Err(Failure::Unavailable("Blender stopped unexpectedly".into()))
    }

    /// to be called now and then: ends a blender that has had nothing to do
    pub fn rest(&mut self) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.used.elapsed() >= IDLE)
        {
            self.stop();
        }
    }

    fn stop(&mut self) {
        if let Some(mut session) = self.session.take() {
            let _ = session.child.kill();
            let _ = session.child.wait();
        }
    }
}

impl Drop for Blender {
    fn drop(&mut self) {
        self.stop();
    }
}

/// quicktime is where ProRes and the other codecs lie that windows has no reader for
pub fn is_video(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mov"))
}

/// false for a drive that is gone or a file another program has locked
fn readable(path: &Path) -> bool {
    File::open(path).and_then(|mut f| f.read(&mut [0])).is_ok()
}

fn unreadable() -> Failure {
    Failure::Unavailable("could not open the file".into())
}

/// low integrity only keeps blender out where files have permissions
fn guarded(path: &Path) -> Result<(), Failure> {
    // follows links and mapped drives to where the file really is
    let real = fs::canonicalize(path).map_err(|_| unreadable())?;
    let network = matches!(
        real.components().next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    );
    let name: Vec<u16> = real.as_os_str().encode_wide().chain([0]).collect();
    let mut root = vec![0; name.len() + 1];
    let mut flags = 0;
    // SAFETY: the strings end in zero, the buffer has the length passed
    let (drive, known) = unsafe {
        let found = GetVolumePathNameW(name.as_ptr(), root.as_mut_ptr(), root.len() as u32) != 0;
        let known = found
            && GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut flags,
                std::ptr::null_mut(),
                0,
            ) != 0;
        (GetDriveTypeW(root.as_ptr()), known)
    };
    match refusal(network || drive == DRIVE_REMOTE, known.then_some(flags)) {
        Some(reason) => Err(Failure::Unavailable(reason.into())),
        None => Ok(()),
    }
}

fn refusal(network: bool, volume: Option<u32>) -> Option<&'static str> {
    if network {
        Some("no preview for files on a network drive")
    } else if volume.is_none_or(|flags| flags & FILE_PERSISTENT_ACLS == 0) {
        Some("no preview for files on a drive without permissions, such as FAT")
    } else {
        None
    }
}

/// blender may write only below `folder/low`. the script stays outside of it,
/// where nothing of low integrity can change it
fn prepare(folder: &Path, script: &str) -> io::Result<()> {
    let low = folder.join("low");
    // what a killed blender left, or anything else of low integrity planted
    let _ = fs::remove_dir_all(&low);
    fs::create_dir_all(&low)?;
    fs::create_dir_all(folder.join("probe"))?;
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let labelled = Command::new(Path::new(&windows).join(r"System32\icacls.exe"))
        .arg(&low)
        .args(["/setintegritylevel", "(OI)(CI)L"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()?;
    if !labelled.success() {
        return Err(io::Error::other("our folder cannot be given low integrity"));
    }
    fs::create_dir_all(low.join("temp"))?;
    fs::create_dir_all(low.join("user"))?;
    fs::write(folder.join("blender.py"), script)
}

fn start(exe: &Path, folder: &Path, script: &str) -> Result<Session, Failure> {
    let failed = |e: io::Error| Failure::Start(format!("Blender did not start: {e}"));
    prepare(folder, script).map_err(failed)?;

    // no file name can contain it by chance
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let token = format!("yoink-{}", now.unwrap_or_default().as_nanos());

    let job = job().map_err(failed)?;
    let mut child = command(exe, folder, &token).spawn().map_err(failed)?;
    // SAFETY: both handles are live
    if unsafe { AssignProcessToJobObject(job.as_raw_handle() as _, child.as_raw_handle() as _) }
        == 0
    {
        let error = io::Error::last_os_error();
        let _ = child.kill();
        let _ = child.wait();
        return Err(failed(error));
    }
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(failed(io::Error::other("no pipes")));
    };
    let mut session = Session {
        child,
        stdin,
        answers: listen(stdout, token),
        files: 0,
        used: Instant::now(),
        _job: job,
    };
    match wait(&mut session, STARTUP, STARTUP) {
        Ok(answer) if answer == "ready" => Ok(session),
        _ => {
            let _ = session.child.kill();
            let _ = session.child.wait();
            Err(Failure::Start("Blender could not be started".into()))
        }
    }
}

fn command(exe: &Path, folder: &Path, token: &str) -> Command {
    let mut command = Command::new(exe);
    command
        .args([
            "--background",
            "--factory-startup",
            "--disable-autoexec",
            "--offline-mode",
            "--disable-crash-handler",
            "-noaudio",
            "--python-exit-code",
            "1",
            "--python",
        ])
        .arg(folder.join("blender.py"))
        .args(["--", token])
        .arg(folder.join("probe"));
    // the user's own settings, scripts and add-ons stay out of it
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("BLENDER_")
        {
            command.env_remove(name);
        }
    }
    command
        .env("BLENDER_USER_RESOURCES", folder.join("low").join("user"))
        .env("TEMP", folder.join("low").join("temp"))
        .env("TMP", folder.join("low").join("temp"))
        // where anything with a relative path would land
        .current_dir(folder.join("low").join("temp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | IDLE_PRIORITY_CLASS);
    command
}

/// sends on what follows the token, drops the rest
fn listen(stdout: ChildStdout, token: String) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut stdout = BufReader::new(stdout);
        let mut line = Vec::new();
        while stdout.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            if let Some(answer) = said(&line, &token)
                && tx.send(answer).is_err()
            {
                break;
            }
            line.clear();
        }
    });
    rx
}

fn said(line: &[u8], token: &str) -> Option<String> {
    let line = String::from_utf8_lossy(line);
    let answer = line.strip_prefix(token)?.strip_prefix(' ')?;
    Some(answer.trim_end().into())
}

fn wait(session: &mut Session, limit: Duration, patience: Duration) -> Result<String, Failure> {
    let (started, used) = (Instant::now(), cpu_time(&session.child));
    loop {
        match session.answers.recv_timeout(Duration::from_millis(100)) {
            Ok(answer) => return Ok(answer),
            Err(RecvTimeoutError::Disconnected) => {
                return Err(Failure::File("Blender crashed or ran out of memory".into()));
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        let waited = started.elapsed();
        if waited > limit && cpu_time(&session.child).saturating_sub(used) > limit {
            return Err(Failure::File("took too long".into()));
        }
        if waited > patience {
            return Err(Failure::Unavailable("no answer from Blender yet".into()));
        }
    }
}

/// processor time the child has used so far, over all its threads
fn cpu_time(child: &Child) -> Duration {
    let mut times = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: a live handle and four values for windows to write
    unsafe { GetProcessTimes(child.as_raw_handle() as _, created, exited, kernel, user) };
    // in ticks of 100 ns
    let ticks = |t: &FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
}

fn job() -> io::Result<OwnedHandle> {
    // SAFETY: a new handle that only this value closes
    let job = unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        OwnedHandle::from_raw_handle(job as _)
    };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
    limits.ProcessMemoryLimit = MEMORY;
    // SAFETY: the info is a live value of the size passed
    let set = unsafe {
        SetInformationJobObject(
            job.as_raw_handle() as _,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
    };
    if set == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("yoink-{}-{name}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn answers_are_told_from_noise() {
        assert_eq!(said(b"yoink-1 ok\r\n", "yoink-1").as_deref(), Some("ok"));
        assert_eq!(
            said(b"yoink-1 err a b\n", "yoink-1").as_deref(),
            Some("err a b")
        );
        assert_eq!(said(b"Warning: yoink-1 ok\n", "yoink-1"), None);
        assert_eq!(said(b"yoink-12 ok\n", "yoink-1"), None);
        assert_eq!(said(b"\xff\n", "yoink-1"), None);
    }

    #[test]
    fn started_without_scripts_network_or_user_settings() {
        let command = command(Path::new("blender"), Path::new("ours"), "token");
        for switch in [
            "--background",
            "--factory-startup",
            "--disable-autoexec",
            "--offline-mode",
        ] {
            assert!(command.get_args().any(|a| a == switch), "{switch}");
        }
        assert!(command.get_envs().any(|(name, value)| {
            name == "BLENDER_USER_RESOURCES"
                && value.is_some_and(|v| v.to_str() == Some(r"ours\low\user"))
        }));
        // the script never writes over anything
        assert!(!SCRIPT.contains("bpy.ops.wm.save") && !SCRIPT.contains("save_as"));
    }

    #[test]
    fn no_blender_says_nothing_about_the_file() {
        let folder = folder("missing");
        let file = folder.join("a.abc");
        fs::write(&file, "x").unwrap();
        // a missing file is noticed before anything is started
        let result = Blender::new("cmd.exe".into(), &folder).convert(&folder.join("gone.abc"));
        assert!(matches!(result, Err(Failure::Unavailable(_))), "{result:?}");
        // no program, and a program that is not blender
        for exe in ["no-such-blender.exe", "hostname.exe"] {
            let result = Blender::new(exe.into(), &folder).convert(&file);
            assert!(matches!(result, Err(Failure::Start(_))), "{result:?}");
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn only_local_volumes_with_permissions() {
        assert_eq!(refusal(false, Some(FILE_PERSISTENT_ACLS | 3)), None);
        assert!(refusal(false, Some(3)).is_some());
        assert!(refusal(false, None).is_some());
        assert!(refusal(true, Some(FILE_PERSISTENT_ACLS)).is_some());
        let folder = folder("volume");
        fs::write(folder.join("a"), "x").unwrap();
        assert_eq!(guarded(&folder.join("a")), Ok(()));
        fs::remove_dir_all(folder).unwrap();
    }

    // the tests below need blender: set BLENDER to a blender.exe and run with --ignored

    fn blender_exe() -> PathBuf {
        std::env::var_os("BLENDER")
            .expect("BLENDER is not set")
            .into()
    }

    /// names, sizes, times and bytes of everything below the folder
    fn contents(folder: &Path) -> Vec<(PathBuf, u64, SystemTime, Vec<u8>)> {
        let mut found = Vec::new();
        for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
            let (path, data) = (entry.path(), fs::metadata(entry.path()).unwrap());
            if data.is_dir() {
                found.extend(contents(&path));
            }
            let bytes = if data.is_dir() {
                Vec::new()
            } else {
                fs::read(&path).unwrap()
            };
            found.push((path, data.len(), data.modified().unwrap(), bytes));
        }
        found.sort();
        found
    }

    /// a textured cube as usda, usdz and alembic, all in `folder`
    fn cubes(folder: &Path) {
        let script = folder.with_extension("py");
        fs::write(
            &script,
            r#"
import bpy, os, sys
out = sys.argv[-1]
bpy.ops.wm.read_factory_settings(use_empty=True)
bpy.ops.mesh.primitive_cube_add()
image = bpy.data.images.new("tex", 64, 64)
image.generated_color = (1, 0.2, 0.1, 1)
image.filepath_raw = os.path.join(out, "tex.png")
image.file_format = "PNG"
image.save()
material = bpy.data.materials.new("m")
material.use_nodes = True
tree = material.node_tree
node = tree.nodes.new("ShaderNodeTexImage")
node.image = image
shader = next(n for n in tree.nodes if n.type == "BSDF_PRINCIPLED")
tree.links.new(node.outputs["Color"], shader.inputs["Base Color"])
bpy.context.object.data.materials.append(material)
bpy.ops.wm.usd_export(filepath=os.path.join(out, "cube.usda"))
bpy.ops.wm.usd_export(filepath=os.path.join(out, "cube.usdz"))
bpy.ops.wm.alembic_export(filepath=os.path.join(out, "cube.abc"), as_background_job=False)
"#,
        )
        .unwrap();
        let made = Command::new(blender_exe())
            .args([
                "--background",
                "--factory-startup",
                "--python-exit-code",
                "1",
            ])
            .arg("--python")
            .arg(&script)
            .arg("--")
            .arg(folder)
            .env("BLENDER_USER_RESOURCES", folder.with_extension("user"))
            .stdout(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(made.success());
    }

    /// the integrity level of the running child, asked from outside
    fn integrity(child: &Child) -> u32 {
        use windows_sys::Win32::Security::*;
        use windows_sys::Win32::System::Threading::OpenProcessToken;
        // room for the label and its sid, aligned
        let mut buffer = [0u64; 16];
        let mut length = 0;
        // SAFETY: live handles, and a buffer of the size passed
        unsafe {
            let mut token = std::ptr::null_mut();
            assert!(OpenProcessToken(child.as_raw_handle() as _, TOKEN_QUERY, &mut token) != 0);
            let token = OwnedHandle::from_raw_handle(token as _);
            assert!(
                GetTokenInformation(
                    token.as_raw_handle() as _,
                    TokenIntegrityLevel,
                    buffer.as_mut_ptr().cast(),
                    size_of_val(&buffer) as u32,
                    &mut length,
                ) != 0
            );
            let sid = (*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
            *GetSidSubAuthority(sid, u32::from(*GetSidSubAuthorityCount(sid)) - 1)
        }
    }

    #[test]
    #[ignore = "needs blender"]
    fn real_blender() {
        let folder = folder("real");
        let file = folder.join("tri \u{e9} '.usda");
        let usda = "#usda 1.0\ndef Mesh \"m\"\n{\n int[] faceVertexCounts = [3]
            int[] faceVertexIndices = [0, 1, 2]
            point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 1, 0)]\n}\n";
        fs::write(&file, usda).unwrap();
        let empty = folder.join("empty.usda");
        fs::write(&empty, "#usda 1.0\n").unwrap();
        let mut blender = Blender::new(blender_exe(), &folder.join("work"));
        assert!(blender.convert(&file).unwrap().is_file());
        // low, as windows sees it
        assert_eq!(integrity(&blender.session.as_ref().unwrap().child), 0x1000);
        let no_geometry = Failure::File("no geometry in the file".into());
        assert_eq!(blender.convert(&empty), Err(no_geometry));
        // one that died while idle is replaced
        let child = &mut blender.session.as_mut().unwrap().child;
        child.kill().and_then(|()| child.wait()).unwrap();
        assert!(blender.convert(&file).is_ok());
        blender.rest();
        assert!(blender.session.is_some());
        blender.session.as_mut().unwrap().used -= IDLE;
        blender.rest();
        assert!(blender.session.is_none());
        drop(blender);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    #[ignore = "needs blender"]
    fn sources_are_left_alone() {
        let folder = folder("sources");
        let sources = folder.join("sources");
        fs::create_dir_all(&sources).unwrap();
        cubes(&sources);
        // a copy that keeps this must still go away
        let abc = sources.join("cube.abc");
        let mut permissions = fs::metadata(&abc).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&abc, permissions.clone()).unwrap();
        let before = contents(&sources);

        let mut blender = Blender::new(blender_exe(), &folder.join("work"));
        for name in ["cube.usda", "cube.usdz", "cube.abc"] {
            let model = fs::read(blender.convert(&sources.join(name)).unwrap()).unwrap();
            // alembic has no materials
            let textured = model.windows(8).any(|w| w == b"\"images\"");
            assert_eq!(textured, name != "cube.abc", "{name}");
        }
        assert!(!folder.join("work").join("low").join("source.abc").exists());
        drop(blender);
        assert!(contents(&sources) == before, "something changed");

        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(&abc, permissions).unwrap();
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    #[ignore = "needs blender"]
    fn writes_beside_a_source_are_refused() {
        let folder = folder("refused");
        let sources = folder.join("sources");
        fs::create_dir_all(&sources).unwrap();
        let source = sources.join("a file.usda");
        fs::write(&source, "#usda 1.0\n").unwrap();
        let before = contents(&sources);
        // the real script, made to try what it never does
        let intruder = r#"
import subprocess

def refused(attempt):
    try:
        attempt()
    except PermissionError:
        return True
    return False

def convert(source, model):
    new = source + ".new"
    kept = [refused(a) for a in (
        lambda: open(new, "w"),
        lambda: open(source, "r+b"),
        lambda: os.remove(source),
        lambda: os.rename(source, new),
        lambda: os.mkdir(new),
    )]
    # what it starts is held back the same way
    child = subprocess.run(["cmd", "/c", "copy", "nul", new], capture_output=True)
    groups = subprocess.run(["whoami", "/groups"], capture_output=True).stdout
    held = all(kept) and child.returncode != 0 and b"S-1-16-4096" in groups
    return "ok" if held else f"err {kept} {child.returncode}"

say("ready")"#;
        let script = SCRIPT.replace("\nsay(\"ready\")", intruder);
        assert_ne!(script, SCRIPT);

        let work = folder.join("work");
        let mut blender = Blender::new(blender_exe(), &work);
        blender.session = Some(start(&blender.exe, &blender.folder, &script).unwrap());
        // ok only if every attempt was refused
        let result = blender.convert(&source);
        assert!(result.is_ok(), "{result:?}");
        drop(blender);
        assert!(contents(&sources) == before, "something changed");
        fs::remove_dir_all(folder).unwrap();
    }
}

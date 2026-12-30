//! Sending files elsewhere: Blender, Unreal, another program or a folder.
//! Everything blocks, so call it off the ui thread. The source files are only read:
//! Blender and Unreal get copies, see export_stage.rs.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::mem::size_of;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use socket2::{Domain, Protocol, Socket, Type};

use crate::materials::Material;
use crate::packed;

#[path = "export_stage.rs"]
mod stage;
use stage::Stage;
pub(crate) use stage::free_space;

#[path = "export_apps.rs"]
mod apps;
pub use apps::App;

#[path = "export_model.rs"]
mod model;

#[path = "export_packages.rs"]
mod packages;

#[path = "export_preset.rs"]
mod preset;
pub use preset::{Format, Preset, Turn};

// --- shared ---

fn files_text(count: usize) -> String {
    format!("{count} file{}", if count == 1 { "" } else { "s" })
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// a number that differs between calls and between runs
pub(crate) fn unique() -> u128 {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    nanos << 32
        | u128::from(std::process::id() & 0xffff) << 16
        | u128::from(COUNT.fetch_add(1, Ordering::Relaxed) & 0xffff)
}

fn temp_folder() -> Result<PathBuf, String> {
    let folder = std::env::temp_dir()
        .join("yoink")
        .join(format!("export-{:x}", unique()));
    fs::create_dir_all(&folder).map_err(|e| format!("Cannot make a temp folder: {e}"))?;
    Ok(folder)
}

/// paths as json strings; a name that is not valid unicode cannot be handed over
fn as_text(files: &[PathBuf]) -> Result<Vec<&str>, String> {
    files
        .iter()
        .map(|f| {
            f.to_str()
                .ok_or_else(|| format!("{} has a name that cannot be sent", name_of(f)))
        })
        .collect()
}

/// what Blender and Unreal are sent: files to import, and maps to turn into materials
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sending {
    pub files: Vec<PathBuf>,
    pub materials: Vec<Material>,
    pub preset: Option<Preset>,
}

impl From<Vec<PathBuf>> for Sending {
    fn from(files: Vec<PathBuf>) -> Sending {
        Sending {
            files,
            ..Sending::default()
        }
    }
}

/// copies of the files and then of every map, and the materials with the copies as their maps.
/// last, what the preset could not change. models are left to the import scripts
fn stage_all(
    files: &[PathBuf],
    materials: &[Material],
    preset: Option<&Preset>,
) -> Result<(Stage, Vec<Material>, Vec<String>), String> {
    let mut materials = materials.to_vec();
    let maps = materials.iter().flat_map(|m| &m.maps).map(|m| &m.path);
    let all: Vec<PathBuf> = files.iter().chain(maps).cloned().collect();
    let mut stage = Stage::make(&all)?;
    let notes = preset.map_or_else(Vec::new, |p| preset::apply(&mut stage, p, false, true));
    // also for the maps: json cannot hold a name that is not unicode
    as_text(&stage.files)?;
    let maps = materials.iter_mut().flat_map(|m| &mut m.maps);
    for (map, copy) in maps.zip(&stage.files[files.len()..]) {
        map.path.clone_from(copy);
    }
    Ok((stage, materials, notes))
}

/// such as "2 files", "1 material" or "2 files and 1 material"
fn things_text(files: Option<usize>, materials: Option<usize>) -> String {
    let materials = materials.map(|n| format!("{n} material{}", if n == 1 { "" } else { "s" }));
    let both: Vec<String> = [files.map(files_text), materials]
        .into_iter()
        .flatten()
        .collect();
    both.join(" and ")
}

// --- blender ---

const BLENDER_SCRIPT: &str = include_str!("export_blender.py");
const BLENDER_TYPES: &[&str] = &[
    "blend", "fbx", "obj", "gltf", "glb", "stl", "ply", "usd", "usda", "usdc", "usdz", "abc",
    "png", "jpg", "jpeg", "tga", "bmp", "tif", "tiff", "exr", "hdr", "webp", "dds", "psd", "wav",
    "mp3", "ogg", "flac", "aif", "aiff",
];

pub fn blender_takes(file: &crate::library::File) -> bool {
    BLENDER_TYPES.contains(&file.extension())
}

pub fn unreal_takes(file: &crate::library::File) -> bool {
    UNREAL_TYPES.contains(&file.extension())
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// installed Blenders, newest first, then Steam's and the one on PATH
pub fn blenders() -> Vec<PathBuf> {
    let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let mut found = Vec::new();
    if let Some(programs) = env("ProgramFiles") {
        found = versions_in(&programs.join("Blender Foundation"));
    }
    let steam =
        env("ProgramFiles(x86)").map(|p| p.join(r"Steam\steamapps\common\Blender\blender.exe"));
    let on_path = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|folder| folder.join("blender.exe"));
    for exe in steam.into_iter().chain(on_path) {
        if exe.is_file() && !found.contains(&exe) {
            found.push(exe);
        }
    }
    found
}

fn versions_in(foundation: &Path) -> Vec<PathBuf> {
    let mut found: Vec<(Vec<u32>, PathBuf)> = fs::read_dir(foundation)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let version = name
                .strip_prefix("Blender ")?
                .split('.')
                .map(|n| n.parse().ok())
                .collect::<Option<Vec<u32>>>()?;
            let exe = entry.path().join("blender.exe");
            exe.is_file().then_some((version, exe))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, exe)| exe).collect()
}

/// types that keep reading their file for animation, so Blender is also told the original,
/// which it only reads
const CACHED: &[&str] = &["abc", "usd", "usda", "usdc", "usdz"];

/// copies of the files, a temp folder with the script and the job it imports, and notes
fn stage_blender_job(sending: &Sending) -> Result<(Stage, PathBuf, Vec<String>), String> {
    let (known, unknown): (Vec<PathBuf>, Vec<PathBuf>) = sending
        .files
        .iter()
        .cloned()
        .partition(|f| BLENDER_TYPES.contains(&extension(f).as_str()));
    let preset = sending.preset.as_ref();
    let (stage, materials, notes) = stage_all(&known, &sending.materials, preset)?;
    let originals = known.iter().map(|f| {
        // a packed one is not on disk
        (CACHED.contains(&extension(f).as_str()) && f.is_file()).then_some(f.as_path())
    });
    let mut list: Vec<(String, Option<&Path>)> = as_text(&stage.files[..known.len()])?
        .into_iter()
        .map(String::from)
        .zip(originals)
        .collect();
    // those it cannot take go by name only, so that Blender can list them
    list.extend(unknown.iter().map(|f| (name_of(f), None)));
    let (scale, turn) = preset::placing(preset);
    let job = json!({"files": list, "materials": materials, "scale": scale, "turn": turn});
    let folder = temp_folder()?;
    fs::write(folder.join("import.py"), BLENDER_SCRIPT)
        .and_then(|()| fs::write(folder.join("job.json"), job.to_string()))
        .map_err(|e| format!("Cannot write to the temp folder: {e}"))?;
    Ok((stage, folder, notes))
}

/// the command for an import of copies of the files. `before` and `after` are extra switches
/// on either side of the script
fn blender_command(
    exe: &Path,
    before: &[&str],
    after: &[&str],
    sending: &Sending,
) -> Result<(Command, Vec<String>), String> {
    let (_, folder, notes) = stage_blender_job(sending)?;
    let mut command = Command::new(exe);
    command
        .args(before)
        .arg("--disable-autoexec")
        .arg("--python")
        .arg(folder.join("import.py"))
        .args(after)
        .arg("--")
        .arg(folder.join("job.json"));
    Ok((command, notes))
}

const BLENDER_BRIDGE: &str = include_str!("export_blender_bridge.py");

/// the processes that have a window on screen
fn with_windows() -> HashSet<u32> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, TRUE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };
    unsafe extern "system" fn add(window: HWND, found: LPARAM) -> windows_sys::core::BOOL {
        // SAFETY: `found` is the set below, which outlives the call to EnumWindows
        unsafe {
            if IsWindowVisible(window) != 0 {
                let mut process = 0;
                GetWindowThreadProcessId(window, &mut process);
                (*(found as *mut HashSet<u32>)).insert(process);
            }
        }
        TRUE
    }
    let mut found = HashSet::new();
    // SAFETY: the callback only gets the pointer passed here
    unsafe { EnumWindows(Some(add), &raw mut found as LPARAM) };
    found
}

/// true while any Blender window is open. the hidden one that draws thumbnails has none
fn blender_running() -> bool {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let shown = with_windows();
    // SAFETY: the snapshot handle is closed below, the entry is plain data
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot.is_null() || snapshot == -1isize as _ {
            return false;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        if Process32FirstW(snapshot, &mut entry) != 0 {
            loop {
                let name = String::from_utf16_lossy(&entry.szExeFile);
                let name = name.trim_end_matches('\0');
                if name.eq_ignore_ascii_case("blender.exe") && shown.contains(&entry.th32ProcessID)
                {
                    found = true;
                    break;
                }
                if Process32NextW(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        windows_sys::Win32::Foundation::CloseHandle(snapshot);
        found
    }
}

/// puts the small startup script where each installed Blender looks at start
fn install_blender_bridge() {
    let Some(appdata) = std::env::var_os("APPDATA") else {
        return;
    };
    let root = PathBuf::from(appdata)
        .join("Blender Foundation")
        .join("Blender");
    let Ok(versions) = fs::read_dir(&root) else {
        return;
    };
    for version in versions.flatten() {
        if !version.path().is_dir() {
            continue;
        }
        let dir = version.path().join("scripts").join("startup");
        if fs::create_dir_all(&dir).is_ok() {
            let _ = fs::write(dir.join("yoink_bridge.py"), BLENDER_BRIDGE);
        }
    }
}

/// hands the import job to a Blender that is already open; false when none picked it up
fn send_to_open_blender(job: &Path) -> bool {
    let bridge = std::env::temp_dir().join("yoink-blender-bridge");
    let id = format!("{:x}", unique());
    let folder = bridge.join(&id);
    let script = folder.join("import.py");
    let job_copy = folder.join("job.json");
    let request = folder.join("request.json");
    let _ = fs::create_dir_all(&bridge);
    let copied = fs::create_dir_all(&folder)
        .and_then(|()| fs::copy(job, &job_copy).map(|_| ()))
        .and_then(|()| fs::write(&script, BLENDER_SCRIPT));
    if copied.is_err() {
        let _ = fs::remove_dir_all(&folder);
        return false;
    }
    let body = json!({
        "script": script.to_string_lossy(),
        "job": job_copy.to_string_lossy(),
    });
    if fs::write(&request, body.to_string()).is_err() {
        let _ = fs::remove_dir_all(&folder);
        return false;
    }
    let ack = folder.join("ack");
    let started = Instant::now();
    let mut accepted = false;
    while started.elapsed() < Duration::from_secs(3) {
        // a quick import is over and its folder gone between two looks
        if ack.exists() || !folder.exists() {
            accepted = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !accepted {
        let _ = fs::remove_dir_all(&folder);
    }
    accepted
}

/// imports copies into the Blender that is already open, or opens the newest one when none is.
/// files it cannot take are listed by Blender itself
pub fn send_to_blender(sending: &Sending) -> Result<String, String> {
    let files = &sending.files;
    let known = files
        .iter()
        .filter(|f| BLENDER_TYPES.contains(&extension(f).as_str()))
        .count();
    let materials = sending.materials.len();
    if known == 0 && materials == 0 {
        return Err("Blender cannot import any of the selected files".into());
    }
    let things = things_text(
        (known > 0).then_some(known),
        (materials > 0).then_some(materials),
    );
    let mut message = format!("{things} sent to Blender");
    if known < files.len() {
        message += &format!(", {} not supported", files.len() - known);
    }
    // before looking, so that someone who always has Blender open gets it too
    install_blender_bridge();
    if blender_running() {
        let (stage, folder, notes) = stage_blender_job(sending)?;
        let accepted = send_to_open_blender(&folder.join("job.json"));
        let _ = fs::remove_dir_all(&folder);
        // once accepted Blender may still be reading the copies, a later export removes them
        if accepted {
            message += &preset::after(&notes);
            return Ok(message.replacen("sent to", "sent to the open", 1));
        }
        stage.remove();
        return Err(
            "Blender is open, but Yoink's bridge is not loaded in it yet. Restart Blender once (the bridge is now installed) and try again.".into(),
        );
    }
    let exe = blenders()
        .into_iter()
        .next()
        .ok_or("Blender was not found. Install it from blender.org, then try again.")?;
    let (mut command, notes) = blender_command(&exe, &[], &[], sending)?;
    command
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Blender did not start: {e}"))?;
    Ok(message + &preset::after(&notes))
}

// --- unreal ---
// the protocol of the engine's remote_execution.py: json messages, discovery
// over udp multicast, then the editor connects back to us over tcp

const UNREAL_SCRIPT: &str = include_str!("export_unreal.py");
const UNREAL_TYPES: &[&str] = &[
    "fbx", "obj", "gltf", "glb", "usd", "usda", "usdc", "usdz", "abc", "png", "jpg", "jpeg", "tga",
    "bmp", "psd", "exr", "hdr", "tif", "tiff", "dds", "wav", "ogg", "flac", "aif", "aiff", "mp3",
];
const GROUP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 0, 0, 1), 6766);
const NO_EDITOR: &str = "No Unreal editor answered. Start the editor with your project, check that \
the \"Python Editor Script Plugin\" is enabled, and turn on \"Enable Remote Execution?\" under Edit, \
Project Settings, Plugins, Python (leave Multicast Bind Address at 127.0.0.1). An editor that is \
busy, for example still importing, does not answer until it is done.";

#[derive(Debug, Clone, PartialEq)]
pub struct Editor {
    pub node: String,
    pub project: String,
}

struct Link {
    socket: UdpSocket,
    group: SocketAddrV4,
    id: String,
}

impl Link {
    fn open(group: SocketAddrV4) -> io::Result<Link> {
        let local = Ipv4Addr::LOCALHOST;
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        // the editor holds the same port
        socket.set_reuse_address(true)?;
        // loopback only: any other address asks the user to let us through the firewall
        socket.bind(&SocketAddrV4::new(local, group.port()).into())?;
        socket.set_multicast_if_v4(&local)?;
        socket.set_multicast_loop_v4(true)?;
        socket.set_multicast_ttl_v4(0)?;
        socket.join_multicast_v4(group.ip(), &local)?;
        socket.set_read_timeout(Some(Duration::from_millis(100)))?;
        Ok(Link {
            socket: socket.into(),
            group,
            id: format!("{:032x}", unique()),
        })
    }

    fn message(&self, kind: &str, dest: Option<&str>, data: Option<Value>) -> Vec<u8> {
        let mut message = json!({"version": 1, "magic": "ue_py", "type": kind, "source": self.id});
        if let Some(dest) = dest {
            message["dest"] = dest.into();
        }
        if let Some(data) = data {
            message["data"] = data;
        }
        message.to_string().into_bytes()
    }

    fn send(&self, kind: &str, dest: Option<&str>, data: Option<Value>) -> io::Result<()> {
        self.socket
            .send_to(&self.message(kind, dest, data), self.group)
            .map(drop)
    }

    /// a message of this kind from someone else, meant for us or for all
    fn read(&self, message: &Value, kind: &str) -> bool {
        message["version"] == 1
            && message["magic"] == "ue_py"
            && message["type"] == kind
            && message["source"] != self.id.as_str()
            && (message["dest"].is_null() || message["dest"] == self.id.as_str())
    }

    fn discover(&self, wait: Duration) -> io::Result<Vec<Editor>> {
        let mut editors: Vec<Editor> = Vec::new();
        let mut deadline = Instant::now() + wait;
        let mut next_ping = Instant::now();
        let mut buffer = vec![0; 65536];
        while Instant::now() < deadline {
            if Instant::now() >= next_ping {
                self.send("ping", None, None)?;
                next_ping += Duration::from_millis(250);
            }
            // errors here are timeouts or a stray datagram
            let Ok(length) = self.socket.recv(&mut buffer) else {
                continue;
            };
            let Ok(message) = serde_json::from_slice::<Value>(&buffer[..length]) else {
                continue;
            };
            let Some(node) = message["source"].as_str() else {
                continue;
            };
            if !self.read(&message, "pong") || editors.iter().any(|e| e.node == node) {
                continue;
            }
            if editors.is_empty() {
                // a little longer for further editors, no need for the full wait
                deadline = deadline.min(Instant::now() + Duration::from_millis(600));
            }
            editors.push(Editor {
                node: node.into(),
                project: message["data"]["project_name"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .unwrap_or("Unreal project")
                    .into(),
            });
        }
        Ok(editors)
    }

    /// asks the editor to connect to us, then runs the script there
    fn run(&self, node: &str, script: &str) -> Result<Value, String> {
        let fail = |e: io::Error| format!("The connection to Unreal failed: {e}");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(fail)?;
        listener.set_nonblocking(true).map_err(fail)?;
        let port = listener.local_addr().map_err(fail)?.port();
        let endpoint = json!({"command_ip": "127.0.0.1", "command_port": port});
        let mut stream = self.accept(&listener, node, &endpoint).map_err(fail)?;
        let data = json!({"command": script, "unattended": true, "exec_mode": "ExecuteFile"});
        let answer = self.command(&mut stream, node, data);
        // the editor drops the connection either way
        let _ = self.send("close_connection", Some(node), None);
        answer.map_err(fail)
    }

    fn accept(
        &self,
        listener: &TcpListener,
        node: &str,
        endpoint: &Value,
    ) -> io::Result<TcpStream> {
        for _ in 0..5 {
            self.send("open_connection", Some(node), Some(endpoint.clone()))?;
            let until = Instant::now() + Duration::from_secs(2);
            while Instant::now() < until {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false)?;
                        return Ok(stream);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        Err(io::Error::other("the editor did not connect back"))
    }

    fn command(&self, stream: &mut TcpStream, node: &str, data: Value) -> io::Result<Value> {
        stream.write_all(&self.message("command", Some(node), Some(data)))?;
        // large imports take minutes
        stream.set_read_timeout(Some(Duration::from_secs(1800)))?;
        // no framing: read until the bytes are one whole json document
        let mut bytes = Vec::new();
        let mut chunk = [0; 65536];
        loop {
            let length = stream.read(&mut chunk)?;
            if length == 0 {
                return Err(io::Error::other("the editor closed the connection"));
            }
            bytes.extend_from_slice(&chunk[..length]);
            if bytes.ends_with(b"}")
                && let Ok(mut message) = serde_json::from_slice::<Value>(&bytes)
            {
                if !self.read(&message, "command_result") {
                    return Err(io::Error::other("the editor sent an unexpected answer"));
                }
                return Ok(message["data"].take());
            }
        }
    }
}

/// the editors that accept remote python. ask which one if there are several
pub fn unreal_editors() -> Result<Vec<Editor>, String> {
    editors_on(GROUP, Duration::from_secs(2))
}

fn editors_on(group: SocketAddrV4, wait: Duration) -> Result<Vec<Editor>, String> {
    let editors = Link::open(group)
        .and_then(|link| link.discover(wait))
        .map_err(|e| format!("Cannot look for Unreal editors: {e}"))?;
    if editors.is_empty() {
        return Err(NO_EDITOR.into());
    }
    Ok(editors)
}

/// imports copies into /Game/Yoink, leaving assets that are already there. their import source
/// is the copy, which is removed, so "Reimport" in Unreal finds no file
pub fn send_to_unreal(editor: &Editor, sending: &Sending) -> Result<String, String> {
    send_on(GROUP, editor, sending)
}

/// copies of the files, a temp folder with the script and the job it imports, and notes
fn stage_unreal_job(
    sending: &Sending,
    found: packages::Found,
) -> Result<(Stage, PathBuf, Vec<String>), String> {
    let known: Vec<PathBuf> = sending
        .files
        .iter()
        .filter(|f| UNREAL_TYPES.contains(&extension(f).as_str()))
        .cloned()
        .collect();
    // a refused package still makes a job, to say why
    let packages = !found.packages.is_empty() || !found.refused.is_empty();
    if known.is_empty() && sending.materials.is_empty() && !packages {
        return Err("Unreal cannot import any of the selected files".into());
    }
    let preset = sending.preset.as_ref();
    let (stage, materials, mut notes) = stage_all(&known, &sending.materials, preset)?;
    let (scale, turn) = preset::placing(preset);
    // the importers of these take no scale or turn
    if (scale, turn) != (1.0, 0) {
        let plain = known
            .iter()
            .filter(|f| CACHED.contains(&extension(f).as_str()));
        notes.extend(plain.map(|f| format!("{} (scale and turn not applied)", name_of(f))));
    }
    let folder = temp_folder()?;
    let files = as_text(&stage.files[..known.len()])?;
    let text = json!({
        "files": files,
        "materials": materials,
        "packages": found.packages,
        "refused": found.refused,
        "report": folder.join("report.json").to_string_lossy(),
        "scale": scale,
        "turn": turn,
    })
    .to_string();
    fs::write(folder.join("job.json"), text)
        .and_then(|()| fs::write(folder.join("import.py"), UNREAL_SCRIPT))
        .map_err(|e| format!("Cannot write to the temp folder: {e}"))?;
    Ok((stage, folder, notes))
}

fn send_on(group: SocketAddrV4, editor: &Editor, sending: &Sending) -> Result<String, String> {
    let known = sending
        .files
        .iter()
        .filter(|f| UNREAL_TYPES.contains(&extension(f).as_str()))
        .count();
    // only a plugin's `stage` brings packages
    let (stage, folder, notes) = stage_unreal_job(sending, Default::default())?;
    let report = folder.join("report.json");
    let job = folder.join("job.json");
    let script = folder.join("import.py");
    // the editor reads the command in one go and drops one that arrives in pieces, so the script
    // and the list of files stay on disk. paths travel as base64, never read as python
    let quoted = |path: &Path| {
        let path = base64(path.to_string_lossy().as_bytes());
        format!("base64.b64decode('{path}').decode()")
    };
    let script = format!(
        "import base64\nJOB_FILE = {}\nexec(open({}, encoding='utf-8').read())",
        quoted(&job),
        quoted(&script)
    );
    let answer = Link::open(group)
        .map_err(|e| format!("Cannot reach Unreal: {e}"))
        .and_then(|link| link.run(&editor.node, &script));
    let results = fs::read(&report)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<[String; 3]>>(&bytes).ok());
    let _ = fs::remove_dir_all(&folder);
    // without an answer the editor may still be reading the copies, a later export removes them
    if answer.is_ok() {
        stage.remove();
    }
    let answer = answer?;
    let Some(results) = results else {
        let why = answer["result"].as_str().unwrap_or("no reason given");
        return Err(format!("Unreal could not run the import: {why}"));
    };
    let unknown = sending.files.len() - known;
    let message = summary(&editor.project, &results, known, unknown)?;
    Ok(message + &preset::after(&notes))
}

/// the report has a row per file and then one per material: name, state and why
fn summary(
    project: &str,
    results: &[[String; 3]],
    files: usize,
    unsupported: usize,
) -> Result<String, String> {
    let with = |state: &'static str| results.iter().filter(move |r| r[1] == state);
    let (file_rows, material_rows) = results.split_at(files.min(results.len()));
    let done = |rows: &[[String; 3]]| {
        (!rows.is_empty()).then(|| rows.iter().filter(|r| r[1] == "done").count())
    };
    let things = things_text(done(file_rows), done(material_rows));
    let mut message = format!("{things} sent to Unreal ({project})");
    let there: Vec<&str> = with("there").map(|r| r[0].as_str()).collect();
    if !there.is_empty() {
        message += &format!(". Already in /Game/Yoink, left as is: {}", there.join(", "));
    }
    // a material can arrive and still have a map that did not
    let failed: Vec<String> = results
        .iter()
        .filter(|r| r[1] == "failed" || !r[2].is_empty())
        .map(|r| format!("{} ({})", r[0], r[2]))
        .collect();
    if !failed.is_empty() {
        message += &format!(". Failed: {}", failed.join(", "));
    }
    if unsupported > 0 {
        message += &format!(". {} not supported", files_text(unsupported));
    }
    if with("done").next().is_none() && !failed.is_empty() {
        Err(message)
    } else {
        Ok(message)
    }
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let mut three = [0; 3];
        three[..chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes([0, three[0], three[1], three[2]]);
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                ABC[(bits >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

// --- for plugins ---

/// an import that a plugin runs itself. it removes `folder` and `copies` when done
#[derive(Serialize)]
pub struct Staged {
    pub folder: PathBuf,
    pub script: PathBuf,
    pub job: PathBuf,
    /// where the unreal script writes its report
    pub report: Option<PathBuf>,
    pub copies: PathBuf,
    pub notes: Vec<String>,
}

/// the copies and the script that sending makes, without running anything
pub fn stage(sending: &Sending, unreal: bool) -> Result<Staged, String> {
    let takes = if unreal { UNREAL_TYPES } else { BLENDER_TYPES };
    let unknown = sending
        .files
        .iter()
        .filter(|f| !takes.contains(&extension(f).as_str()));
    let (stage, folder, notes) = if unreal {
        let found = packages::find(&sending.files);
        let (stage, folder, mut notes) = stage_unreal_job(sending, found)?;
        // blender's script lists these itself
        notes.extend(
            unknown
                .filter(|f| extension(f) != "uasset")
                .map(|f| format!("{} (not supported)", name_of(f))),
        );
        (stage, folder, notes)
    } else {
        if unknown.count() == sending.files.len() && sending.materials.is_empty() {
            return Err("Blender cannot import any of the selected files".into());
        }
        stage_blender_job(sending)?
    };
    Ok(Staged {
        script: folder.join("import.py"),
        job: folder.join("job.json"),
        report: unreal.then(|| folder.join("report.json")),
        copies: stage.root().to_path_buf(),
        notes,
        folder,
    })
}

// --- other programs ---

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Program {
    pub name: String,
    pub exe: PathBuf,
}

/// Windows allows 32,767 characters, leave room
const COMMAND_LINE: usize = 32_000;

fn batches<'a>(exe: &Path, files: &'a [PathBuf]) -> Vec<&'a [PathBuf]> {
    // quotes and a space around each, and a path cannot hold a quote itself
    let length = |p: &Path| p.to_string_lossy().encode_utf16().count() + 3;
    let mut out = Vec::new();
    let (mut start, mut used) = (0, length(exe));
    for (i, file) in files.iter().enumerate() {
        if used + length(file) > COMMAND_LINE && i > start {
            out.push(&files[start..i]);
            (start, used) = (i, length(exe));
        }
        used += length(file);
    }
    if start < files.len() {
        out.push(&files[start..]);
    }
    out
}

/// starts the program with the files as arguments, more than once if they do
/// not fit on one command line. it gets the original paths, not copies: the user
/// chose this program to open these files
pub fn open_in(program: &Program, files: &[PathBuf]) -> Result<String, String> {
    let name = &program.name;
    if files.is_empty() {
        return Err("Select a file first".into());
    }
    // Windows would run these through cmd.exe instead of directly
    if ["bat", "cmd"].contains(&extension(&program.exe).as_str()) {
        return Err(format!(
            "Choose the program itself for {name}, not a script"
        ));
    }
    // a program cannot reach into an archive
    let real = packed::keep(files, u64::MAX).map_err(|e| format!("Cannot open in {name}: {e}"))?;
    for batch in batches(&program.exe, &real) {
        Command::new(&program.exe)
            .args(batch)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{name} did not start: {e}"))?;
    }
    let mut message = format!("{} opened in {name}", files_text(files.len()));
    if real != files {
        message += ". Files from an archive were opened as temporary copies";
    }
    Ok(message)
}

// --- copy to folder ---

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OnConflict {
    Skip,
    KeepBoth,
    Replace,
}

#[derive(Debug, PartialEq)]
pub struct Conflict {
    pub source: PathBuf,
    pub target: PathBuf,
}

/// files whose name is taken, in the folder or by an earlier one of the selection
pub fn conflicts(folder: &Path, files: &[PathBuf]) -> Vec<Conflict> {
    let mut names = HashSet::new();
    let mut out = Vec::new();
    for source in files {
        let Some(name) = source.file_name() else {
            continue;
        };
        let target = folder.join(name);
        let repeated = !names.insert(name.to_string_lossy().to_lowercase());
        if repeated || target.symlink_metadata().is_ok() {
            out.push(Conflict {
                source: source.clone(),
                target,
            });
        }
    }
    out
}

/// lower case parts without the \\?\ that canonicalize adds, to compare paths
fn parts(path: &Path) -> Vec<String> {
    let text = path.to_string_lossy().to_lowercase().replace('/', "\\");
    let text = match text.strip_prefix(r"\\?\unc\") {
        Some(share) => share,
        None => text.strip_prefix(r"\\?\").unwrap_or(&text),
    };
    text.split('\\')
        .filter(|p| !p.is_empty() && *p != ".")
        .map(String::from)
        .collect()
}

/// true if the folder is a root or below one, by its written or its real path
fn in_library(folder: &Path, roots: &[PathBuf]) -> io::Result<bool> {
    let written = std::path::absolute(folder)?;
    let real = fs::canonicalize(folder)?;
    Ok(roots.iter().any(|root| {
        let real_root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        parts(&real).starts_with(&parts(&real_root)) || parts(&written).starts_with(&parts(root))
    }))
}

/// "name.ext", then "name (2).ext" and so on
pub(crate) fn numbered(folder: &Path, name: &OsStr, n: u32) -> PathBuf {
    if n == 1 {
        return folder.join(name);
    }
    let name = Path::new(name);
    let mut out = name.file_stem().unwrap_or_default().to_os_string();
    out.push(format!(" ({n})"));
    if let Some(extension) = name.extension() {
        out.push(".");
        out.push(extension);
    }
    folder.join(out)
}

/// writes a file that must not exist yet, removing it again if that fails
fn copy_new(from: &mut File, target: &Path) -> io::Result<()> {
    let mut to = File::create_new(target)?;
    let written = io::copy(from, &mut to).and_then(|_| {
        if let Ok(time) = from.metadata()?.modified() {
            to.set_modified(time)?;
        }
        Ok(())
    });
    if written.is_err() {
        drop(to);
        let _ = fs::remove_file(target);
    }
    written
}

/// writes beside the old file and renames over it. the old one stays whole if
/// anything fails, and a link there is replaced, never written through
fn copy_over(from: &mut File, target: &Path) -> io::Result<()> {
    let beside = target.with_file_name(format!("yoink-{:x}.part", unique()));
    copy_new(from, &beside)?;
    let renamed = fs::rename(&beside, target);
    if renamed.is_err() {
        let _ = fs::remove_file(&beside);
    }
    renamed
}

enum Copied {
    New,
    Replaced,
    Skipped,
}

fn copy_one(
    folder: &Path,
    source: &Path,
    real: io::Result<packed::Real>,
    on_conflict: OnConflict,
    taken: &mut HashSet<String>,
) -> io::Result<Copied> {
    let name = source
        .file_name()
        .ok_or_else(|| io::Error::other("not a file"))?;
    let real = real?;
    if !real.path().metadata()?.is_file() {
        return Err(io::Error::other("not a file"));
    }
    let mut from = File::open(real.path())?;
    let repeated = !taken.insert(name.to_string_lossy().to_lowercase());
    // a second selected file of one name never replaces the first
    if on_conflict == OnConflict::Replace && !repeated {
        let target = folder.join(name);
        let existed = target.symlink_metadata().is_ok();
        if existed && fs::canonicalize(&target).ok() == fs::canonicalize(real.path()).ok() {
            return Ok(Copied::Skipped);
        }
        copy_over(&mut from, &target)?;
        return Ok(if existed {
            Copied::Replaced
        } else {
            Copied::New
        });
    }
    if on_conflict == OnConflict::Skip && repeated {
        return Ok(Copied::Skipped);
    }
    for n in 1.. {
        match copy_new(&mut from, &numbered(folder, name, n)) {
            Ok(()) => break,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                if on_conflict == OnConflict::Skip {
                    return Ok(Copied::Skipped);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(Copied::New)
}

/// changed copies waiting to go into a folder
#[derive(Clone, Debug, PartialEq)]
pub struct Made {
    pub files: Vec<PathBuf>,
    // the temp folder that holds them
    root: PathBuf,
    /// what could not be changed, empty when all went well
    pub note: String,
}

impl Made {
    pub fn remove(&self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// copies of the files, changed as the preset says
pub fn make(files: &[PathBuf], preset: &Preset) -> Result<Made, String> {
    let mut stage = Stage::make(files)?;
    let notes = preset::apply(&mut stage, preset, true, false);
    Ok(Made {
        files: stage.files.clone(),
        root: stage.root().to_path_buf(),
        note: preset::left(&notes),
    })
}

/// copies into a folder outside the library's roots
pub fn copy_to(
    folder: &Path,
    files: &[PathBuf],
    on_conflict: OnConflict,
    library_roots: &[PathBuf],
) -> Result<String, String> {
    match in_library(folder, library_roots) {
        Ok(false) => {}
        Ok(true) => {
            return Err(
                "That folder is in your library, which Yoink never changes. \
                        Choose a folder outside it."
                    .into(),
            );
        }
        Err(e) => return Err(format!("Cannot use {}: {e}", folder.display())),
    }
    let (mut copied, mut replaced, mut skipped) = (0, 0, 0);
    let mut failed = Vec::new();
    let mut taken = HashSet::new();
    // files of one rar or 7z are unpacked together. a zip gives one at a time, so that
    // the temp drive holds one at a time
    let together = |a: &PathBuf, b: &PathBuf| {
        let archive = packed::solid_kind(a);
        archive.is_some() && archive == packed::solid_kind(b)
    };
    for group in files.chunk_by(together) {
        for (source, real) in group.iter().zip(packed::open_all(group, false)) {
            match copy_one(folder, source, real, on_conflict, &mut taken) {
                Ok(Copied::New) => copied += 1,
                Ok(Copied::Replaced) => {
                    copied += 1;
                    replaced += 1;
                }
                Ok(Copied::Skipped) => skipped += 1,
                Err(e) => failed.push(format!("{} ({e})", name_of(source))),
            }
        }
    }
    let mut message = format!("{} copied to {}", files_text(copied), name_of(folder));
    if replaced > 0 {
        message += &format!(", {replaced} replaced");
    }
    if skipped > 0 {
        message += &format!(", {skipped} skipped");
    }
    if !failed.is_empty() {
        message += &format!(". Failed: {}", failed.join(", "));
    }
    if copied == 0 && !failed.is_empty() {
        Err(message)
    } else {
        Ok(message)
    }
}

/// true if `folder` is a root or below one, also when the folder does not exist yet
fn library_contains(folder: &Path, roots: &[PathBuf]) -> io::Result<bool> {
    let written = std::path::absolute(folder)?;
    let mut existing = folder.to_path_buf();
    let mut missing = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        missing.push(name.to_os_string());
        if !existing.pop() {
            break;
        }
    }
    let mut real = fs::canonicalize(&existing).unwrap_or(existing);
    for part in missing.iter().rev() {
        real.push(part);
    }
    Ok(roots.iter().any(|root| {
        let real_root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        parts(&real).starts_with(&parts(&real_root)) || parts(&written).starts_with(&parts(root))
    }))
}

/// copies files and the textures they name into a folder outside the library,
/// keeping their places so models still find their textures. never replaces a file
pub fn copy_with_textures(
    folder: &Path,
    files: &[PathBuf],
    library_roots: &[PathBuf],
) -> Result<String, String> {
    if files.is_empty() {
        return Err("Select a file first".into());
    }
    match library_contains(folder, library_roots) {
        Ok(false) => {}
        Ok(true) => {
            return Err(
                "That folder is in your library, which Yoink never changes. Choose a folder outside it."
                    .into(),
            );
        }
        Err(e) => return Err(format!("Cannot use {}: {e}", folder.display())),
    }
    copy_tree(folder, files)
}

/// the same copy without the library check, for the running app copying into a library folder
pub fn copy_into_library(folder: &Path, files: &[PathBuf]) -> Result<String, String> {
    if files.is_empty() {
        return Err("Select a file first".into());
    }
    copy_tree(folder, files)
}

fn copy_tree(folder: &Path, files: &[PathBuf]) -> Result<String, String> {
    for file in files {
        if !packed::exists(file) {
            return Err(format!("{} is missing on disk", name_of(file)));
        }
    }
    let stage = Stage::make(files)?;
    let (mut copied, mut skipped) = (0usize, 0usize);
    let mut failed = Vec::new();
    let mut big = Vec::new();
    for (source, staged) in stage.entries() {
        let relative = staged
            .strip_prefix(stage.root())
            .ok()
            .map(|p| p.components().skip(1).collect::<PathBuf>());
        let Some(relative) = relative else {
            failed.push(name_of(source));
            continue;
        };
        if relative
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            failed.push(name_of(source));
            continue;
        }
        let target = folder.join(&relative);
        let done = (|| -> io::Result<bool> {
            fs::create_dir_all(target.parent().unwrap_or(folder))?;
            let mut from = File::open(staged)?;
            match copy_new(&mut from, &target) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
                Err(e) => Err(e),
            }
        })();
        match done {
            Ok(true) => {
                copied += 1;
                if fs::metadata(&target).is_ok_and(|m| m.len() > 50 * 1024 * 1024) {
                    big.push(target);
                }
            }
            Ok(false) => skipped += 1,
            Err(e) => failed.push(format!("{} ({e})", name_of(source))),
        }
    }
    stage.remove();
    let mut message = format!("{} copied to {}", files_text(copied), name_of(folder));
    if !big.is_empty()
        && let Some(repo) = crate::repo::repo_above(folder)
        && let Ok(bare) = crate::repo::not_lfs(&repo, &big)
        && !bare.is_empty()
    {
        let names: Vec<String> = bare.iter().map(|f| name_of(f)).collect();
        message += &format!(
            ". Warning: {} over 50 MB and no Git LFS rule was found in this repo: {}",
            files_text(names.len()),
            names.join(", ")
        );
    }
    if skipped > 0 {
        message += &format!(", {skipped} already there and left alone");
    }
    if !failed.is_empty() {
        message += &format!(". Failed: {}", failed.join(", "));
    }
    if copied == 0 && !failed.is_empty() {
        Err(message)
    } else {
        Ok(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::materials::{Map, Role};

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("yoink-test-{name}-{:x}", unique()));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn file(path: PathBuf, text: &str) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn read(path: PathBuf) -> String {
        fs::read_to_string(path).unwrap()
    }

    #[test]
    fn copying_never_overwrites_unless_replace() {
        let root = folder("copy");
        let library = root.join("library");
        let a = file(library.join("a/x.txt"), "first");
        let b = file(library.join("b/X.txt"), "second");
        let files = [a.clone(), b];
        let roots = [library];
        let out = root.join("out");
        fs::create_dir(&out).unwrap();

        // two selected files of one name clash in an empty folder
        assert_eq!(conflicts(&out, &files).len(), 1);
        file(out.join("x.txt"), "old");
        assert_eq!(conflicts(&out, &files).len(), 2);

        let message = copy_to(&out, &files, OnConflict::Skip, &roots).unwrap();
        assert!(message.contains("2 skipped"), "{message}");
        assert_eq!(read(out.join("x.txt")), "old");

        copy_to(&out, &files, OnConflict::KeepBoth, &roots).unwrap();
        assert_eq!(read(out.join("x.txt")), "old");
        assert_eq!(read(out.join("x (2).txt")), "first");
        assert_eq!(read(out.join("X (3).txt")), "second");

        let message = copy_to(&out, &files, OnConflict::Replace, &roots).unwrap();
        assert!(message.contains("1 replaced"), "{message}");
        assert_eq!(read(out.join("x.txt")), "first");
        assert_eq!(read(a), "first");
        assert!(
            fs::read_dir(&out)
                .unwrap()
                .flatten()
                .all(|e| { !e.file_name().to_string_lossy().ends_with(".part") })
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_packed_file_is_copied_out_under_its_name() {
        let root = folder("packed");
        let library = root.join("library");
        fs::create_dir(&library).unwrap();
        let path = library.join("a.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("in/x.txt", options).unwrap();
        io::Write::write_all(&mut zip, b"packed").unwrap();
        zip.finish().unwrap();
        let out = root.join("out");
        fs::create_dir(&out).unwrap();
        let packed = path.join(r"in\x.txt");
        copy_to(&out, &[packed], OnConflict::Skip, &[library]).unwrap();
        assert_eq!(read(out.join("x.txt")), "packed");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replace_leaves_a_linked_library_file_alone() {
        let root = folder("link");
        let precious = file(root.join("library/x.txt"), "precious");
        let other = file(root.join("elsewhere/x.txt"), "other");
        let out = root.join("out");
        fs::create_dir(&out).unwrap();
        fs::hard_link(&precious, out.join("x.txt")).unwrap();
        copy_to(&out, &[other], OnConflict::Replace, &[root.join("library")]).unwrap();
        assert_eq!(read(out.join("x.txt")), "other");
        assert_eq!(read(precious), "precious");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_library_is_never_a_target() {
        let root = folder("root");
        let library = root.join("Library");
        fs::create_dir_all(library.join("inner")).unwrap();
        fs::create_dir(root.join("Library2")).unwrap();
        let source = file(root.join("s.txt"), "s");
        let junction = root.join("junction");
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&library)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(made.success());

        let shouted = PathBuf::from(library.to_string_lossy().to_uppercase() + "\\INNER\\");
        let inside = [
            library.clone(),
            shouted,
            junction.clone(),
            junction.join("inner"),
            library.join("inner/../inner"),
        ];
        let roots = [PathBuf::from(format!("{}/", library.display()))];
        for target in inside {
            let result = copy_to(
                &target,
                std::slice::from_ref(&source),
                OnConflict::Replace,
                &roots,
            );
            assert!(result.is_err(), "{}", target.display());
        }
        // a root that is itself given through the junction
        let through = copy_to(
            &library,
            std::slice::from_ref(&source),
            OnConflict::Skip,
            std::slice::from_ref(&junction),
        );
        assert!(through.is_err());
        assert_eq!(fs::read_dir(&library).unwrap().count(), 1);
        copy_to(&root.join("Library2"), &[source], OnConflict::Skip, &roots).unwrap();

        fs::remove_dir(junction).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn long_selections_are_split() {
        let exe = Path::new(r"C:\p.exe");
        let files: Vec<PathBuf> = (0..1000)
            .map(|i| PathBuf::from(format!(r"C:\{}\{i}", "d".repeat(100))))
            .collect();
        let batches = batches(exe, &files);
        assert!(batches.len() > 3);
        assert_eq!(batches.concat(), files);
        for batch in batches {
            let line: usize = batch.iter().map(|f| f.as_os_str().len() + 3).sum();
            assert!(line < 32_767);
        }
    }

    #[test]
    fn newest_blender_first() {
        let root = folder("blenders");
        for version in ["4.5", "5.2", "5.0", "4.10"] {
            file(root.join(format!("Blender {version}/blender.exe")), "");
        }
        fs::create_dir(root.join("Blender 9.9")).unwrap();
        let names: Vec<String> = versions_in(&root)
            .iter()
            .map(|exe| name_of(exe.parent().unwrap()))
            .collect();
        assert_eq!(
            names,
            ["Blender 5.2", "Blender 5.0", "Blender 4.10", "Blender 4.5"]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn base64_matches_the_standard() {
        let pairs = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
        ];
        for (text, coded) in pairs {
            assert_eq!(base64(text.as_bytes()), coded);
        }
    }

    /// answers like an editor: pong, connect back, one command, a long result
    fn fake_editor(
        group: SocketAddrV4,
        name: &'static str,
        serve: bool,
    ) -> std::thread::JoinHandle<String> {
        let editor = Link::open(group).unwrap();
        std::thread::spawn(move || {
            let mut buffer = vec![0; 65536];
            let until = Instant::now() + Duration::from_secs(8);
            while Instant::now() < until {
                let Ok(length) = editor.socket.recv(&mut buffer) else {
                    continue;
                };
                let message: Value = serde_json::from_slice(&buffer[..length]).unwrap();
                let from = message["source"].as_str().unwrap().to_string();
                if editor.read(&message, "ping") {
                    let data = json!({"project_name": name});
                    editor.send("pong", Some(&from), Some(data)).unwrap();
                } else if serve && editor.read(&message, "open_connection") {
                    let port = message["data"]["command_port"].as_u64().unwrap() as u16;
                    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
                    let mut bytes = Vec::new();
                    let command = loop {
                        let n = stream.read(&mut buffer).unwrap();
                        bytes.extend_from_slice(&buffer[..n]);
                        if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                            break value;
                        }
                    };
                    assert!(editor.read(&command, "command"));
                    assert_eq!(command["data"]["exec_mode"], "ExecuteFile");
                    let script = command["data"]["command"].as_str().unwrap().to_string();
                    // the report path is in the job, so write it as the script would
                    let job = script.split('\'').nth(1).unwrap();
                    let job = String::from_utf8(unbase64(job)).unwrap();
                    let job = fs::read_to_string(job).unwrap();
                    let listed = job.clone();
                    let job: Value = serde_json::from_str(&job).unwrap();
                    // what the editor is told to read is there while it reads
                    let mut report = Vec::new();
                    for file in job["files"].as_array().unwrap() {
                        let file = Path::new(file.as_str().unwrap());
                        assert!(file.is_file(), "{}", file.display());
                        let name = name_of(file);
                        let state = if name == "b.fbx" { "there" } else { "done" };
                        report.push(json!([name, state, ""]));
                    }
                    for material in job["materials"].as_array().unwrap() {
                        for map in material["maps"].as_array().unwrap() {
                            assert!(Path::new(map["path"].as_str().unwrap()).is_file(), "{map}");
                        }
                        report.push(json!([material["name"], "done", ""]));
                    }
                    let report = Value::from(report);
                    fs::write(job["report"].as_str().unwrap(), report.to_string()).unwrap();
                    let data = json!({"success": true, "result": "x}".repeat(100_000)});
                    let answer = editor.message("command_result", Some(&from), Some(data));
                    for piece in answer.chunks(3000) {
                        stream.write_all(piece).unwrap();
                    }
                    return format!("{script}\n{listed}");
                }
            }
            String::new()
        })
    }

    fn unbase64(text: &str) -> Vec<u8> {
        let (mut bits, mut count, mut out) = (0u32, 0, Vec::new());
        for c in text.bytes().take_while(|c| *c != b'=') {
            let value = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                _ => 63,
            };
            bits = bits << 6 | u32::from(value);
            count += 6;
            if count >= 8 {
                count -= 8;
                out.push((bits >> count) as u8);
            }
        }
        out
    }

    #[test]
    fn talks_to_a_fake_editor() {
        // not the engine's port, so a real editor never hears this
        let group = SocketAddrV4::new(Ipv4Addr::new(239, 0, 0, 1), 47_611);
        let server = fake_editor(group, "Game", true);
        let editors = editors_on(group, Duration::from_secs(2)).unwrap();
        assert_eq!(editors.len(), 1);
        assert_eq!(editors[0].project, "Game");
        let source = folder("fake").join("a 'b' ünï");
        let files = vec![
            file(source.join("a.fbx"), "x"),
            file(source.join("b.fbx"), "x"),
            source.join("x.zip"),
        ];
        let message = send_on(group, &editors[0], &files.into()).unwrap();
        assert!(
            message.starts_with("1 file sent to Unreal (Game)"),
            "{message}"
        );
        assert!(message.contains("left as is: b.fbx"), "{message}");
        assert!(message.contains("1 file not supported"), "{message}");
        let script = server.join().unwrap();
        assert!(!script.contains("ünï"), "a source path reached the editor");
    }

    /// every file below a folder: name, time and content
    fn listing(folder: &Path) -> Vec<(PathBuf, SystemTime, Vec<u8>)> {
        let mut all = Vec::new();
        for entry in fs::read_dir(folder).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                all.append(&mut listing(&path));
            } else {
                let time = entry.metadata().unwrap().modified().unwrap();
                all.push((path.clone(), time, fs::read(path).unwrap()));
            }
        }
        all.sort();
        all
    }

    /// a library with the kinds of models that bring other files along
    fn models() -> (PathBuf, Vec<PathBuf>) {
        let library = folder("library").join("pack");
        let at = |name: &str| library.join(name);
        let absolute = at(r"shared\abs.png");
        let fbx = format!(
            "; FBX 7.4.0\nObjects: {{\n  Texture: 1 {{\n    RelativeFilename: \"tex\\a.png\"\n    \
             FileName: \"{}\"\n    RelativeFilename: \"..\\other\\up.png\"\n  }}\n}}\n",
            absolute.display()
        );
        let gltf = r#"{"buffers":[{"uri":"g.bin"}],"images":[{"uri":"tex/a.png"}]}"#;
        for (name, text) in [
            (r"m\thing.fbx", fbx.as_str()),
            (r"m\thing.fbm\embedded.png", "e"),
            (r"m\tex\a.png", "a"),
            (r"other\up.png", "u"),
            (r"shared\abs.png", "s"),
            (r"m\thing.obj", "mtllib thing.mtl\nv 0 0 0\n"),
            (r"m\thing.mtl", "newmtl a\nmap_Kd maps/wood.png\n"),
            (r"m\maps\wood.png", "w"),
            (r"m\g.gltf", gltf),
            (r"m\g.bin", "b"),
        ] {
            file(at(name), text);
        }
        let mut locked = fs::metadata(at(r"m\tex\a.png")).unwrap().permissions();
        locked.set_readonly(true);
        fs::set_permissions(at(r"m\tex\a.png"), locked).unwrap();
        let files = [r"m\thing.fbx", r"m\thing.obj", r"m\g.gltf"].map(at);
        (library, files.to_vec())
    }

    fn assert_copied(copies: &[PathBuf]) {
        let beside = |i: usize, name: &str| {
            let path = copies[i].parent().unwrap().join(name);
            assert!(path.is_file(), "{}", path.display());
            assert!(!fs::metadata(path).unwrap().permissions().readonly());
        };
        for name in [
            r"tex\a.png",
            r"thing.fbm\embedded.png",
            "abs.png",
            r"..\other\up.png",
        ] {
            beside(0, name);
        }
        beside(1, "thing.mtl");
        beside(1, r"maps\wood.png");
        beside(2, "g.bin");
        beside(2, r"tex\a.png");
    }

    /// two sets with a map of the same name, one of them read only
    fn sets(library: &Path) -> Vec<Material> {
        let set = |name: &str, maps: &[(Role, &str)]| Material {
            name: name.into(),
            maps: maps
                .iter()
                .map(|(role, path)| Map {
                    role: *role,
                    path: library.join(path),
                })
                .collect(),
            directx: true,
        };
        file(library.join(r"other\a.png"), "other a");
        vec![
            set(
                "wood",
                &[
                    (Role::Color, r"m\tex\a.png"),
                    (Role::Normal, r"shared\abs.png"),
                ],
            ),
            set("stone", &[(Role::Color, r"other\a.png")]),
        ]
    }

    /// the maps of a job are copies with the content of their sources
    fn assert_sets_copied(job: &Value) {
        assert_eq!(job["materials"][0]["name"], "wood");
        assert_eq!(job["materials"][0]["directx"], true);
        assert_eq!(job["materials"][0]["maps"][1]["role"], "normal");
        for (material, map, text) in [(0, 0, "a"), (0, 1, "s"), (1, 0, "other a")] {
            let path = job["materials"][material]["maps"][map]["path"]
                .as_str()
                .unwrap();
            assert!(path.contains("yoink-export"), "{path}");
            assert_eq!(read(path.into()), text);
        }
    }

    #[test]
    fn blender_only_gets_copies() {
        let (library, files) = models();
        let materials = sets(&library);
        let before = listing(&library);
        let sending = Sending {
            files,
            materials,
            preset: None,
        };
        let (command, _) = blender_command(Path::new("blender"), &[], &[], &sending).unwrap();
        let args: Vec<String> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let job = fs::read_to_string(args.last().unwrap()).unwrap();
        let text = format!("{} {job}", args.join(" ")).to_lowercase();
        let root = library.to_string_lossy().to_lowercase();
        assert!(!text.contains(&root), "{text}");
        assert!(!text.replace("\\\\", "\\").contains(&root), "{text}");
        let job: Value = serde_json::from_str(&job).unwrap();
        assert_sets_copied(&job);
        let job: Vec<(PathBuf, Option<String>)> =
            serde_json::from_value(job["files"].clone()).unwrap();
        let copies: Vec<PathBuf> = job.into_iter().map(|(copy, _)| copy).collect();
        assert_copied(&copies);
        assert_eq!(listing(&library), before);
        let root = std::env::temp_dir().join("yoink-export");
        let ours = copies[0]
            .strip_prefix(&root)
            .unwrap()
            .iter()
            .next()
            .unwrap();
        fs::remove_dir_all(root.join(ours)).unwrap();
    }

    #[test]
    fn unreal_only_gets_copies() {
        let (library, files) = models();
        let materials = sets(&library);
        let before = listing(&library);
        let group = SocketAddrV4::new(Ipv4Addr::new(239, 0, 0, 1), 47_613);
        let server = fake_editor(group, "Game", true);
        let editors = editors_on(group, Duration::from_secs(2)).unwrap();
        let sending = Sending {
            files,
            materials,
            preset: None,
        };
        let message = send_on(group, &editors[0], &sending).unwrap();
        assert_eq!(message, "3 files and 2 materials sent to Unreal (Game)");
        let text = server.join().unwrap().replace("\\\\", "\\").to_lowercase();
        assert!(
            !text.contains(&library.to_string_lossy().to_lowercase()),
            "{text}"
        );
        assert!(text.contains("yoink-export"), "{text}");
        assert_eq!(listing(&library), before);
    }

    fn placed() -> Sending {
        let files = vec![file(folder("placed").join("a.usda"), "#usda 1.0\n")];
        let preset = Some(Preset {
            scale: 0.01,
            turn: Turn::YToZ,
            ..Preset::default()
        });
        Sending {
            files,
            preset,
            ..Sending::default()
        }
    }

    fn assert_placed(job: &str) {
        let said = job.contains(r#""scale":0.01"#) && job.contains(r#""turn":90"#);
        assert!(said, "{job}");
    }

    #[test]
    fn blender_is_told_the_scale_and_turn() {
        let (stage, temp, _) = stage_blender_job(&placed()).unwrap();
        assert_placed(&fs::read_to_string(temp.join("job.json")).unwrap());
        stage.remove();
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn unreal_is_told_the_scale_and_turn() {
        let group = SocketAddrV4::new(Ipv4Addr::new(239, 0, 0, 1), 47_615);
        let server = fake_editor(group, "Game", true);
        let editors = editors_on(group, Duration::from_secs(2)).unwrap();
        let message = send_on(group, &editors[0], &placed()).unwrap();
        assert_eq!(
            message,
            "1 file sent to Unreal (Game). Left as is: a.usda (scale and turn not applied)"
        );
        assert_placed(&server.join().unwrap());
    }

    #[test]
    fn reports_on_materials_read_like_those_on_files() {
        let row = |name: &str, state: &str, why: &str| [name, state, why].map(String::from);
        let rows = [row("a", "done", ""), row("b", "done", "")];
        assert_eq!(
            summary("P", &rows, 0, 0).unwrap(),
            "2 materials sent to Unreal (P)"
        );
        let rows = [
            row("a", "done", "x.png: not imported"),
            row("b", "there", ""),
        ];
        assert_eq!(
            summary("P", &rows, 0, 0).unwrap(),
            "1 material sent to Unreal (P). Already in /Game/Yoink, left as is: b. \
             Failed: a (x.png: not imported)"
        );
        let rows = [row("a", "failed", "no")];
        assert_eq!(
            summary("P", &rows, 0, 0).unwrap_err(),
            "0 materials sent to Unreal (P). Failed: a (no)"
        );
    }

    #[test]
    fn a_file_that_cannot_be_copied_stops_the_export() {
        let gone = folder("gone").join("no.fbx");
        let error = send_to_blender(&vec![gone].into());
        assert!(error.is_err_and(|e| e.contains("no.fbx") || e.contains("Blender was not found")));
    }

    #[test]
    fn nothing_listens_beyond_this_machine() {
        let group = SocketAddrV4::new(Ipv4Addr::new(239, 0, 0, 1), 47_614);
        let link = Link::open(group).unwrap();
        assert!(link.socket.local_addr().unwrap().ip().is_loopback());
    }

    #[test]
    fn lists_several_editors_and_explains_none() {
        let group = SocketAddrV4::new(Ipv4Addr::new(239, 0, 0, 1), 47_612);
        let nobody = editors_on(group, Duration::from_millis(500)).unwrap_err();
        assert!(nobody.contains("Enable Remote Execution"));
        let _one = fake_editor(group, "One", false);
        let _two = fake_editor(group, "Two", false);
        let mut names: Vec<String> = editors_on(group, Duration::from_secs(2))
            .unwrap()
            .into_iter()
            .map(|e| e.project)
            .collect();
        names.sort();
        assert_eq!(names, ["One", "Two"]);
    }

    /// cargo test real_blender -- --ignored --nocapture, with files of a copied or made up
    /// folder in YOINK_FILES, separated by |, and maybe a script to look at the scene in
    /// YOINK_CHECK
    #[test]
    #[ignore]
    fn real_blender() {
        let files = wanted_files();
        let before = listing_of(&files);
        let check = std::env::var("YOINK_CHECK").ok();
        let after: Vec<&str> = check
            .iter()
            .flat_map(|c| ["--python", c.as_str()])
            .collect();
        for exe in blenders() {
            println!("{}", exe.display());
            let quiet = [
                "--background",
                "--factory-startup",
                "--python-exit-code",
                "1",
            ];
            let status = blender_command(&exe, &quiet, &after, &files.clone().into())
                .unwrap()
                .0
                .status()
                .unwrap();
            assert!(status.success());
            assert_eq!(listing_of(&files), before);
        }
    }

    /// cargo test real_unreal -- --ignored --nocapture, with an editor open, its project in
    /// YOINK_PROJECT and files of a copied or made up folder in YOINK_FILES, separated by |
    #[test]
    #[ignore]
    fn real_unreal() {
        let files = wanted_files();
        let before = listing_of(&files);
        let project = std::env::var("YOINK_PROJECT").unwrap();
        let editors = unreal_editors().unwrap();
        let editor = editors.iter().find(|e| e.project == project).unwrap();
        println!("{}", send_to_unreal(editor, &files.clone().into()).unwrap());
        assert_eq!(listing_of(&files), before);
    }

    fn wanted_files() -> Vec<PathBuf> {
        std::env::var("YOINK_FILES")
            .unwrap()
            .split('|')
            .map(PathBuf::from)
            .collect()
    }

    fn listing_of(files: &[PathBuf]) -> Vec<(PathBuf, SystemTime, Vec<u8>)> {
        files
            .iter()
            .flat_map(|f| listing(f.parent().unwrap()))
            .collect()
    }
}

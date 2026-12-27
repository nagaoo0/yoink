//! a listener on this PC for yoink-cli and coding agents; only changes the lists, never files

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rune::{El, col, icon, text};
use rune_kit::glyphs::CHECK;
use serde_json::{Value, json};
use yoink::indexer::AgentHandle;

use crate::state::State;
use crate::theme;
use crate::widgets::button;

pub struct AgentLink {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    file: PathBuf,
}

impl AgentLink {
    pub fn start(data_dir: &Path, handle: AgentHandle) -> Result<AgentLink, String> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| format!("Could not open the local listener: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Could not read the listener address: {e}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Could not set up the local listener: {e}"))?;
        let key = random_key();
        let file = data_dir.join("agent.json");
        let text = serde_json::to_vec(&json!({"port": port, "key": key})).unwrap_or_default();
        let new = data_dir.join("agent.json.new");
        fs::write(&new, text).map_err(|e| format!("Could not write {}: {e}", new.display()))?;
        fs::rename(&new, &file).map_err(|e| format!("Could not write {}: {e}", file.display()))?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = serve_one(stream, &key, &handle);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(50)),
                }
            }
        });
        Ok(AgentLink {
            port,
            stop,
            thread: Some(thread),
            file,
        })
    }
}

impl Drop for AgentLink {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // wakes nothing but makes sure the accept loop ends quickly
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = fs::remove_file(&self.file);
    }
}

fn serve_one(mut stream: TcpStream, key: &str, handle: &AgentHandle) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut line = String::new();
    {
        let mut reader = BufReader::new(stream.try_clone()?);
        reader.read_line(&mut line)?;
    }
    let reply = match serde_json::from_str::<Value>(&line) {
        Ok(request) => answer(&request, key, handle),
        Err(e) => json!({"ok": false, "error": format!("request is not valid JSON: {e}")}),
    };
    stream.write_all(serde_json::to_string(&reply).unwrap_or_default().as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()
}

fn answer(request: &Value, key: &str, handle: &AgentHandle) -> Value {
    if request.get("key").and_then(Value::as_str) != Some(key) {
        return json!({"ok": false, "error": "wrong key"});
    }
    let action = request.get("action").and_then(Value::as_str).unwrap_or("");
    let result: Result<Value, String> = match action {
        "ping" => Ok(json!({"ok": true, "action": "ping"})),
        "tag" | "untag" => {
            let name = string(request, "name");
            let files = strings(request, "files");
            match (name, files) {
                (Ok(name), Ok(files)) if action == "tag" => handle
                    .tag(&name, files)
                    .map(|()| json!({"ok": true, "action": action})),
                (Ok(name), Ok(files)) => handle
                    .untag(&name, files)
                    .map(|()| json!({"ok": true, "action": action})),
                (Err(e), _) | (_, Err(e)) => Err(e),
            }
        }
        "collect" => {
            let name = string(request, "name");
            let add = strings_or_empty(request, "add");
            let remove = strings_or_empty(request, "remove");
            match (name, add, remove) {
                (Ok(name), Ok(add), Ok(remove)) => handle
                    .collect(&name, add, remove)
                    .map(|()| json!({"ok": true, "action": action})),
                (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => Err(e),
            }
        }
        "link" | "unlink" => {
            let (a, b) = (string(request, "a"), string(request, "b"));
            match (a, b) {
                (Ok(a), Ok(b)) => handle
                    .link(&a, &b, action == "link")
                    .map(|()| json!({"ok": true, "action": action})),
                (Err(e), _) | (_, Err(e)) => Err(e),
            }
        }
        "move" => {
            let moves = parse_moves(request);
            let code = request
                .get("code")
                .and_then(Value::as_str)
                .map(str::to_owned);
            match moves {
                Ok(moves) => handle.move_files(moves, code).map(|mut value| {
                    value["ok"] = json!(true);
                    value
                }),
                Err(e) => Err(e),
            }
        }
        "undo" => {
            let id = match request.get("id") {
                None | Some(Value::Null) => Ok(None),
                Some(value) => value
                    .as_i64()
                    .map(Some)
                    .ok_or_else(|| "'id' must be a number".to_owned()),
            };
            match id {
                Ok(id) => handle.undo(id),
                Err(e) => Err(e),
            }
        }
        "copy" => {
            let files = strings(request, "files");
            let to = string(request, "to");
            match (files, to) {
                (Ok(files), Ok(to)) => handle.copy_into(files, to),
                (Err(e), _) | (_, Err(e)) => Err(e),
            }
        }
        "queue-delete" => {
            let files = strings(request, "files");
            let reason = request
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let remove = request
                .get("remove")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match files {
                Ok(files) => handle.queue_delete(files, reason, remove),
                Err(e) => Err(e),
            }
        }
        other => Err(format!(
            "unknown action '{other}'; this version of Yoink answers ping, tag, untag, collect, link, unlink, move, undo, copy and queue-delete"
        )),
    };
    match result {
        Ok(mut value) => {
            if value.get("ok").is_none() {
                value["ok"] = json!(true);
            }
            value
        }
        Err(e) => json!({"ok": false, "error": e}),
    }
}

fn parse_moves(request: &Value) -> Result<Vec<(String, String)>, String> {
    let Some(items) = request.get("moves").and_then(Value::as_array) else {
        return Err("'moves' must be a list of {\"from\": ..., \"to\": ...} objects".into());
    };
    if items.is_empty() {
        return Err("'moves' is empty".into());
    }
    let mut moves = Vec::new();
    for item in items {
        let from =
            string(item, "from").map_err(|e| format!("each move needs a from and a to: {e}"))?;
        let to = string(item, "to").map_err(|e| format!("each move needs a from and a to: {e}"))?;
        moves.push((from, to));
    }
    Ok(moves)
}

fn string(request: &Value, name: &str) -> Result<String, String> {
    request
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("'{name}' must be a string"))
}

fn strings_or_empty(request: &Value, name: &str) -> Result<Vec<String>, String> {
    match request.get(name) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("'{name}' must be a list of file paths"))
            })
            .collect(),
        Some(_) => Err(format!("'{name}' must be a list of file paths")),
    }
}

fn strings(request: &Value, name: &str) -> Result<Vec<String>, String> {
    let files = strings_or_empty(request, name)?;
    if files.is_empty() {
        return Err(format!("'{name}' needs at least one file path"));
    }
    Ok(files)
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn SystemFunction036(data: *mut u8, len: u32) -> u8;
}

fn random_key() -> String {
    let mut bytes = [0u8; 32];
    // SAFETY: writes at most 32 bytes into the buffer we own
    let ok = unsafe { SystemFunction036(bytes.as_mut_ptr(), 32) } != 0;
    if !ok {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        bytes[..16].copy_from_slice(&now.to_le_bytes());
        bytes[16..].copy_from_slice(&u128::from(std::process::id()).to_le_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// the switch in the About panel
pub fn toggle(s: &State) -> El {
    let on = s.settings.agents_on;
    let mut mark = col().size(theme::ICON, theme::ICON).center();
    if on {
        mark = mark.child(icon(&CHECK, theme::ICON_SMALL).color(theme::text()));
    }
    button("agents-on", "Let coding agents make changes")
        .role("checkbox")
        .checked(on)
        .fill(theme::control())
        .child(mark)
        .child(
            text("Let coding agents make changes")
                .font(theme::LABEL)
                .color(theme::text()),
        )
        .on_press(State::toggle_agents_setting)
}

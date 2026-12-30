//! looking for a newer release on github, and downloading and starting its installer

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::time::{SystemTime, UNIX_EPOCH};

use rune::{El, Tx, row, text};
use rune_kit::glyphs::CHECK;
use serde_json::Value;
use sha2::{Digest, Sha256};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::state::State;
use crate::theme;
use crate::widgets::{button, filled_button};

const LATEST: &str = "https://api.github.com/repos/nagaoo0/yoink/releases/latest";
const RELEASES: &str = "https://github.com/nagaoo0/yoink/releases/";
const DAY: u64 = 24 * 60 * 60;

#[derive(Debug)]
pub struct Release {
    pub version: String,
    pub page: String,
    /// none when the release has no installer that can be checked
    pub setup: Option<Setup>,
}

#[derive(Debug)]
pub struct Setup {
    pub url: String,
    pub sha256: String,
}

#[derive(Default)]
pub struct Updates {
    /// there is an uninstaller beside the program
    pub installed: bool,
    /// a newer version
    pub found: Option<Release>,
    /// a check has had an answer
    checked: bool,
    /// the running check was asked for, so its error shows
    asked: bool,
    failed: Option<String>,
    /// the notice is hidden until the next start
    later: bool,
    checking: Option<Receiver<Result<Option<Release>, String>>>,
    downloading: Option<Receiver<Result<PathBuf, String>>>,
}

pub fn installed() -> bool {
    std::env::current_exe().is_ok_and(|exe| exe.with_file_name("unins000.exe").is_file())
}

fn folder() -> PathBuf {
    std::env::temp_dir().join("yoink-update")
}

/// what an earlier update left behind
pub fn clean_up() {
    std::thread::spawn(|| {
        let _ = fs::remove_dir_all(folder());
    });
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs())
}

// a clock that was set back counts too
fn due(last: u64, now: u64) -> bool {
    now.abs_diff(last) >= DAY
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let parts: Option<Vec<u32>> = version.split('.').map(|p| p.parse().ok()).collect();
    parts?.try_into().ok()
}

fn ours(url: &Value) -> Option<String> {
    let url = url.as_str()?;
    url.starts_with(RELEASES).then(|| url.to_owned())
}

/// the release in github's answer, if it is newer than `current`
fn parse(json: &str, current: &str) -> Option<Release> {
    let json: Value = serde_json::from_str(json).ok()?;
    if json["draft"] == true || json["prerelease"] == true {
        return None;
    }
    let tag = json["tag_name"].as_str()?;
    let version = numbers(tag.strip_prefix('v').unwrap_or(tag))?;
    if version <= numbers(current)? {
        return None;
    }
    let setup = json["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| {
            a["name"]
                .as_str()
                .is_some_and(|n| n.ends_with("-setup.exe"))
        })
        .and_then(|a| {
            let sha256 = a["digest"].as_str()?.strip_prefix("sha256:")?;
            let hex = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit());
            Some(Setup {
                url: ours(&a["browser_download_url"])?,
                sha256: hex.then(|| sha256.to_ascii_lowercase())?,
            })
        });
    let [major, minor, patch] = version;
    Some(Release {
        version: format!("{major}.{minor}.{patch}"),
        page: ours(&json["html_url"])?,
        setup,
    })
}

/// windows' own curl, without a window
fn curl() -> Command {
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut command = Command::new(Path::new(&windows).join(r"System32\curl.exe"));
    command
        .args(["--proto", "=https", "--proto-redir", "=https"])
        .args(["--fail", "--silent", "--show-error", "--location"])
        .creation_flags(CREATE_NO_WINDOW);
    command
}

fn run(command: &mut Command) -> Result<(bool, String, String), String> {
    let out = command
        .output()
        .map_err(|e| format!("Could not run curl: {e}"))?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    Ok((out.status.success(), text(&out.stdout), text(&out.stderr)))
}

fn latest() -> Result<Option<Release>, String> {
    let mut command = curl();
    command.args(["--max-time", "20", "--write-out", "\n%{http_code}", LATEST]);
    let (ok, out, error) = run(&mut command)?;
    let (body, code) = out.rsplit_once('\n').unwrap_or(("", &out));
    // nothing has been published yet
    if code == "404" {
        return Ok(None);
    }
    if !ok {
        return Err(format!("Could not check for updates: {error}"));
    }
    Ok(parse(body, env!("CARGO_PKG_VERSION")))
}

/// deletes the file if it is not the one the release names
fn verify(path: &Path, sha256: &str) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|e| format!("Could not read the download: {e}"))?;
    let hash = Sha256::digest(&bytes);
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    if hex != sha256 {
        let _ = fs::remove_file(path);
        return Err("The download did not match the release, so it was deleted.".into());
    }
    Ok(())
}

fn download(version: &str, setup: &Setup) -> Result<PathBuf, String> {
    let folder = folder();
    fs::create_dir_all(&folder).map_err(|e| format!("Could not make {}: {e}", folder.display()))?;
    let path = folder.join(format!("Yoink-{version}-setup.exe"));
    let mut command = curl();
    command
        .args(["--speed-limit", "1000", "--speed-time", "30"])
        .args(["--max-filesize", "1000000000", "--output"])
        .arg(&path)
        .arg(&setup.url);
    let (ok, _, error) = run(&mut command)?;
    if !ok {
        let _ = fs::remove_file(&path);
        return Err(format!("Could not download the update: {error}"));
    }
    verify(&path, &setup.sha256)?;
    Ok(path)
}

impl State {
    /// once a day, only for an installed yoink
    pub fn auto_check(&mut self) {
        if self.update.installed
            && !self.settings.update_check_off
            && due(self.settings.update_checked, now())
        {
            self.start_check();
        }
    }

    pub(crate) fn check_now(&mut self) {
        self.update.asked = true;
        self.update.later = false;
        self.start_check();
    }

    fn start_check(&mut self) {
        if self.update.checking.is_some() {
            return;
        }
        self.settings.update_checked = now();
        self.save_settings();
        self.update.failed = None;
        let (tx, rx) = mpsc::channel();
        self.update.checking = Some(rx);
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let _ = tx.send(latest());
            if let Some(wake) = waker {
                wake();
            }
        });
    }

    pub(crate) fn start_download(&mut self) {
        let Some(release) = &self.update.found else {
            return;
        };
        let Some(setup) = &release.setup else {
            return;
        };
        let version = release.version.clone();
        let (url, sha256) = (setup.url.clone(), setup.sha256.clone());
        let (tx, rx) = mpsc::channel();
        self.update.downloading = Some(rx);
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let _ = tx.send(download(&version, &Setup { url, sha256 }));
            if let Some(wake) = waker {
                wake();
            }
        });
    }

    pub fn poll_update(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        if let Some(answer) = self
            .update
            .checking
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            self.update.checking = None;
            let asked = std::mem::take(&mut self.update.asked);
            match answer {
                Ok(found) => {
                    self.update.found = found;
                    self.update.checked = true;
                }
                Err(e) if asked => self.update.failed = Some(e),
                Err(_) => {}
            }
            changed = true;
        }
        let downloading = self.update.downloading.as_ref();
        if let Some(done) = downloading.and_then(|rx| rx.try_recv().ok()) {
            self.update.downloading = None;
            let started = done.and_then(|setup| {
                Command::new(setup)
                    .args(["/SILENT", "/NORESTART", "/UPDATE"])
                    .spawn()
                    .map_err(|e| format!("Could not start the installer: {e}"))
            });
            match started {
                Ok(_) => self.quit(tx),
                Err(e) => self.error = Some(e),
            }
            changed = true;
        }
        changed
    }

    fn toggle_update_setting(&mut self) {
        self.settings.update_check_off = !self.settings.update_check_off;
        self.save_settings();
    }
}

impl Updates {
    /// whether the notice offers to install what was found
    pub fn ready(&self) -> bool {
        let setup = self.found.as_ref().is_some_and(|r| r.setup.is_some());
        self.installed && setup && self.downloading.is_none()
    }
}

/// in the status bar while there is a newer version
pub fn notice(s: &State) -> Option<El> {
    let release = s.update.found.as_ref()?;
    let downloading = s.update.downloading.is_some();
    if s.update.later && !downloading {
        return None;
    }
    let version = &release.version;
    let words = if downloading {
        format!("Downloading Yoink {version}")
    } else {
        format!("Yoink {version} is available.")
    };
    let mut line = row()
        .key("update-notice")
        .h_full()
        .shrink()
        .min_w(0.0)
        .gap(theme::GAP)
        .center_y()
        .child(
            text(words)
                .font(theme::CAPTION)
                .color(theme::text())
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    if downloading {
        return Some(line);
    }
    if s.update.ready() {
        line = line.child(
            filled_button("update-now", "Update and restart")
                .h_full()
                .on_press(State::start_download),
        );
    }
    let page = release.page.clone();
    Some(
        line.child(filled_button("update-new", "What's new").h_full().on_press(
            move |s: &mut State, tx: &mut Tx| {
                if let Err(e) = tx.open_url(&page) {
                    s.error = Some(format!("Could not open {page}: {e}"));
                }
            },
        ))
        .child(
            filled_button("update-later", "Later")
                .h_full()
                .on_press(|s: &mut State| s.update.later = true),
        ),
    )
}

/// the button in the About panel and what the last check said
pub fn status(s: &State) -> El {
    let update = &s.update;
    let said = if update.checking.is_some() {
        "Checking...".into()
    } else if let Some(e) = &update.failed {
        e.clone()
    } else if let Some(release) = &update.found {
        format!("Yoink {} is available", release.version)
    } else if update.checked {
        "Yoink is up to date".into()
    } else {
        String::new()
    };
    row()
        .w_full()
        .gap(theme::GAP)
        .center_y()
        .child(filled_button("check-updates", "Check for updates").on_press(State::check_now))
        .child(
            text(said)
                .key("update-status")
                .grow(1.0)
                .min_w(0.0)
                .wrap()
                .font(theme::BODY)
                .color(theme::text_dim()),
        )
}

/// the switch in the About panel
pub fn toggle(s: &State) -> El {
    let on = !s.settings.update_check_off;
    let mut mark = rune::col().size(theme::ICON, theme::ICON).center();
    if on {
        mark = mark.child(rune::icon(&CHECK, theme::ICON_SMALL).color(theme::text()));
    }
    button("daily-update-check", "Look for updates once a day")
        .role("checkbox")
        .checked(on)
        .fill(theme::control())
        .child(mark)
        .child(
            text("Look for updates once a day")
                .font(theme::LABEL)
                .color(theme::text()),
        )
        .on_press(State::toggle_update_setting)
}

/// the demo library with the notice showing
pub fn notice_scene(s: &mut State) {
    crate::demo::demo(s);
    s.update.installed = true;
    s.update.found = Some(Release {
        version: "0.2.0".into(),
        page: format!("{RELEASES}tag/v0.2.0"),
        setup: Some(Setup {
            url: format!("{RELEASES}download/v0.2.0/Yoink-0.2.0-setup.exe"),
            sha256: "0".repeat(64),
        }),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn answer(tag: &str) -> Value {
        json!({
            "tag_name": tag,
            "html_url": format!("{RELEASES}tag/{tag}"),
            "draft": false,
            "prerelease": false,
            "assets": [{
                "name": "Yoink-setup.exe",
                "browser_download_url": format!("{RELEASES}download/{tag}/Yoink-setup.exe"),
                "digest": format!("sha256:{}", "A".repeat(64)),
            }],
        })
    }

    #[test]
    fn only_a_newer_release_counts() {
        let newer = |tag: &str, current| parse(&answer(tag).to_string(), current);
        let release = newer("v0.2.0", "0.1.0").unwrap();
        assert_eq!(release.version, "0.2.0");
        assert_eq!(release.setup.unwrap().sha256, "a".repeat(64));
        assert!(newer("0.10.0", "0.9.0").is_some());
        assert!(newer("v0.9.0", "0.10.0").is_none());
        assert!(newer("v0.1.0", "0.1.0").is_none());
        assert!(newer("v0.0.9", "0.1.0").is_none());
        for tag in ["nightly", "v1.2", "v1.2.3.4", "v1.2.x"] {
            assert!(newer(tag, "0.1.0").is_none(), "{tag}");
        }
        for flag in ["draft", "prerelease"] {
            let mut json = answer("v0.2.0");
            json[flag] = true.into();
            assert!(parse(&json.to_string(), "0.1.0").is_none(), "{flag}");
        }
        assert!(parse("not json", "0.1.0").is_none());
    }

    #[test]
    fn an_installer_needs_our_address_and_a_digest() {
        for (field, value) in [
            (
                "browser_download_url",
                json!("https://example.com/x-setup.exe"),
            ),
            ("digest", Value::Null),
            ("digest", json!("sha256:1234")),
            ("digest", json!(format!("sha256:{}", "g".repeat(64)))),
            ("name", json!("Yoink.zip")),
        ] {
            let mut json = answer("v0.2.0");
            json["assets"][0][field] = value;
            let release = parse(&json.to_string(), "0.1.0").unwrap();
            assert!(release.setup.is_none(), "{field}");
        }
        let mut json = answer("v0.2.0");
        json["html_url"] = "https://example.com/".into();
        assert!(parse(&json.to_string(), "0.1.0").is_none());
    }

    #[test]
    fn a_check_is_due_after_a_day() {
        assert!(due(0, 1_790_000_000));
        assert!(!due(1000, 1000 + DAY - 1));
        assert!(due(1000, 1000 + DAY));
        assert!(!due(2000, 1000));
    }

    #[test]
    fn a_download_that_does_not_match_is_deleted() {
        let file = std::env::temp_dir().join(format!("yoink-verify-{}", std::process::id()));
        fs::write(&file, "abc").unwrap();
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify(&file, abc).is_ok() && file.exists());
        assert!(verify(&file, &"0".repeat(64)).is_err() && !file.exists());
    }
}

//! plays one audio file. decoding and the audio device live on a thread of their own,
//! so no call here blocks.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rune::{AudioClip, AudioClipError, AudioClipPlayer, AudioOutputError, AudioOutputState, Waker};

use crate::packed;
use crate::thumbs::audio;

// how often the ui is woken while playing, to move the play head.
// windows rounds this up to 31 ms
const TICK: Duration = Duration::from_millis(30);
// rune holds the whole decoded file, up to 256 MiB of samples. do not even read what cannot fit
const MAX_FILE: u64 = 512 * 1024 * 1024;
const MAX_SAMPLES: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Stopped,
    Loading,
    Playing,
    Paused,
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// the file the rest is about, empty before the first play
    pub path: PathBuf,
    pub state: State,
    pub position: Duration,
    pub duration: Duration,
}

impl Status {
    /// where the play head is, 0 to 1
    pub fn fraction(&self) -> f32 {
        if self.duration.is_zero() {
            0.0
        } else {
            (self.position.as_secs_f64() / self.duration.as_secs_f64()) as f32
        }
    }
}

enum Command {
    Play(PathBuf, u64, bool),
    Close,
    Pause,
    Resume,
    Seek(f32),
    Stop,
}

// the number counts calls to play, so that a file already replaced is neither loaded nor shown
type Shared = Arc<Mutex<(u64, Status)>>;
type Open = fn(AudioClip) -> Result<AudioClipPlayer, AudioOutputError>;

pub struct Player {
    commands: Sender<Command>,
    shared: Shared,
}

impl Player {
    /// `wake` is called from the player thread whenever `status` has changed
    pub fn new(wake: Waker) -> Self {
        Self::with_output(wake, AudioClipPlayer::open)
    }

    /// the same without an audio device and without sound, for tests
    pub fn silent(wake: Waker) -> Self {
        Self::with_output(wake, AudioClipPlayer::open_silent)
    }

    fn with_output(wake: Waker, open: Open) -> Self {
        let (commands, inbox) = channel();
        let shared = Shared::default();
        let theirs = shared.clone();
        std::thread::spawn(move || run(inbox, theirs, open, wake));
        Self { commands, shared }
    }

    /// loads the file and plays it from the start, in place of any other
    pub fn play(&self, path: &Path) {
        self.open(path, true);
    }

    /// loads the file without playing it, so that its length is known
    pub fn load(&self, path: &Path) {
        self.open(path, false);
    }

    /// lets the decoded file go
    pub fn close(&self) {
        let mut shared = lock(&self.shared);
        shared.0 += 1;
        shared.1 = Status::default();
        drop(shared);
        self.send(Command::Close);
    }

    fn open(&self, path: &Path, start: bool) {
        let number = {
            let mut shared = lock(&self.shared);
            shared.0 += 1;
            shared.1 = Status {
                path: path.to_path_buf(),
                state: State::Loading,
                ..Status::default()
            };
            shared.0
        };
        self.send(Command::Play(path.to_path_buf(), number, start));
    }

    pub fn pause(&self) {
        self.send(Command::Pause);
    }

    /// also plays a stopped or finished file again
    pub fn resume(&self) {
        self.send(Command::Resume);
    }

    /// `fraction` of the duration, 0 to 1. keeps playing or stays paused
    pub fn seek(&self, fraction: f32) {
        self.send(Command::Seek(fraction));
    }

    /// stops and rewinds
    pub fn stop(&self) {
        self.send(Command::Stop);
    }

    pub fn status(&self) -> Status {
        lock(&self.shared).1.clone()
    }

    fn send(&self, command: Command) {
        // fails only if the thread is gone, and then there is nothing to do
        let _ = self.commands.send(command);
    }
}

fn lock(shared: &Shared) -> MutexGuard<'_, (u64, Status)> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn run(inbox: Receiver<Command>, shared: Shared, open: Open, wake: Waker) {
    let mut current: Option<(u64, AudioClipPlayer)> = None;
    let mut playing = false;
    loop {
        let command = if playing {
            match inbox.recv_timeout(TICK) {
                Ok(command) => Some(command),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match inbox.recv() {
                Ok(command) => Some(command),
                Err(_) => return,
            }
        };

        match (command, &current) {
            (Some(Command::Close), _) => {
                current = None;
                playing = false;
            }
            (Some(Command::Play(path, number, start)), _) => {
                current = None;
                playing = false;
                if lock(&shared).0 != number {
                    continue;
                }
                match load(&path, open) {
                    Ok(player) => {
                        // it may have been replaced while it was decoding
                        if lock(&shared).0 == number {
                            if start {
                                player.play();
                            }
                            current = Some((number, player));
                        }
                    }
                    Err(reason) => publish(&shared, number, State::Failed(reason), None, &wake),
                }
            }
            (Some(Command::Pause), Some((_, player))) => player.pause(),
            (Some(Command::Resume), Some((_, player))) => player.play(),
            (Some(Command::Stop), Some((_, player))) => player.stop(),
            (Some(Command::Seek(fraction)), Some((_, player))) => {
                let frame = f64::from(fraction.clamp(0.0, 1.0)) * player.total_frames() as f64;
                player.seek_frame(frame as u64);
            }
            _ => {}
        }

        let Some((number, player)) = &current else {
            continue;
        };
        if player.state() == AudioOutputState::Ended {
            player.stop();
        }
        let state = match player.state() {
            AudioOutputState::Playing | AudioOutputState::Draining => State::Playing,
            AudioOutputState::DeviceLost(_) => State::Failed("the audio device was lost".into()),
            _ if player.frame_position() == 0 => State::Stopped,
            _ => State::Paused,
        };
        playing = state == State::Playing;
        publish(&shared, *number, state, Some(player), &wake);
    }
}

fn publish(
    shared: &Shared,
    number: u64,
    state: State,
    player: Option<&AudioClipPlayer>,
    wake: &Waker,
) {
    let mut guard = lock(shared);
    if guard.0 != number {
        return;
    }
    let mut status = Status {
        path: guard.1.path.clone(),
        state,
        ..Status::default()
    };
    if let Some(player) = player {
        let rate = f64::from(player.sample_rate());
        status.position = Duration::from_secs_f64(player.frame_position() as f64 / rate);
        status.duration = player.duration();
    }
    if guard.1 != status {
        guard.1 = status;
        drop(guard);
        wake();
    }
}

fn load(path: &Path, open: Open) -> Result<AudioClipPlayer, String> {
    let real = packed::open(path).map_err(|e| e.to_string())?;
    let path = real.path();
    let size = std::fs::metadata(path)
        .map_err(|_| "cannot read the file")?
        .len();
    if size > MAX_FILE {
        return Err("too long to play".into());
    }
    let clip = std::panic::catch_unwind(|| match AudioClip::from_file(path) {
        // rune gives up at a bad packet or a cut off end, most players don't
        Err(AudioClipError::Decode(_)) => {
            let (rate, channels, samples) = audio::samples(path, MAX_SAMPLES)?;
            AudioClip::from_pcm_f32(rate, channels, samples).map_err(reason)
        }
        clip => clip.map_err(reason),
    })
    .map_err(|_| "damaged or not an audio file")??;
    open(clip).map_err(|_| "cannot open the audio device".into())
}

fn reason(error: AudioClipError) -> String {
    match error {
        AudioClipError::Io(_) => "cannot read the file",
        AudioClipError::TooLarge(_) => "too long to play",
        AudioClipError::Unsupported(_) => "unsupported audio format",
        AudioClipError::InvalidFormat(_) => "no audio, or an unsupported rate or channel count",
        _ => "damaged or not an audio file",
    }
    .into()
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    // a mono 16 bit wav of the given length at 8 kHz
    fn wav(name: &str, millis: u32) -> PathBuf {
        let data = millis * 8 * 2;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((36 + data).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        for part in [16u32, 0x0001_0001, 8000, 16000, 0x0010_0002] {
            bytes.extend(part.to_le_bytes());
        }
        bytes.extend(b"data");
        bytes.extend(data.to_le_bytes());
        bytes.resize(bytes.len() + data as usize, 0);
        write(name, &bytes)
    }

    fn write(name: &str, bytes: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!("player-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn player() -> Player {
        Player::silent(Arc::new(|| {}))
    }

    fn until(player: &Player, done: impl Fn(&Status) -> bool) -> Status {
        let start = Instant::now();
        loop {
            let status = player.status();
            if done(&status) {
                return status;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "{status:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn pause_seek_resume_stop() {
        let (player, path) = (player(), wav("long.wav", 4000));
        player.play(&path);
        let status = until(&player, |s| s.position > Duration::ZERO);
        assert_eq!(status.state, State::Playing);
        assert_eq!(status.duration, Duration::from_secs(4));

        player.pause();
        until(&player, |s| s.state == State::Paused);
        player.seek(0.5);
        let status = until(&player, |s| s.position == Duration::from_secs(2));
        assert_eq!(status.state, State::Paused);
        player.resume();
        until(&player, |s| s.state == State::Playing && s.fraction() > 0.5);
        player.stop();
        until(&player, |s| {
            s.state == State::Stopped && s.position.is_zero()
        });
    }

    #[test]
    fn the_end_rewinds_and_can_play_again() {
        let (player, path) = (player(), wav("short.wav", 100));
        for again in [false, true] {
            if again {
                player.resume();
                until(&player, |s| s.state == State::Playing);
            } else {
                player.play(&path);
            }
            let status = until(&player, |s| s.state == State::Stopped);
            assert_eq!(status.position, Duration::ZERO);
        }
    }

    #[test]
    fn a_new_file_replaces_the_old_and_a_bad_one_fails() {
        let player = player();
        player.play(&wav("first.wav", 4000));
        let second = wav("second.wav", 2000);
        player.play(&second);
        let status = until(&player, |s| s.state == State::Playing);
        assert_eq!(
            (status.path, status.duration),
            (second, Duration::from_secs(2))
        );

        for bad in [write("bad.ogg", b"not audio at all"), "no such.wav".into()] {
            player.play(&bad);
            let status = until(&player, |s| s.state != State::Loading);
            assert!(matches!(status.state, State::Failed(_)), "{status:?}");
        }
    }
}

//! settings for AI tagging, shared by the Settings window and scripts/tag_library.py

use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const FILE: &str = "tagging.json";
pub const DEFAULT_HOST: &str = "http://127.0.0.1:11434";
pub const DEFAULT_MODEL: &str = "qwen3:8b";
/// the instructions sent to the model; `{max_tags}` is replaced by the limit
pub const DEFAULT_RULES: &str = include_str!("../scripts/tag_rules.txt");
/// one tag per line, optionally `tag = alias, alias`
pub const DEFAULT_VOCAB: &str = include_str!("../scripts/tag_vocab.txt");

/// the local model service the tagging script talks to
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ai {
    pub host: String,
    /// the model tag, as `ollama list` shows it
    pub model: String,
    /// requests sent at once
    pub concurrency: u32,
    /// seconds to wait for one answer
    pub timeout: u32,
    /// how long Ollama keeps the model in memory after a request
    pub keep_alive: String,
    /// let thinking models reason before answering
    pub think: bool,
}

impl Default for Ai {
    fn default() -> Ai {
        Ai {
            host: DEFAULT_HOST.into(),
            model: DEFAULT_MODEL.into(),
            concurrency: 2,
            timeout: 300,
            keep_alive: "30m".into(),
            think: false,
        }
    }
}

/// what the model is asked for and which tags it may use
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TagRules {
    /// most tags given to one file
    pub max_tags: u32,
    /// also suggest tags for files that already have some
    pub include_tagged: bool,
    pub rules: String,
    pub vocab: String,
}

impl Default for TagRules {
    fn default() -> TagRules {
        TagRules {
            max_tags: 5,
            include_tagged: false,
            rules: DEFAULT_RULES.into(),
            vocab: DEFAULT_VOCAB.into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tagging {
    pub ai: Ai,
    pub tags: TagRules,
}

/// one line of the vocabulary: the tag the model may answer with, and words meaning the same
#[derive(Clone, Debug, PartialEq)]
pub struct VocabEntry {
    pub tag: String,
    pub aliases: Vec<String>,
}

fn tidy_word(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// reads `tag = alias, alias` lines; lines starting with # and blank lines are skipped
pub fn parse_vocab(text: &str) -> Result<Vec<VocabEntry>, String> {
    let mut entries: Vec<VocabEntry> = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, rest) = line.split_once('=').unwrap_or((line, ""));
        let tag = tidy_word(name);
        if tag.is_empty() {
            return Err(format!("Vocabulary line {}: the tag has no name.", i + 1));
        }
        if tag.contains(' ') {
            return Err(format!(
                "Vocabulary line {}: '{tag}' has a space; use '-', like '{}'.",
                i + 1,
                tag.replace(' ', "-")
            ));
        }
        if entries.iter().any(|e| e.tag == tag) {
            return Err(format!(
                "Vocabulary line {}: tag '{tag}' is listed twice.",
                i + 1
            ));
        }
        let mut aliases: Vec<String> = Vec::new();
        for alias in rest.split(',') {
            let alias = tidy_word(alias);
            if !alias.is_empty() && alias != tag && !aliases.contains(&alias) {
                aliases.push(alias);
            }
        }
        entries.push(VocabEntry { tag, aliases });
    }
    Ok(entries)
}

/// the vocabulary in its one written form, with comments and blank lines kept
pub fn normalize_vocab(text: &str) -> Result<(String, Vec<VocabEntry>), String> {
    let entries = parse_vocab(text)?;
    let mut out = String::new();
    let mut next = 0;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            out.push_str(raw.trim_end());
        } else {
            let entry = &entries[next];
            next += 1;
            out.push_str(&entry.tag);
            if !entry.aliases.is_empty() {
                out.push_str(" = ");
                out.push_str(&entry.aliases.join(", "));
            }
        }
        out.push('\n');
    }
    let tidy = format!("{}\n", out.trim_end());
    Ok((tidy, entries))
}

impl Tagging {
    pub fn file(data_dir: &Path) -> PathBuf {
        data_dir.join(FILE)
    }

    /// what is saved, or the defaults when there is nothing readable yet
    pub fn load(data_dir: &Path) -> Tagging {
        let text = fs::read(Self::file(data_dir)).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    pub fn save(&self, data_dir: &Path) -> io::Result<()> {
        let new = data_dir.join("tagging.json.new");
        fs::write(&new, serde_json::to_vec_pretty(self)?)?;
        fs::rename(new, Self::file(data_dir))
    }

    /// checks and tidies what was typed; the error is meant for the person at the window
    pub fn tidy(&mut self) -> Result<(), String> {
        self.ai.host = self.ai.host.trim().trim_end_matches('/').to_owned();
        if self.ai.host.is_empty() {
            self.ai.host = DEFAULT_HOST.into();
        }
        if !(self.ai.host.starts_with("http://") || self.ai.host.starts_with("https://")) {
            return Err(
                "The Ollama address must start with http://, for example http://127.0.0.1:11434."
                    .into(),
            );
        }
        if self.ai.host.contains(char::is_whitespace) {
            return Err("The Ollama address cannot contain spaces.".into());
        }
        self.ai.model = self.ai.model.trim().to_owned();
        if self.ai.model.is_empty() {
            return Err("Write the model to use, for example qwen3:8b.".into());
        }
        if self.ai.model.contains(char::is_whitespace) {
            return Err("The model name cannot contain spaces.".into());
        }
        self.ai.concurrency = self.ai.concurrency.clamp(1, 8);
        self.ai.timeout = self.ai.timeout.clamp(10, 3600);
        let keep = self.ai.keep_alive.trim();
        self.ai.keep_alive = if keep.is_empty() {
            "30m".into()
        } else {
            keep.to_owned()
        };
        if self.tags.rules.trim().is_empty() {
            return Err("Write the rules the model should follow, or restore the defaults.".into());
        }
        let (vocab, entries) = normalize_vocab(&self.tags.vocab)?;
        if entries.is_empty() {
            return Err("Add at least one tag to the vocabulary.".into());
        }
        self.tags.vocab = vocab;
        self.tags.max_tags = self.tags.max_tags.clamp(1, 20);
        Ok(())
    }
}

/// whether two Ollama model names mean the same model (`qwen3` and `qwen3:latest` do)
pub fn same_model(a: &str, b: &str) -> bool {
    let strip = |s: &str| s.trim().trim_end_matches(":latest").to_lowercase();
    strip(a) == strip(b)
}

/// lists the model names Ollama has, or says why it could not be asked
pub fn installed_models(host: &str, timeout: Duration) -> Result<Vec<String>, String> {
    let body = get(host, "/api/tags", timeout)?;
    let answer: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| format!("Ollama sent an answer that cannot be read: {e}"))?;
    let mut names: Vec<String> = answer
        .get("models")
        .and_then(|m| m.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|m| m.get("name").and_then(|n| n.as_str()))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    names.sort_by_key(|n| n.to_lowercase());
    Ok(names)
}

/// a plain GET over http, enough to ask a local Ollama how it is doing
fn get(host: &str, path: &str, timeout: Duration) -> Result<String, String> {
    let (scheme, rest) = host
        .split_once("://")
        .ok_or_else(|| format!("'{host}' is not an address; use http://127.0.0.1:11434"))?;
    if !scheme.eq_ignore_ascii_case("http") {
        return Err("Only local http:// addresses can be checked here.".into());
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err("The Ollama address has no computer name.".into());
    }
    let (name, port) = match authority.rsplit_once(':') {
        Some((name, port)) => (
            name,
            port.parse::<u16>()
                .map_err(|_| format!("'{port}' is not a port number in {authority}"))?,
        ),
        None => (authority, 80),
    };
    let addr = (name, port)
        .to_socket_addrs()
        .map_err(|e| format!("Cannot find {authority}: {e}"))?
        .next()
        .ok_or_else(|| format!("Cannot find {authority}"))?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout.min(Duration::from_secs(5)))
        .map_err(|e| format!("Could not connect to {authority}: {e}. Is Ollama running?"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("Could not ask {authority}: {e}"))?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| format!("No answer from {authority}: {e}"))?;
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| format!("{authority} did not answer like an Ollama server"))?;
    let status = head.lines().next().unwrap_or("");
    let code = status
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        dechunk(body)?
    } else {
        body.to_owned()
    };
    if code != 200 {
        let detail: String = body.trim().chars().take(200).collect();
        return Err(format!("{authority} answered {status}: {detail}"));
    }
    Ok(body)
}

fn dechunk(body: &str) -> Result<String, String> {
    let mut out: Vec<u8> = Vec::new();
    let mut rest = body.as_bytes();
    loop {
        let line_end = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or("The answer from Ollama was cut short.")?;
        let size_text = String::from_utf8_lossy(&rest[..line_end]);
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| "The answer from Ollama cannot be read.".to_owned())?;
        if size == 0 {
            break;
        }
        let start = line_end + 2;
        let end = start
            .checked_add(size)
            .filter(|end| *end <= rest.len())
            .ok_or("The answer from Ollama was cut short.")?;
        out.extend_from_slice(&rest[start..end]);
        rest = rest[end..].strip_prefix(b"\r\n").unwrap_or(&rest[end..]);
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_usable() {
        let mut tagging = Tagging::default();
        tagging.tidy().unwrap();
        let entries = parse_vocab(&tagging.tags.vocab).unwrap();
        assert!(
            entries
                .iter()
                .any(|e| e.tag == "wood" && e.aliases.contains(&"timber".into()))
        );
        assert!(tagging.tags.rules.contains("{max_tags}"));
        assert_eq!(tagging.ai.host, DEFAULT_HOST);
    }

    #[test]
    fn the_vocabulary_is_checked_and_tidied() {
        let text = "# comment\n\n  Wood = Wooden,  Timber ,\nmetal = iron, Steel\nStone = rock\n";
        let (tidy, entries) = normalize_vocab(text).unwrap();
        assert_eq!(entries[0].tag, "wood");
        assert_eq!(entries[0].aliases, ["wooden", "timber"]);
        assert_eq!(entries[1].aliases, ["iron", "steel"]);
        assert_eq!(
            tidy,
            "# comment\n\nwood = wooden, timber\nmetal = iron, steel\nstone = rock\n"
        );
        assert!(parse_vocab("wood\nWood\n").unwrap_err().contains("line 2"));
        assert!(parse_vocab("low poly\n").unwrap_err().contains("low-poly"));
        assert!(parse_vocab("= alias\n").unwrap_err().contains("line 1"));
        assert!(parse_vocab("# only a comment\n").unwrap().is_empty());
    }

    #[test]
    fn settings_round_trip_and_bad_ones_are_refused() {
        let dir = std::env::temp_dir().join(format!("yoink-tagging-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(Tagging::load(&dir) == Tagging::default());
        let mut tagging = Tagging::default();
        tagging.ai.model = "llama3.1:8b".into();
        tagging.ai.host = "http://127.0.0.1:11434/".into();
        tagging.tags.vocab = "Wood = Wooden\n".into();
        tagging.tidy().unwrap();
        tagging.save(&dir).unwrap();
        let back = Tagging::load(&dir);
        assert!(back == tagging);
        assert_eq!(back.ai.host, "http://127.0.0.1:11434");
        assert_eq!(back.tags.vocab, "wood = wooden\n");

        let mut bad = Tagging::default();
        bad.ai.host = "127.0.0.1:11434".into();
        assert!(bad.tidy().unwrap_err().contains("http://"));
        let mut bad = Tagging::default();
        bad.ai.model = "  ".into();
        assert!(bad.tidy().unwrap_err().contains("model"));
        let mut bad = Tagging::default();
        bad.tags.rules = " \n".into();
        assert!(bad.tidy().unwrap_err().contains("rules"));
        let mut bad = Tagging::default();
        bad.tags.vocab = "# nothing\n".into();
        assert!(bad.tidy().unwrap_err().contains("at least one tag"));

        fs::write(Tagging::file(&dir), "{ broken").unwrap();
        assert!(Tagging::load(&dir) == Tagging::default());
        fs::remove_dir_all(dir).unwrap();
    }
}

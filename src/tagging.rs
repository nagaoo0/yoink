//! settings for AI tagging, shared by the Settings window and scripts/tag_library.py

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const FILE: &str = "tagging.json";
pub const OLLAMA_HOST: &str = "http://127.0.0.1:11434";
pub const LMSTUDIO_HOST: &str = "http://127.0.0.1:1234";
/// Ollama's address, for callers that do not name a provider
pub const DEFAULT_HOST: &str = OLLAMA_HOST;
pub const DEFAULT_MODEL: &str = "qwen3:8b";
/// the instructions sent to the model; `{max_tags}` is replaced by the limit
pub const DEFAULT_RULES: &str = include_str!("../scripts/tag_rules.txt");
/// automatic rules that need no model; run before any model pass
pub const DEFAULT_AUTO_RULES: &str = include_str!("../scripts/tag_auto_rules.txt");
/// one tag per line, optionally `tag = alias, alias`
pub const DEFAULT_VOCAB: &str = include_str!("../scripts/tag_vocab.txt");

/// the local program serving the models
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    #[default]
    Ollama,
    #[serde(rename = "lmstudio", alias = "lm-studio", alias = "lm studio")]
    LmStudio,
}

impl Provider {
    pub const ALL: [Provider; 2] = [Provider::Ollama, Provider::LmStudio];

    pub fn label(self) -> &'static str {
        match self {
            Provider::Ollama => "Ollama",
            Provider::LmStudio => "LM Studio",
        }
    }

    /// as it is written in tagging.json and passed on the command line
    pub fn key(self) -> &'static str {
        match self {
            Provider::Ollama => "ollama",
            Provider::LmStudio => "lmstudio",
        }
    }

    pub fn default_host(self) -> &'static str {
        match self {
            Provider::Ollama => OLLAMA_HOST,
            Provider::LmStudio => LMSTUDIO_HOST,
        }
    }

    /// what to tell someone whose check could not reach the program
    pub fn not_running(self) -> &'static str {
        match self {
            Provider::Ollama => "Is Ollama running?",
            Provider::LmStudio => {
                "Is LM Studio's local server running? Start it in LM Studio's Developer tab."
            }
        }
    }
}

/// the local model service the tagging script talks to
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ai {
    pub provider: Provider,
    pub host: String,
    /// the model tag, as `ollama list` shows it
    pub model: String,
    /// a small vision model that looks at previews of files whose names say little; empty is off
    pub vision_model: String,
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
            provider: Provider::Ollama,
            host: DEFAULT_HOST.into(),
            model: DEFAULT_MODEL.into(),
            vision_model: String::new(),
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
    /// deterministic rules matched against names, folders, types and linked files; empty is off
    #[serde(default = "default_auto_rules")]
    pub auto_rules: String,
    pub vocab: String,
}

fn default_auto_rules() -> String {
    DEFAULT_AUTO_RULES.into()
}

impl Default for TagRules {
    fn default() -> TagRules {
        TagRules {
            max_tags: 5,
            include_tagged: false,
            rules: DEFAULT_RULES.into(),
            auto_rules: DEFAULT_AUTO_RULES.into(),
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
        crate::jsonfile::load(&Self::file(data_dir))
    }

    /// the vocabulary as search reads it for synonyms and alternate spellings
    pub fn vocab_entries(&self) -> Vec<VocabEntry> {
        parse_vocab(&self.tags.vocab).unwrap_or_default()
    }

    pub fn save(&self, data_dir: &Path) -> io::Result<()> {
        crate::jsonfile::save(&Self::file(data_dir), self)
    }

    /// checks and tidies what was typed; the error is meant for the person at the window
    pub fn tidy(&mut self) -> Result<(), String> {
        let provider = self.ai.provider;
        let other = if provider == Provider::Ollama {
            Provider::LmStudio
        } else {
            Provider::Ollama
        };
        let mut host = self.ai.host.trim().trim_end_matches('/').to_owned();
        // the untouched address of the other program, or none, means this program's own
        if host.is_empty() || host.eq_ignore_ascii_case(other.default_host()) {
            host = provider.default_host().into();
        }
        // LM Studio shows its address with /v1; the root is what the settings mean
        if provider == Provider::LmStudio
            && host.len() > 3
            && host[host.len() - 3..].eq_ignore_ascii_case("/v1")
        {
            host.truncate(host.len() - 3);
            host = host.trim_end_matches('/').to_owned();
        }
        self.ai.host = host;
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
        self.ai.vision_model = self.ai.vision_model.trim().to_owned();
        if self.ai.vision_model.contains(char::is_whitespace) {
            return Err("The vision model name cannot contain spaces.".into());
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
        let auto = self
            .tags
            .auto_rules
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        self.tags.auto_rules = if auto.trim().is_empty() {
            String::new()
        } else {
            format!("{}\n", auto.trim_end())
        };
        let (vocab, entries) = normalize_vocab(&self.tags.vocab)?;
        if entries.is_empty() {
            return Err("Add at least one tag to the vocabulary.".into());
        }
        self.tags.vocab = vocab;
        self.tags.max_tags = self.tags.max_tags.clamp(1, 20);
        Ok(())
    }
}

/// whether two model names mean the same model (`qwen3` and `qwen3:latest` do)
pub fn same_model(a: &str, b: &str) -> bool {
    let strip = |s: &str| s.trim().trim_end_matches(":latest").to_lowercase();
    strip(a) == strip(b)
}

/// lists the model names the server has, or says why it could not be asked:
/// Ollama's `/api/tags`, or LM Studio's OpenAI-style `/v1/models`
pub fn installed_models(
    provider: Provider,
    host: &str,
    timeout: Duration,
) -> Result<Vec<String>, String> {
    let path = match provider {
        Provider::Ollama => "/api/tags",
        Provider::LmStudio => "/v1/models",
    };
    let (status, body) =
        request(host, path, timeout).map_err(|e| format!("{e}. {}", provider.not_running()))?;
    if status != 200 {
        let detail: String = body.trim().chars().take(200).collect();
        return Err(format!(
            "{} answered HTTP {status}: {detail}",
            provider.label()
        ));
    }
    let answer: serde_json::Value = serde_json::from_str(&body).map_err(|e| {
        format!(
            "{} sent an answer that cannot be read: {e}",
            provider.label()
        )
    })?;
    let (list, field) = match provider {
        Provider::Ollama => ("models", "name"),
        Provider::LmStudio => ("data", "id"),
    };
    let mut names: Vec<String> = answer
        .get(list)
        .and_then(|m| m.as_array())
        .map(|models| {
            models
                .iter()
                .filter_map(|m| m.get(field).and_then(|n| n.as_str()))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    names.sort_by_key(|n| n.to_lowercase());
    Ok(names)
}

/// a plain GET over http, enough to ask a local server how it is doing; gives the status and body
fn request(host: &str, path: &str, timeout: Duration) -> Result<(u16, String), String> {
    let (scheme, rest) = host
        .split_once("://")
        .ok_or_else(|| format!("'{host}' is not an address; use http://127.0.0.1:11434"))?;
    if !scheme.eq_ignore_ascii_case("http") {
        return Err("Only local http:// addresses can be checked here.".into());
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err("The server address has no computer name.".into());
    }
    let (name, port) = match authority.rsplit_once(':') {
        Some((name, port)) => (
            name,
            port.parse::<u16>()
                .map_err(|_| format!("'{port}' is not a port number in {authority}"))?,
        ),
        None => (authority, 80),
    };
    // localhost has two addresses, and many servers only listen on the second
    let mut answer = Err(format!("Cannot find {authority}"));
    for addr in (name, port)
        .to_socket_addrs()
        .map_err(|e| format!("Cannot find {authority}: {e}"))?
    {
        answer = TcpStream::connect_timeout(&addr, timeout.min(Duration::from_secs(5)))
            .map_err(|e| format!("Could not connect to {authority}: {e}"));
        if answer.is_ok() {
            break;
        }
    }
    let mut stream = answer?;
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
        .ok_or_else(|| format!("{authority} did not answer like a local model server"))?;
    let code = head
        .lines()
        .next()
        .unwrap_or("")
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
    Ok((code, body))
}

fn dechunk(body: &str) -> Result<String, String> {
    let mut out: Vec<u8> = Vec::new();
    let mut rest = body.as_bytes();
    loop {
        let line_end = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or("The answer from the server was cut short.")?;
        let size_text = String::from_utf8_lossy(&rest[..line_end]);
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| "The answer from the server cannot be read.".to_owned())?;
        if size == 0 {
            break;
        }
        let start = line_end + 2;
        let end = start
            .checked_add(size)
            .filter(|end| *end <= rest.len())
            .ok_or("The answer from the server was cut short.")?;
        out.extend_from_slice(&rest[start..end]);
        rest = rest[end..].strip_prefix(b"\r\n").unwrap_or(&rest[end..]);
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn localhost_reaches_a_server_on_the_old_address() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let _ = stream.read(&mut [0; 512]);
            stream.write_all(b"HTTP/1.1 200 OK\r\n\r\nhello").unwrap();
        });
        let host = format!("http://localhost:{port}");
        let answer = request(&host, "/", Duration::from_secs(5)).unwrap();
        assert_eq!(answer, (200, "hello".to_owned()));
        thread.join().unwrap();
    }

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
        assert!(
            tagging.tags.auto_rules.contains("folder: kitbash")
                && tagging.tags.auto_rules.contains("=> kitbash")
        );
        // the file may have CRLF line endings in a Windows checkout; tidy writes LF
        let expected = format!("{}\n", DEFAULT_AUTO_RULES.replace("\r\n", "\n").trim_end());
        assert_eq!(tagging.tags.auto_rules, expected);
        assert_eq!(tagging.ai.host, DEFAULT_HOST);
    }

    #[test]
    fn old_settings_without_automatic_rules_get_the_built_in_ones() {
        // tagging.json written before automatic rules existed still gets them
        let old: Tagging = serde_json::from_str(r#"{"tags": {"max_tags": 7}}"#).unwrap();
        assert_eq!(old.tags.max_tags, 7);
        assert_eq!(old.tags.auto_rules, DEFAULT_AUTO_RULES);
        assert!(old.tags.rules.contains("{max_tags}"));
        // an empty list is a choice, not a missing field: it turns automatic rules off
        let off: Tagging = serde_json::from_str(r#"{"tags": {"auto_rules": ""}}"#).unwrap();
        assert!(off.tags.auto_rules.is_empty());
        let mut none = Tagging::default();
        none.tags.auto_rules = " \r\n".into();
        none.tidy().unwrap();
        assert!(none.tags.auto_rules.is_empty());
        let mut crlf = Tagging::default();
        crlf.tags.auto_rules = "folder: kitbash => kitbash\r\n".into();
        crlf.tidy().unwrap();
        assert_eq!(crlf.tags.auto_rules, "folder: kitbash => kitbash\n");
    }

    #[test]
    fn each_provider_has_its_own_default_address() {
        assert_eq!(Provider::Ollama.default_host(), "http://127.0.0.1:11434");
        assert_eq!(Provider::LmStudio.default_host(), "http://127.0.0.1:1234");
        assert_eq!(Provider::LmStudio.label(), "LM Studio");
        assert_eq!(Provider::LmStudio.key(), "lmstudio");
        assert_eq!(Provider::Ollama.key(), "ollama");

        // written and read as ollama / lmstudio, with room for how people spell it
        let json = r#"{"ai": {"provider": "lmstudio", "host": "http://localhost:1234/v1/", "model": "qwen/qwen3-8b"}}"#;
        let mut tagging: Tagging = serde_json::from_str(json).unwrap();
        assert_eq!(tagging.ai.provider, Provider::LmStudio);
        tagging.tidy().unwrap();
        assert_eq!(tagging.ai.host, "http://localhost:1234");
        assert_eq!(tagging.ai.vision_model, "");
        assert_eq!(
            serde_json::to_value(&tagging).unwrap()["ai"]["provider"],
            "lmstudio"
        );
        let alias: Ai = serde_json::from_str(r#"{"provider": "lm-studio"}"#).unwrap();
        assert_eq!(alias.provider, Provider::LmStudio);

        // an address that is still the other program's default follows the provider
        let mut switched = Tagging::default();
        switched.ai.provider = Provider::LmStudio;
        switched.tidy().unwrap();
        assert_eq!(switched.ai.host, "http://127.0.0.1:1234");
        switched.ai.provider = Provider::Ollama;
        switched.tidy().unwrap();
        assert_eq!(switched.ai.host, "http://127.0.0.1:11434");

        // a chosen address is kept, with /v1 taken off for LM Studio
        let mut own = Tagging::default();
        own.ai.provider = Provider::LmStudio;
        own.ai.host = "http://192.168.1.20:1234/v1".into();
        own.tidy().unwrap();
        assert_eq!(own.ai.host, "http://192.168.1.20:1234");

        // settings saved before providers existed are Ollama's
        let old: Tagging = serde_json::from_str(
            r#"{"ai": {"host": "http://127.0.0.1:11434", "model": "qwen3:8b"}}"#,
        )
        .unwrap();
        assert_eq!(old.ai.provider, Provider::Ollama);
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
        tagging.tags.auto_rules = "folder: crates => crate, prop\n".into();
        tagging.tidy().unwrap();
        tagging.save(&dir).unwrap();
        let back = Tagging::load(&dir);
        assert!(back == tagging);
        assert_eq!(back.ai.host, "http://127.0.0.1:11434");
        assert_eq!(back.tags.vocab, "wood = wooden\n");
        assert_eq!(back.tags.auto_rules, "folder: crates => crate, prop\n");

        let mut bad = Tagging::default();
        bad.ai.host = "127.0.0.1:11434".into();
        assert!(bad.tidy().unwrap_err().contains("http://"));
        let mut bad = Tagging::default();
        bad.ai.model = "  ".into();
        assert!(bad.tidy().unwrap_err().contains("model"));
        let mut bad = Tagging::default();
        bad.ai.vision_model = " qwen 2.5 vl ".into();
        assert!(bad.tidy().unwrap_err().contains("vision model"));
        let mut fine = Tagging::default();
        fine.ai.vision_model = " qwen2.5vl:3b ".into();
        fine.tidy().unwrap();
        assert_eq!(fine.ai.vision_model, "qwen2.5vl:3b");
        assert!(Tagging::default().ai.vision_model.is_empty());
        let mut bad = Tagging::default();
        bad.tags.rules = " \n".into();
        assert!(bad.tidy().unwrap_err().contains("rules"));
        let mut bad = Tagging::default();
        bad.tags.vocab = "# nothing\n".into();
        assert!(bad.tidy().unwrap_err().contains("at least one tag"));

        fs::write(Tagging::file(&dir), "{ broken").unwrap();
        assert!(Tagging::load(&dir) == Tagging::default());
        assert!(dir.join("tagging.json.bad").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}

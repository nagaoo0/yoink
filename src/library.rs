use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use memchr::memmem::Finder;

use crate::indexer::Tag;
use crate::marks::{Label, Marks};
use crate::origins::{OriginFilter, Records};
use crate::stacks::Stacks;
use crate::tagging::VocabEntry;
use crate::unreal;

/// pairs of words spelled differently (US, UK), both ways are found
const SPELLINGS: &[(&str, &str)] = &[
    ("aging", "ageing"),
    ("aluminum", "aluminium"),
    ("analog", "analogue"),
    ("analogs", "analogues"),
    ("artifact", "artefact"),
    ("artifacts", "artefacts"),
    ("armor", "armour"),
    ("armored", "armoured"),
    ("ax", "axe"),
    ("behavior", "behaviour"),
    ("behaviors", "behaviours"),
    ("canceled", "cancelled"),
    ("canceling", "cancelling"),
    ("catalog", "catalogue"),
    ("catalogs", "catalogues"),
    ("center", "centre"),
    ("centered", "centred"),
    ("centering", "centring"),
    ("centers", "centres"),
    ("centimeter", "centimetre"),
    ("centimeters", "centimetres"),
    ("channeled", "channelled"),
    ("channeling", "channelling"),
    ("checkered", "chequered"),
    ("color", "colour"),
    ("colored", "coloured"),
    ("colorful", "colourful"),
    ("coloring", "colouring"),
    ("colorless", "colourless"),
    ("colors", "colours"),
    ("cozy", "cosy"),
    ("cozier", "cosier"),
    ("curb", "kerb"),
    ("defense", "defence"),
    ("dialog", "dialogue"),
    ("dialogs", "dialogues"),
    ("donut", "doughnut"),
    ("draft", "draught"),
    ("drafts", "draughts"),
    ("enroll", "enrol"),
    ("favor", "favour"),
    ("favorable", "favourable"),
    ("favorite", "favourite"),
    ("favorites", "favourites"),
    ("favors", "favours"),
    ("fiber", "fibre"),
    ("fiberglass", "fibreglass"),
    ("fibers", "fibres"),
    ("flavor", "flavour"),
    ("flavors", "flavours"),
    ("fueled", "fuelled"),
    ("fueling", "fuelling"),
    ("fulfill", "fulfil"),
    ("fulfillment", "fulfilment"),
    ("gray", "grey"),
    ("grayed", "greyed"),
    ("graying", "greying"),
    ("grays", "greys"),
    ("grayscale", "greyscale"),
    ("harbor", "harbour"),
    ("harbors", "harbours"),
    ("honor", "honour"),
    ("honorable", "honourable"),
    ("honors", "honours"),
    ("humor", "humour"),
    ("jeweled", "jewelled"),
    ("jeweler", "jeweller"),
    ("jewelry", "jewellery"),
    ("judgment", "judgement"),
    ("kilometer", "kilometre"),
    ("kilometers", "kilometres"),
    ("labeled", "labelled"),
    ("labeling", "labelling"),
    ("labor", "labour"),
    ("laborer", "labourer"),
    ("leveled", "levelled"),
    ("leveling", "levelling"),
    ("license", "licence"),
    ("licenses", "licences"),
    ("liter", "litre"),
    ("liters", "litres"),
    ("maneuver", "manoeuvre"),
    ("marvelous", "marvellous"),
    ("medieval", "mediaeval"),
    ("meter", "metre"),
    ("meters", "metres"),
    ("millimeter", "millimetre"),
    ("millimeters", "millimetres"),
    ("modeled", "modelled"),
    ("modeler", "modeller"),
    ("modeling", "modelling"),
    ("mold", "mould"),
    ("molded", "moulded"),
    ("molding", "moulding"),
    ("molds", "moulds"),
    ("moldy", "mouldy"),
    ("multicolor", "multicolour"),
    ("multicolored", "multicoloured"),
    ("mustache", "moustache"),
    ("neighbor", "neighbour"),
    ("neighborhood", "neighbourhood"),
    ("neighbors", "neighbours"),
    ("odor", "odour"),
    ("odors", "odours"),
    ("offense", "offence"),
    ("omelet", "omelette"),
    ("pajamas", "pyjamas"),
    ("paneled", "panelled"),
    ("paneling", "panelling"),
    ("parlor", "parlour"),
    ("parlors", "parlours"),
    ("plow", "plough"),
    ("plows", "ploughs"),
    ("practice", "practise"),
    ("pretense", "pretence"),
    ("program", "programme"),
    ("programs", "programmes"),
    ("rumor", "rumour"),
    ("rumors", "rumours"),
    ("savior", "saviour"),
    ("saviors", "saviours"),
    ("skeptic", "sceptic"),
    ("skeptical", "sceptical"),
    ("skillful", "skilful"),
    ("smolder", "smoulder"),
    ("smoldering", "smouldering"),
    ("splendor", "splendour"),
    ("sulfur", "sulphur"),
    ("theater", "theatre"),
    ("theaters", "theatres"),
    ("tire", "tyre"),
    ("tires", "tyres"),
    ("traveled", "travelled"),
    ("traveler", "traveller"),
    ("travelers", "travellers"),
    ("traveling", "travelling"),
    ("tumor", "tumour"),
    ("tunneled", "tunnelled"),
    ("tunneling", "tunnelling"),
    ("valor", "valour"),
    ("vapor", "vapour"),
    ("vapors", "vapours"),
    ("vigor", "vigour"),
    ("willful", "wilful"),
    ("woolen", "woollen"),
];

/// splits at separators, camelCase, acronym ends and letter/digit changes, lowercases,
/// and pads with one space: "SM_WoodenCrate_01" -> " sm wooden crate 01 "
pub(crate) fn tokens_of(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push(' ');
    let mut in_token = false;
    let mut prev: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if !c.is_alphanumeric() {
            if in_token {
                out.push(' ');
                in_token = false;
            }
            prev = Some(c);
            continue;
        }
        let next = chars.peek().copied();
        let boundary = in_token
            && match prev {
                Some(p) if p.is_alphanumeric() => {
                    (c.is_uppercase() && (p.is_lowercase() || p.is_numeric()))
                        || (c.is_uppercase()
                            && p.is_uppercase()
                            && next.is_some_and(|n| n.is_lowercase()))
                        || (c.is_numeric() != p.is_numeric())
                }
                _ => false,
            };
        if boundary {
            out.push(' ');
        }
        for lower in c.to_lowercase() {
            out.push(lower);
        }
        in_token = true;
        prev = Some(c);
    }
    if in_token {
        out.push(' ');
    } else if out.len() == 1 {
        return String::new();
    }
    out
}

pub(crate) fn canonical_spelling(word: &str) -> &str {
    for &(us, uk) in SPELLINGS {
        if word == uk {
            return us;
        }
    }
    word
}

fn spelling_counterparts(word: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    for &(a, b) in SPELLINGS {
        if word == a && !out.contains(&b) {
            out.push(b);
        } else if word == b && !out.contains(&a) {
            out.push(a);
        }
    }
    out
}

fn phrase_key(words: &[&str]) -> String {
    let joined = words.join(" ");
    tokens_of(&joined)
        .split_whitespace()
        .map(canonical_spelling)
        .collect::<Vec<_>>()
        .join(" ")
}

fn spelling_variants(tokens: &[String]) -> Vec<Vec<String>> {
    let options: Vec<Vec<String>> = tokens
        .iter()
        .map(|word| {
            let mut list = vec![word.clone()];
            for other in spelling_counterparts(word) {
                if !list.iter().any(|w| w == other) {
                    list.push(other.to_owned());
                }
            }
            list
        })
        .collect();
    let mut out = vec![Vec::new()];
    for list in options {
        let mut next = Vec::new();
        for base in &out {
            for option in &list {
                let mut variant = base.clone();
                variant.push(option.clone());
                next.push(variant);
                if next.len() >= 16 {
                    break;
                }
            }
            if next.len() >= 16 {
                break;
            }
        }
        out = next;
    }
    out
}

fn push_needle(words: &[String], out: &mut Vec<String>) {
    if words.is_empty() {
        return;
    }
    let short = words.last().is_some_and(|w| w.chars().count() <= 3);
    let spaced = format!(" {}", words.join(" "));
    let spaced = if short { format!("{spaced} ") } else { spaced };
    if !out.contains(&spaced) {
        out.push(spaced);
    }
    let compact: String = words.concat();
    let short = compact.chars().count() <= 3;
    let compact = format!(" {}", compact);
    let compact = if short {
        format!("{compact} ")
    } else {
        compact
    };
    if !out.contains(&compact) {
        out.push(compact);
    }
}

fn needles_for_tokens(tokens: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    push_needle(tokens, &mut out);
    if tokens.len() == 1 {
        let word = &tokens[0];
        if word.ends_with('s') && !word.ends_with("ss") && word.len() >= 4 {
            let singular = &word[..word.len() - 1];
            if singular.len() >= 3 {
                push_needle(&[singular.to_owned()], &mut out);
            }
        }
    }
    out
}

/// the tag vocabulary as search sees it: every tag and its aliases form one group,
/// all spellings in a group are found by any of them, and common US/UK spellings match
#[derive(Clone, Debug, PartialEq)]
pub struct Synonyms {
    groups: Vec<Vec<String>>,
    /// compact term spellings, for finding a group from a typo
    terms: Vec<Vec<String>>,
    /// token key -> groups holding that key
    by_key: HashMap<String, Vec<usize>>,
    /// word -> needles of its other spellings
    spell: HashMap<String, Vec<String>>,
    max_phrase: usize,
}

impl Default for Synonyms {
    fn default() -> Synonyms {
        Synonyms::new(&[])
    }
}

impl Synonyms {
    pub fn new(entries: &[VocabEntry]) -> Synonyms {
        let mut groups = Vec::with_capacity(entries.len());
        let mut terms = Vec::with_capacity(entries.len());
        let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
        let mut max_phrase = 1;
        for (id, entry) in entries.iter().enumerate() {
            let mut needles: Vec<String> = Vec::new();
            let mut compacts: Vec<String> = Vec::new();
            for term in std::iter::once(&entry.tag).chain(entry.aliases.iter()) {
                let tokens: Vec<String> = tokens_of(term)
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect();
                if tokens.is_empty() {
                    continue;
                }
                let key = tokens
                    .iter()
                    .map(|w| canonical_spelling(w))
                    .collect::<Vec<_>>()
                    .join(" ");
                max_phrase = max_phrase.max(key.split_whitespace().count());
                let list = by_key.entry(key).or_default();
                if !list.contains(&id) {
                    list.push(id);
                }
                let compact: String = tokens.concat();
                if !compacts.contains(&compact) {
                    compacts.push(compact);
                }
                for variant in spelling_variants(&tokens) {
                    for needle in needles_for_tokens(&variant) {
                        if !needles.contains(&needle) {
                            needles.push(needle);
                        }
                    }
                }
            }
            groups.push(needles);
            terms.push(compacts);
        }
        let mut spell: HashMap<String, Vec<String>> = HashMap::new();
        for &(a, b) in SPELLINGS {
            for (word, other) in [(a, b), (b, a)] {
                let list = spell.entry(word.to_owned()).or_default();
                for needle in needles_for_tokens(&[other.to_owned()]) {
                    if !list.contains(&needle) {
                        list.push(needle);
                    }
                }
            }
        }
        Synonyms {
            groups,
            terms,
            by_key,
            spell,
            max_phrase,
        }
    }

    fn max_phrase(&self) -> usize {
        self.max_phrase.min(4)
    }

    fn has_phrase(&self, words: &[&str]) -> bool {
        self.by_key.contains_key(&phrase_key(words))
    }

    fn needles_for(&self, words: &[&str]) -> Vec<&str> {
        let mut out = Vec::new();
        if let Some(ids) = self.by_key.get(&phrase_key(words)) {
            for &id in ids {
                for needle in &self.groups[id] {
                    if !out.contains(&needle.as_str()) {
                        out.push(needle);
                    }
                }
            }
        }
        if words.len() == 1 {
            let tokens: Vec<String> = tokens_of(words[0])
                .split_whitespace()
                .map(str::to_owned)
                .collect();
            if tokens.len() == 1 {
                let mut add = |token: &str| {
                    if let Some(extra) = self.spell.get(token) {
                        for needle in extra {
                            if !out.contains(&needle.as_str()) {
                                out.push(needle);
                            }
                        }
                    }
                };
                let token = &tokens[0];
                add(token);
                if token.ends_with('s') && !token.ends_with("ss") && token.len() >= 4 {
                    let singular = &token[..token.len() - 1];
                    if singular.len() >= 3 {
                        add(singular);
                    }
                }
            }
        }
        out
    }

    fn group_needles(&self, id: usize) -> &[String] {
        &self.groups[id]
    }

    /// groups whose term is within `max` edits of the query, best distance only
    fn fuzzy_groups(&self, query: &[char], max: usize) -> Vec<usize> {
        let mut best = max + 1;
        let mut out = Vec::new();
        for (id, list) in self.terms.iter().enumerate() {
            let mut local = usize::MAX;
            for term in list {
                if query.len().abs_diff(term.chars().count()) > max {
                    continue;
                }
                let distance = damerau(query, term);
                if distance < local {
                    local = distance;
                }
                if local == 0 {
                    break;
                }
            }
            if local <= max {
                if local < best {
                    best = local;
                    out.clear();
                    out.push(id);
                } else if local == best {
                    out.push(id);
                }
            }
        }
        out
    }
}

fn typo_limit(len: usize) -> Option<usize> {
    match len {
        0..=2 => None,
        3..=5 => Some(1),
        _ => Some(2),
    }
}

/// full optimal-string-alignment distance, for matching a typo to a vocabulary term
fn damerau(a: &[char], b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let (m, n) = (a.len(), b.len());
    let mut prev2 = vec![0usize; n + 1];
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut cur = vec![0usize; n + 1];
    for i in 1..=m {
        cur[0] = i;
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(prev2[j - 2] + 1);
            }
            cur[j] = v;
        }
        std::mem::swap(&mut prev2, &mut prev);
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[n]
}

/// whether `query` is within `max` edits of a prefix of `token` (or the whole
/// token, which is the prefix when it is shorter), so concatenated names like
/// `woodencrate` still find a typo of `wooden`
fn approx_in_token(query: &[char], token: &str, max: usize) -> bool {
    let m = query.len();
    if m == 0 {
        return true;
    }
    if token.len() < m.saturating_sub(max) {
        return false;
    }
    if m <= 64 {
        let cap = (max + 1) as u8;
        let mut prev = [0u8; 65];
        let mut cur = [0u8; 65];
        for (i, slot) in prev.iter_mut().enumerate().take(m + 1) {
            *slot = i.min(max + 1) as u8;
        }
        let mut prev2 = prev;
        let mut prev_char: Option<char> = None;
        let mut j = 0usize;
        for c in token.chars() {
            j += 1;
            if j > m + max {
                break;
            }
            cur[0] = j.min(max + 1) as u8;
            for i in 1..=m {
                let cost = usize::from(query[i - 1] != c);
                let mut v = (prev[i] as usize + 1)
                    .min(cur[i - 1] as usize + 1)
                    .min(prev[i - 1] as usize + cost);
                if i > 1
                    && let Some(p) = prev_char
                    && query[i - 1] == p
                    && query[i - 2] == c
                {
                    v = v.min(prev2[i - 2] as usize + 1);
                }
                cur[i] = v.min(cap as usize) as u8;
            }
            if j >= m.saturating_sub(max) && j <= m + max && cur[m] <= max as u8 {
                return true;
            }
            prev2 = prev;
            prev = cur;
            prev_char = Some(c);
        }
        return false;
    }
    // very long queries are rare; a plain DP is enough for them
    let cap = max + 1;
    let mut prev = vec![0u8; m + 1];
    let mut prev2 = vec![0u8; m + 1];
    let mut cur = vec![0u8; m + 1];
    for (i, slot) in prev.iter_mut().enumerate() {
        *slot = i.min(cap) as u8;
    }
    prev2.copy_from_slice(&prev);
    let mut prev_char: Option<char> = None;
    let mut j = 0usize;
    for c in token.chars() {
        j += 1;
        if j > m + max {
            break;
        }
        cur[0] = j.min(cap) as u8;
        for i in 1..=m {
            let cost = usize::from(query[i - 1] != c);
            let mut v = (prev[i] as usize + 1)
                .min(cur[i - 1] as usize + 1)
                .min(prev[i - 1] as usize + cost);
            if i > 1
                && let Some(p) = prev_char
                && query[i - 1] == p
                && query[i - 2] == c
            {
                v = v.min(prev2[i - 2] as usize + 1);
            }
            cur[i] = v.min(cap) as u8;
        }
        if j >= m.saturating_sub(max) && j <= m + max && cur[m] <= max as u8 {
            return true;
        }
        std::mem::swap(&mut prev2, &mut prev);
        std::mem::swap(&mut prev, &mut cur);
        prev_char = Some(c);
    }
    false
}

struct FuzzyPart {
    chars: Vec<char>,
    max: Option<usize>,
}

impl FuzzyPart {
    fn matches(&self, token: &str) -> bool {
        match self.max {
            Some(max) => approx_in_token(&self.chars, token, max),
            None => token.chars().eq(self.chars.iter().copied()),
        }
    }
}

struct FuzzyWord {
    parts: Vec<FuzzyPart>,
}

impl FuzzyWord {
    fn new(raw: &str) -> Option<FuzzyWord> {
        let tokens: Vec<String> = tokens_of(raw)
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let mut parts = Vec::new();
        let mut has_typo = false;
        for token in tokens {
            let chars: Vec<char> = token.chars().collect();
            let max = typo_limit(chars.len());
            has_typo |= max.is_some();
            parts.push(FuzzyPart { chars, max });
        }
        has_typo.then_some(FuzzyWord { parts })
    }

    fn matches_tokens(&self, tokens: &str) -> bool {
        self.parts
            .iter()
            .all(|part| tokens.split_whitespace().any(|token| part.matches(token)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Kind {
    Model,
    Texture,
    Audio,
    Video,
    Work,
    Engine,
    Material,
    Document,
    Archive,
    Code,
    Other,
}

pub const KINDS: usize = Kind::Other as usize + 1;

impl Kind {
    pub fn of(name: &str) -> Kind {
        let Some((_, ext)) = name.rsplit_once('.') else {
            return Kind::Other;
        };
        let ext = ext.to_ascii_lowercase();
        if ext == "sc" && name.to_ascii_lowercase().ends_with(".bgeo.sc") {
            return Kind::Model;
        }
        match ext.as_str() {
            "obj" | "fbx" | "gltf" | "glb" | "stl" | "ply" | "usd" | "usda" | "usdc" | "usdz"
            | "abc" | "dae" | "3ds" | "x3d" | "lwo" | "vox" | "stp" | "step" | "iges" | "geo"
            | "bgeo" => Kind::Model,
            "png" | "jpg" | "jpeg" | "tga" | "bmp" | "tif" | "tiff" | "gif" | "webp" | "dds"
            | "ktx" | "ktx2" | "hdr" | "exr" | "psd" | "psb" | "kra" | "xcf" | "svg" | "tx"
            | "tex" => Kind::Texture,
            "wav" | "mp3" | "ogg" | "flac" | "aac" | "m4a" | "aif" | "aiff" | "wma" | "mid" => {
                Kind::Audio
            }
            "mp4" | "mov" | "avi" | "mkv" | "webm" | "wmv" | "m4v" => Kind::Video,
            "blend" | "blend1" | "ma" | "mb" | "max" | "hip" | "hiplc" | "hipnc" | "hda"
            | "hdalc" | "hdanc" | "otl" | "c4d" | "lxo" | "ztl" | "zpr" | "spp" | "sbs" | "aep"
            | "nk" => Kind::Work,
            "uasset" | "umap" | "uexp" | "ubulk" | "upk" | "uproject" | "unitypackage"
            | "unity" | "prefab" | "tscn" | "rbxl" | "rbxm" | "pak" => Kind::Engine,
            "mtl" | "mat" | "mtlx" | "sbsar" | "spsm" | "spmsk" | "sppr" | "mdl" | "vrmat" => {
                Kind::Material
            }
            "txt" | "md" | "pdf" | "doc" | "docx" | "rtf" | "odt" | "xls" | "xlsx" | "csv"
            | "ppt" | "pptx" | "htm" | "html" | "url" => Kind::Document,
            "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" => Kind::Archive,
            "py" | "pyc" | "pyd" | "h" | "hpp" | "c" | "cpp" | "cc" | "cs" | "rs" | "js" | "ts"
            | "lua" | "java" | "class" | "jar" | "hlsl" | "glsl" | "shader" | "usf" | "ush"
            | "dll" | "exe" | "so" | "dylib" | "sys" | "pdb" | "lib" | "a" | "o" | "exp"
            | "ilk" | "pch" | "wasm" => Kind::Code,
            _ => Kind::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Model => "Model",
            Kind::Texture => "Texture",
            Kind::Audio => "Audio",
            Kind::Video => "Video",
            Kind::Work => "Work file",
            Kind::Engine => "Engine file",
            Kind::Material => "Material",
            Kind::Document => "Document",
            Kind::Archive => "Archive",
            Kind::Code => "Code",
            Kind::Other => "Other",
        }
    }
}

#[derive(Debug)]
pub struct File {
    pub path: String,
    pub size: u64,
    /// seconds since the unix epoch
    pub modified: i64,
    pub kind: Kind,
    /// a collection member that is not in the library
    pub missing: bool,
    /// of an unreal package, as unreal names it; none until it has been read
    pub class: Option<String>,
    /// the class in plain words, as it is searched
    words: String,
    /// the path as lower-case words padded with spaces, for synonyms and typos
    tokens: String,
    lower: String,
    // lowercasing can change byte lengths, so each string has its own offset
    name: usize,
    lower_name: usize,
}

impl File {
    pub fn new(path: String, size: u64, modified: i64) -> File {
        let lower = path.to_lowercase();
        let tokens = tokens_of(&path);
        let name = path.rfind('\\').map_or(0, |i| i + 1);
        let lower_name = lower.rfind('\\').map_or(0, |i| i + 1);
        let kind = Kind::of(&path[name..]);
        File {
            path,
            size,
            modified,
            kind,
            missing: false,
            class: None,
            words: String::new(),
            tokens,
            lower,
            name,
            lower_name,
        }
    }

    /// what an unreal package holds decides its kind
    pub fn set_class(&mut self, class: String) {
        self.kind = unreal::kind(&class);
        self.words = tokens_of(&unreal::class_name(&class));
        self.class = Some(class);
    }

    pub fn name(&self) -> &str {
        &self.path[self.name..]
    }

    /// lowercase, empty without one
    pub fn extension(&self) -> &str {
        let name = &self.lower[self.lower_name..];
        name.rsplit_once('.').map_or("", |(_, ext)| ext)
    }
}

#[derive(Clone, Default)]
pub struct Library {
    pub roots: Vec<String>,
    /// sorted by path
    pub files: Vec<Arc<File>>,
    /// sorted: the roots and every folder below them that holds files at any depth
    pub dirs: Vec<String>,
    /// sorted: roots that cannot be read now, their files are kept
    pub offline: Vec<String>,
    /// files below each folder of `dirs`
    pub counts: HashMap<String, FolderCount>,
    /// whether any file is of each kind, indexed by `Kind as usize`
    pub present: [bool; KINDS],
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct FolderCount {
    pub all: u32,
    /// how many of them are code files
    pub code: u32,
}

impl FolderCount {
    pub fn shown(self, show_code: bool) -> u32 {
        if show_code {
            self.all
        } else {
            self.all - self.code
        }
    }
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Query {
    pub text: String,
    pub folder: Option<String>,
    /// paths of a collection
    #[serde(skip)]
    pub only: Option<Arc<BTreeSet<String>>>,
    /// empty means all
    pub kinds: Vec<Kind>,
    /// lowercase without the dot, empty means all
    pub extensions: Vec<String>,
    pub show_code: bool,
    /// all tags there are, so the text can find them
    #[serde(skip)]
    pub tags: Vec<Tag>,
    /// names of chosen tags, a file needs all of them
    pub tagged: Vec<String>,
    /// a choice by licence or by where files were sent
    #[serde(default)]
    pub origin: Option<OriginFilter>,
    /// what `origin` is looked up in
    #[serde(skip)]
    pub records: Arc<Records>,
    pub sort: Sort,
    /// lowercase extensions without the dot that are left out of results and counts
    #[serde(skip)]
    pub hidden_extensions: Vec<String>,
    /// files git ignores that are left out the same way
    #[serde(skip)]
    pub hidden: Arc<crate::repo::Hidden>,
    /// synonyms from the tag vocabulary and common alternate spellings
    #[serde(skip)]
    pub synonyms: Arc<Synonyms>,
    /// stars and labels, to filter and sort by
    #[serde(skip)]
    pub marks: Arc<Marks>,
    /// at least this many, 0 means all. saved searches from before have neither of these
    #[serde(default)]
    pub stars: u8,
    /// a file needs one of these, empty means all
    #[serde(default)]
    pub labels: Vec<Label>,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Sort {
    pub by: SortBy,
    pub descending: bool,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum SortBy {
    /// files with all words in the name first, then by path
    #[default]
    Relevance,
    Name,
    /// kind, then extension, then name
    Type,
    Extension,
    Size,
    Modified,
    /// by stars
    Rating,
}

#[derive(Clone, Default)]
pub struct Hits {
    pub files: Vec<Arc<File>>,
    /// matches per kind, ignoring the kinds filter
    pub counts: HashMap<Kind, usize>,
    /// matches per extension, ignoring the extensions filter, sorted by name
    pub extensions: Vec<(String, usize)>,
    pub stacks: Stacks,
}

/// one condition of a search: the text in the path, or a tag on the file
struct Word<'a> {
    /// the typed words, exact matching as before; a phrase has several
    primaries: Vec<Primary<'a>>,
    /// synonym and alternate-spelling needles on the tokenized path and class
    synonyms: Vec<Finder<'a>>,
    /// files with a tag matching one of the synonym needles
    syn_tagged: Vec<bool>,
    /// present on a typed word so a typo can still find it when nothing matched
    fuzzy: Option<FuzzyWord>,
}

struct Primary<'a> {
    text: Option<Finder<'a>>,
    /// which of the searched files have such a tag, empty if no tag does
    tagged: Vec<bool>,
}

impl Word<'_> {
    /// exact match only: path, class words, tags, synonyms
    fn matches_exact(&self, file: &File, at: usize) -> bool {
        let primary = self.primaries.iter().all(|p| {
            p.tagged.get(at) == Some(&true)
                || p.text.as_ref().is_some_and(|f| {
                    f.find(file.lower.as_bytes()).is_some()
                        || (!file.words.is_empty() && f.find(file.words.as_bytes()).is_some())
                })
        });
        if primary {
            return true;
        }
        self.synonyms.iter().any(|f| {
            f.find(file.tokens.as_bytes()).is_some()
                || (!file.words.is_empty() && f.find(file.words.as_bytes()).is_some())
        }) || self.syn_tagged.get(at) == Some(&true)
    }
}

struct FuzzyExtra {
    /// synonym needles found by a typo in a vocabulary word
    needles: Vec<String>,
    /// files whose tags match the typo or one of those needles
    tagged: Vec<bool>,
}

struct TagEntry<'a> {
    name: String,
    tokens: String,
    tag: &'a Tag,
}

enum Extension<'a> {
    Is(&'a str),
    /// no file has exactly this one, probably still being typed
    Starts(&'a str),
}

impl Library {
    pub fn new(roots: Vec<String>, files: Vec<Arc<File>>) -> Library {
        let mut counts: HashMap<&str, FolderCount> = roots
            .iter()
            .map(|r| (r.as_str(), FolderCount::default()))
            .collect();
        let mut present = [false; KINDS];
        for file in &files {
            present[file.kind as usize] = true;
            // "Engine files" lists every unreal package, whatever it holds
            present[Kind::Engine as usize] |= file.class.is_some();
            let folder = parent(&file.path);
            if !counts.contains_key(folder) {
                let mut new = folder;
                // a known folder means its parents are known too
                while !counts.contains_key(new) && roots.iter().any(|r| is_below(new, r)) {
                    counts.insert(new, FolderCount::default());
                    new = parent(new);
                }
            }
            if let Some(count) = counts.get_mut(folder) {
                count.all += 1;
                count.code += u32::from(file.kind == Kind::Code);
            }
        }
        let mut dirs: Vec<&str> = counts.keys().copied().collect();
        dirs.sort_unstable();
        // sorted by path, so backwards every folder is done before its parent takes it
        for dir in dirs.iter().rev() {
            if !roots.iter().any(|r| r == dir) {
                let below = counts[dir];
                if let Some(count) = counts.get_mut(parent(dir)) {
                    count.all += below.all;
                    count.code += below.code;
                }
            }
        }
        let dirs = dirs.into_iter().map(str::to_owned).collect();
        let counts = counts.into_iter().map(|(k, n)| (k.to_owned(), n)).collect();
        Library {
            roots,
            files,
            dirs,
            offline: Vec::new(),
            counts,
            present,
        }
    }

    /// every word must be in the path or in a tag of the file, or for a #word
    /// start one of its tags. of the words that name an extension, like .fbx or
    /// ext:fbx, one is enough. synonyms from the vocabulary and alternate
    /// spellings count like the typed word, and when nothing matches at all a
    /// word with a typo may still find words close to it
    pub fn search(&self, q: &Query) -> Hits {
        let members;
        let mut files = self.files.as_slice();
        if let Some(only) = &q.only {
            members = self.members(only);
            files = &members;
        }
        if let Some(folder) = &q.folder {
            let prefix = prefix(folder);
            let start = files.partition_point(|f| f.path < prefix);
            files = &files[start..];
            files = &files[..files.partition_point(|f| f.path.starts_with(&prefix))];
        }

        let tags: Vec<TagEntry> = q
            .tags
            .iter()
            .map(|t| {
                let name = t.name.to_lowercase();
                let tokens = tokens_of(&name);
                TagEntry {
                    name,
                    tokens,
                    tag: t,
                }
            })
            .collect();
        let tagged = |wanted: &dyn Fn(&str, &str) -> bool| {
            let mut marks = Vec::new();
            for entry in tags.iter().filter(|t| wanted(&t.name, &t.tokens)) {
                marks.resize(files.len(), false);
                mark_paths(files, &mut marks, entry.tag.files.iter());
            }
            marks
        };
        let text = q.text.to_lowercase();
        let (extensions, plain) = self.typed_extensions(&text);

        let mut words: Vec<Word> = Vec::new();
        let mut at = 0;
        while at < plain.len() {
            let word = plain[at];
            if let Some(start) = word.strip_prefix('#') {
                let needles = q.synonyms.needles_for(&[start]);
                let syn_tagged = if needles.is_empty() {
                    Vec::new()
                } else {
                    tagged(&|_, tokens| needles.iter().any(|needle| tokens.contains(needle)))
                };
                words.push(Word {
                    primaries: vec![Primary {
                        text: None,
                        tagged: tagged(&|name, _| name.starts_with(start)),
                    }],
                    synonyms: Vec::new(),
                    syn_tagged,
                    fuzzy: None,
                });
                at += 1;
                continue;
            }
            // a phrase that is a vocabulary alias, like "base color", is one condition
            let most = q.synonyms.max_phrase().min(plain.len() - at);
            let mut len = 1;
            for n in (2..=most).rev() {
                let part = &plain[at..at + n];
                if part.iter().any(|w| w.starts_with('#')) {
                    continue;
                }
                if q.synonyms.has_phrase(part) {
                    len = n;
                    break;
                }
            }
            let part = &plain[at..at + len];
            let primaries = part
                .iter()
                .map(|w| Primary {
                    // prepared once, str::contains would set up its search again for every file
                    text: Some(Finder::new(w)),
                    tagged: tagged(&|name, _| name.contains(w)),
                })
                .collect();
            let needles = q.synonyms.needles_for(part);
            let synonyms: Vec<Finder> = needles.iter().map(|needle| Finder::new(*needle)).collect();
            let syn_tagged = if synonyms.is_empty() {
                Vec::new()
            } else {
                tagged(&|_, tokens| {
                    synonyms
                        .iter()
                        .any(|finder| finder.find(tokens.as_bytes()).is_some())
                })
            };
            let fuzzy = if part.len() == 1 {
                FuzzyWord::new(part[0])
            } else {
                None
            };
            words.push(Word {
                primaries,
                synonyms,
                syn_tagged,
                fuzzy,
            });
            at += len;
        }
        for chosen in q.tagged.iter() {
            let chosen = chosen.to_lowercase();
            words.push(Word {
                primaries: vec![Primary {
                    text: None,
                    tagged: tagged(&|name, _| name == chosen),
                }],
                synonyms: Vec::new(),
                syn_tagged: Vec::new(),
                fuzzy: None,
            });
        }

        if q.stars > 0 || !q.labels.is_empty() {
            let wanted = q.marks.iter().filter(|(_, m)| {
                let labelled = m.label.is_some_and(|l| q.labels.contains(&l));
                m.stars >= q.stars && (q.labels.is_empty() || labelled)
            });
            let mut marked = vec![false; files.len()];
            mark_paths(files, &mut marked, wanted.map(|(path, _)| path));
            words.push(Word {
                primaries: vec![Primary {
                    text: None,
                    tagged: marked,
                }],
                synonyms: Vec::new(),
                syn_tagged: Vec::new(),
                fuzzy: None,
            });
        }

        let relevance = q.sort.by == SortBy::Relevance;
        let run = |active: &[bool], extras: &HashMap<usize, FuzzyExtra>| -> Hits {
            let mut first = Vec::new();
            let mut rest = Vec::new();
            // indexed by kind, much cheaper than a map lookup per file
            let mut counts = [(Kind::Other, 0); KINDS];
            let mut per_extension: HashMap<&str, usize> = HashMap::new();
            let mut wanted = q.origin.as_ref().map(|o| q.records.matcher(o));
            for (i, file) in files.iter().enumerate() {
                if !q.show_code && file.kind == Kind::Code {
                    continue;
                }
                let extension = file.extension();
                if q.hidden_extensions.iter().any(|h| h == extension)
                    || q.hidden.contains(&file.lower)
                {
                    continue;
                }
                let typed = |e: &Extension| match e {
                    Extension::Is(e) => extension == *e,
                    Extension::Starts(start) => extension.starts_with(start),
                };
                if !(extensions.is_empty() || extensions.iter().any(typed)) {
                    continue;
                }
                let matches = words.iter().enumerate().all(|(wi, word)| {
                    if active.get(wi) == Some(&true) {
                        // an active word matched nothing exactly, so only a typo can match it
                        let Some(fuzzy) = word.fuzzy.as_ref() else {
                            return false;
                        };
                        let extra = extras.get(&wi);
                        let extra_hit = extra.is_some_and(|extra| {
                            extra.tagged.get(i) == Some(&true)
                                || extra.needles.iter().any(|needle| {
                                    file.tokens.contains(needle.as_str())
                                        || (!file.words.is_empty()
                                            && file.words.contains(needle.as_str()))
                                })
                        });
                        extra_hit
                            || fuzzy.matches_tokens(&file.tokens)
                            || (!file.words.is_empty() && fuzzy.matches_tokens(&file.words))
                    } else {
                        word.matches_exact(file, i)
                    }
                });
                if !matches || wanted.as_mut().is_some_and(|fits| !fits(file)) {
                    continue;
                }
                // an unreal package is also an engine file
                let engine = file.kind != Kind::Engine && file.class.is_some();
                let kind = q.kinds.is_empty()
                    || q.kinds.contains(&file.kind)
                    || (engine && q.kinds.contains(&Kind::Engine));
                if kind && !extension.is_empty() {
                    *per_extension.entry(extension).or_default() += 1;
                }
                if !q.extensions.is_empty() && !q.extensions.iter().any(|e| e == extension) {
                    continue;
                }
                let count = &mut counts[file.kind as usize];
                *count = (file.kind, count.1 + 1);
                if engine {
                    let count = &mut counts[Kind::Engine as usize];
                    *count = (Kind::Engine, count.1 + 1);
                }
                if !kind {
                    continue;
                }
                let name = &file.lower[file.lower_name..];
                let in_name = words.iter().all(|w| {
                    w.primaries.iter().all(|p| {
                        p.text
                            .as_ref()
                            .is_none_or(|f| f.find(name.as_bytes()).is_some())
                    })
                });
                if !relevance || in_name {
                    first.push(file.clone());
                } else {
                    rest.push(file.clone());
                }
            }
            first.append(&mut rest);
            match q.sort.by {
                SortBy::Relevance => {}
                SortBy::Name => first = sorted(&first, |_| ()),
                SortBy::Type => first = sorted(&first, |f| (f.kind as u8, f.extension())),
                SortBy::Extension => first = sorted(&first, |f| f.extension()),
                SortBy::Size => first = sorted(&first, |f| f.size),
                SortBy::Modified => first = sorted(&first, |f| f.modified),
                SortBy::Rating => {
                    first = sorted(&first, |f| q.marks.get(&f.path).map_or(0, |m| m.stars))
                }
            }
            if q.sort.descending {
                first.reverse();
            }
            let mut extensions: Vec<_> = per_extension
                .into_iter()
                .map(|(e, n)| (e.to_owned(), n))
                .collect();
            extensions.sort_unstable();
            Hits {
                files: first,
                counts: counts.into_iter().filter(|c| c.1 > 0).collect(),
                extensions,
                stacks: Stacks::default(),
            }
        };

        let empty = HashMap::new();
        let exact = run(&[], &empty);
        if !exact.files.is_empty() {
            return exact;
        }
        // nothing matched: forgive typos only in the words that matched nowhere
        let mut active = vec![false; words.len()];
        let mut any = false;
        for (wi, word) in words.iter().enumerate() {
            if word.fuzzy.is_some()
                && !files
                    .iter()
                    .enumerate()
                    .any(|(i, file)| word.matches_exact(file, i))
            {
                active[wi] = true;
                any = true;
            }
        }
        if !any {
            return exact;
        }
        let mut extras: HashMap<usize, FuzzyExtra> = HashMap::new();
        for (wi, on) in active.iter().enumerate() {
            if !on {
                continue;
            }
            let fuzzy = words[wi].fuzzy.as_ref().expect("active word is fuzzy");
            let group_ids = if fuzzy.parts.len() == 1 && fuzzy.parts[0].chars.len() >= 4 {
                fuzzy.parts[0]
                    .max
                    .map(|max| q.synonyms.fuzzy_groups(&fuzzy.parts[0].chars, max))
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let mut needles: Vec<String> = Vec::new();
            for id in group_ids {
                for needle in q.synonyms.group_needles(id) {
                    if !needles.contains(needle) {
                        needles.push(needle.clone());
                    }
                }
            }
            let marks = tagged(&|_, tokens| {
                fuzzy.matches_tokens(tokens)
                    || needles
                        .iter()
                        .any(|needle| tokens.contains(needle.as_str()))
            });
            extras.insert(
                wi,
                FuzzyExtra {
                    needles,
                    tagged: marks,
                },
            );
        }
        run(&active, &extras)
    }

    /// splits the typed words into those that name an extension and the others
    fn typed_extensions<'a>(&self, text: &'a str) -> (Vec<Extension<'a>>, Vec<&'a str>) {
        let mut extensions = Vec::new();
        let mut others = Vec::new();
        for word in text.split_whitespace() {
            let named = word.strip_prefix("ext:");
            let name = match named {
                Some(name) => name.trim_start_matches('.'),
                None => word.strip_prefix('.').unwrap_or(""),
            };
            let any =
                |wanted: &dyn Fn(&str) -> bool| self.files.iter().any(|f| wanted(f.extension()));
            if name.is_empty() {
                // "ext:" is still being typed, a lone dot is text
                if named.is_none() {
                    others.push(word);
                }
            } else if any(&|e| e == name) {
                extensions.push(Extension::Is(name));
            } else if named.is_some() || any(&|e| e.starts_with(name)) {
                extensions.push(Extension::Starts(name));
            } else {
                others.push(word);
            }
        }
        (extensions, others)
    }

    /// the files of a collection, sorted by path, with a stand-in for each missing one
    fn members(&self, only: &BTreeSet<String>) -> Vec<Arc<File>> {
        let mut at = 0;
        only.iter()
            .map(|path| {
                at = seek(&self.files, at, path);
                match self.files.get(at) {
                    Some(file) if file.path == *path => file.clone(),
                    _ => {
                        let mut file = File::new(path.clone(), 0, 0);
                        file.missing = true;
                        Arc::new(file)
                    }
                }
            })
            .collect()
    }
}

/// the first index from `at` whose path is not before `path`; both lists are sorted
/// by path, so walking one along the other this way looks at few files
fn seek(files: &[Arc<File>], at: usize, path: &str) -> usize {
    let mut step = 1;
    while files.get(at + step).is_some_and(|f| *f.path < *path) {
        step *= 2;
    }
    let end = files.len().min(at + step + 1);
    at + files[at..end].partition_point(|f| *f.path < *path)
}

// sets `found` for those of `files` that are among `paths`, both sorted by path
fn mark_paths<'a>(
    files: &[Arc<File>],
    found: &mut [bool],
    paths: impl Iterator<Item = &'a String>,
) {
    let mut at = 0;
    for path in paths {
        at = seek(files, at, path);
        if files.get(at).is_some_and(|f| f.path == *path) {
            found[at] = true;
        }
    }
}

/// by `key`, then names in natural order ignoring case, then paths
fn sorted<'a, K: Ord>(files: &'a [Arc<File>], key: impl Fn(&'a File) -> K) -> Vec<Arc<File>> {
    // the start of the name sits next to the key, so most comparisons read no further
    let mut keyed: Vec<_> = files
        .iter()
        .map(|f| ((key(f), name_start(&f.lower[f.lower_name..])), f))
        .collect();
    keyed.sort_unstable_by(|(a, x), (b, y)| {
        a.cmp(b)
            .then_with(|| {
                let name = |f: &'a File| &f.lower.as_bytes()[f.lower_name..];
                natural(name(x), name(y))
            })
            .then_with(|| x.path.cmp(&y.path))
    });
    keyed.into_iter().map(|(_, f)| f.clone()).collect()
}

/// 32 bytes whose order agrees with `natural`: a number is written as a digit, its
/// length and then itself
fn name_start(name: &str) -> [u128; 2] {
    let mut out = [0u8; 32];
    let mut to = out.iter_mut();
    let mut rest = name.as_bytes();
    while let Some(&c) = rest.first() {
        if to.len() == 0 {
            break;
        }
        if c.is_ascii_digit() {
            let end = rest.iter().position(|c| !c.is_ascii_digit());
            let (mut number, after) = rest.split_at(end.unwrap_or(rest.len()));
            while let [b'0', tail @ ..] = number {
                number = tail;
            }
            let head = [b'0', number.len().min(255) as u8];
            for (to, c) in to.by_ref().zip(head.iter().chain(number)) {
                *to = *c;
            }
            rest = after;
        } else {
            if let Some(to) = to.next() {
                *to = c;
            }
            rest = &rest[1..];
        }
    }
    let half = |i: usize| u128::from_be_bytes(std::array::from_fn(|j| out[i * 16 + j]));
    [half(0), half(1)]
}

/// like byte order, but a run of digits counts as the number it spells
fn natural(a: &[u8], b: &[u8]) -> Ordering {
    let digits = |s: &[u8]| {
        s.iter()
            .position(|c| !c.is_ascii_digit())
            .unwrap_or(s.len())
    };
    let zeros = |s: &[u8]| s.iter().position(|c| *c != b'0').unwrap_or(s.len());
    let (mut a, mut b) = (a, b);
    loop {
        let same = a
            .iter()
            .zip(b)
            .take_while(|(x, y)| x == y && !x.is_ascii_digit());
        let same = same.count();
        (a, b) = (&a[same..], &b[same..]);
        match (a.first(), b.first()) {
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                (a, b) = (&a[zeros(a)..], &b[zeros(b)..]);
                let (n, m) = (digits(a), digits(b));
                let order = n.cmp(&m).then_with(|| a[..n].cmp(&b[..m]));
                if order != Ordering::Equal {
                    return order;
                }
                (a, b) = (&a[n..], &b[m..]);
            }
            (x, y) => return x.cmp(&y),
        }
    }
}

// a drive root keeps its backslash
pub(crate) fn parent(path: &str) -> &str {
    let Some(i) = path.rfind('\\') else {
        return path;
    };
    let end = if path[..i].ends_with(':') { i + 1 } else { i };
    &path[..end]
}

/// the folder with one trailing backslash, so `D:\a` does not match `D:\ab`
pub(crate) fn prefix(folder: &str) -> String {
    format!("{}\\", folder.trim_end_matches('\\'))
}

fn is_below(path: &str, root: &str) -> bool {
    path.strip_prefix(root.trim_end_matches('\\'))
        .is_some_and(|rest| rest.starts_with('\\'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(files: &[&str]) -> Library {
        let mut files: Vec<_> = files
            .iter()
            .map(|path| Arc::new(File::new(format!(r"D:\{path}"), 1, 0)))
            .collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Library::new(vec![r"D:\".into()], files)
    }

    fn search_with(
        library: &Library,
        text: &str,
        vocab: &str,
        tags: Vec<Tag>,
        tagged: &[&str],
    ) -> Vec<String> {
        let entries = crate::tagging::parse_vocab(vocab).unwrap();
        let query = Query {
            text: text.into(),
            tags,
            tagged: tagged.iter().map(|t| (*t).to_owned()).collect(),
            synonyms: Arc::new(Synonyms::new(&entries)),
            ..Query::default()
        };
        let hits = library.search(&query);
        hits.files.iter().map(|f| f.name().to_owned()).collect()
    }

    fn tag(name: &str, files: &[&str]) -> Tag {
        Tag {
            name: name.into(),
            files: Arc::new(files.iter().map(|file| format!(r"D:\{file}")).collect()),
        }
    }

    #[test]
    fn words_split_at_case_digits_and_punctuation() {
        assert_eq!(
            tokens_of("SM_WoodenCrate_01.fbx"),
            " sm wooden crate 01 fbx "
        );
        assert_eq!(tokens_of("RPGGame-v2"), " rpg game v 2 ");
        assert_eq!(tokens_of("café_Épée"), " café épée ");
        assert_eq!(tokens_of(""), "");
        assert_eq!(tokens_of("___"), "");
    }

    #[test]
    fn synonyms_and_alternate_spellings_find_files() {
        let library = library(&[
            "building.fbx",
            "chair.fbx",
            "color_map.png",
            "colour_palette.png",
            "grey_stone.png",
            "oak_basecolor_4k.png",
            "oak_planks.fbx",
            "ui_button.fbx",
        ]);
        let vocab = "wood = wooden, timber, planks\n\
                     ui = interface, hud\n\
                     albedo = base color, basecolor, diffuse\n";
        let tags = vec![tag("wood", &["chair.fbx"])];
        let names = |text: &str| search_with(&library, text, vocab, tags.clone(), &[]);

        // both the path and the tag are found through an alias
        assert_eq!(names("timber"), ["chair.fbx", "oak_planks.fbx"]);
        // a short alias only matches a whole word, so "ui" does not find "building"
        assert_eq!(names("interface"), ["ui_button.fbx"]);
        assert_eq!(names("hud"), ["ui_button.fbx"]);
        // a phrase alias works, whatever the spelling of its words
        assert_eq!(names("base colour"), ["oak_basecolor_4k.png"]);
        assert_eq!(names("basecolor"), ["oak_basecolor_4k.png"]);
        // alternate spellings work both ways without the vocabulary
        assert_eq!(names("colour"), ["colour_palette.png", "color_map.png"]);
        assert_eq!(
            names("color"),
            [
                "color_map.png",
                "oak_basecolor_4k.png",
                "colour_palette.png"
            ]
        );
        assert_eq!(names("gray stone"), ["grey_stone.png"]);
        // a tag can be found by prefix or through an alias
        assert_eq!(names("#timber"), ["chair.fbx"]);
        assert!(names("#wood").contains(&"chair.fbx".to_owned()));
    }

    #[test]
    fn typos_find_paths_camel_case_tags_and_synonyms() {
        let library = library(&[
            "SM_WoodenCrate_01.fbx",
            "hero_character.fbx",
            "knight_body.fbx",
            "model_a.fbx",
            "modle_b.fbx",
            "rock_cliff.png",
            "table.fbx",
        ]);
        let vocab = "character = characters, avatar\n\
                     wood = wooden, timber, planks\n";
        let tags = vec![
            tag("character", &["rock_cliff.png"]),
            tag("wood", &["table.fbx"]),
        ];
        let names = |text: &str| search_with(&library, text, vocab, tags.clone(), &[]);

        // the typo also reaches the vocabulary term wooden, and so the wood tag
        assert_eq!(names("wodden"), ["SM_WoodenCrate_01.fbx", "table.fbx"]);
        assert_eq!(names("wodden crate"), ["SM_WoodenCrate_01.fbx"]);
        assert_eq!(names("chracter"), ["hero_character.fbx", "rock_cliff.png"]);
        assert_eq!(names("knigth"), ["knight_body.fbx"]);
        // a typo can still reach the vocabulary: timbr -> timber -> wood
        assert_eq!(names("timbr"), ["SM_WoodenCrate_01.fbx", "table.fbx"]);
        // a typo in a hyphenated word works too
        assert_eq!(names("rock-clif"), ["rock_cliff.png"]);
        // exact matches are not mixed with fuzzy ones
        assert_eq!(names("modle"), ["modle_b.fbx"]);
        assert_eq!(names("model a"), ["model_a.fbx"]);
    }

    #[test]
    fn typos_do_not_match_a_short_shared_syllable() {
        let library = library(&["overcast_evening.hdr", "rock_cliff.png"]);
        let names = |text: &str| search_with(&library, text, "", Vec::new(), &[]);
        assert!(names("castle").is_empty());
        // the whole word or its prefix has to be close, not a piece in the middle
        assert!(names("overcats").contains(&"overcast_evening.hdr".to_owned()));

        let chars = |word: &str| word.chars().collect::<Vec<char>>();
        assert!(approx_in_token(&chars("wodden"), "wooden", 2));
        assert!(approx_in_token(&chars("wodden"), "woodencrate", 2));
        assert!(approx_in_token(&chars("knigth"), "knight", 2));
        assert!(approx_in_token(&chars("chracter"), "character", 2));
        assert!(!approx_in_token(&chars("castle"), "overcast", 2));
    }

    #[test]
    fn typo_fallback_keeps_filters_and_tags() {
        let library = library(&["oak_planks.png", "oak_planks.fbx", "table.obj"]);
        let vocab = "wood = wooden, timber, planks\n";
        let tags = vec![tag("wood", &["table.obj"])];
        let entries = crate::tagging::parse_vocab(vocab).unwrap();
        let query = Query {
            text: "plnks".into(),
            extensions: vec!["fbx".into()],
            tags,
            synonyms: Arc::new(Synonyms::new(&entries)),
            ..Query::default()
        };
        let hits = library.search(&query);
        let names: Vec<_> = hits.files.iter().map(|f| f.name()).collect();
        assert_eq!(names, ["oak_planks.fbx"]);
        assert_eq!(hits.counts.get(&Kind::Model), Some(&1));
        // the extension menu still counts every text match, before the filter
        assert_eq!(
            hits.extensions,
            [
                ("fbx".to_owned(), 1),
                ("obj".to_owned(), 1),
                ("png".to_owned(), 1)
            ]
        );
    }

    #[test]
    fn name_starts_agree_with_the_natural_order() {
        let names = [
            "",
            "0",
            "00",
            "1",
            "a",
            "a0",
            "a00b",
            "a1",
            "a1b",
            "a01c",
            "a2",
            "a10",
            "a_",
            "aa",
            "a 2",
            "part 2 of the long name 10",
            "part 2 of the long name 9",
            "é1",
            "a beginning that two names share, then 2",
            "a beginning that two names share, then 10",
            "~",
            "123456789012345678",
            "123456789012345679",
            "12345678901234567",
        ];
        for a in names {
            for b in names {
                let natural = natural(a.as_bytes(), b.as_bytes());
                let start = name_start(a).cmp(&name_start(b));
                assert!(start == Ordering::Equal || start == natural, "{a:?} {b:?}");
            }
        }
    }
}

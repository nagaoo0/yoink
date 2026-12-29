#!/usr/bin/env python3
"""Tag a Yoink library with automatic rules and a local LLM through Ollama or LM Studio.

Nothing is tagged until you pass --apply. By default the script only reads the
library, tags from a closed vocabulary and writes a plan:

    yoink-cli export --links > library.jsonl
    python scripts/tag_library.py --in library.jsonl --sample 300
    python scripts/tag_library.py --in library.jsonl            # whole library, plan only
    python scripts/tag_library.py --in library.jsonl --apply    # then tag through Yoink

Settings come from the Settings window in Yoink, saved in tagging.json in
Yoink's data folder (%LOCALAPPDATA%\\Yoink, or YOINK_DATA when set): the local
server (Ollama or LM Studio), its address, the text model, an optional vision
model, how many requests run at once, the tagging rules, the automatic rules
and the tag vocabulary. Command line flags override them for one run.

Automatic rules run first and need no model at all. Lines like
`folder: kitbash => kitbash` or `name: crates & kind: model => crate, container`
match file names, folders, relative paths, types, extensions and linked files
(words, simple plurals, | alternatives, & conditions and re: regular
expressions) and add tags from the vocabulary. --auto-only (alias --no-llm)
runs only these rules and never contacts a model; --no-auto leaves them out.

Both model servers are spoken to locally over http: Ollama through /api/chat,
LM Studio through its OpenAI-compatible /v1/chat/completions (start it in LM
Studio's Developer tab; LM Studio answers the address with or without /v1).

Two model passes:
  * Names pass: untagged files from `yoink-cli export --links` are described by
    their path, folder, type, size and the names of the files linked to them.
    The model may only answer with tags from the vocabulary (constrained JSON
    output), so it cannot invent new tags or spellings. Files whose automatic
    tags already reach the tag limit are not sent to the model.
  * Vision pass (only when a vision model is set): files the names pass could
    not tag, files with generic names like IMG_0042 or mesh_01, or every
    eligible file with --vision-all, get their preview made by `yoink-cli
    preview` and sent to the vision model with the same vocabulary. Vision
    tags come after automatic tags, then any extra tags from the names pass, up
    to max tags.

Every model answer is cached in tag_cache.jsonl, keyed by the model, vocabulary,
rules, path, size and modified time. Running again only asks about new or
changed files. --apply groups the plan by tag and calls `yoink-cli tag TAG
PATH...` in batches. Yoink must be running with "Let coding agents make
changes" on.

Requires Python 3.10+; automatic rules alone need nothing else. For model
tagging a local server: Ollama (https://ollama.com) with a model pulled, for
example `ollama pull qwen3:8b` and, for the vision pass, `ollama pull gemma3:4b`;
or LM Studio with the models downloaded and its local server running. Only the
standard library is used.
"""

from __future__ import annotations

import argparse
import base64
import concurrent.futures
import hashlib
import json
import os
import random
import re
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

PROMPT_VERSION = "2"
# enough context for the whole vocabulary, the instructions and the answer
OLLAMA_NUM_CTX = 8192
HERE = Path(__file__).resolve().parent
# the installer puts yoink-cli one folder above this script
INSTALLED_CLI = HERE.parent / "yoink-cli.exe"

# the local programs that can serve models, their names and default addresses
PROVIDER_LABEL = {"ollama": "Ollama", "lmstudio": "LM Studio"}
PROVIDER_HOST = {"ollama": "http://127.0.0.1:11434", "lmstudio": "http://127.0.0.1:1234"}
PROVIDER_HINT = {
    "ollama": "Is Ollama running (`ollama serve`)?",
    "lmstudio": "Is LM Studio's local server running? Start it in LM Studio's Developer tab (or run `lms server start`).",
}

# kinds of files Yoink can draw a thumbnail of, so there is a picture to show a vision model
VISION_KINDS = {"model", "texture", "work file", "engine file", "material"}
# names that say nothing about the asset, so a look at the preview is worth it
GENERIC_STEMS = {
    "untitled", "image", "img", "picture", "photo", "texture", "tex", "material", "mat", "mesh",
    "model", "object", "cube", "plane", "sphere", "cylinder", "asset", "new", "final", "render",
    "preview", "default", "temp", "tmp", "test", "export", "scan", "file", "document", "sprite",
    "icon", "pattern",
}
GENERIC_RE = re.compile(
    r"^(?:"
    r"(?:img|dsc|dscn|dcim|pxl|pic|photo|screenshot|untitled|new|final|render|export|mesh|model|tex|texture|mat|material|obj|object|file|asset|scan)[ _\-]*\d*"
    r"|\d+"
    r"|[0-9a-f]{8,}"
    r"|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"
    r"|[a-z]{1,2}\d*"
    r"|[bcdfghjklmnpqrstvwxz]{3}\d*"
    r")$"
)
TRAILING_RE = re.compile(r"[\s_\-]*(?:copy|final|new|v\d+)(?:[\s_\-]*\d+)*$")


class Fatal(Exception):
    """an error that makes every remaining request pointless"""


def human_size(n: int) -> str:
    size = float(n)
    for unit in ("B", "KB", "MB", "GB"):
        if size < 1024 or unit == "GB":
            return f"{size:.0f} {unit}" if unit == "B" else f"{size:.1f} {unit}"
        size /= 1024
    return f"{n} B"


def basename(path: str) -> str:
    return path.replace("/", "\\").rsplit("\\", 1)[-1]


def generic_name(asset: dict) -> bool:
    """whether the file's own name says little: IMG_0042, mesh_01, c1a2b3d4, untitled..."""
    name = basename(asset.get("path", ""))
    stem = (name.rsplit(".", 1)[0] if "." in name else name).strip().lower()
    if not stem:
        return True
    if stem in GENERIC_STEMS:
        return True
    trimmed = TRAILING_RE.sub("", stem).strip(" _-") or stem
    return bool(GENERIC_RE.match(stem) or GENERIC_RE.match(trimmed))


def wants_vision(asset: dict, has_tags: bool, vision_all: bool) -> bool:
    """files whose names left them untagged, or whose names say little, get a look"""
    if str(asset.get("kind", "")).lower() not in VISION_KINDS:
        return False
    return vision_all or not has_tags or generic_name(asset)


# ---------------------------------------------------------------- settings


def normalize_provider(value) -> str:
    """ollama or lmstudio; anything else gives an empty string"""
    key = str(value or "ollama").strip().lower()
    return {"ollama": "ollama", "lmstudio": "lmstudio", "lm-studio": "lmstudio", "lm studio": "lmstudio", "lm_studio": "lmstudio"}.get(key, "")


def normalize_host(provider: str, host: str) -> str:
    """the address without a trailing slash or LM Studio's /v1; an empty or other-server address becomes this server's own"""
    host = str(host or "").strip().rstrip("/")
    other = PROVIDER_HOST["lmstudio" if provider == "ollama" else "ollama"]
    if not host or host.lower() == other:
        host = PROVIDER_HOST[provider]
    if provider == "lmstudio" and host.lower().endswith("/v1"):
        host = host[:-3].rstrip("/")
    return host


def default_config_path() -> Path:
    """tagging.json where Yoink keeps its data, the same place the app uses"""
    data = os.environ.get("YOINK_DATA")
    if not data:
        if os.name == "nt":
            base = os.environ.get("LOCALAPPDATA") or str(Path.home() / "AppData" / "Local")
            data = str(Path(base) / "Yoink")
        elif sys.platform == "darwin":
            data = str(Path.home() / "Library" / "Application Support" / "Yoink")
        else:
            data = str(Path.home() / ".local" / "share" / "yoink")
    return Path(data) / "tagging.json"


def default_config() -> dict:
    """what Yoink starts with before anything is saved in its Settings window"""
    return {
        "ai": {
            "provider": "ollama",
            "host": "http://127.0.0.1:11434",
            "model": "qwen3:8b",
            "vision_model": "",
            "concurrency": 2,
            "timeout": 300,
            "keep_alive": "30m",
            "think": False,
        },
        "tags": {
            "max_tags": 5,
            "include_tagged": False,
            "rules": (HERE / "tag_rules.txt").read_text(encoding="utf-8"),
            "auto_rules": (HERE / "tag_auto_rules.txt").read_text(encoding="utf-8"),
            "vocab": (HERE / "tag_vocab.txt").read_text(encoding="utf-8"),
        },
    }


def load_config(path: Path) -> dict:
    """the saved settings with the built-in defaults filling any gaps"""
    config = default_config()
    if not path.is_file():
        return config
    try:
        saved = json.loads(path.read_text(encoding="utf-8-sig"))
    except (OSError, ValueError) as error:
        print(f"warning: cannot read {path} ({error}); using the built-in defaults", file=sys.stderr)
        return config
    if isinstance(saved, dict):
        for section in ("ai", "tags"):
            values = saved.get(section)
            if isinstance(values, dict):
                config[section].update({k: v for k, v in values.items() if k in config[section]})
    return config


# ---------------------------------------------------------------- vocabulary


def parse_vocab(text: str, where: str = "the vocabulary") -> tuple[list[str], dict[str, list[str]], str]:
    tags: list[str] = []
    aliases: dict[str, list[str]] = {}
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        name, _, rest = line.partition("=")
        name = " ".join(name.lower().split())
        if not name:
            sys.exit(f"{where}, line {number}: tag name is empty")
        if " " in name:
            sys.exit(f"{where}, line {number}: tag '{name}' has a space; use '-', e.g. '{name.replace(' ', '-')}'")
        if name in aliases:
            sys.exit(f"{where}, line {number}: tag '{name}' is listed twice")
        tags.append(name)
        words = [" ".join(a.lower().split()) for a in rest.split(",")]
        aliases[name] = [a for a in dict.fromkeys(words) if a and a != name]
    if not tags:
        sys.exit(f"{where}: no tags in the vocabulary (add them in Yoink's Settings window)")
    described = "\n".join(f"{tag}={','.join(aliases[tag])}" for tag in tags)
    digest = hashlib.sha1(described.encode("utf-8")).hexdigest()[:12]
    return tags, aliases, digest


# ---------------------------------------------------------------- automatic rules (no model)


# what an automatic rule can look at
AUTO_TARGETS = ("any", "name", "stem", "folder", "path", "ext", "kind", "root", "linked", "missing")
IRREGULAR_PLURALS = {
    "foot": "feet",
    "tooth": "teeth",
    "man": "men",
    "woman": "women",
    "child": "children",
    "person": "people",
    "mouse": "mice",
    "goose": "geese",
    "knife": "knives",
    "leaf": "leaves",
    "wolf": "wolves",
    "life": "lives",
    "shelf": "shelves",
    "elf": "elves",
    "loaf": "loaves",
    "thief": "thieves",
    "scarf": "scarves",
    "half": "halves",
    "cactus": "cacti",
    "fungus": "fungi",
}


def normalize_tokens(text: str) -> list[str]:
    """lower-case words of a name or path; camelCase, _ - . & and spaces all break words"""
    text = re.sub(r"(?<=[a-z0-9])(?=[A-Z])", " ", text)
    # but the s of LODs or UVs stays on its word
    text = re.sub(r"(?<=[A-Z])(?=[A-Z](?!s(?![a-z]))[a-z])", " ", text)
    return re.findall(r"[a-z0-9]+", text.lower())


def takes_es(word: str) -> bool:
    return word.endswith(("s", "x", "z", "ch", "sh", "o"))


def plural_forms(word: str) -> set[str]:
    """simple plural spellings of a word, plus its irregular one"""
    forms = {word + "s", word}
    if takes_es(word):
        forms.add(word + "es")
    if word.endswith("y") and len(word) > 1 and word[-2] not in "aeiouy":
        forms.add(word[:-1] + "ies")
    if word.endswith("f"):
        forms.add(word[:-1] + "ves")
    if word.endswith("fe"):
        forms.add(word[:-2] + "ves")
    if word in IRREGULAR_PLURALS:
        forms.add(IRREGULAR_PLURALS[word])
    for singular, plural in IRREGULAR_PLURALS.items():
        if plural == word:
            forms.add(singular)
    return forms


def matching_forms(word: str) -> set[str]:
    """every token spelling a rule word matches: singular, plural or irregular"""
    forms = plural_forms(word)
    if word.endswith("ies") and len(word) > 3:
        forms.add(word[:-3] + "y")
    if word.endswith("ves") and len(word) > 3:
        forms.add(word[:-3] + "f")
        forms.add(word[:-3] + "fe")
    if word.endswith("es") and len(word) > 2 and takes_es(word[:-2]):
        forms.add(word[:-2])
    if word.endswith("s") and not word.endswith("ss") and len(word) > 1:
        forms.add(word[:-1])
    return forms


def words_match(a: str, b: str) -> bool:
    """crate matches crates, foot matches feet, and the other way round"""
    return b in matching_forms(a)


def phrase_matches(phrase: list[str], tokens: list[str]) -> bool:
    """whether the words of phrase appear in order in tokens"""
    if not phrase or len(phrase) > len(tokens):
        return False
    for start in range(len(tokens) - len(phrase) + 1):
        if all(words_match(phrase[i], tokens[start + i]) for i in range(len(phrase))):
            return True
    return False


def _plain_matcher(pattern: str, where: str, number: int) -> dict:
    words = [alt.strip() for alt in pattern.split("|") if alt.strip()]
    phrases = [normalize_tokens(alt) for alt in words]
    if not words or not all(phrases):
        sys.exit(f"{where}, auto rule line {number}: the pattern is empty")
    return {
        "kind": "plain",
        # only ext compares these, with or without the dot
        "words": [w.lower().lstrip(".") for w in words],
        "words_set": {w.lower().lstrip(".") for w in words},
        "forms": [[matching_forms(word) for word in phrase] for phrase in phrases],
    }


def parse_auto_rules(text: str, where: str, vocab: set[str]) -> "AutoRules":
    """reads `[target:] pattern => tag, tag` rules; plural word matching, | alternatives,
    & conditions and `re:` regular expressions. Tags not in the vocabulary are skipped."""
    rules: list[dict] = []
    warned: set[str] = set()
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if "=>" not in line:
            sys.exit(
                f"{where}, auto rule line {number}: missing '=>' "
                "(write for example: folder: kitbash => kitbash)"
            )
        left, right = line.split("=>", 1)
        tags: list[str] = []
        for part in right.split(","):
            tag = part.strip().lower()
            if not tag:
                continue
            if any(ch.isspace() for ch in tag):
                sys.exit(
                    f"{where}, auto rule line {number}: tag '{tag}' has a space; "
                    "tags use hyphens, like hard-surface"
                )
            if tag not in vocab:
                if tag not in warned:
                    warned.add(tag)
                    print(
                        f"auto rules: '{tag}' is not in the vocabulary ({where}, line {number}); skipping it",
                        file=sys.stderr,
                    )
                continue
            if tag not in tags:
                tags.append(tag)
        if not tags:
            continue
        conditions: list[tuple[str, dict]] = []
        for raw_cond in left.split("&"):
            cond = raw_cond.strip()
            if not cond:
                sys.exit(f"{where}, auto rule line {number}: empty condition before or after '&'")
            target, pattern = "any", cond
            if ":" in cond:
                prefix, rest = cond.split(":", 1)
                prefix = prefix.strip().lower()
                if prefix in AUTO_TARGETS:
                    target, pattern = prefix, rest.strip()
                elif prefix == "re":
                    pass  # the whole condition is a regular expression
                elif prefix.isalpha():
                    sys.exit(
                        f"{where}, auto rule line {number}: unknown target '{prefix}' "
                        "(use any, name, stem, folder, path, ext, kind, root, linked or missing)"
                    )
            if not pattern:
                sys.exit(f"{where}, auto rule line {number}: the pattern is empty")
            if pattern.startswith("re:"):
                expression = pattern[3:].strip()
                if not expression:
                    sys.exit(f"{where}, auto rule line {number}: the regular expression is empty")
                try:
                    matcher = {"kind": "regex", "regex": re.compile(expression, re.IGNORECASE)}
                except re.error as error:
                    sys.exit(f"{where}, auto rule line {number}: bad regular expression ({error})")
            else:
                matcher = _plain_matcher(pattern, where, number)
            conditions.append((target, matcher))
        rules.append({"line": number, "conditions": conditions, "tags": tags})
    return AutoRules(rules)


def _matcher_keys(target: str, matcher: dict) -> set[str]:
    """tokens that can make this plain condition match, used to index rules"""
    if target == "ext":
        return set(matcher["words"])
    keys: set[str] = set()
    for forms in matcher["forms"]:
        keys.update(forms[0])
    return keys


class AutoRules:
    """automatic rules, indexed by the first word of each plain pattern so a big library
    does not have to test every rule against every file"""

    def __init__(self, rules: list[dict]):
        self.rules = rules
        # one-condition rules: target -> token -> rule numbers
        self.single: dict[str, dict[str, set[int]]] = {}
        # multi-condition rules (for example name & kind) are found by their first condition
        # that is not just a type, then all conditions are checked on the candidate
        self.driver: dict[str, dict[str, set[int]]] = {}
        # regular expressions cannot be indexed by word; these rules are checked on every file
        self.regex_rules: list[int] = []
        for i, rule in enumerate(rules):
            conditions = rule["conditions"]
            if any(matcher["kind"] == "regex" for _, matcher in conditions):
                self.regex_rules.append(i)
                continue
            if len(conditions) == 1:
                target, matcher = conditions[0]
                bucket = self.single.setdefault(target, {})
            else:
                pick = next(
                    (j for j, (target, _) in enumerate(conditions) if target not in ("kind", "ext")),
                    0,
                )
                target, matcher = conditions[pick]
                bucket = self.driver.setdefault(target, {})
            for key in _matcher_keys(target, matcher):
                bucket.setdefault(key, set()).add(i)

    def __len__(self) -> int:
        return len(self.rules)

    def __bool__(self) -> bool:
        return bool(self.rules)


def asset_sources(asset: dict) -> dict[str, tuple[str, list[list[str]]]]:
    """what automatic rules can look at: the raw text (for re: patterns) and its words per part"""
    name = str(asset.get("name") or basename(str(asset.get("path", ""))))
    stem = name.rsplit(".", 1)[0] if "." in name else name
    rel = str(asset.get("relative") or asset.get("path") or "").replace("/", "\\")
    folder = rel.rsplit("\\", 1)[0] if "\\" in rel else ""
    ext = str(asset.get("extension") or (name.rsplit(".", 1)[1] if "." in name else "")).lower().lstrip(".")
    kind = str(asset.get("kind") or "")
    root = basename(str(asset.get("root") or "").rstrip("\\/"))
    linked = [
        basename(str(item.get("path") if isinstance(item, dict) else item))
        for item in (asset.get("linked") or [])
        if item
    ]
    missing = [basename(str(item)) for item in (asset.get("missing") or []) if item]
    sources: dict[str, tuple[str, list[list[str]]]] = {}
    for key, value in (
        ("name", name), ("stem", stem), ("folder", folder), ("path", rel),
        ("ext", ext), ("kind", kind), ("root", root),
    ):
        sources[key] = (value, [normalize_tokens(value)])
    sources["linked"] = ("\n".join(linked), [normalize_tokens(item) for item in linked])
    sources["missing"] = ("\n".join(missing), [normalize_tokens(item) for item in missing])
    any_text = [name, folder, *linked, *missing]
    sources["any"] = ("\n".join(any_text), [normalize_tokens(item) for item in any_text])
    return sources


def _plain_matches(target: str, matcher: dict, raw: str, token_docs: list[list[str]]) -> bool:
    if target == "ext":
        return raw.lower() in matcher["words_set"]
    for tokens in token_docs:
        count = len(tokens)
        for phrase in matcher["forms"]:
            width = len(phrase)
            for start in range(count - width + 1):
                for offset in range(width):
                    if tokens[start + offset] not in phrase[offset]:
                        break
                else:
                    return True
    return False


def condition_matches(target: str, matcher: dict, sources: dict[str, tuple[str, list[list[str]]]]) -> bool:
    raw, token_docs = sources[target]
    if matcher["kind"] == "regex":
        return matcher["regex"].search(raw) is not None
    return _plain_matches(target, matcher, raw, token_docs)


def auto_tags(asset: dict, rules: "AutoRules | list[dict]", max_tags: int) -> list[str]:
    """the first tags from matching rules, in rule order, up to max_tags"""
    if not rules or max_tags <= 0:
        return []
    if not isinstance(rules, AutoRules):
        rules = AutoRules(rules)
    if not rules.rules:
        return []
    sources = asset_sources(asset)
    token_keys: dict[str, set[str]] = {}

    def lookup_keys(target: str) -> set[str]:
        keys = token_keys.get(target)
        if keys is None:
            raw, token_docs = sources[target]
            if target == "ext":
                keys = {raw.lower()}
            else:
                keys = {token for tokens in token_docs for token in tokens}
            token_keys[target] = keys
        return keys

    candidates: set[int] = set()
    for index in (rules.single, rules.driver):
        for target, bucket in index.items():
            for key in lookup_keys(target):
                ids = bucket.get(key)
                if ids:
                    candidates.update(ids)
    candidates.update(rules.regex_rules)

    matching = [
        i for i in candidates
        if all(
            condition_matches(target, matcher, sources)
            for target, matcher in rules.rules[i]["conditions"]
        )
    ]
    tags: list[str] = []
    for i in sorted(matching):
        for tag in rules.rules[i]["tags"]:
            if tag not in tags:
                tags.append(tag)
                if len(tags) >= max_tags:
                    return tags
    return tags


# ---------------------------------------------------------------- prompts


def system_prompt(rules: str, vocab: list[str], aliases: dict[str, list[str]], max_tags: int,
                  vision: bool = False) -> str:
    instructions = rules.strip()
    if "{max_tags}" in instructions:
        instructions = instructions.replace("{max_tags}", str(max_tags))
    else:
        instructions += f"\nPick at most {max_tags} tags."
    if vision:
        instructions += (
            "\nYou also see a small preview picture of this file (its thumbnail); use what it shows "
            "together with its name and folder."
        )
    entries = []
    for tag in vocab:
        extra = aliases.get(tag)
        entries.append(f"{tag} ({', '.join(extra)})" if extra else tag)
    return (
        instructions
        + "\n\nVocabulary (only these tags are allowed; the words in brackets are aliases that mean the same):\n"
        + "; ".join(entries)
    )


def profile(asset: dict) -> str:
    rel = asset.get("relative") or asset["path"]
    folder = rel.rsplit("\\", 1)[0] if "\\" in rel else ""
    root_name = basename(asset.get("root", "").rstrip("\\"))
    lines = [f"path: {rel}"]
    if root_name:
        lines.append(f"library folder: {root_name}")
    if folder:
        lines.append(f"folder: {folder}")
    lines.append(
        f"type: {asset.get('kind', '?')}, {asset.get('extension', '?')}, {human_size(int(asset.get('size', 0)))}"
    )
    linked = list(dict.fromkeys(basename(l["path"]) for l in asset.get("linked") or [] if l.get("path")))
    if linked:
        lines.append("linked files: " + ", ".join(linked[:12]))
    missing = list(dict.fromkeys(basename(m) for m in asset.get("missing") or []))
    if missing:
        lines.append("missing files: " + ", ".join(missing[:8]))
    existing = asset.get("tags") or []
    if existing:
        lines.append("existing tags: " + ", ".join(existing))
    return "\n".join(lines)


# ---------------------------------------------------------------- ollama


class Tagger:
    """one model on one server: Ollama's /api/chat, or LM Studio's OpenAI-compatible
    /v1/chat/completions. Both get the same vocabulary as a JSON schema."""

    def __init__(self, provider: str, host: str, model: str, system: str, vocab: list[str], max_tags: int,
                 timeout: float, think: bool, keep_alive: str):
        self.provider = provider
        self.host = host.rstrip("/")
        self.model_label = PROVIDER_LABEL[provider]
        self.url = self.host + ("/api/chat" if provider == "ollama" else "/v1/chat/completions")
        self.model = model
        self.system = system
        self.allowed = set(vocab)
        self.max_tags = max_tags
        self.timeout = timeout
        self.think = think
        self.keep_alive = keep_alive
        # LM Studio: send reasoning_effort none; dropped for this model if the server refuses it
        self.reasoning_off = True
        self.schema = {
            "type": "object",
            "properties": {
                "tags": {
                    "type": "array",
                    "items": {"type": "string", "enum": vocab},
                    "maxItems": max_tags,
                }
            },
            "required": ["tags"],
        }

    def listed_names(self) -> list[str]:
        """the model names the server lists: Ollama's /api/tags, LM Studio's /v1/models"""
        url = self.host + ("/api/tags" if self.provider == "ollama" else "/v1/models")
        label = self.model_label
        try:
            with urllib.request.urlopen(url, timeout=10) as reply:
                data = json.load(reply)
        except (urllib.error.URLError, OSError, ValueError) as error:
            raise Fatal(
                f"cannot reach {label} at {url}: {error}. {PROVIDER_HINT[self.provider]} "
                "The server, models and address are in Yoink's Settings window."
            ) from error
        if self.provider == "ollama":
            return [m.get("name", "") for m in data.get("models", []) if isinstance(m, dict)]
        return [m.get("id", "") for m in data.get("data", []) if isinstance(m, dict)]

    def check(self, what: str = "model", required: bool = False) -> None:
        names = self.listed_names()
        lower = {name.lower() for name in names}
        if self.model not in names and f"{self.model}:latest" not in names and self.model.lower() not in lower:
            if self.provider == "ollama":
                how = f"run: ollama pull {self.model}"
            else:
                how = "download it in LM Studio, or pick another model"
            message = f"'{self.model}' is not in {self.model_label}'s list ({', '.join(names[:6]) or 'empty'}); {how}"
            if required:
                raise Fatal(
                    f"the {what} is not available: {message}. Or clear it in Yoink's Settings window."
                )
            print(f"note: {message}", file=sys.stderr)

    def request_body(self, asset: dict, image: str | None, max_tokens: int = 256,
                     reasoning_off: bool = True) -> dict:
        text = profile(asset)
        if self.provider == "ollama":
            user: dict = {"role": "user", "content": text}
            if image:
                user["images"] = [image]
            return {
                "model": self.model,
                "messages": [
                    {"role": "system", "content": self.system},
                    user,
                ],
                "stream": False,
                "format": self.schema,
                "options": {"temperature": 0, "num_ctx": OLLAMA_NUM_CTX, "num_predict": max_tokens},
                "keep_alive": self.keep_alive,
                "think": self.think,
            }
        # LM Studio, the OpenAI-compatible way
        if image:
            content: object = [
                {"type": "text", "text": text},
                {"type": "image_url", "image_url": {"url": f"data:image/png;base64,{image}"}},
            ]
        else:
            content = text
        body = {
            "model": self.model,
            "messages": [
                {"role": "system", "content": self.system},
                {"role": "user", "content": content},
            ],
            "temperature": 0,
            "max_tokens": max_tokens,
            "stream": False,
            "response_format": {
                "type": "json_schema",
                "json_schema": {"name": "tags", "strict": True, "schema": self.schema},
            },
        }
        # thinking models (Qwen3 and the like) otherwise spend the whole budget reasoning and
        # never answer; LM Studio takes reasoning_effort none to turn that off
        if reasoning_off:
            body["reasoning_effort"] = "none"
        return body

    def answer_details(self, answer: dict) -> tuple[str, str, str]:
        """the text of the answer, how it ended and any reasoning the model showed"""
        if self.provider == "ollama":
            message = answer.get("message") or {}
            return message.get("content") or "", str(answer.get("done_reason") or ""), message.get("thinking") or ""
        choices = answer.get("choices") or []
        choice = choices[0] if choices and isinstance(choices[0], dict) else {}
        message = choice.get("message") or {}
        content = message.get("content") or ""
        if isinstance(content, list):  # content parts, as some OpenAI-compatible servers send
            content = "".join(part.get("text", "") for part in content if isinstance(part, dict))
        return str(content), str(choice.get("finish_reason") or ""), str(message.get("reasoning_content") or "")

    def ask(self, asset: dict, image: str | None = None) -> list[str]:
        reasoning_off = self.provider == "lmstudio" and self.reasoning_off
        # thinking comes out of the same budget
        max_tokens = 2048 if self.think else 256
        long_tried = self.think
        last: Exception | None = None
        attempt = 0
        while attempt < 3:
            body = self.request_body(asset, image, max_tokens=max_tokens, reasoning_off=reasoning_off)
            data = json.dumps(body).encode("utf-8")
            request = urllib.request.Request(
                self.url, data=data, headers={"Content-Type": "application/json"}
            )
            try:
                with urllib.request.urlopen(request, timeout=self.timeout) as reply:
                    answer = json.load(reply)
                content, finish, reasoning = self.answer_details(answer)
                if content.strip():
                    return self.parse(content)
                # no answer text: a thinking model may have spent the whole budget reasoning
                if not long_tried:
                    long_tried = True
                    max_tokens = 2048
                    continue
                raise RuntimeError(
                    f"{self.model_label} returned no answer for {self.model} (stopped: {finish or 'unknown'}, "
                    f"reasoning: {'yes' if reasoning else 'no'}). If the model thinks before answering, "
                    "turn reasoning off for it, or pick a model that answers directly."
                )
            except urllib.error.HTTPError as error:
                detail = error.read().decode("utf-8", "replace")[:300]
                if error.code == 404:
                    raise Fatal(f"{self.model_label} refused the request: {detail}") from error
                if (self.provider == "lmstudio" and reasoning_off and error.code == 400
                        and "reasoning" in detail.lower()):
                    # this model takes no reasoning setting; ask again without it
                    reasoning_off = False
                    self.reasoning_off = False
                    continue
                last = RuntimeError(f"HTTP {error.code}: {detail}")
            except (urllib.error.URLError, TimeoutError, OSError, ValueError) as error:
                last = error
            attempt += 1
            time.sleep(1.5 * attempt)
        raise RuntimeError(f"gave up after 3 tries: {last}")

    def parse(self, content: str) -> list[str]:
        text = content.strip()
        if text.startswith("```"):
            text = re.sub(r"^```[a-zA-Z]*\s*|\s*```$", "", text)
        data = json.loads(text)
        raw = data.get("tags", []) if isinstance(data, dict) else data
        tags: list[str] = []
        for item in raw:
            tag = str(item).strip().lower()
            if tag in self.allowed and tag not in tags:
                tags.append(tag)
            if len(tags) >= self.max_tags:
                break
        return tags


# ---------------------------------------------------------------- pictures


def make_preview(cli: str, path: str, out_path: str) -> bytes | None:
    """asks yoink-cli for the file's thumbnail; None when it has none to give"""
    try:
        done = subprocess.run([cli, "preview", path, "--out", out_path], capture_output=True, timeout=180)
    except FileNotFoundError:
        raise Fatal(
            f"cannot run '{cli}' to make previews. Put yoink-cli on PATH or pass --cli with its full path"
        ) from None
    except subprocess.TimeoutExpired:
        return None
    try:
        if done.returncode != 0 or not os.path.isfile(out_path) or os.path.getsize(out_path) == 0:
            return None
        with open(out_path, "rb") as handle:
            return handle.read()
    finally:
        try:
            os.unlink(out_path)
        except OSError:
            pass


# ---------------------------------------------------------------- running a pass


def run_pass(todo: list, ask, concurrency: int, on_result) -> str | None:
    """asks `ask(payload)` for every (item, payload) in todo, a few at a time, and hands each
    (item, result, error) to on_result. Returns a fatal message when one task ended the run."""
    if not todo:
        return None
    pending: dict[concurrent.futures.Future, object] = {}
    queue = iter(todo)
    exhausted = False
    fatal: str | None = None

    def fill() -> None:
        nonlocal exhausted
        while fatal is None and not exhausted and len(pending) < concurrency * 3:
            try:
                item, payload = next(queue)
            except StopIteration:
                exhausted = True
                break
            pending[pool.submit(ask, payload)] = item

    with concurrent.futures.ThreadPoolExecutor(max_workers=concurrency) as pool:
        fill()
        while pending and fatal is None:
            finished, _ = concurrent.futures.wait(pending, return_when=concurrent.futures.FIRST_COMPLETED)
            for future in finished:
                item = pending.pop(future)
                try:
                    result = future.result()
                except Fatal as error:
                    fatal = str(error)
                    break
                except Exception as error:  # noqa: BLE001 - one bad file must not stop the batch
                    on_result(item, None, str(error))
                    continue
                on_result(item, result, None)
            fill()
    return fatal


# ---------------------------------------------------------------- cache and plan


def cache_key(provider: str, model: str, vocab_hash: str, rules_hash: str, max_tags: int, think: bool,
              asset: dict, vision: bool = False) -> str:
    parts = (
        PROMPT_VERSION, provider, "vision" if vision else "text", model, vocab_hash, rules_hash,
        str(max_tags), str(think), asset["path"], str(asset.get("size", "")), str(asset.get("modified", "")),
    )
    h = hashlib.sha1()
    for part in parts:
        h.update(part.encode("utf-8"))
        h.update(b"\0")
    return h.hexdigest()


def load_cache(path: Path) -> dict[str, list[str]]:
    cache: dict[str, list[str]] = {}
    if not path.is_file():
        return cache
    # a line cut inside a character then just fails to parse
    with path.open(encoding="utf-8", errors="replace") as handle:
        for line in handle:
            try:
                record = json.loads(line)
                cache[record["key"]] = list(record["tags"])
            except (ValueError, KeyError, TypeError):
                continue
    return cache


def load_assets(path: Path) -> list[dict]:
    # PowerShell's `>` writes UTF-16, cmd's writes UTF-8, some editors add a byte order mark
    raw = path.read_bytes()
    if raw.startswith((b"\xff\xfe", b"\xfe\xff")):
        text = raw.decode("utf-16", "replace")
    elif b"\x00" in raw[:4]:
        text = raw.decode("utf-16-le" if raw[1:2] == b"\x00" else "utf-16-be", "replace")
    else:
        text = raw.decode("utf-8-sig", "replace")
    assets = []
    # not splitlines: names may hold other separators, which json leaves as they are
    for number, line in enumerate(text.split("\n"), 1):
        line = line.strip()
        if not line:
            continue
        try:
            asset = json.loads(line)
        except ValueError as error:
            sys.exit(f"{path}:{number}: not JSON ({error}). Make the file with: yoink-cli export > library.jsonl")
        if not isinstance(asset, dict) or "path" not in asset:
            sys.exit(f"{path}:{number}: line has no path; is this a yoink-cli export?")
        assets.append(asset)
    return assets


def under(asset: dict, folder: str) -> bool:
    """whether the file is inside the folder; folder is already normalized and lower case"""
    path = str(asset.get("path", "")).replace("/", "\\").lower()
    if path == folder or path.startswith(folder + "\\"):
        return True
    # a folder given relative to the library, like "Props/Textures"
    rel = str(asset.get("relative") or "").replace("/", "\\").lower()
    return ":" not in folder and (rel == folder or rel.startswith(folder + "\\"))


def select(assets: list[dict], args: argparse.Namespace, include_tagged: bool) -> list[dict]:
    kinds = [k.strip().lower() for k in args.kind.split(",") if k.strip()] if args.kind else []
    folders = [f.strip().replace("/", "\\").rstrip("\\").lower() for f in (getattr(args, "folder", None) or []) if f.strip()]
    chosen = []
    for asset in assets:
        if not include_tagged and asset.get("tags"):
            continue
        if folders and not any(under(asset, folder) for folder in folders):
            continue
        if kinds:
            kind = str(asset.get("kind", "")).lower()
            if not any(kind == k or kind.startswith(k + " ") for k in kinds):
                continue
        chosen.append(asset)
    if args.sample and args.sample < len(chosen):
        rng = random.Random(args.seed)
        chosen = rng.sample(chosen, args.sample)
    if args.limit and args.limit < len(chosen):
        chosen = chosen[: args.limit]
    return chosen


# ---------------------------------------------------------------- applying


def apply_plan(plan_path: Path, cli: str, max_files: int, max_chars: int) -> int:
    if not plan_path.is_file():
        sys.exit(f"no plan at {plan_path}; run without --apply first")
    by_tag: dict[str, list[str]] = {}
    with plan_path.open(encoding="utf-8") as handle:
        for line in handle:
            try:
                record = json.loads(line)
            except ValueError:
                continue
            for tag in record.get("tags", []):
                by_tag.setdefault(tag, []).append(record["path"])
    if not by_tag:
        print("plan is empty, nothing to apply")
        return 0
    total_ok = 0
    total_failed = 0
    for index, tag in enumerate(sorted(by_tag), 1):
        paths = by_tag[tag]
        ok, failed = 0, 0
        batch: list[str] = []
        chars = 0

        def send(files: list[str]) -> None:
            nonlocal ok, failed
            try:
                done = subprocess.run(
                    [cli, "tag", tag, *files], capture_output=True, text=True, encoding="utf-8", errors="replace"
                )
            except FileNotFoundError:
                sys.exit(f"cannot run '{cli}'. Put yoink-cli on PATH or pass --cli with its full path")
            if done.returncode == 0:
                ok += len(files)
                return
            message = (done.stderr or done.stdout).strip().splitlines()
            reason = message[-1].removeprefix("error: ") if message else "yoink-cli failed"
            # halving cannot help when the app takes no changes at all
            if "Yoink isn't running" in reason or "Yoink is not running" in reason:
                sys.exit(f"stopped: {reason}")
            # one bad path rejects the whole call, so narrow it down
            if len(files) > 1:
                send(files[: len(files) // 2])
                send(files[len(files) // 2 :])
                return
            failed += 1
            print(f"  '{tag}': {files[0]}: {reason}", file=sys.stderr)

        def flush() -> None:
            nonlocal batch, chars
            if batch:
                send(batch)
            batch = []
            chars = 0

        for path in paths:
            if batch and (len(batch) >= max_files or chars + len(path) + 1 > max_chars):
                flush()
            batch.append(path)
            chars += len(path) + 1
        flush()
        total_ok += ok
        total_failed += failed
        print(f"[{index}/{len(by_tag)}] {tag}: tagged {ok} file(s)" + (f", {failed} failed" if failed else ""))
    print(f"done: {total_ok} tag(s) applied, {total_failed} failed")
    return total_failed


# ---------------------------------------------------------------- main


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Tag a Yoink library with automatic rules (no model needed) and a local LLM "
        "through Ollama or LM Studio, in batches. Connection, models, rules, automatic rules and "
        "vocabulary come from Yoink's Settings window (tagging.json); flags below override them.",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "examples:\n"
            "  yoink-cli export --links > library.jsonl\n"
            "  python scripts/tag_library.py --in library.jsonl --auto-only       # rules only, no model\n"
            "  python scripts/tag_library.py --in library.jsonl --sample 300\n"
            "  python scripts/tag_library.py --in library.jsonl --apply\n"
            "  python scripts/tag_library.py --apply            # re-apply an edited plan\n"
            "  python scripts/tag_library.py --in library.jsonl --vision-model gemma3:4b --vision-all\n"
        ),
    )
    parser.add_argument("--in", dest="input", type=Path, help="JSON Lines file from `yoink-cli export --links`")
    parser.add_argument("--out", type=Path, default=Path("tag_plan.jsonl"), help="plan file to write (default: tag_plan.jsonl)")
    parser.add_argument("--cache", type=Path, default=Path("tag_cache.jsonl"), help="answer cache (default: tag_cache.jsonl)")
    parser.add_argument("--config", type=Path, default=None,
                        help="settings file (default: tagging.json in Yoink's data folder, edited in Yoink's Settings window)")
    parser.add_argument("--provider", default=None, help="local AI server: ollama or lmstudio; overrides the settings")
    parser.add_argument("--model", default=None, help="text model name; overrides the settings")
    parser.add_argument("--host", default=None, help="Ollama or LM Studio address; overrides the settings")
    parser.add_argument("--vision-model", default=None,
                        help="small vision model that looks at previews of files whose names say little; "
                             "an empty string turns the vision pass off; overrides the settings")
    parser.add_argument("--no-vision", action="store_true", help="skip the vision pass on this run, even if a vision model is set")
    parser.add_argument("--vision-all", action="store_true",
                        help="look at previews of every eligible file, not only ones the names left untagged or with generic names")
    parser.add_argument("--vocab", type=Path, default=None, help="read the vocabulary from this file instead of the settings")
    parser.add_argument("--auto-rules", type=Path, default=None,
                        help="read automatic rules from this file instead of the settings")
    parser.add_argument("--no-auto", action="store_true",
                        help="skip the automatic rules; let only the model tag files")
    parser.add_argument("--auto-only", "--no-llm", dest="auto_only", action="store_true",
                        help="apply only the automatic rules; no model is contacted")
    parser.add_argument("--max-tags", type=int, default=None, help="most tags per file; overrides the settings")
    parser.add_argument("--concurrency", type=int, default=None, help="requests in flight; overrides the settings")
    parser.add_argument("--timeout", type=float, default=None, help="seconds to wait for one answer; overrides the settings")
    parser.add_argument("--keep-alive", default=None, help="how long Ollama keeps the model loaded (Ollama only); overrides the settings")
    parser.add_argument("--think", action=argparse.BooleanOptionalAction, default=None,
                        help="let thinking models reason first, Ollama only (--think / --no-think); overrides the settings")
    parser.add_argument("--include-tagged", action=argparse.BooleanOptionalAction, default=None,
                        help="also look at files that already have tags, adding only new ones (--include-tagged / --no-include-tagged)")
    parser.add_argument("--kind", help="only these kinds, comma separated: model,texture,work,engine,...")
    parser.add_argument("--folder", action="append", metavar="PATH",
                        help="only files under this folder (absolute, or relative to its library root); can be given more than once")
    parser.add_argument("--limit", type=int, help="only the first N files after filtering")
    parser.add_argument("--sample", type=int, help="random sample of N files after filtering (for a trial run)")
    parser.add_argument("--seed", type=int, default=1, help="random seed for --sample (default: 1)")
    parser.add_argument("--refresh", action="store_true", help="ignore cached answers and ask again")
    parser.add_argument("--apply", action="store_true", help="tag through yoink-cli after writing the plan (or apply the existing plan when --in is not given)")
    parser.add_argument("--cli", default=str(INSTALLED_CLI) if INSTALLED_CLI.is_file() else "yoink-cli",
                        help="yoink-cli command or full path, used for previews and tags (default: the installed one, else yoink-cli)")
    parser.add_argument("--batch-files", type=int, default=300, help="most paths per yoink-cli tag call (default: 300)")
    parser.add_argument("--batch-chars", type=int, default=20000, help="most characters of paths per yoink-cli tag call (default: 20000)")
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    if args.apply and not args.input:
        return 1 if apply_plan(args.out, args.cli, args.batch_files, args.batch_chars) else 0
    if not args.input:
        sys.exit("give --in library.jsonl (make it with: yoink-cli export --links > library.jsonl), or --apply alone to re-apply an existing plan")
    if args.auto_only and args.no_auto:
        sys.exit("--auto-only needs the automatic rules; do not combine it with --no-auto")

    config_path = args.config or default_config_path()
    saved = config_path.is_file()
    config = load_config(config_path)

    def setting(cli_value, section: str, key: str):
        return cli_value if cli_value is not None else config[section][key]

    max_tags = max(1, int(setting(args.max_tags, "tags", "max_tags")))
    include_tagged = bool(setting(args.include_tagged, "tags", "include_tagged"))
    rules = str(config["tags"].get("rules") or "")
    if not rules.strip() and not args.auto_only:
        sys.exit(f"the tagging rules in {config_path} are empty; write them in Yoink's Settings window")
    if args.vocab:
        vocab_text, where = args.vocab.read_text(encoding="utf-8"), str(args.vocab)
    else:
        vocab_text, where = str(config["tags"].get("vocab") or ""), str(config_path)
    vocab, aliases, vocab_hash = parse_vocab(vocab_text, where)

    assets = load_assets(args.input)
    chosen = select(assets, args, include_tagged)
    if not chosen:
        print("nothing to do: no files match (untagged files only unless --include-tagged)")
        return 0

    print(
        f"settings: {config_path} ({'saved in Yoink' if saved else 'built-in defaults, nothing saved yet'})",
        file=sys.stderr, flush=True,
    )

    # ---- automatic rules: no model needed; they run before any model pass
    auto_rules: list[dict] = []
    if not args.no_auto:
        if args.auto_rules:
            auto_where = str(args.auto_rules)
            try:
                auto_text = args.auto_rules.read_text(encoding="utf-8")
            except OSError as error:
                sys.exit(f"cannot read auto rules {args.auto_rules}: {error}")
        else:
            auto_where = str(config_path)
            auto_text = str(config["tags"].get("auto_rules") or "")
        auto_rules = parse_auto_rules(auto_text, auto_where, set(vocab))
    auto_results: dict[str, list[str]] = {
        asset["path"]: auto_tags(asset, auto_rules, max_tags) for asset in chosen
    }

    text_results: dict[str, list[str]] = {}
    vision_results: dict[str, list[str] | None] = {}
    failures: list[tuple[str, str]] = []
    skipped_previews: list[str] = []
    started = time.monotonic()

    if args.auto_only:
        matched = sum(1 for tags in auto_results.values() if tags)
        print(
            f"{len(chosen)} file(s) selected, {len(vocab)} tags in vocabulary, {len(auto_rules)} automatic rule(s), "
            f"{matched} file(s) matched, no model (automatic rules only)",
            file=sys.stderr, flush=True,
        )
    else:
        provider = normalize_provider(setting(args.provider, "ai", "provider"))
        if not provider:
            sys.exit(f"unknown provider '{setting(args.provider, 'ai', 'provider')}'; use ollama or lmstudio (in Yoink's Settings window or with --provider)")
        host = normalize_host(provider, str(setting(args.host, "ai", "host")))
        model = str(setting(args.model, "ai", "model")).strip()
        vision_model = "" if args.no_vision else str(setting(args.vision_model, "ai", "vision_model")).strip()
        concurrency = max(1, int(setting(args.concurrency, "ai", "concurrency")))
        timeout = float(setting(args.timeout, "ai", "timeout"))
        keep_alive = str(setting(args.keep_alive, "ai", "keep_alive"))
        think = bool(setting(args.think, "ai", "think"))
        rules_hash = hashlib.sha1(rules.encode("utf-8")).hexdigest()[:12]

        tagger = Tagger(
            provider, host, model, system_prompt(rules, vocab, aliases, max_tags), vocab,
            max_tags, timeout, think, keep_alive,
        )
        tagger.check("model")
        vision_tagger = None
        if vision_model:
            vision_tagger = Tagger(
                provider, host, vision_model, system_prompt(rules, vocab, aliases, max_tags, vision=True), vocab,
                max_tags, timeout, think, keep_alive,
            )
            vision_tagger.check("vision model", required=True)
        print(
            f"{len(chosen)} file(s) selected, {len(vocab)} tags in vocabulary, model {model}"
            + (f", vision model {vision_model}" if vision_tagger else ", names only")
            + (f", {len(auto_rules)} automatic rules" if auto_rules else "")
            + f" at {PROVIDER_LABEL[provider]} {host}",
            file=sys.stderr, flush=True,
        )

        cache = {} if args.refresh else load_cache(args.cache)
        new_keys: set[str] = set()
        args.cache.parent.mkdir(parents=True, exist_ok=True)

        def remember(model_name: str, key: str, asset: dict, tags: list[str], cache_file) -> None:
            if key in new_keys:
                return
            new_keys.add(key)
            cache[key] = tags
            cache_file.write(
                json.dumps(
                    {"key": key, "model": model_name, "path": asset["path"],
                     "size": asset.get("size"), "modified": asset.get("modified"), "tags": tags},
                    ensure_ascii=False,
                ) + "\n"
            )

        def key_of(model_name: str, asset: dict, vision: bool = False) -> str:
            return cache_key(provider, model_name, vocab_hash, rules_hash, max_tags, think, asset, vision=vision)

        with args.cache.open("a", encoding="utf-8") as cache_file:
            # ---- pass 1: names, folders and linked files
            todo = []
            cached_text = 0
            skipped_full = 0
            for asset in chosen:
                path = asset["path"]
                if len(auto_results.get(path, [])) >= max_tags:
                    # the automatic rules already filled every tag slot; no need to ask a model
                    text_results[path] = []
                    skipped_full += 1
                    continue
                key = key_of(model, asset)
                if key in cache:
                    cached_text += 1
                    text_results[path] = cache[key]
                else:
                    todo.append((asset, asset))
            fetched_text = 0
            asked = [0]

            def text_done(asset: dict, tags: list[str] | None, error: str | None) -> None:
                nonlocal fetched_text
                asked[0] += 1
                if error is not None:
                    failures.append((asset["path"], error))
                    return
                assert tags is not None
                fetched_text += 1
                text_results[asset["path"]] = tags
                remember(model, key_of(model, asset), asset, tags, cache_file)
                if asked[0] % 250 == 0:
                    print(
                        f"  names: {asked[0]}/{len(todo)} asked, {time.monotonic() - started:.0f}s",
                        file=sys.stderr, flush=True,
                    )

            fatal = run_pass(todo, tagger.ask, concurrency, text_done)
            cache_file.flush()
            if fatal:
                print(f"stopped: {fatal}", file=sys.stderr)
                return 2
            print(
                f"names pass: {len(text_results)} file(s), {fetched_text} asked, {cached_text} from cache, "
                f"{len(failures)} failed, {time.monotonic() - started:.0f}s"
                + (f", {skipped_full} skipped (automatic tags filled the limit)" if skipped_full else ""),
                file=sys.stderr, flush=True,
            )

            # ---- pass 2: previews, for files whose names say little or that got no tags
            vision_fetched = vision_cached = 0
            if vision_tagger is not None:
                names_failed = {path for path, _ in failures}
                candidates: list[dict] = []
                for asset in chosen:
                    path = asset["path"]
                    if path in names_failed:
                        # the names pass failed for it, so there is nothing to build on
                        continue
                    if len(auto_results.get(path, [])) >= max_tags:
                        # automatic tags already fill every slot, so vision tags could not be kept
                        continue
                    existing = {t.lower() for t in asset.get("tags") or []}
                    has_tags = bool(existing or text_results.get(path) or auto_results.get(path))
                    if wants_vision(asset, has_tags, args.vision_all):
                        candidates.append(asset)
                if candidates:
                    print(
                        f"vision pass: {len(candidates)} of {len(chosen)} file(s) to look at with {vision_model}",
                        file=sys.stderr, flush=True,
                    )
                    with tempfile.TemporaryDirectory(prefix="yoink-previews-") as thumbs:
                        todo = []
                        for i, asset in enumerate(candidates):
                            key = key_of(vision_model, asset, vision=True)
                            if key in cache:
                                vision_cached += 1
                                vision_results[asset["path"]] = cache[key]
                            else:
                                todo.append((asset, (i, asset)))

                        def vision_done(asset: dict, tags: list[str] | None, error: str | None) -> None:
                            nonlocal vision_fetched
                            path = asset["path"]
                            if error is not None:
                                failures.append((path, f"vision: {error}"))
                                vision_results[path] = None
                                return
                            if tags is None:
                                # no preview to show (Yoink has no thumbnail for this kind of file)
                                skipped_previews.append(path)
                                vision_results[path] = None
                                return
                            vision_fetched += 1
                            vision_results[path] = tags
                            remember(vision_model, key_of(vision_model, asset, True), asset, tags, cache_file)

                        def look(payload: tuple[int, dict]) -> list[str] | None:
                            i, asset = payload
                            png = make_preview(args.cli, asset["path"], os.path.join(thumbs, f"{i}.png"))
                            if png is None:
                                return None
                            return vision_tagger.ask(asset, base64.b64encode(png).decode("ascii"))

                        fatal = run_pass(todo, look, concurrency, vision_done)
                        cache_file.flush()
                    if fatal:
                        print(f"stopped: {fatal}", file=sys.stderr)
                        return 2
                    print(
                        f"vision pass: {len(candidates)} file(s), {vision_fetched} asked, {vision_cached} from cache, "
                        f"{len(skipped_previews)} had no preview, {time.monotonic() - started:.0f}s",
                        file=sys.stderr, flush=True,
                    )

    # ---- the plan: automatic tags first, then vision tags (it looked at the file), then extra tags from the names
    counts: dict[str, int] = {}
    planned = 0
    with args.out.open("w", encoding="utf-8") as plan:
        for asset in chosen:
            path = asset["path"]
            auto = auto_results.get(path, [])
            if path not in text_results and not auto:
                continue  # failed in the names pass and no automatic tags to fall back on
            existing = {t.lower() for t in asset.get("tags") or []}
            combined: list[str] = []
            for tag in auto + (vision_results.get(path) or []) + text_results.get(path, []):
                if tag not in combined:
                    combined.append(tag)
            added = [t for t in combined[:max_tags] if t not in existing]
            if added:
                plan.write(json.dumps({"path": path, "tags": added}, ensure_ascii=False) + "\n")
                planned += 1
                for tag in added:
                    counts[tag] = counts.get(tag, 0) + 1

    elapsed = time.monotonic() - started
    print(f"\nplan written to {args.out}: {planned} file(s) would get tags ({elapsed:.0f}s)")
    if counts:
        print("most common tags:")
        for tag, n in sorted(counts.items(), key=lambda kv: (-kv[1], kv[0]))[:25]:
            print(f"  {tag:<22} {n}")
    if skipped_previews:
        print(
            f"{len(skipped_previews)} file(s) had no preview Yoink could make, so the vision model did not see them",
            file=sys.stderr,
        )
    if failures:
        print(f"{len(failures)} request(s) failed (files keep any automatic tags):", file=sys.stderr)
        for path, error in failures[:10]:
            print(f"  {path}: {error}", file=sys.stderr)
        if len(failures) > 10:
            print(f"  ... and {len(failures) - 10} more", file=sys.stderr)
    if not args.apply:
        print(f"Nothing has been tagged yet. Read {args.out}, then run with --apply.")
        return 1 if failures else 0

    failed = apply_plan(args.out, args.cli, args.batch_files, args.batch_chars)
    return 1 if (failed or failures) else 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Fatal as error:
        sys.exit(f"error: {error}")
    except KeyboardInterrupt:
        print("\ninterrupted; answers so far are in the cache, run the same command again to continue", file=sys.stderr)
        sys.exit(130)

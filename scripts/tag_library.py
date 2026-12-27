#!/usr/bin/env python3
"""Tag a Yoink library with a local LLM through Ollama, in batches.

Nothing is tagged until you pass --apply. By default the script only reads the
library, asks the model for tags from a closed vocabulary, and writes a plan:

    yoink-cli export --links > library.jsonl
    python scripts/tag_library.py --in library.jsonl --sample 300
    python scripts/tag_library.py --in library.jsonl            # whole library, plan only
    python scripts/tag_library.py --in library.jsonl --apply    # then tag through Yoink

Settings come from the Settings window in Yoink, saved in tagging.json in
Yoink's data folder (%LOCALAPPDATA%\\Yoink, or YOINK_DATA when set): the Ollama
address and model, how many requests run at once, the tagging rules and the
tag vocabulary. Command line flags override them for one run.

How it works:
  * Untagged files are read from the JSON Lines file made by `yoink-cli export`.
    Each file is described by its path, folder, type, size and the names of the
    files linked to it. Pictures are never sent for the bulk pass.
  * The model may only answer with tags from the vocabulary (constrained JSON
    output), so it cannot invent new tags or spellings.
  * Every answer is cached in tag_cache.jsonl, keyed by model, vocabulary,
    rules, path, size and modified time. Running again only asks about new or
    changed files.
  * --apply groups the plan by tag and calls `yoink-cli tag TAG PATH...` in
    batches. Yoink must be running with "Let coding agents make changes" on.

Requires Python 3.10+ and Ollama (https://ollama.com) with a model pulled, for
example `ollama pull qwen3:8b`. Only the standard library is used.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import os
import random
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

PROMPT_VERSION = "2"
HERE = Path(__file__).resolve().parent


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


# ---------------------------------------------------------------- settings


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
            "host": "http://127.0.0.1:11434",
            "model": "qwen3:8b",
            "concurrency": 2,
            "timeout": 300,
            "keep_alive": "30m",
            "think": False,
        },
        "tags": {
            "max_tags": 5,
            "include_tagged": False,
            "rules": (HERE / "tag_rules.txt").read_text(encoding="utf-8"),
            "vocab": (HERE / "tag_vocab.txt").read_text(encoding="utf-8"),
        },
    }


def load_config(path: Path) -> dict:
    """the saved settings with the built-in defaults filling any gaps"""
    config = default_config()
    if not path.is_file():
        return config
    try:
        saved = json.loads(path.read_text(encoding="utf-8"))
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
    digest = hashlib.sha1("\n".join(tags).encode("utf-8")).hexdigest()[:12]
    return tags, aliases, digest


# ---------------------------------------------------------------- prompts


def system_prompt(rules: str, vocab: list[str], aliases: dict[str, list[str]], max_tags: int) -> str:
    instructions = rules.strip()
    if "{max_tags}" in instructions:
        instructions = instructions.replace("{max_tags}", str(max_tags))
    else:
        instructions += f"\nPick at most {max_tags} tags."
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
    def __init__(self, host: str, model: str, system: str, vocab: list[str], max_tags: int,
                 timeout: float, think: bool, keep_alive: str):
        self.url = host.rstrip("/") + "/api/chat"
        self.model = model
        self.system = system
        self.allowed = set(vocab)
        self.max_tags = max_tags
        self.timeout = timeout
        self.think = think
        self.keep_alive = keep_alive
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

    def check(self) -> None:
        url = self.url[: -len("/api/chat")] + "/api/tags"
        try:
            with urllib.request.urlopen(url, timeout=10) as reply:
                names = [m.get("name", "") for m in json.load(reply).get("models", [])]
        except (urllib.error.URLError, OSError) as error:
            raise Fatal(
                f"cannot reach Ollama at {url}: {error}. Is Ollama running (`ollama serve`)? "
                "The address and model are in Yoink's Settings window."
            ) from error
        if self.model not in names and f"{self.model}:latest" not in names:
            print(
                f"note: '{self.model}' is not in Ollama's list ({', '.join(names[:6]) or 'empty'}); "
                f"if the next step fails, run: ollama pull {self.model}",
                file=sys.stderr,
            )

    def ask(self, asset: dict) -> list[str]:
        body = {
            "model": self.model,
            "messages": [
                {"role": "system", "content": self.system},
                {"role": "user", "content": profile(asset)},
            ],
            "stream": False,
            "format": self.schema,
            "options": {"temperature": 0, "num_ctx": 2048, "num_predict": 128},
            "keep_alive": self.keep_alive,
            "think": self.think,
        }
        data = json.dumps(body).encode("utf-8")
        last: Exception | None = None
        for attempt in range(3):
            request = urllib.request.Request(
                self.url, data=data, headers={"Content-Type": "application/json"}
            )
            try:
                with urllib.request.urlopen(request, timeout=self.timeout) as reply:
                    answer = json.load(reply)
                content = (answer.get("message") or {}).get("content", "")
                return self.parse(content)
            except urllib.error.HTTPError as error:
                detail = error.read().decode("utf-8", "replace")[:300]
                if error.code == 404:
                    raise Fatal(f"Ollama refused the request: {detail}") from error
                last = RuntimeError(f"HTTP {error.code}: {detail}")
            except (urllib.error.URLError, TimeoutError, OSError, ValueError) as error:
                last = error
            time.sleep(1.5 * (attempt + 1))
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


# ---------------------------------------------------------------- cache and plan


def cache_key(model: str, vocab_hash: str, rules_hash: str, max_tags: int, think: bool, asset: dict) -> str:
    parts = (
        PROMPT_VERSION, model, vocab_hash, rules_hash, str(max_tags), str(think),
        asset["path"], str(asset.get("size", "")), str(asset.get("modified", "")),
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
    with path.open(encoding="utf-8") as handle:
        for line in handle:
            try:
                record = json.loads(line)
                cache[record["key"]] = list(record["tags"])
            except (ValueError, KeyError, TypeError):
                continue
    return cache


def load_assets(path: Path) -> list[dict]:
    assets = []
    with path.open(encoding="utf-8") as handle:
        for number, line in enumerate(handle, 1):
            line = line.strip()
            if not line:
                continue
            try:
                asset = json.loads(line)
            except ValueError as error:
                sys.exit(f"{path}:{number}: not JSON ({error}). Make the file with: yoink-cli export > library.jsonl")
            if "path" not in asset:
                sys.exit(f"{path}:{number}: line has no path; is this a yoink-cli export?")
            assets.append(asset)
    return assets


def select(assets: list[dict], args: argparse.Namespace, include_tagged: bool) -> list[dict]:
    kinds = [k.strip().lower() for k in args.kind.split(",") if k.strip()] if args.kind else []
    chosen = []
    for asset in assets:
        if not include_tagged and asset.get("tags"):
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

        def flush() -> None:
            nonlocal batch, chars, ok, failed
            if not batch:
                return
            try:
                done = subprocess.run(
                    [cli, "tag", tag, *batch], capture_output=True, text=True, encoding="utf-8", errors="replace"
                )
            except FileNotFoundError:
                sys.exit(f"cannot run '{cli}'. Put yoink-cli on PATH or pass --cli with its full path")
            if done.returncode == 0:
                ok += len(batch)
            else:
                failed += len(batch)
                message = (done.stderr or done.stdout).strip().splitlines()
                print(f"  '{tag}': {message[-1] if message else 'yoink-cli failed'}", file=sys.stderr)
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
        description="Tag a Yoink library with a local LLM through Ollama, in batches. "
        "Connection, rules and vocabulary come from Yoink's Settings window (tagging.json); "
        "flags below override them for one run.",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "examples:\n"
            "  yoink-cli export --links > library.jsonl\n"
            "  python scripts/tag_library.py --in library.jsonl --sample 300\n"
            "  python scripts/tag_library.py --in library.jsonl --apply\n"
            "  python scripts/tag_library.py --apply            # re-apply an edited plan\n"
        ),
    )
    parser.add_argument("--in", dest="input", type=Path, help="JSON Lines file from `yoink-cli export --links`")
    parser.add_argument("--out", type=Path, default=Path("tag_plan.jsonl"), help="plan file to write (default: tag_plan.jsonl)")
    parser.add_argument("--cache", type=Path, default=Path("tag_cache.jsonl"), help="answer cache (default: tag_cache.jsonl)")
    parser.add_argument("--config", type=Path, default=None,
                        help="settings file (default: tagging.json in Yoink's data folder, edited in Yoink's Settings window)")
    parser.add_argument("--model", default=None, help="Ollama model; overrides the settings")
    parser.add_argument("--host", default=None, help="Ollama address; overrides the settings")
    parser.add_argument("--vocab", type=Path, default=None, help="read the vocabulary from this file instead of the settings")
    parser.add_argument("--max-tags", type=int, default=None, help="most tags per file; overrides the settings")
    parser.add_argument("--concurrency", type=int, default=None, help="requests in flight; overrides the settings")
    parser.add_argument("--timeout", type=float, default=None, help="seconds to wait for one answer; overrides the settings")
    parser.add_argument("--keep-alive", default=None, help="how long Ollama keeps the model loaded; overrides the settings")
    parser.add_argument("--think", action=argparse.BooleanOptionalAction, default=None,
                        help="let thinking models reason first (--think / --no-think); overrides the settings")
    parser.add_argument("--include-tagged", action=argparse.BooleanOptionalAction, default=None,
                        help="also look at files that already have tags, adding only new ones (--include-tagged / --no-include-tagged)")
    parser.add_argument("--kind", help="only these kinds, comma separated: model,texture,work,engine,...")
    parser.add_argument("--limit", type=int, help="only the first N files after filtering")
    parser.add_argument("--sample", type=int, help="random sample of N files after filtering (for a trial run)")
    parser.add_argument("--seed", type=int, default=1, help="random seed for --sample (default: 1)")
    parser.add_argument("--refresh", action="store_true", help="ignore cached answers and ask again")
    parser.add_argument("--apply", action="store_true", help="tag through yoink-cli after writing the plan (or apply the existing plan when --in is not given)")
    parser.add_argument("--cli", default="yoink-cli", help="yoink-cli command or full path (default: yoink-cli)")
    parser.add_argument("--batch-files", type=int, default=300, help="most paths per yoink-cli tag call (default: 300)")
    parser.add_argument("--batch-chars", type=int, default=20000, help="most characters of paths per yoink-cli tag call (default: 20000)")
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    if args.apply and not args.input:
        return 1 if apply_plan(args.out, args.cli, args.batch_files, args.batch_chars) else 0
    if not args.input:
        sys.exit("give --in library.jsonl (make it with: yoink-cli export --links > library.jsonl), or --apply alone to re-apply an existing plan")

    config_path = args.config or default_config_path()
    saved = config_path.is_file()
    config = load_config(config_path)

    def setting(cli_value, section: str, key: str):
        return cli_value if cli_value is not None else config[section][key]

    host = str(setting(args.host, "ai", "host")).strip().rstrip("/")
    model = str(setting(args.model, "ai", "model")).strip()
    concurrency = max(1, int(setting(args.concurrency, "ai", "concurrency")))
    timeout = float(setting(args.timeout, "ai", "timeout"))
    keep_alive = str(setting(args.keep_alive, "ai", "keep_alive"))
    think = bool(setting(args.think, "ai", "think"))
    max_tags = max(1, int(setting(args.max_tags, "tags", "max_tags")))
    include_tagged = bool(setting(args.include_tagged, "tags", "include_tagged"))
    rules = str(config["tags"].get("rules") or "")
    if not rules.strip():
        sys.exit(f"the tagging rules in {config_path} are empty; write them in Yoink's Settings window")
    if args.vocab:
        vocab_text, where = args.vocab.read_text(encoding="utf-8"), str(args.vocab)
    else:
        vocab_text, where = str(config["tags"].get("vocab") or ""), str(config_path)
    vocab, aliases, vocab_hash = parse_vocab(vocab_text, where)
    rules_hash = hashlib.sha1(rules.encode("utf-8")).hexdigest()[:12]

    assets = load_assets(args.input)
    chosen = select(assets, args, include_tagged)
    if not chosen:
        print("nothing to do: no files match (untagged files only unless --include-tagged)")
        return 0

    tagger = Tagger(
        host, model, system_prompt(rules, vocab, aliases, max_tags), vocab,
        max_tags, timeout, think, keep_alive,
    )
    print(
        f"settings: {config_path} ({'saved in Yoink' if saved else 'built-in defaults, nothing saved yet'})",
        file=sys.stderr, flush=True,
    )
    tagger.check()
    cache = {} if args.refresh else load_cache(args.cache)
    new_keys: set[str] = set()
    cached = 0
    fetched = 0
    failures: list[tuple[str, str]] = []
    counts: dict[str, int] = {}
    planned = 0
    started = time.monotonic()
    last_report = started
    done_count = 0

    def record(asset: dict, tags: list[str]) -> None:
        nonlocal planned, done_count, last_report
        existing = {t.lower() for t in asset.get("tags") or []}
        added = [t for t in tags if t not in existing]
        if added:
            plan.write(json.dumps({"path": asset["path"], "tags": added}, ensure_ascii=False) + "\n")
            planned += 1
            for tag in added:
                counts[tag] = counts.get(tag, 0) + 1
        done_count += 1
        now = time.monotonic()
        if now - last_report >= 5 or done_count == len(chosen):
            last_report = now
            print(
                f"  {done_count}/{len(chosen)} files, {fetched} asked, {cached} from cache, "
                f"{len(failures)} failed, {now - started:.0f}s",
                file=sys.stderr, flush=True,
            )

    def key_of(asset: dict) -> str:
        return cache_key(model, vocab_hash, rules_hash, max_tags, think, asset)

    def task(asset: dict, key: str) -> tuple[dict, str, list[str] | None, str | None]:
        try:
            return asset, key, tagger.ask(asset), None
        except Fatal as error:
            return asset, key, None, f"fatal: {error}"
        except Exception as error:  # noqa: BLE001 - one bad file must not stop the batch
            return asset, key, None, str(error)

    print(
        f"{len(chosen)} file(s) selected, {len(vocab)} tags in vocabulary, model {model} at {host}",
        file=sys.stderr, flush=True,
    )
    pending: dict[concurrent.futures.Future, tuple[dict, str]] = {}
    queue = iter(chosen)
    exhausted = False
    fatal: str | None = None
    args.cache.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("w", encoding="utf-8") as plan, args.cache.open("a", encoding="utf-8") as cache_file:
        with concurrent.futures.ThreadPoolExecutor(max_workers=concurrency) as pool:
            while True:
                while not exhausted and not fatal and len(pending) < concurrency * 3:
                    try:
                        asset = next(queue)
                    except StopIteration:
                        exhausted = True
                        break
                    key = key_of(asset)
                    if key in cache:
                        cached += 1
                        record(asset, cache[key])
                        continue
                    pending[pool.submit(task, asset, key)] = (asset, key)
                if fatal or not pending:
                    break
                finished, _ = concurrent.futures.wait(pending, return_when=concurrent.futures.FIRST_COMPLETED)
                for future in finished:
                    pending.pop(future)
                    asset, key, tags, error = future.result()
                    if error is not None:
                        if error.startswith("fatal: "):
                            fatal = error[len("fatal: "):]
                            continue
                        failures.append((asset["path"], error))
                        done_count += 1
                        continue
                    assert tags is not None
                    fetched += 1
                    record(asset, tags)
                    if key not in new_keys:
                        cache[key] = tags
                        new_keys.add(key)
                        cache_file.write(
                            json.dumps(
                                {"key": key, "model": model, "path": asset["path"],
                                 "size": asset.get("size"), "modified": asset.get("modified"), "tags": tags},
                                ensure_ascii=False,
                            ) + "\n"
                        )
                cache_file.flush()
        plan.flush()
    if fatal:
        print(f"stopped: {fatal}", file=sys.stderr)
        return 2

    elapsed = time.monotonic() - started
    print(f"\nplan written to {args.out}: {planned} file(s) would get tags ({fetched} new answers, {cached} from cache, {elapsed:.0f}s)")
    if counts:
        print("most common tags:")
        for tag, n in sorted(counts.items(), key=lambda kv: (-kv[1], kv[0]))[:25]:
            print(f"  {tag:<22} {n}")
    if failures:
        print(f"{len(failures)} file(s) failed and were skipped:", file=sys.stderr)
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

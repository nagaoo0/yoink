//! yoink-cli: the asset browser from a terminal, and later from coding agents

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use yoink::format::grouped;
use yoink::tools::{self, SearchRequest, Snapshot};

#[path = "yoink_cli/mcp.rs"]
mod mcp;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let Some(command) = args.first() else {
        return Err(usage());
    };
    if command == "help" || command == "--help" || command == "-h" {
        println!("{}", usage());
        return Ok(());
    }
    let rest = &args[1..];
    let json = rest.iter().any(|a| a == "--json");
    match command.as_str() {
        "search" => search(rest, json),
        "show" => show(rest, json),
        "preview" => preview(rest, json),
        "lists" => lists(rest, json),
        "export" => export(rest, json),
        "copy" => copy(rest, json),
        "send" => send(rest, json),
        "stage" => stage(rest, json),
        "tag" => tag(rest, true, json),
        "untag" => tag(rest, false, json),
        "collect" => collect(rest, json),
        "link" => link(rest, true, json),
        "unlink" => link(rest, false, json),
        "move" => move_files(rest, json),
        "undo" => undo(rest, json),
        "queue-delete" => queue_delete(rest, json),
        "download" => download(rest, json),
        "duplicates" => duplicates(rest, json),
        "mcp" => mcp::serve(yoink::indexer::data_dir()),
        other => Err(format!("unknown command '{other}'. {}", usage())),
    }
}

fn usage() -> String {
    "usage: yoink-cli <command> [options]\n\
     \n\
     commands:\n\
       search [words] [--type KIND] [--ext EXT] [--folder PATH] [--tag NAME]\n\
                      [--collection NAME] [--limit N] [--offset N] [--sort BY] [--desc] [--code]\n\
                      [--thumbs FOLDER]\n\
       show PATH\n\
       preview PATH --out FILE.png\n\
       lists\n\
       export [--links] [--folder PATH]\n\
       copy PATH... --to FOLDER\n\
       send PATH... [--to blender|unreal|houdini|maya|painter]\n\
       stage PATH... --to blender|unreal [--material]\n\
       tag NAME PATH...\n\
       untag NAME PATH...\n\
       collect NAME PATH... [--remove]\n\
       link PATH_A PATH_B\n\
       unlink PATH_A PATH_B\n\
       move FROM TO [FROM TO...] [--code CODE]\n\
       undo [--id N]   (without --id it only says which move is last)\n\
       queue-delete PATH... --reason TEXT [--remove]\n\
       download PATH...\n\
       duplicates [--min-size BYTES] [--limit N]\n\
       mcp\n\
     \n\
     tag, untag, collect, link, unlink, move and undo need the app running with\n\
     'Let coding agents make changes' turned on in its About panel.\n\
     move without --code is always a trial run: it changes nothing and prints a code.\n\
     \n\
     export writes one JSON object per line for every file on disk, tags included;\n\
     add --links to also read the files each one is linked to (slower)\n\
     \n\
     add --json to any command for output a script can read"
        .into()
}

fn usage_error(command: &str, message: &str) -> String {
    format!("{message}. Try 'yoink-cli help' for {command} options")
}

struct Flags {
    words: Vec<String>,
    values: HashMap<String, Vec<String>>,
    switches: HashSet<String>,
}

impl Flags {
    fn parse(
        args: &[String],
        value_flags: &[&str],
        switch_flags: &[&str],
        command: &str,
    ) -> Result<Flags, String> {
        let mut words = Vec::new();
        let mut values: HashMap<String, Vec<String>> = Default::default();
        let mut switches: HashSet<String> = Default::default();
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if arg == "--json" {
                i += 1;
                continue;
            }
            if let Some(name) = arg.strip_prefix("--") {
                if switch_flags.contains(&name) {
                    switches.insert(name.to_owned());
                } else if value_flags.contains(&name) {
                    let Some(value) = args.get(i + 1) else {
                        return Err(usage_error(command, &format!("--{name} needs a value")));
                    };
                    values
                        .entry(name.to_owned())
                        .or_default()
                        .push(value.clone());
                    i += 1;
                } else {
                    return Err(usage_error(command, &format!("unknown option --{name}")));
                }
            } else {
                words.push(arg.clone());
            }
            i += 1;
        }
        Ok(Flags {
            words,
            values,
            switches,
        })
    }

    fn one(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .and_then(|v| v.last())
            .map(String::as_str)
    }

    fn all(&self, name: &str) -> Vec<&str> {
        self.values
            .get(name)
            .map_or(Vec::new(), |v| v.iter().map(String::as_str).collect())
    }

    fn has(&self, name: &str) -> bool {
        self.switches.contains(name)
    }
}

fn number(flags: &Flags, name: &str, default: usize, command: &str) -> Result<usize, String> {
    match flags.one(name) {
        None => Ok(default),
        Some(text) => text
            .parse()
            .map_err(|_| usage_error(command, &format!("--{name} must be a number, got '{text}'"))),
    }
}

fn search(args: &[String], json_out: bool) -> Result<(), String> {
    let flags = Flags::parse(
        args,
        &[
            "type",
            "ext",
            "folder",
            "tag",
            "collection",
            "limit",
            "offset",
            "sort",
            "thumbs",
        ],
        &["desc", "code"],
        "search",
    )?;
    let request = SearchRequest {
        text: flags.words.join(" "),
        kinds: flags.all("type").into_iter().map(str::to_owned).collect(),
        extensions: flags.all("ext").into_iter().map(str::to_owned).collect(),
        folder: flags.one("folder").map(str::to_owned),
        tags: flags.all("tag").into_iter().map(str::to_owned).collect(),
        collection: flags.one("collection").map(str::to_owned),
        limit: number(&flags, "limit", 50, "search")?,
        offset: number(&flags, "offset", 0, "search")?,
        sort: flags.one("sort").map(str::to_owned),
        descending: flags.has("desc"),
        show_code: flags.has("code"),
    };
    let data_dir = yoink::indexer::data_dir();
    let snapshot = Snapshot::load_only(&data_dir, &request.wanted_extensions())?;
    let mut result = tools::search(&snapshot, &request).map_err(|e| usage_error("search", &e))?;
    if let Some(folder) = flags.one("thumbs") {
        tools::save_thumbs(&mut result, &data_dir, Path::new(folder))?;
    }
    if json_out {
        println!("{}", serde_json::to_string_pretty(&result).unwrap());
        return Ok(());
    }
    for file in &result.files {
        println!("{}", file.path);
    }
    let range = if result.total == 0 {
        "nothing found".to_owned()
    } else {
        format!("showing {} of {}", result.files.len(), result.total)
    };
    println!("{range}");
    if !result.counts.is_empty() {
        let counts: Vec<String> = result
            .counts
            .iter()
            .map(|(kind, n)| format!("{n} {}", kind.to_lowercase()))
            .collect();
        println!("types: {}", counts.join(", "));
    }
    if let Some(name) = &result.collection {
        println!("collection: {name}");
    }
    Ok(())
}

fn show(args: &[String], json_out: bool) -> Result<(), String> {
    let flags = Flags::parse(args, &[], &[], "show")?;
    let Some(wanted) = flags.words.first() else {
        return Err(usage_error("show", "show needs a file path"));
    };
    if flags.words.len() > 1 {
        return Err(usage_error(
            "show",
            "show takes one file path; quote paths with spaces",
        ));
    }
    let snapshot = Snapshot::load()?;
    let info = tools::show(&snapshot, wanted)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&info).unwrap());
        return Ok(());
    }
    println!("{}", info.path);
    println!("kind: {}", info.kind);
    println!(
        "size: {} ({})",
        info.size_label,
        grouped(info.size as usize)
    );
    println!("modified: {}", info.modified_label);
    if !info.exists {
        println!("state: missing on disk");
    }
    println!(
        "tags: {}",
        if info.tags.is_empty() {
            "(none)".into()
        } else {
            info.tags.join(", ")
        }
    );
    println!(
        "collections: {}",
        if info.collections.is_empty() {
            "(none)".into()
        } else {
            info.collections.join(", ")
        }
    );
    if !info.licence.is_empty() {
        println!("licence: {}", info.licence);
    }
    if !info.source.is_empty() {
        println!("source: {}", info.source);
    }
    if !info.licence.is_empty() || info.sell != "unknown" {
        println!("sell work made with it: {}", info.sell);
    }
    if !info.sent_to.is_empty() {
        println!("sent to: {}", info.sent_to.join(", "));
    }
    if info.linked.is_empty() {
        println!("linked files: (none)");
    } else {
        println!("linked files:");
        for link in &info.linked {
            println!("  {} [{}]", link.path, link.how);
        }
    }
    if info.missing.is_empty() {
        println!("missing textures or files: (none)");
    } else {
        println!("missing textures or files:");
        for path in &info.missing {
            println!("  {path}");
        }
    }
    Ok(())
}

fn preview(args: &[String], json_out: bool) -> Result<(), String> {
    let flags = Flags::parse(args, &["out"], &[], "preview")?;
    let Some(wanted) = flags.words.first() else {
        return Err(usage_error("preview", "preview needs a file path"));
    };
    if flags.words.len() > 1 {
        return Err(usage_error(
            "preview",
            "preview takes one file path; quote paths with spaces",
        ));
    }
    let out = flags
        .one("out")
        .ok_or_else(|| usage_error("preview", "--out <file.png> is needed to save the preview"))?;
    let snapshot = Snapshot::load()?;
    let made = tools::preview(&snapshot, wanted)?;
    let out_path = Path::new(out);
    if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    fs::write(out_path, &made.png)
        .map_err(|e| format!("cannot write {}: {e}", out_path.display()))?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "path": made.path,
                "image": out_path.display().to_string(),
                "width": made.width,
                "height": made.height,
            }))
            .unwrap()
        );
    } else {
        println!(
            "wrote {} ({}x{})",
            out_path.display(),
            made.width,
            made.height
        );
    }
    Ok(())
}

fn copy(args: &[String], json_out: bool) -> Result<(), String> {
    let flags = Flags::parse(args, &["to"], &[], "copy")?;
    let Some(to) = flags.one("to") else {
        return Err(usage_error("copy", "--to FOLDER is needed"));
    };
    if flags.words.is_empty() {
        return Err(usage_error("copy", "copy needs at least one file path"));
    }
    let snapshot = Snapshot::load()?;
    let message = tools::copy_assets(&snapshot, &flags.words, to)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "files": flags.words,
                "to": to,
                "message": message,
            }))
            .unwrap()
        );
    } else {
        println!("{message}");
    }
    Ok(())
}

fn send(args: &[String], json_out: bool) -> Result<(), String> {
    let flags = Flags::parse(args, &["to"], &[], "send")?;
    if flags.words.is_empty() {
        return Err(usage_error("send", "send needs at least one file path"));
    }
    let to = flags.one("to").unwrap_or("blender");
    let message = tools::send_assets(&flags.words, to)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "files": flags.words,
                "to": to,
                "message": message,
            }))
            .unwrap()
        );
    } else {
        println!("{message}");
    }
    Ok(())
}

fn stage(args: &[String], json_out: bool) -> Result<(), String> {
    let flags = Flags::parse(args, &["to"], &["material"], "stage")?;
    if flags.words.is_empty() {
        return Err(usage_error("stage", "stage needs at least one file path"));
    }
    let Some(to) = flags.one("to") else {
        return Err(usage_error("stage", "--to blender or unreal is needed"));
    };
    let snapshot = flags.has("material").then(Snapshot::load).transpose()?;
    let staged = tools::stage(&flags.words, to, snapshot.as_ref())?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&staged).unwrap());
    } else {
        println!("{}\n{}", staged.script.display(), staged.job.display());
    }
    Ok(())
}

fn done(json_out: bool, result: Result<(), String>, message: &str) -> Result<(), String> {
    result?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({"ok": true, "message": message}))
                .unwrap()
        );
    } else {
        println!("{message}");
    }
    Ok(())
}

fn tag(args: &[String], on: bool, json_out: bool) -> Result<(), String> {
    let command = if on { "tag" } else { "untag" };
    let flags = Flags::parse(args, &[], &[], command)?;
    if flags.words.len() < 2 {
        return Err(usage_error(
            command,
            &format!("{command} needs a tag name and at least one file path"),
        ));
    }
    let (name, files) = (&flags.words[0], &flags.words[1..]);
    let snapshot = Snapshot::load()?;
    let result = tools::tag(&yoink::indexer::data_dir(), &snapshot, name, files, on);
    let verb = if on { "Tagged" } else { "Untagged" };
    done(
        json_out,
        result,
        &format!("{verb} {} file(s) with '{name}'", files.len()),
    )
}

fn collect(args: &[String], json_out: bool) -> Result<(), String> {
    let flags = Flags::parse(args, &[], &["remove"], "collect")?;
    if flags.words.len() < 2 {
        return Err(usage_error(
            "collect",
            "collect needs a collection name and at least one file path",
        ));
    }
    let (name, files) = (&flags.words[0], &flags.words[1..]);
    let snapshot = Snapshot::load()?;
    let (add, remove): (&[String], &[String]) = if flags.has("remove") {
        (&[], files)
    } else {
        (files, &[])
    };
    let result = tools::collect(&yoink::indexer::data_dir(), &snapshot, name, add, remove);
    let message = if flags.has("remove") {
        format!("Removed {} file(s) from collection '{name}'", files.len())
    } else {
        format!("Added {} file(s) to collection '{name}'", files.len())
    };
    done(json_out, result, &message)
}

fn link(args: &[String], on: bool, json_out: bool) -> Result<(), String> {
    let command = if on { "link" } else { "unlink" };
    let flags = Flags::parse(args, &[], &[], command)?;
    if flags.words.len() != 2 {
        return Err(usage_error(
            command,
            &format!("{command} needs two file paths"),
        ));
    }
    let snapshot = Snapshot::load()?;
    let result = tools::link(
        &yoink::indexer::data_dir(),
        &snapshot,
        &flags.words[0],
        &flags.words[1],
        on,
    );
    let verb = if on { "Linked" } else { "Unlinked" };
    done(json_out, result, &format!("{verb} the two files"))
}

fn move_files(args: &[String], json_out: bool) -> Result<(), String> {
    let flags = Flags::parse(args, &["code"], &[], "move")?;
    if flags.words.is_empty() || flags.words.len() % 2 != 0 {
        return Err(usage_error(
            "move",
            "move needs pairs of paths: FROM TO [FROM TO...]",
        ));
    }
    let moves: Vec<(String, String)> = flags
        .words
        .chunks(2)
        .map(|pair| (pair[0].clone(), pair[1].clone()))
        .collect();
    let code = flags.one("code").map(str::to_owned);
    let answer = tools::move_files(&yoink::indexer::data_dir(), moves, code)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&answer).unwrap());
        return Ok(());
    }
    if answer["dry_run"].as_bool() == Some(true) {
        println!(
            "Trial run: {} file(s) would move. Nothing has changed. Code: {}",
            answer["moving"], answer["code"]
        );
        if let Some(entries) = answer["entries"].as_array() {
            for entry in entries {
                println!(
                    "  {} -> {}",
                    entry["from"].as_str().unwrap_or(""),
                    entry["to"].as_str().unwrap_or("")
                );
            }
        }
        for key in ["problems", "clashes", "lost_textures"] {
            if let Some(items) = answer[key].as_array()
                && !items.is_empty()
            {
                println!("{key}:");
                for item in items {
                    println!("  {}", item.as_str().unwrap_or(""));
                }
            }
        }
        if answer["ready"].as_bool() == Some(true) {
            println!(
                "If this layout is right, run the same command with --code {}.",
                answer["code"]
            );
        } else {
            println!("Fix the problems above, then run the trial again.");
        }
    } else {
        println!(
            "Moved {} file(s). Undo number {}.",
            answer["moved"], answer["undo_id"]
        );
    }
    Ok(())
}

fn duplicates(args: &[String], json_out: bool) -> Result<(), String> {
    let flags = Flags::parse(args, &["min-size", "limit"], &[], "duplicates")?;
    let min_size = match flags.one("min-size") {
        None => 1u64,
        Some(text) => text.parse::<u64>().map_err(|_| {
            usage_error(
                "duplicates",
                &format!("--min-size must be a number, got '{text}'"),
            )
        })?,
    };
    let limit = number(&flags, "limit", 50, "duplicates")?;
    let snapshot = Snapshot::load()?;
    let found = tools::duplicates(&snapshot, min_size, limit);
    if json_out {
        println!("{}", serde_json::to_string_pretty(&found).unwrap());
        return Ok(());
    }
    println!(
        "{} groups of same-size files, {} could be saved",
        found.groups,
        yoink::format::size_label(found.wasted)
    );
    for group in &found.items {
        println!(
            "{} each ({} wasted)",
            yoink::format::size_label(group.size),
            yoink::format::size_label(group.wasted)
        );
        for path in &group.files {
            println!("  {path}");
        }
    }
    Ok(())
}

fn download(args: &[String], json_out: bool) -> Result<(), String> {
    let flags = Flags::parse(args, &[], &[], "download")?;
    if flags.words.is_empty() {
        return Err(usage_error(
            "download",
            "download needs at least one Git LFS file path",
        ));
    }
    let done = tools::download_lfs(&yoink::indexer::data_dir(), &flags.words)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({"downloaded": done})).unwrap()
        );
    } else {
        for path in done {
            println!("downloaded {path}");
        }
    }
    Ok(())
}

fn queue_delete(args: &[String], json_out: bool) -> Result<(), String> {
    let flags = Flags::parse(args, &["reason"], &["remove"], "queue-delete")?;
    if flags.words.is_empty() {
        return Err(usage_error(
            "queue-delete",
            "queue-delete needs at least one path",
        ));
    }
    let answer = tools::queue_delete(
        &yoink::indexer::data_dir(),
        flags.words.clone(),
        flags.one("reason").map(str::to_owned),
        flags.has("remove"),
    )?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&answer).unwrap());
        return Ok(());
    }
    if flags.has("remove") {
        println!(
            "Took {} item(s) out of the deletion queue.",
            answer["removed"]
        );
    } else {
        println!(
            "Queued {} item(s) for deletion. Open Yoink to review and delete or keep them.",
            answer["queued"]
        );
    }
    Ok(())
}

fn undo(args: &[String], json_out: bool) -> Result<(), String> {
    let flags = Flags::parse(args, &["id"], &[], "undo")?;
    let id =
        match flags.one("id") {
            None => None,
            Some(text) => Some(text.parse::<i64>().map_err(|_| {
                usage_error("undo", &format!("--id must be a number, got '{text}'"))
            })?),
        };
    let answer = tools::undo(&yoink::indexer::data_dir(), id)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&answer).unwrap());
        return Ok(());
    }
    println!(
        "Undid move {}: {} item(s) put back.",
        answer["undo_id"], answer["restored"]
    );
    for path in answer["skipped"].as_array().into_iter().flatten() {
        println!(
            "Left alone, another item is there now: {}",
            path.as_str().unwrap_or("")
        );
    }
    Ok(())
}

fn export(args: &[String], json_out: bool) -> Result<(), String> {
    let flags = Flags::parse(args, &["folder"], &["links"], "export")?;
    let snapshot = Snapshot::load()?;
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    let summary = tools::export(&snapshot, flags.has("links"), flags.one("folder"), &mut out)?;
    drop(out);
    if !json_out {
        eprintln!(
            "exported {} file(s), {} with tags",
            grouped(summary.files),
            grouped(summary.tagged)
        );
    }
    Ok(())
}

fn lists(args: &[String], json_out: bool) -> Result<(), String> {
    let _flags = Flags::parse(args, &[], &[], "lists")?;
    let snapshot = Snapshot::load()?;
    let info = tools::lists(&snapshot);
    if json_out {
        println!("{}", serde_json::to_string_pretty(&info).unwrap());
        return Ok(());
    }
    println!("Library folders ({} files):", grouped(info.file_count));
    if info.roots.is_empty() {
        println!("  (none)");
    }
    for root in &info.roots {
        let count = info
            .folders
            .iter()
            .find(|f| &f.path == root)
            .map_or(0, |f| f.files);
        println!("  {} ({} files)", root, grouped(count as usize));
        for dir in info
            .folders
            .iter()
            .filter(|d| &d.path != root && d.path.starts_with(&format!("{root}\\")))
        {
            let depth = dir.path[root.len() + 1..].matches('\\').count();
            println!(
                "{}  {} ({} files)",
                "  ".repeat(depth + 1),
                dir.path,
                grouped(dir.files as usize)
            );
        }
    }
    println!(
        "Favourites: {}",
        if info.favourites.is_empty() {
            "(none)".to_owned()
        } else {
            info.favourites.join(", ")
        }
    );
    println!("Collections:");
    if info.collections.is_empty() {
        println!("  (none)");
    }
    for c in &info.collections {
        println!("  {} ({} files, id {})", c.name, c.file_count, c.id);
    }
    println!("Tags:");
    if info.tags.is_empty() {
        println!("  (none)");
    }
    for t in &info.tags {
        println!("  {} ({} files)", t.name, t.file_count);
    }
    Ok(())
}

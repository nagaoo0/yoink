//! yoink-cli and its MCP server, on a library of their own

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use image::{Rgba, RgbaImage};
use serde_json::{Value, json};
use yoink::library::File;
use yoink::store::{Changes, Store};
use yoink::thumbs::cache::{Cache, Row};

const CLI: &str = env!("CARGO_BIN_EXE_yoink-cli");

struct Fixture {
    base: PathBuf,
    data: PathBuf,
    library: PathBuf,
    rock: String,
    barrel: String,
    wood: String,
}

impl Fixture {
    fn new(test: &str) -> Fixture {
        let base: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("cli-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let library = base.join("library");
        let data = base.join("data");
        let props = library.join("Props");
        let textures = props.join("textures");
        fs::create_dir_all(&textures).unwrap();
        fs::create_dir_all(library.join("Notes")).unwrap();
        fs::create_dir_all(&data).unwrap();
        RgbaImage::from_pixel(40, 20, Rgba([200, 30, 30, 255]))
            .save(props.join("rock.png"))
            .unwrap();
        RgbaImage::from_pixel(16, 16, Rgba([120, 80, 40, 255]))
            .save(textures.join("wood.png"))
            .unwrap();
        fs::write(props.join("barrel.obj"), "mtllib barrel.mtl\nv 0 0 0\n").unwrap();
        fs::write(
            props.join("barrel.mtl"),
            "newmtl wood\nmap_Kd textures/wood.png\n",
        )
        .unwrap();
        fs::write(library.join("Notes/readme.txt"), "hello").unwrap();

        let text = |p: &Path| p.to_string_lossy().into_owned();
        let rock = text(&props.join("rock.png"));
        let barrel = text(&props.join("barrel.obj"));
        let wood = text(&textures.join("wood.png"));
        let root = text(&library);
        let mut files = Vec::new();
        let mut dirs = vec![library.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    let size = fs::metadata(&path).unwrap().len();
                    files.push(std::sync::Arc::new(File::new(text(&path), size, 1)));
                }
            }
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let mut store = Store::open(&data).unwrap();
        store
            .apply(&Changes {
                roots: Some(vec![root.clone()]),
                put: files,
                remove: Vec::new(),
            })
            .unwrap();
        store.tag("stone", &[rock.clone(), wood.clone()]).unwrap();
        store
            .create_collection(1, "Rocks", &BTreeSet::from([rock.clone()]), None)
            .unwrap();
        store.set_link(&rock, &barrel, true).unwrap();
        Fixture {
            base,
            data,
            library,
            rock,
            barrel,
            wood,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(CLI)
            .args(args)
            .env("YOINK_DATA", &self.data)
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "command failed: {}\n{}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
fn search_filters_and_matches_the_library() {
    let fixture = Fixture::new("search");
    let found = fixture.json(&["search", "rock", "--json"]);
    assert_eq!(found["total"], 1);
    assert_eq!(found["files"][0]["path"], fixture.rock.as_str());
    assert_eq!(found["counts"]["Texture"], 1);

    let textures = fixture.json(&["search", "--type", "texture", "--json"]);
    let names: Vec<&str> = textures["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["rock.png", "wood.png"]);

    // the plugins name every type they can open
    let some = ["search", "--ext", "PNG", "--ext", ".obj", "--json"];
    let all = fixture.json(&["search", "--json"]);
    let wanted = |f: &&Value| {
        let name = f["name"].as_str().unwrap();
        name.ends_with(".png") || name.ends_with(".obj")
    };
    let picked: Vec<&Value> = all["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(wanted)
        .collect();
    assert!(!picked.is_empty() && picked.len() < all["files"].as_array().unwrap().len());
    assert_eq!(fixture.json(&some)["files"], json!(picked));

    let tagged = fixture.json(&["search", "--tag", "stone", "--json"]);
    assert_eq!(tagged["total"], 2);
    let collected = fixture.json(&["search", "--collection", "Rocks", "--json"]);
    assert_eq!(collected["total"], 1);
    assert_eq!(collected["files"][0]["path"], fixture.rock.as_str());

    let paged = fixture.json(&[
        "search", "--type", "texture", "--limit", "1", "--offset", "1", "--json",
    ]);
    assert_eq!(paged["total"], 2);
    assert_eq!(paged["files"].as_array().unwrap().len(), 1);
    assert_eq!(paged["files"][0]["name"], "wood.png");

    let unknown = fixture.run(&["search", "--tag", "nope"]);
    assert!(!unknown.status.success());
    let stderr = String::from_utf8_lossy(&unknown.stderr);
    assert!(
        stderr.contains("no tag named 'nope'") && stderr.contains("stone"),
        "{stderr}"
    );

    // a deleted file is no longer offered
    fs::remove_file(&fixture.rock).unwrap();
    let after = fixture.json(&["search", "rock", "--json"]);
    assert_eq!(after["files"].as_array().unwrap().len(), 0);
}

#[test]
fn search_finds_synonyms_and_typos() {
    let fixture = Fixture::new("fuzzy");
    // the default vocabulary has rock = rocks, boulder, boulders, and wood = timber...
    let synonym = fixture.json(&["search", "boulder", "--json"]);
    assert_eq!(synonym["total"], 1);
    assert_eq!(synonym["files"][0]["path"], fixture.rock.as_str());
    let timber = fixture.json(&["search", "timber", "--json"]);
    assert_eq!(timber["total"], 1);
    assert_eq!(timber["files"][0]["path"], fixture.wood.as_str());
    // a typo still finds rock.png
    let typo = fixture.json(&["search", "rokc", "--json"]);
    assert_eq!(typo["total"], 1);
    assert_eq!(typo["files"][0]["path"], fixture.rock.as_str());
}

#[test]
fn search_uses_the_saved_vocabulary_aliases() {
    let fixture = Fixture::new("vocab");
    fs::write(
        fixture.data.join("tagging.json"),
        r#"{"tags":{"vocab":"rock = pebble\n"}}"#,
    )
    .unwrap();
    let found = fixture.json(&["search", "pebble", "--json"]);
    assert_eq!(found["total"], 1);
    assert_eq!(found["files"][0]["path"], fixture.rock.as_str());
}

#[test]
fn show_names_lists_and_preview() {
    let fixture = Fixture::new("show");
    let info = fixture.json(&["show", &fixture.barrel, "--json"]);
    assert_eq!(info["kind"], "Model");
    assert_eq!(info["exists"], true);
    assert_eq!(info["collections"].as_array().unwrap().len(), 0);
    let linked: Vec<&str> = info["linked"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["path"].as_str().unwrap())
        .collect();
    assert!(linked.contains(&fixture.wood.as_str()), "{linked:?}");
    assert!(linked.contains(&fixture.rock.as_str()), "{linked:?}");

    let rock = fixture.json(&["show", &fixture.rock, "--json"]);
    assert_eq!(rock["tags"], json!(["stone"]));
    assert_eq!(rock["collections"], json!(["Rocks"]));

    let lists = fixture.json(&["lists", "--json"]);
    assert_eq!(
        lists["roots"][0],
        fixture.library.to_string_lossy().as_ref()
    );
    assert_eq!(lists["tags"][0]["name"], "stone");
    assert_eq!(lists["collections"][0]["name"], "Rocks");
    assert_eq!(lists["collections"][0]["file_count"], 1);
    assert_eq!(lists["tags"][0]["file_count"], 2);
    assert!(lists["tags"][0]["files"].is_null());
    assert!(lists["file_count"].as_u64().unwrap() >= 5);

    let out = fixture.base.join("preview.png");
    let made = fixture.json(&[
        "preview",
        &fixture.rock,
        "--out",
        out.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(made["width"], 40);
    assert_eq!(made["height"], 20);
    let bytes = fs::read(&out).unwrap();
    assert_eq!(&bytes[..4], b"\x89PNG");

    let missing = fixture.run(&["show", r"D:\no\such\file.png"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("not in the Yoink index"));
}

fn json_lines(output: &Output) -> Vec<Value> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn export_streams_every_asset_as_json_lines() {
    let fixture = Fixture::new("export");
    let output = fixture.run(&["export"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lines = json_lines(&output);
    assert_eq!(lines.len(), 5);
    let paths: Vec<&str> = lines
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    let mut sorted = paths.clone();
    sorted.sort();
    assert_eq!(paths, sorted);

    let rock = lines
        .iter()
        .find(|entry| entry["path"] == fixture.rock.as_str())
        .unwrap();
    assert_eq!(rock["name"], "rock.png");
    assert_eq!(rock["kind"], "Texture");
    assert_eq!(rock["extension"], "png");
    assert_eq!(rock["tags"], json!(["stone"]));
    assert_eq!(rock["root"], fixture.library.to_string_lossy().as_ref());
    assert_eq!(rock["relative"], "Props\\rock.png");
    assert_eq!(
        rock["folder"],
        fixture.library.join("Props").to_string_lossy().as_ref()
    );
    assert!(rock.get("linked").is_none());
    assert!(rock.get("missing").is_none());

    let barrel = lines
        .iter()
        .find(|entry| entry["path"] == fixture.barrel.as_str())
        .unwrap();
    assert_eq!(barrel["tags"], json!([]));
    // the summary goes to stderr, never into the stream
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("exported 5 file(s), 2 with tags"),
        "{stderr}"
    );

    // --links adds stored, name and hand links, and missing references
    let output = fixture.run(&["export", "--links", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let linked = json_lines(&output);
    let barrel = linked
        .iter()
        .find(|entry| entry["path"] == fixture.barrel.as_str())
        .unwrap();
    let found: Vec<(&str, &str)> = barrel["linked"]
        .as_array()
        .unwrap()
        .iter()
        .map(|link| {
            (
                link["path"].as_str().unwrap(),
                link["how"].as_str().unwrap(),
            )
        })
        .collect();
    assert!(
        found.contains(&(fixture.rock.as_str(), "hand")),
        "{found:?}"
    );
    assert!(
        found.contains(&(fixture.wood.as_str(), "stored")),
        "{found:?}"
    );
    assert_eq!(barrel["missing"], json!([]));
    let rock = linked
        .iter()
        .find(|entry| entry["path"] == fixture.rock.as_str())
        .unwrap();
    let found: Vec<(&str, &str)> = rock["linked"]
        .as_array()
        .unwrap()
        .iter()
        .map(|link| {
            (
                link["path"].as_str().unwrap(),
                link["how"].as_str().unwrap(),
            )
        })
        .collect();
    assert!(
        found.contains(&(fixture.barrel.as_str(), "hand")),
        "{found:?}"
    );

    // --folder keeps only the files below it, in any spelling of the path
    let props = fixture.library.join("Props");
    let output = fixture.run(&[
        "export",
        "--folder",
        &format!("{}/", props.to_string_lossy().replace('\\', "/")),
        "--json",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let names: Vec<String> = json_lines(&output)
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["barrel.mtl", "barrel.obj", "rock.png", "wood.png"]);
    let output = fixture.run(&[
        "export",
        "--folder",
        &props.to_string_lossy().replace("Props", "props"),
    ]);
    assert!(output.status.success());
    assert_eq!(json_lines(&output).len(), 4);

    // a deleted file is no longer exported
    fs::remove_file(&fixture.rock).unwrap();
    let after = fixture.run(&["export"]);
    assert!(after.status.success());
    assert_eq!(json_lines(&after).len(), 4);
}

#[test]
fn copy_brings_textures_and_never_replaces() {
    let fixture = Fixture::new("copy");
    let out = fixture.base.join("Import");
    let copied = fixture.json(&[
        "copy",
        &fixture.barrel,
        "--to",
        out.to_str().unwrap(),
        "--json",
    ]);
    assert!(copied["message"].as_str().unwrap().contains("copied"));
    assert!(out.join("barrel.obj").is_file());
    assert!(out.join("barrel.mtl").is_file());
    assert!(out.join("textures/wood.png").is_file());
    assert_eq!(
        fs::read(out.join("textures/wood.png")).unwrap().len(),
        fs::metadata(&fixture.wood).unwrap().len() as usize
    );

    fs::write(out.join("barrel.obj"), "keep me").unwrap();
    let again = fixture.json(&[
        "copy",
        &fixture.barrel,
        "--to",
        out.to_str().unwrap(),
        "--json",
    ]);
    let message = again["message"].as_str().unwrap();
    assert!(message.contains("already there"), "{message}");
    assert_eq!(
        fs::read_to_string(out.join("barrel.obj")).unwrap(),
        "keep me"
    );

    let inside = fixture.base.join("library").join("Props");
    let refused = fixture.run(&["copy", &fixture.barrel, "--to", inside.to_str().unwrap()]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("library"));
}

#[test]
fn mcp_server_lists_and_searches_over_stdio() {
    let fixture = Fixture::new("mcp");
    let mut child = Command::new(CLI)
        .arg("mcp")
        .env("YOINK_DATA", &fixture.data)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut send = |message: Value| {
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    };
    let mut receive = || -> Value {
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    // the older handshake an older client uses
    send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}
    }));
    let init = receive();
    assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
    send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}));
    let tools = receive();
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for wanted in ["search", "show", "preview", "lists", "copy", "send"] {
        assert!(names.contains(&wanted), "{names:?}");
    }

    send(json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {"name": "search", "arguments": {"query": "rock", "type": "texture"}}
    }));
    let found = receive();
    let body: Value =
        serde_json::from_str(found["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["files"][0]["path"], fixture.rock.as_str());

    send(json!({
        "jsonrpc": "2.0", "id": 4, "method": "tools/call",
        "params": {"name": "preview", "arguments": {"path": fixture.rock}}
    }));
    let picture = receive();
    let content = picture["result"]["content"].as_array().unwrap();
    assert_eq!(content[0]["type"], "text");
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/png");
    assert!(!content[1]["data"].as_str().unwrap().is_empty());

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn search_saves_the_ready_thumbnails() {
    let fixture = Fixture::new("thumbs");
    let folder = fixture.base.join("thumbs");
    let search = || {
        let to = folder.to_str().unwrap();
        fixture.json(&["search", "rock", "--thumbs", to, "--json"])["files"][0].clone()
    };
    // none yet: no picture is made, and no database appears
    let found = search();
    assert!(found.get("thumb").is_none());
    assert!(!fixture.data.join("thumbs.db").exists());

    let file = File::new(
        fixture.rock.clone(),
        found["size"].as_u64().unwrap(),
        found["modified"].as_i64().unwrap(),
    );
    let cache = Cache::open(&fixture.data).unwrap();
    cache.put(&file, &Row::Failed("damaged".into())).unwrap();
    assert!(search().get("thumb").is_none());

    cache.put(&file, &Row::Picture(b"a jpeg".into())).unwrap();
    let thumb = search()["thumb"].as_str().unwrap().to_owned();
    assert!(thumb.ends_with(".jpg"));
    assert_eq!(fs::read(&thumb).unwrap(), b"a jpeg");
    // not written again
    fs::write(&thumb, "kept").unwrap();
    assert_eq!(search()["thumb"], thumb.as_str());
    assert_eq!(fs::read(&thumb).unwrap(), b"kept");
}

/// reads the job of a stage and removes what it made
fn take_job(staged: &Value) -> Value {
    let job = fs::read(staged["job"].as_str().unwrap()).unwrap();
    for folder in ["folder", "copies"] {
        fs::remove_dir_all(staged[folder].as_str().unwrap()).unwrap();
    }
    serde_json::from_slice(&job).unwrap()
}

#[test]
fn stage_makes_copies_and_a_job_and_runs_nothing() {
    let fixture = Fixture::new("stage");
    let mtl = fixture.library.join("Props/barrel.mtl");
    let before = [fs::read(&fixture.barrel).unwrap(), fs::read(&mtl).unwrap()];
    let staged = fixture.json(&["stage", &fixture.barrel, "--to", "blender", "--json"]);
    let keys: Vec<&str> = staged
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["copies", "folder", "job", "notes", "report", "script"]
    );
    assert!(staged["report"].is_null());
    assert!(Path::new(staged["script"].as_str().unwrap()).is_file());
    let copies = Path::new(staged["copies"].as_str().unwrap());
    let copy = copies.join("0").join("barrel.obj");
    assert_eq!(fs::read(&copy).unwrap(), before[0]);
    assert!(copies.join("0/textures/wood.png").is_file());
    let job = take_job(&staged);
    assert_eq!(job["files"][0][0], copy.to_string_lossy().as_ref());
    assert_eq!(
        [fs::read(&fixture.barrel).unwrap(), fs::read(&mtl).unwrap()],
        before
    );

    let staged = fixture.json(&["stage", &fixture.barrel, "--to", "unreal", "--json"]);
    let report = Path::new(staged["folder"].as_str().unwrap()).join("report.json");
    assert_eq!(staged["report"], report.to_string_lossy().as_ref());
    let job = take_job(&staged);
    assert_eq!(job["report"], report.to_string_lossy().as_ref());
    assert_eq!(job["files"].as_array().unwrap().len(), 1);

    let readme = fixture.library.join("Notes/readme.txt");
    for to in ["blender", "unreal"] {
        let refused = fixture.run(&["stage", readme.to_str().unwrap(), "--to", to]);
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("cannot import any"));
    }
}

#[test]
fn stage_sends_the_materials_of_a_texture_set() {
    let fixture = Fixture::new("material");
    let put: Vec<_> = ["brick_basecolor.png", "brick_roughness.png"]
        .iter()
        .map(|name| {
            let path = fixture.library.join("Props").join(name);
            RgbaImage::new(8, 8).save(&path).unwrap();
            let size = fs::metadata(&path).unwrap().len();
            let path = path.to_string_lossy().into_owned();
            std::sync::Arc::new(File::new(path, size, 1))
        })
        .collect();
    let brick = put[0].path.clone();
    Store::open(&fixture.data)
        .unwrap()
        .apply(&Changes {
            roots: None,
            put,
            remove: Vec::new(),
        })
        .unwrap();
    let args = ["stage", &brick, "--to", "blender", "--material", "--json"];
    let job = take_job(&fixture.json(&args));
    assert_eq!(job["files"], json!([]));
    assert_eq!(job["materials"][0]["maps"].as_array().unwrap().len(), 2);

    let args = ["stage", &fixture.rock, "--to", "blender", "--material"];
    let refused = fixture.run(&args);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("no texture set found"));
}

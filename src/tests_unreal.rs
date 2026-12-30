use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use image::{ImageFormat, Rgba, RgbaImage};

use crate::indexer::{Indexer, Update};
use crate::library::{File, Kind, Library};
use crate::store::Store;
use crate::unreal::*;

/// a small hand made package
struct Writer(Vec<u8>);

impl Writer {
    fn i32(&mut self, v: i32) {
        self.0.extend(v.to_le_bytes());
    }
    fn ints(&mut self, v: &[i32]) {
        v.iter().for_each(|&v| self.i32(v));
    }
    fn zeros(&mut self, n: usize) {
        self.0.resize(self.0.len() + n, 0);
    }
    fn string(&mut self, s: &str) {
        if s.is_ascii() {
            self.i32(s.len() as i32 + 1);
            self.0.extend(s.bytes());
            self.0.push(0);
        } else {
            let wide: Vec<u16> = s.encode_utf16().chain([0]).collect();
            self.i32(-(wide.len() as i32));
            wide.iter().for_each(|c| self.0.extend(c.to_le_bytes()));
        }
    }
    fn here(&self) -> i32 {
        self.0.len() as i32
    }
    fn patch(&mut self, at: usize, v: i32) {
        self.0[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
}

const NAMES: [&str; 6] = [
    "Package",
    "/Game/Mats/M_Stone",
    "Texture2D",
    "T_Stone",
    "/Script/Engine",
    "/Game/Far/Soft",
];

fn package(ue4: i32, ue5: i32, picture: &[u8]) -> Vec<u8> {
    package_naming(NAMES, ue4, ue5, picture)
}

fn package_naming(names_used: [&str; 6], ue4: i32, ue5: i32, picture: &[u8]) -> Vec<u8> {
    let mut w = Writer(Vec::new());
    w.0.extend(0x9E2A_83C1u32.to_le_bytes());
    w.i32(if ue5 > 0 { -9 } else { -7 });
    w.ints(&[864, ue4]);
    if ue5 > 0 {
        w.i32(ue5);
    }
    w.i32(0); // licensee
    let mut header_size = 0;
    if ue5 >= 1016 {
        w.zeros(20);
        header_size = w.0.len();
        w.i32(0);
    }
    w.i32(1); // one custom version
    w.zeros(20);
    if ue5 < 1016 {
        header_size = w.0.len();
        w.i32(0);
    }
    w.string("None");
    w.i32(0); // flags
    let names = w.0.len();
    w.ints(&[0, 0]);
    if ue5 >= 1008 {
        w.ints(&[0, 0]);
    }
    if ue4 >= 516 {
        w.string("");
    }
    if ue4 >= 459 {
        w.ints(&[0, 0]);
    }
    let exports = w.0.len();
    w.ints(&[0, 0]);
    let imports = w.0.len();
    w.ints(&[0, 0]);
    if ue5 >= 1015 {
        w.ints(&[0, 0, 0, 0]);
    }
    if ue5 >= 1014 {
        w.i32(0);
    }
    w.i32(0); // depends
    let soft = w.0.len();
    if ue4 >= 384 {
        w.ints(&[0, 0]);
    }
    if ue4 >= 510 {
        w.i32(0);
    }
    let thumbnails = w.0.len();
    w.i32(0);
    if ue5 >= 1018 {
        w.ints(&[0, 0]);
    }
    if ue5 < 1016 {
        w.zeros(16);
    }
    if ue4 >= 518 {
        w.zeros(if ue4 < 520 { 32 } else { 16 });
    }
    w.ints(&[1, 1, 6]); // generations
    if ue4 >= 336 {
        w.0.extend([5, 0, 3, 0, 0, 0]);
        w.i32(1);
        w.string("++UE5");
    } else {
        w.i32(0);
    }
    if ue4 >= 444 {
        w.zeros(10);
        w.string("");
    }
    w.ints(&[0, 0, 0, 0]); // compression, chunks, source, more packages
    let registry = w.0.len();
    w.zeros(12);
    if ue4 >= 224 {
        w.i32(0);
    }

    let at = w.here();
    w.patch(names, names_used.len() as i32);
    w.patch(names + 4, at);
    for name in names_used {
        w.string(name);
        if ue4 >= 504 {
            w.i32(0);
        }
    }

    let at = w.here();
    w.patch(imports, 2);
    w.patch(imports + 4, at);
    // the class, then the package of a dependency
    for name in [2, 1] {
        w.ints(&[4, 0, 0, 0, 0, name, 0]);
        if ue4 >= 520 {
            w.ints(&[4, 0]);
        }
        if ue5 >= 1003 {
            w.i32(0);
        }
    }

    let at = w.here();
    w.patch(exports, 1);
    w.patch(exports + 4, at);
    w.ints(&[-1, 0]);
    if ue4 >= 508 {
        w.i32(0);
    }
    w.ints(&[0, 3, 0, 1]); // outer, name, flags
    w.zeros(if ue4 >= 511 { 16 } else { 8 });
    w.zeros(12);
    if ue5 < 1005 {
        w.zeros(16);
    }
    if ue5 >= 1006 {
        w.i32(0);
    }
    w.i32(0);
    if ue4 >= 365 {
        w.i32(0);
    }
    if ue4 >= 485 {
        w.i32(1);
    }
    if ue5 >= 1003 {
        w.i32(0);
    }
    if ue4 >= 507 {
        w.zeros(20);
    }
    if ue5 >= 1010 {
        w.zeros(16);
    }

    if ue4 >= 384 {
        let at = w.here();
        w.patch(soft, 1);
        w.patch(soft + 4, at);
        if ue4 >= 514 {
            w.ints(&[5, 0]);
        } else {
            // old packages name the object too
            w.string(if ue4 < 484 {
                "/Game/Far/Soft.Soft"
            } else {
                names_used[5]
            });
        }
    }

    let data = w.here();
    w.ints(&[4, -4, picture.len() as i32]);
    w.0.extend(picture);
    let at = w.here();
    w.patch(thumbnails, at);
    w.i32(1);
    w.string("Texture2D");
    w.string("T_Stone");
    w.i32(data);

    let at = w.here();
    w.patch(registry, at);
    if ue4 >= 521 {
        w.zeros(8);
    }
    w.i32(1);
    w.string("T_Stone");
    w.string("/Script/Engine.Texture2D");
    w.i32(2);
    w.string("Dimensions");
    w.string("2x2");
    w.string("Note");
    w.string("péché");

    let end = w.here();
    w.patch(header_size, end);
    w.zeros(64); // object data, never needed
    w.0.extend(0x9E2A_83C1u32.to_le_bytes());
    w.0
}

fn png() -> Vec<u8> {
    // red and blue swapped, the way unreal writes them
    let image = RgbaImage::from_pixel(4, 4, Rgba([10, 20, 200, 0]));
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, ImageFormat::Png).unwrap();
    out.into_inner()
}

const VERSIONS: [(i32, i32); 12] = [
    (214, 0),
    (383, 0),
    (459, 0),
    (504, 0),
    (516, 0),
    (518, 0),
    (522, 0),
    (522, 1004),
    (522, 1009),
    (522, 1012),
    (522, 1016),
    (522, 1018),
];

fn try_both(data: &[u8]) {
    let _ = read_from(&mut Cursor::new(data), "T_Stone");
    let _ = thumbnail_from(&mut Cursor::new(data), "T_Stone");
}

#[test]
fn reads_every_layout() {
    for (ue4, ue5) in VERSIONS {
        for picture in [png(), [200, 20, 10, 0].repeat(16)] {
            let raw = picture.len() == 64;
            let data = package(ue4, ue5, &picture);
            let p = read_from(&mut Cursor::new(&data), "T_Stone")
                .unwrap_or_else(|e| panic!("{ue4} {ue5}: {e}"));
            assert_eq!(
                (p.class.as_str(), p.asset.as_str()),
                ("Texture2D", "T_Stone")
            );
            assert_eq!(p.engine.as_deref(), (ue4 >= 336).then_some("5.3"));
            assert_eq!(p.depends, ["/Game/Mats/M_Stone"]);
            assert_eq!(p.soft.len(), usize::from(ue4 >= 384), "{ue4} {ue5}");
            assert!(p.soft.iter().all(|s| s == "/Game/Far/Soft"));
            assert_eq!(p.tags[1].1, "péché");
            assert_eq!(facts(&p.tags), [("Size", "2x2".to_string())]);
            let image = thumbnail_from(&mut Cursor::new(&data), "T_Stone")
                .unwrap()
                .unwrap();
            // raw bytes are bgra in the file, so swapping gives the same answer
            let want = if raw { [10, 20, 200] } else { [200, 20, 10] };
            assert_eq!(image.get_pixel(1, 1).0[..3], want);
            assert_eq!(image.get_pixel(1, 1).0[3], 255);
        }
    }
}

#[test]
fn refuses_with_a_reason() {
    let good = package(522, 1009, &png());
    let why = |data: &[u8]| read_from(&mut Cursor::new(data), "x").unwrap_err();
    let patched = |at: usize, v: i32| {
        let mut data = good.clone();
        data[at..at + 4].copy_from_slice(&v.to_le_bytes());
        why(&data)
    };
    assert_eq!(why(b""), "truncated package");
    assert!(why(&[7; 100]).starts_with("not an Unreal package"));
    assert_eq!(why(&good[..good.len() - 200]), "truncated package");
    assert_eq!(patched(0, 0xC183_2A9Eu32 as i32), "big endian package");
    assert_eq!(patched(4, -20), "unknown package format");
    assert_eq!(patched(12, 900), "package version too new");
    assert_eq!(patched(16, 1040), "package version too new");
    let mut cooked = good.clone();
    cooked[12..24].fill(0);
    assert_eq!(why(&cooked), "cooked package without version numbers");
}

#[test]
fn survives_damage() {
    let start = Instant::now();
    for (ue4, ue5) in VERSIONS {
        let good = package(ue4, ue5, &png());
        for len in 0..good.len() {
            try_both(&good[..len]);
        }
        for at in 0..good.len() {
            for v in [0, 1, 0x7f, 0x80, 0xff] {
                let mut data = good.clone();
                data[at] = v;
                try_both(&data);
            }
            // huge and negative numbers anywhere
            for v in [i32::MAX, i32::MIN, -1, 0x0100_0000] {
                let mut data = good.clone();
                let end = (at + 4).min(data.len());
                data[at..end].copy_from_slice(&v.to_le_bytes()[..end - at]);
                try_both(&data);
            }
        }
    }
    assert!(start.elapsed() < Duration::from_secs(600));
}

/// copies of real packages put in `samples`, skipped when there are none
#[test]
#[ignore = "needs real packages in samples"]
fn survives_damaged_real_files() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/samples");
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize
    };
    let (mut tried, mut worst) = (0, Duration::ZERO);
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let good = std::fs::read(entry.path()).unwrap();
        let stem = entry
            .path()
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let header = read_from(&mut Cursor::new(&good), &stem).map(|_| ());
        assert_eq!(header, Ok(()), "{stem}");
        let mut run = |data: &[u8]| {
            let start = Instant::now();
            let _ = read_from(&mut Cursor::new(data), &stem);
            let _ = thumbnail_from(&mut Cursor::new(data), &stem);
            worst = worst.max(start.elapsed());
            tried += 1;
        };
        // every length of the first part, then steps, growing with the size
        let mut len = 0;
        while len < good.len() {
            run(&good[..len]);
            len += if len < 4096 { 1 } else { 997 };
        }
        for round in 0..4000 {
            let mut data = good.clone();
            // half of the rounds aim at the summary and the tables after it
            let span = if round % 2 == 0 { 8192 } else { data.len() };
            for _ in 0..1 + round % 8 {
                let at = random() % span.min(data.len());
                data[at] ^= random() as u8;
            }
            run(&data);
        }
    }
    println!("{tried} damaged copies, worst {worst:?}");
    assert!(worst < Duration::from_secs(2));
}

#[test]
fn names_and_kinds() {
    for (raw, plain) in [
        ("StaticMesh", "Static Mesh"),
        ("SoundWave", "Sound"),
        ("MaterialInstanceConstant", "Material Instance"),
        ("World", "Level"),
        ("PCGGraph", "PCG Graph"),
        (
            "FoliageType_InstancedStaticMesh",
            "Foliage Type Instanced Static Mesh",
        ),
        ("BlendSpace1D", "Blend Space1D"),
    ] {
        assert_eq!(class_name(raw), plain);
    }
    assert_eq!(kind("Texture2D"), Kind::Texture);
    assert_eq!(kind("SkeletalMesh"), Kind::Model);
    assert_eq!(kind("Blueprint"), Kind::Engine);
}

#[test]
fn finds_dependencies() {
    let mut paths = [
        r"D:\a\Pack\Content\Mats\M_Stone.uasset",
        r"D:\a\Pack\Content\Maps\Demo.umap",
        r"D:\a\Other\Content\Mats\M_Stone.uasset",
        r"D:\a\loose\Mats\M_Wood.uasset",
        r"D:\a\loose2\Mats\M_Wood.uasset",
        r"D:\a\loose2\Meshes\SM.uasset",
        r"D:\a\Proj\Plugins\Rope\Content\Fx\M_Rope.uasset",
    ];
    paths.sort_unstable();
    let files = paths.map(|p| Arc::new(File::new(p.into(), 1, 1)));
    let from = r"D:\a\Pack\Content\Maps\Demo.umap";
    let find = |package, from| resolve(package, from, &files).map(|f| f.path.as_str());
    let stone = Some(r"D:\a\Pack\Content\Mats\M_Stone.uasset");
    assert_eq!(find("/Game/Mats/M_Stone", from), stone);
    assert_eq!(find("/Game/mats/m_stone", from), stone);
    // a pack with a content folder never borrows from another one
    assert_eq!(find("/Game/Mats/M_Wood", from), None);
    assert_eq!(
        find("/Game/Art/Mats/M_Wood", r"D:\a\loose2\Meshes\SM.uasset"),
        Some(r"D:\a\loose2\Mats\M_Wood.uasset")
    );
    assert_eq!(
        find("/Rope/Fx/M_Rope", from),
        Some(r"D:\a\Proj\Plugins\Rope\Content\Fx\M_Rope.uasset")
    );
    assert_eq!(find("/Rope/M_Rope", from), None);
    assert_eq!(find("/Script/Engine", from), None);
}

#[test]
fn a_tiny_picture_counts_as_none() {
    let mut data = package(522, 1009, &png());
    let sides = [4i32, -4].map(i32::to_le_bytes).concat();
    let at = data.windows(8).position(|w| w == sides).unwrap();
    data[at..at + 8].copy_from_slice(&[2i32, -2].map(i32::to_le_bytes).concat());
    let none = thumbnail_from(&mut Cursor::new(&data), "T_Stone").unwrap();
    assert!(none.is_none());
}

#[test]
fn the_index_reads_classes_and_keeps_them() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/unit-test")
        .join(format!("{}-classes", std::process::id()));
    let assets = dir.join("assets");
    std::fs::create_dir_all(&assets).unwrap();
    std::fs::write(assets.join("T_Stone.uasset"), package(522, 1009, &png())).unwrap();
    std::fs::write(assets.join("broken.uasset"), "not a package").unwrap();
    let data = dir.join("data");

    let (tx, rx) = mpsc::channel();
    let indexer = Indexer::start(data.clone(), move |u| drop(tx.send(u)));
    indexer.add_folder(assets);
    let kinds = |l: &Library| -> Vec<(Option<String>, Kind)> {
        l.files.iter().map(|f| (f.class.clone(), f.kind)).collect()
    };
    let want = [
        (Some("Texture2D".to_owned()), Kind::Texture),
        (Some(String::new()), Kind::Engine),
    ];
    // sorted by path, so capitals come first
    loop {
        match rx.recv_timeout(Duration::from_secs(20)).unwrap() {
            Update::Library(l) if kinds(&l) == want => break,
            _ => {}
        }
    }
    drop(indexer);
    let (_, files) = Store::open(&data).unwrap().load().unwrap();
    let mut kept: Vec<_> = files
        .iter()
        .map(|f| (&f.path, f.class.clone(), f.kind))
        .collect();
    kept.sort_by(|a, b| a.0.cmp(b.0));
    let kept: Vec<_> = kept.into_iter().map(|(_, c, k)| (c, k)).collect();
    assert_eq!(kept, want);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_pack_without_a_content_folder_is_not_split() {
    let root = std::env::temp_dir().join(format!("yoink-pack-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = ["Pack\\Mats\\M_Stone.uasset", "Pack\\Meshes\\SM.uasset"]
        .map(|p| format!("{}\\{p}", root.display()));
    for path in &paths {
        std::fs::create_dir_all(Path::new(path).parent().unwrap()).unwrap();
    }
    std::fs::write(&paths[0], "x").unwrap();
    // needs /Game/Mats/M_Stone
    std::fs::write(&paths[1], package(522, 1009, &png())).unwrap();
    let files = paths.iter().map(|p| Arc::new(File::new(p.clone(), 1, 1)));
    let root = root.display().to_string();
    let library = Library::new(vec![root.clone()], files.collect());
    let plan = |from: &[&str]| {
        let moves: Vec<_> = from
            .iter()
            .map(|f| (format!("{root}\\{f}"), format!("{root}\\Sorted\\{f}")))
            .collect();
        crate::moves::plan(&library, &moves)
    };
    for alone in ["Pack\\Meshes", "Pack\\Mats"] {
        let problems = plan(&[alone]).problems.join("; ");
        assert!(problems.contains("move them together"), "{problems}");
        assert!(problems.contains("SM.uasset") && problems.contains("M_Stone.uasset"));
    }
    assert!(plan(&["Pack\\Meshes", "Pack\\Mats"]).ready);
    assert!(plan(&["Pack"]).ready);
    // both move, but no longer to the same place
    let apart = [("Meshes", "A"), ("Mats", "B")].map(|(from, to)| {
        (
            format!("{root}\\Pack\\{from}"),
            format!("{root}\\{to}\\{from}"),
        )
    });
    let problems = crate::moves::plan(&library, &apart).problems.join("; ");
    assert!(problems.contains("folder that holds both"), "{problems}");
    assert!(problems.contains("SM.uasset") && problems.contains("M_Stone.uasset"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn stage_takes_packages_and_what_they_need() {
    let root = std::env::temp_dir().join(format!("yoink-stage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let put = |path: &str, needs: &str, soft: &str| {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut names = NAMES;
        (names[1], names[5]) = (needs, soft);
        std::fs::write(&file, package_naming(names, 522, 1009, &[])).unwrap();
        file
    };
    let none = "/Script/Engine";
    // no Content folder: found by what it needs
    let mesh = put("Pack\\Meshes\\SM.uasset", "/Game/Mats/M", "/Game/../Out");
    put("Pack\\Mats\\M.uasset", "/Game/Tex/T", "/Game/Meshes/SM");
    put("Pack\\Tex\\T.uasset", "/Game/Tex/Gone", none);
    put("Out.uasset", none, none);
    let alone = put("Proj\\content\\A\\B.uasset", none, none);
    let loose = put("loose\\L.uasset", "/Game/Old/N", none);
    put("loose\\N.uasset", none, none);
    let broken = root.join("broken.uasset");
    std::fs::write(&broken, "not a package").unwrap();
    // half a download: the header reads fine
    let cut = put("cut.uasset", none, none);
    let whole = std::fs::read(&cut).unwrap();
    std::fs::write(&cut, &whole[..whole.len() - 4]).unwrap();
    let picked = vec![mesh, alone, loose, broken.clone(), cut];

    let job = |files: Vec<std::path::PathBuf>| -> (serde_json::Value, Vec<String>) {
        let staged = crate::export::stage(&files.into(), true).unwrap();
        let job = serde_json::from_slice(&std::fs::read(&staged.job).unwrap()).unwrap();
        std::fs::remove_dir_all(&staged.folder).unwrap();
        std::fs::remove_dir_all(&staged.copies).unwrap();
        (job, staged.notes)
    };
    let (all, notes) = job(picked);
    assert!(notes.is_empty(), "{notes:?}");
    let mesh = &all["packages"][0];
    assert_eq!(mesh["name"], "/Game/Meshes/SM");
    assert_eq!(mesh["engine"], "5.3");
    let needs: Vec<_> = mesh["needs"].as_array().unwrap().iter().collect();
    let names: Vec<_> = needs.iter().map(|n| &n["name"]).collect();
    assert_eq!(names, ["/Game/Mats/M", "/Game/Tex/T"]);
    let found = root.join("Pack\\Tex\\T.uasset");
    assert_eq!(needs[1]["file"], found.to_str().unwrap());
    let missing = serde_json::json!(["/Game/../Out", "/Game/Tex/Gone"]);
    assert_eq!(mesh["missing"], missing);
    assert_eq!(all["packages"][1]["name"], "/Game/A/B");
    assert_eq!(all["packages"][2]["name"], "/Game/Yoink/L");
    assert_eq!(all["packages"][2]["needs"][0]["name"], "/Game/Old/N");
    assert_eq!(all["refused"][0][0], "broken.uasset");
    assert!(all["refused"][0][1].as_str().unwrap().contains("package"));
    assert!(all["refused"][1][1].as_str().unwrap().contains("damaged"));

    // a job even when every pick is refused, to say why
    let (only, _) = job(vec![broken]);
    assert_eq!(only["refused"].as_array().unwrap().len(), 1);
    assert_eq!(only["files"], serde_json::json!([]));
    std::fs::remove_dir_all(root).unwrap();
}

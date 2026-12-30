//! Houdini, Maya and Substance Painter. Every export starts a new window of the program,
//! which runs a script of ours from a temp folder. nothing is installed into the program

use std::ffi::OsString;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Map, Value, json};

use super::{
    CREATE_NO_WINDOW, Preset, Stage, as_text, extension, files_text, name_of, preset, temp_folder,
};

const HOUDINI_SCRIPT: &str = include_str!("export_houdini.py");
const MAYA_SCRIPT: &str = include_str!("export_maya.py");
const PAINTER_SCRIPT: &str = include_str!("export_painter.py");

// without paths, so none of them is ever read as mel or python
const MAYA_START: &str = r#"python("import os; exec(compile(open(os.environ['YOINK_SCRIPT'], encoding='utf-8').read(), 'yoink', 'exec'))")"#;

const HOUDINI_TYPES: &[&str] = &[
    "obj", "stl", "ply", "bgeo", "geo", "abc", "fbx", "gltf", "glb", "usd", "usda", "usdc", "usdz",
    "png", "jpg", "jpeg", "tga", "bmp", "tif", "tiff", "exr", "hdr",
];
const MAYA_TYPES: &[&str] = &[
    "ma", "mb", "fbx", "obj", "abc", "usd", "usda", "usdc", "usdz", "png", "jpg", "jpeg", "tga",
    "bmp", "tif", "tiff", "exr", "hdr", "psd",
];
const PAINTER_MODELS: &[&str] = &[
    "fbx", "obj", "ply", "dae", "usd", "usda", "usdc", "usdz", "abc", "gltf", "glb",
];
// pictures and materials
const PAINTER_EXTRAS: &[&str] = &[
    "png", "jpg", "jpeg", "tga", "bmp", "tif", "tiff", "exr", "hdr", "psd", "sbsar",
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum App {
    Houdini,
    Maya,
    Painter,
}

impl App {
    pub const ALL: [App; 3] = [App::Houdini, App::Maya, App::Painter];

    pub fn name(self) -> &'static str {
        match self {
            App::Houdini => "Houdini",
            App::Maya => "Maya",
            App::Painter => "Substance Painter",
        }
    }

    pub fn takes(self, file: &crate::library::File) -> bool {
        self.knows(file.extension(), &file.path)
    }

    fn knows(self, extension: &str, path: &str) -> bool {
        match self {
            // the one type with two dots
            App::Houdini if extension == "sc" => path.to_ascii_lowercase().ends_with(".bgeo.sc"),
            App::Houdini => HOUDINI_TYPES.contains(&extension),
            App::Maya => MAYA_TYPES.contains(&extension),
            App::Painter => {
                PAINTER_MODELS.contains(&extension) || PAINTER_EXTRAS.contains(&extension)
            }
        }
    }

    /// the newest installed one
    pub fn installed(self) -> Option<PathBuf> {
        let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
        env("ProgramFiles")
            .and_then(|programs| self.newest_in(&programs))
            .or_else(|| {
                let steam = env("ProgramFiles(x86)")?.join(r"Steam\steamapps\common");
                (self == App::Painter).then(|| steam_painter(&steam))?
            })
    }

    fn newest_in(self, programs: &Path) -> Option<PathBuf> {
        match self {
            App::Houdini => newest(
                &programs.join("Side Effects Software"),
                "Houdini ",
                r"bin\houdini.exe",
            ),
            App::Maya => newest(&programs.join("Autodesk"), "Maya", r"bin\maya.exe"),
            App::Painter => Some(
                programs.join(r"Adobe\Adobe Substance 3D Painter\Adobe Substance 3D Painter.exe"),
            )
            .filter(|exe| exe.is_file()),
        }
    }

    /// opens a new window of the program and imports copies of the files there
    pub fn send(self, files: &[PathBuf], preset: Option<&Preset>) -> Result<String, String> {
        let name = self.name();
        let (known, unknown): (Vec<PathBuf>, Vec<PathBuf>) = files
            .iter()
            .cloned()
            .partition(|f| self.knows(&extension(f), &f.to_string_lossy()));
        if known.is_empty() {
            return Err(format!("{name} cannot import any of the selected files"));
        }
        let models = known
            .iter()
            .filter(|f| PAINTER_MODELS.contains(&extension(f).as_str()));
        if self == App::Painter && models.count() > 1 {
            return Err(
                "Substance Painter opens one model at a time. Select one model, plus any textures"
                    .into(),
            );
        }
        let exe = self
            .installed()
            .ok_or_else(|| format!("{name} was not found. Install it, then try again."))?;
        let mut stage = Stage::make(&known)?;
        // Painter's script cannot place a model, so its copy is changed
        let models = self == App::Painter;
        let notes = preset.map_or_else(Vec::new, |p| preset::apply(&mut stage, p, models, true));
        let folder = temp_folder()?;
        let started = self
            .command(&exe, &stage, &unknown, &folder, preset)
            .and_then(|mut command| {
                command
                    .spawn()
                    .map_err(|e| format!("{name} did not start: {e}"))
            });
        if let Err(e) = started {
            stage.remove();
            let _ = fs::remove_dir_all(folder);
            return Err(e);
        }
        let mut message = format!("{} sent to {name}", files_text(known.len()));
        if !unknown.is_empty() {
            message += &format!(", {} not supported", unknown.len());
        }
        Ok(message + &preset::after(&notes))
    }

    /// writes the script and the job into `folder`, and says how to start the program on them
    fn command(
        self,
        exe: &Path,
        stage: &Stage,
        unsupported: &[PathBuf],
        folder: &Path,
        preset: Option<&Preset>,
    ) -> Result<Command, String> {
        // so the scripts can point a scene back at the originals
        let originals: Map<String, Value> = stage
            .entries()
            .iter()
            // a packed one is not on disk, the scene keeps the copy
            .filter(|(original, _)| original.is_file())
            .filter_map(|(original, copy)| Some((copy.to_str()?.into(), original.to_str()?.into())))
            .collect();
        let (scale, turn) = preset::placing(preset);
        let job = json!({
            "files": as_text(&stage.files)?,
            "unsupported": unsupported.iter().map(|f| name_of(f)).collect::<Vec<_>>(),
            "originals": originals,
            "folder": stage.root().to_string_lossy(),
            "scale": scale,
            "turn": turn,
        });
        write(&folder.join("job.json"), &job.to_string())?;

        let mut command = Command::new(exe);
        command
            .env("YOINK_JOB", folder.join("job.json"))
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let before = |name| std::env::var_os(name).filter(|value| !value.is_empty());
        match self {
            App::Houdini => {
                let path = folder.join("houdini");
                // the folder has to be named after the python inside Houdini
                for n in 7..=20 {
                    let libs = path.join(format!("python3.{n}libs"));
                    write(&libs.join("uiready.py"), HOUDINI_SCRIPT)?;
                }
                let package = json!({"hpath": path.to_string_lossy().replace('\\', "/")});
                let packages = folder.join("package");
                write(&packages.join("yoink.json"), &package.to_string())?;
                let value = joined(before("HOUDINI_PACKAGE_DIR"), Some(packages.into()));
                command.env("HOUDINI_PACKAGE_DIR", value);
            }
            App::Maya => {
                write(&folder.join("import.py"), MAYA_SCRIPT)?;
                command
                    .env("YOINK_SCRIPT", folder.join("import.py"))
                    .args(["-command", MAYA_START]);
            }
            App::Painter => {
                write(&folder.join(r"startup\yoink_import.py"), PAINTER_SCRIPT)?;
                for empty in ["plugins", "modules"] {
                    fs::create_dir_all(folder.join(empty))
                        .map_err(|e| format!("Cannot write to the temp folder: {e}"))?;
                }
                let value = joined(
                    Some(folder.into()),
                    before("SUBSTANCE_PAINTER_PLUGINS_PATH"),
                );
                command.env("SUBSTANCE_PAINTER_PLUGINS_PATH", value);
            }
        }
        Ok(command)
    }
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    fs::create_dir_all(path.parent().unwrap_or(path))
        .and_then(|()| fs::write(path, text))
        .map_err(|e| format!("Cannot write to the temp folder: {e}"))
}

/// two parts of a path list
fn joined(first: Option<OsString>, second: Option<OsString>) -> OsString {
    let mut parts = first.into_iter().chain(second);
    let mut out = parts.next().unwrap_or_default();
    for part in parts {
        out.push(";");
        out.push(part);
    }
    out
}

/// the exe of the newest of the folders named `prefix` and then a version
fn newest(folder: &Path, prefix: &str, exe: &str) -> Option<PathBuf> {
    fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let version = name
                .strip_prefix(prefix)?
                .split_terminator('.')
                .map(|n| n.trim().parse().ok())
                .collect::<Option<Vec<u32>>>()?;
            let exe = entry.path().join(exe);
            exe.is_file().then_some((version, exe))
        })
        .max()
        .map(|(_, exe)| exe)
}

fn steam_painter(common: &Path) -> Option<PathBuf> {
    newest(
        common,
        "Substance 3D Painter",
        "Adobe Substance 3D Painter.exe",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let name = format!("yoink-test-{name}-{:x}", super::super::unique());
        let folder = std::env::temp_dir().join(name);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn file(path: PathBuf) -> PathBuf {
        write(&path, "x").unwrap();
        path
    }

    #[test]
    fn newest_version_wins() {
        let root = folder("apps");
        let houdini = root.join("Side Effects Software");
        for name in ["Houdini 21.0.9", "Houdini 21.0.10", "Houdini 20.5.700"] {
            file(houdini.join(name).join(r"bin\houdini.exe"));
        }
        for name in ["Houdini Engine 22.0.1", "Houdini Server"] {
            file(houdini.join(name).join(r"bin\houdini.exe"));
        }
        for name in ["Maya2024", "Maya2026", "MayaCreative"] {
            file(root.join("Autodesk").join(name).join(r"bin\maya.exe"));
        }
        let found = App::Houdini.newest_in(&root).unwrap();
        assert!(
            found.starts_with(houdini.join("Houdini 21.0.10")),
            "{found:?}"
        );
        let found = App::Maya.newest_in(&root).unwrap();
        assert!(
            found.starts_with(root.join(r"Autodesk\Maya2026")),
            "{found:?}"
        );
        assert_eq!(App::Painter.newest_in(&root), None);
        for name in ["Substance 3D Painter", "Substance 3D Painter 2025"] {
            file(root.join(name).join("Adobe Substance 3D Painter.exe"));
        }
        let found = steam_painter(&root).unwrap();
        assert!(found.starts_with(root.join("Substance 3D Painter 2025")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn programs_only_get_copies_and_temp_paths() {
        let library = folder("apps-library");
        let model = file(library.join("rock.obj"));
        let cache = file(library.join("sim.BGEO.sc"));
        assert!(App::Houdini.knows(&extension(&cache), &cache.to_string_lossy()));
        assert!(!App::Houdini.knows("sc", "scene.sc"));
        assert!(!App::Maya.knows(&extension(&cache), &cache.to_string_lossy()));

        for app in App::ALL {
            let stage = Stage::make(std::slice::from_ref(&model)).unwrap();
            let temp = temp_folder().unwrap();
            let unsupported = [library.join("a.zip")];
            let command = app
                .command(Path::new("app.exe"), &stage, &unsupported, &temp, None)
                .unwrap();
            let envs: Vec<(String, String)> = command
                .get_envs()
                .filter_map(|(k, v)| Some((k.to_str()?.into(), v?.to_str()?.into())))
                .collect();
            let env = |name: &str| envs.iter().find(|e| e.0 == name).map(|e| e.1.clone());
            let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy()).collect();
            let text = format!("{envs:?} {args:?}").replace("\\\\", "\\");
            assert!(!text.contains(library.to_str().unwrap()), "{text}");

            let job: Value =
                serde_json::from_slice(&fs::read(env("YOINK_JOB").unwrap()).unwrap()).unwrap();
            let copy = job["files"][0].as_str().unwrap();
            assert!(Path::new(copy).starts_with(stage.root()) && Path::new(copy).is_file());
            assert_eq!(job["originals"][copy].as_str(), model.to_str());
            assert_eq!(job["unsupported"][0], "a.zip");
            assert_eq!(job["folder"].as_str(), stage.root().to_str());

            match app {
                App::Houdini => {
                    assert!(env("HOUDINI_PACKAGE_DIR").unwrap().ends_with("package"));
                    assert!(temp.join(r"houdini\python3.11libs\uiready.py").is_file());
                    let package = fs::read_to_string(temp.join(r"package\yoink.json")).unwrap();
                    assert!(package.contains("/houdini") && !package.contains('\\'));
                }
                App::Maya => {
                    assert!(Path::new(&env("YOINK_SCRIPT").unwrap()).is_file());
                    assert_eq!(args, ["-command", MAYA_START]);
                }
                App::Painter => {
                    let path = env("SUBSTANCE_PAINTER_PLUGINS_PATH").unwrap();
                    assert!(path.starts_with(temp.to_str().unwrap()));
                    assert!(temp.join(r"startup\yoink_import.py").is_file());
                    assert!(temp.join("plugins").is_dir() && temp.join("modules").is_dir());
                    assert!(args.is_empty());
                }
            }
            stage.remove();
            fs::remove_dir_all(temp).unwrap();
        }
        fs::remove_dir_all(library).unwrap();
    }

    #[test]
    fn jobs_say_the_scale_and_turn() {
        let library = folder("apps-placed");
        let model = file(library.join("rock.obj"));
        let picture = library.join("rock.tga");
        image::RgbaImage::new(8, 8).save(&picture).unwrap();
        let mut wanted = Preset {
            side: 4,
            scale: 0.5,
            turn: super::super::Turn::ZToY,
            ..Preset::default()
        };
        let mut stage = Stage::make(&[model.clone(), picture]).unwrap();
        preset::apply(&mut stage, &wanted, false, true);
        let temp = temp_folder().unwrap();
        App::Maya
            .command(Path::new("app.exe"), &stage, &[], &temp, Some(&wanted))
            .unwrap();
        let job: Value = serde_json::from_slice(&fs::read(temp.join("job.json")).unwrap()).unwrap();
        assert_eq!(
            (job["scale"].as_f64(), job["turn"].as_i64()),
            (Some(0.5), Some(-90))
        );
        // the shrunk picture stays the copy, the model is still the original
        let originals = job["originals"].as_object().unwrap();
        assert_eq!(originals.len(), 1);
        assert_eq!(originals.values().next().unwrap().as_str(), model.to_str());
        stage.remove();

        wanted.side = 0;
        let mut stage = Stage::make(std::slice::from_ref(&model)).unwrap();
        fs::write(&stage.files[0], "v 0 0 2\n").unwrap();
        let notes = preset::apply(&mut stage, &wanted, true, true);
        assert_eq!(notes, [""; 0]);
        assert_eq!(fs::read_to_string(&stage.files[0]).unwrap(), "v 0 1 -0\n");
        assert!(stage.entries().is_empty());
        assert_eq!(fs::read_to_string(&model).unwrap(), "x");
        stage.remove();
        fs::remove_dir_all(temp).unwrap();
        fs::remove_dir_all(library).unwrap();
    }

    #[test]
    fn painter_takes_one_model() {
        let files = [r"C:\a.fbx", r"C:\b.obj", r"C:\c.png"].map(PathBuf::from);
        let error = App::Painter.send(&files, None).unwrap_err();
        assert!(error.contains("one model at a time"), "{error}");
        let error = App::Maya.send(&[r"C:\a.zip".into()], None).unwrap_err();
        assert_eq!(error, "Maya cannot import any of the selected files");
    }

    #[test]
    fn path_lists_keep_their_order() {
        let part = |text: &str| Some(OsString::from(text));
        assert_eq!(joined(part("a"), part("b")), "a;b");
        assert_eq!(joined(None, part("b")), "b");
        assert_eq!(joined(part("a"), None), "a");
    }
}

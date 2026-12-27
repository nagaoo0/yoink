//! what the details say about an unreal package

use std::sync::Arc;

use rune::{El, Mods, text};
use yoink::indexer::Update;
use yoink::library::{File, Library};
use yoink::unreal::{self, Package};

use crate::selection::Selection;
use crate::state::State;
use crate::theme;

/// class, engine and the facts its registry holds, as label and words
pub fn facts(s: &State, file: &Arc<File>) -> Vec<(&'static str, String)> {
    if !unreal::is_package(&file.path) {
        return Vec::new();
    }
    let package = s.related.package(file, &s.lib);
    // the index knows the class before the file has been read
    let class = package.map(|p| p.class.as_str()).or(file.class.as_deref());
    let mut facts = Vec::new();
    if let Some(class) = class.filter(|c| !c.is_empty()) {
        facts.push(("Class", unreal::class_name(class)));
    }
    if let Some(Package { engine, tags, .. }) = package {
        facts.extend(engine.clone().map(|version| ("Engine", version)));
        facts.extend(unreal::facts(tags));
    }
    facts
}

/// whether no selected file can be imported anywhere, all being packages of a project
pub fn only_packages(selection: &Selection) -> bool {
    !selection.is_empty() && selection.every(|f| unreal::is_package(&f.path))
}

/// stands where an import would be offered
pub fn export_note(s: &State) -> Option<El> {
    only_packages(&s.selection).then(|| {
        let words = "Belongs in a project's Content folder. Copy to folder takes it there.";
        text(words)
            .w_full()
            .wrap()
            .font(theme::CAPTION)
            .color(theme::text_dim())
    })
}

/// a small unreal project, for snapshots and tests; nothing of it is on disk
pub fn scene(s: &mut State) {
    const ROOT: &str = r"D:\Library\Cliffs";
    let files = [
        (r"Content\Maps\Demo.umap", "World"),
        (r"Content\Materials\M_Rock.uasset", "Material"),
        (r"Content\Meshes\SM_Rock.uasset", "StaticMesh"),
        (r"Content\Props\BP_Door.uasset", "Blueprint"),
        (r"Content\Textures\T_Rock_D.uasset", "Texture2D"),
        (r"Content\Textures\T_Rock_N.uasset", "Texture2D"),
    ];
    let files = files.map(|(name, class)| {
        let mut file = File::new(format!(r"{ROOT}\{name}"), 1_468_006, 1_790_000_000);
        file.set_class(class.into());
        Arc::new(file)
    });
    let mesh = files[2].clone();
    let library = Library::new(vec![ROOT.into()], files.to_vec());
    s.apply(Update::Library(Arc::new(library)));
    crate::demo::refresh(s);
    let tags = [
        ("Triangles", "12480"),
        ("Vertices", "7012"),
        ("LODs", "4"),
        ("Materials", "1"),
        ("UVChannels", "2"),
        ("ApproxSize", "412x388x274"),
        ("NaniteEnabled", "False"),
    ];
    let package = Package {
        class: "StaticMesh".into(),
        engine: Some("5.3".into()),
        tags: tags.map(|(k, v)| (k.into(), v.into())).to_vec(),
        ..Package::default()
    };
    let needs = ["/Game/Materials/M_Rock", "/Game/Textures/T_Rock_H"];
    crate::related::pretend(s, &mesh, package, &needs);
    s.click(&mesh.path, Mods::NONE);
    s.details_open = Some(true);
}

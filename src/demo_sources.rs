//! snapshot scenes with several source folders

use std::sync::Arc;

use rune::PointerPress;
use yoink::indexer::{Collection, Lists, Update};
use yoink::library::{File, Library};

use crate::state::{Place, State};

const ROOTS: [&str; 4] = [
    r"D:\Library",
    r"D:\Work\Textures",
    r"E:\Archive\Textures",
    r"N:\Shared\Kitbash",
];

pub fn sources(s: &mut State) {
    let mut files: Vec<Arc<File>> = ROOTS
        .iter()
        .flat_map(|root| {
            ["Props\\crate.fbx", "Props\\crate_albedo.png", "readme.pdf"]
                .map(|name| format!(r"{root}\{name}"))
        })
        .map(|path| Arc::new(File::new(path, 734_003, 1_790_000_000)))
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut lib = Library::new(ROOTS.map(str::to_owned).to_vec(), files);
    lib.offline = vec![ROOTS[3].into()];
    s.apply(Update::Library(Arc::new(lib)));
}

pub fn menu(s: &mut State) {
    sources(s);
    s.set_place(Place::Folder(ROOTS[1].into()));
    let press = PointerPress { x: 90.0, y: 260.0 };
    s.open_source_menu(ROOTS[1], press);
}

pub fn remove(s: &mut State) {
    sources(s);
    s.apply(Update::Lists(Arc::new(Lists {
        collections: vec![Collection {
            query: None,
            shared: false,
            id: 1,
            name: "Props".into(),
            files: Arc::new(
                [format!(r"{}\Props\crate.fbx", ROOTS[1])]
                    .into_iter()
                    .collect(),
            ),
        }],
        ..Lists::default()
    })));
    s.sources.remove = Some(ROOTS[1].into());
}

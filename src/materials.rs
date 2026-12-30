//! texture maps that belong together, such as the colour, normal and roughness of one surface

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::library::{File, Kind, Library};

/// what a map is for
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Color,
    Normal,
    Roughness,
    /// the opposite of roughness
    Gloss,
    Metal,
    Occlusion,
    /// three maps in one picture, named by what is in red, green and blue
    Orm,
    Rma,
    Mra,
    Height,
    Opacity,
    Emissive,
    Specular,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Map {
    pub role: Role,
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Material {
    pub name: String,
    /// at most one per role, in the order of `Role`
    pub maps: Vec<Map>,
    /// green in the normal map points down, as Unreal has it, and not up as in OpenGL and Blender
    pub directx: bool,
}

/// picking more than this finds nothing
const MAX_PICKED: usize = 500;

/// the pictures a map can be
const EXTENSIONS: [&str; 12] = [
    "png", "jpg", "jpeg", "tga", "tif", "tiff", "exr", "bmp", "webp", "psd", "dds", "hdr",
];

/// a file whose name says what it is a map of
struct Named<'a> {
    file: &'a File,
    role: Role,
    directx: bool,
    /// in pixels, when the name says
    resolution: Option<u32>,
    /// with the closing `\`
    folder: &'a str,
    /// as spelled in the file name, empty for a name such as "albedo"
    base: &'a str,
    udim: Option<&'a str>,
}

/// the materials in the picked files. one picked file brings the maps beside it
pub fn for_files(library: &Library, picked: &[Arc<File>]) -> Vec<Material> {
    match picked {
        [one] => beside(library, one).into_iter().collect(),
        _ if picked.len() <= MAX_PICKED => among(picked),
        _ => Vec::new(),
    }
}

fn beside(library: &Library, picked: &File) -> Option<Material> {
    let picked = named(picked)?;
    let alike: Vec<Named> = direct(&library.files, picked.folder)
        .into_iter()
        .filter_map(named)
        .filter(|n| n.set() == picked.set())
        .collect();
    let alike: Vec<&Named> = alike.iter().collect();
    Some(material(&alike, Some(&picked))).filter(|m| m.maps.len() >= 2)
}

fn among(picked: &[Arc<File>]) -> Vec<Material> {
    let textures: Vec<&File> = picked.iter().map(|f| &**f).filter(|f| usable(f)).collect();
    let maps: Vec<Named> = textures.iter().filter_map(|f| named(f)).collect();
    let mut sets = BTreeMap::<_, Vec<&Named>>::new();
    for map in &maps {
        sets.entry(map.set()).or_default().push(map);
    }
    let mut found: Vec<Material> = sets
        .into_values()
        .map(|set| material(&set, None))
        .filter(|m| m.maps.len() >= 2)
        .collect();
    // names that do not agree, but every picked texture has a role of its own
    if found.is_empty() && textures.len() >= 2 && maps.len() == textures.len() {
        let chosen = material(&maps.iter().collect::<Vec<_>>(), None);
        if chosen.maps.len() == textures.len() {
            found.push(chosen);
        }
    }
    found
}

/// the best map for each role, named after the colour map or else the first
fn material(maps: &[&Named], picked: Option<&Named>) -> Material {
    let mut ranked = maps.to_vec();
    ranked.sort_by_cached_key(|n| {
        (
            picked.is_some_and(|p| p.file.path != n.file.path),
            n.directx,
            picked.is_some_and(|p| p.resolution != n.resolution),
            picked.is_some_and(|p| p.file.extension() != n.file.extension()),
            Reverse(n.file.size),
            n.file.path.clone(),
        )
    });
    let mut best = BTreeMap::<Role, &Named>::new();
    for map in ranked {
        best.entry(map.role).or_insert(map);
    }
    let named_after = best.get(&Role::Color).or(maps.first());
    Material {
        name: named_after.map_or_else(String::new, |n| n.name()),
        directx: best.get(&Role::Normal).is_some_and(|n| n.directx),
        maps: best
            .into_values()
            .map(|n| Map {
                role: n.role,
                path: PathBuf::from(&n.file.path),
            })
            .collect(),
    }
}

impl Named<'_> {
    /// maps with the same one belong together
    fn set(&self) -> (&str, String, Option<&str>) {
        (self.folder, self.base.to_lowercase(), self.udim)
    }

    fn name(&self) -> String {
        let folder = self.folder.trim_end_matches('\\').rsplit('\\').next();
        let base = match self.base {
            "" => folder.unwrap_or_default(),
            base => base,
        };
        match self.udim {
            Some(udim) => format!("{base}_{udim}"),
            None => base.to_owned(),
        }
    }
}

/// the files directly in a folder given with its closing `\`
fn direct<'a>(files: &'a [Arc<File>], folder: &str) -> Vec<&'a File> {
    let mut rest = &files[files.partition_point(|f| *f.path < *folder)..];
    let mut found = Vec::new();
    while let Some((file, after)) = rest.split_first() {
        let Some(inside) = file.path.strip_prefix(folder) else {
            break;
        };
        if let Some((sub, _)) = inside.split_once('\\') {
            // `]` comes right after `\`, so this jumps over the whole subfolder
            let end = format!("{folder}{sub}]");
            rest = &rest[rest.partition_point(|f| *f.path < *end)..];
        } else {
            found.push(&**file);
            rest = after;
        }
    }
    found
}

fn usable(file: &File) -> bool {
    !file.missing && file.kind == Kind::Texture && EXTENSIONS.contains(&file.extension())
}

fn named(file: &File) -> Option<Named<'_>> {
    if !usable(file) {
        return None;
    }
    let name = file.name();
    let stem = &name[..name.rfind('.')?];
    let mut words = words(stem);
    // unreal's T_ for texture
    let unreal = stem.starts_with("T_") || stem.starts_with("t_");
    if unreal {
        words.remove(0);
    }
    let resolution = words.iter().rev().find_map(|w| resolution(w.1));
    trim(&mut words);
    let udim = words.pop_if(|w| w.1.parse().is_ok_and(|n: u32| (1001..=1100).contains(&n)));
    trim(&mut words);

    // poliigon writes the workflow last, as in Wood_COL_3K_METALNESS
    if let Some(((_, last), before)) = words.split_last()
        && ["metalness", "specular"].contains(&&*last.to_ascii_lowercase())
    {
        let mut before = before.to_vec();
        trim(&mut before);
        if before.len() < words.len() - 1 && role_at_end(&before, unreal).is_some() {
            words = before;
        }
    }

    let (role, alias, len) = role_at_end(&words, unreal)?;
    let says_dx = alias.ends_with("dx") || alias.ends_with("directx");
    let directx = role == Role::Normal && !alias.ends_with("gl") && (says_dx || unreal);
    words.truncate(words.len() - len);
    trim(&mut words);
    let base = match (words.first(), words.last()) {
        (Some(&(from, _)), Some(&(to, last))) => &stem[from..to + last.len()],
        _ => "",
    };
    Some(Named {
        file,
        role,
        directx,
        resolution,
        folder: &file.path[..file.path.len() - name.len()],
        base,
        udim: udim.map(|w| w.1),
    })
}

/// the words of a name and where each starts, split at separators and camelCase
pub(crate) fn words(stem: &str) -> Vec<(usize, &str)> {
    let mut words = Vec::new();
    let mut from = 0;
    let mut lower = false;
    for (at, c) in stem.char_indices() {
        let separator = matches!(c, '_' | '-' | ' ' | '.');
        if separator || (lower && c.is_uppercase()) {
            words.push((from, &stem[from..at]));
            from = if separator { at + 1 } else { at };
        }
        lower = c.is_lowercase();
    }
    words.push((from, &stem[from..]));
    words.retain(|w| !w.1.is_empty());
    words
}

/// "4k" or "4096"
pub(crate) fn resolution(word: &str) -> Option<u32> {
    if let Some(k) = word.strip_suffix(['k', 'K']) {
        let k = k.parse().ok().filter(|k| (1..=16).contains(k));
        return k.map(|k: u32| k * 1024);
    }
    let pixels = word.parse().ok();
    pixels.filter(|n: &u32| n.is_power_of_two() && (256..=8192).contains(n))
}

/// takes off the words at the end that say nothing about the role or the base
fn trim(words: &mut Vec<(usize, &str)>) {
    let noise = |word: &str| {
        let word = word.to_ascii_lowercase();
        resolution(&word).is_some()
            || ["png", "jpg", "jpeg", "tif", "tiff", "exr"].contains(&&*word)
            || matches!(word.as_bytes(), [b'l', b'o', b'd', b'0'..=b'9'])
    };
    while words.pop_if(|w| noise(w.1)).is_some() {}
}

/// the longest role the last words spell, with that spelling and how many words it took
fn role_at_end(words: &[(usize, &str)], unreal: bool) -> Option<(Role, String, usize)> {
    (1..=words.len().min(4)).rev().find_map(|len| {
        let last = words[words.len() - len..].iter().map(|w| w.1);
        let alias = last.collect::<String>().to_ascii_lowercase();
        Some((role(&alias, unreal)?, alias, len))
    })
}

fn role(alias: &str, unreal: bool) -> Option<Role> {
    Some(match alias {
        "color" | "colour" | "col" | "albedo" | "alb" | "diffuse" | "diff" | "dif"
        | "basecolor" | "basecolour" | "basecol" | "bc" => Role::Color,
        "normal" | "normals" | "nrm" | "nor" | "norm" | "nml" | "normalgl" | "normaldx"
        | "normalopengl" | "normaldirectx" | "norgl" | "nordx" | "nrmgl" | "nrmdx" => Role::Normal,
        "roughness" | "rough" | "rgh" => Role::Roughness,
        "gloss" | "glossiness" | "smoothness" => Role::Gloss,
        "metallic" | "metalness" | "metal" | "met" | "mtl" => Role::Metal,
        "ao" | "occlusion" | "ambientocclusion" | "occ" => Role::Occlusion,
        "orm" | "arm" | "aorm" | "occlusionroughnessmetallic" => Role::Orm,
        "rma" => Role::Rma,
        "mra" | "mro" => Role::Mra,
        "height" | "displacement" | "disp" | "depth" | "heightmap" => Role::Height,
        "opacity" | "alpha" | "transparency" => Role::Opacity,
        "emissive" | "emission" | "emit" => Role::Emissive,
        "specular" | "spec" | "refl" | "reflection" => Role::Specular,
        "d" if unreal => Role::Color,
        "n" if unreal => Role::Normal,
        "r" if unreal => Role::Roughness,
        "m" if unreal => Role::Metal,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::Role::*;
    use super::*;

    fn file(path: &str, size: u64) -> Arc<File> {
        Arc::new(File::new(path.to_owned(), size, 0))
    }

    fn library(files: Vec<Arc<File>>) -> Library {
        Library::new(vec![r"D:\lib".to_owned()], files)
    }

    fn in_folder(names: &[&str]) -> Vec<Arc<File>> {
        let path = |n: &&str| file(&format!(r"D:\lib\set\{n}"), 1);
        names.iter().map(path).collect()
    }

    fn names(material: &Material) -> Vec<(Role, &str)> {
        material
            .maps
            .iter()
            .map(|m| {
                (
                    m.role,
                    m.path.to_str().unwrap().rsplit('\\').next().unwrap(),
                )
            })
            .collect()
    }

    /// picks the first file, which has all the others beside it
    fn one(files: &[&str]) -> Vec<Material> {
        let files = in_folder(files);
        let picked = files[0].clone();
        for_files(&library(files), &[picked])
    }

    fn all(files: &[&str]) -> Vec<Material> {
        let files = in_folder(files);
        for_files(&library(files.clone()), &files)
    }

    #[test]
    fn real_naming_styles() {
        type Style<'a> = (&'a str, bool, &'a [(Role, &'a str)]);
        let styles: &[Style] = &[
            (
                "rock_wall",
                false,
                &[
                    (Color, "rock_wall_diff_4k.jpg"),
                    (Normal, "rock_wall_nor_gl_4k.exr"),
                    (Roughness, "rock_wall_rough_4k.jpg"),
                    (Orm, "rock_wall_arm_4k.jpg"),
                    (Height, "rock_wall_disp_4k.png"),
                ],
            ),
            (
                "Bricks001",
                false,
                &[
                    (Color, "Bricks001_4K-JPG_Color.jpg"),
                    (Normal, "Bricks001_4K-JPG_NormalGL.jpg"),
                    (Roughness, "Bricks001_4K-JPG_Roughness.jpg"),
                    (Occlusion, "Bricks001_4K-JPG_AmbientOcclusion.jpg"),
                    (Height, "Bricks001_4K-JPG_Displacement.jpg"),
                ],
            ),
            (
                "xyz",
                false,
                &[
                    (Color, "xyz_4K_Albedo.jpg"),
                    (Normal, "xyz_4K_Normal_LOD0.jpg"),
                ],
            ),
            (
                "Wood",
                false,
                &[
                    (Color, "Wood_COL_3K_METALNESS.png"),
                    (Normal, "Wood_NRM_3K_METALNESS.png"),
                    (Roughness, "Wood_ROUGHNESS_3K_METALNESS.png"),
                    (Metal, "Wood_METALNESS_3K_METALNESS.png"),
                ],
            ),
            (
                "Tile",
                false,
                &[
                    (Color, "Tile_COL_2K_SPECULAR.jpg"),
                    (Gloss, "Tile_GLOSS_2K_SPECULAR.jpg"),
                    (Specular, "Tile_REFL_2K_SPECULAR.jpg"),
                ],
            ),
            (
                "Chair_Wood",
                false,
                &[
                    (Color, "Chair_Wood_BaseColor.png"),
                    (Orm, "Chair_Wood_OcclusionRoughnessMetallic.png"),
                    (Opacity, "Chair_Wood_Opacity.png"),
                    (Emissive, "Chair_Wood_Emissive.png"),
                ],
            ),
            (
                "Rock",
                true,
                &[
                    (Color, "T_Rock_D.tga"),
                    (Normal, "T_Rock_N.tga"),
                    (Roughness, "T_Rock_R.tga"),
                    (Metal, "T_Rock_M.tga"),
                ],
            ),
            (
                "Door",
                true,
                &[
                    (Color, "Door base color.png"),
                    (Normal, "Door Normal DirectX.png"),
                    (Mra, "Door_MRA.png"),
                ],
            ),
        ];
        for &(name, directx, maps) in styles {
            let files: Vec<&str> = maps.iter().map(|m| m.1).collect();
            let found = one(&files);
            assert_eq!(found.len(), 1, "{name}");
            assert_eq!(found[0].name, name);
            assert_eq!(found[0].directx, directx, "{name}");
            assert_eq!(names(&found[0]), maps, "{name}");
        }
    }

    #[test]
    fn gl_normal_over_dx() {
        let found = one(&[
            "Bricks_Color.jpg",
            "Bricks_NormalDX.jpg",
            "Bricks_NormalGL.jpg",
        ]);
        assert_eq!(names(&found[0])[1], (Normal, "Bricks_NormalGL.jpg"));
        assert!(!found[0].directx);
        // a picked map stands for its own role
        let found = one(&[
            "Bricks_NormalDX.jpg",
            "Bricks_NormalGL.jpg",
            "Bricks_Color.jpg",
        ]);
        assert_eq!(names(&found[0])[1], (Normal, "Bricks_NormalDX.jpg"));
        assert!(found[0].directx);
    }

    #[test]
    fn resolution_and_format_of_the_picked_file() {
        let files = vec![
            file(r"D:\lib\a\rock_diff_2k.jpg", 20),
            file(r"D:\lib\a\rock_nor_gl_2k.jpg", 20),
            file(r"D:\lib\a\rock_nor_gl_2k.png", 30),
            file(r"D:\lib\a\rock_nor_gl_4k.png", 90),
            file(r"D:\lib\a\rock_rough_1k.jpg", 5),
            file(r"D:\lib\a\rock_rough_4k.jpg", 80),
        ];
        let picked = files[0].clone();
        let found = for_files(&library(files), &[picked]);
        assert_eq!(
            names(&found[0]),
            [
                (Color, "rock_diff_2k.jpg"),
                (Normal, "rock_nor_gl_2k.jpg"),
                // no 2k, so the largest
                (Roughness, "rock_rough_4k.jpg"),
            ]
        );
    }

    #[test]
    fn two_sets_in_one_folder() {
        let files = [
            "oak_diff.jpg",
            "oak_rough.jpg",
            "pine_diff.jpg",
            "pine_rough.jpg",
        ];
        assert_eq!(one(&files).len(), 1);
        assert_eq!(names(&one(&files)[0])[1], (Roughness, "oak_rough.jpg"));
        let found = all(&files);
        let found: Vec<&str> = found.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(found, ["oak", "pine"]);
    }

    #[test]
    fn other_folders_stay_out() {
        let files = vec![
            file(r"D:\lib\a\albedo.png", 1),
            file(r"D:\lib\a\low\normal.png", 1),
            file(r"D:\lib\a\low\roughness.png", 1),
            file(r"D:\lib\a\roughness.png", 1),
            file(r"D:\lib\a b\normal.png", 1),
            file(r"D:\lib\normal.png", 1),
        ];
        let picked = files[0].clone();
        let found = for_files(&library(files), &[picked]);
        assert_eq!(found[0].name, "a");
        assert_eq!(found[0].maps.len(), 2);
        assert_eq!(
            found[0].maps[1].path,
            PathBuf::from(r"D:\lib\a\roughness.png")
        );
    }

    #[test]
    fn generic_names_take_the_folder_name() {
        let found = one(&["albedo.png", "normal.png"]);
        assert_eq!(found[0].name, "set");
    }

    #[test]
    fn udim_tiles_stay_apart() {
        let found = all(&[
            "Body_BaseColor.1001.png",
            "Body_BaseColor.1002.png",
            "Body_Normal.1001.png",
            "Body_Normal.1002.png",
        ]);
        let tiles: Vec<&str> = found.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(tiles, ["Body_1001", "Body_1002"]);
    }

    #[test]
    fn words_inside_a_base_name() {
        let found = one(&["metal_rough_panel_albedo.png", "metal_rough_panel_nrm.png"]);
        assert_eq!(found[0].name, "metal_rough_panel");
        assert_eq!(found[0].maps.len(), 2);
    }

    #[test]
    fn one_role_is_no_material() {
        assert_eq!(one(&["sunset_color_1.png", "sunset_2.png"]), []);
        assert_eq!(one(&["rock_diff_2k.jpg", "rock_diff_4k.jpg"]), []);
        assert_eq!(one(&["rock.png", "rock_normal.png", "rock_color.png"]), []);
        // only textures of a known format count
        assert_eq!(one(&["rock_color.png", "rock_normal.txt"]), []);
        assert_eq!(one(&["rock_color.png", "rock_normal.svg"]), []);
        // single letters mean something after T_ only
        assert_eq!(one(&["rock_d.png", "rock_n.png"]), []);
    }

    #[test]
    fn missing_files_stay_out() {
        let mut gone = File::new(r"D:\lib\set\a_normal.png".to_owned(), 1, 0);
        gone.missing = true;
        let color = file(r"D:\lib\set\a_color.png", 1);
        let files = vec![color.clone(), Arc::new(gone)];
        assert_eq!(for_files(&library(files.clone()), &[color]), []);
        assert_eq!(for_files(&library(files.clone()), &files), []);
    }

    #[test]
    fn picked_by_hand() {
        let found = all(&["stone_normal.png", "moss_albedo.png"]);
        assert_eq!(found[0].name, "moss");
        assert_eq!(
            names(&found[0]),
            [(Color, "moss_albedo.png"), (Normal, "stone_normal.png")]
        );
        let found = all(&["stone_normal.png", "moss_rough.png"]);
        assert_eq!(found[0].name, "stone");
        // the same role twice, or a file that is no map, is not a choice to honour
        assert_eq!(all(&["stone_albedo.png", "moss_albedo.png"]), []);
        assert_eq!(all(&["stone_normal.png", "moss_albedo.png", "a.png"]), []);
    }

    #[test]
    fn too_many_picked() {
        let files: Vec<String> = (0..251)
            .flat_map(|i| [format!("a{i}x_color.png"), format!("a{i}x_normal.png")])
            .collect();
        let files: Vec<&str> = files.iter().map(String::as_str).collect();
        assert_eq!(all(&files[..500]).len(), 250);
        assert_eq!(all(&files), []);
    }
}

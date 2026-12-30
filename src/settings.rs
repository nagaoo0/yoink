//! what the app remembers besides the index, in settings.json next to it

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use yoink::export::{Preset, Program};

use crate::theme::Highlight;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub highlight: Highlight,
    /// programs the user added to the export list
    pub programs: Vec<Program>,
    pub presets: Vec<Preset>,
    /// name of the last export target
    pub target: String,
    /// the order of the grid, by its name in the sort menu
    pub sort: String,
    pub sort_descending: bool,
    /// rows rather than tiles
    pub list: bool,
    /// every file on its own rather than versions, lods and sizes stacked
    pub stacks_off: bool,
    /// whether looking inside zip files is turned off
    pub zips_off: bool,
    /// whether the intro video at start is turned off
    pub intro_off: bool,
    /// the tour of the first start is over
    pub toured: bool,
    /// whether the daily look for a newer version is turned off
    pub update_check_off: bool,
    /// when it last looked, in seconds since 1970
    pub update_checked: u64,
    /// the line about the tray has been shown
    pub told_about_tray: bool,
    /// coding agents may change tags, collections and links through the local listener
    pub agents_on: bool,
    /// lowercase extensions without the dot that Yoink leaves out of listings and search
    pub hidden_extensions: Vec<String>,
    /// folder names always skipped by scanning, besides .git and system folders
    pub ignored_folders: Vec<String>,
    /// thumbnail maker processes; 0 picks half the cores
    pub max_thumb_makers: u8,
    /// largest file the deletion queue will send to the Recycle Bin, in MB; 0 is no limit
    pub max_delete_mb: u64,
    /// check repos whose git config names custom filters or drivers
    pub git_allow_custom: bool,
    /// repos whose ignored files are listed like any other
    pub show_ignored: Vec<String>,
    /// skip the intro and fades
    pub no_animations: bool,
    /// whether resting the pointer on a thumbnail leaves it still
    pub hover_off: bool,
    /// keys that open quick search from any program; none is the default, empty is off
    pub quick_shortcut: Option<String>,
    /// new downloads are looked for; off at first, as the folder was never given to yoink
    pub inbox_on: bool,
    /// the folder watched; none is the windows downloads folder
    pub inbox_folder: Option<String>,
    /// whether a zip stays in downloads once unpacked
    pub inbox_keep_zips: bool,
    /// the hdr picture that lights 3d previews; none is the built in light
    pub light: Option<String>,
    /// degrees it is turned round the model
    pub light_turn: f32,
    /// whether it shows behind the model too
    pub light_behind: bool,
}

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("settings.json")
}

impl Settings {
    /// the defaults if there are none yet or they can't be read
    pub fn load(data_dir: &Path) -> Settings {
        yoink::jsonfile::load(&file(data_dir))
    }

    pub fn save(&self, data_dir: &Path) -> io::Result<()> {
        yoink::jsonfile::save(&file(data_dir), self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn settings_come_back_and_damaged_ones_do_not_matter() {
        let dir = std::env::temp_dir().join(format!("yoink-settings-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let settings = Settings {
            highlight: Highlight::Blue,
            target: "Blender".into(),
            ..Settings::default()
        };
        settings.save(&dir).unwrap();
        let back = Settings::load(&dir);
        assert!(back.highlight == Highlight::Blue && back.target == "Blender");
        let text = fs::read(file(&dir)).unwrap();
        fs::write(file(&dir), [b"\xef\xbb\xbf", &text[..]].concat()).unwrap();
        assert!(Settings::load(&dir).highlight == Highlight::Blue);
        fs::write(file(&dir), "{ \"highlight\"").unwrap();
        assert!(Settings::load(&dir).highlight == Highlight::Green);
        let kept = fs::read(dir.join("settings.json.bad")).unwrap();
        assert_eq!(kept, b"{ \"highlight\"");
        assert!(!file(&dir).exists());
        fs::remove_dir_all(dir).unwrap();
    }
}

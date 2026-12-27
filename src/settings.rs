//! what the app remembers besides the index, in settings.json next to it

use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};
use yoink::export::Program;

use crate::theme::Highlight;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub highlight: Highlight,
    /// programs the user added to the export list
    pub programs: Vec<Program>,
    /// name of the last export target
    pub target: String,
    /// the order of the grid, by its name in the sort menu
    pub sort: String,
    pub sort_descending: bool,
    /// rows rather than tiles
    pub list: bool,
    /// whether the intro video at start is turned off
    pub intro_off: bool,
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
    /// skip the intro and fades
    pub no_animations: bool,
}

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("settings.json")
}

impl Settings {
    /// the defaults if there are none yet or they can't be read
    pub fn load(data_dir: &Path) -> Settings {
        let text = fs::read(file(data_dir)).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    pub fn save(&self, data_dir: &Path) -> io::Result<()> {
        // written beside and then swapped in, so a crash can't leave half a file
        let new = data_dir.join("settings.json.new");
        fs::write(&new, serde_json::to_vec_pretty(self)?)?;
        fs::rename(new, file(data_dir))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        fs::write(file(&dir), "{ \"highlight\"").unwrap();
        assert!(Settings::load(&dir).highlight == Highlight::Green);
        fs::remove_dir_all(dir).unwrap();
    }
}

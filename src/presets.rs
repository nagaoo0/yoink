//! the dialog that makes and changes export presets

use std::path::PathBuf;

use rune::{El, FileDialogOptions, ScrollSpec, TextEdit, Tx, col, icon, row, spacer, text};
use rune_kit::TextInput;
use rune_kit::glyphs::WARNING;
use yoink::export::{self, Format, OnConflict, Preset, Turn};

use crate::exporting::{self, BLENDER, FOLDER, UNREAL, dialog_button};
use crate::state::State;
use crate::tag_settings::caption;
use crate::theme;
use crate::toolbar::chip;

/// the preset being edited
pub struct Editing {
    pub name: TextEdit,
    pub scale: TextEdit,
    /// what the chips say; name and scale are read from the fields on save
    pub preset: Preset,
    /// its place in the settings, none for a new one
    pub index: Option<usize>,
    pub error: Option<String>,
}

const SIDES: [u32; 6] = [0, 512, 1024, 2048, 4096, 8192];
const FORMATS: [(&str, Option<Format>); 4] = [
    ("Keep", None),
    ("PNG", Some(Format::Png)),
    ("JPEG", Some(Format::Jpeg)),
    ("TGA", Some(Format::Tga)),
];
const TURNS: [(&str, Turn); 3] = [
    ("Keep", Turn::Keep),
    ("Y up to Z up", Turn::YToZ),
    ("Z up to Y up", Turn::ZToY),
];

fn scale_of(words: &str) -> Option<f64> {
    let scale: f64 = words.trim().replace(',', ".").parse().ok()?;
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

impl State {
    /// opens the editor on the preset at `index`, or on a new one
    pub fn edit_preset(&mut self, index: Option<usize>) {
        self.exporting.menu = false;
        let saved = index.and_then(|i| self.settings.presets.get(i));
        let preset = saved.cloned().unwrap_or_else(|| Preset {
            target: BLENDER.into(),
            ..Preset::default()
        });
        self.exporting.editing = Some(Editing {
            name: TextEdit::new(preset.name.clone()),
            scale: TextEdit::new(preset.scale.to_string()),
            preset,
            index,
            error: None,
        });
    }

    /// checks the fields and keeps the preset; on a mistake the editor stays open
    pub fn save_preset(&mut self) {
        let Some(editing) = &self.exporting.editing else {
            return;
        };
        let index = editing.index;
        let mut preset = editing.preset.clone();
        preset.name = editing.name.text.trim().to_owned();
        let scale = scale_of(&editing.scale.text);
        let wrong = if preset.name.is_empty() {
            Some("Give the preset a name.".into())
        } else if self.name_taken(&preset.name, index) {
            Some(format!("{} is taken. Choose another name.", preset.name))
        } else if scale.is_none() {
            Some("Scale must be a number above 0.".into())
        } else if preset.target != FOLDER {
            None
        } else if preset.folder.as_os_str().is_empty() {
            Some("Choose a folder.".into())
        } else {
            // copying nothing only checks the folder
            let roots: Vec<PathBuf> = self.lib.roots.iter().map(PathBuf::from).collect();
            export::copy_to(&preset.folder, &[], OnConflict::Skip, &roots).err()
        };
        if wrong.is_some() {
            if let Some(editing) = &mut self.exporting.editing {
                editing.error = wrong;
            }
            return;
        }
        preset.scale = scale.unwrap_or(1.0);
        self.settings.target = preset.name.clone();
        match index {
            Some(i) => self.settings.presets[i] = preset,
            None => self.settings.presets.push(preset),
        }
        self.exporting.editing = None;
        self.save_settings();
    }

    pub fn delete_preset(&mut self) {
        let Some(i) = self.exporting.editing.take().and_then(|e| e.index) else {
            return;
        };
        let gone = self.settings.presets.remove(i);
        if self.settings.target == gone.name {
            self.settings.target.clear();
        }
        self.save_settings();
    }
}

fn close(s: &mut State) {
    s.exporting.editing = None;
}

// changes what the editor holds and drops the last complaint about it
fn change(s: &mut State, change: impl FnOnce(&mut Editing)) {
    if let Some(editing) = &mut s.exporting.editing {
        change(editing);
        editing.error = None;
    }
}

fn pick_folder(tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "Choose folder".into(),
        ..Default::default()
    };
    tx.open_folder(options, |s: &mut State, answer, _| match answer {
        Ok(Some(folder)) => change(s, |e| e.preset.folder = folder),
        Ok(None) => {}
        Err(e) => s.error = Some(format!("Could not show the folder dialog: {e}")),
    });
}

// one of a row of choices
fn choice(group: &str, words: &str, on: bool, pick: impl Fn(&mut Editing) + Clone + 'static) -> El {
    let name = format!("{group} {words}");
    chip(name.clone(), &name, on)
        .role("radio")
        .child(text(words.to_owned()).font(theme::LABEL).color(if on {
            theme::window()
        } else {
            theme::text()
        }))
        .on_press(move |s: &mut State| change(s, pick.clone()))
}

fn choices(group: &str, chips: impl IntoIterator<Item = El>) -> El {
    row()
        .role("radiogroup")
        .label(group.to_owned())
        .w_full()
        .flex_wrap()
        .gap(theme::GAP_TIGHT)
        .children(chips)
}

fn part(title: &str, parts: Vec<El>) -> El {
    col()
        .w_full()
        .shrink_by(0.0)
        .gap(theme::GAP_TIGHT)
        .child(
            text(title.to_owned())
                .font(theme::SECTION)
                .color(theme::text()),
        )
        .children(parts)
}

fn form(s: &State, editing: &Editing) -> El {
    let kit = theme::kit();
    let preset = &editing.preset;
    let name = TextInput::new(&editing.name)
        .label("Name")
        .width(None)
        .reveal_caret_on_focus(true)
        .on_edit(|s: &mut State| &mut s.exporting.editing.as_mut().unwrap().name)
        .on_change(|s: &mut State, _| change(s, |_| {}))
        .build(&kit)
        .key("preset-name");

    let mut targets = vec![BLENDER, UNREAL];
    targets.extend(s.exporting.apps.iter().map(|a| a.name()));
    // the app it was saved with may be gone from this computer
    let saved = editing.index.and_then(|i| s.settings.presets.get(i));
    if let Some(own) = saved.map(|p| p.target.as_str())
        && own != FOLDER
        && !targets.contains(&own)
    {
        targets.push(own);
    }
    targets.push(FOLDER);
    let targets = targets.into_iter().map(|target| {
        let words = if target == FOLDER { "Folder" } else { target };
        let (on, target) = (preset.target == target, target.to_owned());
        choice("Send to", words, on, move |e| {
            e.preset.target = target.clone()
        })
    });
    let mut send = vec![choices("Send to", targets)];
    let folder = preset.target == FOLDER;
    if folder {
        let path = preset.folder.display().to_string();
        let mut line = row().w_full().gap(theme::GAP).center_y().child(
            dialog_button("preset-folder", "Choose folder...")
                .on_press(|_: &mut State, tx: &mut Tx| pick_folder(tx)),
        );
        if !path.is_empty() {
            line = line.child(
                text(path.clone())
                    .grow(1.0)
                    .w(0.0)
                    .min_w(0.0)
                    .truncate_middle()
                    .help_when_truncated(path)
                    .font(theme::CAPTION)
                    .color(theme::text_dim()),
            );
        }
        send.push(line);
    }

    let sides = SIDES.map(|side| {
        let words = match side {
            0 => "Keep".to_owned(),
            n => n.to_string(),
        };
        choice(
            "Largest texture side",
            &words,
            preset.side == side,
            move |e| e.preset.side = side,
        )
    });
    let formats = FORMATS.map(|(words, format)| {
        let on = preset.format == format;
        choice("Texture format", words, on, move |e| {
            e.preset.format = format
        })
    });

    let scale = TextInput::new(&editing.scale)
        .label("Scale")
        .width(None)
        .reveal_caret_on_focus(true)
        .on_edit(|s: &mut State| &mut s.exporting.editing.as_mut().unwrap().scale)
        .on_change(|s: &mut State, _| change(s, |_| {}))
        .build(&kit)
        .key("preset-scale");
    let typed = scale_of(&editing.scale.text);
    let scales = [0.01, 1.0, 100.0].map(|n: f64| {
        choice("Scale", &format!("x{n}"), typed == Some(n), move |e| {
            e.scale = TextEdit::new(n.to_string())
        })
    });

    let turns = TURNS.map(|(words, turn)| {
        choice("Turn", words, preset.turn == turn, move |e| {
            e.preset.turn = turn
        })
    });
    let mut turning = vec![
        choices("Turn", turns),
        caption("For models that arrive lying on their side."),
    ];
    if folder {
        turning.push(caption(
            "In a folder, scale and turn work for FBX, OBJ, STL, glTF and GLB.",
        ));
    }

    col()
        .key("preset-form")
        .w_full()
        .shrink_by(0.0)
        .gap(theme::GAP_WIDE)
        // room for the focus rings at the edges of the scroll area
        .padding(theme::MARK_W * 2.0)
        .child(part("Name", vec![name]))
        .child(part("Send to", send))
        .child(part(
            "Largest texture side",
            vec![choices("Largest texture side", sides)],
        ))
        .child(part(
            "Texture format",
            vec![
                choices("Texture format", formats),
                caption(
                    "Textures that a model uses keep their format, so it still finds them. \
                     HDR and EXR keep theirs too.",
                ),
            ],
        ))
        .child(part("Scale", vec![scale, choices("Scale", scales)]))
        .child(part("Turn", turning))
}

pub fn overlay(s: &State) -> Option<El> {
    let editing = s.exporting.editing.as_ref()?;
    let body = col()
        .key("preset-scroll")
        .w_full()
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(form(s, editing));
    let mut parts = vec![body];
    if let Some(error) = &editing.error {
        parts.push(
            row()
                .key("preset-error")
                .w_full()
                .shrink_by(0.0)
                .gap(theme::GAP_TIGHT)
                .center_y()
                .child(icon(&WARNING, theme::ICON_SMALL).color(theme::danger()))
                .child(
                    text(error.clone())
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap()
                        .font(theme::LABEL)
                        .color(theme::danger()),
                ),
        );
    }
    let mut row = row().w_full().shrink_by(0.0).gap(theme::GAP);
    if editing.index.is_some() {
        row = row.child(dialog_button("preset-delete", "Delete").on_press(State::delete_preset));
    }
    parts.push(
        row.child(spacer())
            .child(dialog_button("preset-cancel", "Cancel").on_press(close))
            .child(dialog_button("preset-save", "Save").on_press(State::save_preset)),
    );
    let title = if editing.index.is_some() {
        "Edit preset"
    } else {
        "New preset"
    };
    Some(exporting::framed(
        title.into(),
        theme::ABOUT_W,
        close,
        parts,
    ))
}

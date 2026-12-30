//! what a 3d preview has around its stage: the chips, the light panel, real size and the
//! bar that plays animations

use std::path::Path;
use std::sync::Arc;

use rune::{
    Drag, El, GrowthSpec, Key, KeyEvent, Latest, Phase, ScrollSpec, SurfaceFit, TextEdit, Tx, col,
    el, row, text,
};
use rune_kit::{Slider, TextInput};
use yoink::library::File;
use yoink::viewer::{Info, Light, State as Model, Status};

use crate::preview::{Previews, SEEK_STEP, open};
use crate::settings::Settings;
use crate::state::State;
use crate::tag_settings::{caption, check_row, heading};
use crate::theme;
use crate::video_view;
use crate::widgets::{button, filled_button};

/// metres to a unit, and its name
const UNITS: [(f32, &str); 4] = [(0.001, "mm"), (0.01, "cm"), (1.0, "m"), (0.0254, "in")];

/// what has been chosen for the 3d view
#[derive(Default)]
pub(crate) struct Tools {
    /// 0 textured, 1 clay, 2 uv checker
    pub(crate) mode: u8,
    pub(crate) wire: bool,
    pub(crate) grid: bool,
    pub(crate) stats: bool,
    /// a person beside the model, and its size in words
    pub(crate) real: bool,
    /// metres to a unit as chosen for this model, none while it is the file's
    unit: Option<f32>,
    /// the uv sheet is shown, of this one of the materials that have uvs
    pub(crate) sheet: Option<usize>,
    /// the clip was playing when its scrub bar was taken hold of
    resume: bool,
    /// the sky the viewer was last given
    lit: Option<String>,
    /// the light panel while it is open
    pub(crate) lights: Option<Lights>,
}

pub(crate) struct Lights {
    find: TextEdit,
    search: Latest<Vec<Arc<File>>>,
    /// every sky in the library, none while it is being gathered
    all: Option<Vec<Arc<File>>>,
    /// those the search field leaves
    shown: Arc<Vec<Arc<File>>>,
    // bumped when the list changes, for the virtual rows
    version: u64,
}

impl Tools {
    /// what was chosen for one model only, when another file is shown
    pub(crate) fn forget(&mut self, model_next: bool) {
        self.unit = None;
        self.sheet = None;
        self.resume = false;
        if !model_next {
            self.lights = None;
        }
    }
}

impl Lights {
    fn filter(&mut self) {
        let typed = self.find.text.to_lowercase();
        let words: Vec<&str> = typed.split_whitespace().collect();
        let all = self.all.iter().flatten();
        let found = all.filter(|f| {
            let name = f.name().to_lowercase();
            words.iter().all(|w| name.contains(w))
        });
        self.shown = Arc::new(found.cloned().collect());
        self.version += 1;
    }
}

/// an .hdr file, or an .exr file whose path says it is a sky
fn is_sky(path: &str) -> bool {
    const WORDS: [&str; 11] = [
        "hdri",
        "hdris",
        "hdr",
        "sky",
        "skies",
        "env",
        "environment",
        "pano",
        "panorama",
        "panoramas",
        "dome",
    ];
    match path.rsplit_once('.') {
        Some((_, ext)) if ext.eq_ignore_ascii_case("hdr") => true,
        Some((rest, ext)) if ext.eq_ignore_ascii_case("exr") => {
            let words: Vec<String> = rest
                .split(|c: char| !c.is_alphabetic())
                .filter(|w| !w.is_empty())
                .map(str::to_lowercase)
                .collect();
            words.iter().any(|w| WORDS.contains(&w.as_str()))
                || words
                    .windows(2)
                    .any(|w| w[0] == "studio" && (w[1] == "light" || w[1] == "lights"))
        }
        _ => false,
    }
}

// goes through the whole library, so not on the window's thread
fn skies(files: &[Arc<File>]) -> Vec<Arc<File>> {
    let found = files.iter().filter(|f| !f.missing && is_sky(&f.path));
    let mut found: Vec<Arc<File>> = found.cloned().collect();
    found.sort_by_cached_key(|f| f.name().to_lowercase());
    found
}

fn unit_at(unit: f32) -> Option<usize> {
    UNITS.iter().position(|u| (unit / u.0 - 1.0).abs() < 1e-3)
}

fn unit_name(unit: f32) -> String {
    unit_at(unit).map_or_else(|| format!("{unit:.4} m"), |i| UNITS[i].1.to_owned())
}

/// width, height and depth, given in metres
fn size_words(size: [f32; 3]) -> String {
    let small = size.iter().all(|v| *v < 1.0);
    let [w, h, d] = size.map(|v| {
        if small {
            format!("{:.1}", v * 100.0)
        } else {
            format!("{v:.2}")
        }
    });
    let unit = if small { "cm" } else { "m" };
    format!("{w} × {h} × {d} {unit}")
}

impl Previews {
    pub(crate) fn set_mode(&mut self, mode: u8) {
        self.tools.mode = mode;
        self.viewer.set_mode(mode);
    }

    fn toggle_wire(&mut self) {
        self.tools.wire = !self.tools.wire;
        self.viewer.set_wire(self.tools.wire);
    }

    fn toggle_grid(&mut self) {
        self.tools.grid = !self.tools.grid;
        self.viewer.set_grid(self.tools.grid);
    }

    fn toggle_sheet(&mut self) {
        self.tools.sheet = match self.tools.sheet {
            Some(_) => None,
            None => Some(0),
        };
        self.tools.lights = None;
        self.viewer.pause();
    }

    pub(crate) fn toggle_model(&mut self) {
        if self.viewer.status().playing {
            self.viewer.pause();
        } else {
            self.viewer.play();
        }
    }

    /// metres to a unit of the model
    fn metres(&self, info: &Info) -> f32 {
        self.tools.unit.or(info.unit).unwrap_or(1.0)
    }

    /// hands the viewer what is chosen, and takes in the list of skies
    pub(crate) fn sync_tools(&mut self, settings: &Settings) -> bool {
        if self.tools.lit != settings.light {
            self.tools.lit = settings.light.clone();
            self.viewer
                .set_sky(self.tools.lit.as_deref().map(Path::new));
        }
        self.viewer.set_spin(settings.light_turn);
        self.viewer.set_backdrop(settings.light_behind);
        let status = self.viewer.status();
        let large = self.large.is_some() && status.state == Model::Ready;
        let person = large && self.tools.real;
        self.viewer
            .set_person(person.then(|| self.metres(&status.info)));
        let sheet = self.tools.sheet.filter(|_| large);
        self.viewer
            .set_uvs(sheet.and_then(|i| status.info.uvs.get(i).copied()));
        let Some(lights) = &mut self.tools.lights else {
            return false;
        };
        let Some(found) = lights.search.take() else {
            return false;
        };
        lights.all = Some(found);
        lights.filter();
        true
    }
}

fn toggle_lights(s: &mut State) {
    let lib = s.lib.clone();
    let Some(p) = &mut s.previews else { return };
    if p.tools.lights.take().is_some() {
        return;
    }
    let search = Latest::new(p.wake.clone());
    search.request(lib, |lib| skies(&lib.files));
    p.tools.lights = Some(Lights {
        find: TextEdit::default(),
        search,
        all: None,
        shown: Arc::default(),
        version: 0,
    });
}

fn chip(key: &str, label: &str, on: bool) -> El {
    button(key, label)
        .h(theme::CHIP_H)
        .px(theme::CHIP_PAD)
        .fill(if on {
            theme::line_strong()
        } else {
            theme::control()
        })
        .child(
            text(label.to_owned())
                .font(theme::LABEL)
                .color(theme::text()),
        )
}

fn tool(key: &str, label: &str, on: bool, act: impl Fn(&mut Previews) + 'static) -> El {
    chip(key, label, on).on_press(move |s: &mut State| {
        if let Some(p) = &mut s.previews {
            act(p);
        }
    })
}

/// the chips along the top of the stage
pub(crate) fn bar(p: &Previews, file: &Arc<File>, large: bool, status: Option<&Status>) -> El {
    let outer = row().flex_wrap();
    let group = || row().gap(theme::GAP_TIGHT);
    let tools = &p.tools;
    let mut groups = Vec::new();
    let mut first = Vec::new();
    if !large {
        let file = file.clone();
        first.push(
            filled_button("open-large", "Full screen")
                .h(theme::CHIP_H)
                .on_press(move |s: &mut State| {
                    open(s, file.clone());
                }),
        );
    }
    let Some(status) = status else {
        return outer.gap(theme::GAP_TIGHT).children(first);
    };
    let sheet = large && tools.sheet.is_some();
    if !sheet {
        for (mode, key, label) in [
            (0u8, "view-textured", "Textured"),
            (1, "view-clay", "Clay"),
            (2, "view-checker", "Checker"),
        ] {
            let on = tools.mode == mode;
            first.push(tool(key, label, on, move |p| p.set_mode(mode)).checked(on));
        }
    }
    groups.push(first);
    if !sheet {
        let mut overlays = vec![
            tool("view-wire", "Wireframe", tools.wire, Previews::toggle_wire).checked(tools.wire),
            tool("view-grid", "Grid", tools.grid, Previews::toggle_grid).checked(tools.grid),
        ];
        if large {
            overlays.push(
                tool("view-real", "Real size", tools.real, |p| {
                    p.tools.real = !p.tools.real;
                })
                .checked(tools.real),
            );
        }
        groups.push(overlays);
    }
    let materials = status.info.uvs.len();
    if large && materials > 0 {
        let mut uvs = vec![tool("view-uvs", "UVs", sheet, Previews::toggle_sheet).checked(sheet)];
        if sheet && materials > 1 {
            let at = tools.sheet.unwrap_or(0);
            let words = format!("Material {} of {materials}", at + 1);
            uvs.push(tool("view-material", &words, false, move |p| {
                p.tools.sheet = Some((at + 1) % materials);
            }));
        }
        groups.push(uvs);
    }
    if large && !sheet {
        let open = tools.lights.is_some();
        groups.push(vec![
            chip("view-light", "Light", open)
                .checked(open)
                .on_press(toggle_lights),
        ]);
    }
    let shot = file.clone();
    let mut last = vec![
        tool("view-stats", "Stats", tools.stats, |p| {
            p.tools.stats = !p.tools.stats;
        })
        .checked(tools.stats),
        chip("view-screenshot", "Screenshot", false).on_press(move |s: &mut State| {
            let Some(p) = &mut s.previews else { return };
            let saved = p.save_screenshot(s.data_dir.as_deref(), &shot);
            p.said = Some(match saved {
                Ok(path) => format!("Screenshot saved to {path}"),
                Err(e) => e,
            });
        }),
    ];
    if !large && !status.info.clips.is_empty() {
        let words = if status.playing { "Pause" } else { "Play" };
        last.push(tool("view-play", words, false, Previews::toggle_model));
    }
    groups.push(last);
    if large {
        // a little room between the groups, which wrap whole
        outer
            .gap(theme::GAP)
            .children(groups.into_iter().map(|g| group().children(g)))
    } else {
        outer
            .gap(theme::GAP_TIGHT)
            .children(groups.into_iter().flatten())
    }
}

/// the model's size and the unit it was worked out with
pub(crate) fn real_size(p: &Previews, info: &Info) -> El {
    let unit = p.metres(info);
    let guess = p.tools.unit.is_none() && info.unit.is_none();
    let words = format!(
        "Unit: {}{}",
        unit_name(unit),
        if guess { " (guess)" } else { "" }
    );
    let next = UNITS[unit_at(unit).map_or(0, |i| (i + 1) % UNITS.len())].0;
    row()
        .key("real-size")
        .center()
        .gap(theme::GAP_TIGHT)
        .child(
            row()
                .key("model-size")
                .h(theme::CHIP_H)
                .px(theme::CHIP_PAD)
                .center()
                .radius(theme::RADIUS)
                .fill(theme::control())
                .child(
                    text(size_words(info.size.map(|v| v * unit)))
                        .font(theme::LABEL)
                        .color(theme::text()),
                ),
        )
        .child(tool("view-unit", &words, false, move |p| {
            p.tools.unit = Some(next);
        }))
}

fn pick(s: &mut State, path: Option<String>) {
    s.settings.light = path;
    s.save_settings();
    if let Some(p) = &mut s.previews {
        // the same one again is another try
        p.tools.lit = s.settings.light.clone();
        p.viewer.set_sky(p.tools.lit.as_deref().map(Path::new));
    }
}

// the virtual rows and the button in them go by the same key
fn light_key(file: Option<&Arc<File>>) -> String {
    file.map_or_else(|| "light-studio".into(), |f| format!("light-{}", f.path))
}

fn light_row(s: &State, file: Option<&Arc<File>>, current: Option<&str>) -> El {
    let path = file.map(|f| f.path.clone());
    let on = current == path.as_deref();
    let name = file.map_or("Studio", |f| f.name());
    // a plain square until there is a picture, the format's name would not fit
    let thumbs = s.thumbs.as_ref().zip(file.filter(|f| !f.missing));
    let picture = thumbs.and_then(|(t, f)| t.get(f, theme::LINK_THUMB as u32 * 2).picture);
    let mut square = el().radius(theme::RADIUS).fill(theme::control());
    if let Some((pixels, _)) = &picture {
        square = square.pixels_fit(pixels, SurfaceFit::Fit);
    }
    button(light_key(file), name)
        .checked(on)
        .w_full()
        .h(theme::LINK_ROW_H)
        .justify_start()
        .px(theme::GAP_TIGHT)
        .fill(if on {
            theme::line_strong()
        } else {
            theme::well()
        })
        .child(
            square
                .size(theme::LINK_THUMB, theme::LINK_THUMB)
                .shrink_by(0.0),
        )
        .child(
            text(name.to_owned())
                .w(0.0)
                .grow(1.0)
                .truncate_middle()
                .help_when_truncated(name.to_owned())
                .font(theme::LABEL)
                .color(theme::text()),
        )
        .on_press(move |s: &mut State| pick(s, path.clone()))
}

/// beside the stage while it is open
pub(crate) fn light_panel(s: &State, p: &Previews, status: &Status) -> Option<El> {
    let lights = p.tools.lights.as_ref()?;
    let kit = theme::kit();
    let failed = match &status.light {
        Light::Failed(reason) => Some(reason.clone()),
        _ => None,
    };
    // one that could not be read lights nothing
    let current = s.settings.light.clone().filter(|_| failed.is_none());
    let find = TextInput::new(&lights.find)
        .placeholder("Search HDRIs")
        .label("Search HDRIs")
        .width(None)
        .on_edit(|s: &mut State| {
            let p = s.previews.as_mut().unwrap();
            &mut p.tools.lights.as_mut().unwrap().find
        })
        .on_change(|s: &mut State, tx: &mut Tx| {
            let lights = s.previews.as_mut().and_then(|p| p.tools.lights.as_mut());
            if let Some(lights) = lights {
                lights.filter();
                tx.scroll_to_instant("light-scroll", 0.0, 0.0);
            }
        })
        .build(&kit)
        .key("light-find")
        .shrink_by(0.0);
    let shown = lights.shown.clone();
    let keys = shown.clone();
    let on = current.clone();
    let rows = col()
        .key("light-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            shown.len() + 1,
            theme::LINK_ROW_H,
            move |_: &State, i| {
                let file = i.checked_sub(1).and_then(|i| keys.get(i));
                light_key(file).into()
            },
            move |s: &State, i| {
                let file = i.checked_sub(1).and_then(|i| shown.get(i));
                light_row(s, file, on.as_deref())
            },
        )
        .virtual_rows_version(lights.version);
    let none = match &lights.all {
        None => Some("Looking for HDRIs"),
        Some(all) if all.is_empty() => Some("No HDRIs in your folders"),
        Some(_) if lights.shown.is_empty() => Some("No HDRIs match"),
        Some(_) => None,
    };
    let mut panel = col()
        .key("light-panel")
        .role("group")
        .label("Light")
        .w(theme::LIGHT_W)
        .h_full()
        .shrink_by(0.0)
        .gap(theme::GAP)
        .child(heading("Light"))
        .child(find)
        .child(
            col()
                .key("light-scroll")
                .w_full()
                .h(0.0)
                .grow(1.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(rows),
        );
    if let Some(words) = none {
        panel = panel.child(caption(words));
    }
    if status.light == Light::Loading && current.is_some() {
        panel = panel.child(caption("Loading the light"));
    }
    if let Some(reason) = failed {
        panel = panel.child(
            text(reason)
                .key("light-failed")
                .w_full()
                .wrap()
                .font(theme::CAPTION)
                .color(theme::danger()),
        );
    }
    if current.is_some() {
        let turn = s.settings.light_turn;
        let slider = Slider::new("light-turn", turn)
            .range(0.0..=360.0)
            .keyboard_step(5.0)
            .label("Turn")
            .hide_label()
            .fill()
            .on_change(|s: &mut State, v, done| {
                s.settings.light_turn = v;
                if done {
                    s.save_settings();
                }
            })
            .build(&kit);
        let behind = check_row(
            "light-behind",
            "Show behind the model",
            s.settings.light_behind,
            |s| {
                s.settings.light_behind = !s.settings.light_behind;
                s.save_settings();
            },
        );
        panel = panel
            .child(
                row()
                    .w_full()
                    .shrink_by(0.0)
                    .gap(theme::GAP)
                    .center_y()
                    .child(text("Turn").font(theme::LABEL).color(theme::text_dim()))
                    .child(row().w(0.0).grow(1.0).child(slider)),
            )
            .child(behind.justify_start());
    }
    Some(panel)
}

/// the bar under the stage that plays the model's animations
pub(crate) fn player(p: &Previews, status: &Status) -> [El; 2] {
    let (at, length) = (f64::from(status.time), f64::from(status.length));
    let track = video_view::track("anim-track", length, at)
        .on_drag(|s: &mut State, drag: &mut Drag, _: &mut Tx| {
            let Some(p) = &mut s.previews else { return };
            if drag.w <= 0.0 {
                return;
            }
            let status = p.viewer.status();
            if drag.phase == Phase::Down {
                p.tools.resume = status.playing;
                p.viewer.pause();
            }
            p.viewer
                .seek((drag.x / drag.w).clamp(0.0, 1.0) * status.length);
            if drag.phase == Phase::Up && std::mem::take(&mut p.tools.resume) {
                p.viewer.play();
            }
        })
        .on_key(|s: &mut State, ev: &KeyEvent, _: &mut Tx| {
            let by = match ev.key {
                Key::Left => -SEEK_STEP,
                Key::Right => SEEK_STEP,
                _ => return false,
            };
            let Some(p) = &s.previews else { return false };
            let status = p.viewer.status();
            p.viewer.seek(status.time + by * status.length);
            true
        });
    let playing = status.playing;
    let mut controls = row()
        .w_full()
        .shrink_by(0.0)
        .gap(theme::GAP)
        .center_y()
        .child(
            filled_button("view-play", if playing { "Pause" } else { "Play" })
                .w(theme::PLAY_W)
                .on_press(|s: &mut State| {
                    if let Some(p) = &mut s.previews {
                        p.toggle_model();
                    }
                }),
        );
    let clips = &p.viewer.status().info.clips;
    let count = clips.len();
    let name = clips.get(status.clip).map_or("", |c| c.0.as_str());
    let words = text(name.to_owned())
        .max_w(theme::TAG_CHIP_MAX_W)
        .truncate_middle()
        .help_when_truncated(name.to_owned())
        .font(theme::LABEL);
    if count > 1 {
        let next = (status.clip + 1) % count;
        let of = format!("{} of {count}", status.clip + 1);
        controls = controls.child(
            button("view-clip", &format!("Next clip, now {name}, {of}"))
                .h(theme::CHIP_H)
                .px(theme::CHIP_PAD)
                .fill(theme::control())
                .child(words.color(theme::text()))
                .child(text(of).font(theme::LABEL).color(theme::text_dim()))
                .on_press(move |s: &mut State| {
                    if let Some(p) = &s.previews {
                        p.viewer.set_clip(next);
                    }
                }),
        );
    } else {
        controls = controls.child(words.key("clip-name").color(theme::text_dim()));
    }
    let time = format!("{} / {}", video_view::clock(at), video_view::clock(length));
    [track, controls.child(video_view::words(time))]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skies_are_told_from_other_pictures_by_their_names() {
        for yes in [
            r"D:\a\anything.hdr",
            r"D:\a\ANY.HDR",
            r"D:\HDRIs\forest.exr",
            r"D:\a\sunset_sky_4k.exr",
            r"D:\Env\x.EXR",
            r"D:\a\Studio_Light-02.exr",
            r"D:\a\pano01.exr",
        ] {
            assert!(is_sky(yes), "{yes}");
        }
        for no in [
            r"D:\a\beauty_pass.exr",
            r"D:\skyscraper\wall.exr",
            r"D:\events\envelope.exr",
            r"D:\studio\lamp.exr",
            r"D:\sky\photo.png",
            r"D:\sky\readme",
        ] {
            assert!(!is_sky(no), "{no}");
        }
    }

    #[test]
    fn sizes_are_told_in_metres_or_centimetres() {
        assert_eq!(size_words([1.24, 0.8, 2.1]), "1.24 × 0.80 × 2.10 m");
        assert_eq!(size_words([0.24, 0.085, 0.03]), "24.0 × 8.5 × 3.0 cm");
        assert_eq!(unit_name(0.01), "cm");
        assert_eq!(unit_name(0.0254), "in");
        assert_eq!(unit_name(0.3048), "0.3048 m");
    }
}

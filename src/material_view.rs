//! the materials of the selection in the details, and the window that shows one on a sphere

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

use rune::{
    Drag, El, Key, KeyEvent, Phase, PointerButton, ScrollSpec, SurfaceFit, Tx, WheelEvent, col,
    row, spacer, text,
};
use yoink::materials::{self, Material, Role};
use yoink::viewer::{self, Viewer};

use crate::exporting::Target;
use crate::state::State;
use crate::theme;
use crate::widgets::{button, filled_button};

const ROWS: usize = 8;
/// what an arrow key turns or moves the sphere by, in logical px
const KEY_STEP: f32 = 20.0;

/// with the selection and library they were found for
type Found = (((usize, u64), usize), Arc<[Material]>);

#[derive(Default)]
pub struct Materials {
    found: RefCell<Option<Found>>,
    pub window: Option<Window>,
    /// draws the sphere instead of this program, for tests
    pub exe: Option<PathBuf>,
}

pub struct Window {
    pub material: Material,
    pub viewer: Viewer,
    // how much of the running drag has been passed on
    dragged: [f32; 2],
}

impl Materials {
    pub fn take_changed(&self) -> bool {
        self.window
            .as_ref()
            .is_some_and(|w| w.viewer.take_changed())
    }
}

impl State {
    /// remembered, so that the folder is not searched on every draw
    fn selected_materials(&self) -> Arc<[Material]> {
        let key = (self.selection.mark(), Arc::as_ptr(&self.lib) as usize);
        let mut found = self.materials.found.borrow_mut();
        if let Some((of, materials)) = &*found
            && *of == key
        {
            return materials.clone();
        }
        // one more than for_files takes, so that it can tell
        let picked: Vec<_> = self.selection.sample(501).into_iter().cloned().collect();
        let materials: Arc<[Material]> = materials::for_files(&self.lib, &picked).into();
        *found = Some((key, materials.clone()));
        materials
    }

    fn show_material(&mut self, material: Material) {
        let exe = self.materials.exe.clone();
        let exe = exe.or_else(|| std::env::current_exe().ok());
        let wake = self.waker.clone().unwrap_or_else(|| Arc::new(|| {}));
        let viewer = Viewer::new(exe.unwrap_or_default(), wake);
        viewer.open_material(&material);
        self.materials.window = Some(Window {
            material,
            viewer,
            dragged: [0.0; 2],
        });
    }

    pub fn close_material(&mut self) {
        self.materials.window = None;
    }

    fn set_directx(&mut self, directx: bool) {
        if let Some(window) = &mut self.materials.window
            && window.material.directx != directx
        {
            window.material.directx = directx;
            window.viewer.change_material(&window.material);
        }
    }

    // closes the window, so that what the export has to say can be seen
    fn send_shown(&mut self, target: Target) {
        if let Some(window) = self.materials.window.take() {
            self.send_materials(target, vec![window.material]);
        }
    }
}

fn role_words(role: Role) -> &'static str {
    match role {
        Role::Color => "colour",
        Role::Normal => "normal",
        Role::Roughness => "roughness",
        Role::Gloss => "gloss",
        Role::Metal => "metal",
        Role::Occlusion => "occlusion",
        Role::Orm => "occlusion + roughness + metal",
        Role::Rma => "roughness + metal + occlusion",
        Role::Mra => "metal + roughness + occlusion",
        Role::Height => "height",
        Role::Opacity => "opacity",
        Role::Emissive => "emissive",
        Role::Specular => "specular",
    }
}

fn capital(words: &str) -> String {
    let mut chars = words.chars();
    let first = chars.next().into_iter().flat_map(char::to_uppercase);
    first.chain(chars).collect()
}

fn map_words(material: &Material) -> String {
    let words: Vec<&str> = material.maps.iter().map(|m| role_words(m.role)).collect();
    capital(&words.join(", "))
}

fn caption(words: impl Into<String>) -> El {
    text(words.into())
        .font(theme::CAPTION)
        .color(theme::text_dim())
}

// one line, cut in the middle, all of it in a tooltip
fn line(words: String) -> El {
    text(words.clone())
        .w_full()
        .truncate_middle()
        .help_when_truncated(words)
        .font(theme::LABEL)
        .color(theme::text())
}

/// "To Blender" and "To Unreal" for `count` materials
fn send_buttons(s: &State, key: &str, count: usize, send: fn(&mut State, Target)) -> El {
    let what = match count {
        1 => "material".to_owned(),
        n => format!("{n} materials"),
    };
    let to = |name: &str, target: Target| {
        filled_button(format!("{key}-{name}"), &format!("To {name}"))
            .label(format!("Send {what} to {name}"))
            .grow(1.0)
            .on_press(move |s: &mut State| send(s, target.clone()))
    };
    let blender = !s.exporting.blenders.is_empty();
    row()
        .w_full()
        .shrink_by(0.0)
        .gap(theme::GAP)
        .children(blender.then(|| to("Blender", Target::Blender)))
        .child(to("Unreal", Target::Unreal))
}

// pressing it opens the sphere
fn material_row(i: usize, material: &Material) -> El {
    let words = map_words(material);
    let shown = material.clone();
    col()
        .key(format!("material-{i}"))
        .role("button")
        .label(format!("{}: {words}", material.name))
        .w_full()
        .shrink_by(0.0)
        .px(theme::GAP)
        .py(theme::GAP_TIGHT)
        .radius(theme::RADIUS)
        .fill(theme::control())
        .hover_fill(theme::hover())
        .focusable(true)
        .press_on_return()
        .focus_ring(theme::MARK_W, theme::MARK_W, theme::focus())
        .child(line(material.name.clone()))
        .child(caption(words).w_full().wrap())
        .on_press(move |s: &mut State| s.show_material(shown.clone()))
}

/// in the details, when the selection has any
pub fn section(s: &State) -> Option<El> {
    let materials = s.selected_materials();
    if materials.is_empty() {
        return None;
    }
    let heading = if materials.len() == 1 {
        "Material"
    } else {
        "Materials"
    };
    let rows = materials.iter().take(ROWS).enumerate();
    let more = materials.len().saturating_sub(ROWS);
    let send = |s: &mut State, target| {
        let materials = s.selected_materials().to_vec();
        s.send_materials(target, materials);
    };
    Some(
        col()
            .key("materials")
            .w_full()
            .shrink_by(0.0)
            .gap(theme::GAP_TIGHT)
            .child(text(heading).font(theme::SECTION).color(theme::text_dim()))
            .children(rows.map(|(i, m)| material_row(i, m)))
            .children((more > 0).then(|| caption(format!("and {more} more")).key("more-materials")))
            .child(send_buttons(s, "materials", materials.len(), send)),
    )
}

fn sphere(window: &Window) -> El {
    let status = window.viewer.status();
    let sphere = col()
        .key("material-sphere")
        .role("group")
        .label(format!("3D view of {}", window.material.name))
        .w(0.0)
        .grow(1.0)
        .h_full()
        .center()
        .radius(theme::RADIUS)
        .fill(theme::well())
        .focusable(true)
        .autofocus()
        .focus_ring(theme::MARK_W, -theme::MARK_W, theme::focus())
        .on_layout_tx(|s: &mut State, [_, _, w, h], tx: &mut Tx| {
            if let Some(window) = &s.materials.window {
                let scale = tx.scale();
                let size = [w, h].map(|v| (v * scale) as u32);
                window.viewer.resize(size[0], size[1], scale);
            }
        })
        .pointer_buttons([PointerButton::Middle])
        .on_drag(|s: &mut State, drag: &mut Drag, tx: &mut Tx| {
            let Some(window) = &mut s.materials.window else {
                return;
            };
            if drag.phase == Phase::Down {
                window.dragged = [0.0; 2];
            }
            let [dx, dy] = [drag.dx - window.dragged[0], drag.dy - window.dragged[1]];
            window.dragged = [drag.dx, drag.dy];
            if drag.press_mods.shift || tx.button() == PointerButton::Middle {
                window.viewer.pan(dx, dy);
            } else if [dx, dy] != [0.0; 2] {
                window.viewer.orbit(dx, dy);
            }
        })
        .on_wheel(|s: &mut State, wheel: WheelEvent, _: &mut Tx| {
            if let Some(window) = &s.materials.window {
                // a notch where there are notches, 100 points of trackpad as one
                window.viewer.zoom(wheel.ticks.unwrap_or(wheel.dy / 100.0));
            }
            true
        })
        .on_double_press(|s: &mut State| {
            if let Some(window) = &s.materials.window {
                window.viewer.reset();
            }
        })
        .on_key(|s: &mut State, ev: &KeyEvent, _: &mut Tx| {
            let Some(window) = &s.materials.window else {
                return false;
            };
            let [x, y] = match &ev.key {
                Key::Left => [-KEY_STEP, 0.0],
                Key::Right => [KEY_STEP, 0.0],
                Key::Up => [0.0, -KEY_STEP],
                Key::Down => [0.0, KEY_STEP],
                Key::Text(t) if t == "+" || t == "=" => {
                    window.viewer.zoom(1.0);
                    return true;
                }
                Key::Text(t) if t == "-" => {
                    window.viewer.zoom(-1.0);
                    return true;
                }
                Key::Text(t) if t == "0" => {
                    window.viewer.reset();
                    return true;
                }
                _ => return false,
            };
            if ev.mods.shift {
                window.viewer.pan(x, y);
            } else {
                window.viewer.orbit(x, y);
            }
            true
        });
    match status.state {
        viewer::State::Ready => sphere.pixels_fit(&status.picture, SurfaceFit::Fit),
        viewer::State::Failed(reason) => {
            sphere.child(caption(reason).max_w_full().px(theme::GAP).wrap())
        }
        _ => sphere.child(caption("Loading")),
    }
}

fn map_list(material: &Material) -> El {
    let maps = material.maps.iter().map(|map| {
        let file = map.path.file_name().unwrap_or_default().to_string_lossy();
        let hidden = matches!(map.role, Role::Height | Role::Specular);
        col()
            .w_full()
            .shrink_by(0.0)
            .child(
                row()
                    .w_full()
                    .gap(theme::GAP)
                    .child(caption(capital(role_words(map.role))))
                    .child(spacer())
                    .children(hidden.then(|| caption("not shown here"))),
            )
            .child(line(file.into_owned()))
    });
    col()
        .key("material-maps")
        .w_full()
        .h(0.0)
        .grow(1.0)
        .gap(theme::GAP)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .children(maps)
}

fn normal_switch(directx: bool) -> El {
    let mut group = row()
        .key("normal-map")
        .role("radiogroup")
        .label("Normal map")
        .radius(theme::RADIUS)
        .fill(theme::control())
        .focus_group();
    for (name, value) in [("OpenGL", false), ("DirectX", true)] {
        let on = directx == value;
        let choice = button(name, name)
            .role("radio")
            .checked(on)
            .child(text(name).font(theme::LABEL).color(if on {
                theme::window()
            } else {
                theme::text()
            }))
            .on_press(move |s: &mut State| s.set_directx(value));
        // white when on, as the filter chips are
        group = group.child(if on {
            choice.fill(theme::text()).hover_fill(theme::text())
        } else {
            choice
        });
    }
    row()
        .w_full()
        .shrink_by(0.0)
        .gap(theme::GAP)
        .center_y()
        .child(caption("Normal map"))
        .child(spacer())
        .child(group)
}

pub fn overlay(s: &State) -> Option<El> {
    let window = s.materials.window.as_ref()?;
    let material = &window.material;
    let header = row()
        .w_full()
        .shrink_by(0.0)
        .gap(theme::GAP)
        .center_y()
        .child(
            col()
                .w(0.0)
                .grow(1.0)
                .child(line(material.name.clone()).font(theme::TITLE)),
        )
        .child(filled_button("material-close", "Close").on_press(State::close_material));
    let has_normal = material.maps.iter().any(|m| m.role == Role::Normal);
    let side = col()
        .w(theme::MATERIAL_SIDE_W)
        .shrink_by(0.0)
        .h_full()
        .gap(theme::GAP_WIDE)
        .child(map_list(material))
        .children(has_normal.then(|| normal_switch(material.directx)))
        .child(send_buttons(s, "window", 1, State::send_shown));
    let dialog = col()
        .key("material-dialog")
        .role("dialog")
        .label(material.name.clone())
        .modal(true, State::close_material)
        .w_full()
        .h_full()
        .max_w(theme::MATERIAL_W)
        .max_h(theme::MATERIAL_H)
        .padding(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .radius(theme::RADIUS_TILE)
        .fill(theme::panel())
        .border(theme::LINE_W, theme::line())
        .child(header)
        .child(
            row()
                .w_full()
                .h(0.0)
                .grow(1.0)
                .gap(theme::GAP_WIDE)
                .child(sphere(window))
                .child(side),
        );
    Some(
        col()
            .key("material-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(theme::scrim())
            .padding(theme::MATERIAL_MARGIN)
            .center()
            .child(dialog),
    )
}

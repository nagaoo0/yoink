//! quick search: a small window on top of any program, to find a file and drag it there

use std::sync::Arc;

use rune::{
    Align, AppHandle, Color, Cx, DisplayTarget, DragItem, DragOutcome, El, GrowthSpec, Key,
    KeyEvent, Latest, OverlayPlacement, ScreenEdge, ScrollSpec, SharedWindowSpec, Shortcut,
    ShortcutError, ShortcutId, TextEdit, Tx, WindowHandle, WindowOptions, col, el, icon, row,
    spacer, text,
};
use rune_kit::glyphs::WARNING;
use rune_kit::{Kit, ShortcutRecorder, ShortcutRecorderState, TextInput};
use yoink::library::{File, Library, Query};

use crate::format::{grouped, size_label};
use crate::list::small_thumbnail;
use crate::state::{State, parent_folder};
use crate::tag_settings::{caption, heading};
use crate::widgets::{hline, note};
use crate::{drag_picture, theme};

const DEFAULT_SHORTCUT: &str = "super+shift+y";
// more than anyone scrolls through
const SHOWN: usize = 200;

#[derive(Default)]
pub struct Quick {
    pub query: TextEdit,
    pub hits: Vec<Arc<File>>,
    pub total: usize,
    pub picked: usize,
    pub search: Latest<(Vec<Arc<File>>, usize)>,
    // bumped whenever hits are replaced, so the rows re-read their keys
    version: u64,
    window: Option<WindowHandle>,
    app: Option<AppHandle<State>>,
    shortcut: Option<ShortcutId>,
    recorder: ShortcutRecorderState,
    pub open: bool,
    pub focused: bool,
    pub dragging: bool,
}

/// the window, hidden until asked for
pub fn window() -> SharedWindowSpec<State> {
    let options = WindowOptions::default()
        .visible(false)
        .borderless(true)
        .always_on_top(true)
        .resizable(false)
        .min_size((0.0, 0.0))
        .windows(|w| w.skip_taskbar(true).undecorated_shadow(true));
    let size = (theme::QUICK_W, theme::QUICK_H);
    SharedWindowSpec::new("quick", "Yoink quick search", size, view)
        .options(options)
        .keep_running()
        .on_focus(State::quick_focus)
}

/// what the setting stands for: none saved is the default, empty is off
pub fn shortcut(saved: &Option<String>) -> Option<Shortcut> {
    saved.as_deref().unwrap_or(DEFAULT_SHORTCUT).parse().ok()
}

// the whole library, whatever the main window is showing
fn first(lib: &Library, query: &Query) -> (Vec<Arc<File>>, usize) {
    let mut files = lib.search(query).files;
    let total = files.len();
    files.truncate(SHOWN);
    files.shrink_to_fit();
    (files, total)
}

impl State {
    pub fn start_quick(&mut self, window: WindowHandle, app: AppHandle<State>) {
        self.quick.window = Some(window);
        self.quick.app = Some(app);
        self.apply_quick_shortcut();
    }

    /// started again: rune alone would bring back the window hidden last, which can be this one
    pub fn reopen(&mut self) -> bool {
        self.opened_again();
        let Some(app) = &self.quick.app else {
            return false;
        };
        app.open();
        true
    }

    /// registers what the settings say, at start and after they are reset
    pub fn apply_quick_shortcut(&mut self) {
        let wanted = shortcut(&self.settings.quick_shortcut);
        self.quick.recorder = ShortcutRecorderState::new(wanted.clone());
        if self.quick.app.is_none() {
            return;
        }
        // the same keys can't be registered twice
        let released = self.register_quick(None);
        if released
            .and_then(|()| self.register_quick(wanted.as_ref()))
            .is_err()
        {
            self.quick.recorder.mark_unregistered();
            self.error = Some(
                "The quick search shortcut is used by another program. You can change it in Settings."
                    .into(),
            );
        }
    }

    // the new one first, so that a refusal leaves the old one working
    fn register_quick(&mut self, next: Option<&Shortcut>) -> Result<(), ShortcutError> {
        let app = self.quick.app.as_ref().ok_or(ShortcutError::NotRunning)?;
        let new = next
            .map(|keys| app.register_shortcut(keys.clone(), |s, _| s.toggle_quick()))
            .transpose()?;
        if let Some(old) = self.quick.shortcut
            && let Err(error) = app.unregister_shortcut(old)
        {
            if let Some(new) = new {
                app.unregister_shortcut(new)?;
            }
            return Err(error);
        }
        self.quick.shortcut = new;
        Ok(())
    }

    fn set_quick_shortcut(&mut self, next: Option<&Shortcut>) -> Result<(), ShortcutError> {
        self.register_quick(next)?;
        self.settings.quick_shortcut = Some(next.map_or_else(String::new, Shortcut::to_string));
        self.save_settings();
        Ok(())
    }

    pub fn toggle_quick(&mut self) {
        // a drag that never ended must not keep it from opening
        if self.quick.open && !self.quick.dragging {
            self.close_quick();
        } else {
            self.open_quick();
        }
    }

    pub fn open_quick(&mut self) {
        self.quick.open = true;
        self.quick.dragging = false;
        self.quick.picked = 0;
        let end = self.quick.query.text.len();
        self.quick.query.set_selection(0, end);
        self.quick_search();
        if let Some(window) = &self.quick.window {
            window.set_concealed(false);
            window.place(
                DisplayTarget::UnderPointer,
                OverlayPlacement::Edge {
                    edge: ScreenEdge::Top,
                    margin: theme::QUICK_TOP,
                    align: Align::Center,
                    inset: 0.0,
                },
            );
            window.open();
        }
    }

    pub fn close_quick(&mut self) {
        if !std::mem::take(&mut self.quick.open) {
            return;
        }
        self.quick.dragging = false;
        if let Some(window) = &self.quick.window {
            window.hide();
        }
        // as closing to the tray does
        if self.background.hidden()
            && let Some(thumbs) = &self.thumbs
        {
            thumbs.forget();
        }
    }

    pub fn quick_focus(&mut self, focused: bool, tx: &mut Tx) {
        self.quick.focused = focused;
        if focused {
            tx.focus("quick-search", false);
            tx.scroll_to_instant("quick-rows", 0.0, 0.0);
        } else if !self.quick.dragging {
            self.close_quick();
        }
    }

    fn quick_query(&self) -> Query {
        Query {
            text: self.quick.query.text.clone(),
            tags: self.lists.tags.clone(),
            hidden_extensions: self.settings.hidden_extensions.clone(),
            hidden: self.git.hidden.clone(),
            synonyms: self.synonyms.clone(),
            ..Query::default()
        }
    }

    fn quick_search(&mut self) {
        // everything would be listed, which is far too much
        if self.quick.query.text.trim().is_empty() {
            self.quick.search.cancel();
            self.quick_show((Vec::new(), 0));
            return;
        }
        self.hold_thumbs();
        let input = (self.lib.clone(), self.quick_query());
        self.quick
            .search
            .request(input, |(lib, query)| first(&lib, &query));
    }

    fn quick_show(&mut self, (hits, total): (Vec<Arc<File>>, usize)) {
        self.quick.picked = self.quick.picked.min(hits.len().saturating_sub(1));
        self.quick.hits = hits;
        self.quick.total = total;
        self.quick.version += 1;
    }

    pub fn quick_poll(&mut self) -> bool {
        let found = self.quick.search.take();
        let landed = found.is_some();
        if let Some(found) = found {
            self.quick_show(found);
        }
        landed
    }

    fn quick_step(&mut self, step: isize, tx: &mut Tx) {
        let last = self.quick.hits.len().saturating_sub(1);
        self.quick.picked = self.quick.picked.saturating_add_signed(step).min(last);
        if let Some(file) = self.quick.hits.get(self.quick.picked) {
            tx.scroll_into_view(file.path.as_str());
        }
    }

    // the picked file in explorer
    fn quick_reveal(&mut self, tx: &mut Tx) {
        // until a search lands the rows are still those of the last one
        if self.quick.search.is_busy() {
            return;
        }
        let Some(file) = self.quick.hits.get(self.quick.picked) else {
            return;
        };
        if file.missing {
            return;
        }
        if let Err(e) = tx.reveal_path(yoink::packed::container(&file.path)) {
            self.error = Some(format!("Could not open Explorer: {e}"));
        }
        self.close_quick();
    }

    /// the one file, to be copied only: these are the user's originals
    pub fn quick_drag(&self, path: &str, scale: f32) -> Option<DragItem> {
        let file = self.quick.hits.iter().find(|f| f.path == path)?;
        if file.missing {
            return None;
        }
        let item = self
            .drag_files(&[path.to_owned()])
            .into_iter()
            .fold(DragItem::new(), DragItem::file);
        if item.paths().is_empty() {
            return None;
        }
        Some(match drag_picture::stack(self, path, 1, scale) {
            Some(picture) => item.image(picture),
            None => item,
        })
    }

    pub fn quick_drag_start(&mut self) {
        self.quick.dragging = true;
        // out of the way, so that the program below can take the drop
        if let Some(window) = &self.quick.window {
            window.set_concealed(true);
        }
    }

    pub fn quick_drag_end(&mut self, outcome: DragOutcome, tx: &mut Tx) {
        self.quick.dragging = false;
        let taken = matches!(
            outcome,
            DragOutcome::Copied | DragOutcome::Moved | DragOutcome::Linked
        );
        if taken || !self.quick.focused {
            // still concealed, or it would flash before it hides
            self.close_quick();
            return;
        }
        if let Some(window) = &self.quick.window {
            window.set_concealed(false);
        }
        // pressing the row took the keys from the field
        tx.focus("quick-search", false);
    }
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let kit = theme::kit();
    let scale = cx.env().scale;
    let search = TextInput::new(&s.quick.query)
        .placeholder("Search files")
        .label("Search")
        .width(None)
        .on_edit(|s: &mut State| &mut s.quick.query)
        .on_change(|s: &mut State, tx| {
            s.quick.picked = 0;
            tx.scroll_to_instant("quick-rows", 0.0, 0.0);
            s.quick_search();
        })
        .build(&kit)
        .key("quick-search")
        .h(theme::SEARCH_H)
        .on_mount(|_: &mut State, tx: &mut Tx| tx.focus("quick-search", false));
    col()
        .w_full()
        .h_full()
        .fill(theme::window())
        .border(theme::LINE_W, theme::line_strong())
        .padding(theme::LINE_W)
        .on_key_preview(|s: &mut State, ev: &KeyEvent, tx| {
            match ev.key {
                Key::Up => s.quick_step(-1, tx),
                Key::Down => s.quick_step(1, tx),
                Key::Enter => s.quick_reveal(tx),
                Key::Escape => s.close_quick(),
                _ => return false,
            }
            true
        })
        .child(
            row()
                .w_full()
                .h(theme::TOPBAR_H)
                .shrink_by(0.0)
                .px(theme::GAP_WIDE)
                .center_y()
                .fill(theme::panel())
                .child(row().w(0.0).grow(1.0).child(search)),
        )
        .child(hline())
        .child(results(s, scale))
        .child(hline())
        .child(footer(s))
}

fn results(s: &State, scale: f32) -> El {
    let text = s.quick.query.text.trim();
    if text.is_empty() {
        return note("Search all your files".into(), "");
    }
    if s.quick.hits.is_empty() {
        return if s.quick.search.is_busy() {
            col().w_full().grow(1.0)
        } else {
            note(format!("No files match \"{text}\""), "Check the spelling.")
        };
    }
    let rows = col()
        .key("quick-list")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            s.quick.hits.len(),
            theme::QUICK_ROW_H,
            |s: &State, i| s.quick.hits[i].path.as_str().into(),
            move |s: &State, i| item(s, i, scale),
        )
        .virtual_rows_version(s.quick.version);
    col()
        .key("quick-rows")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(theme::GAP)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(rows)
}

fn item(s: &State, i: usize, scale: f32) -> El {
    let file = &s.quick.hits[i];
    let on = i == s.quick.picked;
    let line = |words: String, color: Color| {
        text(words)
            .w_full()
            .truncate_middle()
            .font(theme::LABEL)
            .color(color)
    };
    let folder = parent_folder(&file.path).unwrap_or_default();
    let dim = theme::text_dim();
    let size = row()
        .w(theme::COLUMN_SIZE_W)
        .shrink_by(0.0)
        .gap(theme::GAP_TIGHT)
        .center_y()
        .justify_end();
    let size = if file.missing {
        size.child(icon(&WARNING, theme::ICON_SMALL).color(theme::danger()))
            .child(text("Missing").font(theme::LABEL).color(theme::danger()))
    } else {
        size.child(text(size_label(file.size)).font(theme::LABEL).color(dim))
    };
    let (pressed, opened) = (i, i);
    let (drag, name) = (file.path.clone(), file.name().to_owned());
    let mut item = row()
        .w_full()
        .h(theme::QUICK_ROW_H)
        .px(theme::GAP)
        .gap(theme::GAP)
        .center_y()
        .radius(theme::RADIUS)
        .fill(if on {
            theme::selected()
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if on {
            theme::selected()
        } else {
            theme::panel()
        })
        .role("button")
        .label(name.clone())
        .a11y_selected(on)
        .child(small_thumbnail(s, file, theme::QUICK_THUMB, scale))
        .child(
            col()
                .w(0.0)
                .grow(1.0)
                .min_w(0.0)
                .child(line(name, theme::text()))
                .child(line(folder, dim).font(theme::CAPTION)),
        )
        .child(
            text(file.extension().to_uppercase())
                .shrink_by(0.0)
                .font(theme::LABEL)
                .color(theme::kind_color(file.kind)),
        )
        .child(size)
        // the field keeps the keys
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.quick.picked = pressed;
            tx.focus("quick-search", false);
        })
        .on_double_press(move |s: &mut State, tx: &mut Tx| {
            s.quick.picked = opened;
            s.quick_reveal(tx);
        })
        .drag_out(move |s: &State| s.quick_drag(&drag, scale))
        .on_drag_start(|s: &mut State, _| s.quick_drag_start())
        .on_drag_end(|s: &mut State, outcome, tx: &mut Tx| s.quick_drag_end(outcome, tx));
    if on {
        item = item.child(
            el().pin(Some(0.0), Some(0.0), None, Some(0.0))
                .w(theme::MARK_W)
                .fill(theme::accent())
                .a11y_hidden(),
        );
    }
    item
}

fn footer(s: &State) -> El {
    let (shown, total) = (s.quick.hits.len(), s.quick.total);
    let count = match total {
        0 => String::new(),
        1 => "1 file".into(),
        _ if total > shown => format!("{} of {} files", grouped(shown), grouped(total)),
        _ => format!("{} files", grouped(total)),
    };
    let line = |words: String| {
        text(words)
            .shrink()
            .min_w(0.0)
            .truncate()
            .font(theme::CAPTION)
            .color(theme::text_dim())
    };
    row()
        .w_full()
        .h(theme::STATUS_H)
        .shrink_by(0.0)
        .px(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .center_y()
        .fill(theme::panel())
        .child(line(count))
        .child(spacer())
        .child(line(
            "Drag a file into any program. Enter shows it in Explorer, Esc closes.".into(),
        ))
}

/// its part of the settings window
pub fn settings_part(s: &State, kit: &Kit) -> El {
    let recorder =
        ShortcutRecorder::new("set-quick-shortcut", &s.quick.recorder, |s: &mut State| {
            &mut s.quick.recorder
        })
        .label("Quick search shortcut")
        .on_change(|s: &mut State, next, _| s.set_quick_shortcut(next))
        .build(kit);
    col()
        .w_full()
        .gap(theme::GAP)
        .child(heading("Quick search").key("quick-heading"))
        .child(
            caption(
                "Works in any program. Press the box and then the new keys. Backspace turns it off. Applies right away, without Save.",
            )
            .key("quick-help"),
        )
        .child(recorder)
}

/// the demo library with a search typed
pub fn scene(s: &mut State) {
    crate::demo::demo(s);
    s.quick.query = TextEdit::new("knight");
    let found = first(&s.lib, &s.quick_query());
    s.quick_show(found);
    s.quick.open = true;
}

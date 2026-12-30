//! the window's side of smart stacks: opening, closing and what shows on a tile

use std::collections::HashSet;
use std::sync::Arc;

use rune::{El, Icon, Key, KeyEvent, Tx, col, icon, text};
use rune_kit::glyphs::{CHEVRON_LEFT, CHEVRON_RIGHT};
use yoink::library::File;
use yoink::stacks::{Stack, Stacks};

use crate::state::State;
use crate::theme;
use crate::widgets::button;

pub(crate) static STACK: Icon = Icon {
    name: "yoink-stack",
    view: 14.0,
    body: r#"<path d="M4 1h6v1.5H4zM2.5 4h9v1.5h-9zM1 7h12v6H1z" fill="currentColor"/>"#,
};

impl State {
    /// the git filter is applied after the search, so it goes without stacks
    pub fn wants_stacks(&self) -> bool {
        !self.settings.stacks_off && self.git_filter.is_none()
    }

    /// takes in the stacks of new hits and opens those that were open
    pub fn show_stacks(&mut self, stacks: Stacks) {
        let old = std::mem::replace(&mut self.browse.stacks, stacks);
        crate::state::free_later(old);
        let inside = self.browse.stacks.iter().map(|s| s.files.len() - 1);
        self.browse.found = self.hits.len() + inside.sum::<usize>();
        // a file on its way to being shown must not be inside a closed one
        if let Some(path) = &self.related.reveal
            && let Some(stack) = holding(&self.browse.stacks, path)
        {
            self.browse.open_stacks.insert(stack.key);
        }
        // from the last, so that the places before stay right
        for stack in self.browse.stacks.iter().rev() {
            if self.browse.open_stacks.contains(&stack.key) {
                let after = stack.at + 1;
                self.hits
                    .splice(after..after, stack.files[1..].iter().cloned());
            }
        }
    }

    /// the files that are in a closed stack and so not listed
    pub fn hidden_files(&self) -> usize {
        self.browse.found.saturating_sub(self.hits.len())
    }

    /// the listed files and those inside closed stacks
    pub fn shown_files(&self) -> impl Iterator<Item = &Arc<File>> {
        let closed = self
            .browse
            .stacks
            .iter()
            .filter(|s| !self.browse.open_stacks.contains(&s.key));
        self.hits.iter().chain(closed.flat_map(|s| &s.files[1..]))
    }

    pub fn in_open_stack(&self, file: &Arc<File>) -> bool {
        let stack = self.browse.stacks.get(file);
        stack.is_some_and(|s| self.browse.open_stacks.contains(&s.key))
    }

    /// opens or closes the stack this file is in
    pub fn toggle_stack(&mut self, file: &Arc<File>) {
        let Some(stack) = self.browse.stacks.get(file) else {
            return;
        };
        let front = &stack.files[0];
        let Some(at) = self.hits.iter().position(|f| Arc::ptr_eq(f, front)) else {
            return;
        };
        let inside = at + 1..at + stack.files.len();
        if self.browse.open_stacks.insert(stack.key) {
            self.hits
                .splice(at + 1..at + 1, stack.files[1..].iter().cloned());
            return;
        }
        self.browse.open_stacks.remove(&stack.key);
        self.hits.drain(inside);
        let hidden = &stack.files[1..];
        self.selection.fold(hidden, front);
        if hidden.iter().any(|f| Some(&f.path) == self.cursor.as_ref()) {
            self.cursor = Some(front.path.clone());
            self.browse.cursor_at = at;
        }
    }

    /// opens the stack of this file if that is what keeps it from being listed
    pub fn unhide(&mut self, path: &str) {
        let hidden = holding(&self.browse.stacks, path)
            .filter(|s| !self.browse.open_stacks.contains(&s.key) && s.files[0].path != path);
        if let Some(file) = hidden.map(|s| s.files[0].clone()) {
            self.toggle_stack(&file);
        }
    }

    /// what enter and a double press do: a closed stack opens, and so does a zip
    pub fn open_selected(&mut self, tx: &mut Tx) {
        let closed = self.selection.single().filter(|f| {
            let stack = self.browse.stacks.get(f);
            stack.is_some_and(|s| Arc::ptr_eq(&s.files[0], f)) && !self.in_open_stack(f)
        });
        match closed.cloned() {
            Some(file) => self.toggle_stack(&file),
            None => self.open_file(tx),
        }
    }

    /// the stacks with a selected file in them, one for each such file
    pub fn selected_stacks(&self) -> impl Iterator<Item = &Stack> {
        self.selection
            .iter()
            .filter_map(|f| self.browse.stacks.get(f))
    }

    pub fn select_whole_stacks(&mut self) {
        let keys: HashSet<u64> = self.selected_stacks().map(|s| s.key).collect();
        for stack in self.browse.stacks.iter().filter(|s| keys.contains(&s.key)) {
            self.selection.all(&stack.files);
        }
    }

    pub fn toggle_stacking(&mut self) {
        self.settings.stacks_off = !self.settings.stacks_off;
        self.save_settings();
        self.query_changed();
    }
}

fn holding<'a>(stacks: &'a Stacks, path: &str) -> Option<&'a Stack> {
    stacks
        .iter()
        .find(|s| s.files.iter().any(|f| f.path == path))
}

/// the button in the path bar
pub fn switch(s: &State) -> El {
    let on = !s.settings.stacks_off;
    let name = "Stack versions, LODs and texture sizes";
    button("stacks", name)
        .checked(on)
        .w(theme::BUTTON_H)
        .px(0.0)
        .help(name)
        .fill(if on { theme::hover() } else { theme::control() })
        .child(icon(&STACK, theme::ICON).color(if on { theme::text() } else { theme::text_dim() }))
        .on_press(State::toggle_stacking)
}

/// on the front file of a stack: how many there are, and the way to open or close it
pub fn badge(s: &State, file: &Arc<File>) -> Option<El> {
    let stack = s.browse.stacks.get(file)?;
    if !Arc::ptr_eq(&stack.files[0], file) {
        return None;
    }
    let (verb, chevron) = if s.browse.open_stacks.contains(&stack.key) {
        ("Close", &CHEVRON_LEFT)
    } else {
        ("Open", &CHEVRON_RIGHT)
    };
    let label = stack.label();
    let name = format!("{verb} stack, {label}");
    let (file, entered) = (file.clone(), file.clone());
    let badge = button(format!("stack-{}", file.path), &name)
        .h(theme::BADGE_H)
        .px(theme::GAP_TIGHT)
        .gap(0.0)
        .fill(theme::panel())
        .border(theme::LINE_W, theme::line_strong())
        .child(text(label).font(theme::CAPTION).color(theme::text()))
        .child(icon(chevron, theme::ICON_SMALL).color(theme::text_dim()))
        .on_press(move |s: &mut State| s.toggle_stack(&file))
        // or the tile takes enter before the button does
        .on_key(move |s: &mut State, ev: &KeyEvent, _| {
            let enter = ev.key == Key::Enter;
            if enter {
                s.toggle_stack(&entered);
            }
            enter
        })
        // or two quick presses would reach the tile as a double press
        .on_double_press(|_: &mut State| {});
    Some(badge)
}

/// the thumbnail of a closed stack sits a little lower, with two plates showing above it
pub fn plates(s: &State, file: &Arc<File>, thumb: El, side: f32) -> El {
    let closed = s.browse.stacks.get(file).is_some() && !s.in_open_stack(file);
    if !closed {
        return thumb;
    }
    let step = theme::PLATE_H + theme::PLATE_GAP;
    let plate = |inset: f32| {
        col()
            .w(side - 2.0 * inset)
            .h(theme::PLATE_H)
            .shrink_by(0.0)
            .fill(theme::line_strong())
    };
    col()
        .size(side, side)
        .shrink_by(0.0)
        .center_y()
        .gap(theme::PLATE_GAP)
        .child(plate(2.0 * theme::PLATE_INSET))
        .child(plate(theme::PLATE_INSET))
        .child(thumb.h(side - 2.0 * step))
}

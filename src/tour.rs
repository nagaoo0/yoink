//! the tour of the window: at the first start, and again whenever it is asked for

use rune::{Align, Cx, El, Key, KeyEvent, Side, Tx, col, el, row, spacer, text};

use crate::state::State;
use crate::theme;
use crate::widgets::filled_button;

struct Step {
    /// key of the element it points at
    at: &'static str,
    /// where the card goes, or in the corner of the window
    side: Option<Side>,
    title: &'static str,
    words: &'static str,
}

// the first is only for an empty library and goes once there is a folder
const STEPS: [Step; 7] = [
    Step {
        at: "add-first-folder",
        side: Some(Side::Bottom),
        title: "Welcome to Yoink",
        words: "Start with a folder where you keep your assets. The tour goes on once it is added.",
    },
    Step {
        at: "search",
        side: Some(Side::Bottom),
        title: "Find any file",
        words: "Type part of a name, a folder or a tag. Small typos are fine.",
    },
    Step {
        at: "filters",
        side: Some(Side::Bottom),
        title: "Narrow it down",
        words: "Show only models, textures or another type. Press several to combine them.",
    },
    Step {
        at: "grid-area",
        side: None,
        title: "Look before you open",
        words: "Rest the pointer on a model, sound or video to play it. Select a file and press Space to see it large.",
    },
    Step {
        at: "section-2",
        side: Some(Side::Right),
        title: "Collect what belongs together",
        words: "Make a collection and drag files onto it. They stay where they are on disk.",
    },
    Step {
        at: "details",
        side: Some(Side::Left),
        title: "Send files where you need them",
        words: "Select files to see their details and the Export button here. You can also drag files straight into another program.",
    },
    Step {
        at: "open-commands",
        side: Some(Side::Bottom),
        title: "Everything else is in here",
        words: "Press Ctrl+K and type what you want to do. \"Take the tour\" is there too. Closing the window keeps Yoink in the tray.",
    },
];

#[derive(Default)]
pub struct Tour {
    /// this launch has yet to see whether the library is empty
    pub due: bool,
    pub step: Option<usize>,
}

impl State {
    pub fn start_tour(&mut self) {
        self.tour_step(usize::from(!self.lib.roots.is_empty()));
    }

    fn tour_step(&mut self, step: usize) {
        if STEPS[step].at == "details" {
            self.details_open = Some(true);
        }
        self.tour.step = Some(step);
    }

    pub fn end_tour(&mut self) {
        self.tour.step = None;
        self.settings.toured = true;
        self.save_settings();
    }

    pub fn poll_tour(&mut self) -> bool {
        let empty = self.lib.roots.is_empty();
        if self.tour.due && self.loaded && !self.intro.on() {
            self.tour.due = false;
            if empty {
                self.start_tour();
                return true;
            }
        }
        if self.tour.step == Some(0) && !empty {
            self.tour_step(1);
            return true;
        }
        false
    }
}

#[cfg(test)]
pub fn title(s: &State) -> Option<&'static str> {
    s.tour.step.map(|i| STEPS[i].title)
}

/// beside what it is about, with the window still usable behind it
pub fn overlay(s: &State, cx: &Cx<State>) -> Vec<El> {
    let Some(i) = s.tour.step else {
        return Vec::new();
    };
    let step = &STEPS[i];
    let last = STEPS.len() - 1;
    let mut buttons = row().w_full().gap(theme::GAP).center_y();
    if i > 0 {
        buttons = buttons.child(
            text(format!("{i} of {last}"))
                .font(theme::CAPTION)
                .color(theme::text_dim()),
        );
    }
    buttons = buttons.child(spacer());
    if i < last {
        buttons = buttons.child(filled_button("tour-skip", "Skip tour").on_press(State::end_tour));
    }
    if i > 1 {
        buttons = buttons.child(filled_button("tour-back", "Back").on_press(
            move |s: &mut State, tx: &mut Tx| {
                tx.instant();
                s.tour_step(i - 1);
            },
        ));
    }
    if i > 0 {
        let label = if i < last { "Next" } else { "Done" };
        let next = filled_button("tour-next", label)
            .on_mount(|_: &mut State, tx: &mut Tx| tx.focus("tour-next", false))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.instant();
                if i < last {
                    s.tour_step(i + 1);
                } else {
                    s.end_tour();
                }
            });
        buttons = buttons.child(next);
    }
    let card = col()
        .key("tour")
        .role("dialog")
        .label(step.title)
        .w(theme::DIALOG_W)
        .padding(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .radius(theme::RADIUS_TILE)
        .fill(theme::panel())
        .border(theme::LINE_W, theme::line_strong())
        .hit()
        .on_key(|s: &mut State, ev: &KeyEvent, _: &mut Tx| {
            let escape = ev.key == Key::Escape;
            if escape {
                s.end_tour();
            }
            escape
        })
        .child(text(step.title).font(theme::TITLE).color(theme::text()))
        .child(
            text(step.words)
                .w_full()
                .wrap()
                .font(theme::BODY)
                .color(theme::text_dim()),
        )
        .child(buttons);
    // what it is about may not be on screen
    let place = cx.window_layout(step.at);
    let card = match step.side.filter(|_| place.is_some()) {
        Some(side) => card.anchored(step.at, side, Align::Center, theme::GAP),
        None => {
            let (right, bottom) = (theme::GAP_WIDE, theme::STATUS_H + theme::GAP_WIDE);
            card.pin(None, None, Some(right), Some(bottom))
        }
    };
    let ring = place.map(|[x, y, w, h]| {
        el().key("tour-ring")
            .absolute(x, y)
            .size(w, h)
            .radius(theme::RADIUS)
            .border(theme::MARK_W, theme::focus())
            .a11y_hidden()
    });
    ring.into_iter().chain([card]).collect()
}

pub fn scene(s: &mut State) {
    crate::demo::demo(s);
    s.start_tour();
}

pub fn first_scene(s: &mut State) {
    crate::demo::empty(s);
    s.start_tour();
}

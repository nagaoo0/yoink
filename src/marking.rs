//! stars and colour labels in the window: showing, giving and filtering by them

use rune::{Color, El, Key, KeyEvent, PhysicalKeyCode, Tx, col, el, icon, row};
use rune_kit::glyphs::{STAR, STAR_FILLED};
use yoink::marks::{Give, Label, Mark, Marks};

use crate::state::State;
use crate::tags::counted;
use crate::theme;
use crate::toolbar::chip;
use crate::widgets::button;

/// whether any file is rated, and has each label
#[derive(Clone, Copy, Default)]
pub struct Used {
    pub stars: bool,
    pub labels: [bool; Label::ALL.len()],
}

impl Used {
    pub fn of(marks: &Marks) -> Used {
        let mut used = Used::default();
        for mark in marks.values() {
            used.stars |= mark.stars > 0;
            if let Some(label) = mark.label {
                used.labels[label as usize] = true;
            }
        }
        used
    }
}

pub fn stars_name(n: u8) -> String {
    format!("{n} {}", if n == 1 { "star" } else { "stars" })
}

// colour alone says nothing to some
fn words(mark: Mark) -> String {
    let stars = (mark.stars > 0).then(|| stars_name(mark.stars));
    let label = mark
        .label
        .map(|l| format!("{} label", l.name().to_lowercase()));
    let words: Vec<String> = stars.into_iter().chain(label).collect();
    words.join(", ")
}

fn dot(label: Label, side: f32) -> El {
    el().size(side, side)
        .shrink_by(0.0)
        .radius(side / 2.0)
        .fill(theme::label_color(label))
}

/// the stars a file has and the dot of its label
pub fn shown(mark: Mark) -> El {
    let words = words(mark);
    let stars = (0..mark.stars).map(|_| icon(&STAR_FILLED, theme::MARK_STAR).color(theme::text()));
    let mut shown = row()
        .center_y()
        .role("img")
        .label(words.clone())
        .help(words)
        .children(stars);
    if let Some(label) = mark.label {
        let gap = if mark.stars > 0 {
            theme::GAP_TIGHT
        } else {
            0.0
        };
        shown = shown.child(el().w(gap)).child(dot(label, theme::LABEL_DOT));
    }
    shown
}

/// the same on the bottom right of a thumbnail
pub fn pill(mark: Mark) -> El {
    shown(mark)
        .pin(None, None, Some(theme::GAP_TIGHT), Some(theme::GAP_TIGHT))
        .h(theme::PILL_H)
        .px(theme::GAP_TIGHT)
        .radius(theme::RADIUS)
        .fill(theme::panel())
}

/// five stars and five dots for the selection. pressing what is set clears it
pub fn section(s: &State) -> El {
    let now = counted(s).mark;
    let mut stars = row().role("group").label("Rating");
    for n in 1..=5u8 {
        let (name, on) = (stars_name(n), now.stars == n);
        let filled = n <= now.stars;
        let give = Give::Stars(if on { 0 } else { n });
        stars = stars.child(
            button(format!("rate-{n}"), &name)
                .checked(on)
                .w(theme::PICK_W)
                .px(0.0)
                .help(name)
                .child(
                    icon(if filled { &STAR_FILLED } else { &STAR }, theme::ICON).color(if filled {
                        theme::text()
                    } else {
                        theme::text_dim()
                    }),
                )
                .on_press(move |s: &mut State| s.give_mark(give, s.selection.paths())),
        );
    }
    let mut labels = row().role("group").label("Label");
    for label in Label::ALL {
        let (name, on) = (format!("{} label", label.name()), now.label == Some(label));
        let give = Give::Label((!on).then_some(label));
        let ring = theme::PICK_DOT + 2.0 * (theme::PICK_RING_GAP + theme::PICK_RING_W);
        let line = if on {
            theme::text()
        } else {
            Color::TRANSPARENT
        };
        labels = labels.child(
            button(format!("label-{}", label.name().to_lowercase()), &name)
                .checked(on)
                .w(theme::PICK_W)
                .px(0.0)
                .help(name)
                .child(
                    row()
                        .size(ring, ring)
                        .center()
                        .radius(ring / 2.0)
                        .border(theme::PICK_RING_W, line)
                        .child(dot(label, theme::PICK_DOT)),
                )
                .on_press(move |s: &mut State| s.give_mark(give, s.selection.paths())),
        );
    }
    col().key("marking").w_full().child(
        row()
            .w_full()
            .flex_wrap()
            .gap(theme::GAP_WIDE)
            .child(stars)
            .child(labels),
    )
}

/// the rating and label filters in the chip row, only those there is something for
pub fn filters(s: &State, mut bar: El) -> El {
    if s.used.stars || s.stars > 0 {
        let on = s.stars > 0;
        let mut stars = row()
            .key("stars-filter")
            .role("group")
            .label("Rating filter")
            .h(theme::CHIP_H)
            .px(theme::GAP_TIGHT)
            .radius(theme::RADIUS)
            .fill(if on { theme::text() } else { theme::control() });
        for n in 1..=5u8 {
            let name = format!("{} or more", stars_name(n));
            let ink = if on {
                theme::window()
            } else {
                theme::text_dim()
            };
            let filled = n <= s.stars;
            let mut star = button(format!("stars-{n}"), &name)
                .checked(s.stars == n)
                .w(theme::ICON + theme::GAP_TIGHT)
                .h(theme::CHIP_H)
                .px(0.0)
                .help(name)
                .child(icon(if filled { &STAR_FILLED } else { &STAR }, theme::ICON).color(ink))
                .on_press(move |s: &mut State| s.filter_stars(n));
            if on {
                star = star.hover_fill(theme::text());
            }
            stars = stars.child(star);
        }
        bar = bar.child(stars);
    }
    // one group, so that a narrow row does not split them
    let mut labels = row().shrink_by(0.0).gap(theme::GAP_TIGHT);
    for label in Label::ALL {
        let on = s.labels.contains(&label);
        if !on && !s.used.labels[label as usize] {
            continue;
        }
        let name = format!("Filter by {} label", label.name().to_lowercase());
        labels = labels.child(
            chip(format!("only-{}", label.name().to_lowercase()), &name, on)
                .help(name)
                .child(dot(label, theme::PICK_DOT))
                .on_press(move |s: &mut State| s.filter_label(label)),
        );
    }
    if s.used.labels.contains(&true) || !s.labels.is_empty() {
        bar = bar.child(labels);
    }
    bar
}

/// a digit by where its key sits: a french keyboard types "&" for ctrl+1
fn digit(ev: &KeyEvent, tx: &Tx) -> Option<u8> {
    const ROW: [PhysicalKeyCode; 10] = [
        PhysicalKeyCode::Digit0,
        PhysicalKeyCode::Digit1,
        PhysicalKeyCode::Digit2,
        PhysicalKeyCode::Digit3,
        PhysicalKeyCode::Digit4,
        PhysicalKeyCode::Digit5,
        PhysicalKeyCode::Digit6,
        PhysicalKeyCode::Digit7,
        PhysicalKeyCode::Digit8,
        PhysicalKeyCode::Digit9,
    ];
    let Key::Command(c) = ev.key else {
        return None;
    };
    let sits = tx
        .physical_key()
        .and_then(|key| ROW.iter().position(|&d| d == key));
    // the number pad types digits everywhere
    sits.map(|d| d as u8)
        .or_else(|| c.to_digit(10).map(|d| d as u8))
}

/// ctrl with a digit, as in Adobe Bridge: 1 to 5 rate, 0 clears, 6 to 9 are labels
pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &Tx) -> bool {
    let Some(digit) = digit(ev, tx) else {
        return false;
    };
    if ev.mods.alt || ev.mods.shift || s.selection.is_empty() {
        return false;
    }
    let give = match digit {
        0..=5 => Give::Stars(digit),
        _ => {
            // purple has no key there either
            let label = Label::ALL[usize::from(digit - 6)];
            let had = counted(s).mark.label == Some(label);
            Give::Label((!had).then_some(label))
        }
    };
    s.give_mark(give, s.selection.paths());
    true
}

impl State {
    /// gives stars or a label, and notes what the files had to take it back
    pub fn give_mark(&mut self, give: Give, files: Vec<String>) {
        let Some(indexer) = &self.indexer else {
            return;
        };
        let mut before: Vec<(Give, Vec<String>)> = Vec::new();
        for path in &files {
            let mark = self.lists.marks.get(path).copied().unwrap_or_default();
            let had = give.of(mark);
            if had == give {
                continue;
            }
            match before.iter_mut().find(|(g, _)| *g == had) {
                Some((_, files)) => files.push(path.clone()),
                None => before.push((had, vec![path.clone()])),
            }
        }
        indexer.mark(give, files);
        self.record_marks(before);
    }

    /// the same star again takes the filter off
    pub fn filter_stars(&mut self, n: u8) {
        self.stars = if self.stars == n { 0 } else { n };
        self.query_changed();
    }

    pub fn filter_label(&mut self, label: Label) {
        match self.labels.iter().position(|&l| l == label) {
            Some(i) => {
                self.labels.remove(i);
            }
            None => self.labels.push(label),
        }
        self.query_changed();
    }
}

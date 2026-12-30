//! the About panel: who made Yoink, its licence and the notices of the work it is built on

use std::sync::OnceLock;

use rune::{Cursor, El, GrowthSpec, ScrollSpec, Tx, col, row, spacer, text};

use crate::state::State;
use crate::theme;
use crate::widgets::{button, filled_button};

const AUTHOR: &str = "Mihajlo Ciric";
const WEBSITE: &str = "https://mihajlociric.com";

#[derive(Clone, Copy, PartialEq)]
pub enum Page {
    About,
    Licence,
    Notices,
}

// built in, so the program carries them wherever it is copied
fn lines(page: Page) -> &'static [&'static str] {
    static LICENCE: OnceLock<Vec<&str>> = OnceLock::new();
    static NOTICES: OnceLock<Vec<&str>> = OnceLock::new();
    match page {
        Page::About => &[],
        Page::Licence => LICENCE.get_or_init(|| {
            let (notice, licence) = (include_str!("../NOTICE"), include_str!("../LICENSE"));
            notice.lines().chain([""]).chain(licence.lines()).collect()
        }),
        Page::Notices => {
            NOTICES.get_or_init(|| include_str!("../THIRD-PARTY-NOTICES.txt").lines().collect())
        }
    }
}

fn go(key: &'static str, label: &str, page: Option<Page>) -> El {
    filled_button(key, label).on_press(move |s: &mut State| s.about = page)
}

fn say(words: &str) -> El {
    text(words.to_owned())
        .w_full()
        .wrap()
        .font(theme::BODY)
        .color(theme::text_dim())
}

fn website(s: &mut State, tx: &mut Tx) {
    if let Err(e) = tx.open_url(WEBSITE) {
        s.error = Some(format!("Could not open {WEBSITE}: {e}"));
    }
}

fn front(s: &State) -> El {
    let link = button("website", WEBSITE)
        .role("link")
        .px(0.0)
        .cursor(Cursor::Pointer)
        .child(text(WEBSITE).font(theme::BODY).color(theme::text()))
        .on_press(website);
    col()
        .w_full()
        .gap(theme::GAP)
        .child(say(&format!("Version {}", env!("CARGO_PKG_VERSION"))))
        .child(say(&format!("Copyright (C) 2026 {AUTHOR}")))
        .child(row().child(link))
        .child(say(
            "Free software under the GNU General Public License, version 3. You may use it for \
             anything, change it and share it. Keep the author's credit, and share your changes \
             under the same licence if you pass it on. It comes without any warranty.",
        ))
        .child(row().gap(theme::GAP).child(crate::intro::toggle(s)).child(
            filled_button("take-tour", "Take the tour").on_press(|s: &mut State| {
                s.about = None;
                s.start_tour();
            }),
        ))
        .child(row().child(crate::agent::toggle(s)))
        .child(row().child(crate::update::toggle(s)))
        .child(crate::update::status(s))
}

fn long_text(page: Page) -> El {
    col()
        .key("about-text")
        .w_full()
        .h(theme::ABOUT_TEXT_H)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col()
                .key("about-lines")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    lines(page).len(),
                    theme::MONO.line_height,
                    |_: &State, i| i.to_string().into(),
                    move |_: &State, i| {
                        text(lines(page)[i])
                            .w_full()
                            .min_h(theme::MONO.line_height)
                            .wrap()
                            .font(theme::MONO)
                            .color(theme::text_dim())
                    },
                )
                .virtual_rows_version(page as u8),
        )
}

pub fn overlay(s: &State) -> Option<El> {
    let page = s.about?;
    let (title, body, width) = match page {
        Page::About => ("Yoink", front(s), theme::ABOUT_W),
        Page::Licence => ("Licence", long_text(page), theme::ABOUT_TEXT_W),
        Page::Notices => ("Third-party notices", long_text(page), theme::ABOUT_TEXT_W),
    };
    let mut buttons = row().w_full().gap(theme::GAP).child(spacer());
    buttons = if page == Page::About {
        buttons
            .child(go("show-licence", "Licence", Some(Page::Licence)))
            .child(go(
                "show-notices",
                "Third-party notices",
                Some(Page::Notices),
            ))
    } else {
        buttons.child(go("about-back", "Back", Some(Page::About)))
    };
    let dialog = col()
        .key("about")
        .role("dialog")
        .label(title)
        .modal(true, |s: &mut State| s.about = None)
        .w(width)
        .padding(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .radius(theme::RADIUS_TILE)
        .fill(theme::panel())
        .border(theme::LINE_W, theme::line())
        .child(text(title).font(theme::TITLE).color(theme::text()))
        .child(body)
        .child(buttons.child(go("about-close", "Close", None).autofocus()));
    Some(
        col()
            .key("about-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(theme::scrim())
            .center()
            .child(dialog),
    )
}

//! closing the window leaves yoink in the tray, where it goes on making thumbnails

use std::time::{Duration, Instant};

use rune::{AppHandle, El, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec, Tx, row, text};

use crate::format::grouped;
use crate::state::State;
use crate::theme;
use crate::widgets::filled_button;

/// the least time between two changes of the tooltip while thumbnails are made
const TOOLTIP_EVERY: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct Background {
    tray: Option<Tray>,
    /// the window is closed to the tray
    hidden: bool,
    /// the window has been closed to the tray at least once
    was_closed: bool,
    paused: bool,
    /// the line saying that closing does not quit is showing
    notice: bool,
    tooltip: String,
    tooltip_at: Option<Instant>,
}

impl Background {
    /// true from the launch until the window is first closed. a window shown after that is an
    /// opening from the tray, so anything only a launch should do asks here
    #[allow(dead_code)]
    pub fn real_start(&self) -> bool {
        !self.was_closed
    }

    pub fn hidden(&self) -> bool {
        self.hidden
    }
}

impl State {
    /// without a tray, closing the window quits
    pub fn add_tray(&mut self, app: AppHandle<State>) {
        let spec = TraySpec::new("yoink", "Yoink", icon())
            .tooltip("Yoink")
            .menu(menu(false));
        let tray = Tray::new(spec, move |event| on_event(&app, event));
        match tray {
            Ok(tray) => self.background.tray = Some(tray),
            Err(e) => self.error = Some(format!("No tray icon, closing will quit: {e}")),
        }
    }

    pub fn close_to_tray(&mut self, tx: &mut Tx) {
        if self.background.tray.is_none() {
            return tx.quit();
        }
        self.background.hidden = true;
        self.background.was_closed = true;
        if let Some(previews) = &mut self.previews {
            previews.rest();
        }
        if let Some(thumbs) = &self.thumbs {
            thumbs.forget();
        }
    }

    /// the window is coming back from the tray
    pub fn opened_again(&mut self) {
        if !std::mem::take(&mut self.background.hidden) {
            return;
        }
        if !self.settings.told_about_tray {
            self.settings.told_about_tray = true;
            self.background.notice = true;
            self.save_settings();
        }
    }

    fn toggle_pause(&mut self) {
        self.background.paused = !self.background.paused;
        if let Some(thumbs) = &self.thumbs {
            thumbs.pause(self.background.paused);
        }
        if let Some(tray) = &self.background.tray {
            tray.set_menu(menu(self.background.paused));
        }
        // shows at once
        self.background.tooltip_at = None;
        self.update_tooltip();
    }

    /// to be called after everything that can change the progress
    pub fn update_tooltip(&mut self) {
        let background = &mut self.background;
        let Some(tray) = &background.tray else {
            return;
        };
        let progress = self.thumbs.as_ref().and_then(|t| t.progress());
        let tooltip = tooltip(progress, background.paused);
        let recently = background
            .tooltip_at
            .is_some_and(|at| at.elapsed() < TOOLTIP_EVERY);
        // the end is never held back, nothing may come after it
        if tooltip == background.tooltip || recently && progress.is_some() {
            return;
        }
        tray.set_tooltip(tooltip.as_str());
        background.tooltip = tooltip;
        background.tooltip_at = Some(Instant::now());
    }
}

/// on the tray's thread
fn on_event(app: &AppHandle<State>, event: TrayEvent) {
    match event {
        TrayEvent::Activate { .. } => open(app),
        TrayEvent::Menu(id) => match id.as_str() {
            "open" => open(app),
            "pause" => app.update(|s, _| s.toggle_pause()),
            "quit" => app.update(|s, tx| {
                // takes the icon away
                s.background.tray = None;
                tx.quit();
            }),
            _ => {}
        },
        _ => {}
    }
}

fn open(app: &AppHandle<State>) {
    app.update(|s, _| s.opened_again());
    app.open();
}

fn menu(paused: bool) -> Vec<TrayItem> {
    let pause = if paused {
        "Resume thumbnails"
    } else {
        "Pause thumbnails"
    };
    let item = |id: &str, label: &str| TrayItem::Action {
        id: id.into(),
        label: label.into(),
        enabled: true,
    };
    vec![
        item("open", "Open Yoink"),
        item("pause", pause),
        TrayItem::Separator,
        item("quit", "Quit Yoink"),
    ]
}

fn tooltip(progress: Option<(usize, usize)>, paused: bool) -> String {
    let state = if paused { "paused, " } else { "" };
    match progress {
        Some((done, total)) => format!(
            "Yoink: {state}{} of {} thumbnails",
            grouped(done),
            grouped(total)
        ),
        None if paused => "Yoink: thumbnails paused".into(),
        None => "Yoink".into(),
    }
}

/// the 32 pixel png inside the icon the program carries
fn icon() -> TrayIcon {
    let ico = include_bytes!("../assets/yoink.ico");
    let number = |at: usize| u32::from_le_bytes(ico[at..at + 4].try_into().unwrap()) as usize;
    // entries of 16 bytes after a 6 byte header: width first, length and offset last
    let entry = (0..usize::from(ico[4]))
        .map(|i| 6 + i * 16)
        .find(|&at| ico[at] == 32)
        .expect("a 32 pixel icon");
    let (length, start) = (number(entry + 8), number(entry + 12));
    let picture = image::load_from_memory(&ico[start..start + length])
        .expect("a readable icon")
        .into_rgba8();
    TrayIcon::rgba(picture.width(), picture.height(), picture.into_raw())
}

/// in the status bar, the first time the window comes back
pub fn notice(s: &State) -> Option<El> {
    s.background.notice.then(|| {
        row()
            .key("tray-notice")
            .h_full()
            .shrink()
            .min_w(0.0)
            .gap(theme::GAP)
            .center_y()
            .child(
                text("Closing keeps Yoink running in the tray. Quit it from the icon there.")
                    .font(theme::CAPTION)
                    .color(theme::text())
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            )
            .child(
                filled_button("tray-understood", "OK")
                    .h_full()
                    .on_press(|s: &mut State| s.background.notice = false),
            )
    })
}

/// the demo library with the notice showing
pub fn notice_scene(s: &mut State) {
    crate::demo::demo(s);
    s.background.notice = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tooltip_says_how_far_it_is() {
        assert_eq!(tooltip(None, false), "Yoink");
        assert_eq!(
            tooltip(Some((12_300, 37_000)), false),
            format!(
                "Yoink: {} of {} thumbnails",
                grouped(12_300),
                grouped(37_000)
            )
        );
        assert!(tooltip(Some((1, 2)), true).starts_with("Yoink: paused, "));
        assert_eq!(tooltip(None, true), "Yoink: thumbnails paused");
    }

    #[test]
    fn the_icon_is_there() {
        icon();
    }

    #[test]
    fn the_notice_comes_once() {
        let mut s = State::default();
        for told in [false, true] {
            assert_eq!(s.settings.told_about_tray, told);
            s.background.hidden = true;
            s.opened_again();
            assert_eq!(s.background.notice, !told);
            s.background.notice = false;
        }
    }
}

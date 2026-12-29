#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod about;
mod agent;
mod browse;
mod context;
mod demo;
mod demo_grid;
mod demo_sources;
mod details;
mod drag_picture;
mod exporting;
mod extensions;
mod format;
mod git;
mod grid;
mod intro;
mod list;
mod preview;
mod queued;
mod related;
mod scrollbar;
mod selection;
mod settings;
mod sidebar;
mod sources;
mod state;
mod tag_settings;
mod tags;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_about;
#[cfg(test)]
mod tests_export;
#[cfg(test)]
mod tests_folders;
#[cfg(test)]
mod tests_grid;
#[cfg(test)]
mod tests_intro;
#[cfg(test)]
mod tests_preview;
#[cfg(test)]
mod tests_related;
#[cfg(test)]
mod tests_settings;
#[cfg(test)]
mod tests_unreal_ui;
#[cfg(test)]
mod tests_views;
mod theme;
mod toolbar;
mod tray;
mod ui;
mod undo;
mod unreal_info;
mod widgets;

use rune::{App, AppSpec};
use state::State;

fn main() {
    // helpers of the app that started it, without a window
    match std::env::args().nth(1).as_deref() {
        Some("--thumb-worker") => return yoink::thumbs::worker::serve(),
        Some("--view-worker") => return yoink::viewer::serve(),
        _ => {}
    }
    // a second window on the same data would overwrite what the first one saves
    let data = yoink::indexer::data_dir().to_string_lossy().to_lowercase();
    if std::env::args().len() == 1 && !rune::single_instance(&format!("yoink {data}")) {
        return;
    }
    rune::set_app_icon_resource(1);
    let app = App::new(AppSpec::<State> {
        min_size: Some((860.0, 560.0)),
        setup: Some(State::start),
        poll: Some(|s, _, tx| s.poll(tx)),
        on_key: Some(ui::on_key),
        scenes: demo::SCENES,
        ..AppSpec::new("Yoink", (1280.0, 800.0), State::default, ui::view)
    });
    let handle = app.handle();
    app.keep_running()
        .release_gpu_when_closed()
        .on_ready(move |_| {
            let app = handle.clone();
            handle.update(move |s, _| s.add_tray(app));
        })
        .on_close(State::close_to_tray)
        // started again while in the tray
        .on_reopen(|s, _, _| {
            s.opened_again();
            false
        })
        .run();
}

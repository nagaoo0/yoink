#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod about;
mod agent;
mod browse;
mod commands;
mod compare;
mod context;
mod demo;
mod demo_grid;
mod demo_sources;
mod details;
mod drag_picture;
mod duplicates_view;
mod exporting;
mod extensions;
mod format;
mod git;
mod grid;
mod health_view;
mod hover;
mod inbox_view;
mod intro;
mod list;
mod looking;
mod marking;
mod material_view;
mod model_tools;
mod origin_view;
mod presets;
mod preview;
mod queued;
mod quick;
mod related;
mod scrollbar;
mod selection;
mod settings;
mod sidebar;
mod sources;
mod stacking;
mod state;
mod tabs;
mod tag_settings;
mod tags;
mod team_view;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_about;
#[cfg(test)]
mod tests_commands;
#[cfg(test)]
mod tests_compare;
#[cfg(test)]
mod tests_duplicates;
#[cfg(test)]
mod tests_export;
#[cfg(test)]
mod tests_folders;
#[cfg(test)]
mod tests_grid;
#[cfg(test)]
mod tests_health;
#[cfg(test)]
mod tests_hover;
#[cfg(test)]
mod tests_inbox;
#[cfg(test)]
mod tests_intro;
#[cfg(test)]
mod tests_looking;
#[cfg(test)]
mod tests_marks;
#[cfg(test)]
mod tests_materials;
#[cfg(test)]
mod tests_origins;
#[cfg(test)]
mod tests_presets;
#[cfg(test)]
mod tests_preview;
#[cfg(test)]
mod tests_quick;
#[cfg(test)]
mod tests_related;
#[cfg(test)]
mod tests_settings;
#[cfg(test)]
mod tests_stacks;
#[cfg(test)]
mod tests_tabs;
#[cfg(test)]
mod tests_team;
#[cfg(test)]
mod tests_tour;
#[cfg(test)]
mod tests_unreal_ui;
#[cfg(test)]
mod tests_video;
#[cfg(test)]
mod tests_views;
mod theme;
mod toolbar;
mod tour;
mod tray;
mod ui;
mod undo;
mod unreal_info;
mod update;
mod video_view;
mod widgets;

use rune::{App, AppSpec};
use state::State;

fn main() {
    // helpers of the app that started it, without a window
    match std::env::args().nth(1).as_deref() {
        Some("--thumb-worker") => return yoink::thumbs::worker::serve(),
        Some("--view-worker") => return yoink::viewer::serve(),
        Some("--look-worker") => return yoink::look::serve(looking::IMAGE),
        _ => {}
    }
    // a second window on the same data would overwrite what the first one saves
    let data = yoink::indexer::data_dir().to_string_lossy().to_lowercase();
    if std::env::args().len() == 1 && !rune::single_instance(&format!("yoink {data}")) {
        return;
    }
    rune::set_app_icon_resource(1);
    let mut app = App::new(AppSpec::<State> {
        min_size: Some((860.0, 560.0)),
        setup: Some(State::start),
        poll: Some(|s, _, tx| s.poll(tx)),
        on_key: Some(ui::on_key),
        scenes: demo::SCENES,
        ..AppSpec::new("Yoink", (1280.0, 800.0), State::default, ui::view)
    });
    let window = app.shared_window(quick::window());
    let handle = app.handle();
    app.keep_running()
        .release_gpu_when_closed()
        .on_ready(move |_| {
            let app = handle.clone();
            let window = window.clone();
            handle.update(move |s, _| {
                s.start_quick(window, app.clone());
                tray::quit_on_request(app.clone());
                s.add_tray(app);
            });
        })
        .on_close(State::close_to_tray)
        // started again while in the tray
        .on_reopen(|s, _, _| s.reopen())
        .run();
}

//! the "Queued for deletion" list: agents suggest, only the person at the window deletes

use rune::{El, ScrollSpec, col, icon, row, spacer, text};
use rune_kit::glyphs::WARNING;
use yoink::format::size_label;

use crate::state::State;
use crate::theme;
use crate::widgets::{button, filled_button, thumbnail};

fn file_name(path: &str) -> &str {
    path.rsplit('\\').next().unwrap_or(path)
}

fn used_line(used_by: &[String]) -> String {
    if used_by.is_empty() {
        "Models using it: none found".into()
    } else {
        let names: Vec<&str> = used_by.iter().map(|p| file_name(p)).collect();
        format!("Models using it: {}", names.join(", "))
    }
}

impl State {
    pub fn keep_queued(&mut self, path: &str) {
        if let Some(indexer) = &self.indexer {
            let answer =
                indexer
                    .agent_handle()
                    .queue_delete(vec![path.to_owned()], String::new(), true);
            if let Err(e) = answer {
                self.error = Some(e);
            }
        }
    }

    pub fn clear_queued(&mut self) {
        let paths: Vec<String> = self.lists.queued.iter().map(|q| q.path.clone()).collect();
        if paths.is_empty() {
            return;
        }
        if let Some(indexer) = &self.indexer
            && let Err(e) = indexer
                .agent_handle()
                .queue_delete(paths, String::new(), true)
        {
            self.error = Some(e);
        }
    }

    pub fn clear_thumbnail_cache(&mut self) {
        if let Some(thumbs) = &self.thumbs
            && let Err(e) = thumbs.clear_cache()
        {
            self.error = Some(e);
        }
    }

    pub fn delete_queued(&mut self, path: &str) {
        if self.settings.max_delete_mb > 0 {
            let limit = self.settings.max_delete_mb.saturating_mul(1024 * 1024);
            let size = self
                .lists
                .queued
                .iter()
                .find(|q| q.path == path)
                .map_or(0, |q| q.size);
            if size > limit {
                self.error = Some(format!(
                    "{} is larger than the {} MB delete limit in Settings. The file was left alone.",
                    file_name(path),
                    self.settings.max_delete_mb
                ));
                return;
            }
        }
        match yoink::recycle::delete_to_recycle_bin(path) {
            Ok(()) => self.keep_queued(path),
            Err(e) => {
                self.error = Some(format!(
                    "Could not delete {}: {e}. The file was left alone.",
                    file_name(path)
                ));
            }
        }
    }
}

pub fn sidebar(s: &State) -> Option<El> {
    if s.lists.queued.is_empty() {
        return None;
    }
    let count = s.lists.queued.len();
    let heading = button("queued-heading", &format!("Queued for deletion ({count})"))
        .h(theme::SECTION_H)
        .px(theme::GAP_TIGHT)
        .w_full()
        .font(theme::SECTION)
        .color(theme::text_dim())
        .on_press(|s: &mut State| s.queued_open = true);
    let rows: Vec<El> = s
        .lists
        .queued
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let label = format!("{} ({})", file_name(&q.path), size_label(q.size));
            button(format!("queued-row-{i}"), &label)
                .h(theme::ROW_H)
                .px(theme::GAP_TIGHT)
                .w_full()
                .font(theme::LABEL)
                .color(theme::text())
                .truncate_middle()
                .help_when_truncated(q.path.clone())
                .on_press(|s: &mut State| s.queued_open = true)
        })
        .collect();
    Some(
        col().w_full().child(row().w_full().child(heading)).child(
            col()
                .key("queued-list")
                .w_full()
                .max_h(theme::LIST_MAX_H)
                .shrink()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(col().w_full().children(rows)),
        ),
    )
}

pub fn overlay(s: &State) -> Option<El> {
    if !s.queued_open {
        return None;
    }
    let mut list = col().w_full().gap(theme::GAP_WIDE);
    for (i, q) in s.lists.queued.iter().enumerate() {
        let file = s
            .lib
            .files
            .binary_search_by(|f| f.path.as_str().cmp(q.path.as_str()))
            .ok()
            .map(|at| s.lib.files[at].clone());
        let changed = file
            .as_ref()
            .is_some_and(|f| f.size != q.size || f.modified != q.modified);
        let preview: El = match &file {
            Some(f) => thumbnail(s, f, theme::QUEUE_THUMB, false)
                .w(theme::QUEUE_THUMB)
                .h(theme::QUEUE_THUMB),
            None => col()
                .w(theme::QUEUE_THUMB)
                .h(theme::QUEUE_THUMB)
                .fill(theme::well()),
        };
        let mut details = col()
            .w(0.0)
            .grow(1.0)
            .gap(theme::GAP_TIGHT)
            .child(
                text(file_name(&q.path).to_owned())
                    .w_full()
                    .font(theme::LABEL)
                    .color(theme::text())
                    .truncate_middle()
                    .help_when_truncated(q.path.clone()),
            )
            .child(
                text(format!("{} · {}", size_label(q.size), q.path))
                    .w_full()
                    .font(theme::CAPTION)
                    .color(theme::text_dim())
                    .truncate_middle()
                    .help_when_truncated(q.path.clone()),
            )
            .child(
                text(format!("Reason: {}", q.reason))
                    .w_full()
                    .font(theme::LABEL)
                    .color(theme::text())
                    .wrap(),
            )
            .child(
                text(used_line(&q.used_by))
                    .w_full()
                    .font(theme::CAPTION)
                    .color(theme::text_dim())
                    .wrap(),
            );
        if changed {
            details = details.child(
                row()
                    .gap(theme::GAP_TIGHT)
                    .center_y()
                    .child(icon(&WARNING, theme::ICON_SMALL).color(theme::danger()))
                    .child(
                        text("Changed since it was queued. Look again before deleting.")
                            .font(theme::CAPTION)
                            .color(theme::danger()),
                    ),
            );
        }
        let (delete_path, keep_path) = (q.path.clone(), q.path.clone());
        list = list.child(
            row()
                .w_full()
                .gap(theme::GAP)
                .items_start()
                .child(preview)
                .child(details)
                .child(
                    filled_button(format!("queued-delete-{i}"), "Delete")
                        .on_press(move |s: &mut State| s.delete_queued(&delete_path)),
                )
                .child(
                    button(format!("queued-keep-{i}"), "Keep")
                        .on_press(move |s: &mut State| s.keep_queued(&keep_path)),
                ),
        );
    }
    let dialog = col()
        .key("queued-dialog")
        .role("dialog")
        .label("Queued for deletion")
        .modal(true, |s: &mut State| s.queued_open = false)
        .w(theme::QUEUE_W)
        .padding(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .radius(theme::RADIUS_TILE)
        .fill(theme::panel())
        .border(theme::LINE_W, theme::line())
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text("Queued for deletion")
                        .font(theme::TITLE)
                        .color(theme::text()),
                )
                .child(spacer())
                .child(
                    filled_button("queued-close", "Close").on_press(|s: &mut State| s.queued_open = false),
                ),
        )
        .child(
            text(
                "Coding agents can only suggest files. Delete puts a file in the Windows Recycle Bin and leaves it alone if Windows cannot. Keep removes it from this list.",
            )
            .w_full()
            .wrap()
            .font(theme::CAPTION)
            .color(theme::text_dim()),
        )
        .child(
            col()
                .key("queued-scroll")
                .w_full()
                .max_h(theme::QUEUE_MAX_H)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
        );
    Some(
        col()
            .key("queued-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(theme::scrim())
            .center()
            .child(dialog),
    )
}

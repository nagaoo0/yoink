//! the "Queued for deletion" list: agents suggest, only the person at the window deletes

use std::path::Path;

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
        "Models nearby using it: none found".into()
    } else {
        let names: Vec<&str> = used_by.iter().map(|p| file_name(p)).collect();
        format!("Models nearby using it: {}", names.join(", "))
    }
}

/// path, queued rows, and (files, bytes, newest change) of the armed target
pub type Armed = (String, Vec<String>, (usize, u64, i64));

/// wide enough for either label, so that Cancel lands where Delete was
const BUTTON_W: f32 = 116.0;

impl State {
    fn queued_paths(&self) -> Vec<String> {
        self.lists.queued.iter().map(|q| q.path.clone()).collect()
    }

    /// what a first press saw: the path, the rows, and the size and date of the target
    fn seen(&self, path: &str) -> Armed {
        let total = self
            .lib
            .files
            .binary_search_by(|f| f.path.as_str().cmp(path))
            .ok()
            .map(|at| (1, self.lib.files[at].size, self.lib.files[at].modified))
            .unwrap_or_else(|| yoink::moves::folder_total(&self.lib, path));
        (path.to_owned(), self.queued_paths(), total)
    }

    pub(crate) fn open_queued(&mut self) {
        self.armed_delete = None;
        self.queued_open = true;
    }

    fn close_queued(&mut self) {
        self.armed_delete = None;
        self.queued_open = false;
    }

    pub fn keep_queued(&mut self, path: &str) {
        if let Some(indexer) = &self.indexer {
            indexer.agent_handle().unqueue(vec![path.to_owned()]);
        }
    }

    pub fn clear_queued(&mut self) {
        let paths: Vec<String> = self.lists.queued.iter().map(|q| q.path.clone()).collect();
        if paths.is_empty() {
            return;
        }
        if let Some(indexer) = &self.indexer {
            indexer.agent_handle().unqueue(paths);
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
        let folder = Path::new(path).is_dir();
        // a library folder may have been added inside it since it was queued
        if folder
            && self
                .lib
                .roots
                .iter()
                .any(|r| r.eq_ignore_ascii_case(path) || yoink::moves::below(r, path).is_some())
        {
            self.error = Some(format!(
                "{} is a library folder or holds one. It was left alone.",
                file_name(path)
            ));
            return;
        }
        if self.settings.max_delete_mb > 0 {
            let limit = self.settings.max_delete_mb.saturating_mul(1024 * 1024);
            let mut size = self
                .lists
                .queued
                .iter()
                .find(|q| q.path == path)
                .map_or(0, |q| q.size);
            if folder {
                // all of it goes, also what has changed since and what Yoink does not list
                size = size.max(yoink::recycle::disk_size(Path::new(path)).unwrap_or(u64::MAX));
            }
            if size > limit {
                self.error = Some(format!(
                    "{} is larger than the {} MB delete limit in Settings. It was left alone.",
                    file_name(path),
                    self.settings.max_delete_mb
                ));
                return;
            }
        }
        match yoink::recycle::delete_to_recycle_bin(path) {
            Ok(()) => self.keep_queued(path),
            Err(e) => {
                self.error = Some(format!("Could not delete {}: {e}.", file_name(path)));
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
        .on_press(State::open_queued);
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
                .on_press(State::open_queued)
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
        let mut file = s
            .lib
            .files
            .binary_search_by(|f| f.path.as_str().cmp(q.path.as_str()))
            .ok()
            .map(|at| s.lib.files[at].clone());
        let folder = file.is_none() && Path::new(&q.path).is_dir();
        let mut changed = file
            .as_ref()
            .is_some_and(|f| f.size != q.size || f.modified != q.modified);
        let mut about = format!("{} · {}", size_label(q.size), q.path);
        if folder {
            let (count, size, newest) = yoink::moves::folder_total(&s.lib, &q.path);
            changed = size != q.size || newest != q.modified;
            let files = if count == 1 { "file" } else { "files" };
            about = format!("Folder, {count} {files} · {about}");
            // the picture of its first file stands for the folder
            let inside = format!("{}\\", q.path);
            let first = s.lib.files.partition_point(|f| f.path < inside);
            file = s
                .lib
                .files
                .get(first)
                .filter(|f| f.path.starts_with(&inside))
                .cloned();
        }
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
                text(about)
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
        if folder {
            details = details.child(
                text("Delete recycles everything in this folder, including files Yoink doesn't list.")
                    .w_full()
                    .font(theme::CAPTION)
                    .color(theme::text())
                    .wrap(),
            );
        }
        if let Some(note) = s.git.delete_note(&q.path, folder) {
            details = details.child(
                text(note)
                    .w_full()
                    .font(theme::CAPTION)
                    .color(theme::text())
                    .wrap(),
            );
        }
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
        // armed for this path only, and only while the rows and the target stay as they were
        let armed = s
            .armed_delete
            .as_ref()
            .is_some_and(|armed| armed.0 == q.path && *armed == s.seen(&q.path));
        let path = q.path.clone();
        let first = if armed {
            button(format!("queued-delete-{i}"), "Cancel")
                .child(text("Cancel").font(theme::LABEL).color(theme::text()))
                .on_press(|s: &mut State| s.armed_delete = None)
        } else {
            filled_button(format!("queued-delete-{i}"), "Delete").on_press(move |s: &mut State| {
                s.armed_delete = Some(s.seen(&path));
            })
        };
        let path = q.path.clone();
        let second = if armed {
            filled_button(format!("queued-real-{i}"), "Delete for real").on_press(
                move |s: &mut State| {
                    // looked at again, the index may have changed since this was drawn
                    if s.armed_delete.take() == Some(s.seen(&path)) {
                        s.delete_queued(&path);
                    }
                },
            )
        } else {
            button(format!("queued-keep-{i}"), "Keep")
                .child(text("Keep").font(theme::LABEL).color(theme::text()))
                .on_press(move |s: &mut State| {
                    // rows move up after this, nothing may stay armed under the mouse
                    s.armed_delete = None;
                    s.keep_queued(&path);
                })
        };
        list = list.child(
            row()
                .w_full()
                .gap(theme::GAP)
                .items_start()
                .child(preview)
                .child(details)
                .child(first.w(BUTTON_W))
                .child(second.w(BUTTON_W)),
        );
    }
    let dialog = col()
        .key("queued-dialog")
        .role("dialog")
        .label("Queued for deletion")
        .modal(true, State::close_queued)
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
                    filled_button("queued-close", "Close").on_press(State::close_queued),
                ),
        )
        .child(
            text(
                "Files and folders suggested by coding agents or picked in Find duplicates. Delete puts one in the Windows Recycle Bin and leaves it alone if Windows cannot. Keep removes it from this list.",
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

//! the export button, its menu and dialogs, and the thread that does the sending

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use rune::{El, FileDialogOptions, Tx, Waker, col, icon, row, spacer, text};
use rune_kit::glyphs::CHEVRON_DOWN;
use rune_kit::{Menu, MenuEntry, MenuItem, Placement};
use yoink::export::{self, App, Editor, OnConflict, Program, Sending};
use yoink::library::File;
use yoink::materials::Material;

use crate::state::{State, folder_name};
use crate::theme;
use crate::widgets::{button, filled_button};

const BLENDER: &str = "Blender";
const UNREAL: &str = "Unreal Engine";
const FOLDER: &str = "Copy to folder";
const MENU: &str = "export-menu";

/// where files go; settings remember it by name
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Blender,
    Unreal,
    App(App),
    Program(Program),
    Folder,
}

impl Target {
    fn name(&self) -> &str {
        match self {
            Target::Blender => BLENDER,
            Target::Unreal => UNREAL,
            Target::App(app) => app.name(),
            Target::Program(program) => &program.name,
            Target::Folder => FOLDER,
        }
    }
}

/// work for the thread, each of which may block for seconds
#[derive(Debug, PartialEq)]
pub enum Job {
    Blenders,
    Blender(Sending),
    Apps,
    App(App, Vec<PathBuf>),
    /// sends at once if exactly one editor answers
    FindUnreal(Sending),
    Unreal(Editor, Sending),
    Program(Program, Vec<PathBuf>),
    /// `how` is none until the user has been asked about taken names
    Copy {
        folder: PathBuf,
        files: Vec<PathBuf>,
        how: Option<OnConflict>,
        roots: Vec<PathBuf>,
    },
}

#[derive(Debug)]
pub enum Done {
    Blenders(Vec<PathBuf>),
    /// the installed ones
    Apps(Vec<App>),
    Sent(Result<String, String>),
    NoEditor(String, Sending),
    Editors(Vec<Editor>, Sending),
    Conflicts(PathBuf, Vec<PathBuf>, usize),
}

pub(crate) fn perform(job: Job) -> Done {
    match job {
        Job::Blenders => Done::Blenders(export::blenders()),
        Job::Blender(sending) => Done::Sent(export::send_to_blender(&sending)),
        Job::Apps => {
            let all = App::ALL.into_iter();
            Done::Apps(all.filter(|app| app.installed().is_some()).collect())
        }
        Job::App(app, files) => Done::Sent(app.send(&files)),
        Job::FindUnreal(sending) => match export::unreal_editors() {
            Err(why) => Done::NoEditor(why, sending),
            Ok(editors) if editors.len() == 1 => {
                Done::Sent(export::send_to_unreal(&editors[0], &sending))
            }
            Ok(editors) => Done::Editors(editors, sending),
        },
        Job::Unreal(editor, sending) => Done::Sent(export::send_to_unreal(&editor, &sending)),
        Job::Program(program, files) => Done::Sent(export::open_in(&program, &files)),
        Job::Copy {
            folder,
            files,
            how,
            roots,
        } => {
            if how.is_none() {
                // copying nothing refuses a folder in the library before anything is asked
                if let Err(e) = export::copy_to(&folder, &[], OnConflict::Skip, &roots) {
                    return Done::Sent(Err(e));
                }
                let taken = export::conflicts(&folder, &files).len();
                if taken > 0 {
                    return Done::Conflicts(folder, files, taken);
                }
            }
            // a name taken since the check is skipped
            let how = how.unwrap_or(OnConflict::Skip);
            Done::Sent(export::copy_to(&folder, &files, how, &roots))
        }
    }
}

pub enum Dialog {
    NoEditor(String, Sending),
    Editors(Vec<Editor>, Sending),
    Conflicts(PathBuf, Vec<PathBuf>, usize),
}

#[derive(Default)]
pub struct Exporting {
    pub menu: bool,
    // the submenu of programs to remove is showing
    removing: bool,
    pub blenders: Vec<PathBuf>,
    pub apps: Vec<App>,
    /// what the button says while a job runs
    pub busy: Option<String>,
    pub dialog: Option<Dialog>,
    /// how the last export went, for the status bar
    pub done: Option<String>,
    // missing files of the running export
    left_out: usize,
    worker: Option<(Sender<Job>, Receiver<Done>)>,
    waker: Option<Waker>,
}

impl Exporting {
    pub fn start(&mut self, waker: Waker) {
        self.waker = Some(waker);
        self.send(Job::Blenders);
        self.send(Job::Apps);
    }

    fn send(&mut self, job: Job) {
        let waker = self.waker.clone();
        let (jobs, _) = self.worker.get_or_insert_with(|| {
            let (jobs, todo) = mpsc::channel();
            let (answer, answers) = mpsc::channel();
            std::thread::spawn(move || {
                for job in todo {
                    if answer.send(perform(job)).is_err() {
                        break;
                    }
                    if let Some(wake) = &waker {
                        wake();
                    }
                }
            });
            (jobs, answers)
        });
        // fails only if the thread died, and then there is nothing to tell it
        let _ = jobs.send(job);
    }

    /// hands the jobs to a test instead of the thread, so that nothing is ever started
    #[cfg(test)]
    pub fn capture(&mut self) -> (Receiver<Job>, Sender<Done>) {
        let (jobs, todo) = mpsc::channel();
        let (answer, answers) = mpsc::channel();
        self.worker = Some((jobs, answers));
        (todo, answer)
    }
}

impl State {
    pub fn poll_export(&mut self) -> bool {
        let worker = self.exporting.worker.iter();
        let answers: Vec<Done> = worker.flat_map(|(_, rx)| rx.try_iter()).collect();
        let changed = !answers.is_empty();
        for done in answers {
            if let Done::Blenders(found) = done {
                self.exporting.blenders = found;
                continue;
            }
            if let Done::Apps(found) = done {
                self.exporting.apps = found;
                continue;
            }
            self.exporting.busy = None;
            match done {
                Done::Blenders(_) | Done::Apps(_) => {}
                Done::Sent(result) => self.exported(result),
                Done::NoEditor(why, sending) => {
                    self.exporting.dialog = Some(Dialog::NoEditor(why, sending));
                }
                Done::Editors(editors, sending) => {
                    self.exporting.dialog = Some(Dialog::Editors(editors, sending));
                }
                Done::Conflicts(folder, files, n) => {
                    self.exporting.dialog = Some(Dialog::Conflicts(folder, files, n));
                }
            }
        }
        changed
    }

    fn exported(&mut self, result: Result<String, String>) {
        let failed = match &result {
            Ok(message) => message.contains(". Failed: "),
            Err(_) => true,
        };
        let mut message = result.unwrap_or_else(|e| e);
        let n = std::mem::take(&mut self.exporting.left_out);
        if n > 0 {
            let files = if n == 1 { "file" } else { "files" };
            message = format!("{message}. {n} missing {files} left out");
        }
        if failed {
            self.error = Some(message);
        } else {
            self.exporting.done = Some(message);
        }
    }

    /// the remembered target, or Blender before there is one
    pub fn last_target(&self) -> Option<Target> {
        let name = self.settings.target.as_str();
        let program = self.settings.programs.iter().find(|p| p.name == name);
        let nothing_for = |takes: fn(&File) -> bool| {
            !self.selection.is_empty() && self.selection.every(|f| !takes(f))
        };
        // a program the user added under the same name goes first
        let app = App::ALL.into_iter().find(|a| a.name() == name);
        if let Some(app) = app.filter(|_| program.is_none()) {
            if !self.selection.is_empty() && self.selection.every(|f| !app.takes(f)) {
                return Some(Target::Folder);
            }
            if self.exporting.apps.contains(&app) {
                return Some(Target::App(app));
            }
        }
        match name {
            BLENDER | "" if nothing_for(export::blender_takes) => Some(Target::Folder),
            UNREAL if nothing_for(export::unreal_takes) => Some(Target::Folder),
            BLENDER => Some(Target::Blender),
            UNREAL => Some(Target::Unreal),
            FOLDER => Some(Target::Folder),
            _ => program
                .map(|p| Target::Program(p.clone()))
                .or_else(|| (!self.exporting.blenders.is_empty()).then_some(Target::Blender)),
        }
    }

    /// Ctrl+E and the left part of the button
    pub fn export_last(&mut self, tx: &mut Tx) {
        if self.exporting.dialog.is_some() || self.confirm_delete.is_some() {
            return;
        }
        match self.last_target() {
            Some(target) => self.export_to(target, tx),
            None => self.open_export_menu(),
        }
    }

    fn open_export_menu(&mut self) {
        if self.selection.is_empty() {
            return;
        }
        // the menu hangs on the button in the details
        self.details_open = Some(true);
        self.exporting.menu = true;
        self.exporting.removing = false;
        if self.exporting.busy.is_none() {
            self.exporting.send(Job::Blenders);
            self.exporting.send(Job::Apps);
        }
    }

    // the selected files that are there, and how many are not
    fn exportable(&self) -> (Vec<PathBuf>, usize) {
        let picked = self.selection.sample(self.selection.len());
        let there: Vec<PathBuf> = picked
            .iter()
            .filter(|f| !f.missing)
            .map(|f| PathBuf::from(&f.path))
            .collect();
        let gone = picked.len() - there.len();
        (there, gone)
    }

    pub fn export_to(&mut self, target: Target, tx: &mut Tx) {
        self.exporting.menu = false;
        if self.still_exporting() {
            return;
        }
        if self.selection.is_empty() {
            return;
        }
        let (files, gone) = self.exportable();
        if files.is_empty() {
            self.error = Some("The selected files are missing, so nothing was exported.".into());
            return;
        }
        if target == Target::Folder {
            return pick_folder(files, gone, tx);
        }
        self.remember(&target);
        let (words, job) = match target {
            Target::Blender => ("Sending to Blender".into(), Job::Blender(files.into())),
            Target::Unreal => ("Sending to Unreal".into(), Job::FindUnreal(files.into())),
            Target::App(app) => (format!("Sending to {}", app.name()), Job::App(app, files)),
            Target::Program(p) => (format!("Opening in {}", p.name), Job::Program(p, files)),
            Target::Folder => return,
        };
        self.exporting.left_out = gone;
        self.begin(words, job);
    }

    // says so when an export is still running
    fn still_exporting(&mut self) -> bool {
        let Some(busy) = &self.exporting.busy else {
            return false;
        };
        self.exporting.done = Some(format!("One export at a time. Still {}", lower(busy)));
        true
    }

    /// sends sets of maps to Blender or Unreal as materials
    pub fn send_materials(&mut self, target: Target, materials: Vec<Material>) {
        if self.still_exporting() || materials.is_empty() {
            return;
        }
        let sending = Sending {
            materials,
            ..Sending::default()
        };
        let (words, job) = match target {
            Target::Blender => ("Sending to Blender", Job::Blender(sending)),
            Target::Unreal => ("Sending to Unreal", Job::FindUnreal(sending)),
            _ => return,
        };
        self.exporting.left_out = 0;
        self.begin(words.into(), job);
    }

    fn remember(&mut self, target: &Target) {
        if self.settings.target != target.name() {
            self.settings.target = target.name().to_owned();
            self.save_settings();
        }
    }

    fn begin(&mut self, words: String, job: Job) {
        self.exporting.busy = Some(words);
        self.exporting.done = None;
        self.exporting.dialog = None;
        self.exporting.send(job);
    }

    pub fn copy_into(&mut self, folder: PathBuf, files: Vec<PathBuf>, how: Option<OnConflict>) {
        let roots = self.lib.roots.iter().map(PathBuf::from).collect();
        let job = Job::Copy {
            folder,
            files,
            how,
            roots,
        };
        self.begin("Copying to folder".into(), job);
    }

    /// adds the program under the name of its file, numbered if that is taken
    pub fn add_program(&mut self, exe: PathBuf) {
        if self.settings.programs.iter().any(|p| p.exe == exe) {
            return;
        }
        let stem = exe.file_stem().unwrap_or_default().to_string_lossy();
        let taken = |name: &str| {
            let builtin = [BLENDER, UNREAL, FOLDER]
                .into_iter()
                .chain(App::ALL.map(App::name));
            let added = self.settings.programs.iter().map(|p| p.name.as_str());
            builtin.chain(added).any(|n| n.eq_ignore_ascii_case(name))
        };
        let mut name = stem.to_string();
        for n in 2.. {
            if !taken(&name) {
                break;
            }
            name = format!("{stem} {n}");
        }
        self.exporting.done = Some(format!("{name} added to the export list"));
        self.settings.programs.push(Program { name, exe });
        self.save_settings();
    }

    pub fn remove_program(&mut self, name: &str) {
        self.settings.programs.retain(|p| p.name != name);
        if self.settings.target == name {
            self.settings.target.clear();
        }
        self.exporting.menu = false;
        self.save_settings();
    }
}

// "Sending to Blender" in the middle of a sentence
fn lower(words: &str) -> String {
    let mut chars = words.chars();
    let first = chars.next().into_iter().flat_map(char::to_lowercase);
    first.chain(chars).collect()
}

fn pick_folder(files: Vec<PathBuf>, gone: usize, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: FOLDER.into(),
        ..Default::default()
    };
    tx.open_folder(options, move |s: &mut State, answer, _| match answer {
        Ok(Some(folder)) => {
            s.remember(&Target::Folder);
            s.exporting.left_out = gone;
            s.copy_into(folder, files, None);
        }
        Ok(None) => {}
        Err(e) => s.error = Some(format!("Could not show the folder dialog: {e}")),
    });
}

fn pick_program(tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "Add program".into(),
        ..Default::default()
    }
    .filter("Programs", &["exe"]);
    tx.open_file(options, |s: &mut State, answer, _| match answer {
        Ok(Some(exe)) => s.add_program(exe),
        Ok(None) => {}
        Err(e) => s.error = Some(format!("Could not show the file dialog: {e}")),
    });
}

fn button_label(s: &State) -> String {
    if let Some(busy) = &s.exporting.busy {
        return busy.clone();
    }
    let n = s.selection.len();
    let count = if n > 1 {
        format!(" {}", crate::format::grouped(n))
    } else {
        String::new()
    };
    match s.last_target() {
        None => format!("Export{count}"),
        Some(Target::Folder) => format!("Copy{count} to folder"),
        Some(Target::Unreal) => format!("Export{count} to Unreal"),
        Some(target) => format!("Export{count} to {}", target.name()),
    }
}

// one half of the export button
fn half(key: &'static str, name: &str) -> El {
    button(key, name)
        .h(theme::EXPORT_H)
        .fill(theme::accent())
        .hover_fill(theme::accent_hover())
        .press_fill(theme::accent_press())
}

/// the split button in the details panel
pub fn export_button(s: &State) -> El {
    let label = button_label(s);
    let main = half("export", &label)
        .w(0.0)
        .grow(1.0)
        .child(
            text(label.clone())
                .shrink()
                .min_w(0.0)
                .truncate_middle()
                .help_when_truncated(label)
                .font(theme::LABEL)
                .color(theme::accent_ink()),
        )
        .on_press(State::export_last);
    let arrow = half("export-targets", "Choose where to export")
        .w(theme::EXPORT_H)
        .px(0.0)
        .help("Choose where to export")
        .child(icon(&CHEVRON_DOWN, theme::ICON).color(theme::accent_ink()))
        .on_press(|s: &mut State| s.open_export_menu());
    let trigger = Menu::new(MENU)
        .trigger(arrow)
        .open(s.exporting.menu)
        .build_trigger(&theme::kit());
    row()
        .w_full()
        .shrink_by(0.0)
        .gap(theme::LINE_W)
        .child(main)
        .child(trigger)
}

/// what the last export did, for the status bar
pub fn result(s: &State) -> Option<El> {
    let done = s.exporting.done.clone()?;
    Some(
        text(done.clone())
            .key("exported")
            .shrink()
            .min_w(0.0)
            .truncate_middle()
            .help_when_truncated(done)
            .font(theme::CAPTION)
            .color(theme::text()),
    )
}

fn menu(s: &State) -> Menu {
    let to = |label: String, key: String, target: Target| {
        MenuItem::new(label)
            .key(key)
            .on_select_tx(move |s: &mut State, tx: &mut Tx| s.export_to(target.clone(), tx))
    };
    let mut menu = Menu::new(MENU)
        .label("Export to")
        .placement(Placement::BottomEnd)
        .min_width(theme::MENU_W)
        .open(true)
        .on_close(|s: &mut State| s.exporting.menu = false);
    let some = |takes: fn(&File) -> bool| !s.selection.every(|f| !takes(f));
    let blender = s.exporting.blenders.first();
    if let Some(newest) = blender.filter(|_| some(export::blender_takes)) {
        // only the newest can be sent to, so its folder name says which that is
        let folder = newest.parent().map(Path::to_string_lossy);
        let name = match folder {
            Some(folder) if s.exporting.blenders.len() > 1 => folder_name(&folder).to_owned(),
            _ => BLENDER.into(),
        };
        menu = menu.item(to(name, "to-blender".into(), Target::Blender));
    }
    if some(export::unreal_takes) {
        menu = menu.item(to(UNREAL.into(), "to-unreal".into(), Target::Unreal));
    }
    for &app in &s.exporting.apps {
        if !s.selection.every(|f| !app.takes(f)) {
            let key = match app {
                App::Houdini => "to-houdini",
                App::Maya => "to-maya",
                App::Painter => "to-painter",
            };
            menu = menu.item(to(app.name().into(), key.into(), Target::App(app)));
        }
    }
    for (i, p) in s.settings.programs.iter().enumerate() {
        let target = Target::Program(p.clone());
        menu = menu.item(to(p.name.clone(), format!("to-program-{i}"), target));
    }
    menu = menu
        .separator()
        .item(
            MenuItem::new("Add program...")
                .key("add-program")
                .on_select_tx(|s: &mut State, tx: &mut Tx| {
                    s.exporting.menu = false;
                    pick_program(tx);
                }),
        )
        .item(to(
            format!("{FOLDER}..."),
            "to-folder".into(),
            Target::Folder,
        ));
    if !s.settings.programs.is_empty() {
        let programs = s.settings.programs.iter().map(|p| {
            let name = p.name.clone();
            MenuEntry::item(
                MenuItem::new(&p.name)
                    .a11y_label(format!("Remove {}", p.name))
                    .on_select(move |s: &mut State| s.remove_program(&name)),
            )
        });
        menu = menu.item(
            MenuItem::new("Remove program")
                .key("remove-program")
                .submenu(programs.collect(), s.exporting.removing)
                .on_submenu(|s: &mut State, open| s.exporting.removing = open),
        );
    }
    menu
}

fn close_dialog(s: &mut State) {
    s.exporting.dialog = None;
    s.exporting.left_out = 0;
}

fn dialog_button(key: &str, label: &str) -> El {
    filled_button(key, label)
}

fn say(words: String) -> El {
    text(words)
        .w_full()
        .wrap()
        .font(theme::BODY)
        .color(theme::text_dim())
}

// the frame of every export dialog: a title over its parts
fn framed(title: String, parts: Vec<El>) -> El {
    let dialog = col()
        .key("export-dialog")
        .role("dialog")
        .label(title.clone())
        .modal(true, close_dialog)
        .w(theme::DIALOG_W)
        .padding(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .radius(theme::RADIUS_TILE)
        .fill(theme::panel())
        .border(theme::LINE_W, theme::line())
        .child(
            text(title)
                .w_full()
                .wrap()
                .font(theme::TITLE)
                .color(theme::text()),
        )
        .children(parts);
    col()
        .key("export-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(theme::scrim())
        .center()
        .child(dialog)
}

fn buttons(buttons: Vec<El>) -> El {
    row()
        .w_full()
        .gap(theme::GAP)
        .child(spacer())
        .children(buttons)
}

fn dialog(dialog: &Dialog) -> El {
    let cancel = |label| dialog_button("export-cancel", label).on_press(close_dialog);
    match dialog {
        Dialog::NoEditor(why, sending) => {
            let sending = sending.clone();
            let again = dialog_button("try-again", "Try again")
                .autofocus()
                .on_press(move |s: &mut State| {
                    s.begin("Sending to Unreal".into(), Job::FindUnreal(sending.clone()));
                });
            framed(
                "Unreal did not answer".into(),
                vec![say(why.clone()), buttons(vec![cancel("Close"), again])],
            )
        }
        Dialog::Editors(editors, sending) => {
            let mut parts = vec![say("Several Unreal editors are running.".into())];
            for (i, editor) in editors.iter().enumerate() {
                let (editor, sending) = (editor.clone(), sending.clone());
                let mut pick = dialog_button(&format!("editor-{i}"), &editor.project).on_press(
                    move |s: &mut State| {
                        let job = Job::Unreal(editor.clone(), sending.clone());
                        s.begin("Sending to Unreal".into(), job);
                    },
                );
                if i == 0 {
                    pick = pick.autofocus();
                }
                parts.push(pick);
            }
            parts.push(buttons(vec![cancel("Cancel")]));
            framed("Which project?".into(), parts)
        }
        Dialog::Conflicts(folder, files, n) => {
            let name = folder.file_name().unwrap_or(folder.as_os_str());
            let title = format!(
                "{} already {} in {}",
                if *n == 1 {
                    "1 file".to_owned()
                } else {
                    format!("{} files", crate::format::grouped(*n))
                },
                if *n == 1 { "exists" } else { "exist" },
                name.to_string_lossy()
            );
            let pick = |key, label, how| {
                let (folder, files) = (folder.clone(), files.clone());
                dialog_button(key, label).on_press(move |s: &mut State| {
                    s.copy_into(folder.clone(), files.clone(), Some(how));
                })
            };
            let row = buttons(vec![
                pick("skip", "Skip", OnConflict::Skip).autofocus(),
                pick("keep-both", "Keep both", OnConflict::KeepBoth),
                pick("replace", "Replace", OnConflict::Replace),
                cancel("Cancel"),
            ]);
            framed(title, vec![row])
        }
    }
}

/// the menu and the dialogs, which lie over the whole window
pub fn overlay(s: &State) -> Vec<El> {
    let mut layer = Vec::new();
    // without the button there is nothing to hang the menu on
    if s.exporting.menu && s.details_shown() && !s.selection.is_empty() {
        menu(s).build_overlay(&theme::kit(), &mut layer);
    }
    layer.extend(s.exporting.dialog.as_ref().map(dialog));
    layer
}

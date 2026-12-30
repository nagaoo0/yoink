//! the Settings window: the local AI connection, tagging rules and vocabulary
//!
//! What is saved here is `tagging.json` in the data folder, which
//! `scripts/tag_library.py` reads when it tags the library.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use rune::{El, ScrollSpec, TextEdit, col, icon, row, spacer, text};
use rune_kit::glyphs::{CHECK, WARNING};
use rune_kit::{Slider, TextArea, TextInput};
use yoink::library::Synonyms;
use yoink::tagging::{Provider, Tagging, installed_models, parse_vocab, same_model};

use crate::state::State;
use crate::theme;
use crate::widgets::{button, filled_button, hline};

/// what the Settings window holds while it is open: the saved settings as fields to edit
pub struct TagSettings {
    /// the saved settings, so what the window does not show is kept on save
    base: Tagging,
    pub provider: Provider,
    pub host: TextEdit,
    pub model: TextEdit,
    /// empty turns the vision pass off
    pub vision: TextEdit,
    pub rules: TextEdit,
    pub auto_rules: TextEdit,
    pub vocab: TextEdit,
    /// comma or space separated extensions to leave out of the library view
    pub hidden: TextEdit,
    pub ignored: TextEdit,
    pub makers: TextEdit,
    pub delete_mb: TextEdit,
    pub default_list: bool,
    pub zips: bool,
    pub allow_git: bool,
    pub no_anim: bool,
    pub hover: bool,
    pub max_tags: u32,
    pub concurrency: u32,
    pub include_tagged: bool,
    /// why the last save was refused
    pub error: Option<String>,
    pub probe: Option<Probe>,
    /// what the last successful check found
    pub models: Vec<String>,
    rx: Option<Receiver<Result<Vec<String>, String>>>,
}

#[derive(Clone, Debug)]
pub enum Probe {
    Checking,
    Done(Result<Vec<String>, String>),
}

impl TagSettings {
    fn from_config(config: &Tagging) -> TagSettings {
        TagSettings {
            base: config.clone(),
            provider: config.ai.provider,
            host: TextEdit::new(config.ai.host.clone()),
            model: TextEdit::new(config.ai.model.clone()),
            vision: TextEdit::new(config.ai.vision_model.clone()),
            rules: TextEdit::new(config.tags.rules.clone()),
            auto_rules: TextEdit::new(config.tags.auto_rules.clone()),
            vocab: TextEdit::new(config.tags.vocab.clone()),
            hidden: TextEdit::default(),
            ignored: TextEdit::default(),
            makers: TextEdit::default(),
            delete_mb: TextEdit::default(),
            default_list: false,
            zips: true,
            allow_git: false,
            no_anim: false,
            hover: false,
            max_tags: config.tags.max_tags,
            concurrency: config.ai.concurrency,
            include_tagged: config.tags.include_tagged,
            error: None,
            probe: None,
            models: Vec::new(),
            rx: None,
        }
    }

    fn to_config(&self) -> Tagging {
        let mut config = self.base.clone();
        config.ai.provider = self.provider;
        config.ai.host = self.host.text.clone();
        config.ai.model = self.model.text.clone();
        config.ai.vision_model = self.vision.text.clone();
        config.ai.concurrency = self.concurrency;
        config.tags.max_tags = self.max_tags;
        config.tags.include_tagged = self.include_tagged;
        config.tags.rules = self.rules.text.clone();
        config.tags.auto_rules = self.auto_rules.text.clone();
        config.tags.vocab = self.vocab.text.clone();
        config
    }
}

impl State {
    pub fn open_tag_settings(&mut self) {
        let config = self
            .data_dir
            .as_ref()
            .map_or_else(Tagging::default, |dir| Tagging::load(dir));
        let mut draft = TagSettings::from_config(&config);
        draft.hidden = TextEdit::new(self.settings.hidden_extensions.join(", "));
        draft.ignored = TextEdit::new(self.settings.ignored_folders.join(", "));
        draft.makers = TextEdit::new(if self.settings.max_thumb_makers == 0 {
            String::new()
        } else {
            self.settings.max_thumb_makers.to_string()
        });
        draft.delete_mb = TextEdit::new(if self.settings.max_delete_mb == 0 {
            String::new()
        } else {
            self.settings.max_delete_mb.to_string()
        });
        draft.default_list = self.settings.list;
        draft.zips = !self.settings.zips_off;
        draft.allow_git = self.settings.git_allow_custom;
        draft.no_anim = self.settings.no_animations;
        draft.hover = !self.settings.hover_off;
        self.tag_settings = Some(Box::new(draft));
    }

    pub fn close_tag_settings(&mut self) {
        self.tag_settings = None;
    }

    pub fn open_data_folder(&mut self, tx: &mut rune::Tx) {
        let Some(dir) = &self.data_dir else {
            return;
        };
        if let Err(e) = tx.reveal_path(dir) {
            self.error = Some(format!("Could not open {}: {e}", dir.display()));
        }
    }

    pub fn reset_app_settings(&mut self) {
        // also closes the listener
        if self.settings.agents_on {
            self.toggle_agents_setting();
        }
        let zips_were_off = self.settings.zips_off;
        self.settings = crate::settings::Settings::default();
        if zips_were_off {
            self.look_in_zips(true);
        }
        yoink::scan::set_ignored(Vec::new());
        yoink::thumbs::set_max_makers(0);
        self.save_settings();
        self.apply_quick_shortcut();
        self.tag_settings = None;
        self.query_changed();
    }

    /// checks the fields, writes tagging.json and closes the window; on a mistake it stays open
    pub fn save_tag_settings(&mut self) {
        let Some(draft) = self.tag_settings.as_mut() else {
            return;
        };
        let mut config = draft.to_config();
        if let Err(e) = config.tidy() {
            draft.error = Some(e);
            return;
        }
        if let Some(dir) = &self.data_dir
            && let Err(e) = config.save(dir)
        {
            draft.error = Some(format!("Could not save the settings: {e}"));
            return;
        }
        let synonyms = Arc::new(Synonyms::new(&config.vocab_entries()));
        let mut hidden: Vec<String> = draft
            .hidden
            .text
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        hidden.sort();
        hidden.dedup();
        let parse_list = |text: &str| -> Vec<String> {
            let mut list: Vec<String> = text
                .split(|c: char| c == ',' || c.is_whitespace())
                .map(|e| e.trim().to_ascii_lowercase())
                .filter(|e| !e.is_empty())
                .collect();
            list.sort();
            list.dedup();
            list
        };
        let makers_text = draft.makers.text.trim().to_owned();
        let makers = if makers_text.is_empty() {
            Ok(0u8)
        } else {
            makers_text.parse::<u8>().map(|n| n.min(16))
        };
        let delete_text = draft.delete_mb.text.trim().to_owned();
        let delete_mb = if delete_text.is_empty() {
            Ok(0u64)
        } else {
            delete_text.parse::<u64>()
        };
        let (Ok(makers), Ok(delete_mb)) = (makers, delete_mb) else {
            draft.error = Some("Thumbnail makers and delete limit must be whole numbers".into());
            return;
        };
        let changed = hidden != self.settings.hidden_extensions;
        let ignored = parse_list(&draft.ignored.text);
        let ignored_changed = ignored != self.settings.ignored_folders;
        let default_list = draft.default_list;
        let zips_off = !draft.zips;
        let allow_git = draft.allow_git;
        let no_anim = draft.no_anim;
        let hover = draft.hover;
        self.settings.hidden_extensions = hidden;
        self.settings.ignored_folders = ignored;
        self.settings.max_thumb_makers = makers;
        self.settings.max_delete_mb = delete_mb;
        self.settings.list = default_list;
        let zips_changed = zips_off != self.settings.zips_off;
        self.settings.zips_off = zips_off;
        self.settings.git_allow_custom = allow_git;
        self.settings.no_animations = no_anim;
        self.settings.hover_off = !hover;
        yoink::scan::set_ignored(self.settings.ignored_folders.clone());
        yoink::thumbs::set_max_makers(makers as usize);
        self.save_settings();
        self.tag_settings = None;
        if zips_changed {
            self.look_in_zips(!zips_off);
        }
        let vocab_changed = *self.synonyms != *synonyms;
        if vocab_changed {
            self.synonyms = synonyms;
        }
        if ignored_changed && let Some(indexer) = &self.indexer {
            for root in &self.lib.roots {
                indexer.rescan(root);
            }
        }
        if changed || vocab_changed {
            self.query_changed();
        }
    }

    fn look_in_zips(&self, on: bool) {
        match &self.indexer {
            Some(indexer) => indexer.look_in_zips(on),
            None => yoink::packed::set_on(on),
        }
    }

    /// asks the server at the address in the field (Ollama or LM Studio) which models it has, off the UI thread
    pub fn test_ai_connection(&mut self) {
        let Some(draft) = self.tag_settings.as_mut() else {
            return;
        };
        let host = draft.host.text.trim().trim_end_matches('/').to_owned();
        let provider = draft.provider;
        let (tx, rx) = mpsc::channel();
        draft.error = None;
        draft.probe = Some(Probe::Checking);
        draft.rx = Some(rx);
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let result = installed_models(provider, &host, Duration::from_secs(5));
            let _ = tx.send(result);
            if let Some(wake) = waker {
                wake();
            }
        });
    }

    /// takes in the answer of a connection test when it has arrived
    pub fn poll_ai_probe(&mut self) -> bool {
        let Some(draft) = self.tag_settings.as_mut() else {
            return false;
        };
        let Some(rx) = &draft.rx else {
            return false;
        };
        match rx.try_recv() {
            Ok(result) => {
                draft.rx = None;
                if let Ok(models) = &result {
                    draft.models = models.clone();
                }
                draft.probe = Some(Probe::Done(result));
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                draft.rx = None;
                draft.probe = Some(Probe::Done(Err("The check stopped unexpectedly.".into())));
                true
            }
        }
    }

    /// the address changed, so an older answer is about another computer
    pub fn ai_address_changed(&mut self) {
        if let Some(draft) = self.tag_settings.as_mut() {
            draft.error = None;
            draft.probe = None;
            draft.models.clear();
            draft.rx = None;
        }
    }

    pub fn clear_settings_error(&mut self) {
        if let Some(draft) = self.tag_settings.as_mut() {
            draft.error = None;
        }
    }

    /// switches between Ollama and LM Studio; an address still on the other one's default follows
    pub fn set_ai_provider(&mut self, provider: Provider) {
        let Some(draft) = self.tag_settings.as_mut() else {
            return;
        };
        if draft.provider == provider {
            return;
        }
        let host = draft.host.text.trim().trim_end_matches('/').to_owned();
        if host.is_empty() || host.eq_ignore_ascii_case(draft.provider.default_host()) {
            draft.host = TextEdit::new(provider.default_host());
        }
        draft.provider = provider;
        draft.error = None;
        draft.probe = None;
        draft.models.clear();
        draft.rx = None;
    }

    pub fn use_tag_model(&mut self, model: &str) {
        if let Some(draft) = self.tag_settings.as_mut() {
            draft.model = TextEdit::new(model);
        }
    }

    pub fn use_tag_vision_model(&mut self, model: &str) {
        if let Some(draft) = self.tag_settings.as_mut() {
            draft.vision = TextEdit::new(model);
        }
    }

    pub fn toggle_include_tagged(&mut self) {
        if let Some(draft) = self.tag_settings.as_mut() {
            draft.include_tagged = !draft.include_tagged;
        }
    }

    pub fn set_max_tags(&mut self, n: u32) {
        if let Some(draft) = self.tag_settings.as_mut() {
            draft.max_tags = n;
        }
    }

    pub fn set_ai_concurrency(&mut self, n: u32) {
        if let Some(draft) = self.tag_settings.as_mut() {
            draft.concurrency = n;
        }
    }
}

pub(crate) fn caption(words: impl Into<String>) -> El {
    text(words.into())
        .w_full()
        .wrap()
        .font(theme::CAPTION)
        .color(theme::text_dim())
}

pub(crate) fn heading(words: &str) -> El {
    text(words.to_owned())
        .font(theme::SECTION)
        .color(theme::text())
}

fn label(words: &str) -> El {
    text(words.to_owned())
        .font(theme::LABEL)
        .color(theme::text_dim())
}

/// how to get a model the server does not list yet
fn missing_hint(provider: Provider, model: &str) -> String {
    match provider {
        Provider::Ollama => format!("Pull it with: ollama pull {model}"),
        Provider::LmStudio => "Download it in LM Studio, then start its local server.".to_owned(),
    }
}

fn status_line(draft: &TagSettings) -> Option<El> {
    let provider = draft.provider;
    let line = match draft.probe.as_ref()? {
        Probe::Checking => row().key("ai-status").w_full().child(
            text(format!(
                "Checking {} at {}...",
                provider.label(),
                draft.host.text.trim()
            ))
            .font(theme::CAPTION)
            .color(theme::text_dim()),
        ),
        Probe::Done(Ok(models)) => {
            let wanted = draft.model.text.trim().to_owned();
            let installed = models.iter().any(|m| same_model(m, &wanted));
            let words = if models.is_empty() {
                format!(
                    "Connected to {}, but it lists no models yet. {}",
                    provider.label(),
                    missing_hint(provider, &wanted)
                )
            } else if wanted.is_empty() || installed {
                format!("Connected. {wanted} is available.")
            } else {
                format!(
                    "Connected to {}, but {wanted} is not in its list. {}",
                    provider.label(),
                    missing_hint(provider, &wanted)
                )
            };
            row()
                .key("ai-status")
                .w_full()
                .gap(theme::GAP_TIGHT)
                .center_y()
                .child(icon(&CHECK, theme::ICON_SMALL).color(theme::text()))
                .child(
                    text(words)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap()
                        .font(theme::CAPTION)
                        .color(theme::text()),
                )
        }
        Probe::Done(Err(e)) => row()
            .key("ai-status")
            .w_full()
            .gap(theme::GAP_TIGHT)
            .center_y()
            .child(icon(&WARNING, theme::ICON_SMALL).color(theme::danger()))
            .child(
                text(format!("Could not connect: {e}"))
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap()
                    .font(theme::CAPTION)
                    .color(theme::danger()),
            ),
    };
    Some(line)
}

fn model_chips(draft: &TagSettings) -> Option<El> {
    if draft.models.is_empty() {
        return None;
    }
    let wanted = draft.model.text.trim();
    let mut chips = row().w_full().gap(theme::GAP_TIGHT).flex_wrap();
    for (i, name) in draft.models.iter().enumerate() {
        let chosen = same_model(name, wanted);
        let pick = name.clone();
        let mut chip = button(format!("use-model-{i}"), name)
            .help(format!("Use {name}"))
            .child(text(name.clone()).font(theme::LABEL).color(if chosen {
                theme::text()
            } else {
                theme::text_dim()
            }));
        if chosen {
            chip = chip.fill(theme::hover());
        }
        chips = chips.child(chip.on_press(move |s: &mut State| s.use_tag_model(&pick)));
    }
    Some(
        col()
            .key("ai-models")
            .w_full()
            .gap(theme::GAP_TIGHT)
            .child(caption("Installed models, click one to use it:"))
            .child(chips),
    )
}

fn vision_chips(draft: &TagSettings) -> Option<El> {
    if draft.models.is_empty() {
        return None;
    }
    let wanted = draft.vision.text.trim();
    let mut chips = row().w_full().gap(theme::GAP_TIGHT).flex_wrap();
    for (i, name) in draft.models.iter().enumerate() {
        let chosen = !wanted.is_empty() && same_model(name, wanted);
        let pick = name.clone();
        let label = format!("Use {name} as vision model");
        let mut chip = button(format!("use-vision-model-{i}"), &label)
            .help(format!("Use {name} as the vision model"))
            .child(text(name.clone()).font(theme::LABEL).color(if chosen {
                theme::text()
            } else {
                theme::text_dim()
            }));
        if chosen {
            chip = chip.fill(theme::hover());
        }
        chips = chips.child(chip.on_press(move |s: &mut State| s.use_tag_vision_model(&pick)));
    }
    Some(
        col()
            .key("ai-vision-models")
            .w_full()
            .gap(theme::GAP_TIGHT)
            .child(caption("Installed models, click one for the vision model:"))
            .child(chips),
    )
}

/// what the vocabulary box says under itself: how many tags there are, or what is wrong with it
fn vocab_note(words: &str) -> (String, bool) {
    match parse_vocab(words) {
        Ok(entries) => (
            format!(
                "{} tag(s). One tag per line; after = write other words that mean the same, like: wood = wooden, timber. Search uses them too, so either word finds the other. The model may only use tags on the left.",
                entries.len()
            ),
            false,
        ),
        Err(e) => (e, true),
    }
}

fn toggle_draft_list(s: &mut State) {
    if let Some(d) = s.tag_settings.as_mut() {
        d.default_list = !d.default_list;
    }
}

fn toggle_draft_zips(s: &mut State) {
    if let Some(d) = s.tag_settings.as_mut() {
        d.zips = !d.zips;
    }
}

fn toggle_draft_git(s: &mut State) {
    if let Some(d) = s.tag_settings.as_mut() {
        d.allow_git = !d.allow_git;
    }
}

fn toggle_draft_anim(s: &mut State) {
    if let Some(d) = s.tag_settings.as_mut() {
        d.no_anim = !d.no_anim;
    }
}

fn toggle_draft_hover(s: &mut State) {
    if let Some(d) = s.tag_settings.as_mut() {
        d.hover = !d.hover;
    }
}

pub(crate) fn check_row(key: &str, label: &str, on: bool, press: fn(&mut State)) -> El {
    let mut mark = col().size(theme::ICON, theme::ICON).center();
    if on {
        mark = mark.child(icon(&CHECK, theme::ICON_SMALL).color(theme::text()));
    }
    button(key, label)
        .role("checkbox")
        .checked(on)
        .fill(theme::control())
        .child(mark)
        .child(text(label).font(theme::LABEL).color(theme::text()))
        .on_press(press)
}

pub fn overlay(s: &State) -> Option<El> {
    let draft = s.tag_settings.as_deref()?;
    let kit = theme::kit();

    let host = TextInput::new(&draft.host)
        .placeholder(draft.provider.default_host())
        .label("Server address")
        .width(None)
        .reveal_caret_on_focus(true)
        .on_edit(|s: &mut State| &mut s.tag_settings.as_mut().unwrap().host)
        .on_change(|s: &mut State, _| s.ai_address_changed())
        .build(&kit)
        .key("set-host");
    let model = TextInput::new(&draft.model)
        .placeholder("qwen3:8b")
        .label("Model")
        .width(None)
        .reveal_caret_on_focus(true)
        .on_edit(|s: &mut State| &mut s.tag_settings.as_mut().unwrap().model)
        .on_change(|s: &mut State, _| s.clear_settings_error())
        .build(&kit)
        .key("set-model");
    let vision = TextInput::new(&draft.vision)
        .placeholder("none")
        .label("Vision model")
        .width(None)
        .reveal_caret_on_focus(true)
        .on_edit(|s: &mut State| &mut s.tag_settings.as_mut().unwrap().vision)
        .on_change(|s: &mut State, _| s.clear_settings_error())
        .build(&kit)
        .key("set-vision");
    let rules = TextArea::new(&draft.rules)
        .rows(8)
        .width(None)
        .label("Tagging rules")
        .return_inserts_newline(true)
        .reveal_caret_on_focus(true)
        .on_edit(|s: &mut State| &mut s.tag_settings.as_mut().unwrap().rules)
        .on_change(|s: &mut State, _| s.clear_settings_error())
        .build(&kit)
        .key("set-rules");
    let auto_rules = TextArea::new(&draft.auto_rules)
        .rows(10)
        .width(None)
        .label("Automatic rules")
        .return_inserts_newline(true)
        .reveal_caret_on_focus(true)
        .on_edit(|s: &mut State| &mut s.tag_settings.as_mut().unwrap().auto_rules)
        .on_change(|s: &mut State, _| s.clear_settings_error())
        .build(&kit)
        .key("set-auto-rules");
    let vocab = TextArea::new(&draft.vocab)
        .rows(12)
        .width(None)
        .label("Vocabulary")
        .return_inserts_newline(true)
        .reveal_caret_on_focus(true)
        .on_edit(|s: &mut State| &mut s.tag_settings.as_mut().unwrap().vocab)
        .on_change(|s: &mut State, _| s.clear_settings_error())
        .build(&kit)
        .key("set-vocab");

    let hidden = TextInput::new(&draft.hidden)
        .placeholder("for example: py, txt, blend1")
        .label("Hidden extensions")
        .width(None)
        .reveal_caret_on_focus(true)
        .on_edit(|s: &mut State| &mut s.tag_settings.as_mut().unwrap().hidden)
        .on_change(|s: &mut State, _| s.clear_settings_error())
        .build(&kit)
        .key("set-hidden");

    let ignored = TextInput::new(&draft.ignored)
        .placeholder("for example: node_modules, __pycache__")
        .label("Ignored folders")
        .width(None)
        .reveal_caret_on_focus(true)
        .on_edit(|s: &mut State| &mut s.tag_settings.as_mut().unwrap().ignored)
        .on_change(|s: &mut State, _| s.clear_settings_error())
        .build(&kit)
        .key("set-ignored");
    let makers = TextInput::new(&draft.makers)
        .placeholder("auto (half the cores)")
        .label("Thumbnail makers at once")
        .width(None)
        .reveal_caret_on_focus(true)
        .on_edit(|s: &mut State| &mut s.tag_settings.as_mut().unwrap().makers)
        .on_change(|s: &mut State, _| s.clear_settings_error())
        .build(&kit)
        .key("set-makers");
    let delete_mb = TextInput::new(&draft.delete_mb)
        .placeholder("no limit")
        .label("Largest delete to Recycle Bin (MB)")
        .width(None)
        .reveal_caret_on_focus(true)
        .on_edit(|s: &mut State| &mut s.tag_settings.as_mut().unwrap().delete_mb)
        .on_change(|s: &mut State, _| s.clear_settings_error())
        .build(&kit)
        .key("set-delete-mb");
    let default_list = check_row(
        "set-default-list",
        "Start in list view",
        draft.default_list,
        toggle_draft_list,
    );
    let zips = check_row(
        "set-zips",
        "Look inside ZIP, RAR and 7z files",
        draft.zips,
        toggle_draft_zips,
    );
    let allow_git = check_row(
        "set-allow-git",
        "Check repos with custom git filters",
        draft.allow_git,
        toggle_draft_git,
    );
    let no_anim = check_row(
        "set-no-anim",
        "No intro or fades",
        draft.no_anim,
        toggle_draft_anim,
    );
    let hover = check_row(
        "set-hover",
        "Preview files under the pointer",
        draft.hover,
        toggle_draft_hover,
    );

    let max_tags = Slider::new("set-max-tags", draft.max_tags as f32)
        .range(1.0..=10.0)
        .step(1.0)
        .label("Max tags per file")
        .hide_label()
        .width(theme::SETTINGS_SLIDER_W)
        .on_change(|s: &mut State, v, _| s.set_max_tags(v.round() as u32))
        .build(&kit);
    let concurrency = Slider::new("set-concurrency", draft.concurrency as f32)
        .range(1.0..=8.0)
        .step(1.0)
        .label("Requests at once")
        .hide_label()
        .width(theme::SETTINGS_SLIDER_W)
        .on_change(|s: &mut State, v, _| s.set_ai_concurrency(v.round() as u32))
        .build(&kit);

    let tagged_on = draft.include_tagged;
    let mut tagged_mark = col().size(theme::ICON, theme::ICON).center();
    if tagged_on {
        tagged_mark = tagged_mark.child(icon(&CHECK, theme::ICON_SMALL).color(theme::text()));
    }
    let include_tagged = button(
        "set-include-tagged",
        "Also tag files that already have tags",
    )
    .role("checkbox")
    .checked(tagged_on)
    .fill(theme::control())
    .child(tagged_mark)
    .child(
        text("Also tag files that already have tags")
            .font(theme::LABEL)
            .color(theme::text()),
    )
    .on_press(State::toggle_include_tagged);

    // ---- local AI
    let mut provider_picker = row()
        .key("ai-provider")
        .role("radiogroup")
        .label("Local AI server")
        .w_full()
        .gap(theme::GAP_TIGHT)
        .center_y()
        .child(label("Server:").key("ai-provider-label"));
    for provider in Provider::ALL {
        let on = provider == draft.provider;
        provider_picker = provider_picker.child(
            button(format!("provider-{}", provider.key()), provider.label())
                .role("radio")
                .checked(on)
                .fill(if on { theme::hover() } else { theme::control() })
                .child(
                    text(provider.label())
                        .font(theme::LABEL)
                        .color(theme::text()),
                )
                .on_press(move |s: &mut State| s.set_ai_provider(provider)),
        );
    }
    let mut ai = col()
        .w_full()
        .gap(theme::GAP)
        .child(heading("Local AI").key("ai-heading"))
        .child(
            caption(
                "Tagging runs in scripts/tag_library.py with a local model served by Ollama or \
                 LM Studio. Yoink saves these settings for it in tagging.json. Nothing is sent \
                 to a paid service; the model runs on this PC.",
            )
            .key("ai-help"),
        )
        .child(provider_picker)
        .child(label("Server address").key("ai-host-label"))
        .child(host)
        .child(label("Model").key("ai-model-label"))
        .child(model)
        .child(label("Vision model (optional)").key("ai-vision-label"))
        .child(vision)
        .child(
            caption(
                "A small vision model (for example gemma3:4b or qwen2.5vl:3b) looks at the \
                 previews of files whose names say little or that the text pass could not tag. \
                 Leave empty to tag from names only.",
            )
            .key("ai-vision-help"),
        )
        .child(
            row()
                .key("ai-test-row")
                .w_full()
                .gap(theme::GAP)
                .center_y()
                .child(
                    filled_button("ai-test", "Test connection").on_press(State::test_ai_connection),
                )
                .child(
                    text("Asks the server which models it has.")
                        .font(theme::CAPTION)
                        .color(theme::text_dim()),
                ),
        );
    if let Some(status) = status_line(draft) {
        ai = ai.child(status);
    }
    if let Some(chips) = model_chips(draft) {
        ai = ai.child(chips);
    }
    if let Some(chips) = vision_chips(draft) {
        ai = ai.child(chips);
    }
    ai = ai.child(
        row()
            .key("ai-concurrency-row")
            .w_full()
            .gap(theme::GAP)
            .center_y()
            .child(label(&format!("Requests at once: {}", draft.concurrency)))
            .child(concurrency),
    );

    // ---- tagging rules
    let (note, note_bad) = vocab_note(&draft.vocab.text);
    let rules_part = col()
        .w_full()
        .gap(theme::GAP)
        .child(hline())
        .child(heading("Tagging rules"))
        .child(caption(
            "Instructions sent to the model with every file. {max_tags} becomes the number of \
             tags picked below. The list of tags is added after the rules.",
        ))
        .child(rules)
        .child(
            row()
                .w_full()
                .gap(theme::GAP)
                .center_y()
                .child(label(&format!("Max tags per file: {}", draft.max_tags)))
                .child(max_tags),
        )
        .child(include_tagged);

    // ---- automatic rules (no model)
    let auto_part = col()
        .w_full()
        .gap(theme::GAP)
        .child(hline())
        .child(heading("Automatic rules (no model)"))
        .child(caption(
            "These run first, need no model and add tags from the file name, folders, type, \
             extension and linked files. One rule per line: [target:] pattern => tag, tag. \
             Targets: name, stem, folder, path, ext, kind, root, linked, missing or any (the \
             default). Separate alternatives with | and conditions with &; use re: for a regular \
             expression, for example folder: kitbash => kitbash or \
             name: crate | crates & kind: model => crate, prop. Only tags from the vocabulary are \
             kept. Clear this list to turn automatic rules off.",
        ))
        .child(auto_rules);

    // ---- vocabulary
    let vocab_part = col()
        .w_full()
        .gap(theme::GAP)
        .child(hline())
        .child(heading("Vocabulary"))
        .child(vocab)
        .child(
            text(note)
                .w_full()
                .wrap()
                .font(theme::CAPTION)
                .color(if note_bad {
                    theme::danger()
                } else {
                    theme::text_dim()
                }),
        );

    let body = col()
        .key("settings-scroll")
        .w_full()
        .h(theme::SETTINGS_BODY_H)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col()
                .key("settings-body")
                .w_full()
                .gap(theme::GAP_WIDE)
                .child(ai)
                .child(
                    col()
                        .w_full()
                        .gap(theme::GAP)
                        .child(heading("Library view").key("view-heading"))
                        .child(
                            caption(
                                "Hidden extensions stay in the index and in files on disk, but are left out of Yoink's listings, counts and search. Separate them with commas or spaces, for example: py, txt, blend1.",
                            )
                            .key("hidden-help"),
                        )
                        .child(hidden)
                        .child(ignored)
                        .child(makers)
                        .child(delete_mb)
                        .child(default_list)
                        .child(zips)
                        .child(allow_git)
                        .child(no_anim)
                        .child(hover)
                        .child(
                            row()
                                .w_full()
                                .gap(theme::GAP)
                                .child(
                                    button("settings-open-folder", "Open data folder")
                                        .on_press(State::open_data_folder),
                                )
                                .child(
                                    button("settings-reset", "Reset app settings")
                                        .on_press(|s: &mut State| s.reset_app_settings()),
                                )
                                .child(
                                    button("settings-clear-thumbs", "Clear thumbnail cache")
                                        .on_press(|s: &mut State| s.clear_thumbnail_cache()),
                                )
                                .child(
                                    button("settings-clear-queued", "Clear queued deletions")
                                        .on_press(|s: &mut State| s.clear_queued()),
                                ),
                        ),
                )
                .child(crate::quick::settings_part(s, &kit))
                .child(rules_part)
                .child(auto_part)
                .child(vocab_part),
        );

    let mut dialog = col()
        .key("tag-settings")
        .role("dialog")
        .label("Settings")
        .modal(true, |s: &mut State| s.close_tag_settings())
        .w(theme::SETTINGS_W)
        .padding(theme::GAP_WIDE)
        .gap(theme::GAP_WIDE)
        .radius(theme::RADIUS_TILE)
        .fill(theme::panel())
        .border(theme::LINE_W, theme::line())
        .child(
            text("Settings")
                .key("settings-title")
                .font(theme::TITLE)
                .color(theme::text()),
        )
        .child(body);
    if let Some(error) = &draft.error {
        dialog = dialog.child(
            row()
                .key("settings-error")
                .w_full()
                .gap(theme::GAP_TIGHT)
                .center_y()
                .child(icon(&WARNING, theme::ICON_SMALL).color(theme::danger()))
                .child(
                    text(error.clone())
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap()
                        .font(theme::LABEL)
                        .color(theme::danger()),
                ),
        );
    }
    dialog = dialog.child(
        row()
            .key("settings-footer")
            .w_full()
            .gap(theme::GAP)
            .center_y()
            .child(
                text("Used by scripts/tag_library.py")
                    .font(theme::CAPTION)
                    .color(theme::text_off()),
            )
            .child(spacer())
            .child(
                button("settings-cancel", "Cancel")
                    .on_press(|s: &mut State| s.close_tag_settings()),
            )
            .child(
                filled_button("settings-save", "Save")
                    .autofocus()
                    .on_press(State::save_tag_settings),
            ),
    );
    Some(
        col()
            .key("settings-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(theme::scrim())
            .center()
            .child(dialog),
    )
}

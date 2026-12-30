//! the tags of the selection, and adding more

use std::rc::Rc;
use std::sync::{Arc, Weak};

use rune::{El, Key, KeyEvent, Tx, col, icon, row, text};
use rune_kit::TextInput;
use rune_kit::glyphs::CLOSE;
use yoink::indexer::Lists;
use yoink::marks::Mark;

use crate::format::grouped;
use crate::related::section;
use crate::state::State;
use crate::theme;
use crate::undo::Target;
use crate::widgets::button;

const SUGGESTIONS: usize = 6;
const FIELD: &str = "add-tag";

/// per tag how many selected files have it, the rating and label they share,
/// and what that was counted for
#[derive(Clone)]
pub struct Counted {
    lists: Weak<Lists>,
    selection: (usize, u64),
    on: Rc<[usize]>,
    /// nothing where the selected files differ
    pub mark: Mark,
}

// counted once per selection and change of the lists, not on every frame:
// a tag can be on every file there is
pub fn counted(s: &State) -> Counted {
    let mut counted = s.related.counted.borrow_mut();
    let selection = s.selection.mark();
    if let Some(c) = counted.as_ref()
        && std::ptr::eq(c.lists.as_ptr(), Arc::as_ptr(&s.lists))
        && c.selection == selection
    {
        return c.clone();
    }
    let single = s.selection.single();
    let tags = s.lists.tags.iter();
    let on: Rc<[usize]> = tags
        .map(|tag| match single {
            Some(file) => usize::from(tag.files.contains(&file.path)),
            // the tag is walked, not the selection, which may be everything
            None => tag.files.iter().filter(|p| s.selection.contains(p)).count(),
        })
        .collect();
    let new = Counted {
        lists: Arc::downgrade(&s.lists),
        selection,
        on,
        mark: shared_mark(s),
    };
    *counted = Some(new.clone());
    new
}

fn shared_mark(s: &State) -> Mark {
    if let Some(file) = s.selection.single() {
        return s.lists.marks.get(&file.path).copied().unwrap_or_default();
    }
    // the marks are walked for the same reason
    let picked = s.lists.marks.iter();
    let mut picked = picked.filter(|(path, _)| s.selection.contains(path));
    let Some((_, &first)) = picked.next() else {
        return Mark::default();
    };
    let (mut shared, mut marked) = (first, 1);
    for (_, mark) in picked {
        marked += 1;
        if mark.stars != shared.stars {
            shared.stars = 0;
        }
        if mark.label != shared.label {
            shared.label = None;
        }
    }
    // one without a mark differs from all of them
    if marked < s.selection.len() {
        return Mark::default();
    }
    shared
}

// the part of the field after the last comma, and what is before it
fn typed(field: &str) -> (&str, &str) {
    field.rsplit_once(',').unwrap_or(("", field))
}

/// existing tags that fit what is being typed, those starting with it first
pub fn suggestions(s: &State) -> Vec<&str> {
    let (before, last) = typed(&s.related.tag.text);
    let last = last.trim().to_lowercase();
    if last.is_empty() {
        return Vec::new();
    }
    let taken: Vec<String> = before.split(',').map(|t| t.trim().to_lowercase()).collect();
    let mut fits: Vec<(bool, &str)> = s
        .lists
        .tags
        .iter()
        .zip(counted(s).on.iter())
        .filter_map(|(tag, &on)| {
            let name = tag.name.to_lowercase();
            let wanted = name.contains(&last) && !taken.contains(&name) && on < s.selection.len();
            wanted.then(|| (!name.starts_with(&last), tag.name.as_str()))
        })
        .collect();
    fits.sort_by_key(|&(inside, _)| inside);
    fits.into_iter()
        .take(SUGGESTIONS)
        .map(|(_, name)| name)
        .collect()
}

impl State {
    fn give_tags(&mut self, names: &str) {
        let names = names.split(',').map(str::trim).filter(|n| !n.is_empty());
        let mut names = names.peekable();
        if names.peek().is_some() {
            let paths = self.selection.paths();
            for name in names {
                self.change(Target::Tag(name.to_owned()), true, paths.clone());
            }
        }
    }

    /// adds what is in the field, its last part replaced by the picked suggestion
    fn add_tags(&mut self, pick: Option<usize>) {
        let mut names = self.related.tag.text.clone();
        if let Some(name) = pick.and_then(|i| suggestions(self).get(i).copied()) {
            names = format!("{},{name}", typed(&names).0);
        }
        self.give_tags(&names);
        self.related.tag.clear();
        self.related.pick = None;
    }

    fn untag_selection(&mut self, name: &str) {
        let target = Target::Tag(name.to_owned());
        self.change(target, false, self.selection.paths());
    }

    // up and down go round the suggestions and the field itself
    fn move_pick(&mut self, down: bool) {
        let n = suggestions(self).len();
        let at = self.related.pick.map_or(0, |i| i + 1);
        let next = (at + if down { 1 } else { n }) % (n + 1);
        self.related.pick = next.checked_sub(1);
    }
}

pub fn tags(s: &State) -> El {
    let mut chips = row()
        .key("chips")
        .w_full()
        .flex_wrap()
        .gap(theme::GAP_TIGHT);
    let mut any = false;
    for (tag, &on) in s.lists.tags.iter().zip(counted(s).on.iter()) {
        if on > 0 {
            any = true;
            chips = chips.child(chip(s, &tag.name, on));
        }
    }
    let mut list = section("Tags");
    if any {
        list = list.child(chips);
    }
    let field = TextInput::new(&s.related.tag)
        .placeholder("Add tag")
        .label("Add tag")
        .width(None)
        .on_edit(|s: &mut State| &mut s.related.tag)
        .on_change(|s: &mut State, _| s.related.pick = None)
        .on_submit(|s: &mut State, _| s.add_tags(s.related.pick))
        .on_key_preview(|s: &mut State, ev: &KeyEvent, _| match ev.key {
            Key::Up | Key::Down => {
                s.move_pick(ev.key == Key::Down);
                true
            }
            Key::Escape if !s.related.tag.text.is_empty() => {
                s.related.tag.clear();
                s.related.pick = None;
                true
            }
            // nothing typed to undo, so it is about the tag just added
            _ if ev.is_command('z') && !ev.mods.shift && s.related.tag.text.is_empty() => {
                s.take_back();
                true
            }
            _ => false,
        })
        .build(&theme::kit())
        .key(FIELD)
        .w_full();
    list = list.child(field);
    let found = suggestions(s);
    if !found.is_empty() {
        let mut options = col()
            .key("tag-suggestions")
            .role("listbox")
            .label("Tags")
            .w_full()
            .radius(theme::RADIUS)
            .fill(theme::well());
        for (i, name) in found.into_iter().enumerate() {
            options = options.child(suggestion(s, i, name));
        }
        list = list.child(options);
    }
    list
}

fn suggestion(s: &State, i: usize, name: &str) -> El {
    let on = s.related.pick == Some(i);
    let mut option = button(format!("suggest-{name}"), name)
        .role("option")
        .a11y_selected(on)
        .w_full()
        .justify_start()
        .child(
            text(name.to_owned())
                .max_w_full()
                .truncate_middle()
                .font(theme::LABEL)
                .color(theme::text()),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.add_tags(Some(i));
            tx.focus(FIELD, false);
        });
    if on {
        option = option.fill(theme::hover());
    }
    option
}

// a name that filters by the tag, or gives it to all, and a mark that takes it off
fn chip(s: &State, name: &str, on: usize) -> El {
    let all = s.selection.len();
    let partial = on < all;
    let filtering = !partial && s.tagged.iter().any(|t| t == name);
    let ink = match (filtering, partial) {
        (true, _) => theme::window(),
        (_, true) => theme::text_dim(),
        _ => theme::text(),
    };
    let help = if partial {
        format!("{} of {}. Click to add to all", grouped(on), grouped(all))
    } else if filtering {
        "Stop filtering by this tag".into()
    } else {
        "Show files with this tag".into()
    };
    let tag = name.to_owned();
    let mut label = button(format!("tag-{name}"), name)
        .h(theme::CHIP_H)
        .shrink()
        .min_w(0.0)
        .help(help)
        .child(
            text(name.to_owned())
                .min_w(0.0)
                .truncate_middle()
                .font(theme::LABEL)
                .color(ink),
        )
        .on_press(move |s: &mut State| {
            if partial {
                s.give_tags(&tag);
            } else {
                s.toggle_tag(&tag);
            }
        });
    if !partial {
        label = label.checked(filtering);
    }
    let tag = name.to_owned();
    let close = button(format!("untag-{name}"), &format!("Remove tag {name}"))
        .size(theme::CHIP_H, theme::CHIP_H)
        .px(0.0)
        .help("Remove tag")
        .child(icon(&CLOSE, theme::ICON_SMALL).color(ink))
        .on_press(move |s: &mut State| s.untag_selection(&tag));
    let fill = if filtering {
        theme::text()
    } else {
        theme::control()
    };
    row()
        .key(format!("chip-of-{name}"))
        .max_w_full()
        .radius(theme::RADIUS)
        .fill(fill)
        .child(label)
        .child(close)
}

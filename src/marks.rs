//! star ratings and colour labels on files

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Label {
    Red,
    Yellow,
    Green,
    Blue,
    Purple,
}

impl Label {
    pub const ALL: [Label; 5] = [
        Label::Red,
        Label::Yellow,
        Label::Green,
        Label::Blue,
        Label::Purple,
    ];

    pub fn name(self) -> &'static str {
        ["Red", "Yellow", "Green", "Blue", "Purple"][self as usize]
    }
}

/// what a file was given; the default is nothing, which is never kept
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Mark {
    pub stars: u8,
    pub label: Option<Label>,
}

/// one half of a mark, so that giving one leaves the other alone
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Give {
    Stars(u8),
    Label(Option<Label>),
}

impl Give {
    /// the same half as `mark` has it, to give it back later
    pub fn of(self, mark: Mark) -> Give {
        match self {
            Give::Stars(_) => Give::Stars(mark.stars),
            Give::Label(_) => Give::Label(mark.label),
        }
    }

    pub fn apply(self, mark: &mut Mark) {
        match self {
            Give::Stars(stars) => mark.stars = stars.min(5),
            Give::Label(label) => mark.label = label,
        }
    }
}

/// by path
pub type Marks = BTreeMap<String, Mark>;

//! every colour, size and font of the app, named by what it is for

use std::sync::atomic::{AtomicUsize, Ordering};

use rune::{Color, TextStyle};
use rune_kit::{Kit, PaletteSeed};
use serde::{Deserialize, Serialize};
use yoink::library::Kind;
use yoink::marks::Label;

macro_rules! colors {
    ($($name:ident $hex:literal)*) => {$(
        pub fn $name() -> Color {
            Color::srgb($hex)
        }
    )*};
}

colors! {
    window 0x161616
    panel 0x1e1e1e
    well 0x242424
    control 0x2c2c2c
    hover 0x363636
    line 0x303030
    line_strong 0x7a7a7a
    text 0xededed
    text_dim 0xababab
    text_off 0x6e6e6e
    focus 0xffffff
    danger 0xff8272
    chip_on_count 0x4a4a4a
}

/// what marks a selection, picked by the user
#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Highlight {
    Red,
    #[default]
    Green,
    Blue,
}

pub const HIGHLIGHTS: [Highlight; 3] = [Highlight::Red, Highlight::Green, Highlight::Blue];

// the colours are asked for all over the window, so the choice is kept here
static HIGHLIGHT: AtomicUsize = AtomicUsize::new(Highlight::Green as usize);

pub fn set_highlight(highlight: Highlight) {
    HIGHLIGHT.store(highlight as usize, Ordering::Relaxed);
}

impl Highlight {
    pub fn color(self) -> Color {
        Color::srgb([0xff5247, 0x7fd63b, 0x3e8bff][self as usize])
    }

    pub fn label(self) -> &'static str {
        ["Red highlight", "Green highlight", "Blue highlight"][self as usize]
    }
}

macro_rules! highlight_colors {
    ($($name:ident $red:literal $green:literal $blue:literal)*) => {$(
        pub fn $name() -> Color {
            Color::srgb([$red, $green, $blue][HIGHLIGHT.load(Ordering::Relaxed)])
        }
    )*};
}

highlight_colors! {
    accent 0xff5247 0x7fd63b 0x3e8bff
    accent_hover 0xff7a71 0x9ae361 0x6ba6ff
    accent_press 0xe0433a 0x6bbb2d 0x2f78e6
    accent_ink 0x1f0402 0x0f1a05 0x000a1a
    selected 0x3a1d1b 0x22301a 0x1a2a42
}

pub fn scrim() -> Color {
    Color::BLACK.alpha(0.55)
}

pub fn kind_color(kind: Kind) -> Color {
    Color::srgb(match kind {
        Kind::Model => 0x6ccbef,
        Kind::Texture => 0xe6cc5c,
        Kind::Audio => 0xffa96b,
        Kind::Video => 0xf58dbd,
        Kind::Work => 0xbda4ff,
        Kind::Material => 0x4ccdb4,
        Kind::Engine => 0xa9b4d6,
        Kind::Document => 0xcfc8b8,
        Kind::Archive => 0xc2a88a,
        Kind::Code => 0x9db0a8,
        Kind::Other => 0xababab,
    })
}

/// muted, so that none of them reads as the highlight
pub fn label_color(label: Label) -> Color {
    Color::srgb(match label {
        Label::Red => 0xc4625c,
        Label::Yellow => 0xb8993c,
        Label::Green => 0x4e9a78,
        Label::Blue => 0x5b87ba,
        Label::Purple => 0x9674ba,
    })
}

pub const GAP_TIGHT: f32 = 4.0;
pub const GAP: f32 = 8.0;
pub const GAP_WIDE: f32 = 12.0;

pub const RADIUS: f32 = 4.0;
pub const RADIUS_TILE: f32 = 6.0;

pub const LINE_W: f32 = 1.0;
/// selection border, current row bar and focus ring
pub const MARK_W: f32 = 2.0;

/// the row of tabs, the narrowest and widest a tab gets and the fade where more are
pub const TABS_H: f32 = 36.0;
pub const TAB_MIN_W: f32 = 112.0;
pub const TAB_MAX_W: f32 = 200.0;
pub const TAB_FADE_W: f32 = 24.0;
/// the command menu: its width, the height of its list and how far down it opens
pub const COMMANDS_W: f32 = 520.0;
pub const COMMANDS_LIST_H: f32 = 312.0;
pub const COMMANDS_TOP: f32 = 72.0;
pub const TOPBAR_H: f32 = 48.0;
pub const SEARCH_H: f32 = 32.0;
pub const SEARCH_MAX_W: f32 = 760.0;
pub const PATHBAR_H: f32 = 40.0;
pub const FILTERS_H: f32 = 40.0;
pub const STATUS_H: f32 = 26.0;
pub const BUTTON_H: f32 = 26.0;
pub const EXPORT_H: f32 = 32.0;
pub const MENU_W: f32 = 200.0;
pub const ROW_H: f32 = 26.0;
pub const SECTION_H: f32 = 28.0;
/// the dots that pick the highlight, and the ring round the current one
pub const PICK_DOT: f32 = 12.0;
pub const PICK_RING_W: f32 = 1.5;
pub const PICK_RING_GAP: f32 = 2.5;
pub const CHIP_H: f32 = 26.0;
pub const CHIP_PAD: f32 = 10.0;
pub const CHIP_GAP: f32 = 6.0;
pub const TAG_CHIP_MAX_W: f32 = 160.0;
pub const DOT: f32 = 6.0;
pub const ICON: f32 = 14.0;
/// the logo in the top bar
pub const MARK: f32 = 20.0;
pub const ICON_SMALL: f32 = 12.0;

/// a rating on a tile or in a list row: its stars, label dot and the pill behind them
pub const MARK_STAR: f32 = 10.0;
pub const LABEL_DOT: f32 = 8.0;
pub const PILL_H: f32 = 16.0;
/// a star or a label dot to press
pub const PICK_W: f32 = 22.0;

/// the scroll bar of the main view: what takes the pointer, what is drawn
pub const SCROLL_W: f32 = 12.0;
pub const SCROLL_THUMB: f32 = 8.0;
pub const SCROLL_MIN_THUMB: f32 = 32.0;

/// the list view: its rows and columns, and the width of the middle from which
/// the less needed columns show
pub const LIST_ROW_H: f32 = 34.0;
pub const LIST_THUMB: f32 = 28.0;
pub const COLUMN_TYPE_W: f32 = 80.0;
pub const COLUMN_EXTENSION_W: f32 = 80.0;
pub const COLUMN_SIZE_W: f32 = 68.0;
pub const COLUMN_RATING_W: f32 = 76.0;
pub const COLUMN_MODIFIED_W: f32 = 124.0;
pub const LIST_TYPE_FROM: f32 = 480.0;
pub const LIST_MODIFIED_FROM: f32 = 640.0;
pub const LIST_FOLDER_FROM: f32 = 800.0;
pub const EXTENSIONS_MAX_H: f32 = 260.0;

pub const SIDEBAR_W: f32 = 248.0;
pub const SIDEBAR_MIN: f32 = 200.0;
pub const SIDEBAR_MAX: f32 = 400.0;
pub const HANDLE_W: f32 = 5.0;
/// how tall favourites and collections grow before they scroll
pub const LIST_MAX_H: f32 = 130.0;
pub const TREE_MIN_H: f32 = 80.0;
pub const TREE_INDENT: f32 = 14.0;
pub const TREE_COUNT_W: f32 = 36.0;
/// rough width of a letter in a tree row, to cut long names in the middle
pub const TREE_LETTER_W: f32 = 7.0;

pub const DETAILS_W: f32 = 320.0;
pub const DETAILS_MIN: f32 = 280.0;
pub const DETAILS_MAX: f32 = 480.0;
/// the details start closed in a window narrower than this
pub const DETAILS_AUTO_W: f32 = 1100.0;
pub const PREVIEW_H: f32 = 240.0;
pub const PREVIEW_MIN: f32 = 120.0;
pub const PREVIEW_MAX: f32 = 640.0;
/// the play head on a waveform, and the play button under it
pub const PLAYHEAD_W: f32 = 2.0;
pub const PLAY_W: f32 = 64.0;
/// the light panel beside a large 3d preview
pub const LIGHT_W: f32 = 260.0;
/// a video's scrub bar: the height that takes the pointer, and of the line in it
pub const SCRUB_H: f32 = 16.0;
pub const TRACK_H: f32 = 4.0;
/// a linked file in the details, and its picture
pub const LINK_ROW_H: f32 = 32.0;
pub const LINK_THUMB: f32 = 24.0;
pub const FACT_LABEL_W: f32 = 88.0;

/// how far in the intro video fades into the page, as a share of its side
pub const INTRO_EDGE: f32 = 0.07;

/// the quick search window, how far below the top of the screen it opens, and its rows
pub const QUICK_W: f32 = 640.0;
pub const QUICK_H: f32 = 480.0;
pub const QUICK_TOP: f32 = 160.0;
pub const QUICK_ROW_H: f32 = 48.0;
pub const QUICK_THUMB: f32 = 40.0;

pub const DIALOG_W: f32 = 320.0;
pub const QUEUE_W: f32 = 560.0;
pub const QUEUE_MAX_H: f32 = 380.0;
pub const QUEUE_THUMB: f32 = 56.0;
/// the Duplicates and Downloads inbox windows: their largest size, the margin round them
/// and the list on the left
pub const DUPLICATES_W: f32 = 1100.0;
pub const DUPLICATES_H: f32 = 760.0;
pub const DUPLICATES_MARGIN: f32 = 24.0;
pub const DUPLICATES_LIST_W: f32 = 300.0;
pub const DUPLICATE_ROW_H: f32 = 56.0;
pub const DUPLICATE_THUMB: f32 = 48.0;
pub const DUPLICATE_PREVIEW: f32 = 128.0;
/// a suggested folder in the inbox, with why it fits
pub const PLACE_ROW_H: f32 = 36.0;
/// the material window: its largest size, the margin round it and the column beside the sphere
pub const MATERIAL_W: f32 = 816.0;
pub const MATERIAL_H: f32 = 584.0;
pub const MATERIAL_MARGIN: f32 = 24.0;
pub const MATERIAL_SIDE_W: f32 = 260.0;
/// the margin round the Compare window, and what takes the pointer on its slider
pub const COMPARE_MARGIN: f32 = 24.0;
pub const COMPARE_GRIP_W: f32 = 16.0;
pub const CHECKBOX: f32 = 16.0;
pub const ABOUT_W: f32 = 420.0;
pub const ABOUT_TEXT_W: f32 = 640.0;
pub const ABOUT_TEXT_H: f32 = 360.0;
/// the Settings window: its width, the height of its scrolling body and its sliders
pub const SETTINGS_W: f32 = 560.0;
pub const SETTINGS_BODY_H: f32 = 380.0;
pub const SETTINGS_SLIDER_W: f32 = 200.0;
/// a middle column narrower than this shows only the current folder
pub const CRUMBS_NARROW_W: f32 = 640.0;
pub const CRUMB_MIN_W: f32 = 56.0;
pub const SLIDER_W: f32 = 72.0;

/// a tile being dragged, and the thumbnail of a missing file
pub const FADED: f32 = 0.4;
/// the stack that follows the pointer in a drag: its thumbnails, the step between them,
/// the count badge and a dot of its digits, and where the pointer holds it
pub const DRAG_SIDE: f32 = 64.0;
pub const DRAG_STEP: f32 = 6.0;
pub const DRAG_BADGE: f32 = 20.0;
pub const DRAG_DIGIT_DOT: f32 = 1.5;
pub const DRAG_HOTSPOT: f32 = 16.0;

pub const TILE_SIZES: [f32; 3] = [112.0, 152.0, 224.0];
pub const TILE_PAD: f32 = 4.0;
/// name and facts sit this much further in than the thumbnail
pub const TILE_TEXT_INSET: f32 = 4.0;
pub const TILE_NAME_GAP: f32 = 6.0;
pub const TILE_FACTS_GAP: f32 = 2.0;
pub const TILE_BOTTOM: f32 = 6.0;
/// the count on the front of a stack, and the plates that show above a closed one
pub const BADGE_H: f32 = 18.0;
pub const PLATE_H: f32 = 2.0;
pub const PLATE_GAP: f32 = 2.0;
pub const PLATE_INSET: f32 = 6.0;

const NUMBERS: &str = "'tnum' 1";

pub const CAPTION: TextStyle = TextStyle::new(11.0, 500.0).lh(14.0).features(NUMBERS);
pub const LABEL: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0).features(NUMBERS);
pub const SECTION: TextStyle = TextStyle::new(12.0, 600.0).lh(16.0);
pub const BODY: TextStyle = TextStyle::new(13.0, 400.0).lh(18.0).features(NUMBERS);
pub const TITLE: TextStyle = TextStyle::new(15.0, 600.0).lh(20.0);
pub const MONO: TextStyle = TextStyle::new(11.5, 400.0).mono().lh(16.0);
/// the format name standing in for a thumbnail
pub const FORMAT: TextStyle = TextStyle::new(20.0, 600.0).lh(24.0);

/// rune-kit controls in the same colours
pub fn kit() -> Kit {
    let mut kit = Kit::from_palette(PaletteSeed {
        bg: window(),
        fg: text(),
        // kit accents stay grey, the highlight only means selected
        accent: text(),
    });
    let c = &mut kit.c;
    c.bg_base = well();
    c.bg_button_neutral = control();
    c.hover = hover();
    c.text_base = text();
    c.text_muted = text_dim();
    c.text_faint = text_off();
    c.border_muted = line();
    c.border_base = line_strong();
    c.border_strong = line_strong();
    c.border_focus = focus();
    kit.radius.xs = RADIUS;
    kit.radius.sm = RADIUS;
    kit.radius.md = RADIUS;
    kit
}

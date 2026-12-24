//! The input line and the card with a list under it: bars, palettes and questions. Owner: U1.
//! Qt source: prompt.cpp, and openPrompt and confirm in mainwindow.cpp.

use std::ffi::OsString;
use std::rc::Rc;

use rune::Tx;
use scout_core::entry::EntryKind;

use crate::window::Scout;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    /// A line above the status bar.
    #[default]
    Bar,
    /// The input row of the floating card.
    Palette,
    /// No visible input: the first key typed answers.
    Confirm,
}

/// A row of the card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Item {
    pub text: String,
    /// Second column.
    pub description: String,
    /// On the right.
    pub hint: String,
    /// On the right, in the key color.
    pub keys: String,
    /// Characters of `text` that matched.
    pub highlights: Vec<usize>,
    pub description_highlights: Vec<usize>,
    pub icon: Option<EntryKind>,
    /// What the row stands for: a path, an app's id, a command line.
    pub data: OsString,
}

pub type Change = Rc<dyn Fn(&mut Scout, &str, &mut Tx)>;
/// Gets the text and the selected row.
pub type Accept = Rc<dyn Fn(&mut Scout, &str, Option<&Item>, &mut Tx)>;
pub type Complete = Rc<dyn Fn(&Scout, &str, Option<&Item>) -> Option<String>>;
pub type Act = Rc<dyn Fn(&mut Scout, &mut Tx)>;

/// What to ask. The prompt closes before `on_accept` or `on_cancel` runs, so those may open another.
#[derive(Clone, Default)]
pub struct Spec {
    pub style: Style,
    /// "rename", "/"
    pub label: String,
    pub text: String,
    /// Bytes of `text` to select; everything after the text otherwise.
    pub selection: Option<std::ops::Range<usize>>,
    pub placeholder: String,
    /// "Enter rename · Esc cancel"
    pub hint: String,
    pub show_list: bool,
    pub on_change: Option<Change>,
    pub on_accept: Option<Accept>,
    pub on_cancel: Option<Act>,
    /// Tab.
    pub on_complete: Option<Complete>,
}

/// A y/N question on a card.
#[derive(Clone)]
pub struct Question {
    pub title: String,
    /// "3 items"
    pub meta: String,
    /// What it is about; long lists are cut to "+N more".
    pub items: Vec<Item>,
    /// Shown when there are no items.
    pub body: String,
    /// The verb after "y": "delete".
    pub yes: String,
    pub accept: Act,
    pub reject: Option<Act>,
}

impl Scout {
    pub fn open_prompt(&mut self, _spec: Spec, tx: &mut Tx) {
        self.unported("prompts", tx);
    }
    pub fn ask(&mut self, _question: Question, tx: &mut Tx) {
        self.unported("questions", tx);
    }
}

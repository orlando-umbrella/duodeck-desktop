//! Built-ins of this batch: one file each in `apps/`, and one line each here.
use super::Builtin;

mod open_link;
mod shortcut;

pub const ACTIONS: &[Builtin] = &[open_link::ACTION, shortcut::ACTION];

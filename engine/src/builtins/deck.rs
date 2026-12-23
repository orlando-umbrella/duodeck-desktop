//! Built-ins of this batch: one file each in `deck/`, and one line each here.
use super::Builtin;

mod append_line;

pub const ACTIONS: &[Builtin] = &[append_line::ACTION];

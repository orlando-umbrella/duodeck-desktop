//! The built-in computer actions, one [`Builtin`] each: what it is called, the systems it runs on, the controllers it sits
//! on and what a press does. The engine lists an action as available only where it runs, so the phone offers nothing this
//! computer cannot do.
//!
//! Adding one: a file in its batch's folder (`apps/open_link.rs` is the pattern) and one line in that batch's `ACTIONS`.
//! The entries in `computer.rs` are the older ones, still run by its own `match`.
use anyhow::Result;
use serde_json::Value;
use std::{future::Future, pin::Pin};

mod apps;
mod comms;
mod deck;
mod describe;
pub(crate) mod media;
pub(crate) mod network;
pub(crate) mod system;

/// What a press does with the key's settings. A fixed program and argument array, never a shell (`computer.rs`).
pub type Run = for<'a> fn(&'a Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

pub struct Builtin {
    /// The part after `com.duodeck.computer.`; never changes once published.
    pub id: &'static str,
    pub name: &'static str,
    /// The `std::env::consts::OS` values it runs on.
    pub os: &'static [&'static str],
    pub controllers: &'static [&'static str],
    /// A phone confirms it before it runs (`sensitive` in `engine.info`).
    pub sensitive: bool,
    /// Needs macOS Accessibility (sends keys or the pointer).
    pub accessibility: bool,
    /// Its form and icon: the `DuoDeck` block of a plugin manifest (docs/PROTOCOL.md). `None`: in `computer.rs`.
    pub declared: Option<fn() -> Value>,
    /// `None`: `computer.rs` runs it.
    pub run: Option<Run>,
}

/// The Tailscale command line tool, for the live tile (`tiles.rs`).
pub fn comms_tailscale_cli() -> anyhow::Result<String> {
    comms::tailscale_cli()
}

pub const MAC: &[&str] = &["macos"];
pub const MAC_WINDOWS: &[&str] = &["macos", "windows"];
pub const KEY: &[&str] = &["Keypad"];

/// Every built-in, in the order a phone lists them: apps first (Open link has always led the list), then the older ones,
/// then the other batches.
pub fn all() -> impl Iterator<Item = &'static Builtin> {
    [
        apps::ACTIONS,
        crate::computer::BUILTINS,
        deck::ACTIONS,
        media::ACTIONS,
        system::ACTIONS,
        network::ACTIONS,
        comms::ACTIONS,
    ]
    .into_iter()
    .flatten()
}

/// What the built-in with this id does, in one sentence (`describe.rs`).
pub use describe::describe;

/// The built-in with this id (without the plugin prefix).
pub fn get(id: &str) -> Option<&'static Builtin> {
    all().find(|b| b.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_every_entry_names_real_systems_and_controllers() {
        let ids: Vec<_> = all().map(|b| b.id).collect();
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(ids.len(), unique.len(), "{ids:?}");
        for b in all() {
            assert!(
                !b.os.is_empty() && b.os.iter().all(|o| matches!(*o, "macos" | "windows")),
                "{}",
                b.id
            );
            assert!(!b.controllers.is_empty(), "{}", b.id);
            assert!(
                b.controllers
                    .iter()
                    .all(|c| matches!(*c, "Keypad" | "Encoder")),
                "{}",
                b.id
            );
        }
    }
}

//! Built-ins of this batch: one file each in `apps/`, and one line each here.
use super::Builtin;

mod applescript;
mod clear_clipboard;
mod copy_text;
mod dictation;
mod eject_drive;
mod empty_trash;
mod focus_app;
mod minimize;
mod mission_control;
mod mouse_click;
mod next_monitor;
mod open_file;
mod open_link;
mod pin_window;
mod project_task;
mod quit_app;
mod reveal_file;
mod scroll;
mod shell_script;
mod shortcut;
mod show_desktop;
mod stage_manager;
mod switch_space;
mod tile_window;
mod type_text;
mod util;
mod zoom;

pub const ACTIONS: &[Builtin] = &[
    open_link::ACTION,
    shortcut::ACTION,
    quit_app::ACTION,
    focus_app::ACTION,
    minimize::ACTION,
    show_desktop::ACTION,
    tile_window::ACTION,
    next_monitor::ACTION,
    switch_space::ACTION,
    open_file::ACTION,
    reveal_file::ACTION,
    empty_trash::ACTION,
    eject_drive::ACTION,
    pin_window::ACTION,
    stage_manager::ACTION,
    mission_control::ACTION,
    copy_text::ACTION,
    clear_clipboard::ACTION,
    type_text::ACTION,
    mouse_click::ACTION,
    scroll::ACTION,
    zoom::ACTION,
    dictation::ACTION,
    shell_script::ACTION,
    applescript::ACTION,
    project_task::ACTION,
];

#[cfg(test)]
mod tests {
    use super::*;

    fn action(id: &str) -> &'static Builtin {
        ACTIONS.iter().find(|b| b.id == id).unwrap()
    }

    #[test]
    fn what_cannot_be_undone_or_runs_a_script_asks_first_and_scripts_stay_on_the_mac() {
        for id in [
            "quit-app",
            "empty-trash",
            "shell-script",
            "applescript",
            "project-task",
        ] {
            assert!(action(id).sensitive, "{id}");
        }
        // Microsoft Store policy 10.2.2: no user scripts or shell commands there.
        for id in ["shell-script", "applescript", "project-task"] {
            assert_eq!(action(id).os, ["macos"], "{id}");
        }
        assert_eq!(action("pin-window").os, ["windows"]);
    }
}

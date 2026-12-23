//! Built-ins of this batch: one file each in `media/`, and one line each here.
//! The helpers they share are written for macOS and Windows; other systems only compile them.
#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
use super::Builtin;

mod apple_music;
mod audio_device;
mod color_picker;
mod exec;
mod fade_volume;
mod mic_mute;
mod play_sound;
mod screen_record;
mod screenshot;
mod skip;
mod speak;

pub const ACTIONS: &[Builtin] = &[
    speak::ACTION,
    play_sound::ACTION,
    fade_volume::ACTION,
    mic_mute::ACTION,
    audio_device::OUTPUT,
    audio_device::INPUT,
    apple_music::ACTION,
    skip::ACTION,
    screenshot::ACTION,
    screen_record::ACTION,
    color_picker::ACTION,
];

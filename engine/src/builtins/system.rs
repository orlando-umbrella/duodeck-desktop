//! Built-ins of this batch (B3: Display, power and live tiles): one file each in `system/`, and one line each here.
use super::Builtin;

mod bt_battery;
mod color_filter;
mod display_mode;
mod display_resolution;
mod gpu;
pub(crate) mod ip;
pub(crate) mod keep_awake;
mod live_captions;
mod magnifier;
mod monitor_ddc;
mod power;
mod power_saver;
mod screen_reader;
mod sleep;
mod thermal;
mod wallpaper;
mod wifi;

pub const ACTIONS: &[Builtin] = &[
    sleep::ACTION,
    power::ACTION,
    keep_awake::ACTION,
    wallpaper::ACTION,
    display_mode::ACTION,
    display_resolution::ACTION,
    monitor_ddc::ACTION,
    power_saver::ACTION,
    screen_reader::ACTION,
    magnifier::ACTION,
    live_captions::ACTION,
    color_filter::ACTION,
    gpu::ACTION,
    bt_battery::ACTION,
    wifi::ACTION,
    ip::ACTION,
    thermal::ACTION,
];

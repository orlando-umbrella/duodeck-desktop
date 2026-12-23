//! Built-ins of this batch: one file each in `network/`, and one line each here.
#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
use super::Builtin;

mod bluetooth;
mod bluetooth_device;
mod exec;
mod join_wifi;
mod leave_call;
mod push_to_talk;
mod vpn;
mod wifi;

pub const ACTIONS: &[Builtin] = &[
    wifi::ACTION,
    join_wifi::ACTION,
    bluetooth::ACTION,
    bluetooth_device::ACTION,
    vpn::ACTION,
    leave_call::ACTION,
    push_to_talk::ACTION,
];

pub async fn release_push_to_talk(settings: &serde_json::Value) -> anyhow::Result<()> {
    push_to_talk::release(settings).await
}

//! Pointer and keyboard on Windows through `SendInput` (user32). No permission is needed; the system drops the
//! events only for windows of a higher integrity level (an elevated program), and `SendInput` then reports fewer
//! events than it was given.
use super::{
    Button, CMD, CONTROL, Combo, OPTION, Poster, SHIFT, SystemKey, WIN, winkeys::vk as mac_vk,
};
use anyhow::{Result, bail};
use std::ffi::c_void;

#[allow(dead_code)]
#[derive(Clone, Copy)]
#[repr(C)]
struct MouseInput {
    dx: i32,
    dy: i32,
    data: u32,
    flags: u32,
    time: u32,
    extra: usize,
}
#[allow(dead_code)]
#[derive(Clone, Copy)]
#[repr(C)]
struct KeybdInput {
    vk: u16,
    scan: u16,
    flags: u32,
    time: u32,
    extra: usize,
}
#[allow(dead_code)]
#[repr(C)]
union InputUnion {
    mouse: MouseInput,
    key: KeybdInput,
}
#[repr(C)]
struct Input {
    kind: u32,
    u: InputUnion,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SendInput(count: u32, inputs: *const Input, size: i32) -> u32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn OpenClipboard(owner: *mut c_void) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(format: u32, memory: *mut c_void) -> *mut c_void;
    #[cfg(test)]
    fn GetClipboardData(format: u32) -> *mut c_void;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
    fn GlobalLock(memory: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(memory: *mut c_void) -> i32;
    fn GlobalFree(memory: *mut c_void) -> *mut c_void;
}
const GMEM_MOVEABLE: u32 = 0x0002;
const CF_UNICODETEXT: u32 = 13;

/// Replaces the clipboard's contents with `text` (Unicode text).
pub fn set_clipboard(text: &str) -> Result<()> {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    units.push(0);
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2);
        if memory.is_null() {
            bail!("no memory for the clipboard");
        }
        let target = GlobalLock(memory).cast::<u16>();
        if target.is_null() {
            GlobalFree(memory);
            bail!("could not lock clipboard memory");
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), target, units.len());
        GlobalUnlock(memory);
        // Another program may hold the clipboard for a moment.
        let mut opened = false;
        for _ in 0..20 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        if !opened {
            GlobalFree(memory);
            bail!("the clipboard is in use by another program");
        }
        EmptyClipboard();
        // On success the system owns `memory`.
        if SetClipboardData(CF_UNICODETEXT, memory).is_null() {
            CloseClipboard();
            GlobalFree(memory);
            bail!("could not set the clipboard");
        }
        CloseClipboard();
    }
    Ok(())
}

/// Empties the clipboard, whatever it held.
pub fn clear_clipboard() -> Result<()> {
    unsafe {
        for _ in 0..20 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                EmptyClipboard();
                CloseClipboard();
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
    bail!("the clipboard is in use by another program")
}

const INPUT_MOUSE: u32 = 0;
const INPUT_KEYBOARD: u32 = 1;
const MOVE: u32 = 0x0001;
const WHEEL: u32 = 0x0800;
const HWHEEL: u32 = 0x1000;
const KEY_EXTENDED: u32 = 0x1;
const KEY_UP: u32 = 0x2;
const KEY_UNICODE: u32 = 0x4;
/// Wheel units per pixel of scrolling the phone asks for (120 units are one notch, about 50 pixels).
const WHEEL_PER_PIXEL: f64 = 2.4;
/// Events per `SendInput` call when typing text.
const BATCH: usize = 64;

const VK_RETURN: u16 = 0x0D;
const VK_TAB: u16 = 0x09;

/// The modifier keys, in press order, and the flags that mean each. macOS Command is the shortcut key, which on
/// Windows is Control, so a profile written for a Mac (Command+C, Command+V) copies and pastes here too.
const MODIFIERS: [(u16, u64); 4] = [
    (0x11, CMD | CONTROL), // Control
    (0x10, SHIFT),
    (0x12, OPTION), // Alt
    (0x5B, WIN),    // Windows key
];

fn mouse(flags: u32, dx: i32, dy: i32, data: i32) -> Input {
    Input {
        kind: INPUT_MOUSE,
        u: InputUnion {
            mouse: MouseInput {
                dx,
                dy,
                data: data as u32,
                flags,
                time: 0,
                extra: 0,
            },
        },
    }
}
fn key(vk: u16, scan: u16, flags: u32) -> Input {
    Input {
        kind: INPUT_KEYBOARD,
        u: InputUnion {
            key: KeybdInput {
                vk,
                scan,
                flags,
                time: 0,
                extra: 0,
            },
        },
    }
}
fn send(inputs: &[Input]) -> Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<Input>() as i32,
        )
    };
    if sent as usize != inputs.len() {
        bail!(
            "Windows accepted {sent} of {} input events (an elevated window in front blocks them)",
            inputs.len()
        );
    }
    Ok(())
}
fn tap_vk(vk: u16, extended: bool) -> [Input; 2] {
    let flags = if extended { KEY_EXTENDED } else { 0 };
    [key(vk, 0, flags), key(vk, 0, flags | KEY_UP)]
}
fn mac_key(code: u16) -> Result<(u16, bool)> {
    mac_vk(code).ok_or_else(|| anyhow::anyhow!("key code {code} has no Windows key"))
}

#[derive(Default)]
pub struct WinPoster {
    carry: (f64, f64),
    scroll_carry: (f64, f64),
    /// Bit `i` is set while `MODIFIERS[i]` is held down by `key.modifiers`.
    held: u8,
}
impl WinPoster {
    pub fn new() -> Self {
        Self::default()
    }
    fn wanted(flags: u64) -> u8 {
        MODIFIERS
            .iter()
            .enumerate()
            .filter(|(_, (_, mask))| flags & mask != 0)
            .fold(0, |bits, (i, _)| bits | (1 << i))
    }
    /// Presses (`down`) or releases the modifiers named by `bits`.
    fn press(bits: u8, down: bool) -> Vec<Input> {
        let mut events: Vec<Input> = MODIFIERS
            .iter()
            .enumerate()
            .filter(|(i, _)| bits & (1 << i) != 0)
            .map(|(_, (vk, _))| key(*vk, 0, if down { 0 } else { KEY_UP }))
            .collect();
        if !down {
            events.reverse();
        }
        events
    }
}
impl Poster for WinPoster {
    fn trusted(&mut self) -> bool {
        true
    }
    fn move_by(&mut self, dx: f64, dy: f64) -> Result<()> {
        // The system works in whole pixels: keep what is left over for the next move.
        let (x, y) = (dx + self.carry.0, dy + self.carry.1);
        let (ix, iy) = (x.trunc(), y.trunc());
        self.carry = (x - ix, y - iy);
        if ix == 0.0 && iy == 0.0 {
            return Ok(());
        }
        send(&[mouse(MOVE, ix as i32, iy as i32, 0)])
    }
    fn button(&mut self, button: Button, down: bool) -> Result<()> {
        let flags = match (button, down) {
            (Button::Left, true) => 0x0002,
            (Button::Left, false) => 0x0004,
            (Button::Right, true) => 0x0008,
            (Button::Right, false) => 0x0010,
            (Button::Middle, true) => 0x0020,
            (Button::Middle, false) => 0x0040,
        };
        send(&[mouse(flags, 0, 0, 0)])
    }
    fn scroll(&mut self, dx: f64, dy: f64) -> Result<()> {
        let (x, y) = (
            dx * WHEEL_PER_PIXEL + self.scroll_carry.0,
            dy * WHEEL_PER_PIXEL + self.scroll_carry.1,
        );
        let (ix, iy) = (x.trunc(), y.trunc());
        self.scroll_carry = (x - ix, y - iy);
        let mut events = Vec::new();
        if iy != 0.0 {
            events.push(mouse(WHEEL, 0, 0, iy as i32));
        }
        if ix != 0.0 {
            events.push(mouse(HWHEEL, 0, 0, ix as i32));
        }
        send(&events)
    }
    fn text(&mut self, text: &str) -> Result<()> {
        let mut events: Vec<Input> = Vec::with_capacity(BATCH);
        for ch in text.chars() {
            match ch {
                '\n' | '\r' => events.extend(tap_vk(VK_RETURN, false)),
                '\t' => events.extend(tap_vk(VK_TAB, false)),
                _ => {
                    let mut units = [0u16; 2];
                    for unit in ch.encode_utf16(&mut units) {
                        events.push(key(0, *unit, KEY_UNICODE));
                        events.push(key(0, *unit, KEY_UNICODE | KEY_UP));
                    }
                }
            }
            // Never split a surrogate pair: a character adds at most four events.
            if events.len() + 4 > BATCH {
                send(&events)?;
                events.clear();
            }
        }
        send(&events)
    }
    fn combo(&mut self, combo: Combo) -> Result<()> {
        let (vk, extended) = mac_key(combo.key)?;
        // Modifiers already held by `key.modifiers` stay down and are not pressed twice.
        let extra = Self::wanted(combo.flags) & !self.held;
        let mut events = Self::press(extra, true);
        events.extend(tap_vk(vk, extended));
        events.extend(Self::press(extra, false));
        send(&events)
    }
    fn modifiers(&mut self, flags: u64) -> Result<()> {
        let wanted = Self::wanted(flags);
        let mut events = Self::press(wanted & !self.held, true);
        events.extend(Self::press(self.held & !wanted, false));
        send(&events)?;
        self.held = wanted;
        Ok(())
    }
    fn system(&mut self, key: SystemKey) -> Result<()> {
        let vk = match key {
            SystemKey::VolumeUp => 0xAF,
            SystemKey::VolumeDown => 0xAE,
            SystemKey::Mute => 0xAD,
            SystemKey::PlayPause => 0xB3,
            SystemKey::Next => 0xB0,
            SystemKey::Previous => 0xB1,
            SystemKey::BrightnessUp | SystemKey::BrightnessDown => {
                bail!("Windows has no brightness keys; the brightness dial changes it instead")
            }
        };
        send(&tap_vk(vk, false))
    }
}
impl Drop for WinPoster {
    /// Never leave a modifier stuck down.
    fn drop(&mut self) {
        let _ = send(&Self::press(self.held, false));
    }
}

/// One key with modifiers, from outside the input queue (the built-in hotkey and paste actions).
pub fn tap(code: u16, flags: u64) -> Result<()> {
    WinPoster::new().combo(Combo { flags, key: code })
}
/// Presses or releases one key without modifiers (used by push-to-talk).
pub fn key_state(code: u16, down: bool) -> Result<()> {
    let (vk, extended) = mac_key(code)?;
    let mut flags = if extended { KEY_EXTENDED } else { 0 };
    if !down {
        flags |= KEY_UP;
    }
    send(&[key(vk, 0, flags)])
}
/// One media or volume key.
pub fn tap_system(key: SystemKey) -> Result<()> {
    WinPoster::new().system(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_is_control_and_the_windows_key_is_its_own() {
        assert_eq!(WinPoster::wanted(CMD), WinPoster::wanted(CONTROL));
        assert_eq!(WinPoster::wanted(CMD | CONTROL), 0b0001);
        assert_eq!(WinPoster::wanted(SHIFT | OPTION), 0b0110);
        assert_eq!(WinPoster::wanted(WIN), 0b1000);
        assert_eq!(WinPoster::wanted(0), 0);
    }

    #[test]
    fn releases_come_in_reverse_order() {
        let order = |down| {
            WinPoster::press(0b0111, down)
                .iter()
                .map(|i| unsafe { i.u.key.vk })
                .collect::<Vec<_>>()
        };
        assert_eq!(order(true), [0x11, 0x10, 0x12]);
        assert_eq!(order(false), [0x12, 0x10, 0x11]);
    }

    #[test]
    fn a_pointer_move_keeps_its_fraction_for_the_next_one() {
        let mut p = WinPoster::new();
        // Nothing is sent for less than a pixel, so this needs no desktop.
        p.move_by(0.4, -0.4).unwrap();
        p.move_by(0.4, -0.4).unwrap();
        assert!((p.carry.0 - 0.8).abs() < 1e-9 && (p.carry.1 + 0.8).abs() < 1e-9);
    }

    #[test]
    fn the_clipboard_round_trips_unicode_text() {
        let text = "paste ✓ 日本 😀";
        set_clipboard(text).unwrap();
        let read = unsafe {
            assert_ne!(OpenClipboard(std::ptr::null_mut()), 0);
            let memory = GetClipboardData(CF_UNICODETEXT);
            let units = GlobalLock(memory).cast::<u16>();
            let len = (0..).take_while(|i| *units.add(*i) != 0).count();
            let read = String::from_utf16(std::slice::from_raw_parts(units, len)).unwrap();
            GlobalUnlock(memory);
            CloseClipboard();
            read
        };
        assert_eq!(read, text);
    }

    /// The real call, with a key no keyboard has (VK 0xE8 is unassigned): proves `SendInput` is linked,
    /// the `INPUT` layout is the size Windows expects (it refuses any other) and the session accepts input.
    #[test]
    fn send_input_accepts_a_harmless_key() {
        let expected = if cfg!(target_pointer_width = "64") {
            40
        } else {
            28
        };
        assert_eq!(size_of::<Input>(), expected);
        send(&tap_vk(0xE8, false)).unwrap();
        let mut p = WinPoster::new();
        p.modifiers(SHIFT).unwrap();
        p.modifiers(0).unwrap();
    }
}

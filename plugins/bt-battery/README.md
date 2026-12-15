# Bluetooth battery

`com.duodeck.btbattery` — shows the battery % of a Bluetooth device connected to the Mac (AirPods including
left/right/case where reported — the face shows the lowest part; Magic Keyboard/Mouse/Trackpad, controllers) as a live
`level` face; the title carries the device name plus a charging mark, because a `level` face carries only the value.
The `device` text setting picks the device by name (empty = the first device found), since a declared enum cannot
list devices found at run time. Batteries are read with fixed argv and no shell — `ioreg -r -k BatteryPercent -l`
and `system_profiler SPBluetoothDataType -json` — and polled every 60 s only while the key is visible. Tests:
`node --test` in `com.duodeck.btbattery.sdPlugin` (fixture parsers, argv, fake timers); `cargo test` in `engine/`
loads the manifest.

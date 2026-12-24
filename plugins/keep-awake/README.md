# Keep Mac awake

One key (plugin `com.duodeck.keepawake`) that holds the Mac awake, like caffeine: on runs `caffeinate -di`
(fixed argv, no shell), off ends it. The `Keep awake for` setting picks indefinite (default), 30 min, 1 h or 2 h,
after which the key turns itself off. There is one hold for the Mac, shared by every Keep awake key. It survives a
page change and a phone disconnect. Removing a key does not end it at once (the computer cannot tell a removed key
from a hidden one): add or show any Keep awake key and press it, or it ends after 12 hours with no such key on screen.
It always ends when the plugin stops. Plain Node 24, no
dependencies. Tests: `node --test` in the bundle folder.

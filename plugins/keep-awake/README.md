# Keep Mac awake

One key (plugin `com.duodeck.keepawake`) that holds the Mac awake, like caffeine: on runs `caffeinate -di`
(fixed argv, no shell), off ends it. The `Keep awake for` setting picks indefinite (default), 30 min, 1 h or 2 h,
after which the key turns itself off; the child always ends when the key or the plugin stops. Plain Node 24, no
dependencies. Tests: `node --test` in the bundle folder.

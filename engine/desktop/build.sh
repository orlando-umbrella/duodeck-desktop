#!/bin/sh
# Quick local build: debug engine + ad-hoc signed engine/target/DuoDeck.app (engine runs as a child of the app).
# The distributable (signed, notarized, dmg) is made by package.sh.
exec "$(dirname "$0")/package.sh" --dev "$@"

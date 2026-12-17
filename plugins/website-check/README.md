# Website check

One key (plugin `com.duodeck.websitecheck`) that shows whether a website answers and how fast: on means the
final response, after redirects, has a 2xx status, and the second line shows how long the round trip took
("142 ms"). Another status shows off with that status ("HTTP 503"); a timeout, a refused connection, a DNS
failure or a bad address shows off with "No answer". A press checks again at once.

Settings: **Address** (required; only `http://` and `https://` are checked — an address without a scheme is
read as `https://`), **Name** (the key's title; empty falls back to the address's host), and **Check every**
(1, 5 or 15 minutes, default 5; checked only while the key is visible).

What it contacts: the host in the Address setting, and wherever that address redirects — nothing else, no
telemetry. One GET per check, a 10 second timeout, the body is never read (it is released as soon as the
status is known), and the address is never logged.

Plain Node 24, no dependencies. Tests: `node --test` in the bundle folder; startup:
`node plugins/smoke.mjs plugins/website-check/com.duodeck.websitecheck.sdPlugin` from the repository root.
Not tried on a Mac.

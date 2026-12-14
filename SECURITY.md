# Security policy

DuoDeck Desktop pairs with phones over your local network and runs plugin code
on your Mac, so security reports are taken seriously.

## Reporting a vulnerability

Please report privately through GitHub's security advisories:
**Security → Report a vulnerability** on this repository
(<https://github.com/orlando-umbrella/duodeck-desktop/security/advisories/new>).
Do not open a public issue for a vulnerability.

Include the DuoDeck version, what you did,
what you expected and what happened. A proof of concept helps.

You can expect an acknowledgement within a few days. We will keep you updated,
agree a disclosure date with you, and credit you in the advisory if you wish.

## Scope

In scope: the engine (pairing, TLS pinning, the phone API in
[docs/PROTOCOL.md](docs/PROTOCOL.md), plugin install and hosting, the built-in
computer actions), the menu-bar app, the update path (Sparkle feed and
signatures) and the packaging scripts.

Out of scope: vulnerabilities in third-party plugins from the catalogue (report
them to the plugin's author), and attacks that require the attacker to already
run code as your macOS user, who owns the engine's keys and pairing records.

## Supported versions

Only the latest release is supported.

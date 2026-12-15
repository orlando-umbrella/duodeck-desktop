# Button requests: what we build, what we refuse

People ask for new buttons from the app (Settings → Request a button). A request is either **a link to a public plugin**
(for example a `.streamDeckPlugin` on GitHub) or **a description** of what they want. Requests land in the Flicker project
`duodeck` as suggestions. Triage applies this policy before anything is planned, and the factory only picks up requests
triage has accepted.

## Two paths

1. **Link to a public plugin** → we may add it to the catalogue (one-tap install on the person's computer), only if:
   - its licence allows redistribution (MIT, Apache-2.0, BSD, MPL, GPL with source; no licence = no), and we keep its
     notices; GPL code is never copied into our own code;
   - it is not DRM-protected and getting it does not mean bypassing anyone's protection (Elgato Marketplace DRM included);
   - a security review of the pinned version passes: no obfuscated or minified-only code we cannot read, no downloads of
     code at run time, no telemetry or network calls beyond what its feature needs, no reading of files, keychains,
     clipboard or keystrokes beyond what its feature needs, no privilege escalation;
   - we pin the exact version (hash) we reviewed; updates are reviewed again.
2. **Description** → we build it ourselves as a first-party action when it fits the product and is safe; otherwise we decline
   with a short, polite reason the person can see in My requests.

Someone who opens a plugin file in the app can also **suggest it for the catalogue**. The request then carries the plugin's
id, version, SHA-256 and, when known, its source link (`metadata.category` = `catalogue_candidate`). It is judged by path 1:
the review is of the file with that hash, taken from a public source with a licence. Having installed a file says nothing
about its review.

## Never built or listed (decline)

- **Harm to other people:** spying on or tracking someone else, covert recording, stalkerware, doxxing, harassment or
  spam automation (mass messages, fake engagement, review/vote manipulation).
- **Security abuse:** keyloggers, credential or cookie theft, malware, remote access to machines the person does not own,
  exploits, bypassing logins, rate limits, paywalls, licence checks or DRM.
- **Cheating and fraud:** game cheats, aimbots, anti-cheat bypass, auto-clickers for competitive games or gambling,
  scalping/sniping bots, anything that deceives a service or person for gain.
- **Illegal or dangerous content:** piracy, weapons, drugs, sexual content involving minors, extremist content, gambling
  where it is illegal, anything facilitating crime.
- **Unsafe device control:** actions that could hurt people or property without a confirmation (door locks, alarms,
  garage doors, heaters, medical devices) are built only with an explicit confirm step and never as a one-tap toggle.
- **Privacy:** nothing that sends a person's data anywhere they did not ask for; no hidden analytics.

## Triage rules

- When in doubt, decline or ask for detail; never build a guess at something that could be harmful.
- Requests that touch money, security, other people's accounts or physical safety get a human (owner) look before
  the factory may start.
- The reply the person sees is short and neutral; no lecture, no detail of how to do the refused thing.
- Duplicate requests are merged, so popular asks rise.

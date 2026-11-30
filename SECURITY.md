# Security Policy

## Supported versions

Only the [latest release](https://github.com/Cosmos-0118/Terse/releases/latest) receives security fixes. Fixes ship as a new version, so please update before reporting.

Page rendering and the JavaScript engine come from Microsoft Edge WebView2, which updates on its own. Report bugs in WebView2 itself to [Microsoft](https://msrc.microsoft.com/).

## Reporting a vulnerability

**Do not open a public issue, pull request or discussion for a security problem.**

1. **Preferred:** report it privately on GitHub at [Security → Report a vulnerability](https://github.com/Cosmos-0118/Terse/security/advisories/new).
2. **If you cannot use GitHub:** email [dhanush13244@gmail.com](mailto:dhanush13244@gmail.com) with `Terse security` in the subject.

Please include your Terse version and how you installed it, your Windows version and build, what an attacker needs (for example, a malicious web page or a crafted file) and what they gain, and steps to reproduce.

## What happens next

- We aim to acknowledge a report within **7 days**.
- We will confirm whether we can reproduce it and keep you updated while we work on a fix.
- After the fixed release is published, we publish a GitHub security advisory and credit you unless you prefer to stay anonymous.

Please give us a reasonable chance to release a fix before sharing details publicly.

## Scope

Most useful are reports about the parts Terse adds on top of WebView2:

- A web page reaching browser-internal pages (Settings, New Tab, Start Page editor) or the native bridge they use.
- Start Page themes or effects escaping their folder or running with more access than a normal page.
- Bypasses of the ad and tracker blocker that let blocked requests through.
- Downloads saved somewhere other than the chosen location, or opened without the user asking.
- Leaks of browsing data (history, cookies, session) outside the profile folder.
- Release integrity: the installer, the portable ZIP and `SHA256SUMS.txt`.

Out of scope: attacks that already need code running as the current user or physical access to an unlocked machine, and denial of service against your own machine.

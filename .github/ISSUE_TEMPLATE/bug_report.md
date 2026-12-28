---
name: Bug report
about: Something isn't working as documented
title: ''
labels: bug
---

## Summary

A clear, concise description of what's broken.

## Reproduction

Minimum steps to reproduce. Include the exact command, callsign / frequency
in use, and any TUI keybinds pressed.

```
1. ...
2. ...
3. ...
```

## Expected vs. actual

- **Expected:**
- **Actual:**

## Environment

- Pancetta version: output of `pancetta --version`
- OS: (Linux / macOS / Windows; distro/version)
- Rust toolchain: `rustc --version`
- Rig (if relevant): make/model
- Hamlib: `rigctld --version` (if rig control involved)

## Support bundle

Run `pancetta support-bundle --output pancetta-support.tar.gz`, look through
it, and attach it: it carries the version, the config with secrets removed,
and the last day of logs. If the bundle will not build, attach the relevant
`~/.pancetta/logs/pancetta.log.YYYY-MM-DD` or slice instead, trimmed to the
failing window.

## Anything else

Screenshots, related issues, things you've already ruled out.

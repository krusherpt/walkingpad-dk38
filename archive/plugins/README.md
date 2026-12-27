# Archived plugins

The external plugin host and the HTTP bridge example are archived for now and
disabled by default. No plugin is loaded at startup; pass `--plugin-dir` only
when you explicitly want to re-enable one (for example
`--plugin-dir archive/plugins` for the archived http-bridge).

The installed plugin directory was also archived on the desktop:
`~/.config/walkingpad-dk38/plugins-archive-2026-12-27/http-bridge`.

Samsung Health sync via the Android companion (`android/health-connect-sync/`)
needs the HTTP bridge (`GET /sessions`) when re-enabled; with plugins archived
that sync path is paused.

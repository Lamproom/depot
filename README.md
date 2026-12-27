<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/Lamproom/brand/main/headers/depot-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/Lamproom/brand/main/headers/depot-light.png">
    <img alt="Depot" src="https://raw.githubusercontent.com/Lamproom/brand/main/headers/depot-dark.png" width="100%">
  </picture>
</p>

<!-- docs -->
<p align="center"><a href="https://lamproom.github.io/depot/"><b>Docs</b></a>: setup, every command and every config key, on one page.</p>
<!-- /docs -->

<p align="center">
  <a href="https://github.com/Lamproom/depot/releases/latest"><img src="https://img.shields.io/github/v/release/Lamproom/depot?color=88c0d0&label=release" alt="Release"></a>
  <img src="https://img.shields.io/badge/pkg-lamproom--depot--bin-88c0d0" alt="lamproom-depot-bin">
  <img src="https://img.shields.io/badge/status-pre--1.0-ebcb8b" alt="Pre-1.0">
  <img src="https://img.shields.io/badge/platform-Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-a3be8c" alt="Linux, macOS, Windows">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-b48ead" alt="MIT license"></a>
</p>

Meta-CLI and standalone theme lamp for the [Lamproom](https://github.com/Lamproom) suite. Wraps `bar-anchor`'s shared app catalog and 8 WCAG-verified palettes into one CLI (`lamproom`, zero GTK dependency) and a Linux GTK4 layer-shell drawer (`lamproom-board`). It also ships the suite's Polkit password dialog (`lamproom-polkit`):

- `lamproom bar`: emits a Waybar/Gantry JSON stream for the quiet `desk` theme lamp watching `theme.json`.
- `lamproom toggle [--center]`: opens or closes `lamproom-board`, a 2x4 grid of self-previewing palette cards (`1-8` pick, `d` dark/light flip, `w` wallpaper toggle, `Esc` close).
- `lamproom doctor [--json] [--fast] [--app <id>]`: runs shared checks once (compositor, bar host, deleted binaries after upgrades, duplicate `<app> bar` streams, `~/.local/bin` shadowing `/usr/bin`, theme sync, stale drawer sockets, failed user units, the Polkit agent) and fans out per-app `doctor` checks in parallel.
- `lamproom status [--json]`: reports active theme, Gantry status, resident drawers, daemons, systemd unit states, duplicate bar streams, and total RSS.
- `lamproom theme [<nord|gruvbox|catppuccin|tokyo-night|rose-pine|kanagawa|paper|latte|next|flip|daypress>] [--no-wallpaper] [--json]`: writes `$XDG_STATE_HOME/lamproom/{theme.json,palette.css}` atomically so GTK drawers and Gantry hot-reload without restarting, and updates Daypress.
- `lamproom setup [--apply] [--app <id>]`: inspects and enables pending user systemd services and lists one-time interactive or root steps.

- `lamproom scale [<default|comfort|large|next|0.8..1.6>] [--auto-width|--no-auto-width] [--json]`: prints or sets the text and layout size of every drawer at once.
- `lamproom scrim [<off|subtle|strong|next>] [--json]`: prints or sets how much an open drawer dims the screen behind it.

## Config

Every drawer in the suite reads `~/.config/bar-anchor/config.toml` (`BAR_ANCHOR_CONFIG` points elsewhere). `lamproom scale` and `lamproom scrim` write it for you, and open drawers pick a change up at once. An empty or missing file gives these defaults:

```toml
scale = "default"       # "default" (1.0), "comfort" (1.15), "large" (1.25) or a number from 0.8 to 1.6
auto_width = true       # widen drawers with the scale (drawers wider than 700 px keep their width)
scrim = "strong"        # how much an open drawer dims the screen behind it: "off", "subtle" or "strong"
panel_alpha = 1.0       # drawer opacity, from 0.5 to 1.0
# idle_exit_secs = 600  # seconds a hidden drawer waits before exiting (omit for each app's default, 0 disables)
```

The theme is not a config key: `lamproom theme` writes it to `$XDG_STATE_HOME/lamproom/theme.json` and `palette.css`, and the theme drawer keeps its own choices (wallpaper sync, the last dark and light palettes) in `$XDG_STATE_HOME/lamproom/prefs.json`.

## Polkit agent

`lamproom-polkit` (Linux) asks for your password when an app needs root through Polkit, in a dialog that follows the suite's theme and scale. A session has one agent at a time, so turn off any other one first (`hyprpolkitagent`, for example), then:

```sh
systemctl --user enable --now lamproom-polkit.service
```

Until the other agent stops, `lamproom-polkit` keeps running and tries to register again every 30 seconds. It never runs as root: polkit's own helper checks the password, over `/run/polkit/agent-helper.socket`, or through the setuid helper on systems without that socket. The helper only starts once you submit a password, so cancelling the dialog doesn't count as a failed login.

## Install

On Arch Linux via [Lamproom/pkgbuilds](https://github.com/Lamproom/pkgbuilds#install):

```sh
paru -Sy --pkgbuilds && paru -S lamproom-depot-bin
```

`lamproom` (the meta-package) also pulls in `lamproom-depot-bin`.

## Build from source

```sh
cargo build --release --locked --bin lamproom
cargo test --locked
```

## License

[MIT](LICENSE)

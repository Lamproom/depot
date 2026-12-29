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
- `lamproom session <start|stop|preflight|status|timeline|reload|mode|run|setup>`: delegates to `lamproom-session` (Linux) for orchestrated Wayland startup, slice/env hygiene, crash recovery, guarded teardown, rolling live reload of upgraded binaries, and boot timeline reporting.

## Session manager (`lamproom-session`)

`lamproom-session` (Linux, zero GTK) orchestrates the full Wayland session lifecycle from `/usr/share/wayland-sessions/lamproom.desktop` or `tty1` login:

- **Stage 0:** single-session lock, crash-loop guard, hardware GPU detection (NVIDIA env vars only when the proprietary driver is active), curated environment allowlist, theme/GTK pre-sync, and stale drawer socket sweep.
- **Stage 1:** compositor launch (`niri`, `sway`, or `hyprland`) inside `session.slice` with output-settle wait.
- **Stage 2:** ordered shell daemon startup inside `session-lamproom.slice` (under `session.slice`), waiting on daemon sockets before starting `gantry.service` and applying Daypress wallpaper after `awww-daemon` is listening.
- **Stage 3:** declarative workspace apps from `~/.config/lamproom/session.toml` launched directly into `app.slice` transient scopes after the bar and wallpaper are painted.
- **Teardown & reload:** `preflight`/`stop` checks active Switchyard jobs, Logbook recordings (`--flush`), and Roundhouse upgrades (blocking logout, reboot, and poweroff during an active update), revokes Signal Box grants across clean/crash/safe exits, closes GUI windows cleanly, and stops session targets. `reload --upgraded` rolling-restarts stale binaries (including stray out-of-unit daemons and `gantry.service` when lamp `bar` children are stale) without interrupting active recordings or grants.
- **Setup:** `lamproom-session setup --apply` installs slice, profile-skip condition, and ordering drop-ins under `~/.config/systemd/user/` (for shell daemons, `gantry.service`, `points.service`, and `voxtype.service`) and seeds `~/.config/lamproom/session.toml` if absent. `switchyard.service` stays on `graphical-session.target` until Switchyard reads the user systemd environment per task.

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

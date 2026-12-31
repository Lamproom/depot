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

Meta-CLI and Workbench control lamp for the [Lamproom](https://github.com/Lamproom) suite. Wraps `bar-anchor`'s shared app catalog and 8 WCAG-verified palettes plus a zero-GTK display/input backend (`depot-hw`) into one CLI (`lamproom`) and a 5-tab Linux GTK4 layer-shell workbench drawer (`lamproom-board`). It also ships the suite's Polkit password dialog (`lamproom-polkit`) and XDG Desktop Portal backend (`lamproom-portal`):

- `lamproom bar`: emits a Waybar/Gantry JSON stream for the Depot lamp watching `theme.json` and `hw-status.json` (fallback gear glyph, quiet in dark/light, amber countdown during a display revert test, red `err` on config conflict or validation failure).
- `lamproom toggle [--center] [--tab theme|displays|input|portals|defaults|suite]`: opens or closes `lamproom-board`, switching between compact (`420px`) `Theme`/`Suite` tabs and wide (`740px`) `Displays`/`Input`/`Portals` (including inline `Default Apps`) tabs.
- `lamproom portal status|grants|revoke|release|trigger|doctor`: manages `lamproom-portal` (`Settings`, `AppChooser`, `Access`, `Inhibit`, `GlobalShortcuts`), persisted shortcut grants, active inhibits, and routing checks.
- `lamproom defaults list|get|set|apps|apply|prune|doctor|export` (alias `mime`): manages XDG default apps (`mimeapps.list`, `xdg-terminals.list`, and declarative `~/.config/lamproom/defaults.toml` 3-way merge with `$XDG_STATE_HOME/lamproom/defaults-applied.json`), includes `NoDisplay=true` MIME handlers (such as `okularApplication_pdf.desktop`), and honors `Hidden=true` masking.
- `lamproom display list|init|apply|confirm|revert|profile|watch`: inspects connected monitors, captures profiles into `~/.config/lamproom/hardware.toml`, compiles git-clean compositor drop-ins under `$XDG_STATE_HOME/lamproom/compositor/`, guards transient mode changes with an out-of-process 15-second rollback watchdog, and optionally watches hotplug events (`lamproom-display.service`).
- `lamproom input show|init|set|apply|conflicts`: manages XKB keyboard layout/options, repeat delay and rate, NumLock, per-device pointer/touchpad libinput settings, focus-follows-mouse policy, and inline compositor config conflict detection.
- `lamproom doctor [--json] [--fast] [--mime] [--app <id>]`: runs shared checks once (compositor, bar host, deleted binaries after upgrades, duplicate `<app> bar` streams, `~/.local/bin` shadowing `/usr/bin`, theme sync, stale drawer sockets, failed user units, Polkit agent, display/input drop-in validation, and default apps) and fans out per-app `doctor` checks in parallel. `--mime` runs only the detailed MIME/defaults audit.
- `lamproom status [--json]`: reports active theme, Gantry status, resident drawers, daemons, systemd unit states, duplicate bar streams, and total RSS.
- `lamproom theme [<nord|gruvbox|catppuccin|tokyo-night|rose-pine|kanagawa|paper|latte|next|flip|daypress>] [--no-wallpaper] [--json]`: writes `$XDG_STATE_HOME/lamproom/{theme.json,palette.css}` atomically so GTK drawers and Gantry hot-reload without restarting, updates Daypress, and carries the theme to KDE, Qt and GTK apps (see [Other apps](#other-apps)).
- `lamproom setup [--apply] [--app <id>]`: inspects and enables pending user systemd services and lists one-time interactive or root steps (including compositor `include` snippets and optional `lamproom-display.service`).
- `lamproom scale [<default|comfort|large|next|0.8..1.6>] [--auto-width|--no-auto-width] [--json]`: prints or sets the text and layout size of every compact drawer at once.
- `lamproom scrim [on|off|toggle|subtle|strong|next] [--darkness <0..80|0%..80%|0.0..0.8>] [--blur <0..100|0%..100%|0.0..1.0>] [--json]`: prints or sets the backdrop scrim toggle, darkness tint, and blur strength behind open drawers.
- `lamproom session <start|stop|preflight|status|timeline|reload|mode|run|setup>`: delegates to `lamproom-session` (Linux) for orchestrated Wayland startup, slice/env hygiene, crash recovery, guarded teardown, rolling live reload of upgraded binaries, and boot timeline reporting.

## Other apps

`lamproom theme`, the theme drawer and `lamproom-session` write the active theme for apps that do not read the suite's own files. Only the keys below change; everything else in these files stays as it was. Running KDE and Qt apps pick a new theme up when they next start.

- **KDE apps** (Okular, Kdenlive): `~/.config/kdeglobals` and the `Lamproom` color scheme in `~/.local/share/color-schemes/`. No Plasma package is needed for the colors.
- **Qt6 through `qt6ct`**: `~/.config/qt6ct/qt6ct.conf` and `colors/lamproom.conf`, when `qt6ct` is installed or has a config folder. Qt reads them only with `QT_QPA_PLATFORMTHEME=qt6ct` in the session environment (for example under `[env]` in `~/.config/lamproom/session.toml`), and outside Plasma that is also what gives KDE apps the font.
- **GTK3 and GTK4**: theme, dark preference, cursor and font in `gtk-3.0/settings.ini` and `gtk-4.0/settings.ini`, plus `color-scheme`, `gtk-theme` and `cursor-theme` in `gsettings`.

`gtk_theme_dark`, `gtk_theme_light`, `font_name` and `monospace_font_name` in `~/.config/lamproom/portal.toml` override the defaults (`Nordic`, `Adwaita`, `PragmataPro 11`, `PragmataPro Mono 11`).

## Session manager (`lamproom-session`)

`lamproom-session` (Linux, zero GTK) orchestrates the full Wayland session lifecycle from `/usr/share/wayland-sessions/lamproom.desktop` or `tty1` login:

- **Stage 0:** single-session lock, crash-loop guard, hardware GPU detection (NVIDIA env vars only when the proprietary driver is active), curated environment allowlist, one cursor for every app (`XCURSOR_THEME=Adwaita`, `XCURSOR_SIZE=24` unless already set), theme pre-sync for KDE, Qt and GTK apps, and stale drawer socket sweep.
- **Stage 1:** compositor launch (`niri`, `sway`, or `hyprland`) inside `session.slice` with output-settle wait.
- **Stage 2:** ordered shell daemon startup inside `session-lamproom.slice` (under `session.slice`), waiting on daemon sockets before starting `gantry.service` and applying Daypress wallpaper via `daypress.service` (or `lamproom-awww.service` when configured for `awww`).
- **Stage 3:** declarative workspace apps from `~/.config/lamproom/session.toml` launched directly into `app.slice` transient scopes after the bar and wallpaper are painted.
- **Teardown & reload:** `preflight`/`stop` checks active Switchyard jobs, Logbook recordings (`--flush`), Roundhouse upgrades (blocking logout, reboot, and poweroff during an active update), and Coupler flushing removable drives (`flushing_drives > 0`, blocking logout, reboot, poweroff, and suspend), revokes Signal Box grants across clean/crash/safe exits, closes GUI windows cleanly, and stops session targets. `reload --upgraded` restarts each unit whose own daemon was replaced on disk or maps deleted system shared libraries (such as after a glibc or GTK upgrade), stops stray stale daemons and drawers, restarts `gantry.service` when one of its lamps is stale, and removes drawer sockets nobody answers. It works in any session with a systemd user manager, not only one `lamproom-session` started, and counts a unit as restarted only once it runs again. Logbook waits while it records (or cannot say whether it does), Layover waits while the screen is locked, and Signal Box's grants are left alone.
- **Setup:** `lamproom-session setup --apply` installs slice, profile-skip condition, and ordering drop-ins under `~/.config/systemd/user/` (for shell daemons, `gantry.service`, `points.service`, and `daypress.service`) and seeds `~/.config/lamproom/session.toml` if absent. `switchyard.service` stays on `graphical-session.target` until Switchyard reads the user systemd environment per task.

## Config

Every drawer in the suite reads `~/.config/bar-anchor/config.toml` (`BAR_ANCHOR_CONFIG` points elsewhere). `lamproom scale` and `lamproom scrim` write it for you, and open drawers pick a change up at once. An empty or missing file gives these defaults:

```toml
scale = "default"       # "default" (1.0), "comfort" (1.15), "large" (1.25) or a number from 0.8 to 1.6
auto_width = true       # widen drawers with the scale (drawers wider than 700 px keep their width)
scrim = "strong"        # backdrop scrim state: "off", "subtle" or "strong" (kept compatible with older drawers)
# scrim_darkness = 0.35 # optional custom tint opacity, 0.0 to 0.80 (default 0.20 dark / 0.14 light)
# scrim_blur = 0.65     # optional blur strength, 0.0 to 1.0 (0 disables blur, default 0.08)
panel_alpha = 1.0       # drawer opacity, from 0.5 to 1.0
# idle_exit_secs = 600  # seconds a hidden drawer waits before exiting (omit for each app's default, 0 disables)
```

The theme is not a config key: `lamproom theme` writes it to `$XDG_STATE_HOME/lamproom/theme.json` and `palette.css`, and the theme drawer keeps its own choices (wallpaper sync, the last dark and light palettes) in `$XDG_STATE_HOME/lamproom/prefs.json`.

Display profiles and input policy live in `~/.config/lamproom/hardware.toml` (`LAMPROOM_HARDWARE_CONFIG` overrides). Compiled compositor drop-ins live outside dotfiles under `$XDG_STATE_HOME/lamproom/compositor/` (`niri-displays.kdl`, `niri-input.kdl`, `niri-shortcuts.kdl`, `niri-scrim.kdl`), pulled in via optional includes (place `niri-scrim.kdl` after any default drawer `layer-rule`):

```kdl
include optional=true "~/.local/state/lamproom/compositor/niri-displays.kdl"
include optional=true "~/.local/state/lamproom/compositor/niri-input.kdl"
include optional=true "~/.local/state/lamproom/compositor/niri-shortcuts.kdl"
include optional=true "~/.local/state/lamproom/compositor/niri-scrim.kdl"
```

## Hotplug watcher (optional)

`lamproom-display.service` watches `zwlr_output_manager_v1` (with `wl_output` fallback on Niri) or Sway's `output` event stream, debounces bursts by `debounce_ms` (default 1500 ms), and applies matching profiles when `auto_switch = true`:

```sh
systemctl --user enable --now lamproom-display.service
```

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

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/Lamproom/brand/main/headers/depot-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/Lamproom/brand/main/headers/depot-light.png">
    <img alt="Depot" src="https://raw.githubusercontent.com/Lamproom/brand/main/headers/depot-dark.png" width="100%">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/Lamproom/depot/actions/workflows/ci.yml"><img src="https://github.com/Lamproom/depot/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/Lamproom/depot/releases/latest"><img src="https://img.shields.io/github/v/release/Lamproom/depot?color=88c0d0&label=release" alt="Release"></a>
  <img src="https://img.shields.io/badge/pkg-lamproom--depot--bin-88c0d0" alt="lamproom-depot-bin">
  <img src="https://img.shields.io/badge/status-pre--1.0-ebcb8b" alt="Pre-1.0">
  <img src="https://img.shields.io/badge/platform-Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-a3be8c" alt="Linux, macOS, Windows">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-b48ead" alt="MIT license"></a>
</p>

Meta-CLI for the [Lamproom](https://github.com/Lamproom) suite. Wraps `bar-anchor`'s shared app catalog and palette state into four commands with zero GTK dependency:

- `lamproom doctor [--json] [--fast] [--app <id>]`: runs shared checks once (compositor, bar host, deleted binaries after upgrades, duplicate `<app> bar` streams, `~/.local/bin` shadowing `/usr/bin`, theme sync, stale drawer sockets, failed user units) and fans out per-app `doctor` checks in parallel.
- `lamproom status [--json]`: reports active theme, Gantry status, resident drawers, daemons, systemd unit states, duplicate bar streams, and total RSS.
- `lamproom theme [<nord|gruvbox|catppuccin|paper|daypress>] [--no-wallpaper] [--json]`: writes `$XDG_STATE_HOME/lamproom/{theme.json,palette.css}` atomically so GTK drawers hot-reload without restarting, updates Gantry via IPC, and updates Daypress.
- `lamproom setup [--apply] [--app <id>]`: inspects and enables pending user systemd services and lists one-time interactive or root steps.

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

#!/usr/bin/env bash
# Captures headless Broadway PNGs of lamproom-board Portals/Suite tabs and all 3
# Layer-Shell portal dialogs under the user's real PragmataPro Liga style.css.
#
# Usage: tools/shot.sh [out_dir]
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${1:-/tmp/depot-ui-shots}"
BIN="${DEPOT_BOARD_BIN:-$REPO_ROOT/target/debug/lamproom-board}"
STYLE_CSS="${BAR_ANCHOR_STYLE:-$HOME/.config/bar-anchor/style.css}"

if [[ ! -x "$BIN" ]]; then
  echo "error: $BIN not found; build depot-board first" >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
WORK="$(mktemp -d /tmp/depot-shot-env.XXXXXX)"
BROADWAY_PID=""
BROADWAY_DIR="$WORK/bway"
BROADWAY_LOG="$WORK/bway.log"
mkdir -p "$BROADWAY_DIR"
chmod 700 "$BROADWAY_DIR"

cleanup() {
  if [[ -n "$BROADWAY_PID" ]]; then
    kill "$BROADWAY_PID" 2>/dev/null || true
    wait "$BROADWAY_PID" 2>/dev/null || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

XDG_RUNTIME_DIR="$BROADWAY_DIR" gtk4-broadwayd :94 >"$BROADWAY_LOG" 2>&1 &
BROADWAY_PID=$!
BROADWAY_SOCK=""
for _ in $(seq 1 40); do
  BROADWAY_SOCK="$(ls "$BROADWAY_DIR"/broadway*.socket 2>/dev/null | head -n1 || true)"
  [[ -n "$BROADWAY_SOCK" && -S "$BROADWAY_SOCK" ]] && break
  sleep 0.05
done
if [[ -z "$BROADWAY_SOCK" || ! -S "$BROADWAY_SOCK" ]]; then
  echo "error: gtk4-broadwayd failed to start: $(cat "$BROADWAY_LOG" 2>/dev/null)" >&2
  exit 1
fi
BROADWAY_BASE="$(basename "$BROADWAY_SOCK")"
DISP=":94"

write_env() {
  local name="$1" theme="$2" scale="$3"
  local d="$WORK/$name"
  mkdir -p "$d/config/bar-anchor" "$d/config/lamproom" "$d/config/xdg-desktop-portal" "$d/state/lamproom" "$d/run/lamproom"
  ln -sfn "$BROADWAY_SOCK" "$d/run/$BROADWAY_BASE"
  printf '{"theme":"%s"}\n' "$theme" >"$d/state/lamproom/theme.json"
  printf 'scale = "%s"\n' "$scale" >"$d/config/bar-anchor/config.toml"
  python3 - "$theme" "$d/state/lamproom/palette.css" <<'PY'
import re, sys
theme, out = sys.argv[1], sys.argv[2]
# Extract official palette tokens from bar-anchor or fall back to Nord/Paper.
palettes = {
    "nord": {
        "panel": "#2e3440", "border": "#434c5e", "tile": "#3b4252", "tile_hover": "#434c5e",
        "menu": "#242933", "well": "#1e222a", "track": "#4c566a", "fg": "#d8dee9",
        "bright": "#eceff4", "dim": "#9aa5b8", "ink": "#1e222a", "accent": "#88c0d0",
        "go": "#a3be8c", "caution": "#ebcb8b", "burn": "#d08770", "stop": "#bf616a",
        "frost": "#81a1c1", "violet": "#b48ead", "idle": "#616e88", "hint": "#434c5e",
    },
    "paper": {
        "panel": "#f7f3ea", "border": "#bfb5a3", "tile": "#ece6d8", "tile_hover": "#e2dac8",
        "menu": "#faf7f0", "well": "#e6dfd1", "track": "#cfc6b5", "fg": "#332f28",
        "bright": "#1b1814", "dim": "#5a5347", "ink": "#faf7f0", "accent": "#235b6e",
        "go": "#3c6124", "caution": "#78500b", "burn": "#933f18", "stop": "#992837",
        "frost": "#235b6e", "violet": "#683d6c", "idle": "#6b6356", "hint": "#cfc6b5",
    },
}
p = palettes[theme]
lines = [f"@define-color ba_{k} {v};" for k, v in p.items()]
open(out, "w").write("\n".join(lines) + "\n")
PY
  echo "$d"
}

cat >"$WORK/portals-ok.json" <<'JSON'
{
  "daemon_running": true,
  "portals_conf": "[preferred]\ndefault=gtk\norg.freedesktop.impl.portal.Settings=lamproom\norg.freedesktop.impl.portal.AppChooser=lamproom;gtk\norg.freedesktop.impl.portal.Access=lamproom;gtk\norg.freedesktop.impl.portal.Inhibit=lamproom;gtk\norg.freedesktop.impl.portal.GlobalShortcuts=lamproom\norg.freedesktop.impl.portal.ScreenCast=lineside\norg.freedesktop.impl.portal.Screenshot=lineside;gtk\norg.freedesktop.impl.portal.FileChooser=freight;gtk\norg.freedesktop.impl.portal.Secret=gnome-keyring\n",
  "status": {
    "pid": 4242,
    "version": "0.7.0",
    "active_theme": "nord",
    "color_scheme": 1,
    "accent_rgb": [0.5333, 0.7529, 0.8157],
    "text_scaling_factor": 1.0,
    "sync_drawer_scale": false,
    "shortcuts_kdl_valid": true,
    "shortcuts_include_present": true,
    "shortcuts_count": 2,
    "suppressed_while_locked": 1,
    "active_inhibits": [
      {
        "handle": "/org/freedesktop/portal/desktop/request/1/mpv",
        "app_id": "mpv",
        "flags": 8,
        "reason": "Playing video fullscreen",
        "started_epoch_ms": 1700000000000
      }
    ],
    "active_shortcut_sessions": [
      {
        "session_handle": "/org/freedesktop/portal/desktop/session/1/obs",
        "app_id": "com.obsproject.Studio",
        "shortcuts": [
          {"id": "toggle_mute", "description": "Toggle microphone mute", "chord": "Ctrl+Shift+M", "persist": true}
        ]
      }
    ]
  },
  "grants": {
    "version": 1,
    "shortcuts": {
      "com.obsproject.Studio": [
        {"id": "toggle_mute", "description": "Toggle microphone mute", "chord": "Ctrl+Shift+M", "preferred_trigger": "CTRL+SHIFT+m", "persist": true, "granted_at_epoch_ms": 1700000000000}
      ],
      "com.discordapp.Discord": [
        {"id": "ptt", "description": "Push to talk", "chord": "Ctrl+Alt+V", "preferred_trigger": "CTRL+ALT+v", "persist": true, "granted_at_epoch_ms": 1700000000000}
      ]
    }
  },
  "permissions": [
    {"table": "screencast", "id": "DP-2", "app_id": "com.obsproject.Studio", "permissions": ["yes"]},
    {"table": "background", "id": "background", "app_id": "com.slack.Slack", "permissions": ["yes"]}
  ],
  "config": {"sync_drawer_scale": false, "desktop_text_scale": 1.0, "suppress_shortcuts_when_locked": true}
}
JSON

cat >"$WORK/portals-ugly.json" <<'JSON'
{
  "daemon_running": false,
  "portals_conf": "[preferred]\ndefault=gtk\norg.freedesktop.impl.portal.ScreenCast=lineside\norg.freedesktop.impl.portal.Secret=gnome-keyring\n",
  "status": {
    "pid": 0,
    "version": "",
    "active_theme": "nord",
    "color_scheme": 1,
    "accent_rgb": [0.5333, 0.7529, 0.8157],
    "text_scaling_factor": 1.0,
    "sync_drawer_scale": false,
    "shortcuts_kdl_valid": false,
    "shortcuts_include_present": false,
    "shortcuts_error": "niri validate failed: error parsing ~/.local/state/lamproom/compositor/niri-shortcuts.kdl at line 4: duplicate keybind Super+Q conflicts with inline user config block in config.kdl",
    "shortcuts_count": 1,
    "suppressed_while_locked": 3,
    "active_inhibits": [
      {
        "handle": "/org/freedesktop/portal/desktop/request/1/long",
        "app_id": "org.chromium.Chromium.very-long-instance-name",
        "flags": 13,
        "reason": "Video call WebRTC peer session active with screen sharing and extended long diagnostic text that must wrap cleanly without widening the drawer",
        "started_epoch_ms": 1700000000000
      }
    ],
    "active_shortcut_sessions": []
  },
  "grants": {
    "version": 1,
    "shortcuts": {
      "com.obsproject.Studio": [
        {"id": "toggle_recording_session_with_long_name", "description": "Toggle studio recording and stream output simultaneously", "chord": "Ctrl+Shift+Alt+R", "preferred_trigger": "", "persist": true, "granted_at_epoch_ms": 1700000000000}
      ]
    }
  },
  "permissions": [],
  "config": {"sync_drawer_scale": false, "desktop_text_scale": 1.1, "suppress_shortcuts_when_locked": true}
}
JSON

cat >"$WORK/appchooser.json" <<'JSON'
{
  "dialog": "app_chooser",
  "app_id": "com.slack.Slack",
  "content_type": "application/pdf",
  "filename": "Lamproom-Portal-Architecture-Review-2026.pdf",
  "uri": "file:///home/nate/Downloads/Lamproom-Portal-Architecture-Review-2026.pdf",
  "last_choice": "org.pwmt.zathura",
  "activation_token": "tok-1",
  "choices": [
    {"id": "org.pwmt.zathura", "name": "Zathura", "comment": "Minimalist keyboard-driven PDF viewer", "icon": "org.pwmt.zathura", "is_last_choice": true, "is_default": true, "from_portal_choices": true},
    {"id": "chromium", "name": "Chromium", "comment": "Web browser with built-in PDF viewer", "icon": "chromium", "is_last_choice": false, "is_default": false, "from_portal_choices": true},
    {"id": "org.gnome.Evince", "name": "Document Viewer", "comment": "View multi-page documents", "icon": "x-office-document", "is_last_choice": false, "is_default": false, "from_portal_choices": true}
  ],
  "all_apps": []
}
JSON

cat >"$WORK/access.json" <<'JSON'
{
  "dialog": "access",
  "app_id": "com.obsproject.Studio",
  "title": "Allow microphone capture?",
  "subtitle": "OBS Studio requests access to audio input devices",
  "body": "Granted access remains active until revoked from Depot -> Portals. Audio devices are routed through PipeWire and Points.",
  "deny_label": "Deny",
  "grant_label": "Allow access",
  "icon": "audio-input-microphone-symbolic",
  "choices": [
    {
      "id": "persist",
      "label": "Remember choice",
      "options": [
        {"id": "once", "label": "This session only"},
        {"id": "always", "label": "Always allow"}
      ],
      "selected": "once"
    }
  ]
}
JSON

cat >"$WORK/shortcuts.json" <<'JSON'
{
  "dialog": "global_shortcuts",
  "app_id": "com.obsproject.Studio",
  "app_name": "OBS Studio",
  "configure_mode": false,
  "suppress_when_locked": true,
  "shortcuts": [
    {
      "id": "toggle_mute",
      "description": "Toggle microphone mute",
      "preferred_trigger": "CTRL+SHIFT+m",
      "proposed_chord": "Ctrl+Shift+M",
      "conflict": {"kind": "clear"},
      "already_granted": false
    },
    {
      "id": "push_to_talk",
      "description": "Push to talk channel",
      "preferred_trigger": "CTRL+ALT+v",
      "proposed_chord": "Ctrl+Alt+V",
      "conflict": {"kind": "cross_app", "app_id": "com.discordapp.Discord", "shortcut_id": "ptt"},
      "already_granted": false
    },
    {
      "id": "quit_override",
      "description": "Emergency stop recording",
      "preferred_trigger": "SUPER+q",
      "proposed_chord": "Super+Q",
      "conflict": {"kind": "protected", "file": "~/.config/niri/config.kdl", "line": 312, "title": "Close window", "action": "close-window"},
      "already_granted": false
    }
  ],
  "protected_binds": [
    {"canonical": "Super+Q", "file": "~/.config/niri/config.kdl", "line": 312, "title": "Close window", "action": "close-window"}
  ],
  "other_app_binds": [
    ["com.discordapp.Discord", "ptt", "Ctrl+Alt+V"]
  ]
}
JSON

run_shot() {
  local envdir="$1" out="$2"
  shift 2
  env -u WAYLAND_DISPLAY \
    GDK_BACKEND=broadway \
    BROADWAY_DISPLAY="$DISP" \
    XDG_CONFIG_HOME="$envdir/config" \
    XDG_STATE_HOME="$envdir/state" \
    XDG_RUNTIME_DIR="$envdir/run" \
    BAR_ANCHOR_RUNTIME_DIR="$envdir/run" \
    BAR_ANCHOR_STYLE="$STYLE_CSS" \
    PALETTE_CSS="$envdir/state/lamproom/palette.css" \
    "$BIN" "$@" --shot "$out"
}

sed -e 's/"active_theme": "nord"/"active_theme": "paper"/' \
    -e 's/"color_scheme": 1/"color_scheme": 2/' \
    -e 's/0.5333, 0.7529, 0.8157/0.1373, 0.3569, 0.4314/' \
    "$WORK/portals-ok.json" >"$WORK/portals-paper.json"

ND="$(write_env nord-default nord default)"
NL="$(write_env nord-large nord large)"
PL="$(write_env paper-large paper large)"

DEPOT_PORTAL_FIXTURE="$WORK/portals-ok.json" run_shot "$ND" "$OUT_DIR/portals-nord-default.png" --tab portals
DEPOT_PORTAL_FIXTURE="$WORK/portals-ok.json" run_shot "$NL" "$OUT_DIR/portals-nord-large.png" --tab portals
DEPOT_PORTAL_FIXTURE="$WORK/portals-paper.json" run_shot "$PL" "$OUT_DIR/portals-paper-large.png" --tab portals
DEPOT_PORTAL_FIXTURE="$WORK/portals-ugly.json" run_shot "$NL" "$OUT_DIR/portals-ugly-nord-large.png" --tab portals
run_shot "$ND" "$OUT_DIR/suite-nord-default.png" --tab suite

run_shot "$NL" "$OUT_DIR/dlg-appchooser-nord-large.png" --portal-dialog app-chooser --fixture "$WORK/appchooser.json"
run_shot "$PL" "$OUT_DIR/dlg-appchooser-paper-large.png" --portal-dialog app-chooser --fixture "$WORK/appchooser.json"
run_shot "$NL" "$OUT_DIR/dlg-access-nord-large.png" --portal-dialog access --fixture "$WORK/access.json"
run_shot "$NL" "$OUT_DIR/dlg-shortcuts-nord-large.png" --portal-dialog global-shortcuts --fixture "$WORK/shortcuts.json"
run_shot "$PL" "$OUT_DIR/dlg-shortcuts-paper-large.png" --portal-dialog global-shortcuts --fixture "$WORK/shortcuts.json"

ls -lh "$OUT_DIR"/*.png

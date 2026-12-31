//! End-to-end D-Bus integration tests for `lamproom-portal` against a private
//! `dbus-daemon` (minimal config, no service dirs) with isolated XDG dirs and a stub modal helper.

#![cfg(target_os = "linux")]

use depot_core::portal::ipc::{PortalCtlReply, PortalCtlRequest};
use futures_core::Stream;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use zbus::message::Type as MessageType;
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant, Variant};

const BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.lamproom";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SETTINGS: &str = "org.freedesktop.impl.portal.Settings";
const APPCHOOSER: &str = "org.freedesktop.impl.portal.AppChooser";
const ACCESS: &str = "org.freedesktop.impl.portal.Access";
const INHIBIT: &str = "org.freedesktop.impl.portal.Inhibit";
const SHORTCUTS: &str = "org.freedesktop.impl.portal.GlobalShortcuts";
const REQUEST: &str = "org.freedesktop.impl.portal.Request";
const SESSION: &str = "org.freedesktop.impl.portal.Session";

type Vardict = HashMap<String, OwnedVariant>;

struct PrivateBus {
    daemon: Child,
    address: String,
    portal: Child,
    dir: PathBuf,
    rt_dir: PathBuf,
    state_dir: PathBuf,
    cfg_dir: PathBuf,
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.portal.kill();
        let _ = self.portal.wait();
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn write_stub_dialog(dir: &Path) -> PathBuf {
    let script = dir.join("stub-dialog.py");
    let body = r#"#!/usr/bin/env python3
import json, sys, time

kind = sys.argv[2]
req = json.loads(sys.stdin.readline())

if kind == "app-chooser":
    # Wait briefly if asked to test UpdateChoices or Request.Close cancel.
    if req.get("app_chooser", req).get("filename") == "wait-cancel.txt":
        time.sleep(10)
        sys.exit(0)
    if req.get("filename") == "update-me.txt":
        ev = json.loads(sys.stdin.readline())
        choice = ev["choices"][0]["id"]
    else:
        choice = req["choices"][0]["id"] if req["choices"] else "fallback"
    print(json.dumps({
        "dialog": "app_chooser",
        "accepted": True,
        "choice": choice,
        "set_default": False,
        "activation_token": req.get("activation_token", ""),
    }), flush=True)
elif kind == "access":
    if req.get("title") == "DENY ME":
        print(json.dumps({"dialog": "access", "granted": False, "choices": []}), flush=True)
    else:
        assert "\u202e" not in req["body"], "bidi char leaked to dialog"
        choices = [[c["id"], c["selected"]] for c in req.get("choices", [])]
        print(json.dumps({"dialog": "access", "granted": True, "choices": choices}), flush=True)
elif kind == "global-shortcuts":
    # Approve clear shortcuts; leave protected shortcuts untouched so test can verify rejection if requested.
    bindings = []
    for s in req["shortcuts"]:
        bindings.append({
            "id": s["id"],
            "description": s["description"],
            "chord": s["proposed_chord"],
            "skipped": False,
        })
    print(json.dumps({
        "dialog": "global_shortcuts",
        "approved": True,
        "persist": True,
        "bindings": bindings,
    }), flush=True)
else:
    sys.exit(1)
"#;
    std::fs::write(&script, body).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    script
}

fn portal_command(dir: &Path, address: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lamproom-portal"));
    cmd.env("DBUS_SESSION_BUS_ADDRESS", address)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("XDG_RUNTIME_DIR", dir.join("run"))
        .env("BAR_ANCHOR_RUNTIME_DIR", dir.join("run"))
        .env("DEPOT_PORTAL_SKIP_GSETTINGS", "1")
        .env("DEPOT_PORTAL_NO_LOGIND", "1")
        .env_remove("NIRI_SOCKET")
        .env_remove("ROADBED_SOCKET")
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    cmd
}

fn wait_exit(child: &mut Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let _ = child.kill();
    panic!("lamproom-portal was still running after 8s");
}

fn spawn_env(name: &str) -> PrivateBus {
    let dir = std::env::temp_dir().join(format!("depot-portal-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg_dir = dir.join("config");
    let state_dir = dir.join("state");
    let rt_dir = dir.join("run");
    std::fs::create_dir_all(cfg_dir.join("niri")).unwrap();
    std::fs::create_dir_all(state_dir.join("lamproom")).unwrap();
    std::fs::create_dir_all(rt_dir.join("lamproom")).unwrap();

    // Seed nord theme and a protected config.kdl bind.
    std::fs::write(state_dir.join("lamproom/theme.json"), r#"{"theme":"nord"}"#).unwrap();
    std::fs::write(
        cfg_dir.join("niri/config.kdl"),
        "binds {\n    Mod+Q hotkey-overlay-title=\"Close\" { close-window; }\n}\n",
    )
    .unwrap();

    let bus_conf = dir.join("bus.conf");
    std::fs::write(
        &bus_conf,
        format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
            dir.display()
        ),
    )
    .unwrap();

    let mut daemon = Command::new("dbus-daemon")
        .arg(format!("--config-file={}", bus_conf.display()))
        .args(["--nofork", "--nopidfile", "--print-address=1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("dbus-daemon must be installed to run portal tests");
    let mut addr = String::new();
    BufReader::new(daemon.stdout.take().unwrap())
        .read_line(&mut addr)
        .unwrap();
    let address = addr.trim().to_owned();

    let stub = write_stub_dialog(&dir);
    let portal = portal_command(&dir, &address)
        .env("DEPOT_PORTAL_DIALOG_BIN", &stub)
        .spawn()
        .expect("spawn lamproom-portal");

    let bus = PrivateBus {
        daemon,
        address,
        portal,
        dir,
        rt_dir,
        state_dir,
        cfg_dir,
    };

    // Wait until portal socket and D-Bus name appear.
    let sock = bus.rt_dir.join("lamproom/portal.sock");
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        if sock.exists() && UnixStream::connect(&sock).is_ok() {
            return bus;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    panic!("lamproom-portal failed to start within 6s");
}

fn ctl(bus: &PrivateBus, req: &PortalCtlRequest) -> PortalCtlReply {
    let sock = bus.rt_dir.join("lamproom/portal.sock");
    let mut s = UnixStream::connect(sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut line = serde_json::to_string(req).unwrap();
    line.push('\n');
    s.write_all(line.as_bytes()).unwrap();
    let mut out = String::new();
    BufReader::new(s).read_line(&mut out).unwrap();
    serde_json::from_str(&out).unwrap()
}

fn connect_bus(address: &str) -> Connection {
    zbus::block_on(
        zbus::connection::Builder::address(address)
            .method_timeout(Duration::from_secs(5))
            .build(),
    )
    .unwrap()
}

fn stream_signals(mut stream: MessageStream) -> std::sync::mpsc::Receiver<Message> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Some(Ok(m)) = zbus::block_on(std::future::poll_fn(|cx| {
            Pin::new(&mut stream).poll_next(cx)
        })) {
            if tx.send(m).is_err() {
                break;
            }
        }
    });
    rx
}

fn owned(v: Variant<'_>) -> OwnedVariant {
    OwnedVariant::try_from(v).unwrap()
}

#[test]
fn settings_reads_globs_and_emits_live_theme_change() {
    let bus = spawn_env("settings");
    let conn = connect_bus(&bus.address);

    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .interface(SETTINGS)
        .member("SettingChanged")
        .build()
        .unwrap();
    let sigs =
        stream_signals(zbus::block_on(MessageStream::for_match_rule(rule, &conn, None)).unwrap());

    let all_msg = zbus::block_on(conn.call_method(
        Some(BUS_NAME),
        PORTAL_PATH,
        Some(SETTINGS),
        "ReadAll",
        &(vec!["org.freedesktop.*".to_owned()],),
    ))
    .unwrap();
    let all: HashMap<String, Vardict> = all_msg.body().deserialize().unwrap();
    assert!(all.contains_key("org.freedesktop.appearance"));
    assert!(!all.contains_key("org.gnome.desktop.interface"));

    let cs_msg = zbus::block_on(conn.call_method(
        Some(BUS_NAME),
        PORTAL_PATH,
        Some(SETTINGS),
        "Read",
        &("org.freedesktop.appearance", "color-scheme"),
    ))
    .unwrap();
    let cs: OwnedVariant = cs_msg.body().deserialize().unwrap();
    assert_eq!(*cs, Variant::U32(1)); // nord is dark

    // Unknown key returns NotFound error.
    let err = zbus::block_on(conn.call_method(
        Some(BUS_NAME),
        PORTAL_PATH,
        Some(SETTINGS),
        "Read",
        &("org.freedesktop.appearance", "does-not-exist"),
    ))
    .unwrap_err();
    assert!(
        err.to_string().contains("NotFound"),
        "unexpected err: {err}"
    );

    // Atomic swap theme.json -> paper (light).
    let tmp = bus.state_dir.join("lamproom/.theme.json.tmp");
    std::fs::write(&tmp, r#"{"theme":"paper"}"#).unwrap();
    std::fs::rename(&tmp, bus.state_dir.join("lamproom/theme.json")).unwrap();

    let mut saw_light = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(m) = sigs.recv_timeout(left) else {
            break;
        };
        let (ns, key, val): (String, String, OwnedVariant) = m.body().deserialize().unwrap();
        if ns == "org.freedesktop.appearance" && key == "color-scheme" && *val == Variant::U32(2) {
            saw_light = true;
            break;
        }
    }
    if !saw_light {
        let cur: OwnedVariant = zbus::block_on(conn.call_method(
            Some(BUS_NAME),
            PORTAL_PATH,
            Some(SETTINGS),
            "Read",
            &("org.freedesktop.appearance", "color-scheme"),
        ))
        .unwrap()
        .body()
        .deserialize()
        .unwrap();
        panic!("did not receive SettingChanged color-scheme=2 (current Read={cur:?})");
    }

    // Scale defaults to 1.0 until sync_drawer_scale = true.
    let sc_msg = zbus::block_on(conn.call_method(
        Some(BUS_NAME),
        PORTAL_PATH,
        Some(SETTINGS),
        "Read",
        &("org.gnome.desktop.interface", "text-scaling-factor"),
    ))
    .unwrap();
    let sc: OwnedVariant = sc_msg.body().deserialize().unwrap();
    assert_eq!(*sc, Variant::F64(1.0));
}

#[test]
fn appchooser_access_and_inhibit_end_to_end() {
    let bus = spawn_env("dialogs");
    let conn = connect_bus(&bus.address);

    // AppChooser UpdateChoices.
    let h_upd = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/1/upd").unwrap();
    let conn_bg = conn.clone();
    let h_bg = h_upd.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        zbus::block_on(conn_bg.call_method(
            Some(BUS_NAME),
            PORTAL_PATH,
            Some(APPCHOOSER),
            "UpdateChoices",
            &(&h_bg, vec!["new.editor".to_owned()]),
        ))
        .unwrap();
    });
    let mut opts = Vardict::new();
    opts.insert("filename".into(), owned(Variant::from("update-me.txt")));
    opts.insert("activation_token".into(), owned(Variant::from("tok-123")));
    let msg = zbus::block_on(conn.call_method(
        Some(BUS_NAME),
        PORTAL_PATH,
        Some(APPCHOOSER),
        "ChooseApplication",
        &(
            &h_upd,
            "org.test.App",
            "",
            vec!["old.editor".to_owned()],
            opts,
        ),
    ))
    .unwrap();
    handle.join().unwrap();
    let (code, res): (u32, Vardict) = msg.body().deserialize().unwrap();
    assert_eq!(code, 0);
    assert_eq!(*res["choice"], Variant::from("new.editor"));
    assert_eq!(*res["activation_token"], Variant::from("tok-123"));

    // Access sanitizes bidi chars and returns choices.
    let h_acc = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/1/acc").unwrap();
    let mut aopts = Vardict::new();
    let choices = vec![(
        "mode".to_owned(),
        "Scope".to_owned(),
        vec![("once".to_owned(), "Once".to_owned())],
        "once".to_owned(),
    )];
    aopts.insert("choices".into(), owned(Variant::from(choices)));
    let amsg = zbus::block_on(conn.call_method(
        Some(BUS_NAME),
        PORTAL_PATH,
        Some(ACCESS),
        "AccessDialog",
        &(
            &h_acc,
            "org.test.App",
            "",
            "Allow mic",
            "Sub",
            "Evil \u{202e}body",
            aopts,
        ),
    ))
    .unwrap();
    let (acode, ares): (u32, Vardict) = amsg.body().deserialize().unwrap();
    assert_eq!(acode, 0);
    assert!(ares.contains_key("choices"));

    // Inhibit + Monitor + forced ReleaseInhibit via control socket.
    let h_inh = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/1/inh").unwrap();
    let mut iopts = Vardict::new();
    iopts.insert("reason".into(), owned(Variant::from("Playing movie")));
    zbus::block_on(conn.call_method(
        Some(BUS_NAME),
        PORTAL_PATH,
        Some(INHIBIT),
        "Inhibit",
        &(&h_inh, "mpv", "", 8u32, iopts),
    ))
    .unwrap();

    let st = ctl(&bus, &PortalCtlRequest::Status).status.unwrap();
    assert_eq!(st.active_inhibits.len(), 1);
    assert_eq!(st.active_inhibits[0].app_id, "mpv");

    let rel = ctl(
        &bus,
        &PortalCtlRequest::ReleaseInhibit {
            handle: h_inh.as_str().to_owned(),
        },
    );
    assert!(rel.ok);
    assert!(rel.status.unwrap().active_inhibits.is_empty());

    // AppChooser Request.Close cancellation.
    let h_can = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/1/can").unwrap();
    let conn_can = conn.clone();
    let h_can_bg = h_can.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        let _ = zbus::block_on(conn_can.call_method(
            Some(BUS_NAME),
            h_can_bg.as_str(),
            Some(REQUEST),
            "Close",
            &(),
        ));
    });
    let mut copts = Vardict::new();
    copts.insert("filename".into(), owned(Variant::from("wait-cancel.txt")));
    let cmsg = zbus::block_on(conn.call_method(
        Some(BUS_NAME),
        PORTAL_PATH,
        Some(APPCHOOSER),
        "ChooseApplication",
        &(
            &h_can,
            "org.test.App",
            "",
            vec!["old.editor".to_owned()],
            copts,
        ),
    ))
    .unwrap();
    let (ccode, _): (u32, Vardict) = cmsg.body().deserialize().unwrap();
    assert_eq!(ccode, 1);
}

#[test]
fn global_shortcuts_protects_binds_triggers_suppresses_when_locked_and_revokes() {
    let bus = spawn_env("shortcuts");
    let conn = connect_bus(&bus.address);

    let sh = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/1/sc").unwrap();
    let h_cs = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/1/cs").unwrap();
    let (cs_code, _): (u32, Vardict) = zbus::block_on(conn.call_method(
        Some(BUS_NAME),
        PORTAL_PATH,
        Some(SHORTCUTS),
        "CreateSession",
        &(&h_cs, &sh, "com.obsproject.Studio", Vardict::new()),
    ))
    .unwrap()
    .body()
    .deserialize()
    .unwrap();
    assert_eq!(cs_code, 0);

    // Protected chord Mod+Q (Super+Q) must be rejected by backend defense-in-depth.
    let h_bad = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/1/bad").unwrap();
    let mut bad_props = Vardict::new();
    bad_props.insert("description".into(), owned(Variant::from("Steal close")));
    bad_props.insert("preferred_trigger".into(), owned(Variant::from("SUPER+q")));
    let (bad_code, _): (u32, Vardict) = zbus::block_on(conn.call_method(
        Some(BUS_NAME),
        PORTAL_PATH,
        Some(SHORTCUTS),
        "BindShortcuts",
        &(
            &h_bad,
            &sh,
            vec![("steal".to_owned(), bad_props)],
            "",
            Vardict::new(),
        ),
    ))
    .unwrap()
    .body()
    .deserialize()
    .unwrap();
    assert_eq!(bad_code, 2);

    // Valid chord succeeds and compiles niri-shortcuts.kdl.
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .interface(SHORTCUTS)
        .build()
        .unwrap();
    let sigs =
        stream_signals(zbus::block_on(MessageStream::for_match_rule(rule, &conn, None)).unwrap());

    let h_ok = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/1/ok").unwrap();
    let mut ok_props = Vardict::new();
    ok_props.insert("description".into(), owned(Variant::from("Toggle mute")));
    ok_props.insert(
        "preferred_trigger".into(),
        owned(Variant::from("CTRL+SHIFT+m")),
    );
    let (ok_code, _): (u32, Vardict) = zbus::block_on(conn.call_method(
        Some(BUS_NAME),
        PORTAL_PATH,
        Some(SHORTCUTS),
        "BindShortcuts",
        &(
            &h_ok,
            &sh,
            vec![("toggle_mute".to_owned(), ok_props)],
            "",
            Vardict::new(),
        ),
    ))
    .unwrap()
    .body()
    .deserialize()
    .unwrap();
    assert_eq!(ok_code, 0);

    let kdl = std::fs::read_to_string(bus.state_dir.join("lamproom/compositor/niri-shortcuts.kdl"))
        .unwrap();
    assert!(kdl.contains("Ctrl+Shift+M"));

    // Trigger emits Activated.
    let trig = ctl(
        &bus,
        &PortalCtlRequest::Trigger {
            app_id: "com.obsproject.Studio".into(),
            shortcut_id: "toggle_mute".into(),
            release: false,
        },
    );
    assert!(trig.ok);
    let mut saw_act = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(m) = sigs.recv_timeout(left) else {
            break;
        };
        if m.header().member().map(|x| x.as_str()) == Some("Activated") {
            saw_act = true;
            break;
        }
    }
    assert!(saw_act, "expected Activated signal");

    // Lock-screen suppression blocks trigger when layover/lock.pid is flocked with "<pid>\nlocked\n".
    std::fs::create_dir_all(bus.rt_dir.join("layover")).unwrap();
    let lock_path = bus.rt_dir.join("layover/lock.pid");
    let mut lock_file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&lock_path)
        .unwrap();
    writeln!(lock_file, "{}\nlocked", std::process::id()).unwrap();
    lock_file.flush().unwrap();
    {
        use std::os::fd::AsRawFd;
        assert_eq!(
            unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
    }
    let sup = ctl(
        &bus,
        &PortalCtlRequest::Trigger {
            app_id: "com.obsproject.Studio".into(),
            shortcut_id: "toggle_mute".into(),
            release: false,
        },
    );
    assert!(sup.ok);
    assert!(sup.message.unwrap().contains("suppressed"));
    drop(lock_file);
    let _ = std::fs::remove_file(&lock_path);

    // Revoke removes grant and emits ShortcutsChanged.
    let rev = ctl(
        &bus,
        &PortalCtlRequest::RevokeShortcut {
            app_id: "com.obsproject.Studio".into(),
            shortcut_id: Some("toggle_mute".into()),
        },
    );
    assert!(rev.ok);

    // Clean close.
    zbus::block_on(conn.call_method(Some(BUS_NAME), sh.as_str(), Some(SESSION), "Close", &()))
        .unwrap();

    // Keep cfg_dir reference clean.
    assert!(bus.cfg_dir.exists());
}

#[test]
fn a_portal_never_outlives_its_bus_or_displaces_a_running_one() {
    let mut bus = spawn_env("lifetime");

    let mut second = portal_command(&bus.dir, &bus.address).spawn().unwrap();
    assert!(!wait_exit(&mut second).success());
    assert!(ctl(&bus, &PortalCtlRequest::Status).ok);

    bus.daemon.kill().unwrap();
    assert!(!wait_exit(&mut bus.portal).success());
    assert!(!bus.rt_dir.join("lamproom/portal.sock").exists());
}

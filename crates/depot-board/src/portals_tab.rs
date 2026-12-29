//! Portals tab (`Tab::Portals`, 740px wide): live backend routing, `Settings`
//! portal sync controls, active `Inhibit` holds, `GlobalShortcuts` grants, and
//! `PermissionStore` entries with press-again destructive controls.

use crate::defaults_view::DefaultsView;
use crate::kit::{self, Emphasis, Mark, Tone};
use bar_anchor::config::Config;
use bar_anchor::palette;
use depot_core::portal::ipc::{PermissionEntry, PortalCtlRequest};
use depot_core::portal::{
    PortalConfig, PortalGrants, PortalStatus, PortalsConf, ShortcutGrant, ipc,
};
use depot_core::text::clean;
use depot_hw::niri;
use gtk::prelude::*;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

const ROUTE_INTERFACES: &[(&str, &str)] = &[
    ("Settings", "org.freedesktop.impl.portal.Settings"),
    ("AppChooser", "org.freedesktop.impl.portal.AppChooser"),
    ("Access", "org.freedesktop.impl.portal.Access"),
    ("Inhibit", "org.freedesktop.impl.portal.Inhibit"),
    (
        "GlobalShortcuts",
        "org.freedesktop.impl.portal.GlobalShortcuts",
    ),
    ("ScreenCast", "org.freedesktop.impl.portal.ScreenCast"),
    ("Screenshot", "org.freedesktop.impl.portal.Screenshot"),
    ("FileChooser", "org.freedesktop.impl.portal.FileChooser"),
    ("Secret", "org.freedesktop.impl.portal.Secret"),
    ("Print", "org.freedesktop.impl.portal.Print"),
];

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PortalTabFixture {
    pub daemon_running: bool,
    #[serde(default)]
    pub portals_conf: String,
    pub status: PortalStatus,
    #[serde(default)]
    pub grants: PortalGrants,
    #[serde(default)]
    pub permissions: Vec<PermissionEntry>,
    #[serde(default)]
    pub config: PortalConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalsSubView {
    Portals,
    Defaults,
}

impl PortalsSubView {
    fn as_str(self) -> &'static str {
        match self {
            PortalsSubView::Portals => "portals",
            PortalsSubView::Defaults => "defaults",
        }
    }
}

pub struct PortalsTab {
    pub root: gtk::Box,
    body: gtk::Box,
    sub_stack: gtk::Stack,
    sub_portals_btn: gtk::Button,
    sub_defaults_btn: gtk::Button,
    sub_portals_dot: gtk::Label,
    sub_defaults_dot: gtk::Label,
    active_sub: Cell<PortalsSubView>,
    defaults_view: Rc<DefaultsView>,
    window: RefCell<Option<gtk::Window>>,
    shot: bool,
    fixture: Option<PortalTabFixture>,
    permissions: RefCell<Vec<PermissionEntry>>,
    perm_loading: Rc<Cell<bool>>,
    status_note: RefCell<Option<String>>,
    on_change: Rc<dyn Fn()>,
    on_open_theme: Rc<dyn Fn()>,
    on_open_suite: Rc<dyn Fn()>,
    has_alert: Cell<bool>,
}

impl PortalsTab {
    pub fn new(
        shot: bool,
        on_change: impl Fn() + 'static,
        on_open_theme: impl Fn() + 'static,
        on_open_suite: impl Fn() + 'static,
    ) -> Rc<Self> {
        let fixture = if shot {
            std::env::var_os("DEPOT_PORTAL_FIXTURE")
                .and_then(|p| std::fs::read_to_string(p).ok())
                .and_then(|raw| serde_json::from_str::<PortalTabFixture>(&raw).ok())
        } else {
            None
        };

        let on_change_rc: Rc<dyn Fn()> = Rc::new(on_change);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 9);
        body.set_margin_end(2);
        let (overlay, _scroll) = kit::scroll_body(&body, 616);

        let sub_bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        sub_bar.add_css_class("subview-bar");
        sub_bar.set_halign(gtk::Align::Start);

        let make_sub_btn = |label: &str| {
            let btn = gtk::Button::new();
            btn.add_css_class("subview-btn");
            btn.set_focus_on_click(false);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            let lbl = gtk::Label::new(Some(label));
            lbl.add_css_class("subview-lbl");
            let dot = gtk::Label::new(Some("!"));
            dot.add_css_class("subview-alert");
            dot.set_visible(false);
            row.append(&lbl);
            row.append(&dot);
            btn.set_child(Some(&row));
            (btn, dot)
        };
        let (sub_portals_btn, sub_portals_dot) = make_sub_btn("Portals");
        let (sub_defaults_btn, sub_defaults_dot) = make_sub_btn("Default Apps");
        sub_bar.append(&sub_portals_btn);
        sub_bar.append(&sub_defaults_btn);

        let sub_stack = gtk::Stack::new();
        sub_stack.set_transition_type(gtk::StackTransitionType::None);
        sub_stack.set_vhomogeneous(false);
        sub_stack.set_hhomogeneous(false);
        sub_stack.add_named(&overlay, Some(PortalsSubView::Portals.as_str()));

        let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
        root.append(&sub_bar);
        root.append(&sub_stack);

        let initial_perms = fixture
            .as_ref()
            .map(|f| f.permissions.clone())
            .unwrap_or_default();

        let weak_self: Rc<RefCell<Option<std::rc::Weak<PortalsTab>>>> = Rc::new(RefCell::new(None));
        let ws_def = weak_self.clone();
        let on_change_def = on_change_rc.clone();
        let defaults_view = DefaultsView::new(shot, move || {
            if let Some(t) = ws_def.borrow().as_ref().and_then(|w| w.upgrade()) {
                t.sync_subview_ui();
            }
            on_change_def();
        });
        sub_stack.add_named(&defaults_view.root, Some(PortalsSubView::Defaults.as_str()));

        let this = Rc::new(Self {
            root,
            body,
            sub_stack,
            sub_portals_btn: sub_portals_btn.clone(),
            sub_defaults_btn: sub_defaults_btn.clone(),
            sub_portals_dot,
            sub_defaults_dot,
            active_sub: Cell::new(PortalsSubView::Portals),
            defaults_view,
            window: RefCell::new(None),
            shot,
            fixture,
            permissions: RefCell::new(initial_perms),
            perm_loading: Rc::new(Cell::new(false)),
            status_note: RefCell::new(None),
            on_change: on_change_rc,
            on_open_theme: Rc::new(on_open_theme),
            on_open_suite: Rc::new(on_open_suite),
            has_alert: Cell::new(false),
        });
        *weak_self.borrow_mut() = Some(Rc::downgrade(&this));

        let w1 = Rc::downgrade(&this);
        sub_portals_btn.connect_clicked(move |_| {
            if let Some(t) = w1.upgrade() {
                t.set_subview(PortalsSubView::Portals);
            }
        });
        let w2 = Rc::downgrade(&this);
        sub_defaults_btn.connect_clicked(move |_| {
            if let Some(t) = w2.upgrade() {
                t.set_subview(PortalsSubView::Defaults);
            }
        });

        this.rebuild();
        this.sync_subview_ui();
        this
    }

    pub fn bind_window(&self, win: &gtk::Window) {
        *self.window.borrow_mut() = Some(win.clone());
        self.defaults_view.bind_window(win);
    }

    pub fn active_subview(&self) -> PortalsSubView {
        self.active_sub.get()
    }

    pub fn set_subview(self: &Rc<Self>, sub: PortalsSubView) {
        self.active_sub.set(sub);
        self.sub_stack.set_visible_child_name(sub.as_str());
        if sub == PortalsSubView::Defaults {
            self.defaults_view.refresh();
        }
        self.sync_subview_ui();
    }

    fn sync_subview_ui(&self) {
        let cur = self.active_sub.get();
        if cur == PortalsSubView::Portals {
            self.sub_portals_btn.add_css_class("active");
            self.sub_defaults_btn.remove_css_class("active");
        } else {
            self.sub_portals_btn.remove_css_class("active");
            self.sub_defaults_btn.add_css_class("active");
        }
        self.sub_portals_dot.set_visible(self.has_alert.get());
        self.sub_defaults_dot
            .set_visible(self.defaults_view.has_alert());
    }

    pub fn has_alert(&self) -> bool {
        self.has_alert.get() || self.defaults_view.has_alert()
    }

    pub fn refresh(self: &Rc<Self>) {
        if self.fixture.is_none() && !self.shot {
            self.fetch_permissions_async();
        }
        self.rebuild();
        self.defaults_view.refresh();
        self.sync_subview_ui();
    }

    fn spawn_ctl_and_refresh(
        self: &Rc<Self>,
        refresh_perms: bool,
        work: impl FnOnce() -> Option<String> + Send + 'static,
    ) {
        let (tx, rx) = async_channel::bounded::<Option<String>>(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(work());
        });
        let w = Rc::downgrade(self);
        gtk::glib::spawn_future_local(async move {
            let Ok(note) = rx.recv().await else {
                return;
            };
            let Some(t) = w.upgrade() else {
                return;
            };
            if let Some(msg) = note {
                *t.status_note.borrow_mut() = Some(msg);
            }
            if refresh_perms {
                t.refresh();
            } else {
                t.rebuild();
            }
            (t.on_change)();
        });
    }

    fn fetch_permissions_async(self: &Rc<Self>) {
        if self.perm_loading.get() {
            return;
        }
        self.perm_loading.set(true);
        let (tx, rx) = async_channel::bounded::<Vec<PermissionEntry>>(1);
        std::thread::spawn(move || {
            let entries = ipc::ctl_request(&PortalCtlRequest::ListPermissions)
                .map(|r| r.permissions)
                .unwrap_or_default();
            let _ = tx.send_blocking(entries);
        });
        let w = Rc::downgrade(self);
        gtk::glib::spawn_future_local(async move {
            let Ok(entries) = rx.recv().await else {
                return;
            };
            let Some(t) = w.upgrade() else {
                return;
            };
            t.perm_loading.set(false);
            if *t.permissions.borrow() != entries {
                *t.permissions.borrow_mut() = entries;
                t.rebuild();
            }
        });
    }

    fn current_data(&self) -> (bool, PortalsConf, PortalStatus, PortalGrants, PortalConfig) {
        if let Some(f) = &self.fixture {
            let conf = depot_core::portal::parse_portals_conf(&f.portals_conf);
            return (
                f.daemon_running,
                conf,
                f.status.clone(),
                f.grants.clone(),
                f.config.clone(),
            );
        }
        let status = PortalStatus::load();
        let running =
            status.pid > 0 && std::path::PathBuf::from(format!("/proc/{}", status.pid)).exists();
        let conf = PortalsConf::load().unwrap_or_default();
        let grants = PortalGrants::load();
        let cfg = PortalConfig::load();
        (running, conf, status, grants, cfg)
    }

    pub fn rebuild(self: &Rc<Self>) {
        let win = self.window.borrow().clone();
        kit::clear_focus_and_children(win.as_ref(), &self.body);

        let (running, conf, status, grants, cfg) = self.current_data();
        let settings_route = conf.effective_backend("Settings");
        let settings_is_lamproom = settings_route.first().map(String::as_str) == Some("lamproom");

        let mut alert_msgs: Vec<(Tone, String, String)> = Vec::new();
        if !running {
            alert_msgs.push((
                Tone::Stop,
                "lamproom-portal is not running".into(),
                "Start it with: systemctl --user enable --now lamproom-portal.service".into(),
            ));
        }
        if !settings_is_lamproom {
            let got = if settings_route.is_empty() {
                "none".into()
            } else {
                settings_route.join(";")
            };
            alert_msgs.push((
                Tone::Caution,
                format!("Settings portal routed to {got} (expected lamproom)"),
                "Set org.freedesktop.impl.portal.Settings=lamproom in ~/.config/xdg-desktop-portal/niri-portals.conf".into(),
            ));
        }
        if !status.shortcuts_kdl_valid
            && let Some(err) = status.shortcuts_error.as_deref()
        {
            alert_msgs.push((
                Tone::Stop,
                "niri-shortcuts.kdl validation failed".into(),
                clean(err, 220),
            ));
        }
        if (!grants.shortcuts.is_empty() || !status.active_shortcut_sessions.is_empty())
            && !status.shortcuts_include_present
        {
            alert_msgs.push((
                Tone::Caution,
                "GlobalShortcuts include missing in config.kdl".into(),
                niri::shortcuts_include_line(),
            ));
        }

        self.has_alert.set(!alert_msgs.is_empty());
        self.sub_portals_dot.set_visible(!alert_msgs.is_empty());

        if !alert_msgs.is_empty() {
            let top_tone = if alert_msgs.iter().any(|(t, _, _)| *t == Tone::Stop) {
                Tone::Stop
            } else {
                Tone::Caution
            };
            let card = kit::card(Some(top_tone), Emphasis::Tint);
            let badge = kit::badge(&format!("{} issue(s)", alert_msgs.len()), top_tone);
            card.append(&kit::heading(
                "ATTENTION REQUIRED",
                Some(badge.upcast_ref()),
                Some(top_tone),
            ));
            for (tone, title, detail) in &alert_msgs {
                let mark = if *tone == Tone::Stop {
                    Mark::Fail
                } else {
                    Mark::Warn
                };
                card.append(&kit::mark_row_detail(
                    mark,
                    title,
                    "",
                    Some(*tone),
                    Some(detail),
                ));
            }
            if !status.shortcuts_include_present
                && (!grants.shortcuts.is_empty() || !status.active_shortcut_sessions.is_empty())
            {
                let inc = niri::shortcuts_include_line();
                let copy_btn = gtk::Button::with_label("Copy include");
                copy_btn.add_css_class("flat-chip");
                copy_btn.add_css_class("k-mini");
                copy_btn.set_focus_on_click(false);
                copy_btn.set_halign(gtk::Align::End);
                let w = Rc::downgrade(self);
                copy_btn.connect_clicked(move |b| {
                    b.clipboard().set_text(&inc);
                    if let Some(t) = w.upgrade() {
                        *t.status_note.borrow_mut() =
                            Some("Copied niri-shortcuts.kdl include line.".into());
                        t.rebuild();
                    }
                });
                card.append(&copy_btn);
            }
            self.body.append(&card);
        }

        // Top 2-column row: Routing | Live Settings Sync
        let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 9);
        top_row.set_homogeneous(true);
        top_row.append(&self.build_routing_card(running, &conf));
        top_row.append(&self.build_settings_card(running, &status, &cfg));
        self.body.append(&top_row);

        // Bottom full-width card: Active Inhibits, GlobalShortcuts, PermissionStore
        self.body
            .append(&self.build_grants_card(running, &status, &grants));

        if let Some(note) = self.status_note.borrow().as_deref() {
            let nl = kit::wrapped(note, &["k-detail", "dim"]);
            self.body.append(&nl);
        }
    }

    fn build_routing_card(&self, running: bool, conf: &PortalsConf) -> gtk::Box {
        let card = kit::card(None, Emphasis::Quiet);
        let status_badge = if running {
            kit::badge("daemon ok", Tone::Go)
        } else {
            kit::badge("offline", Tone::Stop)
        };
        card.append(&kit::heading(
            "PORTAL ROUTING",
            Some(status_badge.upcast_ref()),
            None,
        ));

        for (label_name, iface) in ROUTE_INTERFACES {
            let chain = conf.effective_backend(iface);
            let route_str = if chain.is_empty() {
                "unconfigured".into()
            } else {
                chain.join(" -> ")
            };
            let primary = chain.first().map(String::as_str).unwrap_or("");
            let (mark, tone) = match (*label_name, primary) {
                (
                    "Settings" | "AppChooser" | "Access" | "Inhibit" | "GlobalShortcuts",
                    "lamproom",
                ) => {
                    if running {
                        (Mark::Ok, Tone::Go)
                    } else {
                        (Mark::Fail, Tone::Stop)
                    }
                }
                ("ScreenCast" | "Screenshot", "lineside") => (Mark::Ok, Tone::Frost),
                ("Secret", "gnome-keyring") => (Mark::Ok, Tone::Go),
                ("FileChooser", "freight") => (Mark::Ok, Tone::Frost),
                ("Print", "gtk") => (Mark::Note, Tone::Idle),
                (_, "gtk") => (Mark::Warn, Tone::Caution),
                _ => (Mark::Note, Tone::Idle),
            };
            card.append(&kit::mark_row(mark, label_name, &route_str, Some(tone)));
        }
        card
    }

    fn build_settings_card(
        self: &Rc<Self>,
        running: bool,
        status: &PortalStatus,
        cfg: &PortalConfig,
    ) -> gtk::Box {
        let active_theme = if !status.active_theme.is_empty() {
            status.active_theme.clone()
        } else {
            palette::active_theme().as_str().to_owned()
        };
        let scheme_str = match status.color_scheme {
            2 => "prefer-light (2)".into(),
            _ => "prefer-dark (1)".into(),
        };
        let pal = palette::Palette::for_theme(palette::active_theme());
        let accent = if status.accent_rgb != [0.0, 0.0, 0.0] {
            status.accent_rgb
        } else {
            [
                pal.accent.0 as f64 / 255.0,
                pal.accent.1 as f64 / 255.0,
                pal.accent.2 as f64 / 255.0,
            ]
        };
        let rgb_text = format!("({:.2}, {:.2}, {:.2})", accent[0], accent[1], accent[2]);
        let eff_scale = if cfg.sync_drawer_scale {
            Config::load().scale.factor()
        } else {
            cfg.clamped_desktop_scale()
        };

        let card = kit::card(None, Emphasis::Quiet);
        let sync_badge = if running {
            kit::badge("live", Tone::Go)
        } else {
            kit::badge("cached", Tone::Idle)
        };
        card.append(&kit::heading(
            "LIVE SETTINGS SYNC",
            Some(sync_badge.upcast_ref()),
            None,
        ));

        card.append(&kit::kv(&[
            ("Theme", active_theme, Some(Tone::Frost)),
            ("color-scheme", scheme_str, None),
            ("accent-color", rgb_text, Some(Tone::Frost)),
            ("text-scaling", format!("{eff_scale:.2}x"), None),
        ]));

        // Tiny Cairo color swatch showing exact exported accent RGB tuple.
        let swatch_row = gtk::Box::new(gtk::Orientation::Horizontal, 7);
        let swatch = gtk::DrawingArea::new();
        swatch.add_css_class("swatch-box");
        swatch.set_content_width(24);
        swatch.set_content_height(13);
        swatch.set_valign(gtk::Align::Center);
        swatch.set_draw_func(move |_, cr, w, h| {
            cr.set_source_rgb(accent[0], accent[1], accent[2]);
            cr.rectangle(0.0, 0.0, w as f64, h as f64);
            let _ = cr.fill();
        });
        let sw_lbl = kit::wrapped("Chrome, Electron, GTK4, Qt6 live", &["k-detail", "dim"]);
        sw_lbl.set_hexpand(true);
        swatch_row.append(&swatch);
        swatch_row.append(&sw_lbl);
        card.append(&swatch_row);

        // Confirmation-only switch: state updates only after async config save & reload.
        let w = Rc::downgrade(self);
        let cfg_clone = cfg.clone();
        let (sw_row, _sw, _upd) = kit::switch_row(
            "sync-drawer-scale",
            "Mirror drawer scale",
            Some("opt-in"),
            cfg.sync_drawer_scale,
            self.fixture.is_none(),
            move |want| {
                if let Some(t) = w.upgrade() {
                    let mut next = cfg_clone.clone();
                    next.sync_drawer_scale = want;
                    t.spawn_ctl_and_refresh(false, move || {
                        if next.save().is_ok() {
                            let _ = ipc::ctl_request(&PortalCtlRequest::ReloadSettings);
                            Some(format!("Updated sync_drawer_scale = {want}."))
                        } else {
                            Some("Failed to save portal config.".into())
                        }
                    });
                }
                false
            },
        );
        card.append(&sw_row);

        // Explicit desktop text-scaling presets when drawer scale mirroring is off.
        let scale_row = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        let sc_lbl = kit::label("Desktop text", &["k-kv-k"]);
        sc_lbl.set_hexpand(true);
        scale_row.append(&sc_lbl);
        for (txt, val) in [("1.0x", 1.0), ("1.1x", 1.1), ("1.25x", 1.25)] {
            let btn = gtk::Button::with_label(txt);
            btn.add_css_class("flat-chip");
            btn.add_css_class("k-mini");
            btn.set_focus_on_click(false);
            btn.set_sensitive(!cfg.sync_drawer_scale && self.fixture.is_none());
            if !cfg.sync_drawer_scale && (cfg.clamped_desktop_scale() - val).abs() < 0.01 {
                btn.add_css_class("k-active");
            }
            let w = Rc::downgrade(self);
            let cfg_c = cfg.clone();
            btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    let mut next = cfg_c.clone();
                    next.desktop_text_scale = val;
                    t.spawn_ctl_and_refresh(false, move || {
                        if next.save().is_ok() {
                            let _ = ipc::ctl_request(&PortalCtlRequest::ReloadSettings);
                            Some(format!("Set desktop text-scaling-factor to {val:.2}x."))
                        } else {
                            Some("Failed to save portal config.".into())
                        }
                    });
                }
            });
            scale_row.append(&btn);
        }
        card.append(&scale_row);

        let links = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let theme_btn = gtk::Button::with_label("Theme ->");
        theme_btn.add_css_class("xlink-btn");
        theme_btn.set_focus_on_click(false);
        let ot = self.on_open_theme.clone();
        theme_btn.connect_clicked(move |_| ot());

        let suite_btn = gtk::Button::with_label("Suite ->");
        suite_btn.add_css_class("xlink-btn");
        suite_btn.set_focus_on_click(false);
        let os = self.on_open_suite.clone();
        suite_btn.connect_clicked(move |_| os());
        links.append(&theme_btn);
        links.append(&suite_btn);
        card.append(&links);
        card
    }

    fn build_grants_card(
        self: &Rc<Self>,
        running: bool,
        status: &PortalStatus,
        grants: &PortalGrants,
    ) -> gtk::Box {
        let card = kit::card(None, Emphasis::Quiet);
        let summary = format!(
            "{} holds · {} shortcuts",
            status.active_inhibits.len(),
            status.shortcuts_count
        );
        let sum_badge = kit::badge(&summary, if !running { Tone::Idle } else { Tone::Frost });
        card.append(&kit::heading(
            "GRANTS & ACTIVE SESSIONS",
            Some(sum_badge.upcast_ref()),
            None,
        ));

        // 1. Active Inhibits
        card.append(&kit::section_kicker("ACTIVE INHIBITS"));
        if status.active_inhibits.is_empty() {
            card.append(&kit::label(
                "No active idle or sleep holds.",
                &["k-detail", "dim"],
            ));
        } else {
            for inh in &status.active_inhibits {
                let row = gtk::Box::new(gtk::Orientation::Vertical, 4);
                row.add_css_class("k-row");
                if inh.flags & 8 != 0 {
                    row.add_css_class("k-caution");
                }
                let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let title = kit::ellipsized(
                    &clean(&inh.app_id, 48),
                    &["k-row-title"],
                    gtk::pango::EllipsizeMode::End,
                );
                title.set_hexpand(true);
                top.append(&title);

                let mut flags = Vec::new();
                if inh.flags & 8 != 0 {
                    flags.push(kit::badge("IDLE", Tone::Caution).upcast());
                }
                if inh.flags & 4 != 0 {
                    flags.push(kit::badge("SUSPEND", Tone::Burn).upcast());
                }
                if inh.flags & 3 != 0 {
                    flags.push(kit::badge("LOGOUT", Tone::Stop).upcast());
                }
                top.append(&kit::badge_row(flags));

                let handle = inh.handle.clone();
                let w = Rc::downgrade(self);
                let rel_btn = kit::confirm_action_button("Release", "Confirm?", move || {
                    if let Some(t) = w.upgrade() {
                        let handle = handle.clone();
                        t.spawn_ctl_and_refresh(false, move || {
                            let _ = ipc::ctl_request(&PortalCtlRequest::ReleaseInhibit { handle });
                            Some("Released inhibit hold.".into())
                        });
                    }
                });
                rel_btn.set_sensitive(self.fixture.is_none());
                top.append(&rel_btn);
                row.append(&top);

                if !inh.reason.is_empty() {
                    row.append(&kit::wrapped(&clean(&inh.reason, 200), &["k-row-sub"]));
                }
                card.append(&row);
            }
        }

        // 2. Global Shortcuts
        let sc_head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let sc_kicker = kit::section_kicker("GLOBAL SHORTCUTS");
        sc_kicker.set_hexpand(true);
        sc_head.append(&sc_kicker);
        if status.suppressed_while_locked > 0 {
            sc_head.append(&kit::badge(
                &format!("{} blocked while locked", status.suppressed_while_locked),
                Tone::Frost,
            ));
        }
        card.append(&sc_head);

        let mut merged: BTreeMap<String, Vec<(ShortcutGrant, bool)>> = BTreeMap::new();
        for (app, list) in &grants.shortcuts {
            for g in list {
                let live = status
                    .active_shortcut_sessions
                    .iter()
                    .any(|s| s.app_id == *app && s.shortcuts.iter().any(|x| x.id == g.id));
                merged
                    .entry(app.clone())
                    .or_default()
                    .push((g.clone(), live));
            }
        }
        for sess in &status.active_shortcut_sessions {
            for sc in &sess.shortcuts {
                let entry = merged.entry(sess.app_id.clone()).or_default();
                if !entry.iter().any(|(g, _)| g.id == sc.id) {
                    entry.push((
                        ShortcutGrant {
                            id: sc.id.clone(),
                            description: sc.description.clone(),
                            chord: sc.chord.clone(),
                            preferred_trigger: String::new(),
                            persist: sc.persist,
                            granted_at_epoch_ms: 0,
                        },
                        true,
                    ));
                }
            }
        }

        if merged.is_empty() {
            card.append(&kit::label(
                "No global shortcut grants registered.",
                &["k-detail", "dim"],
            ));
        } else {
            for (app_id, items) in merged {
                for (g, live) in items {
                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 7);
                    row.add_css_class("k-row");
                    let info = gtk::Box::new(gtk::Orientation::Vertical, 2);
                    info.set_hexpand(true);
                    let t_line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                    t_line.append(&kit::ellipsized(
                        &clean(&app_id, 36),
                        &["k-row-title"],
                        gtk::pango::EllipsizeMode::End,
                    ));
                    t_line.append(&kit::badge(
                        if live { "live" } else { "saved" },
                        if live { Tone::Go } else { Tone::Idle },
                    ));
                    info.append(&t_line);
                    info.append(&kit::ellipsized(
                        &clean(&g.description, 100),
                        &["k-row-sub"],
                        gtk::pango::EllipsizeMode::End,
                    ));
                    row.append(&info);
                    row.append(&kit::chord_chip(&g.chord, Some(Tone::Frost)));

                    let aid = app_id.clone();
                    let sid = g.id.clone();
                    let w = Rc::downgrade(self);
                    let rev_btn = kit::confirm_action_button("Revoke", "Confirm?", move || {
                        if let Some(t) = w.upgrade() {
                            let aid = aid.clone();
                            let sid = sid.clone();
                            t.spawn_ctl_and_refresh(false, move || {
                                let _ = ipc::ctl_request(&PortalCtlRequest::RevokeShortcut {
                                    app_id: aid.clone(),
                                    shortcut_id: Some(sid.clone()),
                                });
                                Some(format!("Revoked {aid}:{sid}."))
                            });
                        }
                    });
                    rev_btn.set_sensitive(self.fixture.is_none());
                    row.append(&rev_btn);
                    card.append(&row);
                }
            }
        }

        // 3. PermissionStore grants
        card.append(&kit::section_kicker("PORTAL PERMISSIONS"));
        let perms = self.permissions.borrow();
        if perms.is_empty() {
            card.append(&kit::label(
                "No persisted PermissionStore entries.",
                &["k-detail", "dim"],
            ));
        } else {
            for p in perms.iter() {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 7);
                row.add_css_class("k-row");
                let text = format!("{} ({})", clean(&p.app_id, 40), clean(&p.id, 32));
                let l = kit::ellipsized(&text, &["k-mark-text"], gtk::pango::EllipsizeMode::Middle);
                l.set_hexpand(true);
                row.append(&l);
                row.append(&kit::badge(&clean(&p.table, 18), Tone::Idle));

                let (tbl, id, aid) = (p.table.clone(), p.id.clone(), p.app_id.clone());
                let w = Rc::downgrade(self);
                let rev = kit::confirm_action_button("Revoke", "Confirm?", move || {
                    if let Some(t) = w.upgrade() {
                        let (tbl, id, aid) = (tbl.clone(), id.clone(), aid.clone());
                        t.spawn_ctl_and_refresh(true, move || {
                            let _ = ipc::ctl_request(&PortalCtlRequest::RevokePermission {
                                table: tbl.clone(),
                                id: id.clone(),
                                app_id: aid.clone(),
                            });
                            Some(format!("Revoked {tbl}/{id} for {aid}."))
                        });
                    }
                });
                rev.set_sensitive(self.fixture.is_none());
                row.append(&rev);
                card.append(&row);
            }
        }
        card
    }
}

//! Suite tab: compact overview of compositor backend, profile, Polkit and
//! hotplug watch services, inline `lamproom doctor` runner, and include helper.

use bar_anchor::widgets::{Status, clear, label, set_status};
use depot_hw::detect_backend;
use depot_hw::model::HardwareConfig;
use gtk::prelude::*;
use serde::Deserialize;
use std::cell::{Cell, RefCell};
use std::process::Command;
use std::rc::Rc;

#[derive(Debug, Deserialize)]
struct DoctorJson {
    ok: bool,
    shared: Vec<CheckJson>,
    apps: Vec<AppJson>,
    total_ms: u64,
}

#[derive(Debug, Deserialize)]
struct CheckJson {
    name: String,
    level: String,
    detail: String,
}

#[derive(Debug, Deserialize)]
struct AppJson {
    id: String,
    level: String,
    summary: String,
}

pub struct SuiteTab {
    pub root: gtk::Box,
    compositor_val: gtk::Label,
    profile_val: gtk::Label,
    watch_val: gtk::Label,
    polkit_val: gtk::Label,
    portal_val: gtk::Label,
    conflicts_val: gtk::Label,
    doctor_btn: gtk::Button,
    doctor_meta: gtk::Label,
    doctor_list: gtk::Box,
    status_line: gtk::Label,
    running: Rc<Cell<bool>>,
    shooting: Cell<bool>,
    include_snippet: RefCell<String>,
}

impl SuiteTab {
    pub fn new(shot: bool) -> Rc<Self> {
        let overview = gtk::Box::new(gtk::Orientation::Vertical, 6);
        overview.add_css_class("tile");

        let head = label("SUITE OVERVIEW", &["section"]);
        head.set_halign(gtk::Align::Start);
        overview.append(&head);

        let (r_comp, compositor_val) = kv_row("Compositor", "detecting...");
        let (r_prof, profile_val) = kv_row("Display profile", "none");
        let (r_watch, watch_val) = kv_row("Hotplug watch", "off");
        let (r_polkit, polkit_val) = kv_row("Polkit agent", "off");
        let (r_portal, portal_val) = kv_row("Portal daemon", "off");
        let (r_conf, conflicts_val) = kv_row("Config conflicts", "0");
        overview.append(&r_comp);
        overview.append(&r_prof);
        overview.append(&r_watch);
        overview.append(&r_polkit);
        overview.append(&r_portal);
        overview.append(&r_conf);

        let doc_head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let doc_lbl = label("HEALTH CHECKS", &["section"]);
        doc_lbl.set_hexpand(true);
        doc_lbl.set_valign(gtk::Align::Center);
        let doctor_meta = label("", &["dim"]);
        doctor_meta.set_valign(gtk::Align::Center);
        let doctor_btn = gtk::Button::with_label("Run doctor");
        doctor_btn.add_css_class("btn-primary");
        doctor_btn.set_focus_on_click(false);
        doc_head.append(&doc_lbl);
        doc_head.append(&doctor_meta);
        doc_head.append(&doctor_btn);

        let doctor_list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_min_content_height(150);
        scroller.set_max_content_height(240);
        scroller.set_propagate_natural_height(true);
        scroller.add_css_class("doctor-scroll");
        scroller.set_child(Some(&doctor_list));

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let copy_inc_btn = gtk::Button::with_label("Copy includes");
        copy_inc_btn.add_css_class("btn-ghost");
        copy_inc_btn.set_focus_on_click(false);
        copy_inc_btn.set_hexpand(true);

        let open_cfg_btn = gtk::Button::with_label("Open hardware.toml");
        open_cfg_btn.add_css_class("btn-ghost");
        open_cfg_btn.set_focus_on_click(false);
        open_cfg_btn.set_hexpand(true);
        actions.append(&copy_inc_btn);
        actions.append(&open_cfg_btn);

        let status_line = label("", &["dim", "inline-note"]);
        status_line.set_visible(false);
        status_line.set_wrap(true);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 9);
        root.append(&overview);
        root.append(&doc_head);
        root.append(&scroller);
        root.append(&actions);
        root.append(&status_line);

        let this = Rc::new(Self {
            root,
            compositor_val,
            profile_val,
            watch_val,
            polkit_val,
            portal_val,
            conflicts_val,
            doctor_btn,
            doctor_meta,
            doctor_list,
            status_line,
            running: Rc::new(Cell::new(false)),
            shooting: Cell::new(shot),
            include_snippet: RefCell::new(String::new()),
        });

        let w = Rc::downgrade(&this);
        this.doctor_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.run_doctor();
            }
        });

        let w = Rc::downgrade(&this);
        copy_inc_btn.connect_clicked(move |btn| {
            if let Some(t) = w.upgrade() {
                let text = t.include_snippet.borrow().clone();
                if text.is_empty() {
                    t.flash("No compositor include snippet available.");
                    return;
                }
                btn.clipboard().set_text(&text);
                t.flash("Copied include lines to clipboard.");
            }
        });

        let w = Rc::downgrade(&this);
        open_cfg_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade()
                && let Some(path) = depot_hw::model::hardware_config_path()
            {
                let _ = Command::new("xdg-open").arg(&path).spawn();
                t.flash(&format!("Opened {}", path.display()));
            }
        });

        this.refresh();
        if shot {
            this.seed_placeholder_rows();
        }
        this
    }

    pub fn refresh(&self) {
        let cfg = HardwareConfig::load();
        self.profile_val.set_text(
            cfg.displays
                .active_profile
                .as_deref()
                .unwrap_or("unmatched"),
        );

        match detect_backend() {
            Ok(backend) => {
                self.compositor_val.set_text(&backend.version_label());
                *self.include_snippet.borrow_mut() = backend.include_snippet();
                let conflicts = backend.detect_conflicts();
                if conflicts.is_empty() {
                    self.conflicts_val.set_text("0 (clean)");
                    set_status(&self.conflicts_val, Status::Go);
                } else {
                    self.conflicts_val
                        .set_text(&format!("{} found", conflicts.len()));
                    set_status(&self.conflicts_val, Status::Caution);
                }
            }
            Err(_) => {
                self.compositor_val.set_text("none detected");
                self.conflicts_val.set_text("n/a");
                set_status(&self.conflicts_val, Status::Idle);
            }
        }

        let watch = unit_state("lamproom-display.service");
        self.watch_val.set_text(&watch);
        set_status(
            &self.watch_val,
            match watch.as_str() {
                "active" => Status::Go,
                "failed" => Status::Stop,
                _ => Status::Idle,
            },
        );

        let polkit = unit_state("lamproom-polkit.service");
        self.polkit_val.set_text(&polkit);
        set_status(
            &self.polkit_val,
            match polkit.as_str() {
                "active" => Status::Go,
                "failed" => Status::Stop,
                _ => Status::Idle,
            },
        );

        let portal = unit_state("lamproom-portal.service");
        self.portal_val.set_text(&portal);
        set_status(
            &self.portal_val,
            match portal.as_str() {
                "active" => Status::Go,
                "failed" => Status::Stop,
                _ => Status::Idle,
            },
        );
    }

    fn seed_placeholder_rows(&self) {
        clear(&self.doctor_list);
        self.doctor_meta.set_text("ready");
        self.append_doc_row(
            "info",
            "doctor",
            "Click Run doctor to probe suite and lamps",
        );
    }

    pub fn run_doctor(self: &Rc<Self>) {
        if self.shooting.get() || self.running.get() {
            return;
        }
        self.running.set(true);
        self.doctor_btn.set_sensitive(false);
        self.doctor_btn.set_label("Running...");
        self.doctor_meta.set_text("probing");

        let (tx, rx) = async_channel::bounded::<Result<DoctorJson, String>>(1);
        std::thread::spawn(move || {
            let exe = resolve_lamproom_exe();
            let res = Command::new(exe)
                .args(["doctor", "--fast", "--json"])
                .output()
                .map_err(|e| format!("failed to run lamproom doctor: {e}"))
                .and_then(|out| {
                    serde_json::from_slice::<DoctorJson>(&out.stdout).map_err(|e| {
                        let stderr = String::from_utf8_lossy(&out.stderr);
                        if stderr.trim().is_empty() {
                            format!("parse error: {e}")
                        } else {
                            stderr.trim().to_owned()
                        }
                    })
                });
            let _ = tx.send_blocking(res);
        });

        let w = Rc::downgrade(self);
        gtk::glib::spawn_future_local(async move {
            let res = rx.recv().await;
            let Some(t) = w.upgrade() else {
                return;
            };
            t.running.set(false);
            t.doctor_btn.set_sensitive(true);
            t.doctor_btn.set_label("Run doctor");
            match res {
                Ok(Ok(doc)) => t.render_doctor(&doc),
                Ok(Err(err)) => {
                    t.doctor_meta.set_text("error");
                    clear(&t.doctor_list);
                    t.append_doc_row("fail", "doctor", &err);
                }
                Err(_) => {
                    t.doctor_meta.set_text("cancelled");
                }
            }
        });
    }

    fn render_doctor(&self, doc: &DoctorJson) {
        clear(&self.doctor_list);
        self.doctor_meta.set_text(&format!(
            "{} · {} ms",
            if doc.ok { "all ok" } else { "issues" },
            doc.total_ms
        ));
        for c in &doc.shared {
            self.append_doc_row(&c.level, &c.name, &c.detail);
        }
        for a in &doc.apps {
            self.append_doc_row(&a.level, &a.id, &a.summary);
        }
    }

    fn append_doc_row(&self, level: &str, name: &str, detail: &str) {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.add_css_class("doctor-row");
        let badge = label(level, &["doc-badge"]);
        badge.set_width_chars(4);
        badge.set_xalign(0.5);
        set_status(
            &badge,
            match level {
                "ok" => Status::Go,
                "warn" => Status::Caution,
                "fail" => Status::Stop,
                _ => Status::Idle,
            },
        );
        let key = label(name, &["doc-key"]);
        key.set_width_chars(12);
        key.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let val = label(detail, &["doc-detail"]);
        val.set_hexpand(true);
        val.set_ellipsize(gtk::pango::EllipsizeMode::End);
        val.set_tooltip_text(Some(detail));
        row.append(&badge);
        row.append(&key);
        row.append(&val);
        self.doctor_list.append(&row);
    }

    fn flash(&self, msg: &str) {
        self.status_line.set_text(msg);
        self.status_line.set_visible(true);
    }
}

fn kv_row(key: &str, val: &str) -> (gtk::Box, gtk::Label) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.add_css_class("kv-row");
    let k = label(key, &["kv-key"]);
    k.set_hexpand(true);
    let v = label(val, &["kv-val"]);
    v.set_halign(gtk::Align::End);
    v.set_xalign(1.0);
    row.append(&k);
    row.append(&v);
    (row, v)
}

fn unit_state(unit: &str) -> String {
    Command::new("systemctl")
        .args(["--user", "is-active", unit])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "off".into())
}

fn resolve_lamproom_exe() -> std::path::PathBuf {
    if let Ok(cur) = std::env::current_exe()
        && let Some(parent) = cur.parent()
    {
        let sibling = parent.join("lamproom");
        if sibling.is_file() {
            return sibling;
        }
    }
    std::path::PathBuf::from("lamproom")
}

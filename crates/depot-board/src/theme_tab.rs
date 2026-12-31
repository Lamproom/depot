//! Theme tab: 2x4 self-previewing palette cards, relocated dark/light flip chip,
//! wallpaper sync toggle, and suite drawer UI scale / scrim controls.

use crate::prefs::ThemePrefs;
use bar_anchor::config::{Config, MAX_SCRIM_DARKNESS, Scale, ScrimMode};
use bar_anchor::palette::{self, ThemeId};
use bar_anchor::widgets::label;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::Duration;

const DAYPRESS_DEBOUNCE: Duration = Duration::from_millis(300);
const SCRIM_THROTTLE: Duration = Duration::from_millis(60);

fn dot(class: &str) -> gtk::Box {
    let d = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    d.add_css_class("pc-dot");
    d.add_css_class(class);
    d.set_size_request(6, 6);
    d.set_valign(gtk::Align::Center);
    d
}

pub fn seg_button(text: &str) -> gtk::Button {
    let btn = gtk::Button::with_label(text);
    btn.add_css_class("seg");
    btn.set_focus_on_click(false);
    btn.set_hexpand(true);
    btn
}

pub fn seg_row(title: &str) -> (gtk::Box, gtk::Label, gtk::Box) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.add_css_class("seg-row");
    let lbl = label(title, &["seg-label"]);
    lbl.set_halign(gtk::Align::Start);
    lbl.set_valign(gtk::Align::Center);
    lbl.set_width_chars(6);
    let group = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    group.add_css_class("seg-group");
    group.set_hexpand(true);
    group.set_homogeneous(true);
    row.append(&lbl);
    row.append(&group);
    (row, lbl, group)
}

pub struct ThemeTab {
    pub root: gtk::Box,
    flip_btn: gtk::Button,
    wp_switch: gtk::Switch,
    cards: Vec<(ThemeId, gtk::Button)>,
    scale_btns: Vec<(Scale, gtk::Button)>,
    scrim_switch: gtk::Switch,
    scrim_revealer: gtk::Revealer,
    darkness_val: gtk::Label,
    darkness_scale: gtk::Scale,
    blur_val: gtk::Label,
    blur_scale: gtk::Scale,
    monitor_link: gtk::Button,
    prefs: RefCell<ThemePrefs>,
    cfg: RefCell<Config>,
    syncing_controls: Cell<bool>,
    shooting: Cell<bool>,
    daypress_timer: RefCell<Option<glib::SourceId>>,
    daypress_pending: Rc<Cell<bool>>,
    scrim_timer: RefCell<Option<glib::SourceId>>,
    scrim_blur_dirty: Cell<bool>,
    on_state_changed: Rc<dyn Fn()>,
}

impl Drop for ThemeTab {
    fn drop(&mut self) {
        self.cancel_daypress();
        self.cancel_scrim_timer();
    }
}

impl ThemeTab {
    pub fn new(
        shot: bool,
        on_state_changed: impl Fn() + 'static,
        on_open_displays: impl Fn() + 'static,
    ) -> Rc<Self> {
        let prefs = ThemePrefs::load();
        let cfg = Config::load();

        let sec_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let sec_lbl = label("THEMES (8)", &["section"]);
        sec_lbl.set_hexpand(true);
        sec_lbl.set_halign(gtk::Align::Start);
        sec_lbl.set_valign(gtk::Align::Center);

        let flip_btn = gtk::Button::new();
        flip_btn.add_css_class("flip-chip");
        flip_btn.set_focus_on_click(false);
        flip_btn.set_tooltip_text(Some("Flip between last dark and light palette (key: d)"));
        let flip_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let hmoon = label("\u{25d0}", &["hmoon"]);
        let flip_lbl = label("Flip (d)", &["flip-text"]);
        flip_box.append(&hmoon);
        flip_box.append(&flip_lbl);
        flip_btn.set_child(Some(&flip_box));

        let wp_lbl = label("Wallpaper", &["wp-label"]);
        wp_lbl.set_valign(gtk::Align::Center);
        let wp_switch = gtk::Switch::new();
        wp_switch.set_active(prefs.wallpaper_sync);
        wp_switch.set_focus_on_click(false);
        wp_switch.set_valign(gtk::Align::Center);
        wp_switch.set_tooltip_text(Some("Also re-render Daypress wallpaper on switch (key: w)"));

        sec_row.append(&sec_lbl);
        sec_row.append(&flip_btn);
        sec_row.append(&wp_lbl);
        sec_row.append(&wp_switch);

        let grid = gtk::Grid::new();
        grid.set_column_spacing(7);
        grid.set_row_spacing(7);
        grid.set_column_homogeneous(true);

        let mut cards = Vec::with_capacity(ThemeId::ALL.len());
        for (i, id) in ThemeId::ALL.into_iter().enumerate() {
            let btn = gtk::Button::new();
            btn.add_css_class("pcard");
            btn.add_css_class(&format!("pcard-{}", id.as_str()));
            btn.set_focus_on_click(false);
            btn.set_tooltip_text(Some(&format!(
                "{} ({}) - press {}",
                id.label(),
                if id.is_light() { "light" } else { "dark" },
                i + 1
            )));

            let inner = gtk::Box::new(gtk::Orientation::Vertical, 6);
            let tile = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            tile.add_css_class("pc-tile");
            let dots = gtk::Box::new(gtk::Orientation::Horizontal, 3);
            dots.set_hexpand(true);
            dots.set_valign(gtk::Align::Center);
            dots.append(&dot("pc-dot-go"));
            dots.append(&dot("pc-dot-caution"));
            dots.append(&dot("pc-dot-stop"));
            let pill = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            pill.add_css_class("pc-pill");
            pill.set_size_request(24, 4);
            pill.set_valign(gtk::Align::Center);
            tile.append(&dots);
            tile.append(&pill);

            let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            bottom.add_css_class("pc-bottom");
            let key = label(&(i + 1).to_string(), &["pc-key"]);
            key.set_valign(gtk::Align::Center);
            let name = label(id.label(), &["pc-name"]);
            name.set_hexpand(true);
            name.set_halign(gtk::Align::Start);
            name.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let mode = label(if id.is_light() { "light" } else { "dark" }, &["pc-mode"]);
            mode.set_valign(gtk::Align::Center);
            bottom.append(&key);
            bottom.append(&name);
            bottom.append(&mode);

            inner.append(&tile);
            inner.append(&bottom);
            btn.set_child(Some(&inner));

            grid.attach(&btn, (i % 2) as i32, (i / 2) as i32, 1, 1);
            cards.push((id, btn));
        }

        let drawer_sec = label("DRAWER UI", &["section"]);
        drawer_sec.set_halign(gtk::Align::Start);

        let (scale_row, scale_lbl, scale_group) = seg_row("Scale");
        scale_lbl.set_tooltip_text(Some("Suite drawer font scale and auto-width (key: s)"));
        let mut scale_btns = Vec::with_capacity(Scale::PRESETS.len());
        for scale in Scale::PRESETS {
            let short = match scale {
                Scale::Default => "Default",
                Scale::Comfort => "Comfort",
                Scale::Large => "Large",
                Scale::Custom(_) => "Custom",
            };
            let btn = seg_button(short);
            btn.set_tooltip_text(Some(&scale.label()));
            scale_group.append(&btn);
            scale_btns.push((scale, btn));
        }

        let scrim_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        scrim_row.add_css_class("seg-row");
        let scrim_lbl = label("Scrim", &["seg-label"]);
        scrim_lbl.set_hexpand(true);
        scrim_lbl.set_halign(gtk::Align::Start);
        scrim_lbl.set_valign(gtk::Align::Center);
        scrim_lbl.set_tooltip_text(Some("Backdrop scrim behind drawers (key: b)"));
        let scrim_switch = gtk::Switch::new();
        scrim_switch.set_focus_on_click(false);
        scrim_switch.set_valign(gtk::Align::Center);
        scrim_switch.set_tooltip_text(Some("Toggle backdrop scrim behind drawers (key: b)"));
        scrim_row.append(&scrim_lbl);
        scrim_row.append(&scrim_switch);

        let scrim_sliders = gtk::Box::new(gtk::Orientation::Vertical, 6);
        scrim_sliders.add_css_class("scrim-sliders");

        let darkness_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let darkness_lbl = label("Darkness", &["field-label"]);
        darkness_lbl.set_hexpand(true);
        darkness_lbl.set_halign(gtk::Align::Start);
        let darkness_val = label("48%", &["field-val", "num"]);
        darkness_hdr.append(&darkness_lbl);
        darkness_hdr.append(&darkness_val);
        let darkness_scale = gtk::Scale::with_range(
            gtk::Orientation::Horizontal,
            0.0,
            MAX_SCRIM_DARKNESS * 100.0,
            1.0,
        );
        darkness_scale.set_draw_value(false);
        darkness_scale.set_focus_on_click(false);
        scrim_sliders.append(&darkness_hdr);
        scrim_sliders.append(&darkness_scale);

        let blur_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let blur_lbl = label("Blur", &["field-label"]);
        blur_lbl.set_hexpand(true);
        blur_lbl.set_halign(gtk::Align::Start);
        let blur_val = label("50%", &["field-val", "num"]);
        blur_hdr.append(&blur_lbl);
        blur_hdr.append(&blur_val);
        let blur_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
        blur_scale.set_draw_value(false);
        blur_scale.set_focus_on_click(false);
        scrim_sliders.append(&blur_hdr);
        scrim_sliders.append(&blur_scale);

        let scrim_revealer = gtk::Revealer::new();
        scrim_revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
        scrim_revealer.set_transition_duration(if shot { 0 } else { 140 });
        scrim_revealer.set_child(Some(&scrim_sliders));

        let monitor_link = gtk::Button::with_label("Monitor scale is on Displays tab ->");
        monitor_link.add_css_class("xlink-btn");
        monitor_link.set_focus_on_click(false);
        monitor_link.set_halign(gtk::Align::Fill);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 9);
        root.append(&sec_row);
        root.append(&grid);
        root.append(&drawer_sec);
        root.append(&scale_row);
        root.append(&scrim_row);
        root.append(&scrim_revealer);
        root.append(&monitor_link);

        let this = Rc::new(Self {
            root,
            flip_btn,
            wp_switch,
            cards,
            scale_btns,
            scrim_switch,
            scrim_revealer,
            darkness_val,
            darkness_scale,
            blur_val,
            blur_scale,
            monitor_link,
            prefs: RefCell::new(prefs),
            cfg: RefCell::new(cfg),
            syncing_controls: Cell::new(false),
            shooting: Cell::new(shot),
            daypress_timer: RefCell::new(None),
            daypress_pending: Rc::new(Cell::new(false)),
            scrim_timer: RefCell::new(None),
            scrim_blur_dirty: Cell::new(false),
            on_state_changed: Rc::new(on_state_changed),
        });
        this.connect(on_open_displays);
        this.refresh();
        this
    }

    fn connect(self: &Rc<Self>, on_open_displays: impl Fn() + 'static) {
        for (id, btn) in &self.cards {
            let id = *id;
            let w = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    t.apply_theme(id);
                }
            });
        }
        let w = Rc::downgrade(self);
        self.flip_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.flip_theme();
            }
        });
        for (scale, btn) in &self.scale_btns {
            let scale = *scale;
            let w = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    t.apply_scale(scale);
                }
            });
        }
        let w = Rc::downgrade(self);
        self.scrim_switch.connect_state_set(move |_, active| {
            if let Some(t) = w.upgrade()
                && !t.syncing_controls.get()
            {
                t.apply_scrim_enabled(active);
            }
            glib::Propagation::Proceed
        });
        let w = Rc::downgrade(self);
        self.darkness_scale.connect_value_changed(move |scale| {
            if let Some(t) = w.upgrade()
                && !t.syncing_controls.get()
            {
                let pct = scale.value().round().clamp(0.0, MAX_SCRIM_DARKNESS * 100.0);
                t.darkness_val.set_text(&format!("{pct:.0}%"));
                t.cfg.borrow_mut().scrim_darkness = Some(pct / 100.0);
                t.schedule_scrim_flush(palette::compositor_owns_scrim());
            }
        });
        let w = Rc::downgrade(self);
        self.blur_scale.connect_value_changed(move |scale| {
            if let Some(t) = w.upgrade()
                && !t.syncing_controls.get()
            {
                let pct = scale.value().round().clamp(0.0, 100.0);
                t.blur_val.set_text(&format!("{pct:.0}%"));
                t.cfg.borrow_mut().scrim_blur = Some(pct / 100.0);
                t.schedule_scrim_flush(true);
            }
        });
        let w = Rc::downgrade(self);
        self.wp_switch.connect_state_set(move |_, active| {
            if let Some(t) = w.upgrade()
                && !t.syncing_controls.get()
            {
                let mut prefs = t.prefs.borrow_mut();
                prefs.wallpaper_sync = active;
                let _ = prefs.save();
                if !active {
                    t.cancel_daypress();
                }
            }
            glib::Propagation::Proceed
        });
        self.monitor_link
            .connect_clicked(move |_| on_open_displays());
    }

    pub fn daypress_pending_flag(&self) -> Rc<Cell<bool>> {
        self.daypress_pending.clone()
    }

    pub fn handle_key(self: &Rc<Self>, ch: char) -> bool {
        match ch {
            '1'..='8' => {
                let idx = (ch as u8 - b'1') as usize;
                if let Some(id) = ThemeId::ALL.get(idx).copied() {
                    self.apply_theme(id);
                    return true;
                }
                false
            }
            's' => {
                let next = self.cfg.borrow().scale.next();
                self.apply_scale(next);
                true
            }
            'b' => {
                let next = !self.cfg.borrow().scrim_enabled();
                self.apply_scrim_enabled(next);
                true
            }
            'd' => {
                self.flip_theme();
                true
            }
            'w' => {
                let next = !self.wp_switch.is_active();
                self.wp_switch.set_active(next);
                true
            }
            _ => false,
        }
    }

    fn flip_theme(self: &Rc<Self>) {
        let active = palette::active_theme();
        let next = self.prefs.borrow().flip_target(active);
        self.apply_theme(next);
    }

    fn apply_scale(self: &Rc<Self>, scale: Scale) {
        let mut cfg = self.cfg.borrow().clone();
        cfg.scale = scale;
        self.apply_config(cfg);
    }

    fn apply_scrim_enabled(self: &Rc<Self>, enabled: bool) {
        self.cancel_scrim_timer();
        self.scrim_blur_dirty.set(false);
        let mut cfg = self.cfg.borrow().clone();
        cfg.scrim = if enabled {
            ScrimMode::Strong
        } else {
            ScrimMode::Off
        };
        if self.apply_config(cfg.clone())
            && !self.shooting.get()
            && std::env::var_os("BAR_ANCHOR_STATE_DIR").is_none()
        {
            write_and_reload_scrim(&cfg);
        }
    }

    fn cancel_scrim_timer(&self) {
        if let Some(src) = self.scrim_timer.borrow_mut().take() {
            src.remove();
        }
    }

    fn schedule_scrim_flush(self: &Rc<Self>, blur_dirty: bool) {
        self.scrim_blur_dirty
            .set(self.scrim_blur_dirty.get() || blur_dirty);
        if self.scrim_timer.borrow().is_some() {
            return;
        }
        let w = Rc::downgrade(self);
        let src = glib::timeout_add_local_once(SCRIM_THROTTLE, move || {
            if let Some(t) = w.upgrade() {
                t.scrim_timer.borrow_mut().take();
                t.flush_scrim_changes();
            }
        });
        *self.scrim_timer.borrow_mut() = Some(src);
    }

    fn flush_scrim_changes(&self) {
        let blur_dirty = self.scrim_blur_dirty.replace(false);
        let cfg = self.cfg.borrow().clone();
        if self.shooting.get() {
            return;
        }
        if let Err(e) = cfg.apply() {
            eprintln!("lamproom-board: apply drawer config failed: {e:#}");
            return;
        }
        if blur_dirty && std::env::var_os("BAR_ANCHOR_STATE_DIR").is_none() {
            write_and_reload_scrim(&cfg);
        }
    }

    pub fn flush_pending(&self) {
        if self.scrim_timer.borrow_mut().take().is_some_and(|s| {
            s.remove();
            true
        }) {
            self.flush_scrim_changes();
        }
    }

    fn apply_config(self: &Rc<Self>, cfg: Config) -> bool {
        if !self.shooting.get()
            && let Err(e) = cfg.apply()
        {
            eprintln!("lamproom-board: apply drawer config failed: {e:#}");
            return false;
        }
        *self.cfg.borrow_mut() = cfg.clone();
        let active = palette::active_theme();
        let wp = self.prefs.borrow().wallpaper_sync;
        self.render_state(active, wp, &cfg);
        true
    }

    fn apply_theme(self: &Rc<Self>, id: ThemeId) {
        if self.shooting.get() {
            let cfg = self.cfg.borrow().clone();
            self.render_state(id, self.prefs.borrow().wallpaper_sync, &cfg);
            return;
        }
        let sync_wp = {
            let mut prefs = self.prefs.borrow_mut();
            prefs.record(id);
            let _ = prefs.save();
            prefs.wallpaper_sync
        };
        if let Err(e) = palette::write_active(id) {
            eprintln!("lamproom-board: apply theme failed: {e:#}");
            return;
        }
        let cfg = self.cfg.borrow().clone();
        if cfg.scrim_enabled()
            && std::env::var_os("BAR_ANCHOR_STATE_DIR").is_none()
            && palette::compositor_owns_scrim()
        {
            write_and_reload_scrim(&cfg);
        }
        std::thread::spawn(|| {
            let status = depot_core::toolkits::sync_active(None);
            if status.starts_with("error") {
                eprintln!("lamproom-board: toolkits: {status}");
            }
        });
        if sync_wp && std::env::var_os("BAR_ANCHOR_STATE_DIR").is_none() {
            self.schedule_daypress(id);
        } else {
            self.cancel_daypress();
        }
        self.render_state(id, sync_wp, &cfg);
        (self.on_state_changed)();
    }

    fn cancel_daypress(&self) {
        if let Some(src) = self.daypress_timer.borrow_mut().take() {
            src.remove();
        }
        self.daypress_pending.set(false);
    }

    fn schedule_daypress(self: &Rc<Self>, id: ThemeId) {
        self.cancel_daypress();
        self.daypress_pending.set(true);
        let w = Rc::downgrade(self);
        let src = glib::timeout_add_local_once(DAYPRESS_DEBOUNCE, move || {
            if let Some(t) = w.upgrade() {
                t.daypress_timer.borrow_mut().take();
                t.daypress_pending.set(false);
                spawn_daypress_theme(id);
            }
        });
        *self.daypress_timer.borrow_mut() = Some(src);
    }

    pub fn refresh(&self) {
        let prefs = ThemePrefs::load();
        let wp = prefs.wallpaper_sync;
        *self.prefs.borrow_mut() = prefs;
        let cfg = Config::load();
        *self.cfg.borrow_mut() = cfg.clone();
        let active = palette::active_theme();
        self.render_state(active, wp, &cfg);
    }

    fn render_state(&self, active: ThemeId, wp: bool, cfg: &Config) {
        let enabled = cfg.scrim_enabled();
        let darkness_pct = (cfg.effective_scrim_darkness(active.is_light()) * 100.0).round();
        let blur_pct = (cfg.effective_scrim_blur() * 100.0).round();

        self.syncing_controls.set(true);
        self.wp_switch.set_active(wp);
        self.scrim_switch.set_active(enabled);
        self.darkness_scale.set_value(darkness_pct);
        self.darkness_val.set_text(&format!("{darkness_pct:.0}%"));
        self.blur_scale.set_value(blur_pct);
        self.blur_val.set_text(&format!("{blur_pct:.0}%"));
        self.syncing_controls.set(false);
        self.scrim_revealer.set_reveal_child(enabled);

        for (id, btn) in &self.cards {
            if *id == active {
                btn.add_css_class("active");
            } else {
                btn.remove_css_class("active");
            }
        }
        for (scale, btn) in &self.scale_btns {
            if *scale == cfg.scale {
                btn.add_css_class("active");
            } else {
                btn.remove_css_class("active");
            }
        }
    }
}

fn write_and_reload_scrim(cfg: &Config) {
    if let Err(e) = depot_hw::niri::write_scrim_dropin(cfg) {
        eprintln!("lamproom-board: write scrim drop-in failed: {e:#}");
    }
    std::thread::spawn(|| {
        if let Err(e) = depot_hw::niri::reload_scrim_compositor() {
            eprintln!("lamproom-board: reload compositor failed: {e:#}");
        }
    });
}

fn spawn_daypress_theme(id: ThemeId) {
    let mut cmd = Command::new("daypress");
    cmd.args(["theme", id.daypress_name()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Ok(mut child) = cmd.spawn() {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

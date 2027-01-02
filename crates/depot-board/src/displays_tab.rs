//! Displays tab: 15-second rollback banner, saved profile pills, interactive 2D
//! snap-grid canvas, selected output inspector, and guarded transient apply.

use crate::canvas::DisplayCanvas;
use crate::theme_tab::{seg_button, seg_row};
use bar_anchor::palette::{self, Palette};
use bar_anchor::widgets::{clear, label};
use bar_anchor::{OutputInfo, OutputTransform};
use depot_hw::detect_backend;
use depot_hw::guard::{self, PendingDisplayTx};
use depot_hw::model::{
    DEFAULT_REVERT_SECS, DisplayProfile, HardwareConfig, OutputRule, VrrMode, clean_edid, fmt_num,
    now_epoch_ms,
};
use depot_hw::profile::{
    find_matching_profile_preferring, has_enabled_output, overlay_profile_fields,
    profile_from_live, resolve_profile_for_live,
};
use gtk::{gdk, glib, prelude::*};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::Duration;

const SCALE_PRESETS: [f64; 4] = [1.0, 1.25, 1.5, 2.0];
const ROTATE_PRESETS: [(OutputTransform, &str); 4] = [
    (OutputTransform::Normal, "0\u{00b0}"),
    (OutputTransform::Rotate90, "90\u{00b0}"),
    (OutputTransform::Rotate180, "180\u{00b0}"),
    (OutputTransform::Rotate270, "270\u{00b0}"),
];

struct DisplaysState {
    outputs: Vec<OutputInfo>,
    baseline: Vec<OutputRule>,
    draft: Vec<OutputRule>,
    pins: BTreeMap<String, Vec<String>>,
    selected: usize,
    mode_specs: Vec<String>,
    vrr_on_demand: bool,
    hdr_supported: bool,
    compositor_label: String,
    active_profile: Option<String>,
    selected_profile: Option<String>,
    profiles: Vec<DisplayProfile>,
    auto_switch: bool,
    conflicts_count: usize,
    conflict_hint: Option<String>,
    pending_tx: Option<PendingDisplayTx>,
    identify: bool,
}

pub struct DisplaysTab {
    pub root: gtk::Box,
    rollback_box: gtk::Box,
    rb_title: gtk::Label,
    rb_meta: gtk::Label,
    rb_bar: gtk::DrawingArea,
    keep_btn: gtk::Button,
    revert_btn: gtk::Button,
    profile_pills: gtk::Box,
    save_revealer: gtk::Revealer,
    profile_entry: gtk::Entry,
    auto_switch: gtk::Switch,
    canvas: DisplayCanvas,
    insp_title: gtk::Label,
    insp_sub: gtk::Label,
    enabled_switch: gtk::Switch,
    mode_dropdown: gtk::DropDown,
    scale_btns: Vec<(f64, gtk::Button)>,
    transform_btns: Vec<(OutputTransform, gtk::Button)>,
    vrr_btns: Vec<(VrrMode, gtk::Button)>,
    vrr_row: gtk::Box,
    pos_x: gtk::SpinButton,
    pos_y: gtk::SpinButton,
    color_val: gtk::Label,
    status_strip: gtk::Label,
    identify_btn: gtk::Button,
    reset_btn: gtk::Button,
    apply_btn: gtk::Button,
    state: Rc<RefCell<DisplaysState>>,
    syncing: Cell<bool>,
    shooting: Cell<bool>,
    revert_pending: Rc<Cell<bool>>,
    tick_src: RefCell<Option<glib::SourceId>>,
    identify_src: RefCell<Option<glib::SourceId>>,
    on_state_changed: Rc<dyn Fn()>,
}

impl Drop for DisplaysTab {
    fn drop(&mut self) {
        self.stop_tick();
        if let Some(src) = self.identify_src.borrow_mut().take() {
            src.remove();
        }
    }
}

impl DisplaysTab {
    pub fn new(
        shot: bool,
        on_state_changed: impl Fn() + 'static,
        on_open_theme: impl Fn() + 'static,
    ) -> Rc<Self> {
        let state = Rc::new(RefCell::new(DisplaysState {
            outputs: Vec::new(),
            baseline: Vec::new(),
            draft: Vec::new(),
            pins: BTreeMap::new(),
            selected: 0,
            mode_specs: Vec::new(),
            vrr_on_demand: true,
            hdr_supported: false,
            compositor_label: "Niri".into(),
            active_profile: None,
            selected_profile: None,
            profiles: Vec::new(),
            auto_switch: false,
            conflicts_count: 0,
            conflict_hint: None,
            pending_tx: None,
            identify: false,
        }));

        // 15-second rollback confirmation banner
        let rollback_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        rollback_box.add_css_class("rollback-box");
        rollback_box.set_visible(false);

        let rb_inner = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        rb_inner.add_css_class("rollback-inner");
        let rb_text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        rb_text.set_hexpand(true);
        let rb_title = label("Keep these display settings?", &["rb-title"]);
        let rb_meta = label("", &["rb-meta"]);
        rb_meta.set_ellipsize(gtk::pango::EllipsizeMode::End);
        rb_text.append(&rb_title);
        rb_text.append(&rb_meta);

        let rb_actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        rb_actions.set_valign(gtk::Align::Center);
        let revert_btn = gtk::Button::with_label("Revert (Esc)");
        revert_btn.add_css_class("btn-ghost");
        revert_btn.set_focus_on_click(false);
        let keep_btn = gtk::Button::with_label("Keep (Enter)");
        keep_btn.add_css_class("btn-primary");
        keep_btn.set_focus_on_click(false);
        rb_actions.append(&revert_btn);
        rb_actions.append(&keep_btn);
        rb_inner.append(&rb_text);
        rb_inner.append(&rb_actions);

        let rb_bar = gtk::DrawingArea::new();
        rb_bar.set_content_height(3);
        rb_bar.set_hexpand(true);
        let st_bar = state.clone();
        rb_bar.set_draw_func(move |_, cr, w, h| {
            let p = Palette::for_theme(palette::active_theme());
            let frac = st_bar
                .borrow()
                .pending_tx
                .as_ref()
                .map(|tx| {
                    let total = (tx.timeout_secs.max(1) * 1000) as f64;
                    let rem = tx.deadline_epoch_ms.saturating_sub(now_epoch_ms()) as f64;
                    (rem / total).clamp(0.0, 1.0)
                })
                .unwrap_or(0.0);
            cr.set_source_rgba(
                p.caution.0 as f64 / 255.0,
                p.caution.1 as f64 / 255.0,
                p.caution.2 as f64 / 255.0,
                0.18,
            );
            cr.rectangle(0.0, 0.0, w as f64, h as f64);
            let _ = cr.fill();
            cr.set_source_rgba(
                p.caution.0 as f64 / 255.0,
                p.caution.1 as f64 / 255.0,
                p.caution.2 as f64 / 255.0,
                1.0,
            );
            cr.rectangle(0.0, 0.0, w as f64 * frac, h as f64);
            let _ = cr.fill();
        });
        rollback_box.append(&rb_inner);
        rollback_box.append(&rb_bar);

        // Profile row
        let profile_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let profile_pills = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        profile_pills.set_hexpand(true);
        let save_toggle = gtk::Button::with_label("+ Save");
        save_toggle.add_css_class("profile-pill");
        save_toggle.set_focus_on_click(false);
        save_toggle.set_tooltip_text(Some("Save current draft layout as a named profile"));
        let auto_lbl = label("Auto", &["wp-label"]);
        auto_lbl.set_valign(gtk::Align::Center);
        let auto_switch = gtk::Switch::new();
        auto_switch.set_focus_on_click(false);
        auto_switch.set_valign(gtk::Align::Center);
        auto_switch.set_tooltip_text(Some(
            "Auto-switch matching profile on hotplug (requires lamproom-display.service)",
        ));
        profile_row.append(&profile_pills);
        profile_row.append(&save_toggle);
        profile_row.append(&auto_lbl);
        profile_row.append(&auto_switch);

        // Inline save-profile revealer
        let save_revealer = gtk::Revealer::new();
        save_revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
        let save_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let profile_entry = gtk::Entry::new();
        profile_entry.set_placeholder_text(Some("profile name (e.g. g9-pbp-desk)"));
        profile_entry.set_hexpand(true);
        let profile_confirm = gtk::Button::with_label("Save profile");
        profile_confirm.add_css_class("btn-primary");
        profile_confirm.set_focus_on_click(false);
        let profile_cancel = gtk::Button::with_label("Cancel");
        profile_cancel.add_css_class("btn-ghost");
        profile_cancel.set_focus_on_click(false);
        save_box.append(&profile_entry);
        save_box.append(&profile_confirm);
        save_box.append(&profile_cancel);
        save_revealer.set_child(Some(&save_box));

        // Status strip (conflicts / apply errors / identify notice)
        let status_strip = label("", &["status-strip"]);
        status_strip.set_visible(false);
        status_strip.set_wrap(true);
        status_strip.set_max_width_chars(1);

        // Canvas placeholder wired after Rc creation
        let weak_slot: Rc<RefCell<Option<std::rc::Weak<DisplaysTab>>>> =
            Rc::new(RefCell::new(None));
        let ws1 = weak_slot.clone();
        let ws2 = weak_slot.clone();
        let canvas = DisplayCanvas::new(
            move |idx| {
                if let Some(t) = ws1.borrow().as_ref().and_then(|w| w.upgrade()) {
                    t.select_output(idx);
                }
            },
            move |idx, pos| {
                if let Some(t) = ws2.borrow().as_ref().and_then(|w| w.upgrade()) {
                    t.update_position(idx, pos);
                }
            },
        );

        // Selected output inspector
        let insp = gtk::Box::new(gtk::Orientation::Vertical, 8);
        insp.add_css_class("tile");

        let insp_head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let insp_who = gtk::Box::new(gtk::Orientation::Vertical, 1);
        insp_who.set_hexpand(true);
        let insp_title = label("Output", &["section"]);
        let insp_sub = label("", &["tile-sub"]);
        insp_sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
        insp_who.append(&insp_title);
        insp_who.append(&insp_sub);

        let en_lbl = label("Enabled", &["field-label"]);
        en_lbl.set_valign(gtk::Align::Center);
        let enabled_switch = gtk::Switch::new();
        enabled_switch.set_focus_on_click(false);
        enabled_switch.set_valign(gtk::Align::Center);
        insp_head.append(&insp_who);
        insp_head.append(&en_lbl);
        insp_head.append(&enabled_switch);
        insp.append(&insp_head);

        let grid = gtk::Grid::new();
        grid.set_column_spacing(12);
        grid.set_row_spacing(7);
        grid.set_column_homogeneous(false);

        // Row 0 left: Mode + Refresh dropdown
        let mode_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let mode_lbl = label("Mode", &["seg-label"]);
        mode_lbl.set_width_chars(6);
        mode_lbl.set_valign(gtk::Align::Center);
        let mode_dropdown = gtk::DropDown::from_strings(&[]);
        mode_dropdown.set_hexpand(true);
        mode_dropdown.set_focus_on_click(false);
        mode_row.append(&mode_lbl);
        mode_row.append(&mode_dropdown);
        grid.attach(&mode_row, 0, 0, 1, 1);

        // Row 0 right: Compositor Scale segmented
        let (scale_row, scale_lbl, scale_group) = seg_row("Scale");
        scale_lbl.set_tooltip_text(Some(
            "Compositor output scale (distinct from Theme drawer UI scale)",
        ));
        let mut scale_btns = Vec::with_capacity(SCALE_PRESETS.len());
        for s in SCALE_PRESETS {
            let btn = seg_button(&format!("{}x", fmt_num(s)));
            scale_group.append(&btn);
            scale_btns.push((s, btn));
        }
        grid.attach(&scale_row, 1, 0, 1, 1);

        // Row 1 left: Transform segmented
        let (tr_row, _, tr_group) = seg_row("Rotate");
        let mut transform_btns = Vec::with_capacity(ROTATE_PRESETS.len());
        for (t, text) in ROTATE_PRESETS {
            let btn = seg_button(text);
            tr_group.append(&btn);
            transform_btns.push((t, btn));
        }
        grid.attach(&tr_row, 0, 1, 1, 1);

        // Row 1 right: VRR segmented
        let (vrr_row, _, vrr_group) = seg_row("VRR");
        let mut vrr_btns = Vec::with_capacity(VrrMode::ALL.len());
        for mode in VrrMode::ALL {
            let btn = seg_button(mode.label());
            vrr_group.append(&btn);
            vrr_btns.push((mode, btn));
        }
        grid.attach(&vrr_row, 1, 1, 1, 1);

        // Row 2 left: Position X/Y spinbuttons
        let pos_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let pos_lbl = label("Pos", &["seg-label"]);
        pos_lbl.set_width_chars(6);
        pos_lbl.set_valign(gtk::Align::Center);
        let x_lbl = label("X", &["dim"]);
        let pos_x = gtk::SpinButton::with_range(-16384.0, 16384.0, 16.0);
        pos_x.set_width_chars(5);
        pos_x.set_hexpand(true);
        let y_lbl = label("Y", &["dim"]);
        let pos_y = gtk::SpinButton::with_range(-16384.0, 16384.0, 16.0);
        pos_y.set_width_chars(5);
        pos_y.set_hexpand(true);
        pos_row.append(&pos_lbl);
        pos_row.append(&x_lbl);
        pos_row.append(&pos_x);
        pos_row.append(&y_lbl);
        pos_row.append(&pos_y);
        grid.attach(&pos_row, 0, 2, 1, 1);

        // Row 2 right: Honest Color / HDR status
        let color_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let color_lbl = label("Color", &["seg-label"]);
        color_lbl.set_width_chars(6);
        color_lbl.set_valign(gtk::Align::Center);
        let color_val = label("8-bit SDR (no HDR IPC)", &["tile-sub"]);
        color_val.set_valign(gtk::Align::Center);
        color_val.set_ellipsize(gtk::pango::EllipsizeMode::End);
        color_val.set_hexpand(true);
        color_row.append(&color_lbl);
        color_row.append(&color_val);
        grid.attach(&color_row, 1, 2, 1, 1);

        insp.append(&grid);

        // Cross-links row
        let xlinks = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let ui_scale_link = gtk::Button::with_label("Drawer UI scale is on Theme tab ->");
        ui_scale_link.add_css_class("xlink-btn");
        ui_scale_link.set_focus_on_click(false);
        ui_scale_link.set_hexpand(true);
        let night_link = gtk::Button::with_label("Night light in Layover ->");
        night_link.add_css_class("xlink-btn");
        night_link.set_focus_on_click(false);
        night_link.set_hexpand(true);
        xlinks.append(&ui_scale_link);
        xlinks.append(&night_link);
        insp.append(&xlinks);

        // Action row
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let identify_btn = gtk::Button::with_label("Identify (i)");
        identify_btn.add_css_class("btn-ghost");
        identify_btn.set_focus_on_click(false);
        let reset_btn = gtk::Button::with_label("Reset");
        reset_btn.add_css_class("btn-ghost");
        reset_btn.set_focus_on_click(false);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        let apply_btn = gtk::Button::with_label("Apply & Test 15s");
        apply_btn.add_css_class("btn-primary");
        apply_btn.set_focus_on_click(false);
        actions.append(&identify_btn);
        actions.append(&reset_btn);
        actions.append(&spacer);
        actions.append(&apply_btn);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
        root.append(&rollback_box);
        root.append(&profile_row);
        root.append(&save_revealer);
        root.append(&status_strip);
        root.append(&canvas.area);
        root.append(&insp);
        root.append(&actions);

        let this = Rc::new(Self {
            root,
            rollback_box,
            rb_title,
            rb_meta,
            rb_bar,
            keep_btn,
            revert_btn,
            profile_pills,
            save_revealer,
            profile_entry,
            auto_switch,
            canvas,
            insp_title,
            insp_sub,
            enabled_switch,
            mode_dropdown,
            scale_btns,
            transform_btns,
            vrr_btns,
            vrr_row,
            pos_x,
            pos_y,
            color_val,
            status_strip,
            identify_btn,
            reset_btn,
            apply_btn,
            state,
            syncing: Cell::new(false),
            shooting: Cell::new(shot),
            revert_pending: Rc::new(Cell::new(false)),
            tick_src: RefCell::new(None),
            identify_src: RefCell::new(None),
            on_state_changed: Rc::new(on_state_changed),
        });
        *weak_slot.borrow_mut() = Some(Rc::downgrade(&this));
        this.connect(
            save_toggle,
            profile_confirm,
            profile_cancel,
            ui_scale_link,
            night_link,
            on_open_theme,
        );
        this.refresh();
        this
    }

    fn connect(
        self: &Rc<Self>,
        save_toggle: gtk::Button,
        profile_confirm: gtk::Button,
        profile_cancel: gtk::Button,
        ui_scale_link: gtk::Button,
        night_link: gtk::Button,
        on_open_theme: impl Fn() + 'static,
    ) {
        let w = Rc::downgrade(self);
        self.keep_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.confirm_pending();
            }
        });
        let w = Rc::downgrade(self);
        self.revert_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.revert_pending();
            }
        });
        let w = Rc::downgrade(self);
        save_toggle.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                let show = !t.save_revealer.reveals_child();
                t.save_revealer.set_reveal_child(show);
                if show {
                    t.profile_entry.grab_focus();
                }
            }
        });
        let w = Rc::downgrade(self);
        profile_cancel.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.save_revealer.set_reveal_child(false);
                t.profile_entry.set_text("");
            }
        });
        let w = Rc::downgrade(self);
        profile_confirm.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.save_profile_from_entry();
            }
        });
        let w = Rc::downgrade(self);
        self.profile_entry.connect_activate(move |_| {
            if let Some(t) = w.upgrade() {
                t.save_profile_from_entry();
            }
        });
        let w = Rc::downgrade(self);
        self.auto_switch.connect_state_set(move |sw, active| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
                && !t.shooting.get()
            {
                let mut cfg = match HardwareConfig::load_strict_default() {
                    Ok(c) => c,
                    Err(e) => {
                        t.show_strip("stop", &format!("Failed to read hardware.toml: {e:#}"));
                        t.syncing.set(true);
                        sw.set_active(!active);
                        sw.set_state(!active);
                        t.syncing.set(false);
                        return glib::Propagation::Stop;
                    }
                };
                cfg.displays.auto_switch = active;
                if let Err(e) = cfg.save() {
                    t.show_strip("stop", &format!("Failed to save auto-switch: {e:#}"));
                    t.syncing.set(true);
                    sw.set_active(!active);
                    sw.set_state(!active);
                    t.syncing.set(false);
                    return glib::Propagation::Stop;
                }
                t.state.borrow_mut().auto_switch = active;
            }
            glib::Propagation::Proceed
        });
        let w = Rc::downgrade(self);
        self.enabled_switch.connect_state_set(move |sw, active| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
                && !t.set_enabled(active)
            {
                t.syncing.set(true);
                sw.set_active(true);
                sw.set_state(true);
                t.syncing.set(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        let w = Rc::downgrade(self);
        self.mode_dropdown.connect_selected_notify(move |dd| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
            {
                let mut st = t.state.borrow_mut();
                let idx = dd.selected() as usize;
                if let Some(spec) = st.mode_specs.get(idx).cloned() {
                    let sel = st.selected;
                    if let Some(rule) = st.draft.get_mut(sel) {
                        rule.mode = Some(spec);
                    }
                    drop(st);
                    t.render();
                }
            }
        });
        for &(scale, ref btn) in &self.scale_btns {
            let w = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    let mut st = t.state.borrow_mut();
                    let sel = st.selected;
                    if let Some(rule) = st.draft.get_mut(sel) {
                        rule.scale = Some(scale);
                    }
                    drop(st);
                    t.render();
                }
            });
        }
        for &(tr, ref btn) in &self.transform_btns {
            let w = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    let mut st = t.state.borrow_mut();
                    let sel = st.selected;
                    if let Some(rule) = st.draft.get_mut(sel) {
                        rule.transform = tr;
                    }
                    drop(st);
                    t.render();
                }
            });
        }
        for &(vrr, ref btn) in &self.vrr_btns {
            let w = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    let mut st = t.state.borrow_mut();
                    let sel = st.selected;
                    if let Some(rule) = st.draft.get_mut(sel) {
                        rule.vrr = vrr;
                    }
                    drop(st);
                    t.render();
                }
            });
        }
        let w = Rc::downgrade(self);
        self.pos_x.connect_value_changed(move |sb| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
            {
                let mut st = t.state.borrow_mut();
                let sel = st.selected;
                let nx = sb.value().round() as i32;
                if let Some(rule) = st.draft.get_mut(sel) {
                    let y = rule.position.unwrap_or([0, 0])[1];
                    rule.position = Some([nx, y]);
                }
                drop(st);
                t.render();
            }
        });
        let w = Rc::downgrade(self);
        self.pos_y.connect_value_changed(move |sb| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
            {
                let mut st = t.state.borrow_mut();
                let sel = st.selected;
                let ny = sb.value().round() as i32;
                if let Some(rule) = st.draft.get_mut(sel) {
                    let x = rule.position.unwrap_or([0, 0])[0];
                    rule.position = Some([x, ny]);
                }
                drop(st);
                t.render();
            }
        });
        ui_scale_link.connect_clicked(move |_| on_open_theme());
        night_link.connect_clicked(|_| spawn_detached("layover", &["toggle"]));
        let w = Rc::downgrade(self);
        self.identify_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.trigger_identify();
            }
        });
        let w = Rc::downgrade(self);
        self.reset_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.refresh();
                t.show_strip("ok", "Draft reset to live monitor state.");
            }
        });
        let w = Rc::downgrade(self);
        self.apply_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.apply_guarded();
            }
        });
    }

    pub fn pending_revert_flag(&self) -> Rc<Cell<bool>> {
        self.revert_pending.clone()
    }

    pub fn has_pending_revert(&self) -> bool {
        self.revert_pending.get()
    }

    pub fn revert_button_focused(&self) -> bool {
        self.revert_btn.has_focus()
    }

    pub fn output_count(&self) -> u32 {
        self.state.borrow().outputs.len() as u32
    }

    pub fn has_alert(&self) -> bool {
        let st = self.state.borrow();
        self.revert_pending.get() || st.conflicts_count > 0
    }

    pub fn active_profile(&self) -> Option<String> {
        self.state.borrow().active_profile.clone()
    }

    pub fn revert_secs_left(&self) -> Option<u64> {
        self.state
            .borrow()
            .pending_tx
            .as_ref()
            .map(PendingDisplayTx::secs_left)
            .filter(|&s| s > 0)
    }

    pub fn handle_key(self: &Rc<Self>, key: gdk::Key, ch: Option<char>) -> bool {
        if self.revert_pending.get() {
            if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter) {
                self.confirm_pending();
                return true;
            }
            if matches!(key, gdk::Key::Escape) {
                self.revert_pending();
                return true;
            }
        }
        if ch == Some('i') {
            self.trigger_identify();
            return true;
        }
        false
    }

    pub fn refresh(self: &Rc<Self>) {
        self.refresh_inner(true);
    }

    pub fn sync_external(self: &Rc<Self>) {
        self.refresh_inner(false);
    }

    fn refresh_inner(self: &Rc<Self>, reset_draft: bool) {
        let cfg = HardwareConfig::load();
        let pending = PendingDisplayTx::load().filter(|tx| tx.secs_left() > 0);
        let backend = detect_backend().ok();
        let (mut outputs, pins, conflicts, caps_vrr_od, caps_hdr, comp_label) = match backend {
            Some(b) => {
                let outs = b.query_outputs().unwrap_or_default();
                let pins = b.workspace_pins();
                let confs = b.detect_conflicts();
                let caps = b.capabilities();
                (
                    outs,
                    pins,
                    confs,
                    caps.vrr_on_demand,
                    caps.color_management_hdr,
                    b.version_label(),
                )
            }
            None => (
                Vec::new(),
                BTreeMap::new(),
                Vec::new(),
                true,
                false,
                "No compositor".into(),
            ),
        };
        outputs.sort_by(|a, b| (a.y, a.x, a.name.as_str()).cmp(&(b.y, b.x, b.name.as_str())));
        let mut baseline: Vec<OutputRule> = outputs.iter().map(OutputRule::from_live).collect();
        let matched_prof = find_matching_profile_preferring(
            &cfg.displays.profiles,
            &outputs,
            cfg.displays.active_profile.as_deref(),
        );
        let matched_name = matched_prof.map(|p| p.name.clone());
        // Overlay only from the currently active profile (matching
        // `guard::snapshot_from_live`), never from an arbitrary fallback match.
        if let Some(active_name) = cfg.displays.active_profile.as_deref()
            && let Some(active) = cfg.find_profile(active_name)
            && depot_hw::profile::match_profile_to_live(active, &outputs).is_some()
        {
            overlay_profile_fields(&mut baseline, &outputs, active);
        }
        let display_confs: Vec<_> = conflicts
            .iter()
            .filter(|c| c.key == "output" || c.key.contains("displays"))
            .collect();

        {
            let mut st = self.state.borrow_mut();
            st.outputs = outputs;
            st.baseline = baseline.clone();
            let same_connectors = st.draft.len() == baseline.len()
                && baseline
                    .iter()
                    .all(|b| st.draft.iter().any(|d| d.connector == b.connector));
            if reset_draft || !same_connectors {
                st.draft = baseline;
                st.selected_profile = None;
            }
            if st.selected >= st.draft.len() {
                st.selected = 0;
            }
            st.pins = pins;
            st.vrr_on_demand = caps_vrr_od;
            st.hdr_supported = caps_hdr;
            st.compositor_label = comp_label;
            st.active_profile = matched_name;
            st.profiles = cfg.displays.profiles;
            st.auto_switch = cfg.displays.auto_switch;
            st.conflicts_count = display_confs.len();
            st.conflict_hint = display_confs
                .first()
                .map(|c| format!("{}: {}", c.key, c.detail));
            st.pending_tx = pending;
        }

        self.sync_revert_timer();
        self.render();
    }

    pub fn redraw_canvas(&self) {
        self.canvas.redraw();
        self.rb_bar.queue_draw();
    }

    fn select_output(self: &Rc<Self>, idx: usize) {
        self.state.borrow_mut().selected = idx;
        self.render();
    }

    fn update_position(self: &Rc<Self>, idx: usize, pos: [i32; 2]) {
        if let Some(rule) = self.state.borrow_mut().draft.get_mut(idx) {
            rule.position = Some(pos);
        }
        self.render();
    }

    fn set_enabled(self: &Rc<Self>, active: bool) -> bool {
        let mut st = self.state.borrow_mut();
        let sel = st.selected;
        if !active {
            let mut candidate = st.draft.clone();
            if let Some(r) = candidate.get_mut(sel) {
                r.enabled = false;
            }
            if !has_enabled_output(&candidate) {
                drop(st);
                self.show_strip("caution", "At least one monitor must stay enabled.");
                self.render();
                return false;
            }
        }
        if let Some(r) = st.draft.get_mut(sel) {
            r.enabled = active;
        }
        drop(st);
        self.render();
        true
    }

    fn apply_guarded(self: &Rc<Self>) {
        if self.shooting.get() {
            return;
        }
        let (draft, profile_name) = {
            let st = self.state.borrow();
            (
                st.draft.clone(),
                st.selected_profile
                    .clone()
                    .or_else(|| st.active_profile.clone()),
            )
        };
        if !has_enabled_output(&draft) {
            self.show_strip("stop", "Refusing to disable every output.");
            return;
        }
        let backend = match detect_backend() {
            Ok(b) => b,
            Err(e) => {
                self.show_strip("stop", &format!("{e:#}"));
                return;
            }
        };
        let summary = summarize_diff(&self.state.borrow().baseline, &draft);
        match guard::begin_transaction(
            backend.as_ref(),
            draft,
            profile_name,
            summary,
            DEFAULT_REVERT_SECS,
        ) {
            Ok(tx) => {
                self.state.borrow_mut().pending_tx = Some(tx);
                self.status_strip.set_visible(false);
                self.sync_revert_timer();
                self.render();
                (self.on_state_changed)();
            }
            Err(e) => {
                self.show_strip("stop", &format!("{e:#}"));
            }
        }
    }

    pub fn confirm_pending(self: &Rc<Self>) {
        if self.shooting.get() {
            return;
        }
        let token = self
            .state
            .borrow()
            .pending_tx
            .as_ref()
            .map(|t| t.token.clone());
        let backend = match detect_backend() {
            Ok(b) => b,
            Err(e) => {
                self.show_strip("stop", &format!("{e:#}"));
                return;
            }
        };
        match guard::confirm_transaction(backend.as_ref(), token.as_deref()) {
            Ok(_) => {
                self.stop_tick();
                self.state.borrow_mut().pending_tx = None;
                self.show_strip("ok", "Display settings kept and saved.");
                self.refresh();
                (self.on_state_changed)();
            }
            Err(e) => {
                self.show_strip("stop", &format!("Failed to save display settings: {e:#}"));
                self.refresh();
                (self.on_state_changed)();
            }
        }
    }

    pub fn revert_pending(self: &Rc<Self>) {
        if self.shooting.get() {
            return;
        }
        let token = self
            .state
            .borrow()
            .pending_tx
            .as_ref()
            .map(|t| t.token.clone());
        let backend = match detect_backend() {
            Ok(b) => b,
            Err(e) => {
                self.show_strip("stop", &format!("{e:#}"));
                return;
            }
        };
        match guard::revert_transaction(backend.as_ref(), token.as_deref()) {
            Ok(_) => {
                self.stop_tick();
                self.state.borrow_mut().pending_tx = None;
                self.show_strip("caution", "Reverted display settings.");
                self.refresh();
                (self.on_state_changed)();
            }
            Err(e) => {
                self.show_strip("stop", &format!("Revert failed: {e:#}"));
                self.refresh();
                (self.on_state_changed)();
            }
        }
    }

    fn save_profile_from_entry(self: &Rc<Self>) {
        let name = self.profile_entry.text().trim().to_owned();
        if name.is_empty() {
            self.show_strip("caution", "Enter a profile name first.");
            return;
        }
        if self.shooting.get() {
            return;
        }
        let (draft, baseline) = {
            let st = self.state.borrow();
            (st.draft.clone(), st.baseline.clone())
        };
        let matches_live = draft.is_empty()
            || (draft.len() == baseline.len()
                && draft.iter().all(|d| {
                    baseline
                        .iter()
                        .find(|b| b.connector == d.connector)
                        .is_some_and(|b| b == d)
                }));
        let profile = if draft.is_empty() {
            profile_from_live(&name, &self.state.borrow().outputs)
        } else {
            DisplayProfile {
                name: name.clone(),
                outputs: draft,
            }
        };
        let mut cfg = match HardwareConfig::load_strict_default() {
            Ok(c) => c,
            Err(e) => {
                self.show_strip("stop", &format!("Failed to read hardware.toml: {e:#}"));
                return;
            }
        };
        cfg.upsert_profile(profile);
        if matches_live {
            cfg.displays.active_profile = Some(name.clone());
        } else if cfg.displays.active_profile.as_deref() == Some(name.as_str()) {
            cfg.displays.active_profile = None;
        }
        if let Err(e) = cfg.save() {
            self.show_strip("stop", &format!("Save profile failed: {e:#}"));
            return;
        }
        self.save_revealer.set_reveal_child(false);
        self.profile_entry.set_text("");
        self.state.borrow_mut().selected_profile = Some(name.clone());
        self.show_strip("ok", &format!("Saved profile '{name}'."));
        self.sync_external();
        (self.on_state_changed)();
    }

    fn apply_profile(self: &Rc<Self>, name: String) {
        let cfg = HardwareConfig::load();
        let Some(profile) = cfg.find_profile(&name) else {
            return;
        };
        let outputs = self.state.borrow().outputs.clone();
        let Some(mut rules) = resolve_profile_for_live(profile, &outputs) else {
            self.show_strip(
                "caution",
                &format!("Profile '{name}' does not match currently connected outputs."),
            );
            return;
        };
        // Reorder rules to match `st.outputs` visual order (y, x, name) so
        // profiles saved in CLI name order stay aligned with canvas slots.
        rules.sort_by_key(|r| {
            outputs
                .iter()
                .position(|o| r.connector.as_deref() == Some(o.name.as_str()))
                .unwrap_or(usize::MAX)
        });
        {
            let mut st = self.state.borrow_mut();
            st.draft = rules;
            st.selected_profile = Some(name.clone());
        }
        self.show_strip(
            "ok",
            &format!("Loaded '{name}' into draft. Click Apply & Test 15s."),
        );
        self.render();
    }

    pub fn trigger_identify(self: &Rc<Self>) {
        if let Some(src) = self.identify_src.borrow_mut().take() {
            src.remove();
        }
        self.state.borrow_mut().identify = true;
        let names: Vec<String> = self
            .state
            .borrow()
            .draft
            .iter()
            .enumerate()
            .map(|(i, r)| format!("[{}] {}", i + 1, r.display_id()))
            .collect();
        if !names.is_empty() {
            self.show_strip("ok", &format!("Outputs: {}", names.join("  ·  ")));
        }
        self.render();
        let w = Rc::downgrade(self);
        let src = glib::timeout_add_local_once(Duration::from_millis(2500), move || {
            if let Some(t) = w.upgrade() {
                t.identify_src.borrow_mut().take();
                t.state.borrow_mut().identify = false;
                t.render();
            }
        });
        *self.identify_src.borrow_mut() = Some(src);
    }

    fn sync_revert_timer(self: &Rc<Self>) {
        let active = self
            .state
            .borrow()
            .pending_tx
            .as_ref()
            .is_some_and(|tx| tx.secs_left() > 0);
        self.revert_pending.set(active);
        if active {
            if self.tick_src.borrow().is_none() {
                let w = Rc::downgrade(self);
                let src = glib::timeout_add_local(Duration::from_millis(250), move || {
                    let Some(t) = w.upgrade() else {
                        return glib::ControlFlow::Break;
                    };
                    let prev_tx = t.state.borrow().pending_tx.clone();
                    let live = PendingDisplayTx::load().filter(|tx| tx.secs_left() > 0);
                    if let Some(tx) = live {
                        t.state.borrow_mut().pending_tx = Some(tx);
                        t.render_rollback();
                        (t.on_state_changed)();
                        glib::ControlFlow::Continue
                    } else {
                        t.tick_src.borrow_mut().take();
                        t.revert_pending.set(false);
                        let expired = prev_tx
                            .as_ref()
                            .is_some_and(|p| now_epoch_ms() >= p.deadline_epoch_ms);
                        {
                            let mut st = t.state.borrow_mut();
                            st.pending_tx = None;
                            if expired && let Some(prev) = prev_tx {
                                st.draft = prev.snapshot;
                                st.selected_profile = None;
                            }
                        }
                        if expired {
                            t.show_strip("caution", "Display changes reverted after timeout.");
                            t.sync_external();
                            (t.on_state_changed)();
                            let w2 = Rc::downgrade(&t);
                            glib::timeout_add_local_once(Duration::from_millis(450), move || {
                                if let Some(t2) = w2.upgrade() {
                                    t2.refresh();
                                    (t2.on_state_changed)();
                                }
                            });
                        } else {
                            t.refresh();
                            (t.on_state_changed)();
                        }
                        glib::ControlFlow::Break
                    }
                });
                *self.tick_src.borrow_mut() = Some(src);
            }
        } else {
            self.stop_tick();
        }
    }

    fn stop_tick(&self) {
        if let Some(src) = self.tick_src.borrow_mut().take() {
            src.remove();
        }
        self.revert_pending.set(false);
    }

    fn show_strip(&self, kind: &str, msg: &str) {
        self.status_strip.remove_css_class("caution");
        self.status_strip.remove_css_class("stop");
        match kind {
            "caution" => self.status_strip.add_css_class("caution"),
            "stop" => self.status_strip.add_css_class("stop"),
            _ => {}
        }
        self.status_strip.set_text(msg);
        self.status_strip.set_visible(true);
    }

    fn render_rollback(&self) {
        let st = self.state.borrow();
        if let Some(tx) = st.pending_tx.as_ref().filter(|t| t.secs_left() > 0) {
            self.rollback_box.set_visible(true);
            self.rb_title.set_text(&format!(
                "Keep these display settings? ({}s left)",
                tx.secs_left()
            ));
            let pid = tx
                .guard_pid
                .map(|p| format!("watchdog PID {p}"))
                .unwrap_or_else(|| "watchdog armed".into());
            self.rb_meta.set_text(&format!(
                "{} · {pid} · zero disk writes until Keep",
                tx.summary
            ));
            self.rb_bar.queue_draw();
        } else {
            self.rollback_box.set_visible(false);
        }
    }

    fn render(self: &Rc<Self>) {
        self.render_rollback();

        let (
            outputs,
            baseline,
            draft,
            pins,
            sel,
            identify,
            profiles,
            active_prof,
            auto_sw,
            conf_hint,
            vrr_od,
            hdr,
            comp,
        ) = {
            let st = self.state.borrow();
            (
                st.outputs.clone(),
                st.baseline.clone(),
                st.draft.clone(),
                st.pins.clone(),
                st.selected,
                st.identify,
                st.profiles.clone(),
                st.selected_profile
                    .clone()
                    .or_else(|| st.active_profile.clone()),
                st.auto_switch,
                st.conflict_hint.clone(),
                st.vrr_on_demand,
                st.hdr_supported,
                st.compositor_label.clone(),
            )
        };
        self.syncing.set(true);

        // Rebuild profile pills
        clear(&self.profile_pills);
        for p in &profiles {
            let btn = gtk::Button::new();
            btn.add_css_class("profile-pill");
            btn.set_focus_on_click(false);
            let is_active = active_prof.as_deref() == Some(p.name.as_str());
            if is_active {
                btn.add_css_class("active");
            }
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.set_size_request(6, 6);
            dot.set_valign(gtk::Align::Center);
            dot.add_css_class("profile-dot");
            if is_active {
                dot.add_css_class("active");
            }
            row.append(&dot);
            row.append(&label(&p.name, &[]));
            btn.set_child(Some(&row));
            let name = p.name.clone();
            let w = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    t.apply_profile(name.clone());
                }
            });
            self.profile_pills.append(&btn);
        }
        self.auto_switch.set_active(auto_sw);

        if let Some(hint) = conf_hint
            && !self.status_strip.is_visible()
        {
            self.show_strip("caution", &hint);
        }

        let pending_diff: Vec<bool> = draft
            .iter()
            .map(|r| {
                baseline
                    .iter()
                    .find(|b| b.connector == r.connector)
                    .is_some_and(|b| b != r)
            })
            .collect();
        let has_diff = pending_diff.iter().any(|&d| d);
        self.apply_btn.set_sensitive(
            has_diff || self.state.borrow().pending_tx.is_none() && !draft.is_empty(),
        );

        self.canvas
            .update(&outputs, &draft, &pins, Some(sel), &pending_diff, identify);

        if let Some(rule) = draft.get(sel) {
            let info = outputs
                .iter()
                .find(|o| rule.connector.as_deref() == Some(o.name.as_str()));
            self.insp_title.set_text(&rule.display_id());
            let sub = match (
                clean_edid(rule.make.as_deref()),
                clean_edid(rule.model.as_deref()),
                rule.serial.as_deref(),
            ) {
                (Some(mk), Some(md), Some(ser)) => format!("{mk} {md} · S/N {ser}"),
                (Some(mk), Some(md), None) => format!("{mk} {md}"),
                _ => "EDID: Unknown (KVM fallback: matched by connector)".into(),
            };
            self.insp_sub.set_text(&sub);
            self.enabled_switch.set_active(rule.enabled);

            // Modes dropdown
            let mut specs: Vec<String> = Vec::new();
            let mut labels: Vec<String> = Vec::new();
            if let Some(inf) = info {
                for m in &inf.modes {
                    let s = m.format_kdl();
                    if !specs.contains(&s) {
                        let mut tag = format!(
                            "{}x{} @ {:.2}Hz",
                            m.width,
                            m.height,
                            m.refresh_mhz as f64 / 1000.0
                        );
                        if m.preferred {
                            tag.push_str(" (pref)");
                        }
                        if m.current {
                            tag.push_str(" *");
                        }
                        specs.push(s);
                        labels.push(tag);
                    }
                }
            }
            if let Some(cur) = &rule.mode
                && !specs.contains(cur)
            {
                specs.insert(0, cur.clone());
                labels.insert(0, cur.clone());
            }
            let str_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            let model = gtk::StringList::new(&str_refs);
            self.mode_dropdown.set_model(Some(&model));
            if let Some(cur) = &rule.mode
                && let Some(pos) = specs.iter().position(|s| s == cur)
            {
                self.mode_dropdown.set_selected(pos as u32);
            }
            self.state.borrow_mut().mode_specs = specs;
            self.mode_dropdown.set_sensitive(rule.enabled);

            let cur_scale = rule.scale.unwrap_or(1.0);
            for &(s, ref btn) in &self.scale_btns {
                btn.set_sensitive(rule.enabled);
                if (cur_scale - s).abs() < 0.01 {
                    btn.add_css_class("active");
                } else {
                    btn.remove_css_class("active");
                }
            }
            for &(tr, ref btn) in &self.transform_btns {
                btn.set_sensitive(rule.enabled);
                if rule.transform == tr {
                    btn.add_css_class("active");
                } else {
                    btn.remove_css_class("active");
                }
            }

            let vrr_supported = info.is_some_and(|o| o.vrr_supported);
            self.vrr_row.set_tooltip_text(Some(if vrr_supported {
                "Variable Refresh Rate"
            } else {
                "VRR is not supported by this output"
            }));
            for &(v, ref btn) in &self.vrr_btns {
                let allowed = vrr_supported && (v != VrrMode::OnDemand || vrr_od);
                btn.set_sensitive(rule.enabled && allowed);
                if rule.vrr == v {
                    btn.add_css_class("active");
                } else {
                    btn.remove_css_class("active");
                }
            }

            let pos = rule.position.unwrap_or([0, 0]);
            self.pos_x.set_value(pos[0] as f64);
            self.pos_y.set_value(pos[1] as f64);
            self.pos_x.set_sensitive(rule.enabled);
            self.pos_y.set_sensitive(rule.enabled);

            self.color_val.set_text(&if hdr {
                "HDR capable".into()
            } else {
                format!("8-bit SDR ({comp}: no HDR IPC)")
            });
        } else {
            self.insp_title.set_text("No output");
            self.insp_sub.set_text("No compositor outputs connected");
        }

        self.syncing.set(false);
    }
}

fn summarize_diff(before: &[OutputRule], after: &[OutputRule]) -> String {
    let mut parts = Vec::new();
    for a in after {
        let name = a.display_id();
        let Some(b) = before.iter().find(|b| b.connector == a.connector) else {
            parts.push(format!("{name} added"));
            continue;
        };
        if a.enabled != b.enabled {
            parts.push(format!("{name} {}", if a.enabled { "on" } else { "off" }));
        }
        if a.mode != b.mode
            && let Some(m) = &a.mode
        {
            parts.push(format!("{name} {m}"));
        }
        if a.scale != b.scale
            && let Some(s) = a.scale
        {
            parts.push(format!("{name} {}x", fmt_num(s)));
        }
        if a.position != b.position
            && let Some([x, y]) = a.position
        {
            parts.push(format!("{name} ({x},{y})"));
        }
        if a.transform != b.transform {
            parts.push(format!("{name} {}", a.transform.kdl_name()));
        }
        if a.vrr != b.vrr {
            parts.push(format!("{name} VRR {}", a.vrr.as_str()));
        }
    }
    if parts.is_empty() {
        "Apply display layout".into()
    } else {
        parts.join(", ")
    }
}

fn spawn_detached(prog: &str, args: &[&str]) {
    let mut cmd = Command::new(prog);
    cmd.args(args)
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

//! Input tab: keyboard XKB/repeat settings with live cadence tester, pointer
//! acceleration curve, touchpad controls, focus policy, and conflict banner.

use crate::theme_tab::{seg_button, seg_row};
use bar_anchor::palette::{self, Palette};
use bar_anchor::widgets::label;
use depot_hw::detect_backend;
use depot_hw::input_probe::{ProbedInputs, probe_inputs};
use depot_hw::model::{
    AccelProfile, ClickMethod, HardwareConfig, InputConfig, TrackLayout, fmt_num,
};
use depot_hw::status::HwBarStatus;
use gtk::{cairo, glib, prelude::*};
use std::cell::{Cell, RefCell};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PointerDevice {
    Mouse,
    Touchpad,
    Trackpoint,
}

struct InputState {
    draft: InputConfig,
    probed: ProbedInputs,
    device: PointerDevice,
    conflicts_count: usize,
    conflict_detail: Option<String>,
    last_press: Option<Instant>,
    press_gaps_ms: Vec<f64>,
}

pub struct InputTab {
    pub root: gtk::Box,
    status_strip: gtk::Label,
    kb_sub: gtk::Label,
    layout_entry: gtk::Entry,
    options_entry: gtk::Entry,
    delay_val: gtk::Label,
    delay_scale: gtk::Scale,
    rate_val: gtk::Label,
    rate_scale: gtk::Scale,
    numlock_switch: gtk::Switch,
    track_global_btn: gtk::Button,
    track_win_btn: gtk::Button,
    repeat_entry: gtk::Entry,
    cadence_area: gtk::DrawingArea,
    dev_mouse_btn: gtk::Button,
    dev_tp_btn: gtk::Button,
    dev_tpk_btn: gtk::Button,
    ptr_note: gtk::Label,
    accel_adapt_btn: gtk::Button,
    accel_flat_btn: gtk::Button,
    speed_val: gtk::Label,
    speed_scale: gtk::Scale,
    curve_area: gtk::DrawingArea,
    natural_switch: gtk::Switch,
    left_switch: gtk::Switch,
    mid_switch: gtk::Switch,
    tp_only_box: gtk::Box,
    tap_switch: gtk::Switch,
    dwt_switch: gtk::Switch,
    click_btns: Vec<(ClickMethod, gtk::Button)>,
    ffm_switch: gtk::Switch,
    scroll_btns: Vec<(Option<u8>, gtk::Button)>,
    warp_switch: gtk::Switch,
    state: Rc<RefCell<InputState>>,
    syncing: Cell<bool>,
    shooting: Cell<bool>,
    on_state_changed: Rc<dyn Fn()>,
}

impl InputTab {
    pub fn new(shot: bool, on_state_changed: impl Fn() + 'static) -> Rc<Self> {
        let cfg = HardwareConfig::load();
        let initial_draft = load_initial_input(&cfg);
        let probed = probe_inputs();
        let state = Rc::new(RefCell::new(InputState {
            draft: initial_draft,
            probed,
            device: PointerDevice::Mouse,
            conflicts_count: 0,
            conflict_detail: None,
            last_press: None,
            press_gaps_ms: Vec::new(),
        }));

        let status_strip = label("Checking compositor input include...", &["status-strip"]);
        status_strip.set_wrap(true);
        status_strip.set_max_width_chars(1);

        let cols = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        cols.set_homogeneous(true);

        // Left tile: KEYBOARD
        let kb = gtk::Box::new(gtk::Orientation::Vertical, 8);
        kb.add_css_class("tile");
        let kb_head = gtk::Box::new(gtk::Orientation::Vertical, 2);
        kb_head.append(&label("KEYBOARD", &["section"]));
        let kb_sub = label("", &["tile-sub"]);
        kb_sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
        kb_head.append(&kb_sub);
        kb.append(&kb_head);

        let xkb_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let layout_col = gtk::Box::new(gtk::Orientation::Vertical, 3);
        layout_col.set_hexpand(false);
        let layout_lbl = label("Layout", &["field-label"]);
        let layout_entry = gtk::Entry::new();
        layout_entry.add_css_class("compact-entry");
        layout_entry.set_placeholder_text(Some("us"));
        layout_entry.set_width_chars(4);
        layout_entry.set_max_width_chars(6);
        layout_col.append(&layout_lbl);
        layout_col.append(&layout_entry);
        let opt_col = gtk::Box::new(gtk::Orientation::Vertical, 3);
        opt_col.set_hexpand(true);
        let opt_lbl = label("XKB options", &["field-label"]);
        let options_entry = gtk::Entry::new();
        options_entry.add_css_class("compact-entry");
        options_entry.set_placeholder_text(Some("ctrl:nocaps"));
        options_entry.set_width_chars(10);
        opt_col.append(&opt_lbl);
        opt_col.append(&options_entry);
        xkb_row.append(&layout_col);
        xkb_row.append(&opt_col);
        kb.append(&xkb_row);

        let delay_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let delay_lbl = label("Repeat delay", &["field-label"]);
        delay_lbl.set_hexpand(true);
        let delay_val = label("300 ms", &["field-val"]);
        delay_hdr.append(&delay_lbl);
        delay_hdr.append(&delay_val);
        let delay_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 100.0, 1000.0, 10.0);
        delay_scale.set_draw_value(false);
        delay_scale.set_focus_on_click(false);
        kb.append(&delay_hdr);
        kb.append(&delay_scale);

        let rate_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let rate_lbl = label("Repeat rate", &["field-label"]);
        rate_lbl.set_hexpand(true);
        let rate_val = label("50 /s", &["field-val"]);
        rate_hdr.append(&rate_lbl);
        rate_hdr.append(&rate_val);
        let rate_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 5.0, 120.0, 1.0);
        rate_scale.set_draw_value(false);
        rate_scale.set_focus_on_click(false);
        kb.append(&rate_hdr);
        kb.append(&rate_scale);

        let (num_row, numlock_switch) = switch_row("NumLock on login");
        kb.append(&num_row);

        let (track_row, track_lbl, track_group) = seg_row("Track");
        track_lbl.set_tooltip_text(Some("Remember keyboard layout globally or per window"));
        let track_global_btn = seg_button("Global");
        let track_win_btn = seg_button("Window");
        track_group.append(&track_global_btn);
        track_group.append(&track_win_btn);
        kb.append(&track_row);

        let test_lbl = label("REPEAT TEST (hold a key)", &["field-label"]);
        let repeat_entry = gtk::Entry::new();
        repeat_entry.add_css_class("compact-entry");
        repeat_entry.set_placeholder_text(Some("Hold a key here to measure repeat..."));
        repeat_entry.set_width_chars(10);
        let cadence_area = gtk::DrawingArea::new();
        cadence_area.set_content_height(28);
        cadence_area.add_css_class("cadence-frame");
        let st_cad = state.clone();
        cadence_area.set_draw_func(move |_, cr, w, h| {
            draw_cadence(cr, w as f64, h as f64, &st_cad.borrow());
        });
        kb.append(&test_lbl);
        kb.append(&repeat_entry);
        kb.append(&cadence_area);

        // Right tile: POINTER & FOCUS
        let ptr = gtk::Box::new(gtk::Orientation::Vertical, 7);
        ptr.add_css_class("tile");
        let ptr_head = gtk::Box::new(gtk::Orientation::Vertical, 2);
        ptr_head.append(&label("POINTER & FOCUS", &["section"]));
        let ptr_sub = label("libinput curves & compositor focus policy", &["tile-sub"]);
        ptr_sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
        ptr_head.append(&ptr_sub);
        ptr.append(&ptr_head);

        let dev_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let dev_mouse_btn = gtk::Button::with_label("Mouse");
        dev_mouse_btn.add_css_class("dev-pill");
        dev_mouse_btn.set_focus_on_click(false);
        let dev_tp_btn = gtk::Button::with_label("Touchpad (0)");
        dev_tp_btn.add_css_class("dev-pill");
        dev_tp_btn.set_focus_on_click(false);
        let dev_tpk_btn = gtk::Button::with_label("Trackpoint");
        dev_tpk_btn.add_css_class("dev-pill");
        dev_tpk_btn.set_focus_on_click(false);
        dev_row.append(&dev_mouse_btn);
        dev_row.append(&dev_tp_btn);
        dev_row.append(&dev_tpk_btn);
        ptr.append(&dev_row);

        let ptr_note = label("", &["tile-sub"]);
        ptr_note.set_ellipsize(gtk::pango::EllipsizeMode::End);
        ptr.append(&ptr_note);

        let (accel_row, _, accel_group) = seg_row("Accel");
        let accel_adapt_btn = seg_button("Adaptive");
        let accel_flat_btn = seg_button("Flat");
        accel_group.append(&accel_adapt_btn);
        accel_group.append(&accel_flat_btn);
        ptr.append(&accel_row);

        let spd_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let spd_lbl = label("Pointer speed", &["field-label"]);
        spd_lbl.set_hexpand(true);
        let speed_val = label("0.00", &["field-val"]);
        spd_hdr.append(&spd_lbl);
        spd_hdr.append(&speed_val);
        let speed_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, -1.0, 1.0, 0.05);
        speed_scale.set_draw_value(false);
        speed_scale.set_focus_on_click(false);
        ptr.append(&spd_hdr);
        ptr.append(&speed_scale);

        let curve_area = gtk::DrawingArea::new();
        curve_area.set_content_height(54);
        curve_area.add_css_class("curve-frame");
        let st_curve = state.clone();
        curve_area.set_draw_func(move |_, cr, w, h| {
            draw_accel_curve(cr, w as f64, h as f64, &st_curve.borrow());
        });
        ptr.append(&curve_area);

        let (nat_row, natural_switch) = switch_row("Natural scroll");
        let (left_row, left_switch) = switch_row("Left-handed");
        let (mid_row, mid_switch) = switch_row("Middle emulation");
        ptr.append(&nat_row);
        ptr.append(&left_row);
        ptr.append(&mid_row);

        let tp_only_box = gtk::Box::new(gtk::Orientation::Vertical, 5);
        let (tap_row, tap_switch) = switch_row("Tap to click");
        let (dwt_row, dwt_switch) = switch_row("Disable while typing");
        let (click_row, _, click_group) = seg_row("Click");
        let mut click_btns = Vec::new();
        for (cm, text) in [
            (ClickMethod::Clickfinger, "Finger"),
            (ClickMethod::ButtonAreas, "Areas"),
            (ClickMethod::None, "None"),
        ] {
            let b = seg_button(text);
            click_group.append(&b);
            click_btns.push((cm, b));
        }
        tp_only_box.append(&tap_row);
        tp_only_box.append(&dwt_row);
        tp_only_box.append(&click_row);
        ptr.append(&tp_only_box);

        let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
        ptr.append(&sep);
        let (ffm_row, ffm_switch) = switch_row("Focus follows mouse");
        ptr.append(&ffm_row);

        let (scroll_row, _, scroll_group) = seg_row("Scroll");
        let mut scroll_btns = Vec::new();
        for (pct, text) in [
            (Some(0), "0%"),
            (Some(10), "10%"),
            (Some(25), "25%"),
            (None, "Any"),
        ] {
            let b = seg_button(text);
            scroll_group.append(&b);
            scroll_btns.push((pct, b));
        }
        ptr.append(&scroll_row);

        let (warp_row, warp_switch) = switch_row("Warp mouse to focus");
        ptr.append(&warp_row);

        let coupler_link = gtk::Button::with_label("Battery & pairing in Coupler ->");
        coupler_link.add_css_class("xlink-btn");
        coupler_link.set_focus_on_click(false);
        ptr.append(&coupler_link);

        cols.append(&kb);
        cols.append(&ptr);

        // Action row
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let revert_btn = gtk::Button::with_label("Revert changes");
        revert_btn.add_css_class("btn-ghost");
        revert_btn.set_focus_on_click(false);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        let apply_btn = gtk::Button::with_label("Validate & Apply");
        apply_btn.add_css_class("btn-primary");
        apply_btn.set_focus_on_click(false);
        actions.append(&revert_btn);
        actions.append(&spacer);
        actions.append(&apply_btn);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
        root.append(&status_strip);
        root.append(&cols);
        root.append(&actions);

        let this = Rc::new(Self {
            root,
            status_strip,
            kb_sub,
            layout_entry,
            options_entry,
            delay_val,
            delay_scale,
            rate_val,
            rate_scale,
            numlock_switch,
            track_global_btn,
            track_win_btn,
            repeat_entry,
            cadence_area,
            dev_mouse_btn,
            dev_tp_btn,
            dev_tpk_btn,
            ptr_note,
            accel_adapt_btn,
            accel_flat_btn,
            speed_val,
            speed_scale,
            curve_area,
            natural_switch,
            left_switch,
            mid_switch,
            tp_only_box,
            tap_switch,
            dwt_switch,
            click_btns,
            ffm_switch,
            scroll_btns,
            warp_switch,
            state,
            syncing: Cell::new(false),
            shooting: Cell::new(shot),
            on_state_changed: Rc::new(on_state_changed),
        });
        this.connect(revert_btn, apply_btn, coupler_link);
        this.refresh();
        this
    }

    fn connect(
        self: &Rc<Self>,
        revert_btn: gtk::Button,
        apply_btn: gtk::Button,
        coupler_link: gtk::Button,
    ) {
        let w = Rc::downgrade(self);
        self.layout_entry.connect_changed(move |e| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
            {
                t.state.borrow_mut().draft.keyboard.layout = e.text().to_string();
            }
        });
        let w = Rc::downgrade(self);
        self.options_entry.connect_changed(move |e| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
            {
                let v = e.text().trim().to_owned();
                t.state.borrow_mut().draft.keyboard.options = (!v.is_empty()).then_some(v);
            }
        });
        let w = Rc::downgrade(self);
        self.delay_scale.connect_value_changed(move |s| {
            if let Some(t) = w.upgrade() {
                let v = s.value().round() as u32;
                t.delay_val.set_text(&format!("{v} ms"));
                if !t.syncing.get() {
                    t.state.borrow_mut().draft.keyboard.repeat_delay = v;
                    t.cadence_area.queue_draw();
                }
            }
        });
        let w = Rc::downgrade(self);
        self.rate_scale.connect_value_changed(move |s| {
            if let Some(t) = w.upgrade() {
                let v = s.value().round() as u32;
                t.rate_val.set_text(&format!("{v} /s"));
                if !t.syncing.get() {
                    t.state.borrow_mut().draft.keyboard.repeat_rate = v;
                    t.cadence_area.queue_draw();
                }
            }
        });
        let w = Rc::downgrade(self);
        self.numlock_switch.connect_state_set(move |_, active| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
            {
                t.state.borrow_mut().draft.keyboard.numlock = active;
            }
            glib::Propagation::Proceed
        });
        let w = Rc::downgrade(self);
        self.track_global_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.state.borrow_mut().draft.keyboard.track_layout = TrackLayout::Global;
                t.render();
            }
        });
        let w = Rc::downgrade(self);
        self.track_win_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.state.borrow_mut().draft.keyboard.track_layout = TrackLayout::Window;
                t.render();
            }
        });

        // Live Repeat Test key event cadence capture
        let kctrl = gtk::EventControllerKey::new();
        let st_k = self.state.clone();
        let cad_k = self.cadence_area.clone();
        kctrl.connect_key_pressed(move |_, _, _, _| {
            let now = Instant::now();
            let mut st = st_k.borrow_mut();
            if let Some(prev) = st.last_press {
                let gap = now.duration_since(prev).as_secs_f64() * 1000.0;
                if gap <= 1200.0 {
                    st.press_gaps_ms.push(gap);
                    if st.press_gaps_ms.len() > 14 {
                        st.press_gaps_ms.remove(0);
                    }
                } else {
                    st.press_gaps_ms.clear();
                }
            } else {
                st.press_gaps_ms.clear();
            }
            st.last_press = Some(now);
            drop(st);
            cad_k.queue_draw();
            glib::Propagation::Proceed
        });
        self.repeat_entry.add_controller(kctrl);

        for (dev, btn) in [
            (PointerDevice::Mouse, &self.dev_mouse_btn),
            (PointerDevice::Touchpad, &self.dev_tp_btn),
            (PointerDevice::Trackpoint, &self.dev_tpk_btn),
        ] {
            let w = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    t.state.borrow_mut().device = dev;
                    t.render();
                }
            });
        }

        let w = Rc::downgrade(self);
        self.accel_adapt_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.set_accel_profile(AccelProfile::Adaptive);
            }
        });
        let w = Rc::downgrade(self);
        self.accel_flat_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.set_accel_profile(AccelProfile::Flat);
            }
        });
        let w = Rc::downgrade(self);
        self.speed_scale.connect_value_changed(move |s| {
            if let Some(t) = w.upgrade() {
                let v = (s.value() * 20.0).round() / 20.0;
                t.speed_val.set_text(&format!("{v:+.2}"));
                if !t.syncing.get() {
                    let mut st = t.state.borrow_mut();
                    match st.device {
                        PointerDevice::Mouse => st.draft.mouse.accel_speed = v,
                        PointerDevice::Touchpad => st.draft.touchpad.accel_speed = v,
                        PointerDevice::Trackpoint => st.draft.trackpoint.accel_speed = v,
                    }
                    drop(st);
                    t.curve_area.queue_draw();
                }
            }
        });
        let w = Rc::downgrade(self);
        self.natural_switch.connect_state_set(move |_, active| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
            {
                let mut st = t.state.borrow_mut();
                match st.device {
                    PointerDevice::Mouse => st.draft.mouse.natural_scroll = active,
                    PointerDevice::Touchpad => st.draft.touchpad.natural_scroll = active,
                    PointerDevice::Trackpoint => st.draft.trackpoint.natural_scroll = active,
                }
            }
            glib::Propagation::Proceed
        });
        let w = Rc::downgrade(self);
        self.left_switch.connect_state_set(move |_, active| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
            {
                let mut st = t.state.borrow_mut();
                match st.device {
                    PointerDevice::Mouse => st.draft.mouse.left_handed = active,
                    PointerDevice::Touchpad => st.draft.touchpad.left_handed = active,
                    PointerDevice::Trackpoint => st.draft.trackpoint.left_handed = active,
                }
            }
            glib::Propagation::Proceed
        });
        let w = Rc::downgrade(self);
        self.mid_switch.connect_state_set(move |_, active| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
            {
                let mut st = t.state.borrow_mut();
                match st.device {
                    PointerDevice::Mouse => st.draft.mouse.middle_emulation = active,
                    PointerDevice::Touchpad => st.draft.touchpad.middle_emulation = active,
                    PointerDevice::Trackpoint => st.draft.trackpoint.middle_emulation = active,
                }
            }
            glib::Propagation::Proceed
        });
        let w = Rc::downgrade(self);
        self.tap_switch.connect_state_set(move |_, active| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
            {
                t.state.borrow_mut().draft.touchpad.tap = active;
            }
            glib::Propagation::Proceed
        });
        let w = Rc::downgrade(self);
        self.dwt_switch.connect_state_set(move |_, active| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
            {
                t.state.borrow_mut().draft.touchpad.dwt = active;
            }
            glib::Propagation::Proceed
        });
        for &(cm, ref btn) in &self.click_btns {
            let w = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    t.state.borrow_mut().draft.touchpad.click_method = cm;
                    t.render();
                }
            });
        }
        let w = Rc::downgrade(self);
        self.ffm_switch.connect_state_set(move |_, active| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
            {
                t.state.borrow_mut().draft.focus.focus_follows_mouse = active;
                t.render();
            }
            glib::Propagation::Proceed
        });
        for &(pct, ref btn) in &self.scroll_btns {
            let w = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    t.state.borrow_mut().draft.focus.max_scroll_amount_pct = pct;
                    t.render();
                }
            });
        }
        let w = Rc::downgrade(self);
        self.warp_switch.connect_state_set(move |_, active| {
            if let Some(t) = w.upgrade()
                && !t.syncing.get()
            {
                t.state.borrow_mut().draft.focus.warp_mouse_to_focus = active;
            }
            glib::Propagation::Proceed
        });

        coupler_link.connect_clicked(|_| spawn_detached("coupler", &["toggle"]));
        let w = Rc::downgrade(self);
        revert_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.refresh();
                t.set_strip("ok", "Reverted input draft to saved hardware.toml.");
            }
        });
        let w = Rc::downgrade(self);
        apply_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.apply();
            }
        });
    }

    fn set_accel_profile(self: &Rc<Self>, profile: AccelProfile) {
        let mut st = self.state.borrow_mut();
        match st.device {
            PointerDevice::Mouse => st.draft.mouse.accel_profile = profile,
            PointerDevice::Touchpad => st.draft.touchpad.accel_profile = profile,
            PointerDevice::Trackpoint => st.draft.trackpoint.accel_profile = profile,
        }
        drop(st);
        self.render();
    }

    pub fn has_alert(&self) -> bool {
        self.state.borrow().conflicts_count > 0
    }

    pub fn refresh(&self) {
        self.refresh_inner(true);
    }

    pub fn sync_external(&self) {
        self.refresh_inner(false);
    }

    fn refresh_inner(&self, reset_draft: bool) {
        let cfg = HardwareConfig::load();
        let probed = probe_inputs();
        let conflicts = detect_backend()
            .ok()
            .map(|b| {
                b.detect_conflicts()
                    .into_iter()
                    .filter(|c| c.key == "input" || c.key.contains("input"))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let first_conflict = conflicts.first().map(|c| {
            if c.line > 0 {
                format!("{}:{} - {}", c.file.display(), c.line, c.detail)
            } else {
                format!("{} - {}", c.key, c.detail)
            }
        });
        {
            let mut st = self.state.borrow_mut();
            if reset_draft {
                st.draft = load_initial_input(&cfg);
            }
            st.probed = probed;
            st.conflicts_count = conflicts.len();
            st.conflict_detail = first_conflict.clone();
        }
        if let Some(detail) = first_conflict {
            self.set_strip("caution", &format!("Config conflict: {detail}"));
        } else if reset_draft {
            self.set_strip("ok", "Compositor input include clean (no conflicts).");
        }
        self.render_inner(reset_draft);
    }

    pub fn redraw_charts(&self) {
        self.cadence_area.queue_draw();
        self.curve_area.queue_draw();
    }

    fn apply(self: &Rc<Self>) {
        if self.shooting.get() {
            return;
        }
        let mut cfg = match HardwareConfig::load_strict_default() {
            Ok(c) => c,
            Err(e) => {
                self.set_strip("stop", &format!("Failed to read hardware.toml: {e:#}"));
                return;
            }
        };
        cfg.input = Some(self.state.borrow().draft.clone());
        cfg.sanitize();
        let backend = match detect_backend() {
            Ok(b) => b,
            Err(e) => {
                self.set_strip("stop", &format!("{e:#}"));
                return;
            }
        };
        if let Err(e) = backend.apply_input_live(cfg.input.as_ref().expect("input set")) {
            let _ = HwBarStatus::update(|st| st.validation_error = Some(e.to_string()));
            self.set_strip("stop", &format!("Validation failed: {e:#}"));
            (self.on_state_changed)();
            return;
        }
        if let Err(e) = cfg.save() {
            self.set_strip(
                "stop",
                &format!("Applied live, but failed saving hardware.toml: {e:#}"),
            );
            return;
        }
        let conflicts = depot_hw::backend::active_conflicts(backend.as_ref(), &cfg);
        let _ = HwBarStatus::update(|st| {
            st.validation_error = None;
            st.conflict_summary = conflicts
                .first()
                .map(|c| format!("{}: {}", c.key, c.detail));
        });
        self.set_strip("ok", "Validated, written to niri-input.kdl, and reloaded.");
        (self.on_state_changed)();
    }

    fn set_strip(&self, kind: &str, msg: &str) {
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

    fn render(&self) {
        self.render_inner(false);
    }

    fn render_inner(&self, force_entries: bool) {
        let (draft, probed, device) = {
            let st = self.state.borrow();
            (st.draft.clone(), st.probed.clone(), st.device)
        };
        self.syncing.set(true);

        let kb_names = if probed.keyboards.is_empty() {
            "No keyboard detected in sysfs".to_owned()
        } else {
            probed
                .keyboards
                .iter()
                .map(|d| d.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        self.kb_sub.set_text(&kb_names);
        if (force_entries || !entry_has_focus(&self.layout_entry))
            && self.layout_entry.text().as_str() != draft.keyboard.layout
        {
            self.layout_entry.set_text(&draft.keyboard.layout);
        }
        let opts_text = draft.keyboard.options.as_deref().unwrap_or("");
        if (force_entries || !entry_has_focus(&self.options_entry))
            && self.options_entry.text().as_str() != opts_text
        {
            self.options_entry.set_text(opts_text);
        }
        self.delay_scale
            .set_value(draft.keyboard.repeat_delay as f64);
        self.delay_val
            .set_text(&format!("{} ms", draft.keyboard.repeat_delay));
        self.rate_scale.set_value(draft.keyboard.repeat_rate as f64);
        self.rate_val
            .set_text(&format!("{} /s", draft.keyboard.repeat_rate));
        self.numlock_switch.set_active(draft.keyboard.numlock);
        set_active(
            &self.track_global_btn,
            draft.keyboard.track_layout == TrackLayout::Global,
        );
        set_active(
            &self.track_win_btn,
            draft.keyboard.track_layout == TrackLayout::Window,
        );

        self.dev_tp_btn
            .set_label(&format!("Touchpad ({})", probed.touchpads.len()));
        set_active(&self.dev_mouse_btn, device == PointerDevice::Mouse);
        set_active(&self.dev_tp_btn, device == PointerDevice::Touchpad);
        set_active(&self.dev_tpk_btn, device == PointerDevice::Trackpoint);

        let (prof, speed, nat, left, mid, note) = match device {
            PointerDevice::Mouse => {
                let m = &draft.mouse;
                let n = if probed.mice.is_empty() {
                    "No mouse detected in sysfs".to_owned()
                } else {
                    probed.mice[0].name.clone()
                };
                (
                    m.accel_profile,
                    m.accel_speed,
                    m.natural_scroll,
                    m.left_handed,
                    m.middle_emulation,
                    n,
                )
            }
            PointerDevice::Touchpad => {
                let t = &draft.touchpad;
                let n = if probed.touchpads.is_empty() {
                    "No touchpad detected; saved values apply on connect".to_owned()
                } else {
                    probed.touchpads[0].name.clone()
                };
                (
                    t.accel_profile,
                    t.accel_speed,
                    t.natural_scroll,
                    t.left_handed,
                    t.middle_emulation,
                    n,
                )
            }
            PointerDevice::Trackpoint => {
                let p = &draft.trackpoint;
                let n = if probed.trackpoints.is_empty() {
                    "No trackpoint detected; saved values apply on connect".to_owned()
                } else {
                    probed.trackpoints[0].name.clone()
                };
                (
                    p.accel_profile,
                    p.accel_speed,
                    p.natural_scroll,
                    p.left_handed,
                    p.middle_emulation,
                    n,
                )
            }
        };
        self.ptr_note.set_text(&note);
        set_active(&self.accel_adapt_btn, prof == AccelProfile::Adaptive);
        set_active(&self.accel_flat_btn, prof == AccelProfile::Flat);
        self.speed_scale.set_value(speed);
        self.speed_val.set_text(&format!("{speed:+.2}"));
        self.natural_switch.set_active(nat);
        self.left_switch.set_active(left);
        self.mid_switch.set_active(mid);

        self.tp_only_box
            .set_visible(device == PointerDevice::Touchpad);
        self.tap_switch.set_active(draft.touchpad.tap);
        self.dwt_switch.set_active(draft.touchpad.dwt);
        for &(cm, ref b) in &self.click_btns {
            set_active(b, draft.touchpad.click_method == cm);
        }

        self.ffm_switch.set_active(draft.focus.focus_follows_mouse);
        for &(pct, ref b) in &self.scroll_btns {
            b.set_sensitive(draft.focus.focus_follows_mouse);
            set_active(b, draft.focus.max_scroll_amount_pct == pct);
        }
        self.warp_switch.set_active(draft.focus.warp_mouse_to_focus);

        self.syncing.set(false);
        self.cadence_area.queue_draw();
        self.curve_area.queue_draw();
    }
}

fn load_initial_input(cfg: &HardwareConfig) -> InputConfig {
    let backend = detect_backend().ok();
    cfg.resolve_input(backend.as_deref())
}

fn entry_has_focus(entry: &gtk::Entry) -> bool {
    let Some(root) = entry.root().and_then(|r| r.downcast::<gtk::Window>().ok()) else {
        return entry.has_focus();
    };
    let Some(focus) = gtk::prelude::GtkWindowExt::focus(&root) else {
        return false;
    };
    focus == *entry.upcast_ref::<gtk::Widget>() || focus.is_ancestor(entry)
}

fn set_active(btn: &gtk::Button, on: bool) {
    if on {
        btn.add_css_class("active");
    } else {
        btn.remove_css_class("active");
    }
}

fn switch_row(title: &str) -> (gtk::Box, gtk::Switch) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let lbl = label(title, &["field-label"]);
    lbl.set_hexpand(true);
    lbl.set_valign(gtk::Align::Center);
    let sw = gtk::Switch::new();
    sw.set_focus_on_click(false);
    sw.set_valign(gtk::Align::Center);
    row.append(&lbl);
    row.append(&sw);
    (row, sw)
}

fn rgba(cr: &cairo::Context, c: (u8, u8, u8), a: f64) {
    cr.set_source_rgba(
        c.0 as f64 / 255.0,
        c.1 as f64 / 255.0,
        c.2 as f64 / 255.0,
        a,
    );
}

fn draw_cadence(cr: &cairo::Context, w: f64, h: f64, st: &InputState) {
    let p = Palette::for_theme(palette::active_theme());
    rgba(cr, p.well, 1.0);
    cr.rectangle(0.0, 0.0, w, h);
    let _ = cr.fill();
    rgba(cr, p.border, 0.85);
    cr.set_line_width(1.0);
    cr.rectangle(0.5, 0.5, w - 1.0, h - 1.0);
    let _ = cr.stroke();

    // Baseline ruler showing configured delay window + repeat pulses
    let delay_ms = st.draft.keyboard.repeat_delay as f64;
    let rate = st.draft.keyboard.repeat_rate.max(1) as f64;
    let interval_ms = 1000.0 / rate;
    let window_ms = (delay_ms + interval_ms * 12.0).max(500.0);
    let pad = 8.0;
    let usable_w = (w - pad * 2.0).max(20.0);
    let delay_w = (delay_ms / window_ms * usable_w).min(usable_w * 0.72);

    rgba(cr, p.caution, 0.25);
    cr.rectangle(pad, 6.0, delay_w, 5.0);
    let _ = cr.fill();
    let mut t = delay_ms;
    rgba(cr, p.accent, 0.9);
    while t <= window_ms {
        let x = pad + (t / window_ms) * usable_w;
        cr.rectangle(x, 5.0, 1.8, 7.0);
        let _ = cr.fill();
        t += interval_ms;
    }

    // Caption with live measured rate if keys were held
    cr.select_font_face(
        "monospace",
        cairo::FontSlant::Normal,
        cairo::FontWeight::Normal,
    );
    cr.set_font_size(8.8);
    rgba(cr, p.dim, 1.0);
    let info = if st.press_gaps_ms.len() >= 2 {
        let avg: f64 = st.press_gaps_ms.iter().sum::<f64>() / st.press_gaps_ms.len() as f64;
        let hz = if avg > 0.0 { 1000.0 / avg } else { 0.0 };
        format!("measured: {:.1} /s ({:.0} ms gap)", hz, avg)
    } else {
        format!(
            "target: {} ms delay, {} /s ({:.1} ms gap)",
            delay_ms as u32, rate as u32, interval_ms
        )
    };
    cr.move_to(pad, h - 5.0);
    let _ = cr.show_text(&info);
}

fn draw_accel_curve(cr: &cairo::Context, w: f64, h: f64, st: &InputState) {
    let p = Palette::for_theme(palette::active_theme());
    rgba(cr, p.well, 1.0);
    cr.rectangle(0.0, 0.0, w, h);
    let _ = cr.fill();
    rgba(cr, p.border, 0.85);
    cr.set_line_width(1.0);
    cr.rectangle(0.5, 0.5, w - 1.0, h - 1.0);
    let _ = cr.stroke();

    let (prof, speed) = match st.device {
        PointerDevice::Mouse => (st.draft.mouse.accel_profile, st.draft.mouse.accel_speed),
        PointerDevice::Touchpad => (
            st.draft.touchpad.accel_profile,
            st.draft.touchpad.accel_speed,
        ),
        PointerDevice::Trackpoint => (
            st.draft.trackpoint.accel_profile,
            st.draft.trackpoint.accel_speed,
        ),
    };
    let gain = 0.55 + (speed + 1.0) * 0.5; // 0.55 .. 1.55 visual scaling

    let pad_l = 8.0;
    let pad_r = 8.0;
    let pad_t = 8.0;
    let pad_b = 14.0;
    let gw = (w - pad_l - pad_r).max(20.0);
    let gh = (h - pad_t - pad_b).max(16.0);

    // Subtle grid line
    rgba(cr, p.border, 0.45);
    cr.move_to(pad_l, pad_t + gh * 0.5);
    cr.line_to(pad_l + gw, pad_t + gh * 0.5);
    let _ = cr.stroke();

    // Dashed linear baseline reference
    cr.save().ok();
    cr.set_dash(&[3.0, 3.0], 0.0);
    rgba(cr, p.dim, 0.45);
    cr.set_line_width(1.0);
    cr.move_to(pad_l, pad_t + gh);
    cr.line_to(pad_l + gw, pad_t + gh * 0.35);
    let _ = cr.stroke();
    cr.restore().ok();

    // Active acceleration curve
    rgba(cr, p.accent, 1.0);
    cr.set_line_width(1.8);
    let steps = 28;
    for i in 0..=steps {
        let u = i as f64 / steps as f64;
        let out = match prof {
            AccelProfile::Flat => (u * gain * 0.65).clamp(0.0, 1.0),
            AccelProfile::Adaptive => {
                // Smooth libinput-style ramp: gentle precision low, rising knee mid/high.
                let y = if u < 0.25 {
                    u * 0.55
                } else {
                    0.25 * 0.55 + (u - 0.25).powf(1.42) * 1.15
                };
                (y * gain).clamp(0.0, 1.0)
            }
        };
        let x = pad_l + u * gw;
        let y = pad_t + gh * (1.0 - out);
        if i == 0 {
            cr.move_to(x, y);
        } else {
            cr.line_to(x, y);
        }
    }
    let _ = cr.stroke();

    cr.select_font_face(
        "monospace",
        cairo::FontSlant::Normal,
        cairo::FontWeight::Normal,
    );
    cr.set_font_size(8.5);
    rgba(cr, p.dim, 1.0);
    let tag = format!("{} · speed {}", prof.as_str(), fmt_num(speed));
    cr.move_to(pad_l, h - 4.0);
    let _ = cr.show_text(&tag);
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

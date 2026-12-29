//! Reusable Lamproom UI kit adapted from Tablet `v0.6.1` (`k-*` classes over
//! `@ba_*` tokens) for `PortalsTab` and all Layer-Shell portal modals.

use bar_anchor::widgets;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

mod wrap_imp {
    use super::*;

    #[derive(Default)]
    pub struct WrapLayout {
        pub col_gap: Cell<i32>,
        pub row_gap: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WrapLayout {
        const NAME: &'static str = "DepotWrapLayout";
        type Type = super::WrapLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for WrapLayout {}

    impl LayoutManagerImpl for WrapLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let col_gap = self.col_gap.get();
            let row_gap = self.row_gap.get();
            let mut max_child_w = 0;
            let mut sum_w = 0;
            let mut items = Vec::new();
            let mut child = widget.first_child();
            while let Some(c) = child {
                if c.should_layout() {
                    let (min_w, nat_w, _, _) = c.measure(gtk::Orientation::Horizontal, -1);
                    let w = nat_w.max(min_w);
                    max_child_w = max_child_w.max(min_w);
                    sum_w += w;
                    items.push((c.clone(), min_w, w));
                }
                child = c.next_sibling();
            }
            if items.is_empty() {
                return (0, 0, -1, -1);
            }
            let nat_total_w = sum_w + col_gap * (items.len() as i32 - 1);
            if orientation == gtk::Orientation::Horizontal {
                return (max_child_w, nat_total_w, -1, -1);
            }
            let avail = if for_size < 0 { nat_total_w } else { for_size };
            let mut x = 0;
            let mut line_h = 0;
            let mut total_h = 0;
            for (i, (c, min_w, w)) in items.into_iter().enumerate() {
                let h_for = if for_size > 0 && w > for_size {
                    for_size.max(min_w)
                } else {
                    -1
                };
                let (min_h, nat_h, _, _) = c.measure(gtk::Orientation::Vertical, h_for);
                let h = nat_h.max(min_h);
                let cw = w.min(avail.max(min_w));
                if i > 0 && x + col_gap + cw > avail {
                    total_h += line_h + row_gap;
                    x = cw;
                    line_h = h;
                } else {
                    if i > 0 {
                        x += col_gap;
                    }
                    x += cw;
                    line_h = line_h.max(h);
                }
            }
            total_h += line_h;
            (total_h, total_h, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, _height: i32, _baseline: i32) {
            let col_gap = self.col_gap.get();
            let row_gap = self.row_gap.get();
            let avail = width.max(1);
            let mut items = Vec::new();
            let mut child = widget.first_child();
            while let Some(c) = child {
                if c.should_layout() {
                    let (min_w, nat_w, _, _) = c.measure(gtk::Orientation::Horizontal, -1);
                    let cw = nat_w.max(min_w).min(avail.max(min_w));
                    let (min_h, nat_h, _, _) = c.measure(gtk::Orientation::Vertical, cw);
                    items.push((c.clone(), cw, nat_h.max(min_h)));
                }
                child = c.next_sibling();
            }
            type WrapItem = (gtk::Widget, i32, i32);
            let mut rows: Vec<(i32, Vec<WrapItem>)> = Vec::new();
            let mut x = 0;
            let mut row_h = 0;
            let mut cur: Vec<WrapItem> = Vec::new();
            for (c, cw, ch) in items {
                if !cur.is_empty() && x + col_gap + cw > avail {
                    rows.push((row_h, cur));
                    cur = vec![(c, cw, ch)];
                    x = cw;
                    row_h = ch;
                } else {
                    if !cur.is_empty() {
                        x += col_gap;
                    }
                    x += cw;
                    row_h = row_h.max(ch);
                    cur.push((c, cw, ch));
                }
            }
            if !cur.is_empty() {
                rows.push((row_h, cur));
            }
            let mut y = 0;
            for (rh, row) in rows {
                let mut rx = 0;
                for (c, cw, ch) in row {
                    let cy = y + (rh - ch) / 2;
                    let alloc = gtk::Allocation::new(rx, cy, cw, ch);
                    c.size_allocate(&alloc, -1);
                    rx += cw + col_gap;
                }
                y += rh + row_gap;
            }
        }
    }

    #[derive(Default)]
    pub struct WrapBox;

    #[glib::object_subclass]
    impl ObjectSubclass for WrapBox {
        const NAME: &'static str = "DepotWrapBox";
        type Type = super::WrapBox;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for WrapBox {
        fn dispose(&self) {
            while let Some(c) = self.obj().first_child() {
                c.unparent();
            }
        }
    }

    impl WidgetImpl for WrapBox {}
}

glib::wrapper! {
    pub struct WrapLayout(ObjectSubclass<wrap_imp::WrapLayout>)
        @extends gtk::LayoutManager;
}

impl WrapLayout {
    pub fn new(col_gap: i32, row_gap: i32) -> Self {
        let obj: Self = glib::Object::new();
        obj.imp().col_gap.set(col_gap);
        obj.imp().row_gap.set(row_gap);
        obj
    }
}

glib::wrapper! {
    pub struct WrapBox(ObjectSubclass<wrap_imp::WrapBox>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl WrapBox {
    pub fn new(col_gap: i32, row_gap: i32) -> Self {
        let obj: Self = glib::Object::new();
        obj.set_layout_manager(Some(WrapLayout::new(col_gap, row_gap)));
        obj
    }

    pub fn append(&self, child: &impl IsA<gtk::Widget>) {
        child.set_parent(self);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tone {
    Go,
    Caution,
    Burn,
    Stop,
    Frost,
    #[allow(dead_code)]
    Violet,
    #[default]
    Idle,
    #[allow(dead_code)]
    Plain,
}

impl Tone {
    pub fn class(self) -> &'static str {
        match self {
            Tone::Go => "k-go",
            Tone::Caution => "k-caution",
            Tone::Burn => "k-burn",
            Tone::Stop => "k-stop",
            Tone::Frost => "k-frost",
            Tone::Violet => "k-violet",
            Tone::Idle => "k-idle",
            Tone::Plain => "k-plain",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Emphasis {
    Quiet,
    Outline,
    Tint,
    #[allow(dead_code)]
    Selected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Ok,
    Warn,
    Fail,
    Note,
}

impl Mark {
    fn glyph(self) -> &'static str {
        match self {
            Mark::Ok => "\u{2713}",
            Mark::Warn => "!",
            Mark::Fail => "\u{2717}",
            Mark::Note => "\u{25cf}",
        }
    }

    fn tone(self) -> Tone {
        match self {
            Mark::Ok => Tone::Go,
            Mark::Warn => Tone::Caution,
            Mark::Fail => Tone::Stop,
            Mark::Note => Tone::Idle,
        }
    }

    fn spoken(self) -> &'static str {
        match self {
            Mark::Ok => "ok",
            Mark::Warn => "warning",
            Mark::Fail => "failed",
            Mark::Note => "note",
        }
    }
}

pub fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = widgets::label(text, classes);
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    l
}

pub fn ellipsized(text: &str, classes: &[&str], mode: gtk::pango::EllipsizeMode) -> gtk::Label {
    let l = widgets::label(text, classes);
    l.set_ellipsize(mode);
    l.set_tooltip_text(Some(text));
    l
}

pub fn wrapped(text: &str, classes: &[&str]) -> gtk::Label {
    let l = widgets::wrapped(text, classes, None);
    l.set_max_width_chars(1);
    l.set_hexpand(true);
    l.set_halign(gtk::Align::Fill);
    l
}

pub fn card(tone: Option<Tone>, emphasis: Emphasis) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 6);
    b.add_css_class("k-card");
    match emphasis {
        Emphasis::Quiet => b.add_css_class("k-quiet"),
        Emphasis::Outline => b.add_css_class("k-outline"),
        Emphasis::Tint => b.add_css_class("k-tint"),
        Emphasis::Selected => b.add_css_class("k-selected"),
    }
    if let Some(t) = tone {
        b.add_css_class(t.class());
    }
    b
}

pub fn heading(left: &str, right: Option<&gtk::Widget>, tone: Option<Tone>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.add_css_class("k-head");
    let mut cls = vec!["k-label"];
    if let Some(t) = tone {
        cls.push(t.class());
    }
    let l = ellipsized(left, &cls, gtk::pango::EllipsizeMode::End);
    l.set_hexpand(true);
    l.set_valign(gtk::Align::Center);
    row.append(&l);
    if let Some(r) = right {
        r.set_hexpand(false);
        r.set_halign(gtk::Align::End);
        r.set_valign(gtk::Align::Center);
        row.append(r);
    }
    row
}

/// Compact pill badge with `em`-scaled asymmetric vertical padding for tall-cap
/// monospace fonts (`PragmataPro Liga`). Inside tinted/selected containers CSS
/// flips this to outline-only so contrast stays >= 4.5:1 across all 8 themes.
pub fn badge(text: &str, tone: Tone) -> gtk::Label {
    let l = widgets::label(text, &["k-badge", tone.class()]);
    l.set_xalign(0.5);
    l.set_valign(gtk::Align::Center);
    l.set_ellipsize(gtk::pango::EllipsizeMode::None);
    l
}

/// Key-chord chip where `font-size` lives exclusively on the inner label so
/// GTK padding scales cleanly in `em` without compounding.
pub fn chord_chip(chord: &str, tone: Option<Tone>) -> gtk::Box {
    let chip = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    chip.add_css_class("k-chord-cap");
    if let Some(t) = tone {
        chip.add_css_class(t.class());
    }
    chip.set_valign(gtk::Align::Center);
    let txt = widgets::label(chord, &["k-chord-text", "mono"]);
    txt.set_valign(gtk::Align::Center);
    txt.set_ellipsize(gtk::pango::EllipsizeMode::None);
    chip.append(&txt);
    chip
}

pub fn badge_row(items: impl IntoIterator<Item = gtk::Widget>) -> WrapBox {
    let wb = WrapBox::new(5, 4);
    wb.add_css_class("k-badge-row");
    wb.set_halign(gtk::Align::Start);
    for w in items {
        w.set_halign(gtk::Align::Start);
        wb.append(&w);
    }
    wb
}

pub fn section_kicker(text: &str) -> gtk::Label {
    let l = label(text, &["k-kicker"]);
    l.set_margin_top(4);
    l
}

pub fn mark_row(mark: Mark, text: &str, right: &str, right_tone: Option<Tone>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 7);
    row.add_css_class("k-mark-row");
    let m = widgets::label(mark.glyph(), &["k-mark", mark.tone().class()]);
    m.set_xalign(0.5);
    m.set_valign(gtk::Align::Center);
    m.update_property(&[gtk::accessible::Property::Label(mark.spoken())]);
    row.append(&m);

    let t = ellipsized(text, &["k-mark-text"], gtk::pango::EllipsizeMode::Middle);
    t.set_hexpand(true);
    t.set_valign(gtk::Align::Center);
    row.append(&t);

    if !right.is_empty() {
        let mut cls = vec!["k-mark-val", "num"];
        if let Some(rt) = right_tone {
            cls.push(rt.class());
        } else {
            cls.push("dim");
        }
        let r = ellipsized(right, &cls, gtk::pango::EllipsizeMode::End);
        r.set_max_width_chars(18);
        r.set_xalign(1.0);
        r.set_valign(gtk::Align::Center);
        row.append(&r);
    }
    row
}

pub fn mark_row_detail(
    mark: Mark,
    text: &str,
    right: &str,
    right_tone: Option<Tone>,
    detail: Option<&str>,
) -> gtk::Box {
    let Some(detail) = detail.filter(|d| !d.is_empty()) else {
        return mark_row(mark, text, right, right_tone);
    };
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 2);
    outer.append(&mark_row(mark, text, right, right_tone));
    let cls = match right_tone.unwrap_or_else(|| mark.tone()) {
        Tone::Idle | Tone::Plain => vec!["k-detail", "mono", "dim"],
        t => vec!["k-detail", "mono", t.class()],
    };
    let dl = wrapped(detail, &cls);
    dl.set_margin_start(21);
    outer.append(&dl);
    outer
}

pub fn kv(rows: &[(&str, String, Option<Tone>)]) -> gtk::Grid {
    let grid = gtk::Grid::new();
    grid.add_css_class("k-kv");
    grid.set_row_spacing(4);
    grid.set_column_spacing(10);
    for (i, (k, v, tone)) in rows.iter().enumerate() {
        let kl = label(k, &["k-kv-k"]);
        kl.set_xalign(0.0);
        kl.set_valign(gtk::Align::Center);
        grid.attach(&kl, 0, i as i32, 1, 1);

        let mut cls = vec!["k-kv-v", "num"];
        if let Some(t) = tone {
            cls.push(t.class());
        }
        let vl = ellipsized(v, &cls, gtk::pango::EllipsizeMode::End);
        vl.set_xalign(1.0);
        vl.set_hexpand(true);
        vl.set_valign(gtk::Align::Center);
        grid.attach(&vl, 1, i as i32, 1, 1);
    }
    grid
}

/// Real labeled GTK switch whose visual state only moves on confirmed snapshot
/// updates (never optimistically).
pub fn switch_row(
    name: &str,
    title: &str,
    subtitle: Option<&str>,
    active: bool,
    sensitive: bool,
    on_toggle: impl Fn(bool) -> bool + 'static,
) -> (gtk::Box, gtk::Switch, Rc<Cell<bool>>) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.add_css_class("k-switch-row");

    let text_col = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    text_col.set_hexpand(true);
    text_col.set_valign(gtk::Align::Center);
    let t = ellipsized(
        title,
        &["bright", "k-switch-title"],
        gtk::pango::EllipsizeMode::End,
    );
    text_col.append(&t);
    if let Some(sub) = subtitle {
        let s = ellipsized(sub, &["dim", "k-sub"], gtk::pango::EllipsizeMode::End);
        text_col.append(&s);
    }
    row.append(&text_col);

    let sw = gtk::Switch::new();
    sw.set_widget_name(name);
    sw.set_focus_on_click(false);
    sw.set_valign(gtk::Align::Center);
    sw.set_active(active);
    sw.set_state(active);
    sw.set_sensitive(sensitive);
    sw.update_property(&[gtk::accessible::Property::Label(title)]);
    let updating = Rc::new(Cell::new(false));
    let upd = updating.clone();
    sw.connect_state_set(move |sw, want| {
        if upd.get() {
            return glib::Propagation::Proceed;
        }
        let _accepted = on_toggle(want);
        upd.set(true);
        sw.set_active(sw.state());
        upd.set(false);
        glib::Propagation::Stop
    });
    row.append(&sw);
    (row, sw, updating)
}

/// Press-again confirmation button for destructive actions (`Revoke`, `Release`).
/// First click arms for 3 seconds (`Confirm?`, `.k-burn`); second click executes.
pub fn confirm_action_button(
    idle_label: &str,
    confirm_label: &str,
    on_confirm: impl Fn() + 'static,
) -> gtk::Button {
    let btn = gtk::Button::with_label(idle_label);
    btn.add_css_class("flat-chip");
    btn.add_css_class("k-mini");
    btn.set_focus_on_click(false);
    let armed = Rc::new(Cell::new(false));
    let timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let idle = idle_label.to_owned();
    let confirm = confirm_label.to_owned();

    let armed_c = armed.clone();
    let timer_c = timer.clone();
    let btn_weak = btn.downgrade();
    btn.connect_clicked(move |b| {
        if armed_c.get() {
            if let Some(id) = timer_c.borrow_mut().take() {
                id.remove();
            }
            armed_c.set(false);
            b.remove_css_class("k-burn");
            b.set_label(&idle);
            b.set_sensitive(false);
            on_confirm();
            return;
        }
        armed_c.set(true);
        b.add_css_class("k-burn");
        b.set_label(&confirm);
        let a2 = armed_c.clone();
        let t2 = timer_c.clone();
        let bw = btn_weak.clone();
        let idle2 = idle.clone();
        let src = glib::timeout_add_local_once(Duration::from_secs(3), move || {
            t2.borrow_mut().take();
            a2.set(false);
            if let Some(btn) = bw.upgrade() {
                btn.remove_css_class("k-burn");
                btn.set_label(&idle2);
            }
        });
        if let Some(old) = timer_c.borrow_mut().replace(src) {
            old.remove();
        }
    });
    btn
}

/// Scrolled body wrapped in an `Overlay` with a bottom `↓ more` cue pill that
/// appears only when additional content sits below the viewport.
pub fn scroll_body(content: &gtk::Box, max_height: i32) -> (gtk::Overlay, gtk::ScrolledWindow) {
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_hscrollbar_policy(gtk::PolicyType::Never);
    scroll.set_vscrollbar_policy(gtk::PolicyType::Automatic);
    scroll.set_propagate_natural_height(true);
    scroll.set_max_content_height(max_height);
    scroll.set_child(Some(content));

    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&scroll));

    let cue = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    cue.add_css_class("k-scroll-cue");
    cue.set_halign(gtk::Align::Fill);
    cue.set_valign(gtk::Align::End);
    cue.set_can_target(false);
    let pill = widgets::label("\u{2193} more", &["k-scroll-pill"]);
    pill.set_hexpand(true);
    pill.set_halign(gtk::Align::Center);
    cue.append(&pill);
    cue.set_visible(false);
    overlay.add_overlay(&cue);

    let update = {
        let cue = cue.clone();
        let adj = scroll.vadjustment();
        move || {
            let max = adj.upper() - adj.page_size();
            let more = max > 4.0 && adj.value() < max - 2.0;
            cue.set_visible(more);
        }
    };
    let adj = scroll.vadjustment();
    let u1 = update.clone();
    adj.connect_value_changed(move |_| u1());
    let u2 = update.clone();
    adj.connect_changed(move |_| u2());
    let u3 = update;
    adj.connect_notify_local(Some("page-size"), move |_, _| u3());

    (overlay, scroll)
}

/// Returns `true` when focus sits inside any activatable widget so global
/// `Return`/`KP_Enter` handlers never steal activation from focused buttons,
/// switches, checkboxes, dropdowns, or editable entries.
pub fn focus_in_activatable(window: &gtk::Window) -> bool {
    let Some(focus) = gtk::prelude::GtkWindowExt::focus(window) else {
        return false;
    };
    let mut cur = Some(focus);
    while let Some(w) = cur {
        if w.is::<gtk::Button>()
            || w.is::<gtk::Switch>()
            || w.is::<gtk::CheckButton>()
            || w.is::<gtk::ToggleButton>()
            || w.is::<gtk::DropDown>()
            || w.is::<gtk::Editable>()
            || w.is::<gtk::Text>()
        {
            return true;
        }
        cur = w.parent();
    }
    false
}

/// Drops window focus before removing children so destroyed widgets never leave
/// stale focus state or trigger stray `Enter` activations.
pub fn clear_focus_and_children(window: Option<&gtk::Window>, container: &gtk::Box) {
    if let Some(win) = window {
        gtk::prelude::GtkWindowExt::set_focus(win, None::<&gtk::Widget>);
    }
    while let Some(c) = container.first_child() {
        container.remove(&c);
    }
}

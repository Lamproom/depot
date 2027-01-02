//! GTK4 layer-shell workbench drawer hosting Theme, Displays, Input, and Suite tabs.

use crate::displays_tab::DisplaysTab;
use crate::input_tab::InputTab;
use crate::portals_tab::{PortalsSubView, PortalsTab};
use crate::suite_tab::SuiteTab;
use crate::theme_tab::ThemeTab;
use bar_anchor::Anchor;
use bar_anchor::drawer::{Close, Drawer, Options, ToggleAction};
use bar_anchor::keys::{self, Press};
use bar_anchor::palette::{self, Palette, ThemeId, hex};
use bar_anchor::widgets::{Footer, Header, Status, Tabs};
use gtk::{cairo, gdk, glib, prelude::*};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const COMPACT_WIDTH: f64 = 500.0;
const WIDE_WIDTH: f64 = 740.0;
const DRAWER_MAX_HEIGHT: f64 = 0.88;
const DRAWER_GAP: f64 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Theme,
    Displays,
    Input,
    Portals,
    Suite,
}

impl Tab {
    pub fn parse_target(raw: &str) -> Option<(Self, Option<PortalsSubView>)> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "theme" | "themes" | "desk" => Some((Self::Theme, None)),
            "display" | "displays" | "monitor" | "monitors" => Some((Self::Displays, None)),
            "input" | "keyboard" | "mouse" => Some((Self::Input, None)),
            "portal" | "portals" | "xdg" => Some((Self::Portals, Some(PortalsSubView::Portals))),
            "defaults" | "default" | "mime" | "apps" => {
                Some((Self::Portals, Some(PortalsSubView::Defaults)))
            }
            "suite" | "doctor" | "health" => Some((Self::Suite, None)),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::parse_target(raw).map(|(t, _)| t)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Theme => "theme",
            Self::Displays => "displays",
            Self::Input => "input",
            Self::Portals => "portals",
            Self::Suite => "suite",
        }
    }

    fn base_width(self) -> f64 {
        match self {
            Self::Theme | Self::Suite => COMPACT_WIDTH,
            Self::Displays | Self::Input | Self::Portals => WIDE_WIDTH,
        }
    }

    fn hints(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Theme => &[
                ("1-8", "theme"),
                ("s", "scale"),
                ("b", "scrim"),
                ("d", "flip"),
                ("Esc", "close"),
            ],
            Self::Displays => &[
                ("drag", "move"),
                ("i", "identify"),
                ("Enter", "keep"),
                ("Esc", "revert/close"),
            ],
            Self::Input => &[("Tab", "fields"), ("Ctrl+1-5", "tabs"), ("Esc", "close")],
            Self::Portals => &[("Tab", "controls"), ("Ctrl+1-5", "tabs"), ("Esc", "close")],
            Self::Suite => &[("Ctrl+1-5", "tabs"), ("Esc", "close")],
        }
    }
}

fn is_same_view(
    cur_tab: Tab,
    cur_sub: PortalsSubView,
    req_tab: Option<Tab>,
    req_sub: Option<PortalsSubView>,
) -> bool {
    match req_tab {
        None => true,
        Some(t) if t != cur_tab => false,
        Some(Tab::Portals) => req_sub.is_none_or(|s| s == cur_sub),
        Some(_) => true,
    }
}

pub enum Msg {
    OtherDrawerOpened,
    Control {
        cmd: String,
        anchor: Option<Anchor>,
        tab: Option<Tab>,
        sub: Option<PortalsSubView>,
    },
    Refresh,
}

fn style_file() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|d| d.join("lamproom").join("style.css"))
}

/// App stylesheet plus generated per-card styles sourced from `bar_anchor::palette`.
pub fn app_css() -> String {
    let mut css = String::from(include_str!("style.css"));
    for id in ThemeId::ALL {
        let p = Palette::for_theme(id);
        let slug = id.as_str();
        let panel = hex(p.panel);
        let border = hex(p.border);
        let tile = hex(p.tile);
        let accent = hex(p.accent);
        let go = hex(p.go);
        let caution = hex(p.caution);
        let stop = hex(p.stop);
        let hint = hex(p.hint);
        let bright = hex(p.bright);
        let dim = hex(p.dim);
        css.push_str(&format!(
            "\n.panel button.pcard-{slug} {{ background: {panel}; border-color: {border}; color: {bright}; }}\n\
             .panel button.pcard-{slug} .pc-tile {{ background: {tile}; }}\n\
             .panel button.pcard-{slug} .pc-dot-go {{ background: {go}; }}\n\
             .panel button.pcard-{slug} .pc-dot-caution {{ background: {caution}; }}\n\
             .panel button.pcard-{slug} .pc-dot-stop {{ background: {stop}; }}\n\
             .panel button.pcard-{slug} .pc-pill {{ background: {accent}; }}\n\
             .panel button.pcard-{slug} .pc-key {{ background: {hint}; color: {bright}; }}\n\
             .panel button.pcard-{slug} .pc-name {{ color: {bright}; }}\n\
             .panel button.pcard-{slug} .pc-mode {{ color: {dim}; }}\n"
        ));
    }
    css
}

/// Draws Candidate A ("Workbench Sliders") header instrument.
fn draw_sliders_icon(cr: &cairo::Context, w: f64, h: f64, tone: Status) {
    let p = Palette::for_theme(palette::active_theme());
    let cy = h * 0.5;
    let x0 = 2.0;
    let x1 = w - 2.0;
    let accent = match tone {
        Status::Caution => p.caution,
        Status::Stop => p.stop,
        Status::Go => p.go,
        _ => p.accent,
    };

    cr.set_line_cap(cairo::LineCap::Round);
    let tracks = [
        (cy - 6.0, x0 + (x1 - x0) * 0.72, false),
        (cy, x0 + (x1 - x0) * 0.34, true),
        (cy + 6.0, x0 + (x1 - x0) * 0.64, false),
    ];

    for (y, kx, solid) in tracks {
        cr.set_line_width(1.6);
        let col = if solid { accent } else { p.fg };
        let alpha = if solid { 0.95 } else { 0.78 };
        cr.set_source_rgba(
            col.0 as f64 / 255.0,
            col.1 as f64 / 255.0,
            col.2 as f64 / 255.0,
            alpha,
        );
        cr.move_to(x0, y);
        cr.line_to(x1, y);
        let _ = cr.stroke();

        cr.arc(kx, y, 2.5, 0.0, std::f64::consts::TAU);
        if solid {
            cr.set_source_rgba(
                accent.0 as f64 / 255.0,
                accent.1 as f64 / 255.0,
                accent.2 as f64 / 255.0,
                1.0,
            );
            let _ = cr.fill();
        } else {
            cr.set_source_rgba(
                p.menu.0 as f64 / 255.0,
                p.menu.1 as f64 / 255.0,
                p.menu.2 as f64 / 255.0,
                1.0,
            );
            let _ = cr.fill_preserve();
            cr.set_source_rgba(
                p.bright.0 as f64 / 255.0,
                p.bright.1 as f64 / 255.0,
                p.bright.2 as f64 / 255.0,
                0.95,
            );
            cr.set_line_width(1.3);
            let _ = cr.stroke();
        }
    }
}

pub struct Board {
    drawer: Rc<Drawer>,
    #[cfg(test)]
    panel: gtk::Box,
    header: Header,
    icon_area: gtk::DrawingArea,
    icon_tone: Rc<Cell<Status>>,
    tabs: Tabs<Tab>,
    stack: gtk::Stack,
    footer: Footer,
    theme_tab: Rc<ThemeTab>,
    displays_tab: Rc<DisplaysTab>,
    input_tab: Rc<InputTab>,
    portals_tab: Rc<PortalsTab>,
    suite_tab: Rc<SuiteTab>,
    active_tab: Cell<Tab>,
}

impl Board {
    pub fn new(
        app: &gtk::Application,
        shot: bool,
        initial_tab: Tab,
        initial_sub: Option<PortalsSubView>,
    ) -> Rc<Self> {
        let header = Header::new("LAMPROOM");
        header.lamp.set_visible(false);
        header.set_lens(false);
        header.set_sub("Workbench");

        let icon_tone = Rc::new(Cell::new(Status::Frost));
        let icon_area = gtk::DrawingArea::new();
        icon_area.set_content_width(22);
        icon_area.set_content_height(20);
        icon_area.set_valign(gtk::Align::Center);
        let tone_draw = icon_tone.clone();
        icon_area.set_draw_func(move |_, cr, w, h| {
            draw_sliders_icon(cr, w as f64, h as f64, tone_draw.get());
        });
        header.root.prepend(&icon_area);

        let tabs = Tabs::new(
            &[
                (Tab::Theme, "Theme"),
                (Tab::Displays, "Displays"),
                (Tab::Input, "Input"),
                (Tab::Portals, "Portals"),
                (Tab::Suite, "Suite"),
            ],
            true,
        );
        tabs.set_compact(true);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::None);
        stack.set_vhomogeneous(false);
        stack.set_hhomogeneous(false);

        let weak_self: Rc<std::cell::RefCell<Option<std::rc::Weak<Board>>>> =
            Rc::new(std::cell::RefCell::new(None));
        let mk_sync = {
            let ws = weak_self.clone();
            move || {
                if let Some(b) = ws.borrow().as_ref().and_then(|w| w.upgrade()) {
                    b.sync_header_and_badges();
                }
            }
        };

        let open_disp_ws = weak_self.clone();
        let theme_tab = ThemeTab::new(shot, mk_sync.clone(), move || {
            if let Some(b) = open_disp_ws.borrow().as_ref().and_then(|w| w.upgrade()) {
                b.select_tab(Tab::Displays);
            }
        });
        let open_theme_ws = weak_self.clone();
        let displays_tab = DisplaysTab::new(shot, mk_sync.clone(), move || {
            if let Some(b) = open_theme_ws.borrow().as_ref().and_then(|w| w.upgrade()) {
                b.select_tab(Tab::Theme);
            }
        });
        let input_tab = InputTab::new(shot, mk_sync.clone());
        let p_theme_ws = weak_self.clone();
        let p_suite_ws = weak_self.clone();
        let portals_tab = PortalsTab::new(
            shot,
            mk_sync,
            move || {
                if let Some(b) = p_theme_ws.borrow().as_ref().and_then(|w| w.upgrade()) {
                    b.select_tab(Tab::Theme);
                }
            },
            move || {
                if let Some(b) = p_suite_ws.borrow().as_ref().and_then(|w| w.upgrade()) {
                    b.select_tab(Tab::Suite);
                }
            },
        );
        let suite_tab = SuiteTab::new(shot);

        stack.add_named(&theme_tab.root, Some(Tab::Theme.as_str()));
        stack.add_named(&displays_tab.root, Some(Tab::Displays.as_str()));
        stack.add_named(&input_tab.root, Some(Tab::Input.as_str()));
        stack.add_named(&portals_tab.root, Some(Tab::Portals.as_str()));
        stack.add_named(&suite_tab.root, Some(Tab::Suite.as_str()));

        let footer = Footer::new();
        footer.set_hints(initial_tab.hints());

        let panel = gtk::Box::new(gtk::Orientation::Vertical, 9);
        panel.add_css_class("panel");
        panel.append(&header.root);
        panel.append(tabs.widget());
        panel.append(&stack);
        panel.append(footer.widget());

        let init_w = initial_tab.base_width();
        let defaults = Options::new("lamproom", "Depot");
        let drawer = Drawer::new(
            app,
            &panel,
            Options {
                layer: defaults.layer && !shot,
                plain_size: (init_w as i32 + 24, 720),
                join_drawers: !shot && std::env::var_os("BAR_ANCHOR_RUNTIME_DIR").is_none(),
                width: init_w,
                max_height: DRAWER_MAX_HEIGHT,
                gap: DRAWER_GAP,
                ..defaults
            },
        );
        bar_anchor::look::install(drawer.window(), "lamproom", &app_css(), style_file());
        portals_tab.bind_window(drawer.window().upcast_ref());

        let board = Rc::new(Self {
            drawer,
            #[cfg(test)]
            panel,
            header,
            icon_area,
            icon_tone,
            tabs,
            stack,
            footer,
            theme_tab,
            displays_tab,
            input_tab,
            portals_tab,
            suite_tab,
            active_tab: Cell::new(initial_tab),
        });
        *weak_self.borrow_mut() = Some(Rc::downgrade(&board));
        board.connect();
        board.select_tab(initial_tab);
        if let Some(sub) = initial_sub {
            board.portals_tab.set_subview(sub);
        }
        board.refresh();
        board
    }

    fn connect(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        self.tabs.connect_selected(move |tab| {
            if let Some(b) = w.upgrade() {
                b.select_tab(tab);
            }
        });

        let w = Rc::downgrade(self);
        let keys = keys::attach(self.drawer.window(), move |press| match w.upgrade() {
            Some(b) => b.on_key(press),
            None => glib::Propagation::Proceed,
        });
        let w = Rc::downgrade(self);
        keys.connect_chords(move |press| {
            let Some(b) = w.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if press.mods.contains(gdk::ModifierType::CONTROL_MASK) {
                let target = match press.key {
                    gdk::Key::_1 | gdk::Key::KP_1 => Some(Tab::Theme),
                    gdk::Key::_2 | gdk::Key::KP_2 => Some(Tab::Displays),
                    gdk::Key::_3 | gdk::Key::KP_3 => Some(Tab::Input),
                    gdk::Key::_4 | gdk::Key::KP_4 => Some(Tab::Portals),
                    gdk::Key::_5 | gdk::Key::KP_5 => Some(Tab::Suite),
                    _ => None,
                };
                if let Some(t) = target {
                    b.select_tab(t);
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
    }

    fn focus_in_entry(&self) -> bool {
        let Some(focus) = gtk::prelude::GtkWindowExt::focus(self.drawer.window()) else {
            return false;
        };
        let mut cur = Some(focus);
        while let Some(w) = cur {
            if w.is::<gtk::Editable>() || w.is::<gtk::Text>() {
                return true;
            }
            cur = w.parent();
        }
        false
    }

    fn on_key(self: &Rc<Self>, press: Press) -> glib::Propagation {
        // Never let Escape close the drawer while a display revert countdown is active,
        // even if an entry or spin button still holds focus.
        if self.displays_tab.has_pending_revert()
            && matches!(
                press.key,
                gdk::Key::Escape | gdk::Key::Return | gdk::Key::KP_Enter
            )
        {
            if !press.fresh {
                return glib::Propagation::Stop;
            }
            if matches!(press.key, gdk::Key::Return | gdk::Key::KP_Enter)
                && self.displays_tab.revert_button_focused()
            {
                return glib::Propagation::Proceed;
            }
            gtk::prelude::GtkWindowExt::set_focus(self.drawer.window(), None::<&gtk::Widget>);
            self.select_tab(Tab::Displays);
            if self.displays_tab.handle_key(press.key, press.letter()) {
                return glib::Propagation::Stop;
            }
        }

        let typing = self.focus_in_entry();
        if typing {
            if matches!(press.key, gdk::Key::Escape) {
                gtk::prelude::GtkWindowExt::set_focus(self.drawer.window(), None::<&gtk::Widget>);
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }

        if matches!(press.key, gdk::Key::Escape) {
            self.hide(Close::Escape);
            return glib::Propagation::Stop;
        }

        if press.yields_enter(self.drawer.window()) {
            return glib::Propagation::Proceed;
        }

        match self.active_tab.get() {
            Tab::Theme => {
                if let Some(ch) = press.letter()
                    && self.theme_tab.handle_key(ch)
                {
                    return glib::Propagation::Stop;
                }
            }
            Tab::Displays => {
                if self.displays_tab.handle_key(press.key, press.letter()) {
                    return glib::Propagation::Stop;
                }
            }
            Tab::Input | Tab::Portals | Tab::Suite => {}
        }
        glib::Propagation::Proceed
    }

    pub fn select_tab(self: &Rc<Self>, tab: Tab) {
        self.active_tab.set(tab);
        self.tabs.select(tab);
        self.stack.set_visible_child_name(tab.as_str());
        self.footer.set_hints(tab.hints());
        gtk::prelude::GtkWindowExt::set_focus(self.drawer.window(), None::<&gtk::Widget>);
        self.drawer
            .set_geometry(tab.base_width(), DRAWER_MAX_HEIGHT, DRAWER_GAP);
        match tab {
            Tab::Theme => self.theme_tab.refresh(),
            Tab::Displays => self.displays_tab.sync_external(),
            Tab::Input => self.input_tab.sync_external(),
            Tab::Portals => self.portals_tab.refresh(),
            Tab::Suite => self.suite_tab.refresh(),
        }
        self.sync_header_and_badges();
    }

    pub fn open_flag(&self) -> Arc<AtomicBool> {
        self.drawer.open_flag()
    }

    pub fn enable_idle_exit(&self, app: &gtk::Application, timeout: Duration) {
        let daypress = self.theme_tab.daypress_pending_flag();
        let revert = self.displays_tab.pending_revert_flag();
        self.drawer
            .enable_idle_exit(app, timeout, move || !daypress.get() && !revert.get());
    }

    pub fn handle(self: &Rc<Self>, msg: Msg) {
        match msg {
            Msg::OtherDrawerOpened => self.hide(Close::OtherDrawer),
            Msg::Control {
                cmd,
                anchor,
                tab,
                sub,
            } => match cmd.as_str() {
                "toggle" => {
                    let same_view = is_same_view(
                        self.active_tab.get(),
                        self.portals_tab.active_subview(),
                        tab,
                        sub,
                    );
                    if let Some(t) = tab {
                        self.select_tab(t);
                    }
                    if let Some(s) = sub {
                        self.portals_tab.set_subview(s);
                    }
                    match self.drawer.toggle(same_view) {
                        ToggleAction::Hide => self.hide(Close::Asked),
                        ToggleAction::Open | ToggleAction::Switch => self.open(anchor, tab, sub),
                        ToggleAction::Ignore => {}
                    }
                }
                "show" => self.open(anchor, tab, sub),
                "hide" => self.hide(Close::Asked),
                _ => self.open(anchor, tab, sub),
            },
            Msg::Refresh => {
                if self.drawer.is_open() {
                    self.sync_external();
                }
            }
        }
    }

    fn open(
        self: &Rc<Self>,
        anchor: Option<Anchor>,
        tab: Option<Tab>,
        sub: Option<PortalsSubView>,
    ) {
        if let Some(t) = tab {
            self.select_tab(t);
        }
        if let Some(s) = sub {
            self.portals_tab.set_subview(s);
        }
        let b = self.clone();
        self.drawer.open(anchor, move |_| {
            b.refresh();
            gtk::prelude::GtkWindowExt::set_focus(b.drawer.window(), None::<&gtk::Widget>);
        });
    }

    fn hide(self: &Rc<Self>, why: Close) {
        self.theme_tab.flush_pending();
        self.drawer.close(why);
    }

    fn refresh(&self) {
        self.theme_tab.refresh();
        self.displays_tab.refresh();
        self.input_tab.refresh();
        self.portals_tab.refresh();
        self.suite_tab.refresh();
        self.displays_tab.redraw_canvas();
        self.input_tab.redraw_charts();
        self.sync_header_and_badges();
    }

    fn sync_external(&self) {
        self.theme_tab.refresh();
        self.displays_tab.sync_external();
        self.input_tab.sync_external();
        self.portals_tab.refresh();
        self.suite_tab.refresh();
        self.displays_tab.redraw_canvas();
        self.input_tab.redraw_charts();
        self.sync_header_and_badges();
    }

    fn sync_header_and_badges(&self) {
        let active = palette::active_theme();
        let mode = if active.is_light() { "light" } else { "dark" };
        let hw = depot_hw::status::HwBarStatus::load();
        let profile = self
            .displays_tab
            .active_profile()
            .or_else(|| hw.active_profile.clone())
            .unwrap_or_else(|| "unmatched".into());

        if let Some(secs) = self
            .displays_tab
            .revert_secs_left()
            .or_else(|| hw.revert_secs_left())
        {
            if self.focus_in_entry() {
                gtk::prelude::GtkWindowExt::set_focus(self.drawer.window(), None::<&gtk::Widget>);
            }
            self.header
                .set_sub(&format!("Keep display changes? ({secs}s left)"));
            self.header
                .set_tone(Status::Caution, &format!("revert {secs}s"));
            self.icon_tone.set(Status::Caution);
        } else if let Some(err) = hw.validation_error.as_deref() {
            self.header.set_sub(err);
            self.header.set_tone(Status::Stop, "err");
            self.icon_tone.set(Status::Stop);
        } else if self.displays_tab.has_alert() || self.input_tab.has_alert() {
            self.header
                .set_sub(&format!("Workbench · {} · {profile}", active.as_str()));
            self.header.set_tone(Status::Caution, "conflict");
            self.icon_tone.set(Status::Caution);
        } else {
            self.header
                .set_sub(&format!("Workbench · {} · {profile}", active.as_str()));
            self.header.set_tone(Status::Frost, mode);
            self.icon_tone.set(Status::Frost);
        }

        let cnt = self.displays_tab.output_count();
        self.tabs.set_badge(
            Tab::Displays,
            (cnt > 0).then_some(cnt),
            self.displays_tab.has_alert(),
        );
        self.tabs
            .set_badge(Tab::Input, None, self.input_tab.has_alert());
        self.tabs
            .set_badge(Tab::Portals, None, self.portals_tab.has_alert());
        self.icon_area.queue_draw();
    }

    pub fn quit(&self, app: &gtk::Application) {
        self.drawer.quit(app);
    }

    pub fn shoot(self: &Rc<Self>, out: PathBuf, app: gtk::Application) {
        let b = self.clone();
        self.drawer.open(None, move |_| {
            b.refresh();
            gtk::prelude::GtkWindowExt::set_focus(b.drawer.window(), None::<&gtk::Widget>);
        });
        self.drawer.shoot(out, Duration::from_millis(320), app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_parsing_accepts_aliases() {
        assert_eq!(Tab::parse("theme"), Some(Tab::Theme));
        assert_eq!(Tab::parse("displays"), Some(Tab::Displays));
        assert_eq!(Tab::parse("monitor"), Some(Tab::Displays));
        assert_eq!(Tab::parse("input"), Some(Tab::Input));
        assert_eq!(Tab::parse("keyboard"), Some(Tab::Input));
        assert_eq!(Tab::parse("portals"), Some(Tab::Portals));
        assert_eq!(Tab::parse("portal"), Some(Tab::Portals));
        assert_eq!(
            Tab::parse_target("defaults"),
            Some((Tab::Portals, Some(PortalsSubView::Defaults)))
        );
        assert_eq!(
            Tab::parse_target("mime"),
            Some((Tab::Portals, Some(PortalsSubView::Defaults)))
        );
        assert_eq!(Tab::parse("suite"), Some(Tab::Suite));
        assert_eq!(Tab::parse("health"), Some(Tab::Suite));
        assert_eq!(Tab::parse("bad"), None);
    }

    #[test]
    fn toggle_same_view_distinguishes_portals_subviews() {
        assert!(!is_same_view(
            Tab::Portals,
            PortalsSubView::Portals,
            Some(Tab::Portals),
            Some(PortalsSubView::Defaults),
        ));
        assert!(is_same_view(
            Tab::Portals,
            PortalsSubView::Defaults,
            Some(Tab::Portals),
            Some(PortalsSubView::Defaults),
        ));
        assert!(is_same_view(
            Tab::Portals,
            PortalsSubView::Defaults,
            Some(Tab::Portals),
            None,
        ));
        assert!(is_same_view(
            Tab::Portals,
            PortalsSubView::Defaults,
            None,
            None,
        ));
        assert!(!is_same_view(
            Tab::Theme,
            PortalsSubView::Portals,
            Some(Tab::Portals),
            Some(PortalsSubView::Defaults),
        ));
    }

    #[test]
    fn stylesheet_has_no_hex_colors() {
        assert_eq!(
            bar_anchor::kit::has_hex_color(include_str!("style.css")),
            None,
            "style.css must use only @ba_* tokens"
        );
    }

    #[test]
    #[ignore = "requires an isolated display (xvfb-run / broadway)"]
    fn drawer_audit_fits_width_and_font_floor() {
        if gtk::init().is_err() {
            return;
        }
        let app = gtk::Application::new(None::<&str>, gtk::gio::ApplicationFlags::NON_UNIQUE);
        let _ = app.register(None::<&gtk::gio::Cancellable>);
        let ctx = glib::MainContext::default();
        let pump = |ms: u64| {
            let done = Rc::new(Cell::new(false));
            let d = done.clone();
            glib::timeout_add_local_once(Duration::from_millis(ms), move || d.set(true));
            while !done.get() {
                ctx.iteration(true);
            }
        };
        let Some(display) = gdk::Display::default() else {
            return;
        };
        for (scale_name, scale, is_large) in [
            ("default", bar_anchor::config::Scale::Default, false),
            ("large", bar_anchor::config::Scale::Large, true),
        ] {
            let bcfg = bar_anchor::config::Config {
                scale,
                ..bar_anchor::config::Config::default()
            };
            let prov = gtk::CssProvider::new();
            if is_large {
                prov.load_from_string(&bar_anchor::look::base_css_for(&bcfg));
                gtk::style_context_add_provider_for_display(
                    &display,
                    &prov,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 5,
                );
            }
            let b = Board::new(&app, true, Tab::Theme, None);
            if is_large {
                b.drawer.window().add_css_class("scale-large");
            }
            b.drawer.window().present();
            let floor = bar_anchor::kit::DEFAULT_FONT_FLOOR_PX * scale.factor();
            for tab in [
                Tab::Theme,
                Tab::Displays,
                Tab::Input,
                Tab::Portals,
                Tab::Suite,
            ] {
                b.select_tab(tab);
                pump(40);
                let cap = bcfg.effective_width(tab.base_width()).round() as i32;
                let ctx_name = format!("{scale_name}/{}", tab.as_str());
                let (pw, _, _, _) = b.panel.measure(gtk::Orientation::Horizontal, -1);
                if pw > cap {
                    eprintln!("{ctx_name} panel min_w={pw} > cap={cap}");
                    let mut ch = b.panel.first_child();
                    while let Some(c) = ch {
                        let (mw, _, _, _) = c.measure(gtk::Orientation::Horizontal, -1);
                        eprintln!("  panel child {} min_w={mw}", c.css_name());
                        ch = c.next_sibling();
                    }
                    if let Some(active) = b.stack.visible_child() {
                        let (aw, _, _, _) = active.measure(gtk::Orientation::Horizontal, -1);
                        eprintln!("  stack active {} min_w={aw}", active.css_name());
                        let mut sch = active.first_child();
                        while let Some(sc) = sch {
                            let (smw, _, _, _) = sc.measure(gtk::Orientation::Horizontal, -1);
                            eprintln!("    active child {} min_w={smw}", sc.css_name());
                            sch = sc.next_sibling();
                        }
                    }
                }
                bar_anchor::kit::assert_width_fit(&b.panel, cap, &ctx_name);
                bar_anchor::kit::assert_font_floor(&b.panel, floor, &ctx_name);
            }
            b.drawer.window().destroy();
            if is_large {
                gtk::style_context_remove_provider_for_display(&display, &prov);
            }
        }
    }
}

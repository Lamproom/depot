//! GTK4 layer-shell drawer rendering the 8 self-previewing Lamproom theme cards.

use crate::prefs::ThemePrefs;
use bar_anchor::Anchor;
use bar_anchor::drawer::{Close, Drawer, Options, ToggleAction};
use bar_anchor::keys::{self, Press};
use bar_anchor::palette::{self, Palette, ThemeId, hex};
use bar_anchor::widgets::{Footer, Header, Status, label};
use gtk::prelude::*;
use gtk::{gdk, glib};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

const DRAWER_WIDTH: f64 = 392.0;
const DRAWER_MAX_HEIGHT: f64 = 0.85;
const DRAWER_GAP: f64 = 8.0;
const ICON: &str = "\u{25d0}";

const HINTS: [(&str, &str); 4] = [
    ("1-8", "pick"),
    ("d", "dark/light"),
    ("w", "wallpaper"),
    ("Esc", "close"),
];

pub enum Msg {
    OtherDrawerOpened,
    Control { cmd: String, anchor: Option<Anchor> },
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
fn app_css() -> String {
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

fn dot(class: &str) -> gtk::Box {
    let d = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    d.add_css_class("pc-dot");
    d.add_css_class(class);
    d.set_size_request(6, 6);
    d.set_valign(gtk::Align::Center);
    d
}

pub struct Board {
    drawer: Rc<Drawer>,
    header: Header,
    wp_switch: gtk::Switch,
    cards: Vec<(ThemeId, gtk::Button)>,
    prefs: RefCell<ThemePrefs>,
    syncing_switch: Cell<bool>,
    shooting: Cell<bool>,
}

impl Board {
    pub fn new(app: &gtk::Application, shot: bool) -> Rc<Self> {
        let prefs = ThemePrefs::load();

        let header = Header::new("LAMPROOM");
        header.lamp.set_text(ICON);
        header.set_sub("Suite theme");

        let sec_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let sec_lbl = label("THEMES (8)", &["section"]);
        sec_lbl.set_hexpand(true);
        sec_lbl.set_halign(gtk::Align::Start);

        let wp_lbl = label("Wallpaper", &["wp-label"]);
        wp_lbl.set_valign(gtk::Align::Center);
        let wp_switch = gtk::Switch::new();
        wp_switch.set_active(prefs.wallpaper_sync);
        wp_switch.set_focus_on_click(false);
        wp_switch.set_valign(gtk::Align::Center);
        wp_switch.set_tooltip_text(Some("Also re-render Daypress wallpaper on switch"));

        sec_row.append(&sec_lbl);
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

            let col = (i % 2) as i32;
            let row = (i / 2) as i32;
            grid.attach(&btn, col, row, 1, 1);
            cards.push((id, btn));
        }

        let footer = Footer::new();
        footer.set_hints(&HINTS);

        let panel = gtk::Box::new(gtk::Orientation::Vertical, 9);
        panel.add_css_class("panel");
        panel.append(&header.root);
        panel.append(&sec_row);
        panel.append(&grid);
        panel.append(footer.widget());

        let defaults = Options::new("lamproom", "Theme");
        let drawer = Drawer::new(
            app,
            &panel,
            Options {
                layer: defaults.layer && !shot,
                plain_size: (440, 420),
                join_drawers: !shot && std::env::var_os("BAR_ANCHOR_RUNTIME_DIR").is_none(),
                width: DRAWER_WIDTH,
                max_height: DRAWER_MAX_HEIGHT,
                gap: DRAWER_GAP,
                ..defaults
            },
        );
        bar_anchor::look::install(drawer.window(), "lamproom", &app_css(), style_file());

        let board = Rc::new(Self {
            drawer,
            header,
            wp_switch,
            cards,
            prefs: RefCell::new(prefs),
            syncing_switch: Cell::new(false),
            shooting: Cell::new(shot),
        });
        board.connect();
        board.refresh();
        board
    }

    fn connect(self: &Rc<Self>) {
        for (id, btn) in &self.cards {
            let id = *id;
            let w = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                if let Some(b) = w.upgrade() {
                    b.apply_theme(id);
                }
            });
        }

        let w = Rc::downgrade(self);
        self.wp_switch.connect_state_set(move |_, active| {
            if let Some(b) = w.upgrade()
                && !b.syncing_switch.get()
            {
                let mut prefs = b.prefs.borrow_mut();
                prefs.wallpaper_sync = active;
                let _ = prefs.save();
            }
            glib::Propagation::Proceed
        });

        let w = Rc::downgrade(self);
        keys::attach(self.drawer.window(), move |press| match w.upgrade() {
            Some(b) => b.on_key(press),
            None => glib::Propagation::Proceed,
        });
    }

    fn on_key(self: &Rc<Self>, press: Press) -> glib::Propagation {
        if matches!(press.key, gdk::Key::Escape) {
            self.hide(Close::Escape);
            return glib::Propagation::Stop;
        }
        if let Some(ch) = press.letter() {
            match ch {
                '1'..='8' => {
                    let idx = (ch as u8 - b'1') as usize;
                    if let Some(id) = ThemeId::ALL.get(idx).copied() {
                        self.apply_theme(id);
                        return glib::Propagation::Stop;
                    }
                }
                'd' => {
                    let active = palette::active_theme();
                    let next = self.prefs.borrow().flip_target(active);
                    self.apply_theme(next);
                    return glib::Propagation::Stop;
                }
                'w' => {
                    let next = !self.wp_switch.is_active();
                    self.wp_switch.set_active(next);
                    return glib::Propagation::Stop;
                }
                _ => {}
            }
        }
        glib::Propagation::Proceed
    }

    fn apply_theme(self: &Rc<Self>, id: ThemeId) {
        if self.shooting.get() {
            self.render_state(id, self.prefs.borrow().wallpaper_sync);
            return;
        }
        let sync_wp = {
            let mut prefs = self.prefs.borrow_mut();
            prefs.record(id);
            let _ = prefs.save();
            prefs.wallpaper_sync
        };
        if let Err(e) = palette::apply_suite(id, sync_wp) {
            eprintln!("lamproom-board: apply theme failed: {e:#}");
            return;
        }
        self.render_state(id, sync_wp);
    }

    pub fn handle(self: &Rc<Self>, msg: Msg) {
        match msg {
            Msg::OtherDrawerOpened => self.hide(Close::OtherDrawer),
            Msg::Control { cmd, anchor } => match cmd.as_str() {
                "toggle" => match self.drawer.toggle(true) {
                    ToggleAction::Hide => self.hide(Close::Asked),
                    ToggleAction::Open | ToggleAction::Switch => self.open(anchor),
                    ToggleAction::Ignore => {}
                },
                "show" => self.open(anchor),
                "hide" => self.hide(Close::Asked),
                _ => self.open(anchor),
            },
            Msg::Refresh => self.refresh(),
        }
    }

    fn open(self: &Rc<Self>, anchor: Option<Anchor>) {
        let b = self.clone();
        self.drawer.open(anchor, move |_| {
            b.refresh();
        });
    }

    fn hide(self: &Rc<Self>, why: Close) {
        self.drawer.close(why);
    }

    fn refresh(&self) {
        let prefs = ThemePrefs::load();
        let wp = prefs.wallpaper_sync;
        *self.prefs.borrow_mut() = prefs;
        let active = palette::active_theme();
        self.render_state(active, wp);
    }

    fn render_state(&self, active: ThemeId, wp: bool) {
        let mode = if active.is_light() { "light" } else { "dark" };
        self.header
            .set_sub(&format!("Suite theme ({})", active.as_str()));
        self.header.set_tone(Status::Frost, mode);

        self.syncing_switch.set(true);
        self.wp_switch.set_active(wp);
        self.syncing_switch.set(false);

        for (id, btn) in &self.cards {
            if *id == active {
                btn.add_css_class("active");
            } else {
                btn.remove_css_class("active");
            }
        }
    }

    pub fn quit(&self, app: &gtk::Application) {
        self.drawer.quit(app);
    }

    pub fn shoot(self: &Rc<Self>, out: PathBuf, app: gtk::Application) {
        let b = self.clone();
        self.drawer.open(None, move |_| {
            b.refresh();
        });
        self.drawer.shoot(out, Duration::from_millis(250), app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_css_for_all_eight_themes() {
        let css = app_css();
        for id in ThemeId::ALL {
            assert!(css.contains(&format!(".pcard-{}", id.as_str())));
        }
    }
}

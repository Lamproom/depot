//! Default Apps (`xdg-mime` / `xdg-terminals.list`) sub-view inside the
//! `Portals` tab: top status banner, health diagnostics, 10 built-in categories
//! with scaled dropdowns and Pin/Use-for-all actions, and searchable raw
//! MIME/scheme overrides with inline app pickers.

use crate::kit::{self, Emphasis, Mark, Tone};
use depot_core::defaults::{
    self, BrowserRoutingConfig, CATEGORIES, CategoryHealth, CategoryStatus, DefaultsAudit,
    DefaultsConfig, DefaultsEnv, DesktopCatalog, IssueSeverity, MimeOverviewRow,
};
use depot_core::text::clean;
use gtk::prelude::*;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

const MAX_RAW_ROWS: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawFilter {
    All,
    Overrides,
    Schemes,
    Issues,
}

impl RawFilter {
    fn label(self) -> &'static str {
        match self {
            RawFilter::All => "All",
            RawFilter::Overrides => "Overrides",
            RawFilter::Schemes => "Schemes",
            RawFilter::Issues => "Issues",
        }
    }

    const ALL: &'static [RawFilter] = &[
        RawFilter::All,
        RawFilter::Overrides,
        RawFilter::Schemes,
        RawFilter::Issues,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct CandidateChoice {
    pub desktop_file: String,
    pub display_name: String,
    #[serde(default)]
    pub no_display: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DefaultsViewFixture {
    pub audit: DefaultsAudit,
    #[serde(default)]
    pub has_defaults_toml: bool,
    #[serde(default)]
    pub category_candidates: BTreeMap<String, Vec<CandidateChoice>>,
    #[serde(default)]
    pub raw_rows: Vec<MimeOverviewRow>,
    #[serde(default)]
    pub mime_candidates: BTreeMap<String, Vec<CandidateChoice>>,
    #[serde(default)]
    pub search_query: String,
    #[serde(default)]
    pub expanded_mime: Option<String>,
}

struct LoadedData {
    audit: DefaultsAudit,
    has_defaults_toml: bool,
    browser_routing: BrowserRoutingConfig,
    category_candidates: BTreeMap<String, Vec<CandidateChoice>>,
    raw_rows: Vec<MimeOverviewRow>,
    mime_candidates: BTreeMap<String, Vec<CandidateChoice>>,
}

#[derive(Clone, PartialEq, Eq)]
struct CategoriesKey {
    categories: Vec<CategoryStatus>,
    candidates: BTreeMap<String, Vec<CandidateChoice>>,
}

pub struct DefaultsView {
    pub root: gtk::Box,
    note_box: gtk::Box,
    note_label: gtk::Label,
    health_box: gtk::Box,
    routing_box: gtk::Box,
    categories_box: gtk::Box,
    raw_count_badge: gtk::Label,
    filter_buttons: Vec<(RawFilter, gtk::Button)>,
    results_box: gtk::Box,
    window: RefCell<Option<gtk::Window>>,
    shot: bool,
    focus_raw_shot: bool,
    fixture: Option<DefaultsViewFixture>,
    data: RefCell<LoadedData>,
    last_cat_key: RefCell<Option<CategoriesKey>>,
    refreshing: Rc<Cell<bool>>,
    pending_refresh: Rc<Cell<bool>>,
    filter: Cell<RawFilter>,
    query: RefCell<String>,
    expanded_mime: RefCell<Option<String>>,
    status_note: RefCell<Option<(String, bool)>>,
    rebuilding: Rc<Cell<bool>>,
    on_change: Rc<dyn Fn()>,
    has_alert: Cell<bool>,
}

impl DefaultsView {
    pub fn new(shot: bool, on_change: impl Fn() + 'static) -> Rc<Self> {
        let fixture = if shot {
            std::env::var_os("DEPOT_DEFAULTS_FIXTURE")
                .and_then(|p| std::fs::read_to_string(p).ok())
                .and_then(|raw| serde_json::from_str::<DefaultsViewFixture>(&raw).ok())
        } else {
            None
        };
        let focus_raw_shot = shot
            && std::env::var_os("DEPOT_DEFAULTS_FOCUS_RAW")
                .is_some_and(|v| v == "1" || v == "true");

        let initial_query = fixture
            .as_ref()
            .map(|f| f.search_query.clone())
            .unwrap_or_default();
        let initial_expanded = fixture.as_ref().and_then(|f| f.expanded_mime.clone());
        let initial_data = match &fixture {
            Some(f) => LoadedData {
                audit: f.audit.clone(),
                has_defaults_toml: f.has_defaults_toml,
                browser_routing: BrowserRoutingConfig::default(),
                category_candidates: f.category_candidates.clone(),
                raw_rows: f.raw_rows.clone(),
                mime_candidates: f.mime_candidates.clone(),
            },
            None => LoadedData {
                audit: DefaultsAudit::default(),
                has_defaults_toml: false,
                browser_routing: BrowserRoutingConfig::default(),
                category_candidates: BTreeMap::new(),
                raw_rows: Vec::new(),
                mime_candidates: BTreeMap::new(),
            },
        };

        let body = gtk::Box::new(gtk::Orientation::Vertical, 9);
        body.set_margin_end(2);
        let (overlay, _scroll) = kit::scroll_body(&body, 616);

        // Status note sits at the top so action results and errors are visible
        // immediately without scrolling past raw MIME rows.
        let note_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        note_box.add_css_class("def-note");
        note_box.set_visible(false);
        let note_label = kit::wrapped("", &["k-detail"]);
        note_box.append(&note_label);

        let health_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let routing_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let categories_box = gtk::Box::new(gtk::Orientation::Vertical, 0);

        // Raw MIME card keeps Entry and filter chips alive across rebuilds so
        // typing never drops focus.
        let raw_card = kit::card(None, Emphasis::Quiet);
        let raw_count_badge = kit::badge("0 tracked", Tone::Frost);
        raw_count_badge.add_css_class("num");
        raw_card.append(&kit::heading(
            "RAW MIME & SCHEMES",
            Some(raw_count_badge.upcast_ref()),
            None,
        ));

        let search_entry = gtk::Entry::new();
        search_entry.set_placeholder_text(Some("Filter MIME type, scheme, or app..."));
        search_entry.add_css_class("compact-entry");
        search_entry.set_hexpand(true);
        if !initial_query.is_empty() {
            search_entry.set_text(&initial_query);
        }
        raw_card.append(&search_entry);

        let chip_wrap = kit::WrapBox::new(5, 4);
        let mut filter_buttons = Vec::with_capacity(RawFilter::ALL.len());
        for &f in RawFilter::ALL {
            let btn = gtk::Button::with_label(f.label());
            btn.add_css_class("flat-chip");
            btn.add_css_class("def-chip");
            btn.set_focus_on_click(false);
            if f == RawFilter::All {
                btn.add_css_class("k-active");
            }
            chip_wrap.append(&btn);
            filter_buttons.push((f, btn));
        }
        raw_card.append(&chip_wrap);

        let results_box = gtk::Box::new(gtk::Orientation::Vertical, 5);
        raw_card.append(&results_box);

        body.append(&note_box);
        body.append(&health_box);
        body.append(&routing_box);
        body.append(&categories_box);
        body.append(&raw_card);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&overlay);

        let this = Rc::new(Self {
            root,
            note_box,
            note_label,
            health_box,
            routing_box,
            categories_box,
            raw_count_badge,
            filter_buttons,
            results_box,
            window: RefCell::new(None),
            shot,
            focus_raw_shot,
            fixture,
            data: RefCell::new(initial_data),
            last_cat_key: RefCell::new(None),
            refreshing: Rc::new(Cell::new(false)),
            pending_refresh: Rc::new(Cell::new(false)),
            filter: Cell::new(RawFilter::All),
            query: RefCell::new(initial_query),
            expanded_mime: RefCell::new(initial_expanded),
            status_note: RefCell::new(None),
            rebuilding: Rc::new(Cell::new(false)),
            on_change: Rc::new(on_change),
            has_alert: Cell::new(false),
        });

        let w = Rc::downgrade(&this);
        search_entry.connect_changed(move |e| {
            if let Some(t) = w.upgrade() {
                *t.query.borrow_mut() = e.text().to_string();
                t.rebuild_raw_results();
            }
        });

        for (f, btn) in &this.filter_buttons {
            let filter_val = *f;
            let w = Rc::downgrade(&this);
            btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    t.filter.set(filter_val);
                    t.sync_filter_chips();
                    t.rebuild_raw_results();
                }
            });
        }

        if this.fixture.is_some() {
            this.rebuild_all();
        } else if !shot {
            this.refresh();
        }
        this
    }

    pub fn bind_window(&self, win: &gtk::Window) {
        *self.window.borrow_mut() = Some(win.clone());
    }

    pub fn has_alert(&self) -> bool {
        self.has_alert.get()
    }

    pub fn refresh(self: &Rc<Self>) {
        if self.fixture.is_some() || self.shot {
            self.rebuild_all();
            return;
        }
        if self.refreshing.get() {
            self.pending_refresh.set(true);
            return;
        }
        self.refreshing.set(true);
        let (tx, rx) = async_channel::bounded::<LoadedData>(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(load_live_data());
        });
        let w = Rc::downgrade(self);
        gtk::glib::spawn_future_local(async move {
            let Ok(loaded) = rx.recv().await else {
                if let Some(t) = w.upgrade() {
                    t.refreshing.set(false);
                    if t.pending_refresh.replace(false) {
                        t.refresh();
                    }
                }
                return;
            };
            let Some(t) = w.upgrade() else {
                return;
            };
            t.refreshing.set(false);
            *t.data.borrow_mut() = loaded;
            t.rebuild_all();
            (t.on_change)();
            if t.pending_refresh.replace(false) {
                t.refresh();
            }
        });
    }

    fn spawn_action_and_refresh(
        self: &Rc<Self>,
        work: impl FnOnce() -> Result<String, String> + Send + 'static,
    ) {
        let (tx, rx) = async_channel::bounded::<(Result<String, String>, Option<LoadedData>)>(1);
        let reload = self.fixture.is_none() && !self.shot;
        std::thread::spawn(move || {
            let res = work();
            let loaded = reload.then(load_live_data);
            let _ = tx.send_blocking((res, loaded));
        });
        let w = Rc::downgrade(self);
        gtk::glib::spawn_future_local(async move {
            let Ok((res, loaded)) = rx.recv().await else {
                return;
            };
            let Some(t) = w.upgrade() else {
                return;
            };
            match res {
                Ok(msg) => *t.status_note.borrow_mut() = Some((msg, false)),
                Err(msg) => *t.status_note.borrow_mut() = Some((format!("Error: {msg}"), true)),
            }
            if let Some(data) = loaded {
                *t.data.borrow_mut() = data;
            }
            // Always force category dropdowns to rebuild so a failed write snaps
            // the widget back to the real live handler.
            *t.last_cat_key.borrow_mut() = None;
            t.rebuild_all();
            (t.on_change)();
        });
    }

    fn sync_filter_chips(&self) {
        let active = self.filter.get();
        for (f, btn) in &self.filter_buttons {
            if *f == active {
                btn.add_css_class("k-active");
            } else {
                btn.remove_css_class("k-active");
            }
        }
    }

    fn rebuild_all(self: &Rc<Self>) {
        self.rebuilding.set(true);
        self.sync_note();
        self.rebuild_health();
        self.rebuild_routing();
        self.rebuild_categories_if_changed();
        self.sync_filter_chips();
        self.rebuild_raw_results();
        self.rebuilding.set(false);
    }

    fn rebuild_routing(&self) {
        let win = self.window.borrow().clone();
        Self::clear_if_focused(win.as_ref(), &self.routing_box);
        let data = self.data.borrow();
        let routing = &data.browser_routing;
        if routing.rules.is_empty() || self.focus_raw_shot {
            self.routing_box.set_visible(false);
            return;
        }
        self.routing_box.set_visible(true);
        let card = kit::card(None, Emphasis::Quiet);
        let total_patterns: usize = routing.rules.iter().map(|r| r.patterns.len()).sum();
        let badge = kit::badge(&format!("{total_patterns} patterns"), Tone::Frost);
        badge.add_css_class("num");
        card.append(&kit::heading(
            "BROWSER PROFILE ROUTING",
            Some(badge.upcast_ref()),
            None,
        ));
        for rule in &routing.rules {
            let zone_label = if rule.zone.is_empty() {
                "custom"
            } else {
                rule.zone.as_str()
            };
            let tone = match zone_label {
                "work" => Tone::Caution,
                "personal" => Tone::Frost,
                _ => Tone::Idle,
            };
            let preview: Vec<&str> = rule.patterns.iter().take(4).map(String::as_str).collect();
            let mut detail = preview.join(", ");
            if rule.patterns.len() > 4 {
                detail.push_str(&format!(" (+{} more)", rule.patterns.len() - 4));
            }
            card.append(&kit::mark_row_detail(
                Mark::Note,
                &format!("{} -> {}", clean(zone_label, 18), clean(&rule.profile, 18)),
                &format!("{} rule(s)", rule.patterns.len()),
                Some(tone),
                Some(&clean(&detail, 120)),
            ));
        }
        if !routing.default_profile.trim().is_empty() {
            card.append(&kit::label(
                &format!("Default fallback: {}", routing.default_profile.trim()),
                &["k-detail", "dim"],
            ));
        }
        self.routing_box.append(&card);
    }

    fn sync_note(&self) {
        match self.status_note.borrow().as_ref() {
            Some((msg, is_err)) if !msg.is_empty() => {
                self.note_label.set_text(msg);
                self.note_box.remove_css_class("def-note-err");
                self.note_label.remove_css_class("k-stop");
                if *is_err {
                    self.note_box.add_css_class("def-note-err");
                    self.note_label.add_css_class("k-stop");
                }
                self.note_box.set_visible(true);
            }
            _ => self.note_box.set_visible(false),
        }
    }

    fn clear_if_focused(win: Option<&gtk::Window>, container: &gtk::Box) {
        let clear_win = win.filter(|w| {
            let target = container.clone().upcast::<gtk::Widget>();
            let mut cur = gtk::prelude::GtkWindowExt::focus(*w);
            while let Some(node) = cur {
                if node == target {
                    return true;
                }
                cur = node.parent();
            }
            false
        });
        kit::clear_focus_and_children(clear_win, container);
    }

    fn rebuild_health(self: &Rc<Self>) {
        let win = self.window.borrow().clone();
        Self::clear_if_focused(win.as_ref(), &self.health_box);
        let data = self.data.borrow();
        let audit = &data.audit;
        // Only raise the persistent tab alert badge for real failures, dead
        // entries, or desktop shadows (not optional unset categories or manual overrides).
        let urgent = audit
            .issues
            .iter()
            .any(|i| i.severity == IssueSeverity::Fail)
            || audit.dead_count > 0
            || audit.shadow_count > 0;
        self.has_alert.set(urgent);

        if audit.issues.is_empty() || self.focus_raw_shot {
            self.health_box.set_visible(false);
            return;
        }
        self.health_box.set_visible(true);

        let top_tone = if audit
            .issues
            .iter()
            .any(|i| i.severity == IssueSeverity::Fail)
        {
            Tone::Stop
        } else {
            Tone::Caution
        };
        let card = kit::card(Some(top_tone), Emphasis::Tint);
        let badge_txt = format!("{} issue(s)", audit.issues.len());
        let badge = kit::badge(&badge_txt, top_tone);
        badge.add_css_class("num");
        card.append(&kit::heading(
            "DEFAULT APPS HEALTH",
            Some(badge.upcast_ref()),
            Some(top_tone),
        ));

        let show_n = audit.issues.len().min(6);
        for issue in &audit.issues[..show_n] {
            let (mark, tone) = match issue.severity {
                IssueSeverity::Fail => (Mark::Fail, Tone::Stop),
                IssueSeverity::Warn => (Mark::Warn, Tone::Caution),
            };
            card.append(&kit::mark_row_detail(
                mark,
                &clean(&issue.target, 36),
                "",
                Some(tone),
                Some(&clean(&issue.message, 120)),
            ));
        }
        if audit.issues.len() > show_n {
            card.append(&kit::label(
                &format!(
                    "+{} more issue(s). Run `lamproom defaults doctor` for the full list.",
                    audit.issues.len() - show_n
                ),
                &["k-detail", "dim", "num"],
            ));
        }

        let actions = kit::WrapBox::new(6, 4);
        let interactive = self.fixture.is_none();

        if audit.dead_count > 0 {
            let prune_btn = gtk::Button::with_label("Prune dead");
            prune_btn.add_css_class("flat-chip");
            prune_btn.add_css_class("def-chip");
            prune_btn.set_focus_on_click(false);
            prune_btn.set_sensitive(interactive);
            let w = Rc::downgrade(self);
            prune_btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    t.spawn_action_and_refresh(|| {
                        let env = DefaultsEnv::from_process();
                        let catalog = DesktopCatalog::load(&env);
                        match defaults::prune(&env, &catalog, false) {
                            Ok(r) => Ok(format!("Pruned {} dead entry/entries.", r.removed.len())),
                            Err(e) => Err(format!("{e:#}")),
                        }
                    });
                }
            });
            actions.append(&prune_btn);
        }

        if data.has_defaults_toml {
            let apply_btn = gtk::Button::with_label("Apply defaults.toml");
            apply_btn.add_css_class("flat-chip");
            apply_btn.add_css_class("def-chip");
            apply_btn.set_focus_on_click(false);
            apply_btn.set_sensitive(interactive);
            let w = Rc::downgrade(self);
            apply_btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    t.spawn_action_and_refresh(|| {
                        let env = DefaultsEnv::from_process();
                        let catalog = DesktopCatalog::load(&env);
                        let cfg = match DefaultsConfig::load(&env) {
                            Ok(Some(c)) => c,
                            Ok(None) => return Err("defaults.toml not found".into()),
                            Err(e) => return Err(format!("{e:#}")),
                        };
                        let plan = defaults::plan_apply(&env, &catalog, &cfg, false)
                            .map_err(|e| format!("{e:#}"))?;
                        match defaults::execute_apply(&env, &plan) {
                            Ok(res) => {
                                let mut parts = vec![format!(
                                    "Applied {} mime change(s), terminal={}, {} conflict(s) kept",
                                    res.wrote_mime, res.wrote_terminal, res.conflicts
                                )];
                                if res.skipped_missing > 0 {
                                    parts.push(format!("{} missing skipped", res.skipped_missing));
                                }
                                if res.invalid > 0 {
                                    parts.push(format!("{} invalid", res.invalid));
                                }
                                Ok(format!("{}.", parts.join(", ")))
                            }
                            Err(e) => Err(format!("{e:#}")),
                        }
                    });
                }
            });
            actions.append(&apply_btn);
        }

        if audit.dead_count > 0 || data.has_defaults_toml {
            card.append(&actions);
        }
        self.health_box.append(&card);
    }

    fn rebuild_categories_if_changed(self: &Rc<Self>) {
        if self.focus_raw_shot {
            self.categories_box.set_visible(false);
            return;
        }
        self.categories_box.set_visible(true);
        let data = self.data.borrow();
        let next_key = CategoriesKey {
            categories: data.audit.categories.clone(),
            candidates: data.category_candidates.clone(),
        };
        if self.last_cat_key.borrow().as_ref() == Some(&next_key) {
            return;
        }
        *self.last_cat_key.borrow_mut() = Some(next_key);

        let win = self.window.borrow().clone();
        Self::clear_if_focused(win.as_ref(), &self.categories_box);

        let card = kit::card(None, Emphasis::Quiet);
        let badge = kit::badge(&format!("{} categories", CATEGORIES.len()), Tone::Frost);
        badge.add_css_class("num");
        card.append(&kit::heading(
            "CORE CATEGORIES",
            Some(badge.upcast_ref()),
            None,
        ));

        let grid = gtk::Grid::new();
        grid.set_column_homogeneous(true);
        grid.set_column_spacing(8);
        grid.set_row_spacing(8);

        for (idx, st) in data.audit.categories.iter().enumerate() {
            let candidates = data
                .category_candidates
                .get(&st.slug)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let cell = self.build_category_cell(st, candidates);
            let col = (idx % 2) as i32;
            let row = (idx / 2) as i32;
            grid.attach(&cell, col, row, 1, 1);
        }
        card.append(&grid);
        self.categories_box.append(&card);
    }

    fn build_category_cell(
        self: &Rc<Self>,
        st: &CategoryStatus,
        candidates: &[CandidateChoice],
    ) -> gtk::Box {
        let cell = gtk::Box::new(gtk::Orientation::Vertical, 4);
        cell.add_css_class("k-row");
        match st.health {
            CategoryHealth::Broken => cell.add_css_class("k-stop"),
            CategoryHealth::Split => cell.add_css_class("k-caution"),
            _ => {}
        }

        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let title = kit::ellipsized(&st.label, &["k-row-title"], gtk::pango::EllipsizeMode::End);
        title.set_hexpand(true);
        top.append(&title);

        let badge_tone = match st.health {
            CategoryHealth::Ok => Tone::Go,
            CategoryHealth::Fallback => Tone::Frost,
            CategoryHealth::Split | CategoryHealth::Unset => Tone::Caution,
            CategoryHealth::Broken => Tone::Stop,
        };
        top.append(&kit::badge(st.health.label(), badge_tone));
        cell.append(&top);

        let mut items: Vec<(String, String)> = Vec::new();
        let mut selected_idx: u32 = 0;

        if let Some(eff) = &st.effective {
            let present = candidates.iter().any(|c| &c.desktop_file == eff);
            if !present {
                let lbl = st.effective_name.as_deref().unwrap_or(eff).to_owned();
                items.push((eff.clone(), clean(&lbl, 40)));
            }
        } else if let Some((_, dead)) = st.dead_defaults.first() {
            items.push((dead.clone(), format!("{} (missing)", clean(dead, 28))));
        } else {
            items.push((String::new(), "(unset)".to_owned()));
        }

        for c in candidates {
            let lbl = if c.no_display {
                let stem = c
                    .desktop_file
                    .strip_suffix(".desktop")
                    .unwrap_or(&c.desktop_file);
                format!("{} ({stem})", clean(&c.display_name, 30))
            } else {
                clean(&c.display_name, 40)
            };
            items.push((c.desktop_file.clone(), lbl));
        }

        if let Some(eff) = &st.effective
            && let Some(pos) = items.iter().position(|(id, _)| id == eff)
        {
            selected_idx = pos as u32;
        }

        let model = gtk::StringList::new(
            &items
                .iter()
                .map(|(_, lbl)| lbl.as_str())
                .collect::<Vec<_>>(),
        );
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, obj| {
            let li = obj.downcast_ref::<gtk::ListItem>().expect("ListItem");
            let lbl = gtk::Label::new(None);
            lbl.set_xalign(0.0);
            lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
            lbl.set_max_width_chars(24);
            lbl.add_css_class("def-dd-label");
            li.set_child(Some(&lbl));
        });
        factory.connect_bind(|_, obj| {
            let li = obj.downcast_ref::<gtk::ListItem>().expect("ListItem");
            let lbl = li.child().and_downcast::<gtk::Label>().expect("Label");
            if let Some(s) = li.item().and_downcast::<gtk::StringObject>() {
                lbl.set_text(&s.string());
            }
        });

        let dd = gtk::DropDown::new(Some(model), None::<gtk::Expression>);
        dd.add_css_class("def-dd");
        dd.set_factory(Some(&factory));
        dd.set_selected(selected_idx);
        dd.set_hexpand(true);
        dd.set_focus_on_click(false);
        dd.set_sensitive(self.fixture.is_none() && !items.is_empty());

        let ids: Vec<String> = items.into_iter().map(|(id, _)| id).collect();
        let slug = st.slug.clone();
        let rebuilding = self.rebuilding.clone();
        let w = Rc::downgrade(self);
        dd.connect_selected_notify(move |dd| {
            if rebuilding.get() {
                return;
            }
            let idx = dd.selected() as usize;
            let Some(app_id) = ids.get(idx).filter(|s| !s.is_empty()).cloned() else {
                return;
            };
            let slug = slug.clone();
            if let Some(t) = w.upgrade() {
                t.spawn_action_and_refresh(move || {
                    let env = DefaultsEnv::from_process();
                    let catalog = DesktopCatalog::load(&env);
                    match defaults::set_category_default(&env, &catalog, &slug, &app_id, false) {
                        Ok(warns) => {
                            if let Some(first) = warns.first() {
                                Ok(format!("Set {slug} -> {app_id} (warning: {first})"))
                            } else {
                                Ok(format!("Set {slug} -> {app_id}."))
                            }
                        }
                        Err(e) => Err(format!("{e:#}")),
                    }
                });
            }
        });
        cell.append(&dd);

        let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let sub = match (&st.effective, st.dead_defaults.first()) {
            (Some(eff), _) => {
                if let Some(lost) = st.shadowed_user_default.as_deref() {
                    format!("{eff} · overrides {lost}")
                } else {
                    format!("{} · {}", eff, st.source.label())
                }
            }
            (None, Some((_, dead))) => format!("missing: {dead}"),
            (None, None) => "no handler configured".to_owned(),
        };
        let sub_lbl = kit::ellipsized(&sub, &["k-row-sub"], gtk::pango::EllipsizeMode::Middle);
        sub_lbl.set_hexpand(true);
        bottom.append(&sub_lbl);

        // Provide an explicit button to pin fallbacks or unify split categories
        // even when the desired app is already selected in the dropdown.
        if let Some(eff) = &st.effective
            && matches!(st.health, CategoryHealth::Fallback | CategoryHealth::Split)
        {
            let lbl = if st.health == CategoryHealth::Fallback {
                "Pin"
            } else {
                "Use for all"
            };
            let act_btn = gtk::Button::with_label(lbl);
            act_btn.add_css_class("flat-chip");
            act_btn.add_css_class("def-chip");
            act_btn.set_focus_on_click(false);
            act_btn.set_sensitive(self.fixture.is_none());
            let slug = st.slug.clone();
            let app_id = eff.clone();
            let w = Rc::downgrade(self);
            act_btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    let slug = slug.clone();
                    let app_id = app_id.clone();
                    t.spawn_action_and_refresh(move || {
                        let env = DefaultsEnv::from_process();
                        let catalog = DesktopCatalog::load(&env);
                        match defaults::set_category_default(&env, &catalog, &slug, &app_id, false)
                        {
                            Ok(warns) => {
                                if let Some(first) = warns.first() {
                                    Ok(format!(
                                        "Set all {slug} MIME types -> {app_id} (warning: {first})"
                                    ))
                                } else {
                                    Ok(format!("Set all {slug} MIME types -> {app_id}."))
                                }
                            }
                            Err(e) => Err(format!("{e:#}")),
                        }
                    });
                }
            });
            bottom.append(&act_btn);
        }

        cell.append(&bottom);
        cell
    }

    fn rebuild_raw_results(self: &Rc<Self>) {
        let win = self.window.borrow().clone();
        Self::clear_if_focused(win.as_ref(), &self.results_box);
        let data = self.data.borrow();
        let filter = self.filter.get();
        let q = self.query.borrow().trim().to_ascii_lowercase();
        let expanded = self.expanded_mime.borrow().clone();

        self.raw_count_badge
            .set_text(&format!("{} tracked", data.raw_rows.len()));

        let matched: Vec<&MimeOverviewRow> = data
            .raw_rows
            .iter()
            .filter(|r| match filter {
                RawFilter::All => true,
                RawFilter::Overrides => r.is_user_override,
                RawFilter::Schemes => r.is_scheme,
                RawFilter::Issues => r.has_issue,
            })
            .filter(|r| {
                if q.is_empty() {
                    return true;
                }
                r.mime.to_ascii_lowercase().contains(&q)
                    || r.effective
                        .as_deref()
                        .is_some_and(|e| e.to_ascii_lowercase().contains(&q))
                    || r.effective_name
                        .as_deref()
                        .is_some_and(|n| n.to_ascii_lowercase().contains(&q))
            })
            .collect();

        if matched.is_empty() {
            self.results_box.append(&kit::label(
                "No MIME types match the current filter.",
                &["k-detail", "dim"],
            ));
            return;
        }

        let total = matched.len();
        for row_data in matched.into_iter().take(MAX_RAW_ROWS) {
            let is_open = expanded.as_deref() == Some(row_data.mime.as_str());
            let row = gtk::Box::new(gtk::Orientation::Vertical, 4);
            row.add_css_class("k-row");
            if row_data.has_issue {
                row.add_css_class("k-caution");
            }

            let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let mime_lbl = kit::ellipsized(
                &row_data.mime,
                &["k-mark-text", "mono"],
                gtk::pango::EllipsizeMode::Middle,
            );
            mime_lbl.set_hexpand(true);
            top.append(&mime_lbl);

            let (badge_txt, badge_tone) = if row_data.shadowed_by.is_some() {
                ("shadowed", Tone::Caution)
            } else if row_data.has_issue {
                ("issue", Tone::Stop)
            } else {
                (
                    row_data.source.label(),
                    if row_data.source.is_explicit() {
                        Tone::Go
                    } else {
                        Tone::Frost
                    },
                )
            };
            top.append(&kit::badge(badge_txt, badge_tone));

            let toggle_btn = gtk::Button::with_label(if is_open { "Close" } else { "Change" });
            toggle_btn.add_css_class("flat-chip");
            toggle_btn.add_css_class("def-chip");
            toggle_btn.set_focus_on_click(false);
            let mime_key = row_data.mime.clone();
            let w = Rc::downgrade(self);
            toggle_btn.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    let mut exp = t.expanded_mime.borrow_mut();
                    if exp.as_deref() == Some(mime_key.as_str()) {
                        *exp = None;
                    } else {
                        *exp = Some(mime_key.clone());
                    }
                    drop(exp);
                    t.rebuild_raw_results();
                }
            });
            top.append(&toggle_btn);
            row.append(&top);

            let eff_txt = match (&row_data.effective, &row_data.effective_name) {
                (Some(id), Some(name)) => format!("{} ({id})", clean(name, 36)),
                (Some(id), None) => id.clone(),
                (None, _) => "unset".to_owned(),
            };
            row.append(&kit::ellipsized(
                &eff_txt,
                &["k-row-sub"],
                gtk::pango::EllipsizeMode::End,
            ));
            if let Some(file) = &row_data.shadowed_by {
                let shadow_line = match &row_data.shadowed_user_default {
                    Some(lost) => format!("via {file}, overrides {lost}"),
                    None => format!("via {file}"),
                };
                row.append(&kit::wrapped(&shadow_line, &["k-detail", "k-caution"]));
            }

            if is_open {
                let candidates = data
                    .mime_candidates
                    .get(&row_data.mime)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);

                let picker = kit::WrapBox::new(5, 4);
                if candidates.is_empty() {
                    picker.append(&kit::label(
                        "No installed handlers declare this MIME type.",
                        &["k-detail", "dim"],
                    ));
                } else {
                    for c in candidates {
                        let lbl = if c.no_display {
                            format!("{} *", clean(&c.display_name, 26))
                        } else {
                            clean(&c.display_name, 28)
                        };
                        let btn = gtk::Button::with_label(&lbl);
                        btn.add_css_class("flat-chip");
                        btn.add_css_class("def-chip");
                        btn.set_tooltip_text(Some(&c.desktop_file));
                        btn.set_focus_on_click(false);
                        if row_data.effective.as_deref() == Some(c.desktop_file.as_str()) {
                            btn.add_css_class("k-active");
                        }
                        btn.set_sensitive(self.fixture.is_none());
                        let m = row_data.mime.clone();
                        let app_id = c.desktop_file.clone();
                        let w = Rc::downgrade(self);
                        btn.connect_clicked(move |_| {
                            if let Some(t) = w.upgrade() {
                                *t.expanded_mime.borrow_mut() = None;
                                let m = m.clone();
                                let app_id = app_id.clone();
                                t.spawn_action_and_refresh(move || {
                                    let env = DefaultsEnv::from_process();
                                    let catalog = DesktopCatalog::load(&env);
                                    match defaults::set_mime_default(
                                        &env, &catalog, &m, &app_id, false,
                                    ) {
                                        Ok(warns) => {
                                            if let Some(first) = warns.first() {
                                                Ok(format!(
                                                    "Set {m} -> {app_id} (warning: {first})"
                                                ))
                                            } else {
                                                Ok(format!("Set {m} -> {app_id}."))
                                            }
                                        }
                                        Err(e) => Err(format!("{e:#}")),
                                    }
                                });
                            }
                        });
                        picker.append(&btn);
                    }
                }
                row.append(&picker);
            }

            self.results_box.append(&row);
        }

        if total > MAX_RAW_ROWS {
            self.results_box.append(&kit::label(
                &format!(
                    "Showing {MAX_RAW_ROWS} of {total} matches. Narrow the filter to see more."
                ),
                &["k-detail", "dim", "num"],
            ));
        }
    }
}

fn load_live_data() -> LoadedData {
    let env = DefaultsEnv::from_process();
    let catalog = DesktopCatalog::load(&env);
    let (cfg, cfg_err) = match DefaultsConfig::load(&env) {
        Ok(c) => (c, None),
        Err(e) => (None, Some(format!("{e:#}"))),
    };
    let has_defaults_toml = env.defaults_toml_path().exists();
    let browser_routing = cfg
        .as_ref()
        .map(|c| c.browser_routing.clone())
        .unwrap_or_default();
    let audit =
        defaults::audit_defaults_with_cfg_error(&env, &catalog, cfg.as_ref(), cfg_err.as_deref());
    let mut category_candidates = BTreeMap::new();
    for cat in CATEGORIES {
        let list = catalog
            .candidates_for_category(cat, &env.desktops)
            .into_iter()
            .map(|e| CandidateChoice {
                desktop_file: e.desktop_file.clone(),
                display_name: e.display_name().to_owned(),
                no_display: e.no_display,
            })
            .collect();
        category_candidates.insert(cat.slug.to_owned(), list);
    }
    let mime_candidates = catalog
        .all_mime_candidates(&env.desktops)
        .into_iter()
        .map(|(m, list)| {
            (
                m,
                list.into_iter()
                    .map(|e| CandidateChoice {
                        desktop_file: e.desktop_file.clone(),
                        display_name: e.display_name().to_owned(),
                        no_display: e.no_display,
                    })
                    .collect(),
            )
        })
        .collect();
    let raw_rows = defaults::list_mime_overview(&env, &catalog);
    LoadedData {
        audit,
        has_defaults_toml,
        browser_routing,
        category_candidates,
        raw_rows,
        mime_candidates,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn style_css_obeys_tablet_ui_invariants() {
        let raw = include_str!("style.css");
        // Strip block comments cleanly so multi-line comments never interfere.
        let mut css = String::with_capacity(raw.len());
        let mut rest = raw;
        while let Some(start) = rest.find("/*") {
            css.push_str(&rest[..start]);
            if let Some(end) = rest[start + 2..].find("*/") {
                rest = &rest[start + 2 + end + 2..];
            } else {
                rest = "";
                break;
            }
        }
        css.push_str(rest);

        for block in css.split('}') {
            let Some((selector_raw, decls)) = block.split_once('{') else {
                continue;
            };
            let selector = selector_raw.trim();
            let is_tint_sel = selector.contains(".k-tint")
                || selector.contains(".k-selected")
                || selector.contains(".k-row.k-caution")
                || selector.contains(".k-row.k-burn")
                || selector.contains(".k-row.k-stop");
            for decl in decls.split(';') {
                let d = decl.trim();
                if d.is_empty() {
                    continue;
                }
                let Some((prop_raw, val_raw)) = d.split_once(':') else {
                    continue;
                };
                let prop = prop_raw.trim();
                let val = val_raw.trim();
                let lower = val.to_ascii_lowercase();

                // Zero hex color literals.
                let bytes = val.as_bytes();
                for (i, &b) in bytes.iter().enumerate() {
                    if b == b'#' {
                        let hex_len = bytes[i + 1..]
                            .iter()
                            .take_while(|c| c.is_ascii_hexdigit())
                            .count();
                        assert!(
                            !matches!(hex_len, 3 | 4 | 6 | 8),
                            "hex color literal in '{selector}' -> {d}"
                        );
                    }
                }
                // Zero raw rgb()/rgba() color literals.
                assert!(
                    !lower.contains("rgb(") && !lower.contains("rgba("),
                    "raw rgb()/rgba() literal in '{selector}' -> {d}"
                );
                // Zero @ba_idle text colors.
                if prop == "color" {
                    assert!(
                        !val.contains("@ba_idle"),
                        "@ba_idle used as text color in '{selector}' -> {d}"
                    );
                }
                // Every em font-size must be >= 0.81em.
                if prop == "font-size"
                    && let Some(em_pos) = lower.find("em")
                {
                    let num_s = lower[..em_pos].trim();
                    if let Ok(v) = num_s.parse::<f64>() {
                        assert!(
                            v >= 0.81,
                            "font-size {v}em below 0.81em floor in '{selector}' -> {d}"
                        );
                    }
                }
                // Tint fills strictly <= 0.08.
                if is_tint_sel
                    && prop == "background"
                    && let Some(mix_pos) = lower.find("mix(")
                    && let Some(end_pos) = lower[mix_pos..].find(')')
                {
                    let inner = &lower[mix_pos + 4..mix_pos + end_pos];
                    if let Some(ratio_s) = inner.split(',').next_back()
                        && let Ok(ratio) = ratio_s.trim().parse::<f64>()
                    {
                        assert!(
                            ratio <= 0.08 + 1e-6,
                            "tint fill {ratio} exceeds 0.08 cap in '{selector}' -> {d}"
                        );
                    }
                }
            }
        }
    }
}

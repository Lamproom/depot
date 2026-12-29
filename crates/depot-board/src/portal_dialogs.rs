//! Standalone Layer-Shell `Overlay` modals invoked on demand by
//! `lamproom-portal` via `lamproom-board --portal-dialog <kind>`.
//! Supports headless `--fixture <spec.json> --shot <out.png>` PNG rendering.

use crate::kit::{self, Emphasis, Tone};
use bar_anchor::config::Config;
use bar_anchor::{look, palette};
use depot_core::portal::chord::{canonicalize_niri_chord, chords_eq};
use depot_core::portal::dialog_ipc::{
    AccessSpec, AppChoiceItem, AppChooserSpec, ApprovedShortcut, GlobalShortcutsSpec,
    PortalDialogEvent, PortalDialogRequest, PortalDialogResponse, ShortcutConflict,
};
use depot_core::text::clean;
use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk4_layer_shell::{KeyboardMode, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

const NAMESPACE: &str = "lamproom-portal-dialog";

type RebuildSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
type ChoiceGetters = Rc<RefCell<Vec<(String, Rc<dyn Fn() -> String>)>>>;

struct Styles(Vec<gtk::CssProvider>);

impl Styles {
    fn load(cfg: &Config, app_css: &str) -> Styles {
        let read = |f: Option<PathBuf>| f.and_then(|f| std::fs::read_to_string(f).ok());
        let shared = std::env::var_os("BAR_ANCHOR_STYLE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(look::shared_style_file);
        let own = look::shared_style_file()
            .as_deref()
            .and_then(|f| f.parent()?.parent())
            .map(|d| d.join("lamproom").join("style.css"));
        let palette_css = std::env::var_os("PALETTE_CSS")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(palette::theme_css_path);
        let app = gtk::STYLE_PROVIDER_PRIORITY_APPLICATION;
        let user = gtk::STYLE_PROVIDER_PRIORITY_USER;
        let sheets = [
            (app, Some(look::base_css_for(cfg))),
            (app + 1, Some(app_css.to_owned())),
            (app + 2, read(palette_css)),
            (user, read(shared)),
            (user + 1, read(own)),
        ];
        let Some(display) = gdk::Display::default() else {
            return Styles(vec![]);
        };
        let load = |(priority, css): (u32, Option<String>)| {
            let p = gtk::CssProvider::new();
            p.load_from_string(&css?);
            gtk::style_context_add_provider_for_display(&display, &p, priority);
            Some(p)
        };
        Styles(sheets.into_iter().filter_map(load).collect())
    }
}

impl Drop for Styles {
    fn drop(&mut self) {
        if let Some(display) = gdk::Display::default() {
            for p in &self.0 {
                gtk::style_context_remove_provider_for_display(&display, p);
            }
        }
    }
}

fn emit_response(resp: &PortalDialogResponse) {
    if let Ok(mut line) = serde_json::to_string(resp) {
        line.push('\n');
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
    }
}

fn read_request(fixture: Option<&str>) -> Result<PortalDialogRequest, String> {
    if let Some(path) = fixture {
        let raw = std::fs::read_to_string(path).map_err(|e| format!("reading fixture: {e}"))?;
        return serde_json::from_str(&raw).map_err(|e| format!("parsing fixture: {e}"));
    }
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("reading request stdin: {e}"))?;
    serde_json::from_str(&line).map_err(|e| format!("parsing request JSON: {e}"))
}

fn make_window(
    app: &gtk::Application,
    title: &str,
    width: f64,
    shot: bool,
    cfg: &Config,
) -> (gtk::Window, gtk::Box) {
    let win = gtk::Window::builder()
        .application(app)
        .title(title)
        .resizable(false)
        .build();
    win.add_css_class("drawer");
    win.add_css_class("portal-dialog");
    match cfg.scale {
        bar_anchor::config::Scale::Default => {}
        bar_anchor::config::Scale::Comfort => win.add_css_class("scale-comfort"),
        bar_anchor::config::Scale::Large => win.add_css_class("scale-large"),
        bar_anchor::config::Scale::Custom(_) => {}
    }
    if !shot && gtk4_layer_shell::is_supported() {
        win.init_layer_shell();
        win.set_namespace(Some(NAMESPACE));
        win.set_layer(Layer::Overlay);
        win.set_keyboard_mode(KeyboardMode::Exclusive);
    }
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
    panel.add_css_class("panel");
    panel.add_css_class("portal-modal");
    panel.set_size_request(cfg.effective_width(width) as i32, -1);
    win.set_child(Some(&panel));
    (win, panel)
}

fn shoot_window(win: &gtk::Window, panel: &gtk::Box, out: PathBuf, app: gtk::Application) {
    let target: gtk::Widget = panel.clone().upcast();
    let _win = win.clone();
    glib::timeout_add_local_once(Duration::from_millis(320), move || {
        let tries = Rc::new(Cell::new(0u32));
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let (w, h) = (target.width(), target.height());
            tries.set(tries.get() + 1);
            if w > 0 && h > 0 {
                let paintable = gtk::WidgetPaintable::new(Some(&target));
                let snap = gtk::Snapshot::new();
                paintable.snapshot(&snap, w as f64, h as f64);
                if let (Some(node), Some(renderer)) =
                    (snap.to_node(), target.native().and_then(|n| n.renderer()))
                {
                    let tex = renderer.render_texture(&node, None);
                    if tex.save_to_png(&out).is_ok() {
                        println!("{} {w}x{h}", out.display());
                        app.quit();
                        return glib::ControlFlow::Break;
                    }
                }
            }
            if tries.get() >= 30 {
                eprintln!("lamproom-board: portal dialog screenshot timed out");
                app.quit();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    });
}

pub fn run(kind: &str, fixture: Option<String>, shot: Option<String>) -> i32 {
    let req = match read_request(fixture.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("lamproom-board: portal dialog {kind}: {e}");
            return 2;
        }
    };
    let app_id = format!(
        "io.github.nathanielinman.LamproomPortalDialog.p{}",
        std::process::id()
    );
    let app = gtk::Application::builder()
        .application_id(&app_id)
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    let cfg = Config::load();
    let app_css = crate::drawer::app_css();
    let shot_out = shot.map(PathBuf::from);
    let req_cell = RefCell::new(Some(req));

    app.connect_activate(move |app| {
        let Some(req) = req_cell.borrow_mut().take() else {
            return;
        };
        let styles = Rc::new(Styles::load(&cfg, &app_css));
        let (win, panel) = match req {
            PortalDialogRequest::AppChooser(spec) => {
                build_app_chooser(app, spec, shot_out.is_some(), &cfg, styles.clone())
            }
            PortalDialogRequest::Access(spec) => {
                build_access(app, spec, shot_out.is_some(), &cfg, styles.clone())
            }
            PortalDialogRequest::GlobalShortcuts(spec) => {
                build_global_shortcuts(app, spec, shot_out.is_some(), &cfg, styles.clone())
            }
        };
        let keep_styles = RefCell::new(Some(styles));
        win.connect_destroy(move |_| {
            keep_styles.borrow_mut().take();
        });
        win.present();
        if let Some(out) = shot_out.clone() {
            shoot_window(&win, &panel, out, app.clone());
        }
    });

    app.run_with_args::<&str>(&[]).into()
}

fn spawn_event_reader(tx: async_channel::Sender<PortalDialogEvent>) {
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines().map_while(Result::ok) {
            if let Ok(ev) = serde_json::from_str::<PortalDialogEvent>(&line)
                && tx.send_blocking(ev).is_err()
            {
                break;
            }
        }
    });
}

fn build_app_chooser(
    app: &gtk::Application,
    spec: AppChooserSpec,
    shot: bool,
    cfg: &Config,
    _styles: Rc<Styles>,
) -> (gtk::Window, gtk::Box) {
    let (win, panel) = make_window(app, "Open With", 520.0, shot, cfg);

    // Header
    let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let title_col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    title_col.set_hexpand(true);
    let heading = if !spec.filename.is_empty() {
        format!("Open {}", clean(&spec.filename, 64))
    } else {
        "Choose application".into()
    };
    title_col.append(&kit::ellipsized(
        &heading,
        &["pm-title"],
        gtk::pango::EllipsizeMode::Middle,
    ));
    let sub = if !spec.uri.is_empty() {
        clean(&spec.uri, 90)
    } else if !spec.app_id.is_empty() {
        format!("Requested by {}", clean(&spec.app_id, 60))
    } else {
        "Select an application to open this item".into()
    };
    title_col.append(&kit::ellipsized(
        &sub,
        &["pm-sub"],
        gtk::pango::EllipsizeMode::Middle,
    ));
    hdr.append(&title_col);
    if !spec.content_type.is_empty() {
        let b = kit::badge(&clean(&spec.content_type, 28), Tone::Frost);
        b.set_valign(gtk::Align::Center);
        hdr.append(&b);
    }
    panel.append(&hdr);

    // Fuzzy search entry
    let search = gtk::Entry::new();
    search.add_css_class("pm-search");
    search.set_placeholder_text(Some("Search apps..."));
    panel.append(&search);

    let list_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let (scroll_ov, _scroll) = kit::scroll_body(&list_box, 300);
    panel.append(&scroll_ov);

    let choices_state = Rc::new(RefCell::new(spec.choices.clone()));
    let all_apps = Rc::new(spec.all_apps.clone());
    let show_all = Rc::new(Cell::new(spec.choices.is_empty()));
    let selected_id = Rc::new(RefCell::new(
        spec.choices
            .iter()
            .find(|c| c.is_last_choice || c.is_default)
            .or_else(|| spec.choices.first())
            .or_else(|| spec.all_apps.first())
            .map(|c| c.id.clone())
            .unwrap_or_default(),
    ));

    let set_default_chk = if !spec.content_type.is_empty() {
        let c = gtk::CheckButton::with_label(&format!(
            "Always use for {}",
            clean(&spec.content_type, 32)
        ));
        c.set_focus_on_click(false);
        panel.append(&c);
        Some(c)
    } else {
        None
    };

    let show_all_chk = gtk::CheckButton::with_label("Show all installed apps");
    show_all_chk.set_active(show_all.get());
    show_all_chk.set_focus_on_click(false);
    panel.append(&show_all_chk);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.add_css_class("actions");
    actions.set_halign(gtk::Align::End);
    let cancel_btn = gtk::Button::with_label("Cancel");
    cancel_btn.add_css_class("ghost");
    let open_btn = gtk::Button::with_label("Open");
    open_btn.add_css_class("primary");
    open_btn.set_sensitive(!selected_id.borrow().is_empty());
    actions.append(&cancel_btn);
    actions.append(&open_btn);
    panel.append(&actions);

    let finish = {
        let app = app.clone();
        let tok = spec.activation_token.clone();
        let sel = selected_id.clone();
        let def_chk = set_default_chk.clone();
        let done = Rc::new(Cell::new(false));
        move |accepted: bool| {
            if done.replace(true) {
                return;
            }
            let choice = sel.borrow().clone();
            let set_default = def_chk.as_ref().is_some_and(|c| c.is_active());
            emit_response(&PortalDialogResponse::AppChooser {
                accepted,
                choice,
                set_default,
                activation_token: tok.clone(),
            });
            app.quit();
        }
    };

    let visible_ids: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let choice_buttons: Rc<RefCell<Vec<(String, gtk::Button)>>> = Rc::new(RefCell::new(Vec::new()));
    let select_in_place: Rc<dyn Fn(&str)> = {
        let sel = selected_id.clone();
        let btns = choice_buttons.clone();
        let open_b = open_btn.clone();
        Rc::new(move |id: &str| {
            *sel.borrow_mut() = id.to_owned();
            for (bid, btn) in btns.borrow().iter() {
                if bid == id {
                    btn.add_css_class("selected");
                } else {
                    btn.remove_css_class("selected");
                }
            }
            open_b.set_sensitive(!id.is_empty());
        })
    };

    let rebuild: Rc<dyn Fn()> = {
        let win_c = win.clone();
        let list_box = list_box.clone();
        let choices_state = choices_state.clone();
        let all_apps = all_apps.clone();
        let show_all = show_all.clone();
        let search = search.clone();
        let selected_id = selected_id.clone();
        let visible_ids = visible_ids.clone();
        let choice_buttons = choice_buttons.clone();
        let select_c = select_in_place.clone();
        let open_btn = open_btn.clone();
        let finish_c = finish.clone();
        let r: Rc<dyn Fn()> = Rc::new(move || {
            let keep_search_focus = search.has_focus();
            kit::clear_focus_and_children(
                if keep_search_focus {
                    None
                } else {
                    Some(&win_c)
                },
                &list_box,
            );
            choice_buttons.borrow_mut().clear();
            let q = search.text().to_string().to_ascii_lowercase();
            let pool: Vec<AppChoiceItem> = if show_all.get() {
                let mut combined = choices_state.borrow().clone();
                for a in all_apps.iter() {
                    if !combined.iter().any(|c| c.id == a.id) {
                        combined.push(a.clone());
                    }
                }
                combined
            } else {
                choices_state.borrow().clone()
            };
            let mut filtered: Vec<AppChoiceItem> = pool
                .into_iter()
                .filter(|item| {
                    q.is_empty()
                        || item.name.to_ascii_lowercase().contains(&q)
                        || item.id.to_ascii_lowercase().contains(&q)
                        || item.comment.to_ascii_lowercase().contains(&q)
                })
                .collect();
            filtered.sort_by_key(|c| {
                (
                    !c.is_last_choice,
                    !c.is_default,
                    c.name.to_ascii_lowercase(),
                )
            });

            visible_ids.borrow_mut().clear();
            if filtered.is_empty() {
                selected_id.borrow_mut().clear();
                list_box.append(&kit::label(
                    "No matching applications found.",
                    &["k-detail", "dim"],
                ));
                open_btn.set_sensitive(false);
                return;
            }
            if !filtered.iter().any(|c| c.id == *selected_id.borrow()) {
                *selected_id.borrow_mut() = filtered[0].id.clone();
            }
            open_btn.set_sensitive(true);

            for (idx, item) in filtered.into_iter().enumerate() {
                visible_ids.borrow_mut().push(item.id.clone());
                let btn = gtk::Button::new();
                btn.add_css_class("choice-row");
                btn.set_focus_on_click(false);
                if item.id == *selected_id.borrow() {
                    btn.add_css_class("selected");
                }
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 9);
                if idx < 9 {
                    row.append(&kit::chord_chip(&format!("{}", idx + 1), None));
                }
                if !item.icon.is_empty() {
                    let img = if std::path::Path::new(&item.icon).is_file() {
                        gtk::Image::from_file(&item.icon)
                    } else if gdk::Display::default()
                        .map(|d| gtk::IconTheme::for_display(&d))
                        .is_some_and(|t| t.has_icon(&item.icon))
                    {
                        gtk::Image::from_icon_name(&item.icon)
                    } else {
                        gtk::Image::from_icon_name("application-x-executable-symbolic")
                    };
                    img.set_pixel_size(24);
                    img.set_valign(gtk::Align::Center);
                    row.append(&img);
                }
                let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
                col.set_hexpand(true);
                let title_line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                title_line.append(&kit::ellipsized(
                    &clean(&item.name, 48),
                    &["k-row-title"],
                    gtk::pango::EllipsizeMode::End,
                ));
                if item.is_default {
                    title_line.append(&kit::badge("default", Tone::Go));
                } else if item.is_last_choice {
                    title_line.append(&kit::badge("last used", Tone::Frost));
                }
                col.append(&title_line);
                let sub = if !item.comment.is_empty() {
                    clean(&item.comment, 72)
                } else {
                    clean(&item.id, 60)
                };
                col.append(&kit::ellipsized(
                    &sub,
                    &["k-row-sub"],
                    gtk::pango::EllipsizeMode::End,
                ));
                row.append(&col);
                btn.set_child(Some(&row));

                let sel_click = select_c.clone();
                let id_c = item.id.clone();
                let fin_c = finish_c.clone();
                let clicks = gtk::GestureClick::new();
                clicks.connect_pressed(move |_, n_press, _, _| {
                    sel_click(&id_c);
                    if n_press >= 2 {
                        fin_c(true);
                    }
                });
                btn.add_controller(clicks);
                let sel_btn = select_c.clone();
                let id_k = item.id.clone();
                btn.connect_clicked(move |_| {
                    sel_btn(&id_k);
                });
                choice_buttons
                    .borrow_mut()
                    .push((item.id.clone(), btn.clone()));
                list_box.append(&btn);
            }
        });
        r
    };

    rebuild();

    let rb = rebuild.clone();
    search.connect_changed(move |_| rb());
    let fin_s = finish.clone();
    let sel_s = selected_id.clone();
    let vis_s = visible_ids.clone();
    search.connect_activate(move |_| {
        let cur = sel_s.borrow().clone();
        if !cur.is_empty() && vis_s.borrow().contains(&cur) {
            fin_s(true);
        }
    });
    let sa = show_all.clone();
    let rb = rebuild.clone();
    show_all_chk.connect_toggled(move |c| {
        sa.set(c.is_active());
        rb();
    });

    let fin_c = finish.clone();
    cancel_btn.connect_clicked(move |_| fin_c(false));
    let fin_o = finish.clone();
    open_btn.connect_clicked(move |_| fin_o(true));
    let fin_x = finish.clone();
    win.connect_close_request(move |_| {
        fin_x(false);
        glib::Propagation::Stop
    });

    // Live UpdateChoices stream from daemon stdin.
    if !shot {
        let (ev_tx, ev_rx) = async_channel::unbounded();
        spawn_event_reader(ev_tx);
        let cs = choices_state.clone();
        let rb = rebuild.clone();
        glib::spawn_future_local(async move {
            while let Ok(ev) = ev_rx.recv().await {
                let PortalDialogEvent::UpdateChoices { choices } = ev;
                *cs.borrow_mut() = choices;
                rb();
            }
        });
    }

    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let win_k = win.clone();
    let fin_k = finish;
    let vis_k = visible_ids;
    let sel_k = selected_id;
    let def_k = set_default_chk;
    let sel_nav = select_in_place;
    keys.connect_key_pressed(move |_, key, _, mods| {
        if key == gdk::Key::Escape {
            fin_k(false);
            return glib::Propagation::Stop;
        }
        if mods.contains(gdk::ModifierType::ALT_MASK) {
            if matches!(key, gdk::Key::d | gdk::Key::D)
                && let Some(c) = &def_k
            {
                c.set_active(!c.is_active());
                return glib::Propagation::Stop;
            }
            if let Some(ch) = key.to_unicode()
                && let Some(digit) = ch.to_digit(10)
                && digit >= 1
                && let Some(id) = vis_k.borrow().get((digit - 1) as usize).cloned()
            {
                *sel_k.borrow_mut() = id;
                fin_k(true);
                return glib::Propagation::Stop;
            }
        }
        if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter) {
            if kit::focus_in_activatable(&win_k) {
                return glib::Propagation::Proceed;
            }
            let cur = sel_k.borrow().clone();
            if !cur.is_empty() && vis_k.borrow().contains(&cur) {
                fin_k(true);
                return glib::Propagation::Stop;
            }
        }
        if matches!(key, gdk::Key::Down | gdk::Key::Up) {
            let vis = vis_k.borrow().clone();
            if !vis.is_empty() {
                let cur = vis
                    .iter()
                    .position(|id| id == &*sel_k.borrow())
                    .unwrap_or(0);
                let next = if key == gdk::Key::Down {
                    (cur + 1) % vis.len()
                } else {
                    (cur + vis.len() - 1) % vis.len()
                };
                sel_nav(&vis[next]);
                return glib::Propagation::Stop;
            }
        }
        glib::Propagation::Proceed
    });
    win.add_controller(keys);

    if !shot {
        search.grab_focus();
    }
    (win, panel)
}

fn build_access(
    app: &gtk::Application,
    spec: AccessSpec,
    shot: bool,
    cfg: &Config,
    _styles: Rc<Styles>,
) -> (gtk::Window, gtk::Box) {
    let (win, panel) = make_window(app, "Permission Request", 440.0, shot, cfg);

    let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 9);
    if !spec.icon.is_empty() {
        let img = gtk::Image::from_icon_name(&spec.icon);
        img.set_pixel_size(24);
        img.set_valign(gtk::Align::Start);
        img.set_margin_top(2);
        hdr.append(&img);
    }
    let title_col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    title_col.set_hexpand(true);
    title_col.append(&kit::wrapped(&clean(&spec.title, 160), &["pm-title"]));
    if !spec.subtitle.is_empty() {
        title_col.append(&kit::wrapped(&clean(&spec.subtitle, 200), &["pm-sub"]));
    }
    hdr.append(&title_col);
    if !spec.app_id.is_empty() {
        let b = kit::badge(&clean(&spec.app_id, 28), Tone::Frost);
        b.set_valign(gtk::Align::Start);
        hdr.append(&b);
    }
    panel.append(&hdr);

    if !spec.body.is_empty() {
        let well = gtk::Box::new(gtk::Orientation::Vertical, 0);
        well.add_css_class("pm-well");
        well.append(&kit::wrapped(&clean(&spec.body, 600), &["pm-body"]));
        panel.append(&well);
    }

    let choice_getters: ChoiceGetters = Rc::new(RefCell::new(Vec::new()));
    for ch in &spec.choices {
        if ch.options.is_empty() {
            let chk = gtk::CheckButton::with_label(&clean(&ch.label, 120));
            chk.set_active(ch.selected == "true");
            chk.set_focus_on_click(false);
            panel.append(&chk);
            let chk_c = chk.clone();
            choice_getters.borrow_mut().push((
                ch.id.clone(),
                Rc::new(move || {
                    if chk_c.is_active() {
                        "true".into()
                    } else {
                        "false".into()
                    }
                }),
            ));
        } else {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let lbl = kit::label(&clean(&ch.label, 80), &["k-kv-k"]);
            lbl.set_hexpand(true);
            let labels: Vec<String> = ch.options.iter().map(|o| clean(&o.label, 80)).collect();
            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            let dd = gtk::DropDown::from_strings(&refs);
            if let Some(pos) = ch.options.iter().position(|o| o.id == ch.selected) {
                dd.set_selected(pos as u32);
            }
            row.append(&lbl);
            row.append(&dd);
            panel.append(&row);
            let ids: Vec<String> = ch.options.iter().map(|o| o.id.clone()).collect();
            choice_getters.borrow_mut().push((
                ch.id.clone(),
                Rc::new(move || ids.get(dd.selected() as usize).cloned().unwrap_or_default()),
            ));
        }
    }

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.add_css_class("actions");
    actions.set_halign(gtk::Align::End);
    let deny_btn = gtk::Button::with_label(if spec.deny_label.is_empty() {
        "Deny"
    } else {
        &spec.deny_label
    });
    deny_btn.add_css_class("ghost");
    let grant_btn = gtk::Button::with_label(if spec.grant_label.is_empty() {
        "Allow"
    } else {
        &spec.grant_label
    });
    grant_btn.add_css_class("primary");
    actions.append(&deny_btn);
    actions.append(&grant_btn);
    panel.append(&actions);

    let finish = {
        let app = app.clone();
        let cg = choice_getters;
        let done = Rc::new(Cell::new(false));
        move |granted: bool| {
            if done.replace(true) {
                return;
            }
            let choices = if granted {
                cg.borrow()
                    .iter()
                    .map(|(id, f)| (id.clone(), f()))
                    .collect()
            } else {
                Vec::new()
            };
            emit_response(&PortalDialogResponse::Access { granted, choices });
            app.quit();
        }
    };

    let fd = finish.clone();
    deny_btn.connect_clicked(move |_| fd(false));
    let fg = finish.clone();
    grant_btn.connect_clicked(move |_| fg(true));
    let fx = finish.clone();
    win.connect_close_request(move |_| {
        fx(false);
        glib::Propagation::Stop
    });

    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let win_k = win.clone();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            finish(false);
            return glib::Propagation::Stop;
        }
        if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter) && kit::focus_in_activatable(&win_k)
        {
            return glib::Propagation::Proceed;
        }
        glib::Propagation::Proceed
    });
    win.add_controller(keys);

    (win, panel)
}

#[derive(Clone)]
struct ShortcutEditRow {
    id: String,
    description: String,
    chord: String,
    skipped: bool,
}

fn eval_conflict(
    spec: &GlobalShortcutsSpec,
    rows: &[ShortcutEditRow],
    idx: usize,
    chord: &str,
    persist: bool,
) -> ShortcutConflict {
    let Some(canon) = canonicalize_niri_chord(chord) else {
        return ShortcutConflict::Clear;
    };
    if let Some(p) = spec
        .protected_binds
        .iter()
        .find(|b| chords_eq(&b.canonical, &canon))
    {
        return ShortcutConflict::Protected {
            file: p.file.clone(),
            line: p.line,
            title: p.title.clone(),
            action: p.action.clone(),
        };
    }
    if let Some((other_app, other_id, _)) = spec
        .other_app_binds
        .iter()
        .find(|(a, _, c)| a != &spec.app_id && chords_eq(c, &canon))
    {
        return ShortcutConflict::CrossApp {
            app_id: other_app.clone(),
            shortcut_id: other_id.clone(),
        };
    }
    if let Some((existing_id, _)) = spec.same_app_binds.iter().find(|(id, c)| {
        let survives = if persist {
            !spec.configure_mode && !rows.iter().any(|r| r.id == *id)
        } else {
            !rows.iter().any(|r| r.id == *id && !r.skipped)
        };
        id != &rows[idx].id && survives && chords_eq(c, &canon)
    }) {
        return ShortcutConflict::CrossApp {
            app_id: spec.app_id.clone(),
            shortcut_id: existing_id.clone(),
        };
    }
    for (j, r) in rows.iter().enumerate() {
        if j != idx
            && !r.skipped
            && canonicalize_niri_chord(&r.chord)
                .as_deref()
                .is_some_and(|c| chords_eq(c, &canon))
        {
            return ShortcutConflict::CrossApp {
                app_id: spec.app_id.clone(),
                shortcut_id: r.id.clone(),
            };
        }
    }
    ShortcutConflict::Clear
}

fn key_event_to_chord(key: gdk::Key, mods: gdk::ModifierType) -> Option<String> {
    let name = key.name()?.to_string();
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "shift_l"
            | "shift_r"
            | "control_l"
            | "control_r"
            | "alt_l"
            | "alt_r"
            | "super_l"
            | "super_r"
            | "meta_l"
            | "meta_r"
            | "caps_lock"
            | "num_lock"
    ) {
        return None;
    }
    let mut parts = Vec::new();
    if mods.contains(gdk::ModifierType::SUPER_MASK) || mods.contains(gdk::ModifierType::META_MASK) {
        parts.push("Super".to_owned());
    }
    if mods.contains(gdk::ModifierType::CONTROL_MASK) {
        parts.push("Ctrl".to_owned());
    }
    if mods.contains(gdk::ModifierType::ALT_MASK) {
        parts.push("Alt".to_owned());
    }
    if mods.contains(gdk::ModifierType::SHIFT_MASK) {
        parts.push("Shift".to_owned());
    }
    parts.push(name);
    canonicalize_niri_chord(&parts.join("+"))
}

fn build_global_shortcuts(
    app: &gtk::Application,
    spec: GlobalShortcutsSpec,
    shot: bool,
    cfg: &Config,
    _styles: Rc<Styles>,
) -> (gtk::Window, gtk::Box) {
    let (win, panel) = make_window(app, "Global Shortcuts Request", 560.0, shot, cfg);

    // Signal-Box style header
    let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let title_col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    title_col.set_hexpand(true);
    let title = if spec.configure_mode {
        format!("Configure shortcuts: {}", clean(&spec.app_name, 48))
    } else {
        format!("{} requests global shortcuts", clean(&spec.app_name, 48))
    };
    title_col.append(&kit::wrapped(&title, &["pm-title"]));
    title_col.append(&kit::ellipsized(
        &clean(&spec.app_id, 72),
        &["pm-sub", "mono"],
        gtk::pango::EllipsizeMode::Middle,
    ));
    hdr.append(&title_col);
    if spec.suppress_when_locked {
        let b = kit::badge("lock shield", Tone::Frost);
        b.set_valign(gtk::Align::Start);
        hdr.append(&b);
    }
    panel.append(&hdr);

    let list_box = gtk::Box::new(gtk::Orientation::Vertical, 7);
    let (scroll_ov, _scroll) = kit::scroll_body(&list_box, 320);
    panel.append(&scroll_ov);

    let rows_state = Rc::new(RefCell::new(
        spec.shortcuts
            .iter()
            .map(|s| ShortcutEditRow {
                id: s.id.clone(),
                description: s.description.clone(),
                chord: s.proposed_chord.clone(),
                skipped: false,
            })
            .collect::<Vec<_>>(),
    ));
    let capturing_idx: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
    let persist = Rc::new(Cell::new(true));

    // Persistence segmented row: This session vs Remember
    let persist_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let pl = kit::label("Grant scope", &["k-kv-k"]);
    pl.set_hexpand(true);
    persist_row.append(&pl);
    let seg_sess = gtk::Button::with_label("This session");
    seg_sess.add_css_class("flat-chip");
    seg_sess.add_css_class("k-mini");
    seg_sess.set_focus_on_click(false);
    let seg_rem = gtk::Button::with_label("Remember");
    seg_rem.add_css_class("flat-chip");
    seg_rem.add_css_class("k-mini");
    seg_rem.add_css_class("k-active");
    seg_rem.set_focus_on_click(false);
    persist_row.append(&seg_sess);
    persist_row.append(&seg_rem);
    panel.append(&persist_row);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.add_css_class("actions");
    actions.set_halign(gtk::Align::End);
    let deny_btn = gtk::Button::with_label("Deny all");
    deny_btn.add_css_class("ghost");
    let approve_btn = gtk::Button::with_label("Approve");
    approve_btn.add_css_class("primary");
    actions.append(&deny_btn);
    actions.append(&approve_btn);
    panel.append(&actions);

    let spec_rc = Rc::new(spec);
    let rebuild: Rc<dyn Fn()> = {
        let win_c = win.clone();
        let list_box = list_box.clone();
        let rows_state = rows_state.clone();
        let capturing_idx = capturing_idx.clone();
        let approve_btn = approve_btn.clone();
        let spec_c = spec_rc.clone();
        let persist_c = persist.clone();
        let self_ref: RebuildSlot = Rc::new(RefCell::new(None));
        let self_out = self_ref.clone();

        let r: Rc<dyn Fn()> = Rc::new(move || {
            kit::clear_focus_and_children(Some(&win_c), &list_box);
            let rows = rows_state.borrow().clone();
            let mut blocked = false;
            let mut active_count = 0usize;

            for (idx, item) in rows.iter().enumerate() {
                let conflict = if item.skipped {
                    ShortcutConflict::Clear
                } else {
                    active_count += 1;
                    eval_conflict(&spec_c, &rows, idx, &item.chord, persist_c.get())
                };
                let (tone, emph, badge_text) = if item.skipped {
                    (None, Emphasis::Quiet, "SKIPPED")
                } else if item.chord.is_empty() {
                    blocked = true;
                    (Some(Tone::Caution), Emphasis::Tint, "UNSET")
                } else {
                    match &conflict {
                        ShortcutConflict::Protected { .. } => {
                            blocked = true;
                            (Some(Tone::Stop), Emphasis::Tint, "PROTECTED")
                        }
                        ShortcutConflict::CrossApp { .. } => {
                            blocked = true;
                            (Some(Tone::Caution), Emphasis::Tint, "CONFLICT")
                        }
                        ShortcutConflict::Clear => (Some(Tone::Go), Emphasis::Outline, "CLEAR"),
                    }
                };
                let card = kit::card(tone, emph);
                let top = gtk::Box::new(gtk::Orientation::Horizontal, 7);
                let col = gtk::Box::new(gtk::Orientation::Vertical, 1);
                col.set_hexpand(true);
                col.append(&kit::ellipsized(
                    &clean(&item.description, 80),
                    &["k-row-title"],
                    gtk::pango::EllipsizeMode::End,
                ));
                col.append(&kit::ellipsized(
                    &clean(&item.id, 48),
                    &["k-row-sub", "mono"],
                    gtk::pango::EllipsizeMode::End,
                ));
                top.append(&col);

                let cap_text = if capturing_idx.get() == Some(idx) {
                    "Press chord...".to_owned()
                } else if item.chord.is_empty() {
                    "Unassigned".to_owned()
                } else {
                    item.chord.clone()
                };
                top.append(&kit::chord_chip(&cap_text, tone));
                top.append(&kit::badge(badge_text, tone.unwrap_or(Tone::Idle)));
                card.append(&top);

                match conflict {
                    ShortcutConflict::Protected {
                        file,
                        line,
                        title,
                        action,
                    } => {
                        let detail = if !title.is_empty() {
                            format!("{file}:{line} ({title}: {action})")
                        } else {
                            format!("{file}:{line} ({action})")
                        };
                        card.append(&kit::wrapped(&detail, &["k-detail", "mono", "k-stop"]));
                    }
                    ShortcutConflict::CrossApp {
                        app_id,
                        shortcut_id,
                    } => {
                        card.append(&kit::wrapped(
                            &format!("Already bound by {app_id}:{shortcut_id}"),
                            &["k-detail", "mono", "k-caution"],
                        ));
                    }
                    ShortcutConflict::Clear => {}
                }

                let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                btn_row.set_halign(gtk::Align::End);
                let rebind_btn = gtk::Button::with_label(if capturing_idx.get() == Some(idx) {
                    "Cancel capture"
                } else {
                    "Rebind"
                });
                rebind_btn.add_css_class("flat-chip");
                rebind_btn.add_css_class("k-mini");
                rebind_btn.set_focus_on_click(false);
                let cap_c = capturing_idx.clone();
                let sr = self_ref.clone();
                rebind_btn.connect_clicked(move |_| {
                    if cap_c.get() == Some(idx) {
                        cap_c.set(None);
                    } else {
                        cap_c.set(Some(idx));
                    }
                    if let Some(f) = sr.borrow().as_ref() {
                        f();
                    }
                });
                btn_row.append(&rebind_btn);

                let skip_btn =
                    gtk::Button::with_label(if item.skipped { "Include" } else { "Skip" });
                skip_btn.add_css_class("flat-chip");
                skip_btn.add_css_class("k-mini");
                skip_btn.set_focus_on_click(false);
                let rs_c = rows_state.clone();
                let cap_s = capturing_idx.clone();
                let sr_s = self_ref.clone();
                skip_btn.connect_clicked(move |_| {
                    if cap_s.get() == Some(idx) {
                        cap_s.set(None);
                    }
                    if let Some(row) = rs_c.borrow_mut().get_mut(idx) {
                        row.skipped = !row.skipped;
                    }
                    if let Some(f) = sr_s.borrow().as_ref() {
                        f();
                    }
                });
                btn_row.append(&skip_btn);
                card.append(&btn_row);
                list_box.append(&card);
            }

            approve_btn.set_label(&format!("Approve ({active_count})"));
            approve_btn.set_sensitive(!blocked && capturing_idx.get().is_none());
        });
        *self_out.borrow_mut() = Some(r.clone());
        r
    };

    rebuild();

    let p_s = persist.clone();
    let ss_c = seg_sess.clone();
    let sr_c = seg_rem.clone();
    let rb_s = rebuild.clone();
    seg_sess.connect_clicked(move |_| {
        p_s.set(false);
        ss_c.add_css_class("k-active");
        sr_c.remove_css_class("k-active");
        rb_s();
    });
    let p_r = persist.clone();
    let ss_r = seg_sess;
    let sr_r = seg_rem.clone();
    let rb_r = rebuild.clone();
    seg_rem.connect_clicked(move |_| {
        p_r.set(true);
        sr_r.add_css_class("k-active");
        ss_r.remove_css_class("k-active");
        rb_r();
    });

    let finish = {
        let app = app.clone();
        let rows_state = rows_state.clone();
        let persist = persist.clone();
        let done = Rc::new(Cell::new(false));
        move |approved: bool| {
            if done.replace(true) {
                return;
            }
            let bindings = if approved {
                rows_state
                    .borrow()
                    .iter()
                    .map(|r| ApprovedShortcut {
                        id: r.id.clone(),
                        description: r.description.clone(),
                        chord: r.chord.clone(),
                        skipped: r.skipped,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            emit_response(&PortalDialogResponse::GlobalShortcuts {
                approved,
                persist: persist.get(),
                bindings,
            });
            app.quit();
        }
    };

    let fd = finish.clone();
    deny_btn.connect_clicked(move |_| fd(false));
    let fa = finish.clone();
    approve_btn.connect_clicked(move |_| fa(true));
    let fx = finish.clone();
    win.connect_close_request(move |_| {
        fx(false);
        glib::Propagation::Stop
    });

    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let cap_k = capturing_idx;
    let rs_k = rows_state;
    let rb_k = rebuild;
    let win_k = win.clone();
    keys.connect_key_pressed(move |_, key, _, mods| {
        if let Some(idx) = cap_k.get() {
            if key == gdk::Key::Escape {
                cap_k.set(None);
                rb_k();
                return glib::Propagation::Stop;
            }
            if let Some(chord) = key_event_to_chord(key, mods) {
                if let Some(row) = rs_k.borrow_mut().get_mut(idx) {
                    row.chord = chord;
                }
                cap_k.set(None);
                rb_k();
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::Escape {
            finish(false);
            return glib::Propagation::Stop;
        }
        if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter) && kit::focus_in_activatable(&win_k)
        {
            return glib::Propagation::Proceed;
        }
        glib::Propagation::Proceed
    });
    win.add_controller(keys);

    (win, panel)
}

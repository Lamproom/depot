//! The password dialog, on the GTK main thread. Nothing is mapped until
//! polkitd asks, and one dialog shows at a time.
//!
//! The helper is started when an answer is submitted, not when the dialog
//! opens: closing the helper at its prompt counts as a failed login for
//! `pam_faillock`, so with the helper already waiting, three cancelled dialogs
//! would lock the account.

use crate::agent::log;
use crate::helper::{self, Event, Outcome, Secret, Session};
use crate::identity::Choice;
use crate::queue::{Begin, Cancel, Queue, Refusal};
use async_channel::Sender;
use bar_anchor::config::Config;
use bar_anchor::{look, palette, widgets};
use gtk::glib::translate::ToGlibPtr;
use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk4_layer_shell::{KeyboardMode, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::CStr;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use zeroize::Zeroizing;

const NAMESPACE: &str = "lamproom-polkit";
const WIDTH: f64 = 400.0;
/// Failed tries before the request is turned down. `pam_faillock` locks an
/// account after as many by default.
const MAX_FAILURES: u32 = 3;
const PASSWORD: &str = "Password";

pub enum Msg {
    Begin(Request),
    /// polkitd no longer wants the request with this cookie.
    Cancel(String),
    /// polkitd restarted or stopped; its requests are void.
    PolkitdGone,
    BusLost,
}

pub enum Answer {
    Authenticated,
    Cancelled,
    Failed(String),
}

/// One `BeginAuthentication` call, waiting for `reply`.
pub struct Request {
    pub action_id: String,
    pub message: String,
    pub details: HashMap<String, String>,
    pub cookie: String,
    pub choice: Choice,
    pub reply: Sender<Answer>,
}

impl Request {
    fn answer(&self, answer: Answer) {
        let _ = self.reply.try_send(answer);
    }
}

/// Text from another process, made safe to show: one line, no control or
/// text-direction characters, and at most `max` characters.
fn clean(text: &str, max: usize) -> String {
    let hidden = |c: &char| matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    let spaced: String = text
        .chars()
        .filter(|c| !hidden(c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(max) {
        Some((end, _)) => format!("{}...", &line[..end]),
        None => line,
    }
}

/// What is asking: the command (`pkexec` gives one), else the process.
fn context(details: &HashMap<String, String>) -> Option<String> {
    let cmd = details.get("command_line").map(|c| clean(c, 400));
    if let Some(cmd) = cmd.filter(|c| !c.is_empty()) {
        return Some(cmd);
    }
    let pid: u32 = details.get("polkit.subject-pid")?.parse().ok()?;
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some(format!("{} (process {pid})", clean(&name, 64)))
}

/// The messages in `said` that are errors, or those that are not, as one text.
/// A repeated message (each try at a fingerprint reader) counts once.
fn joined(said: &[Said], error: bool) -> String {
    let mut texts: Vec<&str> = vec![];
    for s in said.iter().filter(|s| s.error == error) {
        if !texts.contains(&s.text.as_str()) {
            texts.push(&s.text);
        }
    }
    texts.join(" ")
}

/// What to show while a try goes on, and whether it is an error: the newest
/// message with those of its kind right before it, since one notice can come
/// as several messages.
fn latest(said: &[Said]) -> Option<(String, bool)> {
    let error = said.last()?.error;
    let from = said
        .iter()
        .rposition(|s| s.error != error)
        .map_or(0, |i| i + 1);
    Some((joined(&said[from..], error), error))
}

/// What to show for a failed try, and whether it is an error: what PAM called
/// an error, else what it said at all. `pam_faillock` reports a locked account
/// as plain information.
fn failure(said: &[Said]) -> (String, bool) {
    [true, false]
        .into_iter()
        .map(|error| (joined(said, error), error))
        .find(|(text, _)| !text.is_empty())
        .unwrap_or_else(|| ("That did not work. Try again.".into(), true))
}

/// Takes what is typed in `entry` and leaves it empty.
fn take_text(entry: &gtk::Editable) -> Secret {
    // SAFETY: GTK returns the entry's own NUL-terminated buffer, which is only
    // read here, before anything can change it. The safe wrapper would leave a
    // copy of the password on the heap that nothing wipes.
    let text = unsafe {
        let text = gtk::ffi::gtk_editable_get_text(entry.to_glib_none().0);
        if text.is_null() {
            return Zeroizing::new(Vec::new());
        }
        Zeroizing::new(CStr::from_ptr(text).to_bytes().to_vec())
    };
    if !text.is_empty() {
        // GTK moves the end of its buffer when text is deleted but does not
        // promise to wipe it, so write over it first.
        entry.set_text(&"x".repeat(text.len()));
        entry.set_text("");
    }
    text
}

/// The shared look and the user's theme as they are now, on the display for as
/// long as this lives. (`look::install` watches the files and never lets go of
/// its styles, which suits a drawer that stays, not a window per request.)
struct Styles(Vec<gtk::CssProvider>);

impl Styles {
    fn load(cfg: &Config) -> Styles {
        let read = |f: Option<PathBuf>| f.and_then(|f| std::fs::read_to_string(f).ok());
        // ~/.config/lamproom/style.css, beside ~/.config/bar-anchor.
        let shared = look::shared_style_file();
        let own = shared
            .as_deref()
            .and_then(|f| f.parent()?.parent())
            .map(|d| d.join("lamproom").join("style.css"));
        let app = gtk::STYLE_PROVIDER_PRIORITY_APPLICATION;
        let user = gtk::STYLE_PROVIDER_PRIORITY_USER;
        let sheets = [
            (app, Some(look::base_css_for(cfg))),
            (app + 1, Some(include_str!("style.css").to_owned())),
            (app + 2, read(palette::theme_css_path())),
            (user, read(shared)),
            (user + 1, read(own)),
        ];
        let Some(display) = gdk::Display::default() else {
            return Styles(vec![]);
        };
        let load = |(priority, css): (u32, Option<String>)| {
            let provider = gtk::CssProvider::new();
            provider.load_from_string(&css?);
            gtk::style_context_add_provider_for_display(&display, &provider, priority);
            Some(provider)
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

/// Every request, and the dialog for the first of them.
pub struct Desk {
    app: gtk::Application,
    queue: RefCell<Queue<Request>>,
    dialog: RefCell<Option<Rc<Dialog>>>,
}

impl Desk {
    pub fn new(app: &gtk::Application) -> Rc<Desk> {
        Rc::new(Desk {
            app: app.clone(),
            queue: RefCell::new(Queue::new()),
            dialog: RefCell::new(None),
        })
    }

    pub fn handle(self: &Rc<Self>, msg: Msg) {
        match msg {
            Msg::Begin(request) => {
                let cookie = request.cookie.clone();
                let begin = self.queue.borrow_mut().begin(&cookie, request);
                match begin {
                    Begin::Show(request) => self.show(request),
                    Begin::Queued => {}
                    Begin::Cancelled(request) => request.answer(Answer::Cancelled),
                    Begin::Refused(request, refusal) => {
                        let why = match refusal {
                            Refusal::Duplicate => "a request with this cookie is already open",
                            Refusal::Full => "too many requests are waiting",
                        };
                        log(&format!("refused a request: {why}"));
                        request.answer(Answer::Failed(why.into()));
                    }
                }
            }
            Msg::Cancel(cookie) => {
                let cancel = self.queue.borrow_mut().cancel(&cookie);
                match cancel {
                    Cancel::Active => self.finish(Answer::Cancelled),
                    Cancel::Waiting(request) => request.answer(Answer::Cancelled),
                    Cancel::Unknown => {}
                }
            }
            Msg::PolkitdGone | Msg::BusLost => self.close_all(),
        }
    }

    /// Cancels every request.
    pub fn close_all(self: &Rc<Self>) {
        let waiting = self.queue.borrow_mut().drain_waiting();
        for request in waiting {
            request.answer(Answer::Cancelled);
        }
        self.finish(Answer::Cancelled);
    }

    fn show(self: &Rc<Self>, request: Request) {
        let dialog = Dialog::new(self, request);
        self.dialog.replace(Some(dialog.clone()));
        dialog.window.present();
        dialog.focus();
    }

    /// Ends the dialog on screen with `answer` and shows the next request.
    fn finish(self: &Rc<Self>, answer: Answer) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        dialog.close();
        dialog.request.answer(answer);
        drop(dialog);
        let next = self.queue.borrow_mut().next();
        if let Some(request) = next {
            self.show(request);
        }
    }
}

/// How far the helper is.
enum Talk {
    /// Not started; the next answer starts it.
    Idle,
    /// Running, and busy with PAM.
    Busy(Session),
    /// Waiting for an answer. `echo` is whether it may be shown.
    Asked { session: Session, echo: bool },
}

/// A message from PAM.
struct Said {
    text: String,
    error: bool,
}

struct Dialog {
    desk: Weak<Desk>,
    request: Request,
    window: gtk::Window,
    who: Option<gtk::DropDown>,
    prompt: gtk::Label,
    /// For answers that stay hidden, and for those that may be shown.
    hidden: gtk::PasswordEntry,
    shown: gtk::Entry,
    status: gtk::Label,
    confirm: gtk::Button,
    talk: RefCell<Talk>,
    /// Counts helper sessions, so a closed one's last events are ignored.
    turn: Cell<u32>,
    /// Typed before the helper asked for it.
    held: RefCell<Option<Secret>>,
    /// What PAM said since the last answer.
    said: RefCell<Vec<Said>>,
    failures: Cell<u32>,
    /// Submitted empty once already at this prompt.
    nudged: Cell<bool>,
    _styles: Styles,
}

impl Dialog {
    fn new(desk: &Rc<Desk>, request: Request) -> Rc<Dialog> {
        let cfg = Config::load();
        let styles = Styles::load(&cfg);

        let window = gtk::Window::builder()
            .application(&desk.app)
            .title("Authentication Required")
            .resizable(false)
            .build();
        window.add_css_class("drawer");
        window.add_css_class(NAMESPACE);
        if gtk4_layer_shell::is_supported() {
            window.init_layer_shell();
            window.set_namespace(Some(NAMESPACE));
            window.set_layer(Layer::Overlay);
            window.set_keyboard_mode(KeyboardMode::Exclusive);
            // Not anchored, so it is centered; no monitor set, so the
            // compositor takes the focused one.
        }

        let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
        panel.add_css_class("panel");
        panel.add_css_class("auth");
        panel.set_size_request(cfg.effective_width(WIDTH) as i32, -1);

        panel.append(&widgets::label(
            "Authentication Required",
            &["title", "bright"],
        ));
        let line = |text: &str, class: &str, lines: i32| {
            let l = widgets::wrapped(text, &[class], Some(lines));
            // Without this a long text asks for a window as wide as itself.
            l.set_max_width_chars(1);
            l.set_hexpand(true);
            l.set_halign(gtk::Align::Fill);
            l
        };
        panel.append(&line(&clean(&request.message, 600), "message", 8));
        if let Some(context) = context(&request.details) {
            let l = line(&context, "context", 6);
            l.add_css_class("well");
            panel.append(&l);
        }
        panel.append(&line(&clean(&request.action_id, 200), "action", 2));

        let users = &request.choice.users;
        let who = (users.len() > 1).then(|| {
            let names: Vec<String> = users.iter().map(|u| clean(&u.name, 64)).collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            let who = gtk::DropDown::from_strings(&names);
            who.set_selected(request.choice.selected as u32);
            panel.append(&widgets::label("Authenticate as", &["prompt"]));
            panel.append(&who);
            who
        });

        let prompt = line(PASSWORD, "prompt", 4);
        panel.append(&prompt);
        let hidden = gtk::PasswordEntry::builder().show_peek_icon(true).build();
        // Showing the password would otherwise turn on GTK's undo history.
        hidden.set_enable_undo(false);
        let shown = gtk::Entry::builder().visible(false).build();
        shown.set_enable_undo(false);
        panel.append(&hidden);
        panel.append(&shown);

        let status = line("", "status", 4);
        status.set_visible(false);
        panel.append(&status);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        actions.add_css_class("actions");
        actions.set_halign(gtk::Align::End);
        actions.set_margin_top(4);
        let cancel = gtk::Button::with_label("Cancel");
        let confirm = gtk::Button::with_label("Authenticate");
        confirm.add_css_class("primary");
        actions.append(&cancel);
        actions.append(&confirm);
        panel.append(&actions);
        window.set_child(Some(&panel));

        let dialog = Rc::new(Dialog {
            desk: Rc::downgrade(desk),
            request,
            window,
            who,
            prompt,
            hidden,
            shown,
            status,
            confirm,
            talk: RefCell::new(Talk::Idle),
            turn: Cell::new(0),
            held: RefCell::new(None),
            said: RefCell::new(vec![]),
            failures: Cell::new(0),
            nudged: Cell::new(false),
            _styles: styles,
        });
        dialog.connect(&cancel);
        dialog
    }

    fn connect(self: &Rc<Self>, cancel: &gtk::Button) {
        let on = |f: fn(&Rc<Dialog>)| {
            let dialog = Rc::downgrade(self);
            move || {
                if let Some(d) = dialog.upgrade() {
                    f(&d);
                }
            }
        };
        let submit = on(Dialog::submit);
        self.hidden.connect_activate(move |_| submit());
        let submit = on(Dialog::submit);
        self.shown.connect_activate(move |_| submit());
        let submit = on(Dialog::submit);
        self.confirm.connect_clicked(move |_| submit());
        let give_up = on(Dialog::give_up);
        cancel.connect_clicked(move |_| give_up());
        // The compositor closes the window when its monitor goes away.
        let give_up = on(Dialog::give_up);
        self.window.connect_close_request(move |_| {
            give_up();
            glib::Propagation::Stop
        });
        let give_up = on(Dialog::give_up);
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key != gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            give_up();
            glib::Propagation::Stop
        });
        self.window.add_controller(keys);
    }

    /// The user cancelled. Runs once GTK is done with the event that said so,
    /// since it destroys the window.
    fn give_up(self: &Rc<Self>) {
        let dialog = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(d) = dialog.upgrade() {
                d.end(Answer::Cancelled);
            }
        });
    }

    /// Ends this request, unless the desk has moved on already.
    fn end(self: &Rc<Self>, answer: Answer) {
        let Some(desk) = self.desk.upgrade() else {
            return;
        };
        let mine = desk
            .dialog
            .borrow()
            .as_ref()
            .is_some_and(|d| Rc::ptr_eq(d, self));
        if mine {
            desk.finish(answer);
        }
    }

    /// Wipes what was typed, closes the helper and destroys the window.
    fn close(&self) {
        self.turn.set(self.turn.get() + 1);
        self.held.take();
        take_text(self.hidden.upcast_ref());
        take_text(self.shown.upcast_ref());
        self.talk.replace(Talk::Idle);
        self.window.destroy();
    }

    fn echoes(&self) -> bool {
        matches!(*self.talk.borrow(), Talk::Asked { echo: true, .. })
    }

    fn focus(&self) {
        if self.echoes() {
            self.shown.grab_focus();
        } else {
            self.hidden.grab_focus();
        }
    }

    fn say(&self, text: &str, error: bool) {
        self.status.set_text(&clean(text, 400));
        self.status.set_visible(!text.is_empty());
        if error {
            self.status.add_css_class("error");
        } else {
            self.status.remove_css_class("error");
        }
    }

    /// Takes input, or not while PAM is checking. The user can only change
    /// before the helper has started: it is told the name first.
    fn set_ready(&self, ready: bool) {
        self.hidden.set_sensitive(ready);
        self.shown.set_sensitive(ready);
        self.confirm.set_sensitive(ready);
        if let Some(who) = &self.who {
            who.set_sensitive(ready && matches!(*self.talk.borrow(), Talk::Idle));
        }
        if ready {
            self.hidden.set_visible(!self.echoes());
            self.shown.set_visible(self.echoes());
            self.focus();
        }
    }

    fn submit(self: &Rc<Self>) {
        if matches!(*self.talk.borrow(), Talk::Busy(_)) {
            return;
        }
        let echo = self.echoes();
        let answer = take_text(if echo {
            self.shown.upcast_ref()
        } else {
            self.hidden.upcast_ref()
        });
        if let Err(e) = helper::check_answer(&answer) {
            return self.say(&format!("That cannot be sent: {e}."), true);
        }
        let idle = matches!(*self.talk.borrow(), Talk::Idle);
        if answer.is_empty() && !echo {
            // An empty password is usually a failed login, so it takes a
            // second Enter. Before the helper has started, that starts it
            // without an answer, for a PAM setup that wants a finger or a key
            // instead. At a prompt it sends the empty answer, for an account
            // without a password or a step that can be skipped.
            if !self.nudged.replace(true) {
                return self.say(
                    if idle {
                        "Type your password. For a fingerprint or security key, press Enter again."
                    } else {
                        "Nothing typed. To send an empty answer, press Enter again."
                    },
                    false,
                );
            }
        }
        self.said.borrow_mut().clear();
        match self.talk.replace(Talk::Idle) {
            Talk::Asked { session, .. } => {
                session.answer(answer);
                self.talk.replace(Talk::Busy(session));
            }
            _ => {
                self.held.replace((!answer.is_empty()).then_some(answer));
                self.start();
            }
        }
        self.say("Checking...", false);
        self.set_ready(false);
    }

    fn start(self: &Rc<Self>) {
        let turn = self.turn.get() + 1;
        self.turn.set(turn);
        let users = &self.request.choice.users;
        let selected = self.who.as_ref().map(|w| w.selected() as usize);
        let user = selected
            .and_then(|i| users.get(i))
            .unwrap_or(&users[self.request.choice.selected]);
        let (tx, rx) = async_channel::unbounded();
        let session = Session::start(&user.name, &self.request.cookie, move |event| {
            let _ = tx.send_blocking(event);
        });
        self.talk.replace(Talk::Busy(session));
        let dialog = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(event) = rx.recv().await {
                match dialog.upgrade() {
                    Some(d) if d.turn.get() == turn => d.on_event(event),
                    _ => return,
                }
            }
        });
    }

    fn on_event(self: &Rc<Self>, event: Event) {
        match event {
            Event::Prompt { echo, text } => {
                let Talk::Busy(session) = self.talk.replace(Talk::Idle) else {
                    return;
                };
                // Only a hidden prompt gets the password: a visible one asks
                // for something else, and would log or show it.
                if let Some(answer) = self.held.take()
                    && !echo
                {
                    session.answer(answer);
                    self.talk.replace(Talk::Busy(session));
                    return;
                }
                self.talk.replace(Talk::Asked { session, echo });
                let text = clean(&text, 200);
                let text = text.trim_end_matches([':', ' ']);
                self.prompt
                    .set_text(if text.is_empty() { PASSWORD } else { text });
                self.nudged.set(false);
                let (text, error) = latest(&self.said.borrow()).unwrap_or_default();
                self.say(&text, error);
                self.set_ready(true);
            }
            Event::Error(text) | Event::Info(text) if text.trim().is_empty() => {}
            Event::Error(text) => self.heard(text, true),
            Event::Info(text) => self.heard(text, false),
            Event::Done(Outcome::Success) => self.end(Answer::Authenticated),
            Event::Done(Outcome::Cancelled) => self.end(Answer::Cancelled),
            Event::Done(Outcome::Failure) => {
                let said = self.said.take();
                let (why, error) = failure(&said);
                self.failed(&why, error);
            }
            Event::Done(Outcome::Broken(why)) => {
                log(&why);
                self.failed(&format!("Something went wrong: {why}."), true);
            }
        }
    }

    fn heard(&self, text: String, error: bool) {
        self.said.borrow_mut().push(Said { text, error });
        let (text, error) = latest(&self.said.borrow()).unwrap_or_default();
        self.say(&text, error);
    }

    /// One try is over. The next answer starts a fresh helper for the same
    /// cookie, which polkitd keeps until this request is answered.
    fn failed(self: &Rc<Self>, why: &str, error: bool) {
        self.held.take();
        self.talk.replace(Talk::Idle);
        self.failures.set(self.failures.get() + 1);
        if self.failures.get() >= MAX_FAILURES {
            return self.end(Answer::Failed("too many failed attempts".into()));
        }
        self.nudged.set(false);
        self.prompt.set_text(PASSWORD);
        self.say(why, error);
        self.set_ready(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caller_cannot_dress_up_its_text() {
        assert_eq!(
            clean("Run\n\n\n\nPassword:\u{202e}x\u{0}", 99),
            "Run Password:x"
        );
        assert_eq!(clean("abcdef", 3), "abc...");
        assert_eq!(clean("\u{e9}\u{e9}", 2), "\u{e9}\u{e9}");
    }

    #[test]
    fn a_blank_command_line_falls_back_to_the_process() {
        let pid = std::process::id();
        let details = HashMap::from([
            ("command_line".to_owned(), " \n\u{200b}\t".to_owned()),
            ("polkit.subject-pid".to_owned(), pid.to_string()),
        ]);
        let context = context(&details).unwrap();
        assert!(
            context.ends_with(&format!("(process {pid})")),
            "{context:?}"
        );
    }

    fn said(text: &str, error: bool) -> Said {
        Said {
            text: text.into(),
            error,
        }
    }

    /// What `pam_faillock` sends for a locked account, before a bare failure.
    fn locked() -> [Said; 2] {
        [
            said("The account is locked due to 3 failed logins.", false),
            said("(10 minutes left to unlock)", false),
        ]
    }
    const LOCKED: &str =
        "The account is locked due to 3 failed logins. (10 minutes left to unlock)";

    #[test]
    fn a_failure_shows_errors_then_information_then_a_fallback() {
        let expired = [
            said("Touch the sensor", false),
            said("Account expired.", true),
            said("Bye", false),
            said("Ask an administrator.", true),
        ];
        assert_eq!(
            failure(&expired),
            ("Account expired. Ask an administrator.".into(), true)
        );
        assert_eq!(failure(&locked()), (LOCKED.into(), false));
        assert_eq!(failure(&[]), ("That did not work. Try again.".into(), true));
    }

    #[test]
    fn a_notice_in_several_messages_stays_whole_while_waiting() {
        assert_eq!(latest(&[]), None);
        assert_eq!(latest(&locked()), Some((LOCKED.into(), false)));
        let mut tries = vec![
            said("Touch the sensor", false),
            said("No match", true),
            said("No match", true),
        ];
        assert_eq!(latest(&tries), Some(("No match".into(), true)));
        tries.push(said("Touch the sensor", false));
        assert_eq!(latest(&tries), Some(("Touch the sensor".into(), false)));
    }
}

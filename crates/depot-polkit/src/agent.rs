//! The agent on the system bus: registered with polkitd for this session, and
//! turning its `BeginAuthentication` and `CancelAuthentication` into [`Msg`]s
//! for the dialog.

use crate::dialog::{Answer, Msg, Request};
use crate::identity::{self, System};
use anyhow::{Context as _, Result};
use async_channel::Sender;
use futures_core::Stream;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;
use zbus::message::{Header, Type};
use zbus::wire::OwnedObjectPath;
use zbus::{Connection, MatchRule, MessageStream, OwnedVariant, Variant};

const POLKIT: &str = "org.freedesktop.PolicyKit1";
const AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
const AUTHORITY: &str = "org.freedesktop.PolicyKit1.Authority";
const DBUS: &str = "org.freedesktop.DBus";
const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const AGENT_PATH: &str = "/io/github/nathanielinman/Lamproom/PolkitAgent";

/// How long polkitd, logind and the bus get to answer.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Waits between tries to register, from the first to the longest.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(30);

pub fn log(text: &str) {
    eprintln!("lamproom-polkit: {text}");
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error")]
enum AgentError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Failed(String),
    Cancelled(String),
    NotAuthorized(String),
}

struct Agent {
    tx: Sender<Msg>,
}

/// The unique bus name polkitd has now, if it is running.
async fn polkitd_owner(conn: &Connection) -> Option<String> {
    conn.call_method(
        Some(DBUS),
        "/org/freedesktop/DBus",
        Some(DBUS),
        "GetNameOwner",
        &(POLKIT,),
    )
    .await
    .ok()
    .and_then(|m| m.body().deserialize::<String>().ok())
}

/// Whether polkitd itself sent this call, so no other process can put up a
/// password dialog. Asked anew each time: polkitd has a new unique name after
/// a restart, and the bus never reuses one.
async fn from_polkitd(conn: &Connection, header: &Header<'_>) -> Result<(), AgentError> {
    match (header.sender(), polkitd_owner(conn).await) {
        (Some(sender), Some(owner)) if sender.as_str() == owner => Ok(()),
        _ => {
            log("refused a call that did not come from polkitd");
            Err(AgentError::NotAuthorized(
                "only polkitd may call this agent".into(),
            ))
        }
    }
}

#[zbus::interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl Agent {
    /// Returns once the user has authenticated, given up or been cancelled.
    #[allow(clippy::too_many_arguments)]
    async fn begin_authentication(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        action_id: String,
        message: String,
        _icon_name: String,
        details: HashMap<String, String>,
        cookie: String,
        identities: identity::Raw,
    ) -> Result<(), AgentError> {
        from_polkitd(conn, &header).await?;
        // SAFETY: getuid can't fail.
        let me = unsafe { libc::getuid() };
        let Some(choice) = identity::choose(&identity::parse(&identities), &System, me) else {
            log(&format!(
                "{action_id}: polkitd offered nobody to authenticate as"
            ));
            return Err(AgentError::Failed("no usable identity".into()));
        };
        let (reply, answer) = async_channel::bounded(1);
        let request = Request {
            action_id,
            message,
            details,
            cookie,
            choice,
            reply,
        };
        let _ = self.tx.send(Msg::Begin(request)).await;
        match answer.recv().await {
            Ok(Answer::Authenticated) => Ok(()),
            Ok(Answer::Cancelled) => {
                Err(AgentError::Cancelled("authentication was cancelled".into()))
            }
            Ok(Answer::Failed(why)) => Err(AgentError::Failed(why)),
            Err(_) => Err(AgentError::Failed("the agent is shutting down".into())),
        }
    }

    async fn cancel_authentication(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        cookie: String,
    ) -> Result<(), AgentError> {
        from_polkitd(conn, &header).await?;
        let _ = self.tx.send(Msg::Cancel(cookie)).await;
        Ok(())
    }
}

fn call<B>(
    conn: &Connection,
    (bus, path, interface): (&str, &str, &str),
    method: &str,
    body: &B,
) -> zbus::Result<zbus::Message>
where
    B: serde::ser::Serialize + zbus::zvariant::DynamicType,
{
    zbus::block_on(conn.call_method(Some(bus), path, Some(interface), method, body))
}

/// The id of the session this agent serves. A user service has no session of
/// its own, so it takes the one the user's desktop runs in.
fn session_id(conn: &Connection) -> Result<String> {
    let manager = (LOGIND, LOGIND_PATH, "org.freedesktop.login1.Manager");
    if let Ok(id) = std::env::var("XDG_SESSION_ID")
        && call(conn, manager, "GetSession", &(&id,)).is_ok()
    {
        return Ok(id);
    }
    // SAFETY: getuid can't fail.
    let uid = unsafe { libc::getuid() };
    let m = call(conn, manager, "GetUser", &(uid,)).context("logind")?;
    let user = m.body().deserialize::<OwnedObjectPath>()?;
    let m = call(
        conn,
        (LOGIND, user.as_str(), "org.freedesktop.DBus.Properties"),
        "Get",
        &("org.freedesktop.login1.User", "Display"),
    )
    .context("logind")?;
    let display: OwnedVariant = m.body().deserialize()?;
    let (id, _): (String, OwnedObjectPath) = display.try_into()?;
    anyhow::ensure!(!id.is_empty(), "this user has no graphical session yet");
    Ok(id)
}

/// The language polkitd should write its messages in.
fn locale() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "C.UTF-8".into())
}

type Subject = (&'static str, HashMap<&'static str, Variant<'static>>);

fn subject(session: &str) -> Subject {
    let id = Variant::from(session.to_owned());
    ("unix-session", HashMap::from([("session-id", id)]))
}

const REGISTRAR: (&str, &str, &str) = (POLKIT, AUTHORITY_PATH, AUTHORITY);

/// Where the agent registers: polkitd, or a stand-in for it in tests.
trait Registrar {
    /// Registers for the current session. Returns the session's id and the
    /// unique bus name of the polkitd that has it now.
    fn register(&self) -> Result<(String, Option<String>)>;
    fn unregister(&self, session: &str);
}

/// Whether polkitd refused to register because the session has an agent. It
/// has no error name for this, only `Failed` and this text, never translated.
fn already_exists(e: &zbus::Error) -> bool {
    matches!(e, zbus::Error::MethodError(_, Some(text), _) if text.contains("already exists"))
}

struct Polkitd(Connection);

impl Registrar for Polkitd {
    fn register(&self) -> Result<(String, Option<String>)> {
        let session = session_id(&self.0)?;
        let register = || {
            call(
                &self.0,
                REGISTRAR,
                "RegisterAuthenticationAgent",
                &(subject(&session), locale(), AGENT_PATH),
            )
        };
        let reply = match register() {
            // polkitd may still have this agent, from a try whose answer never
            // came, and would refuse it for good. Only the connection that
            // registered an agent can remove it, so another agent is safe.
            // Not done up front: a hung polkitd would take two timeouts.
            Err(e) if already_exists(&e) => {
                self.unregister(&session);
                register()
            }
            reply => reply,
        }?;
        // The sender is the polkitd that took the registration, even if
        // another has its name by now.
        let owner = reply.header().sender().map(|s| s.to_string());
        Ok((session, owner))
    }

    fn unregister(&self, session: &str) {
        let _ = call(
            &self.0,
            REGISTRAR,
            "UnregisterAuthenticationAgent",
            &(subject(session), AGENT_PATH),
        );
    }
}

enum Event {
    /// polkitd took or left its name: its new unique name, empty if it left.
    Polkitd(String),
    BusLost,
    /// Unregister, then hang up.
    Stop(mpsc::Sender<()>),
}

/// The running agent.
pub struct Handle(mpsc::Sender<Event>);

impl Handle {
    /// Unregisters, waiting a moment for polkitd to take note.
    pub fn stop(&self) {
        let (done, wait) = mpsc::channel();
        if self.0.send(Event::Stop(done)).is_ok() {
            let _ = wait.recv_timeout(Duration::from_secs(1));
        }
    }
}

/// Puts the agent on the system bus and keeps it registered, on threads of
/// its own. `tx` gets what polkitd asks, and [`Msg::BusLost`] if the bus goes.
pub fn start(tx: Sender<Msg>) -> Handle {
    let (events, rx) = mpsc::channel();
    let watcher = events.clone();
    std::thread::spawn(move || {
        if let Err(e) = serve(&tx, watcher, &rx) {
            log(&format!("system bus: {e:#}"));
            let _ = tx.send_blocking(Msg::BusLost);
        }
    });
    Handle(events)
}

/// Reports every change of polkitd's bus name until the bus goes away.
fn watch_polkitd(mut changes: MessageStream, events: &mpsc::Sender<Event>) {
    loop {
        let next = zbus::block_on(std::future::poll_fn(|cx| {
            Pin::new(&mut changes).poll_next(cx)
        }));
        let event = match next {
            None => Event::BusLost,
            Some(Err(_)) => continue,
            Some(Ok(m)) => match m.body().deserialize::<(String, String, String)>() {
                Ok((_, _, owner)) => Event::Polkitd(owner),
                Err(_) => continue,
            },
        };
        let last = matches!(event, Event::BusLost);
        if events.send(event).is_err() || last {
            return;
        }
    }
}

fn serve(
    tx: &Sender<Msg>,
    watcher: mpsc::Sender<Event>,
    events: &mpsc::Receiver<Event>,
) -> Result<()> {
    let conn = zbus::block_on(
        zbus::connection::Builder::system()
            .method_timeout(CALL_TIMEOUT)
            .serve_at(AGENT_PATH, Agent { tx: tx.clone() })
            .build(),
    )?;
    // Watched before the first try to register, so no restart is missed.
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(DBUS)
        .interface(DBUS)
        .member("NameOwnerChanged")
        .arg(0, POLKIT)
        .build()?;
    let changes = zbus::block_on(MessageStream::for_match_rule(rule, &conn, None))?;
    std::thread::spawn(move || watch_polkitd(changes, &watcher));

    keep_registered(&Polkitd(conn), tx, events)
}

/// Registers, and again whenever polkitd restarts, until told to stop.
fn keep_registered(
    polkitd: &impl Registrar,
    tx: &Sender<Msg>,
    events: &mpsc::Receiver<Event>,
) -> Result<()> {
    let mut session: Option<String> = None;
    // The polkitd that `session` is registered with.
    let mut registered_owner: Option<String> = None;
    let mut told = String::new();
    let mut retry = RETRY_FIRST;
    // When to try to register next; none while registered or without polkitd.
    let mut wait = Some(Duration::ZERO);
    loop {
        let event = match wait {
            Some(t) => events.recv_timeout(t),
            None => events.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match event {
            Err(RecvTimeoutError::Timeout) => match polkitd.register() {
                Ok((id, owner)) => {
                    log(&format!("registered for session {id}"));
                    session = Some(id);
                    registered_owner = owner;
                    told.clear();
                    retry = RETRY_FIRST;
                    wait = None;
                }
                Err(e) => {
                    // The session may not be up yet, or another agent has it.
                    let e = format!("{e:#}");
                    if e != told {
                        log(&format!("not registered: {e}; trying again"));
                        told = e;
                    }
                    wait = Some(retry);
                    retry = (retry * 2).min(RETRY_MAX);
                }
            },
            // Registering started polkitd over D-Bus activation, so this is
            // news of the one that has the registration already.
            Ok(Event::Polkitd(owner))
                if !owner.is_empty() && registered_owner.as_deref() == Some(owner.as_str()) => {}
            Ok(Event::Polkitd(owner)) => {
                // Whatever the old polkitd was asking is void now, and the new
                // one knows no agents.
                session = None;
                registered_owner = None;
                let _ = tx.send_blocking(Msg::PolkitdGone);
                retry = RETRY_FIRST;
                wait = (!owner.is_empty()).then_some(Duration::ZERO);
            }
            Ok(Event::BusLost) => anyhow::bail!("the connection closed"),
            Ok(Event::Stop(done)) => {
                if let Some(id) = &session {
                    polkitd.unregister(id);
                }
                let _ = done.send(());
                return Ok(());
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// Each registration goes to the next polkitd in `news`, by its bus name,
    /// and queues the events beside it before it returns, which is how early
    /// the watcher can be.
    struct Fake {
        news: RefCell<Vec<(&'static str, Vec<Event>)>>,
        events: mpsc::Sender<Event>,
        registered: Cell<u32>,
        unregistered: RefCell<Vec<String>>,
    }

    impl Registrar for Fake {
        fn register(&self) -> Result<(String, Option<String>)> {
            self.registered.set(self.registered.get() + 1);
            let (owner, news) = self.news.borrow_mut().remove(0);
            for event in news {
                self.events.send(event).unwrap();
            }
            Ok(("c1".into(), Some(owner.into())))
        }

        fn unregister(&self, session: &str) {
            self.unregistered.borrow_mut().push(session.into());
        }
    }

    /// Runs until the news stops the agent. Returns the fake and how often the
    /// dialog heard that polkitd was gone.
    fn run(news: Vec<(&'static str, Vec<Event>)>) -> (Fake, usize) {
        let (events, rx) = mpsc::channel();
        let (tx, msgs) = async_channel::unbounded();
        let fake = Fake {
            news: RefCell::new(news),
            events,
            registered: Cell::new(0),
            unregistered: RefCell::new(vec![]),
        };
        keep_registered(&fake, &tx, &rx).unwrap();
        let gone = std::iter::from_fn(|| msgs.try_recv().ok())
            .filter(|m| matches!(m, Msg::PolkitdGone))
            .count();
        (fake, gone)
    }

    fn owner(name: &str) -> Event {
        Event::Polkitd(name.into())
    }

    fn stop() -> Event {
        Event::Stop(mpsc::channel().0)
    }

    #[test]
    fn starting_polkitd_by_registering_is_not_a_restart() {
        let (fake, gone) = run(vec![(":1.5", vec![owner(":1.5"), stop()])]);
        assert_eq!(fake.registered.get(), 1);
        assert_eq!(gone, 0);
        // Only a session that is still registered is unregistered at the end.
        assert_eq!(*fake.unregistered.borrow(), ["c1"]);
    }

    #[test]
    fn registers_again_with_a_restarted_polkitd() {
        let restart = vec![owner(":1.5"), owner(""), owner(":1.6")];
        let (fake, gone) = run(vec![
            (":1.5", restart),
            (":1.6", vec![owner(":1.6"), stop()]),
        ]);
        assert_eq!(fake.registered.get(), 2);
        assert!(gone > 0);
        assert_eq!(*fake.unregistered.borrow(), ["c1"]);
    }
}

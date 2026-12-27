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

/// Whether polkitd itself sent this call, so no other process can put up a
/// password dialog. Asked anew each time: polkitd has a new unique name after
/// a restart, and the bus never reuses one.
async fn from_polkitd(conn: &Connection, header: &Header<'_>) -> Result<(), AgentError> {
    let owner = conn
        .call_method(
            Some(DBUS),
            "/org/freedesktop/DBus",
            Some(DBUS),
            "GetNameOwner",
            &(POLKIT,),
        )
        .await
        .ok()
        .and_then(|m| m.body().deserialize::<String>().ok());
    match (header.sender(), owner) {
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

/// Registers for the current session and returns its id.
fn register(conn: &Connection) -> Result<String> {
    let session = session_id(conn)?;
    call(
        conn,
        REGISTRAR,
        "RegisterAuthenticationAgent",
        &(subject(&session), locale(), AGENT_PATH),
    )?;
    Ok(session)
}

fn unregister(conn: &Connection, session: &str) {
    let _ = call(
        conn,
        REGISTRAR,
        "UnregisterAuthenticationAgent",
        &(subject(session), AGENT_PATH),
    );
}

enum Event {
    /// polkitd took or left its name; whether it is there now.
    Polkitd(bool),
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
                Ok((_, _, owner)) => Event::Polkitd(!owner.is_empty()),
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

    let mut session: Option<String> = None;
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
            Err(RecvTimeoutError::Timeout) => match register(&conn) {
                Ok(id) => {
                    log(&format!("registered for session {id}"));
                    session = Some(id);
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
            Ok(Event::Polkitd(there)) => {
                // Whatever the old polkitd was asking is void now, and the new
                // one knows no agents.
                session = None;
                let _ = tx.send_blocking(Msg::PolkitdGone);
                retry = RETRY_FIRST;
                wait = there.then_some(Duration::ZERO);
            }
            Ok(Event::BusLost) => anyhow::bail!("the connection closed"),
            Ok(Event::Stop(done)) => {
                if let Some(id) = &session {
                    unregister(&conn, id);
                }
                let _ = done.send(());
                return Ok(());
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

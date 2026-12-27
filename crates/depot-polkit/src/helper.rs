//! polkit's root helper, which runs PAM and tells polkitd who authenticated.
//!
//! Since polkit 127 it is socket-activated: connect to
//! `/run/polkit/agent-helper.socket` and send `<username>\n<cookie>\n`. The
//! helper identifies this process from the socket itself (`SO_PEERPIDFD`,
//! `SO_PEERCRED`), so nothing else is sent. Older setups run a setuid binary
//! with the username as its argument and `<cookie>\n` on stdin. From there on
//! both speak the same lines:
//!
//! - `PAM_PROMPT_ECHO_OFF <text>` and `PAM_PROMPT_ECHO_ON <text>` want one
//!   line back;
//! - `PAM_ERROR_MSG <text>` and `PAM_TEXT_INFO <text>` do not;
//! - `SUCCESS` or `FAILURE` ends it.
//!
//! `<text>` is escaped with `g_strescape`. Closing the connection at a prompt
//! makes PAM fail, and `pam_faillock` counts that like a wrong password. So
//! callers open a [`Session`] only once there is an answer to give.

use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use zeroize::Zeroizing;

const SOCKET: &str = "/run/polkit/agent-helper.socket";
const DIRECT: [&str; 2] = [
    "/usr/lib/polkit-1/polkit-agent-helper-1",
    "/usr/libexec/polkit-agent-helper-1",
];

/// The helper reads an answer with `fgets` into 512 bytes (`PAM_MAX_RESP_SIZE`):
/// this much, the newline and a NUL. The rest of a longer one would be taken
/// as the answer to the next prompt.
pub const MAX_ANSWER: usize = 510;
/// The helper's own limit for the username and the cookie.
const MAX_FIELD: usize = 4096;
/// A PAM message is up to 512 bytes, four times that when escaped.
const MAX_LINE: usize = 8192;

/// Bytes that are wiped when dropped.
pub type Secret = Zeroizing<Vec<u8>>;

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// Wants an answer. `echo` is whether the answer may be shown.
    Prompt {
        echo: bool,
        text: String,
    },
    Error(String),
    Info(String),
    Done(Outcome),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Success,
    Failure,
    Cancelled,
    /// The helper could not be reached or stopped making sense.
    Broken(String),
}

/// Why something may not be sent to the helper. Never says what it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsendable {
    Empty,
    TooLong,
    LineBreak,
    /// It would be read as an option.
    LeadingDash,
}

impl fmt::Display for Unsendable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "it is empty",
            Self::TooLong => "it is too long",
            Self::LineBreak => "it has a line break or control character in it",
            Self::LeadingDash => "it starts with a dash",
        })
    }
}

/// A username or cookie, safe to send as one line.
fn field(s: &str) -> Result<&str, Unsendable> {
    if s.is_empty() {
        return Err(Unsendable::Empty);
    }
    if s.len() > MAX_FIELD {
        return Err(Unsendable::TooLong);
    }
    if s.chars().any(char::is_control) {
        return Err(Unsendable::LineBreak);
    }
    Ok(s)
}

fn username_field(s: &str) -> Result<&str, Unsendable> {
    if s.starts_with('-') {
        return Err(Unsendable::LeadingDash);
    }
    field(s)
}

/// Whether `answer` can be sent as one line.
pub fn check_answer(answer: &[u8]) -> Result<(), Unsendable> {
    if answer.len() > MAX_ANSWER {
        return Err(Unsendable::TooLong);
    }
    if answer.iter().any(|b| matches!(b, b'\n' | b'\r' | 0)) {
        return Err(Unsendable::LineBreak);
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Line {
    Prompt { echo: bool, text: String },
    Error(String),
    Info(String),
    Success,
    Failure,
}

/// Undoes `g_strescape`.
fn unescape(s: &[u8]) -> String {
    let mut out = Vec::with_capacity(s.len());
    let mut it = s.iter().copied().peekable();
    while let Some(b) = it.next() {
        if b != b'\\' {
            out.push(b);
            continue;
        }
        match it.next() {
            None => {}
            Some(b'n') => out.push(b'\n'),
            Some(b't') => out.push(b'\t'),
            Some(b'r') => out.push(b'\r'),
            Some(b'b') => out.push(8),
            Some(b'v') => out.push(11),
            Some(b'f') => out.push(12),
            Some(d @ b'0'..=b'7') => {
                let mut n = u32::from(d - b'0');
                for _ in 0..2 {
                    let Some(d) = it.next_if(|d| (b'0'..=b'7').contains(d)) else {
                        break;
                    };
                    n = n * 8 + u32::from(d - b'0');
                }
                out.push(n as u8);
            }
            Some(other) => out.push(other),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// One line from the helper, without its newline.
fn parse_line(line: &[u8]) -> Option<Line> {
    match line {
        b"SUCCESS" => return Some(Line::Success),
        b"FAILURE" => return Some(Line::Failure),
        _ => {}
    }
    let space = line.iter().position(|b| *b == b' ')?;
    let (word, text) = (&line[..space], unescape(&line[space + 1..]));
    match word {
        b"PAM_PROMPT_ECHO_OFF" => Some(Line::Prompt { echo: false, text }),
        b"PAM_PROMPT_ECHO_ON" => Some(Line::Prompt { echo: true, text }),
        b"PAM_ERROR_MSG" => Some(Line::Error(text)),
        b"PAM_TEXT_INFO" => Some(Line::Info(text)),
        _ => None,
    }
}

/// The next line without its newline, or why there is none.
fn read_line(r: &mut impl BufRead) -> Result<Vec<u8>, String> {
    let mut line = vec![];
    r.by_ref()
        .take(MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut line)
        .map_err(|e| format!("cannot read from the polkit helper: {e}"))?;
    if line.pop_if(|b| *b == b'\n').is_some() {
        return Ok(line);
    }
    Err(if line.len() > MAX_LINE {
        "the polkit helper sent an oversized line".into()
    } else {
        "the polkit helper stopped before it finished".into()
    })
}

/// Runs one authentication over `stream`: sends `hello`, then answers each
/// prompt with the next of `answers` until the helper is done. Ends in
/// `Cancelled` without writing anything once `answers` is hung up.
fn converse(
    stream: impl Read + Write,
    hello: &[u8],
    answers: &Receiver<Secret>,
    emit: &mut impl FnMut(Event),
) -> Outcome {
    let mut r = BufReader::new(stream);
    let send = |w: &mut dyn Write, bytes: &[u8]| {
        w.write_all(bytes)
            .and_then(|()| w.flush())
            .map_err(|e| Outcome::Broken(format!("cannot write to the polkit helper: {e}")))
    };
    if let Err(broken) = send(r.get_mut(), hello) {
        return broken;
    }
    loop {
        let line = match read_line(&mut r) {
            Ok(l) => l,
            Err(e) => return Outcome::Broken(e),
        };
        match parse_line(&line) {
            Some(Line::Prompt { echo, text }) => {
                // An answer belongs to the prompt it was typed for.
                while answers.try_recv().is_ok() {}
                emit(Event::Prompt { echo, text });
                let Ok(mut answer) = answers.recv() else {
                    return Outcome::Cancelled;
                };
                if let Err(e) = check_answer(&answer) {
                    return Outcome::Broken(format!("the answer cannot be sent: {e}"));
                }
                // One allocation of the full size, so growing the buffer
                // leaves no copy of the answer behind.
                let mut framed = Zeroizing::new(Vec::with_capacity(answer.len() + 1));
                framed.append(&mut answer);
                framed.push(b'\n');
                if let Err(broken) = send(r.get_mut(), &framed) {
                    return broken;
                }
            }
            Some(Line::Error(text)) => emit(Event::Error(text)),
            Some(Line::Info(text)) => emit(Event::Info(text)),
            Some(Line::Success) => return Outcome::Success,
            Some(Line::Failure) => return Outcome::Failure,
            None => return Outcome::Broken("the polkit helper sent an unknown line".into()),
        }
    }
}

/// An open helper, and the process behind it if this one started it.
struct Transport {
    stream: UnixStream,
    child: Option<Child>,
}

/// Whether `path` is a root-owned setuid program.
fn is_setuid_root(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.uid() == 0 && m.mode() & 0o4000 != 0)
}

/// Connects to the helper's socket. Only where there is no socket at all does
/// it run a setuid helper: a socket that refuses is an error to report.
fn open(socket: &Path, direct: &[&Path], username: &str) -> Result<Transport, String> {
    match UnixStream::connect(socket) {
        Ok(stream) => {
            return Ok(Transport {
                stream,
                child: None,
            });
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot connect to the polkit helper: {e}")),
    }
    let Some(program) = direct.iter().find(|p| is_setuid_root(p)) else {
        return Err("no polkit helper: polkit-agent-helper.socket is not running".into());
    };
    let start = || -> io::Result<Transport> {
        let (ours, theirs) = UnixStream::pair()?;
        let child = Command::new(program)
            .arg(username)
            .stdin(Stdio::from(OwnedFd::from(theirs.try_clone()?)))
            .stdout(Stdio::from(OwnedFd::from(theirs)))
            .spawn()?;
        Ok(Transport {
            stream: ours,
            child: Some(child),
        })
    };
    start().map_err(|e| format!("cannot run the polkit helper: {e}"))
}

/// What a session's owner needs to stop its thread.
#[derive(Default)]
struct Link {
    cancelled: bool,
    stream: Option<UnixStream>,
}

fn lock(m: &Mutex<Link>) -> MutexGuard<'_, Link> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A conversation with the helper on its own thread. Dropping it closes the
/// connection at once.
pub struct Session {
    answers: Sender<Secret>,
    line: Arc<Mutex<Link>>,
}

impl Session {
    /// Starts authenticating `username` for `cookie`. `emit` gets every event,
    /// the last one being [`Event::Done`].
    pub fn start(
        username: &str,
        cookie: &str,
        mut emit: impl FnMut(Event) + Send + 'static,
    ) -> Session {
        let (answers, rx) = mpsc::channel();
        let line = Arc::new(Mutex::new(Link::default()));
        let session = Session {
            answers,
            line: line.clone(),
        };
        let (username, cookie) = (username.to_owned(), cookie.to_owned());
        std::thread::spawn(move || {
            let outcome = run(&username, &cookie, &line, &rx, &mut emit);
            emit(Event::Done(outcome));
        });
        session
    }

    /// Answers the prompt that is waiting.
    pub fn answer(&self, answer: Secret) {
        let _ = self.answers.send(answer);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let mut line = lock(&self.line);
        line.cancelled = true;
        if let Some(stream) = line.stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

fn run(
    username: &str,
    cookie: &str,
    line: &Mutex<Link>,
    answers: &Receiver<Secret>,
    emit: &mut impl FnMut(Event),
) -> Outcome {
    let refused =
        |what: &str, e: Unsendable| Outcome::Broken(format!("the {what} is not usable: {e}"));
    let username = match username_field(username) {
        Ok(u) => u,
        Err(e) => return refused("username", e),
    };
    let cookie = match field(cookie) {
        Ok(c) => c,
        Err(e) => return refused("cookie", e),
    };
    let direct = DIRECT.map(Path::new);
    let Transport { stream, mut child } = match open(Path::new(SOCKET), &direct, username) {
        Ok(t) => t,
        Err(e) => return Outcome::Broken(e),
    };
    let hello = match child {
        Some(_) => format!("{cookie}\n"),
        None => format!("{username}\n{cookie}\n"),
    };
    // The owner needs its own handle to hang up with, so without one there is
    // no conversation.
    let ready = {
        let mut line = lock(line);
        stream.try_clone().map(|s| {
            line.stream = Some(s);
            !line.cancelled
        })
    };
    let outcome = match ready {
        Ok(true) => converse(&stream, hello.as_bytes(), answers, emit),
        Ok(false) => Outcome::Cancelled,
        Err(e) => Outcome::Broken(format!("cannot keep hold of the polkit helper: {e}")),
    };
    let cancelled = {
        let mut line = lock(line);
        line.stream = None;
        line.cancelled
    };
    drop(stream);
    if let Some(child) = &mut child {
        if outcome != Outcome::Success {
            let _ = child.kill();
        }
        let _ = child.wait();
    }
    if cancelled {
        Outcome::Cancelled
    } else {
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn secret(s: &str) -> Secret {
        Zeroizing::new(s.as_bytes().to_vec())
    }

    fn prompt(text: &str) -> Event {
        Event::Prompt {
            echo: false,
            text: text.into(),
        }
    }

    /// What the helper says, and the answer it then expects.
    type Script = &'static [(&'static str, Option<&'static str>)];

    /// Plays the helper: sends each step's text, then expects its answer.
    /// Returns everything after the hello that the agent wrote.
    fn talk(script: Script, answers: &[&str]) -> (Outcome, Vec<Event>) {
        let (agent, helper) = UnixStream::pair().unwrap();
        let fake = thread::spawn(move || {
            let mut r = BufReader::new(helper);
            let mut hello = String::new();
            r.read_line(&mut hello).unwrap();
            r.read_line(&mut hello).unwrap();
            assert_eq!(hello, "ada\n1-c00c1e\n");
            for (say, expect) in script {
                r.get_mut().write_all(say.as_bytes()).unwrap();
                if let Some(expect) = expect {
                    let mut got = String::new();
                    r.read_line(&mut got).unwrap();
                    assert_eq!(got, format!("{expect}\n"));
                }
            }
        });
        let (tx, rx) = mpsc::channel();
        let mut answers = answers.iter();
        let mut events = vec![];
        let outcome = converse(agent, b"ada\n1-c00c1e\n", &rx, &mut |e| {
            if matches!(e, Event::Prompt { .. }) {
                tx.send(secret(answers.next().unwrap())).unwrap();
            }
            events.push(e);
        });
        fake.join().unwrap();
        (outcome, events)
    }

    #[test]
    fn answers_a_password_prompt() {
        let (outcome, events) = talk(
            &[
                ("PAM_PROMPT_ECHO_OFF Password: \n", Some("hunter2")),
                ("SUCCESS\n", None),
            ],
            &["hunter2"],
        );
        assert_eq!(outcome, Outcome::Success);
        assert_eq!(events, [prompt("Password: ")]);
    }

    #[test]
    fn passes_on_messages_and_visible_prompts() {
        let (outcome, events) = talk(
            &[
                ("PAM_TEXT_INFO 2 minutes left \\\"to unlock\\\"\n", None),
                ("PAM_ERROR_MSG caf\\303\\251\\nclosed\n", None),
                ("PAM_PROMPT_ECHO_ON Code: \n", Some("123")),
                ("SUCCESS\n", None),
            ],
            &["123"],
        );
        assert_eq!(outcome, Outcome::Success);
        assert_eq!(
            events,
            [
                Event::Info("2 minutes left \"to unlock\"".into()),
                Event::Error("café\nclosed".into()),
                Event::Prompt {
                    echo: true,
                    text: "Code: ".into()
                },
            ]
        );
    }

    #[test]
    fn a_failure_can_be_retried_with_a_fresh_connection() {
        const ASK: &str = "PAM_PROMPT_ECHO_OFF Password: \n";
        const WRONG: Script = &[(ASK, Some("wrong")), ("FAILURE\n", None)];
        const RIGHT: Script = &[(ASK, Some("right")), ("SUCCESS\n", None)];
        let (first, _) = talk(WRONG, &["wrong"]);
        assert_eq!(first, Outcome::Failure);
        let (second, _) = talk(RIGHT, &["right"]);
        assert_eq!(second, Outcome::Success);
    }

    #[test]
    fn cancelling_at_a_prompt_writes_nothing() {
        let (agent, mut helper) = UnixStream::pair().unwrap();
        helper
            .write_all(b"PAM_PROMPT_ECHO_OFF Password: \n")
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let mut tx = Some(tx);
        let outcome = converse(agent, b"ada\nc\n", &rx, &mut |_| drop(tx.take()));
        assert_eq!(outcome, Outcome::Cancelled);
        let mut sent = String::new();
        helper.read_to_string(&mut sent).unwrap();
        assert_eq!(sent, "ada\nc\n");
    }

    #[test]
    fn an_answer_given_early_is_not_used_for_a_later_prompt() {
        let (agent, helper) = UnixStream::pair().unwrap();
        let (tx, rx) = mpsc::channel();
        tx.send(secret("typed for something else")).unwrap();
        let fake = thread::spawn(move || {
            let mut r = BufReader::new(helper);
            r.get_mut().write_all(b"PAM_PROMPT_ECHO_OFF P: \n").unwrap();
            let mut got = String::new();
            for _ in 0..3 {
                r.read_line(&mut got).unwrap();
            }
            r.get_mut().write_all(b"SUCCESS\n").unwrap();
            got
        });
        converse(agent, b"ada\nc\n", &rx, &mut |_| {
            tx.send(secret("right")).unwrap();
        });
        assert_eq!(fake.join().unwrap(), "ada\nc\nright\n");
    }

    #[test]
    fn a_helper_that_disappears_is_not_a_success() {
        for script in [&[("", None)][..], &[("SUCC", None)][..]] {
            let (outcome, _) = talk(script, &[]);
            assert!(matches!(outcome, Outcome::Broken(_)), "{outcome:?}");
        }
    }

    #[test]
    fn only_the_exact_word_is_a_success() {
        for line in [
            "SUCCESSFUL\n",
            "SUCCESS \n",
            " SUCCESS\n",
            "\n",
            "PAM_OTHER x\n",
        ] {
            assert_eq!(parse_line(line.trim_end_matches('\n').as_bytes()), None);
        }
    }

    #[test]
    fn refuses_an_oversized_line() {
        let long = vec![b'x'; MAX_LINE + 2];
        assert!(read_line(&mut &long[..]).unwrap_err().contains("oversized"));
        let mut fits = vec![b'x'; MAX_LINE];
        fits.push(b'\n');
        assert_eq!(read_line(&mut &fits[..]).unwrap().len(), MAX_LINE);
    }

    #[test]
    fn nothing_sent_can_carry_a_second_line() {
        assert_eq!(field("1-c\nroot"), Err(Unsendable::LineBreak));
        assert_eq!(field("a\rb"), Err(Unsendable::LineBreak));
        assert_eq!(field("a\0b"), Err(Unsendable::LineBreak));
        assert_eq!(field(""), Err(Unsendable::Empty));
        assert_eq!(field(&"x".repeat(MAX_FIELD + 1)), Err(Unsendable::TooLong));
        assert_eq!(
            username_field("--socket-activated"),
            Err(Unsendable::LeadingDash)
        );
        assert_eq!(username_field("DOMAIN\\ada b"), Ok("DOMAIN\\ada b"));
        assert_eq!(check_answer(b"a\nb"), Err(Unsendable::LineBreak));
        assert_eq!(
            check_answer(&[b'x'; MAX_ANSWER + 1]),
            Err(Unsendable::TooLong)
        );
        assert_eq!(check_answer(&[b'x'; MAX_ANSWER]), Ok(()));
    }

    #[test]
    fn runs_a_setuid_helper_only_where_there_is_no_socket() {
        let dir = std::env::temp_dir().join(format!("lamproom-polkit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Not setuid, so it may not be run.
        let plain = Path::new("/bin/sh");
        assert!(!is_setuid_root(plain));
        let missing = open(&dir.join("none"), &[plain], "ada").err().unwrap();
        assert!(missing.contains("not running"), "{missing}");
        // A socket nobody listens on refuses.
        let dead = dir.join("dead");
        drop(std::os::unix::net::UnixListener::bind(&dead).unwrap());
        let refused = open(&dead, &[plain], "ada").err().unwrap();
        assert!(refused.contains("cannot connect"), "{refused}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

//! Spawns `lamproom-board --portal-dialog <kind>` on demand with piped
//! stdin/stdout so the resident portal daemon stays free of GTK memory.

use anyhow::{Context, Result, anyhow};
use depot_core::portal::dialog_ipc::{
    PortalDialogEvent, PortalDialogRequest, PortalDialogResponse,
};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

pub enum CancelOutcome {
    Response(PortalDialogResponse),
    Cancelled,
}

pub fn resolve_dialog_bin() -> (PathBuf, Vec<String>) {
    if let Some(ov) = std::env::var_os("DEPOT_PORTAL_DIALOG_BIN").filter(|v| !v.is_empty()) {
        return (PathBuf::from(ov), Vec::new());
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        let sibling = parent.join("lamproom-board");
        if sibling.is_file() {
            return (sibling, Vec::new());
        }
    }
    (PathBuf::from("lamproom-board"), Vec::new())
}

pub struct DialogHandle {
    child: Arc<Mutex<Option<Child>>>,
    events: Mutex<Option<std::process::ChildStdin>>,
}

impl DialogHandle {
    pub fn send_event(&self, event: &PortalDialogEvent) -> bool {
        let Ok(mut guard) = self.events.lock() else {
            return false;
        };
        let Some(stdin) = guard.as_mut() else {
            return false;
        };
        let Ok(mut line) = serde_json::to_string(event) else {
            return false;
        };
        line.push('\n');
        stdin.write_all(line.as_bytes()).is_ok() && stdin.flush().is_ok()
    }

    pub fn cancel(&self) {
        let mut child_opt = self.child.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut child) = child_opt.take() {
            terminate_and_reap(&mut child);
        }
    }
}

pub fn spawn_dialog(
    kind: &str,
    request: &PortalDialogRequest,
) -> Result<(
    Arc<DialogHandle>,
    mpsc::Receiver<Result<PortalDialogResponse>>,
)> {
    let (bin, extra) = resolve_dialog_bin();
    let mut cmd = Command::new(&bin);
    cmd.args(&extra)
        .args(["--portal-dialog", kind])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawning portal dialog `{}`", bin.display()))?;

    let mut stdin = match child.stdin.take() {
        Some(s) => s,
        None => {
            terminate_and_reap(&mut child);
            return Err(anyhow!("dialog stdin pipe unavailable"));
        }
    };
    let mut req_line = match serde_json::to_string(request) {
        Ok(l) => l,
        Err(e) => {
            terminate_and_reap(&mut child);
            return Err(e.into());
        }
    };
    req_line.push('\n');
    if let Err(e) = stdin
        .write_all(req_line.as_bytes())
        .and_then(|_| stdin.flush())
    {
        drop(stdin);
        terminate_and_reap(&mut child);
        return Err(e).context("writing portal dialog request");
    }

    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            drop(stdin);
            terminate_and_reap(&mut child);
            return Err(anyhow!("dialog stdout pipe unavailable"));
        }
    };

    let child_arc = Arc::new(Mutex::new(Some(child)));
    let handle = Arc::new(DialogHandle {
        child: child_arc.clone(),
        events: Mutex::new(Some(stdin)),
    });

    let (tx, rx) = mpsc::channel();
    if let Err(e) = std::thread::Builder::new()
        .name(format!("portal-dlg-{kind}"))
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let read_res = reader.read_line(&mut line);

            // Reap the child cleanly if it has not been killed by cancel().
            if let Some(mut child) = child_arc.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = child.wait();
            }

            let parsed = match read_res {
                Ok(0) => Err(anyhow!("portal dialog closed without a response")),
                Ok(_) => serde_json::from_str::<PortalDialogResponse>(&line)
                    .context("parsing portal dialog response"),
                Err(e) => Err(e).context("reading portal dialog response"),
            };
            let _ = tx.send(parsed);
        })
    {
        handle.cancel();
        return Err(e).context("spawning portal dialog reader thread");
    }

    Ok((handle, rx))
}

pub fn wait_with_cancel(
    handle: &DialogHandle,
    resp_rx: mpsc::Receiver<Result<PortalDialogResponse>>,
    cancel_rx: mpsc::Receiver<()>,
) -> Result<CancelOutcome> {
    loop {
        if cancel_rx.try_recv().is_ok() {
            handle.cancel();
            return Ok(CancelOutcome::Cancelled);
        }
        match resp_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(Ok(resp)) => return Ok(CancelOutcome::Response(resp)),
            Ok(Err(e)) => return Err(e),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Ok(CancelOutcome::Cancelled);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

fn terminate_and_reap(child: &mut Child) {
    let pid = child.id() as libc::pid_t;
    if pid > 0 {
        // SAFETY: sending SIGTERM to our own spawned child process.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

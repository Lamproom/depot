//! Startup: harden the process, start the agent, show dialogs as they come.

use crate::agent;
use crate::dialog::{Desk, Msg};
use bar_anchor::boot;
use gtk::prelude::*;
use std::cell::Cell;
use std::process::ExitCode;
use std::rc::Rc;

/// Keeps other processes of the same user from reading this one's memory
/// (ptrace, `/proc/<pid>/mem`) and a crash from writing it to disk.
fn harden() {
    // SAFETY: takes integers only.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
        let e = std::io::Error::last_os_error();
        agent::log(&format!("cannot turn core dumps off: {e}"));
    }
}

pub fn run() -> ExitCode {
    harden();
    let app = boot::application("io.github.nathanielinman.LamproomPolkit");
    let lost_bus = Rc::new(Cell::new(false));
    boot::on_activate_once(&app, {
        let lost_bus = lost_bus.clone();
        move |app| {
            let (tx, rx) = async_channel::unbounded();
            let desk = Desk::new(app);
            let agent = Rc::new(agent::start(tx));
            boot::on_terminate({
                let (desk, agent, app) = (desk.clone(), agent.clone(), app.clone());
                move || {
                    desk.close_all();
                    agent.stop();
                    app.quit();
                }
            });
            let app = app.clone();
            boot::run_loop(rx, agent, move |msg| match msg {
                Msg::BusLost => {
                    // systemd starts a fresh one.
                    lost_bus.set(true);
                    desk.close_all();
                    app.quit();
                }
                msg => desk.handle(msg),
            });
        }
    });
    let code = app.run_with_args::<&str>(&[]);
    if lost_bus.get() {
        return ExitCode::FAILURE;
    }
    ExitCode::from(code.get())
}

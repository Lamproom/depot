//! `org.freedesktop.impl.portal.Access` backed by a sanitized Layer-Shell modal.

use crate::dialog_runner::{self, CancelOutcome, DialogHandle};
use crate::linux::{CANCELLED, DONE, FAILED, RequestObject, Vardict, caller, opt_str, owned};
use depot_core::portal::dialog_ipc::{
    AccessChoice, AccessChoiceOption, AccessSpec, PortalDialogRequest, PortalDialogResponse,
};
use depot_core::text::clean;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use zbus::{Connection, OwnedObjectPath, Variant, interface, message::Header};

struct ActiveAccess {
    owner: String,
    cancel_tx: mpsc::Sender<()>,
    dialog: Arc<DialogHandle>,
}

#[derive(Clone, Default)]
pub struct AccessBackend {
    active: Arc<Mutex<HashMap<String, ActiveAccess>>>,
}

impl AccessBackend {
    fn cancel_entries(entries: Vec<(mpsc::Sender<()>, Arc<DialogHandle>)>) {
        for (tx, dlg) in entries {
            let _ = tx.send(());
            dlg.cancel();
        }
    }

    pub fn cancel_owner(&self, bus_name: &str) {
        let entries: Vec<_> = self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|e| e.owner == bus_name)
            .map(|e| (e.cancel_tx.clone(), e.dialog.clone()))
            .collect();
        Self::cancel_entries(entries);
    }

    pub fn cancel_all(&self) {
        let entries: Vec<_> = self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|e| (e.cancel_tx.clone(), e.dialog.clone()))
            .collect();
        Self::cancel_entries(entries);
    }
}

/// Parses `choices` (`a(ssa(ss)s)`) from `AccessDialog` options.
fn parse_choices(options: &Vardict) -> Vec<AccessChoice> {
    let Some(val) = options.get("choices") else {
        return Vec::new();
    };
    let Variant::Array(arr) = &**val else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter() {
        let Variant::Structure(s) = item else {
            continue;
        };
        let fields = s.fields();
        if fields.len() != 4 {
            continue;
        }
        let (Variant::Str(id), Variant::Str(label), Variant::Array(opts_arr), Variant::Str(sel)) =
            (&fields[0], &fields[1], &fields[2], &fields[3])
        else {
            continue;
        };
        let mut opts = Vec::new();
        for o in opts_arr.iter() {
            if let Variant::Structure(os) = o
                && let [Variant::Str(oid), Variant::Str(olabel)] = os.fields()
            {
                opts.push(AccessChoiceOption {
                    id: clean(oid.as_str(), 80),
                    label: clean(olabel.as_str(), 120),
                });
            }
        }
        out.push(AccessChoice {
            id: clean(id.as_str(), 80),
            label: clean(label.as_str(), 120),
            options: opts,
            selected: clean(sel.as_str(), 80),
        });
    }
    out
}

#[interface(name = "org.freedesktop.impl.portal.Access")]
impl AccessBackend {
    #[allow(clippy::too_many_arguments)]
    async fn access_dialog(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        title: String,
        subtitle: String,
        body: String,
        options: Vardict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> (u32, Vardict) {
        let handle_str = handle.as_str().to_owned();
        let owner = caller(&header).unwrap_or_default().to_owned();
        let deny_label = opt_str(&options, "deny_label")
            .map(|s| clean(&s, 40))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Deny".into());
        let grant_label = opt_str(&options, "grant_label")
            .map(|s| clean(&s, 40))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Allow".into());
        let icon = opt_str(&options, "icon")
            .map(|s| clean(&s, 80))
            .unwrap_or_default();
        let choices = parse_choices(&options);

        let spec = PortalDialogRequest::Access(AccessSpec {
            app_id: clean(&app_id, 120),
            title: clean(&title, 160),
            subtitle: clean(&subtitle, 200),
            body: clean(&body, 600),
            deny_label,
            grant_label,
            icon,
            choices,
        });

        if self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&handle_str)
        {
            return (FAILED, Vardict::new());
        }

        let (cancel_tx, cancel_rx) = mpsc::channel();
        let req_obj = RequestObject::new(owner.clone(), cancel_tx.clone());
        if !matches!(
            conn.object_server().at(handle_str.as_str(), req_obj).await,
            Ok(None)
        ) {
            return (FAILED, Vardict::new());
        }

        let (dlg, resp_rx) = match dialog_runner::spawn_dialog("access", &spec) {
            Ok(pair) => pair,
            Err(e) => {
                let _ = conn
                    .object_server()
                    .remove::<RequestObject, _>(handle_str.as_str())
                    .await;
                eprintln!("lamproom-portal: access dialog spawn failed: {e:#}");
                return (FAILED, Vardict::new());
            }
        };

        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                handle_str.clone(),
                ActiveAccess {
                    owner,
                    cancel_tx,
                    dialog: dlg.clone(),
                },
            );

        let (done_tx, done_rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let outcome = dialog_runner::wait_with_cancel(&dlg, resp_rx, cancel_rx);
            let _ = done_tx.send_blocking(outcome);
        });
        let outcome = done_rx.recv().await;

        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&handle_str);
        let _ = conn
            .object_server()
            .remove::<RequestObject, _>(handle_str.as_str())
            .await;

        match outcome {
            Ok(Ok(CancelOutcome::Response(PortalDialogResponse::Access {
                granted: true,
                choices,
            }))) => {
                let mut results = Vardict::new();
                if !choices.is_empty() {
                    results.insert("choices".into(), owned(Variant::from(choices)));
                }
                (DONE, results)
            }
            Ok(Ok(CancelOutcome::Response(_))) | Ok(Ok(CancelOutcome::Cancelled)) => {
                (CANCELLED, Vardict::new())
            }
            Ok(Err(e)) => {
                eprintln!("lamproom-portal: access dialog error: {e:#}");
                (FAILED, Vardict::new())
            }
            Err(_) => (FAILED, Vardict::new()),
        }
    }
}

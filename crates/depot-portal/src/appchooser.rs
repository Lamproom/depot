//! `org.freedesktop.impl.portal.AppChooser` (version 2) delegating UI to
//! `lamproom-board --portal-dialog app-chooser` on demand.

use crate::dialog_runner::{self, CancelOutcome, DialogHandle};
use crate::linux::{CANCELLED, DONE, FAILED, RequestObject, Vardict, caller, opt_str, owned};
use depot_core::portal::desktop;
use depot_core::portal::dialog_ipc::{
    AppChoiceItem, AppChooserSpec, PortalDialogEvent, PortalDialogRequest, PortalDialogResponse,
};
use depot_core::text::clean;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, mpsc};
use zbus::{Connection, OwnedObjectPath, Variant, interface, message::Header};

#[derive(Clone, Default)]
pub struct AppChooserBackend {
    active: Arc<Mutex<HashMap<String, ActiveChooser>>>,
}

struct ActiveChooser {
    owner: String,
    last_choice: String,
    default_id: Option<String>,
    cancel_tx: mpsc::Sender<()>,
    dialog: Option<Arc<DialogHandle>>,
}

impl AppChooserBackend {
    fn cancel_entries(entries: Vec<(mpsc::Sender<()>, Option<Arc<DialogHandle>>)>) {
        for (tx, dlg) in entries {
            let _ = tx.send(());
            if let Some(d) = dlg {
                d.cancel();
            }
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

fn hydrate_choices(
    raw_choices: &[String],
    last_choice: &str,
    default_id: Option<&str>,
) -> Vec<AppChoiceItem> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in raw_choices {
        let id = desktop::normalize_desktop_id(raw);
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        let info = desktop::lookup_app(&id);
        let (name, comment, icon) = match info {
            Some(de) => (de.name, de.comment, de.icon),
            None => (id.clone(), String::new(), String::new()),
        };
        out.push(AppChoiceItem {
            is_last_choice: !last_choice.is_empty()
                && desktop::normalize_desktop_id(last_choice) == id,
            is_default: default_id.is_some_and(|d| d == id),
            from_portal_choices: true,
            id,
            name: clean(&name, 80),
            comment: clean(&comment, 120),
            icon: clean(&icon, 120),
        });
    }
    out
}

fn build_all_apps(
    content_type: &str,
    last_choice: &str,
    default_id: Option<&str>,
) -> Vec<AppChoiceItem> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push_entry = |de: desktop::DesktopEntry| {
        if !seen.insert(de.id.clone()) {
            return;
        }
        let matches_mime =
            !content_type.is_empty() && de.mime_types.iter().any(|m| m == content_type);
        out.push(AppChoiceItem {
            is_last_choice: !last_choice.is_empty()
                && desktop::normalize_desktop_id(last_choice) == de.id,
            is_default: default_id.is_some_and(|d| d == de.id),
            from_portal_choices: matches_mime,
            id: de.id,
            name: clean(&de.name, 80),
            comment: clean(&de.comment, 120),
            icon: clean(&de.icon, 120),
        });
    };
    if !content_type.is_empty() {
        // Include NoDisplay=true MIME handlers matching content_type first.
        for de in desktop::list_apps_for_mime(Some(content_type)) {
            push_entry(de);
        }
    }
    for de in desktop::list_apps_for_mime(None) {
        push_entry(de);
    }
    out.sort_by_key(|a| (!a.from_portal_choices, a.name.to_lowercase()));
    out
}

#[interface(name = "org.freedesktop.impl.portal.AppChooser")]
impl AppChooserBackend {
    #[allow(clippy::too_many_arguments)]
    async fn choose_application(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        choices: Vec<String>,
        options: Vardict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> (u32, Vardict) {
        let handle_str = handle.as_str().to_owned();
        let owner = caller(&header).unwrap_or_default().to_owned();
        let last_choice = opt_str(&options, "last_choice").unwrap_or_default();
        let content_type = opt_str(&options, "content_type").unwrap_or_default();
        let filename = opt_str(&options, "filename").unwrap_or_default();
        let uri = opt_str(&options, "uri").unwrap_or_default();
        let activation_token = opt_str(&options, "activation_token").unwrap_or_default();
        // Run catalog/default filesystem I/O off the async zbus executor.
        let (init_tx, init_rx) = async_channel::bounded(1);
        let ct_init = content_type.clone();
        let lc_init = last_choice.clone();
        let ch_init = choices.clone();
        std::thread::spawn(move || {
            let default_id = if ct_init.is_empty() {
                None
            } else {
                desktop::read_mime_default(&ct_init)
            };
            let items = hydrate_choices(&ch_init, &lc_init, default_id.as_deref());
            let all_apps = build_all_apps(&ct_init, &lc_init, default_id.as_deref());
            let _ = init_tx.send_blocking((default_id, items, all_apps));
        });
        let Ok((default_id, items, all_apps)) = init_rx.recv().await else {
            return (FAILED, Vardict::new());
        };
        let spec = PortalDialogRequest::AppChooser(AppChooserSpec {
            app_id: clean(&app_id, 120),
            content_type: clean(&content_type, 120),
            filename: clean(&filename, 200),
            uri: clean(&uri, 240),
            last_choice: desktop::normalize_desktop_id(&last_choice),
            activation_token: activation_token.clone(),
            choices: items,
            all_apps,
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

        let (dlg, resp_rx) = match dialog_runner::spawn_dialog("app-chooser", &spec) {
            Ok(pair) => pair,
            Err(e) => {
                let _ = conn
                    .object_server()
                    .remove::<RequestObject, _>(handle_str.as_str())
                    .await;
                eprintln!("lamproom-portal: app-chooser spawn failed: {e:#}");
                return (FAILED, Vardict::new());
            }
        };

        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                handle_str.clone(),
                ActiveChooser {
                    owner,
                    last_choice,
                    default_id,
                    cancel_tx,
                    dialog: Some(dlg.clone()),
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
            Ok(Ok(CancelOutcome::Response(PortalDialogResponse::AppChooser {
                accepted: true,
                choice,
                set_default,
                activation_token: out_tok,
            }))) if !choice.trim().is_empty() => {
                let norm = desktop::normalize_desktop_id(&choice);
                if set_default && !content_type.is_empty() {
                    let (save_tx, save_rx) = async_channel::bounded(1);
                    let norm_c = norm.clone();
                    let ct_c = content_type.clone();
                    std::thread::spawn(move || {
                        let _ = save_tx.send_blocking(desktop::set_mime_default(&norm_c, &ct_c));
                    });
                    if let Ok(Err(e)) = save_rx.recv().await {
                        eprintln!(
                            "lamproom-portal: failed to set default for {content_type}: {e:#}"
                        );
                    }
                }
                let mut results = Vardict::new();
                results.insert("choice".into(), owned(Variant::from(norm)));
                let tok = if !out_tok.is_empty() {
                    out_tok
                } else {
                    activation_token
                };
                if !tok.is_empty() {
                    results.insert("activation_token".into(), owned(Variant::from(tok)));
                }
                (DONE, results)
            }
            Ok(Ok(CancelOutcome::Response(_))) | Ok(Ok(CancelOutcome::Cancelled)) => {
                (CANCELLED, Vardict::new())
            }
            Ok(Err(e)) => {
                eprintln!("lamproom-portal: app-chooser error: {e:#}");
                (FAILED, Vardict::new())
            }
            Err(_) => (FAILED, Vardict::new()),
        }
    }

    async fn update_choices(
        &self,
        handle: OwnedObjectPath,
        choices: Vec<String>,
        #[zbus(header)] header: Header<'_>,
    ) {
        let sender = caller(&header);
        let (dlg, last_choice, default_id) = {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = guard.get(handle.as_str()) else {
                return;
            };
            if sender != Some(entry.owner.as_str()) {
                return;
            }
            let Some(dlg) = entry.dialog.clone() else {
                return;
            };
            (dlg, entry.last_choice.clone(), entry.default_id.clone())
        };
        let items = hydrate_choices(&choices, &last_choice, default_id.as_deref());
        let _ = dlg.send_event(&PortalDialogEvent::UpdateChoices { choices: items });
    }

    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        2
    }
}

//! Thin Depot adapter over [`bar_anchor::kit`] and [`bar_anchor::widgets::Status`].

pub use bar_anchor::kit::{
    Emphasis, Mark, WrapBox, badge_row, card, chord_chip, confirm_button as confirm_action_button,
    ellipsized, heading, kv, label, mark_row, mark_row_detail, section_kicker, switch_row,
};
pub use bar_anchor::widgets::Status as Tone;
use gtk::prelude::*;

/// Compact pill badge wrapping [`bar_anchor::kit::badge`] with a required tone.
pub fn badge(text: &str, tone: Tone) -> gtk::Label {
    bar_anchor::kit::badge(text, Some(tone))
}

/// Wrapped text that expands to fill its parent width cleanly inside drawers.
pub fn wrapped(text: &str, classes: &[&str]) -> gtk::Label {
    let l = bar_anchor::kit::wrapped(text, classes);
    l.set_max_width_chars(1);
    l.set_hexpand(true);
    l.set_halign(gtk::Align::Fill);
    l
}

/// Scrolled body with Depot's explicit `max_content_height`.
pub fn scroll_body(content: &gtk::Box, max_height: i32) -> (gtk::Overlay, gtk::ScrolledWindow) {
    let (overlay, scroll) = bar_anchor::kit::scroll_body(content);
    scroll.set_vscrollbar_policy(gtk::PolicyType::Automatic);
    scroll.set_max_content_height(max_height);
    (overlay, scroll)
}

/// Returns `true` when focus sits inside any activatable widget so global
/// `Return`/`KP_Enter` handlers never steal activation from focused buttons,
/// switches, checkboxes, dropdowns, or editable entries.
pub fn focus_in_activatable(window: &gtk::Window) -> bool {
    let Some(focus) = gtk::prelude::GtkWindowExt::focus(window) else {
        return false;
    };
    let mut cur = Some(focus);
    while let Some(w) = cur {
        if w.is::<gtk::Button>()
            || w.is::<gtk::Switch>()
            || w.is::<gtk::CheckButton>()
            || w.is::<gtk::ToggleButton>()
            || w.is::<gtk::DropDown>()
            || w.is::<gtk::Editable>()
            || w.is::<gtk::Text>()
        {
            return true;
        }
        cur = w.parent();
    }
    false
}

/// Drops window focus before removing children so destroyed widgets never leave
/// stale focus state or trigger stray `Enter` activations.
pub fn clear_focus_and_children(window: Option<&gtk::Window>, container: &gtk::Box) {
    if let Some(win) = window {
        gtk::prelude::GtkWindowExt::set_focus(win, None::<&gtk::Widget>);
    }
    while let Some(c) = container.first_child() {
        container.remove(&c);
    }
}

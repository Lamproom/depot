//! Interactive 2D Cairo monitor arrangement canvas with ruler ticks and magnetic snapping.

use bar_anchor::OutputInfo;
use bar_anchor::palette::{self, Palette};
use depot_hw::model::{OutputRule, clean_edid};
use depot_hw::profile::{
    DEFAULT_GRID_PX, DEFAULT_MAGNET_PX, LogicalRect, SnapGuide, logical_size,
    snap_rect_to_neighbors,
};
use gtk::cairo;
use gtk::prelude::*;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

const CANVAS_HEIGHT: i32 = 204;
const PAD_PX: f64 = 24.0;

#[derive(Clone, Copy)]
struct ViewTransform {
    scale: f64,
    offset_x: f64,
    offset_y: f64,
    min_x: i32,
    min_y: i32,
}

impl Default for ViewTransform {
    fn default() -> Self {
        Self {
            scale: 0.1,
            offset_x: PAD_PX,
            offset_y: PAD_PX,
            min_x: 0,
            min_y: 0,
        }
    }
}

struct DragState {
    idx: usize,
    orig_x: i32,
    orig_y: i32,
}

struct CanvasState {
    outputs: Vec<OutputInfo>,
    rules: Vec<OutputRule>,
    pins: BTreeMap<String, Vec<String>>,
    selected: Option<usize>,
    pending_diff: Vec<bool>,
    identify: bool,
    drag: Option<DragState>,
    guides: Vec<SnapGuide>,
    view: ViewTransform,
}

pub struct DisplayCanvas {
    pub area: gtk::DrawingArea,
    state: Rc<RefCell<CanvasState>>,
}

impl DisplayCanvas {
    pub fn new(
        on_select: impl Fn(usize) + 'static,
        on_moved: impl Fn(usize, [i32; 2]) + 'static,
    ) -> Self {
        let area = gtk::DrawingArea::new();
        area.set_hexpand(true);
        area.set_content_height(CANVAS_HEIGHT);
        area.add_css_class("canvas-frame");
        area.set_tooltip_text(Some(
            "Click to select a monitor; drag to reposition with snapping",
        ));

        let state = Rc::new(RefCell::new(CanvasState {
            outputs: Vec::new(),
            rules: Vec::new(),
            pins: BTreeMap::new(),
            selected: None,
            pending_diff: Vec::new(),
            identify: false,
            drag: None,
            guides: Vec::new(),
            view: ViewTransform::default(),
        }));

        let st_draw = state.clone();
        area.set_draw_func(move |_, cr, width, height| {
            let mut st = st_draw.borrow_mut();
            draw_canvas(cr, width as f64, height as f64, &mut st);
        });

        let on_select = Rc::new(on_select);
        let on_moved = Rc::new(on_moved);

        let click = gtk::GestureClick::new();
        let st_click = state.clone();
        let area_click = area.clone();
        let sel_cb = on_select.clone();
        click.connect_pressed(move |_, _, x, y| {
            let hit = {
                let st = st_click.borrow();
                hit_test(&st, x, y)
            };
            if let Some(idx) = hit {
                st_click.borrow_mut().selected = Some(idx);
                area_click.queue_draw();
                sel_cb(idx);
            }
        });
        area.add_controller(click);

        let drag = gtk::GestureDrag::new();
        let st_begin = state.clone();
        let area_begin = area.clone();
        let sel_begin = on_select;
        drag.connect_drag_begin(move |_, x, y| {
            let hit = {
                let st = st_begin.borrow();
                hit_test(&st, x, y)
            };
            if let Some(idx) = hit {
                let mut st = st_begin.borrow_mut();
                let pos = st.rules[idx].position.unwrap_or([0, 0]);
                st.selected = Some(idx);
                st.drag = Some(DragState {
                    idx,
                    orig_x: pos[0],
                    orig_y: pos[1],
                });
                drop(st);
                area_begin.queue_draw();
                sel_begin(idx);
            }
        });

        let st_upd = state.clone();
        let area_upd = area.clone();
        drag.connect_drag_update(move |_, dx, dy| {
            let mut st = st_upd.borrow_mut();
            let Some(ds) = &st.drag else {
                return;
            };
            let idx = ds.idx;
            if idx >= st.rules.len() || st.view.scale <= 1e-6 {
                return;
            }
            let raw_x = ds.orig_x + (dx / st.view.scale).round() as i32;
            let raw_y = ds.orig_y + (dy / st.view.scale).round() as i32;
            let (tw, th) = logical_size(&st.rules[idx]);
            let moving = LogicalRect {
                x: raw_x,
                y: raw_y,
                w: tw,
                h: th,
            };
            let others: Vec<LogicalRect> = st
                .rules
                .iter()
                .enumerate()
                .filter(|(i, r)| *i != idx && r.enabled)
                .map(|(_, r)| {
                    let pos = r.position.unwrap_or([0, 0]);
                    let (w, h) = logical_size(r);
                    LogicalRect {
                        x: pos[0],
                        y: pos[1],
                        w,
                        h,
                    }
                })
                .collect();
            let (nx, ny, guides) =
                snap_rect_to_neighbors(moving, &others, DEFAULT_GRID_PX, DEFAULT_MAGNET_PX);
            st.rules[idx].position = Some([nx, ny]);
            st.guides = guides;
            drop(st);
            area_upd.queue_draw();
        });

        let st_end = state.clone();
        let area_end = area.clone();
        drag.connect_drag_end(move |_, _, _| {
            let finished = {
                let mut st = st_end.borrow_mut();
                let ds = st.drag.take();
                st.guides.clear();
                ds.and_then(|d| {
                    let pos = st.rules.get(d.idx)?.position.unwrap_or([0, 0]);
                    Some((d.idx, pos))
                })
            };
            area_end.queue_draw();
            if let Some((idx, pos)) = finished {
                on_moved(idx, pos);
            }
        });
        area.add_controller(drag);

        Self { area, state }
    }

    pub fn update(
        &self,
        outputs: &[OutputInfo],
        rules: &[OutputRule],
        pins: &BTreeMap<String, Vec<String>>,
        selected: Option<usize>,
        pending_diff: &[bool],
        identify: bool,
    ) {
        let mut st = self.state.borrow_mut();
        st.outputs = outputs.to_vec();
        st.rules = rules.to_vec();
        st.pins = pins.clone();
        st.selected = selected;
        st.pending_diff = pending_diff.to_vec();
        st.identify = identify;
        drop(st);
        self.area.queue_draw();
    }

    pub fn redraw(&self) {
        self.area.queue_draw();
    }
}

fn rgba(cr: &cairo::Context, c: (u8, u8, u8), a: f64) {
    cr.set_source_rgba(
        c.0 as f64 / 255.0,
        c.1 as f64 / 255.0,
        c.2 as f64 / 255.0,
        a,
    );
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let deg = std::f64::consts::PI / 180.0;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -90.0 * deg, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, 90.0 * deg);
    cr.arc(x + r, y + h - r, r, 90.0 * deg, 180.0 * deg);
    cr.arc(x + r, y + r, r, 180.0 * deg, 270.0 * deg);
    cr.close_path();
}

fn rule_rect(rule: &OutputRule) -> LogicalRect {
    let pos = rule.position.unwrap_or([0, 0]);
    let (w, h) = logical_size(rule);
    LogicalRect {
        x: pos[0],
        y: pos[1],
        w,
        h,
    }
}

fn compute_view(w: f64, h: f64, rules: &[OutputRule]) -> ViewTransform {
    if rules.is_empty() {
        return ViewTransform::default();
    }
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for r in rules {
        let rc = rule_rect(r);
        min_x = min_x.min(rc.x);
        min_y = min_y.min(rc.y);
        max_x = max_x.max(rc.x + rc.w);
        max_y = max_y.max(rc.y + rc.h);
    }
    let span_x = (max_x - min_x).max(640) as f64;
    let span_y = (max_y - min_y).max(480) as f64;
    let avail_w = (w - PAD_PX * 2.0).max(80.0);
    let avail_h = (h - PAD_PX * 2.0 - 16.0).max(60.0);
    let scale = (avail_w / span_x).min(avail_h / span_y).clamp(0.02, 0.35);
    let drawn_w = span_x * scale;
    let drawn_h = span_y * scale;
    let offset_x = (w - drawn_w) * 0.5;
    let offset_y = (h - drawn_h) * 0.5 + 8.0;
    ViewTransform {
        scale,
        offset_x,
        offset_y,
        min_x,
        min_y,
    }
}

fn to_screen(v: ViewTransform, x: i32, y: i32) -> (f64, f64) {
    (
        v.offset_x + (x - v.min_x) as f64 * v.scale,
        v.offset_y + (y - v.min_y) as f64 * v.scale,
    )
}

fn hit_test(st: &CanvasState, px: f64, py: f64) -> Option<usize> {
    // Check selected monitor last in reverse so topmost wins.
    for (i, r) in st.rules.iter().enumerate().rev() {
        let rc = rule_rect(r);
        let (x, y) = to_screen(st.view, rc.x, rc.y);
        let rw = rc.w as f64 * st.view.scale;
        let rh = rc.h as f64 * st.view.scale;
        if px >= x && px <= x + rw && py >= y && py <= y + rh {
            return Some(i);
        }
    }
    None
}

fn draw_canvas(cr: &cairo::Context, w: f64, h: f64, st: &mut CanvasState) {
    let p = Palette::for_theme(palette::active_theme());

    // Rounded background frame
    rounded_rect(cr, 0.5, 0.5, w - 1.0, h - 1.0, 10.0);
    rgba(cr, p.well, 1.0);
    let _ = cr.fill_preserve();
    rgba(cr, p.border, 0.9);
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    cr.select_font_face(
        "monospace",
        cairo::FontSlant::Normal,
        cairo::FontWeight::Normal,
    );

    // Subtle 24px snap dot grid
    rgba(cr, p.border, 0.35);
    let mut gx = 20.0;
    while gx < w - 10.0 {
        let mut gy = 20.0;
        while gy < h - 10.0 {
            cr.arc(gx, gy, 0.9, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
            gy += 24.0;
        }
        gx += 24.0;
    }

    if st.rules.is_empty() {
        rgba(cr, p.dim, 1.0);
        cr.set_font_size(11.0);
        let msg = "No outputs reported by compositor";
        if let Ok(ext) = cr.text_extents(msg) {
            cr.move_to((w - ext.width()) * 0.5, h * 0.5);
            let _ = cr.show_text(msg);
        }
        return;
    }

    if st.drag.is_none() {
        st.view = compute_view(w, h, &st.rules);
    }
    let view = st.view;

    // Axis ruler labels for unique logical X edges
    let mut x_ticks: Vec<i32> = Vec::new();
    for r in &st.rules {
        let rc = rule_rect(r);
        for x in [rc.x, rc.x + rc.w] {
            if !x_ticks.contains(&x) {
                x_ticks.push(x);
            }
        }
    }
    x_ticks.sort();
    cr.set_font_size(9.0);
    for tick in x_ticks {
        let (sx, _) = to_screen(view, tick, view.min_y);
        if sx < 14.0 || sx > w - 14.0 {
            continue;
        }
        rgba(cr, p.border, 0.65);
        cr.set_line_width(1.0);
        cr.move_to(sx, 14.0);
        cr.line_to(sx, 20.0);
        let _ = cr.stroke();
        rgba(cr, p.dim, 0.85);
        let txt = tick.to_string();
        if let Ok(ext) = cr.text_extents(&txt) {
            cr.move_to(sx - ext.width() * 0.5, 11.5);
            let _ = cr.show_text(&txt);
        }
    }

    // Magnetic snap guide lines while dragging
    if !st.guides.is_empty() {
        cr.save().ok();
        cr.set_dash(&[4.0, 3.0], 0.0);
        cr.set_line_width(1.2);
        rgba(cr, p.accent, 0.9);
        for g in &st.guides {
            match *g {
                SnapGuide::Vertical(gx) => {
                    let (sx, _) = to_screen(view, gx, view.min_y);
                    cr.move_to(sx, 18.0);
                    cr.line_to(sx, h - 8.0);
                    let _ = cr.stroke();
                }
                SnapGuide::Horizontal(gy) => {
                    let (_, sy) = to_screen(view, view.min_x, gy);
                    cr.move_to(8.0, sy);
                    cr.line_to(w - 8.0, sy);
                    let _ = cr.stroke();
                }
            }
        }
        cr.restore().ok();
    }

    // Draw each monitor card (unselected first, selected last so border pops)
    let mut order: Vec<usize> = (0..st.rules.len()).collect();
    if let Some(sel) = st.selected {
        order.sort_by_key(|&i| i == sel);
    }

    for idx in order {
        let rule = &st.rules[idx];
        let info = st
            .outputs
            .iter()
            .find(|o| rule.connector.as_deref() == Some(o.name.as_str()));
        let rc = rule_rect(rule);
        let (x, y) = to_screen(view, rc.x, rc.y);
        let rw = (rc.w as f64 * view.scale).max(56.0);
        let rh = (rc.h as f64 * view.scale).max(40.0);
        let selected = st.selected == Some(idx);
        let pending = st.pending_diff.get(idx).copied().unwrap_or(false);

        rounded_rect(cr, x + 0.5, y + 0.5, rw - 1.0, rh - 1.0, 7.0);
        if !rule.enabled {
            rgba(cr, p.panel, 0.72);
            let _ = cr.fill_preserve();
            cr.save().ok();
            cr.set_dash(&[4.0, 3.0], 0.0);
            rgba(cr, if selected { p.accent } else { p.idle }, 0.8);
            cr.set_line_width(if selected { 1.8 } else { 1.1 });
            let _ = cr.stroke();
            cr.restore().ok();
        } else {
            rgba(cr, if selected { p.tile_hover } else { p.tile }, 1.0);
            let _ = cr.fill_preserve();
            if selected {
                rgba(cr, p.accent, 0.09);
                let _ = cr.fill_preserve();
                rgba(cr, p.accent, 1.0);
                cr.set_line_width(1.9);
            } else {
                rgba(cr, p.border, 1.0);
                cr.set_line_width(1.1);
            }
            let _ = cr.stroke();

            // Subtle monitor bottom bezel accent bar
            if selected {
                rounded_rect(cr, x + rw * 0.25, y + rh - 5.5, rw * 0.5, 2.5, 1.25);
                rgba(cr, p.accent, 0.55);
                let _ = cr.fill();
            }
        }

        // Top row: Connector name + optional pending amber dot + [N] identify badge
        let conn = rule.display_id();
        cr.select_font_face(
            "monospace",
            cairo::FontSlant::Normal,
            cairo::FontWeight::Bold,
        );
        cr.set_font_size(12.5);
        rgba(
            cr,
            if !rule.enabled {
                p.dim
            } else if selected {
                p.bright
            } else {
                p.fg
            },
            1.0,
        );
        cr.move_to(x + 10.0, y + 20.0);
        let _ = cr.show_text(&conn);
        if pending {
            let conn_w = cr.text_extents(&conn).map(|e| e.width()).unwrap_or(32.0);
            cr.arc(
                x + 10.0 + conn_w + 8.0,
                y + 16.0,
                3.3,
                0.0,
                std::f64::consts::TAU,
            );
            rgba(cr, p.caution, 1.0);
            let _ = cr.fill();
        }

        let badge = format!("{}", idx + 1);
        let bw = 18.0;
        let bh = 16.0;
        let bx = x + rw - bw - 8.0;
        let by = y + 8.0;
        rounded_rect(cr, bx, by, bw, bh, 4.0);
        if st.identify {
            rgba(cr, p.accent, 1.0);
            let _ = cr.fill();
            rgba(cr, p.ink, 1.0);
        } else {
            rgba(cr, p.well, 0.9);
            let _ = cr.fill_preserve();
            rgba(cr, p.border, 0.9);
            cr.set_line_width(0.9);
            let _ = cr.stroke();
            rgba(cr, p.dim, 1.0);
        }
        cr.set_font_size(9.5);
        if let Ok(ext) = cr.text_extents(&badge) {
            cr.move_to(bx + (bw - ext.width()) * 0.5, by + 11.5);
            let _ = cr.show_text(&badge);
        }

        cr.select_font_face(
            "monospace",
            cairo::FontSlant::Normal,
            cairo::FontWeight::Normal,
        );
        if !rule.enabled {
            cr.set_font_size(10.0);
            rgba(cr, p.dim, 1.0);
            cr.move_to(x + 10.0, y + 36.0);
            let _ = cr.show_text("Disabled");
            continue;
        }

        // EDID / model subtitle
        let raw_model = rule
            .model
            .as_deref()
            .or_else(|| info.map(|o| o.model.as_str()));
        let cleaned_model = clean_edid(raw_model);
        cr.set_font_size(9.5);
        if let Some(model) = cleaned_model {
            let short = if let Some(ser) = rule.serial.as_deref() {
                format!("{model} · {ser}")
            } else {
                model
            };
            rgba(cr, p.dim, 1.0);
            cr.move_to(x + 10.0, y + 36.0);
            let _ = cr.show_text(&ellipsize(&short, ((rw - 20.0) / 6.0) as usize));
        } else {
            let tag = "EDID: Unknown (KVM)";
            let tw = cr.text_extents(tag).map(|e| e.width()).unwrap_or(92.0) + 10.0;
            if rw > tw + 16.0 {
                rounded_rect(cr, x + 10.0, y + 26.0, tw, 14.0, 4.0);
                rgba(cr, p.caution, 0.14);
                let _ = cr.fill_preserve();
                rgba(cr, p.caution, 0.45);
                cr.set_line_width(0.8);
                let _ = cr.stroke();
                rgba(cr, p.caution, 1.0);
                cr.move_to(x + 15.0, y + 36.0);
                let _ = cr.show_text(tag);
            } else {
                rgba(cr, p.caution, 1.0);
                cr.move_to(x + 10.0, y + 36.0);
                let _ = cr.show_text("EDID?");
            }
        }

        // Mode & scale line
        if rh > 58.0 {
            let mode_s = rule.mode.as_deref().unwrap_or("preferred");
            let scale = rule.scale.unwrap_or(1.0);
            let spec = format!("{mode_s} · {}x", depot_hw::model::fmt_num(scale));
            cr.set_font_size(9.5);
            rgba(cr, p.fg, 0.92);
            cr.move_to(x + 10.0, y + 54.0);
            let _ = cr.show_text(&ellipsize(&spec, ((rw - 20.0) / 6.0) as usize));
        }

        // Position line
        if rh > 74.0 {
            let pos = rule.position.unwrap_or([0, 0]);
            let pos_s = format!("pos ({}, {})", pos[0], pos[1]);
            cr.set_font_size(9.0);
            rgba(cr, p.dim, 0.9);
            cr.move_to(x + 10.0, y + 68.0);
            let _ = cr.show_text(&pos_s);
        }

        // Workspace pin chips
        if rh > 96.0
            && let Some(ws_list) = rule.connector.as_deref().and_then(|c| st.pins.get(c))
            && !ws_list.is_empty()
        {
            let mut cx = x + 10.0;
            let cy = y + rh - 24.0;
            cr.set_font_size(8.8);
            rgba(cr, p.dim, 0.9);
            cr.move_to(cx, cy + 10.0);
            let _ = cr.show_text("WS");
            cx += 18.0;
            for ws in ws_list {
                let chip_w = (ws.len() as f64 * 6.0 + 9.0).max(16.0);
                if cx + chip_w > x + rw - 8.0 {
                    break;
                }
                rounded_rect(cr, cx, cy, chip_w, 13.5, 3.5);
                rgba(cr, p.well, 0.95);
                let _ = cr.fill_preserve();
                rgba(cr, p.border, 0.9);
                cr.set_line_width(0.8);
                let _ = cr.stroke();
                rgba(cr, p.fg, 0.95);
                cr.move_to(cx + 4.5, cy + 10.0);
                let _ = cr.show_text(ws);
                cx += chip_w + 3.0;
            }
        }
    }

    // Seam coordinate pill between touching adjacent monitors
    if st.rules.len() >= 2 {
        for i in 0..st.rules.len() {
            for j in (i + 1)..st.rules.len() {
                let a = rule_rect(&st.rules[i]);
                let b = rule_rect(&st.rules[j]);
                if !st.rules[i].enabled || !st.rules[j].enabled {
                    continue;
                }
                let seam_x = if (a.x + a.w - b.x).abs() <= 1 {
                    Some(b.x)
                } else if (b.x + b.w - a.x).abs() <= 1 {
                    Some(a.x)
                } else {
                    None
                };
                if let Some(sx_log) = seam_x {
                    let bottom_y = (a.y + a.h).max(b.y + b.h);
                    let (sx, mut sy) = to_screen(view, sx_log, bottom_y);
                    sy = (sy + 13.0).min(h - 11.0);
                    let lbl = format!("seam {sx_log}");
                    cr.set_font_size(8.5);
                    let lw = cr.text_extents(&lbl).map(|e| e.width()).unwrap_or(46.0) + 10.0;
                    rounded_rect(cr, sx - lw * 0.5, sy - 7.5, lw, 15.0, 7.5);
                    rgba(cr, p.panel, 0.96);
                    let _ = cr.fill_preserve();
                    rgba(cr, p.accent, 0.55);
                    cr.set_line_width(0.9);
                    let _ = cr.stroke();
                    rgba(cr, p.accent, 1.0);
                    cr.move_to(sx - lw * 0.5 + 5.0, sy + 3.0);
                    let _ = cr.show_text(&lbl);
                }
            }
        }
    }
}

fn ellipsize(s: &str, max_chars: usize) -> String {
    let max_c = max_chars.max(4);
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_c {
        return s.to_owned();
    }
    let mut out: String = chars.into_iter().take(max_c - 1).collect();
    out.push('…');
    out
}

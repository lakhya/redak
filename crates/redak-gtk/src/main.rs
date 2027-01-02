use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use gtk4::cairo;
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use redak_core::{
    all_presets, ExportOptions, PageImage, PdfRect, PendingRedaction, RedakEngine, RedakError,
    SearchHit,
};

const APP_ID: &str = "org.lakhya.redak-gtk";
const BUILD_NUMBER: &str = "2000";

const SWATCH_COLORS: &[(&str, [f32; 3], &str)] = &[
    ("Black", [0.0, 0.0, 0.0], "#000000"),
    ("White", [1.0, 1.0, 1.0], "#ffffff"),
    ("Red", [0.86, 0.15, 0.15], "#dc2626"),
    ("Blue", [0.15, 0.39, 0.92], "#2563eb"),
    ("Gray", [0.42, 0.45, 0.50], "#6b7280"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTool {
    View,
    Redact,
    Crop,
    Rotate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Debug, Clone, Copy)]
enum DragOp {
    DrawNew {
        page: usize,
        start: (f64, f64),
        curr: (f64, f64),
    },
    Move {
        idx: usize,
        page: usize,
        start_pdf: (f32, f32),
        orig: PdfRect,
        page_w: f32,
        page_h: f32,
    },
    Resize {
        idx: usize,
        page: usize,
        corner: Corner,
        orig: PdfRect,
        page_w: f32,
        page_h: f32,
    },
    Crop {
        page: usize,
        start: (f64, f64),
        curr: (f64, f64),
    },
    CropMove {
        page: usize,
        orig: PdfRect,
        page_w: f32,
        page_h: f32,
    },
    CropResize {
        page: usize,
        corner: Corner,
        orig: PdfRect,
        page_w: f32,
        page_h: f32,
    },
}

#[derive(Debug, Clone)]
struct DocSnapshot {
    page_order: Vec<usize>,
    redactions: Vec<PendingRedaction>,
    /// Keyed by original page index.
    pending_crops: HashMap<usize, PdfRect>,
    page_rotations: Vec<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestoreOutcome {
    None,
    Refresh,
    Rebuild,
}

const MAX_UNDO: usize = 50;

struct AppState {
    engine: RedakEngine,
    current_page: usize,
    zoom: f32,
    tool: ActiveTool,
    redactions: Vec<PendingRedaction>,
    selected_redaction: Option<usize>,
    active_color: [f32; 3],
    search_hits: Vec<SearchHit>,
    page_crops: HashMap<usize, PdfRect>,
    crop_all_pages: bool,
    shared_crop: Option<PdfRect>,
    rotate_all_pages: bool,
    rotate_steps: Vec<(Vec<usize>, i32)>,
    drag_op: Option<DragOp>,
    drag_snap: Option<DocSnapshot>,
    undo_stack: Vec<DocSnapshot>,
    redo_stack: Vec<DocSnapshot>,
    page_cache: HashMap<(usize, i32), PageImage>,
    page_widgets: Vec<gtk4::DrawingArea>,
}

impl AppState {
    fn new() -> Self {
        Self {
            engine: RedakEngine::new(),
            current_page: 0,
            zoom: 1.25,
            tool: ActiveTool::View,
            redactions: Vec::new(),
            selected_redaction: None,
            active_color: [0.0, 0.0, 0.0],
            search_hits: Vec::new(),
            page_crops: HashMap::new(),
            crop_all_pages: false,
            shared_crop: None,
            rotate_all_pages: false,
            rotate_steps: Vec::new(),
            drag_op: None,
            drag_snap: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            page_cache: HashMap::new(),
            page_widgets: Vec::new(),
        }
    }

    fn take_snapshot(&self) -> DocSnapshot {
        DocSnapshot {
            page_order: self.engine.page_order_snapshot(),
            redactions: self.redactions.clone(),
            pending_crops: self.engine.pending_crops_snapshot(),
            page_rotations: self.engine.page_rotations_snapshot(),
        }
    }

    fn push_undo_snapshot(&mut self, snap: DocSnapshot) {
        self.undo_stack.push(snap);
        if self.undo_stack.len() > MAX_UNDO {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    fn record_undo(&mut self) {
        let snap = self.take_snapshot();
        self.push_undo_snapshot(snap);
    }

    fn apply_snapshot(&mut self, snap: DocSnapshot) -> bool {
        let prev_order = self.engine.page_order_snapshot();
        let prev_rots = self.engine.page_rotations_snapshot();
        let order_changed = prev_order != snap.page_order;
        let rots_changed = prev_rots != snap.page_rotations;
        self.redactions = snap.redactions;
        self.engine
            .restore_edits(snap.page_order, snap.pending_crops, &snap.page_rotations);
        if self.tool == ActiveTool::Crop {
            self.page_crops = self.engine.pending_view_crops_snapshot();
            self.shared_crop = None;
        }
        if rots_changed || order_changed {
            self.page_cache.clear();
            self.search_hits.clear();
        }
        let new_count = self.engine.page_count().max(1);
        if self.current_page >= new_count {
            self.current_page = new_count - 1;
        }
        if let Some(sel) = self.selected_redaction {
            if sel >= self.redactions.len() {
                self.selected_redaction = None;
            }
        }
        order_changed
    }

    fn undo(&mut self) -> RestoreOutcome {
        let Some(prev) = self.undo_stack.pop() else {
            return RestoreOutcome::None;
        };
        let cur = self.take_snapshot();
        self.redo_stack.push(cur);
        if self.apply_snapshot(prev) {
            RestoreOutcome::Rebuild
        } else {
            RestoreOutcome::Refresh
        }
    }

    fn redo(&mut self) -> RestoreOutcome {
        let Some(next) = self.redo_stack.pop() else {
            return RestoreOutcome::None;
        };
        let cur = self.take_snapshot();
        self.undo_stack.push(cur);
        if self.apply_snapshot(next) {
            RestoreOutcome::Rebuild
        } else {
            RestoreOutcome::Refresh
        }
    }

    fn reset_doc_state(&mut self) {
        self.current_page = 0;
        self.tool = ActiveTool::View;
        self.redactions.clear();
        self.selected_redaction = None;
        self.search_hits.clear();
        self.page_crops.clear();
        self.crop_all_pages = false;
        self.shared_crop = None;
        self.rotate_all_pages = false;
        self.rotate_steps.clear();
        self.drag_op = None;
        self.drag_snap = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.page_cache.clear();
        self.page_widgets.clear();
    }

    fn ensure_rendered(&mut self, page_index: usize) -> Option<&PageImage> {
        let zoom_key = (self.zoom * 100.0).round() as i32;
        let key = (page_index, zoom_key);
        if !self.page_cache.contains_key(&key) {
            let img = self.engine.render_page(page_index, self.zoom).ok()?;
            self.page_cache.insert(key, img);
        }
        self.page_cache.get(&key)
    }

    fn page_dims_pdf(&self, page_index: usize) -> (f32, f32) {
        self.engine
            .page_info(page_index)
            .map(|p| (p.width, p.height))
            .unwrap_or((612.0, 792.0))
    }

    fn to_pdf_rect(&self, x0: f64, y0: f64, x1: f64, y1: f64) -> PdfRect {
        let z = self.zoom.max(0.1) as f64;
        PdfRect {
            x0: (x0.min(x1) / z) as f32,
            y0: (y0.min(y1) / z) as f32,
            x1: (x0.max(x1) / z) as f32,
            y1: (y0.max(y1) / z) as f32,
        }
    }

    fn applied_crop_origin(&self, page_index: usize) -> (f32, f32) {
        if self.tool == ActiveTool::Crop {
            return (0.0, 0.0);
        }
        self.engine
            .pending_crop(page_index)
            .map(|c| {
                let n = c.normalized();
                (n.x0, n.y0)
            })
            .unwrap_or((0.0, 0.0))
    }

    fn active_crop_for_page(&self, page_index: usize) -> Option<PdfRect> {
        if self.crop_all_pages {
            self.shared_crop
        } else {
            self.page_crops.get(&page_index).copied()
        }
    }

    fn set_active_crop_for_page(&mut self, page_index: usize, rect: PdfRect) {
        let n = rect.normalized();
        if self.crop_all_pages {
            self.shared_crop = Some(n);
        } else {
            self.page_crops.insert(page_index, n);
        }
    }

    fn hit_crop_corner(&self, page_index: usize, px: f64, py: f64) -> Option<Corner> {
        let c = self.active_crop_for_page(page_index)?.normalized();
        let z = self.zoom as f64;
        let tol = 10.0;
        let corners = [
            (Corner::TopLeft, c.x0 as f64 * z, c.y0 as f64 * z),
            (Corner::TopRight, c.x1 as f64 * z, c.y0 as f64 * z),
            (Corner::BottomLeft, c.x0 as f64 * z, c.y1 as f64 * z),
            (Corner::BottomRight, c.x1 as f64 * z, c.y1 as f64 * z),
        ];
        for (corner, cx, cy) in corners {
            if (px - cx).abs() <= tol && (py - cy).abs() <= tol {
                return Some(corner);
            }
        }
        None
    }

    fn hit_crop_rect(&self, page_index: usize, px: f64, py: f64) -> bool {
        let Some(c) = self.active_crop_for_page(page_index) else {
            return false;
        };
        let n = c.normalized();
        let z = self.zoom as f64;
        let x = (px / z) as f32;
        let y = (py / z) as f32;
        x >= n.x0 && x <= n.x1 && y >= n.y0 && y <= n.y1
    }

    fn hit_corner(&self, page_index: usize, px: f64, py: f64) -> Option<(usize, Corner)> {
        let idx = self.selected_redaction?;
        let r = self.redactions.get(idx)?;
        if r.page_index != page_index {
            return None;
        }
        let z = self.zoom as f64;
        let (ox, oy) = self.applied_crop_origin(page_index);
        let n = r.rect.normalized();
        let tol = 9.0;
        let corners = [
            (Corner::TopLeft, (n.x0 - ox) as f64 * z, (n.y0 - oy) as f64 * z),
            (Corner::TopRight, (n.x1 - ox) as f64 * z, (n.y0 - oy) as f64 * z),
            (Corner::BottomLeft, (n.x0 - ox) as f64 * z, (n.y1 - oy) as f64 * z),
            (Corner::BottomRight, (n.x1 - ox) as f64 * z, (n.y1 - oy) as f64 * z),
        ];
        for (corner, cx, cy) in corners {
            if (px - cx).abs() <= tol && (py - cy).abs() <= tol {
                return Some((idx, corner));
            }
        }
        None
    }

    fn hit_rect(&self, page_index: usize, px: f64, py: f64) -> Option<usize> {
        let z = self.zoom as f64;
        let (ox, oy) = self.applied_crop_origin(page_index);
        let x = (px / z) as f32 + ox;
        let y = (py / z) as f32 + oy;
        for (idx, r) in self.redactions.iter().enumerate().rev() {
            if r.page_index != page_index {
                continue;
            }
            let n = r.rect.normalized();
            if x >= n.x0 && x <= n.x1 && y >= n.y0 && y <= n.y1 {
                return Some(idx);
            }
        }
        None
    }

    fn queue_redraw_all(&self) {
        for da in &self.page_widgets {
            da.queue_draw();
        }
    }
}

fn rotate_rect_cw90(r: PdfRect, old_w: f32, old_h: f32, deg: i32) -> PdfRect {
    let n = r.normalized();
    match deg.rem_euclid(360) {
        90 => PdfRect {
            x0: old_h - n.y1,
            y0: n.x0,
            x1: old_h - n.y0,
            y1: n.x1,
        },
        180 => PdfRect {
            x0: old_w - n.x1,
            y0: old_h - n.y1,
            x1: old_w - n.x0,
            y1: old_h - n.y0,
        },
        270 => PdfRect {
            x0: n.y0,
            y0: old_w - n.x1,
            x1: n.y1,
            y1: old_w - n.x0,
        },
        _ => n,
    }
}

fn resize_rect(orig: PdfRect, corner: Corner, dpx: f32, dpy: f32, page_w: f32, page_h: f32, min_sz: f32) -> PdfRect {
    let n = orig.normalized();
    match corner {
        Corner::TopLeft => PdfRect {
            x0: (n.x0 + dpx).clamp(0.0, (n.x1 - min_sz).max(0.0)),
            y0: (n.y0 + dpy).clamp(0.0, (n.y1 - min_sz).max(0.0)),
            x1: n.x1,
            y1: n.y1,
        },
        Corner::TopRight => PdfRect {
            x0: n.x0,
            y0: (n.y0 + dpy).clamp(0.0, (n.y1 - min_sz).max(0.0)),
            x1: (n.x1 + dpx).clamp((n.x0 + min_sz).min(page_w), page_w),
            y1: n.y1,
        },
        Corner::BottomLeft => PdfRect {
            x0: (n.x0 + dpx).clamp(0.0, (n.x1 - min_sz).max(0.0)),
            y0: n.y0,
            x1: n.x1,
            y1: (n.y1 + dpy).clamp((n.y0 + min_sz).min(page_h), page_h),
        },
        Corner::BottomRight => PdfRect {
            x0: n.x0,
            y0: n.y0,
            x1: (n.x1 + dpx).clamp((n.x0 + min_sz).min(page_w), page_w),
            y1: (n.y1 + dpy).clamp((n.y0 + min_sz).min(page_h), page_h),
        },
    }
}

fn load_css() {
    let provider = gtk4::CssProvider::new();
    let mut css = String::from(
        "
        .pdf-desk {
            background-color: #e9eaef;
        }
        .pdf-desk-dark {
            background-color: #1c1c22;
        }
        .pdf-sheet {
            background-color: #ffffff;
            border: 1px solid rgba(0, 0, 0, 0.16);
            box-shadow: 0 3px 12px rgba(0, 0, 0, 0.18);
        }
        .bottom-toolbar {
            border-top: 1px solid alpha(currentColor, 0.14);
            background-color: @headerbar_bg_color;
            padding: 6px 12px;
        }
        .swatch-btn {
            min-width: 22px;
            min-height: 22px;
            padding: 0;
            border-radius: 6px;
            border: 2px solid rgba(128, 128, 128, 0.55);
            box-shadow: none;
        }
        .swatch-btn:hover {
            border-color: @accent_bg_color;
        }
        .drop-active {
            border: 2px dashed @accent_bg_color;
            border-radius: 16px;
            background-color: alpha(@accent_bg_color, 0.06);
        }
        .home-canvas {
            background-color: #ffffff;
        }
        .home-canvas-dark {
            background-color: #1b1d23;
        }
        .home-title {
            font-size: 64px;
            font-weight: 800;
            letter-spacing: -1.5px;
            color: #001233;
        }
        .home-canvas-dark .home-title {
            color: #f1f5ff;
        }
        .home-subtitle {
            font-size: 14px;
            font-weight: 600;
            letter-spacing: 3px;
            color: #1d2d44;
        }
        .home-canvas-dark .home-subtitle {
            color: #b4c2dc;
        }
        .home-rule {
            min-height: 2px;
            min-width: 52px;
            background-color: #1d2d44;
            opacity: 0.72;
        }
        .home-canvas-dark .home-rule {
            background-color: #8fa0be;
        }
        ",
    );
    for (i, &(_, _, hex)) in SWATCH_COLORS.iter().enumerate() {
        css.push_str(&format!(
            ".swatch-{i} {{ background-image: none; background-color: {hex}; }}\n"
        ));
    }
    provider.load_from_data(&css);
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

fn rounded_quad(
    cr: &cairo::Context,
    pts: [(f64, f64); 4],
    radius: f64,
) {
    cr.new_sub_path();
    for i in 0..4 {
        let p_prev = pts[(i + 3) % 4];
        let p_curr = pts[i];
        let p_next = pts[(i + 1) % 4];

        let v1x = p_prev.0 - p_curr.0;
        let v1y = p_prev.1 - p_curr.1;
        let l1 = (v1x * v1x + v1y * v1y).sqrt().max(1e-6);
        let a = (p_curr.0 + v1x / l1 * radius, p_curr.1 + v1y / l1 * radius);

        let v2x = p_next.0 - p_curr.0;
        let v2y = p_next.1 - p_curr.1;
        let l2 = (v2x * v2x + v2y * v2y).sqrt().max(1e-6);
        let b = (p_curr.0 + v2x / l2 * radius, p_curr.1 + v2y / l2 * radius);

        if i == 0 {
            cr.move_to(a.0, a.1);
        } else {
            cr.line_to(a.0, a.1);
        }
        cr.curve_to(p_curr.0, p_curr.1, p_curr.0, p_curr.1, b.0, b.1);
    }
    cr.close_path();
}

/// Bilinear interpolation inside a quad `[tl, tr, br, bl]` for perspective-correct lines & badges.
fn bilerp(pts: [(f64, f64); 4], u: f64, v: f64) -> (f64, f64) {
    let top_x = pts[0].0 + (pts[1].0 - pts[0].0) * u;
    let top_y = pts[0].1 + (pts[1].1 - pts[0].1) * u;
    let bot_x = pts[3].0 + (pts[2].0 - pts[3].0) * u;
    let bot_y = pts[3].1 + (pts[2].1 - pts[3].1) * u;
    (top_x + (bot_x - top_x) * v, top_y + (bot_y - top_y) * v)
}

fn draw_quad_bar(
    cr: &cairo::Context,
    pts: [(f64, f64); 4],
    u0: f64,
    u1: f64,
    v0: f64,
    v1: f64,
    radius: f64,
) {
    let q = [
        bilerp(pts, u0, v0),
        bilerp(pts, u1, v0),
        bilerp(pts, u1, v1),
        bilerp(pts, u0, v1),
    ];
    rounded_quad(cr, q, radius);
}

fn draw_pdf_sheet(
    cr: &cairo::Context,
    pts: [(f64, f64); 4],
    spine_dx: f64,
    spine_dy: f64,
    redacted: bool,
    is_dark: bool,
    reflection: bool,
) {
    let alpha = if reflection { 0.16 } else { 1.0 };

    // 3D beveled blue edge behind the sheet
    let edge = [
        (pts[0].0 + spine_dx, pts[0].1 + spine_dy),
        (pts[1].0 + spine_dx, pts[1].1 + spine_dy),
        (pts[2].0 + spine_dx, pts[2].1 + spine_dy),
        (pts[3].0 + spine_dx, pts[3].1 + spine_dy),
    ];
    let edge_grad = cairo::LinearGradient::new(edge[0].0, edge[0].1, edge[2].0, edge[2].1);
    if is_dark {
        edge_grad.add_color_stop_rgba(0.0, 0.42, 0.64, 0.96, alpha);
        edge_grad.add_color_stop_rgba(1.0, 0.24, 0.43, 0.78, alpha);
    } else {
        edge_grad.add_color_stop_rgba(0.0, 0.66, 0.80, 0.98, alpha);
        edge_grad.add_color_stop_rgba(1.0, 0.39, 0.60, 0.90, alpha);
    }
    rounded_quad(cr, edge, 14.0);
    let _ = cr.set_source(&edge_grad);
    let _ = cr.fill();

    // Front paper face with crisp soft gradient
    let face_grad = cairo::LinearGradient::new(pts[0].0, pts[0].1, pts[2].0, pts[2].1);
    if is_dark {
        face_grad.add_color_stop_rgba(0.0, 0.96, 0.97, 0.99, alpha);
        face_grad.add_color_stop_rgba(1.0, 0.86, 0.90, 0.96, alpha);
    } else {
        face_grad.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, alpha);
        face_grad.add_color_stop_rgba(1.0, 0.91, 0.95, 0.99, alpha);
    }
    rounded_quad(cr, pts, 14.0);
    let _ = cr.set_source(&face_grad);
    let _ = cr.fill_preserve();
    cr.set_source_rgba(0.58, 0.72, 0.90, if reflection { 0.08 } else { 0.45 });
    cr.set_line_width(1.2);
    let _ = cr.stroke();

    // Content placeholder lines (and bold dark redaction bars on right sheet)
    let line_rows: &[(f64, f64, f64, bool)] = if redacted {
        &[
            (0.14, 0.82, 0.30, false),
            (0.14, 0.56, 0.39, false),
            (0.14, 0.80, 0.48, false),
            (0.45, 0.86, 0.57, true),
            (0.14, 0.39, 0.57, false),
            (0.14, 0.82, 0.66, false),
            (0.14, 0.56, 0.76, true),
            (0.61, 0.86, 0.76, false),
            (0.14, 0.78, 0.85, false),
        ]
    } else {
        &[
            (0.14, 0.84, 0.30, false),
            (0.14, 0.80, 0.39, false),
            (0.14, 0.72, 0.48, false),
            (0.14, 0.85, 0.57, false),
            (0.14, 0.76, 0.66, false),
            (0.14, 0.83, 0.75, false),
            (0.14, 0.66, 0.84, false),
        ]
    };

    for &(u0, u1, v, is_redact) in line_rows {
        let half_h = if is_redact { 0.036 } else { 0.017 };
        draw_quad_bar(cr, pts, u0, u1, v - half_h, v + half_h, if is_redact { 4.5 } else { 2.5 });
        if is_redact {
            cr.set_source_rgba(0.03, 0.07, 0.17, alpha);
        } else {
            cr.set_source_rgba(0.73, 0.80, 0.89, alpha);
        }
        let _ = cr.fill();
    }

    // Raised red "PDF" badge at top-left of sheet
    let badge = [
        bilerp(pts, 0.13, 0.085),
        bilerp(pts, 0.53, 0.085),
        bilerp(pts, 0.53, 0.215),
        bilerp(pts, 0.13, 0.215),
    ];
    if !reflection {
        // Subtle badge drop shadow
        let shadow = [
            (badge[0].0, badge[0].1 + 3.0),
            (badge[1].0, badge[1].1 + 3.0),
            (badge[2].0, badge[2].1 + 3.0),
            (badge[3].0, badge[3].1 + 3.0),
        ];
        rounded_quad(cr, shadow, 5.5);
        cr.set_source_rgba(0.55, 0.04, 0.06, 0.28);
        let _ = cr.fill();
    }
    let badge_grad = cairo::LinearGradient::new(badge[0].0, badge[0].1, badge[2].0, badge[2].1);
    badge_grad.add_color_stop_rgba(0.0, 0.93, 0.08, 0.10, alpha);
    badge_grad.add_color_stop_rgba(1.0, 0.72, 0.04, 0.07, alpha);
    rounded_quad(cr, badge, 5.5);
    let _ = cr.set_source(&badge_grad);
    let _ = cr.fill();

    // Crisp perspective-skewed "PDF" text inside badge
    let b_center = bilerp(pts, 0.33, 0.15);
    let top_dx = pts[1].0 - pts[0].0;
    let top_dy = pts[1].1 - pts[0].1;
    let angle = top_dy.atan2(top_dx);
    let _ = cr.save();
    cr.translate(b_center.0, b_center.1);
    cr.rotate(angle);
    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    cr.set_font_size(14.5);
    if let Ok(ext) = cr.text_extents("PDF") {
        cr.move_to(-ext.width() / 2.0 - ext.x_bearing(), -ext.height() / 2.0 - ext.y_bearing());
        cr.set_source_rgba(1.0, 1.0, 1.0, alpha);
        let _ = cr.show_text("PDF");
    }
    let _ = cr.restore();
}

fn draw_redak_hero_illustration(cr: &cairo::Context, width: f64, height: f64, is_dark: bool) {
    let vw = 620.0;
    let vh = 270.0;
    let scale = (width / vw).min(height / vh).clamp(0.35, 1.35);
    let ox = (width - vw * scale) / 2.0;
    let oy = (height - vh * scale) / 2.0;

    let _ = cr.save();
    cr.translate(ox, oy);
    cr.scale(scale, scale);

    // Perspective quads matching the mockup symmetry
    let left_sheet = [(118.0, 22.0), (266.0, 48.0), (294.0, 214.0), (156.0, 232.0)];
    let right_sheet = [(356.0, 48.0), (506.0, 22.0), (468.0, 232.0), (328.0, 214.0)];

    // Soft elliptical floor contact shadows
    for (cx, cy, rx, ry) in [(226.0, 233.0, 86.0, 13.0), (396.0, 233.0, 86.0, 13.0)] {
        let _ = cr.save();
        cr.translate(cx, cy);
        cr.scale(rx, ry);
        let rg = cairo::RadialGradient::new(0.0, 0.0, 0.05, 0.0, 0.0, 1.0);
        if is_dark {
            rg.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 0.55);
            rg.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.0);
        } else {
            rg.add_color_stop_rgba(0.0, 0.14, 0.28, 0.50, 0.24);
            rg.add_color_stop_rgba(1.0, 0.14, 0.28, 0.50, 0.0);
        }
        cr.arc(0.0, 0.0, 1.0, 0.0, std::f64::consts::TAU);
        let _ = cr.set_source(&rg);
        let _ = cr.fill();
        let _ = cr.restore();
    }

    // Subtle glossy floor reflections clipped below y = 234
    let _ = cr.save();
    cr.rectangle(0.0, 234.0, vw, 42.0);
    cr.clip();
    cr.translate(0.0, 466.0);
    cr.scale(1.0, -0.35);
    draw_pdf_sheet(cr, left_sheet, -6.5, 4.0, false, is_dark, true);
    draw_pdf_sheet(cr, right_sheet, 6.5, 4.0, true, is_dark, true);
    let _ = cr.restore();

    // Main crisp PDF sheets
    draw_pdf_sheet(cr, left_sheet, -8.5, 3.0, false, is_dark, false);
    draw_pdf_sheet(cr, right_sheet, 8.5, 3.0, true, is_dark, false);

    // Sweeping curved blue transformation arrow from left sheet -> right sheet
    let arrow_grad = cairo::LinearGradient::new(260.0, 185.0, 360.0, 155.0);
    arrow_grad.add_color_stop_rgba(0.0, 0.58, 0.78, 0.99, 0.20);
    arrow_grad.add_color_stop_rgba(0.45, 0.28, 0.56, 0.94, 0.92);
    arrow_grad.add_color_stop_rgba(1.0, 0.11, 0.34, 0.78, 1.0);

    cr.new_path();
    cr.move_to(255.0, 190.0);
    cr.curve_to(274.0, 166.0, 304.0, 158.0, 331.0, 158.0);
    cr.line_to(329.0, 146.0);
    cr.line_to(359.0, 164.0);
    cr.line_to(329.0, 185.0);
    cr.line_to(331.0, 173.0);
    cr.curve_to(304.0, 171.0, 279.0, 176.0, 255.0, 190.0);
    cr.close_path();
    let _ = cr.set_source(&arrow_grad);
    let _ = cr.fill();

    let _ = cr.restore();
}

fn rgb_to_rgba(c: [f32; 3]) -> gdk::RGBA {
    gdk::RGBA::new(c[0], c[1], c[2], 1.0)
}

fn main() -> glib::ExitCode {
    // NON_UNIQUE skips D-Bus name ownership, which strict Snap AppArmor denies without a dbus slot.
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gtk4::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_activate(build_ui);
    app.run()
}

fn register_bundled_icons() {
    const ICONS: &[(&str, &[u8])] = &[
        ("redak-changes-allow-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-changes-allow-symbolic.svg")),
        ("redak-changes-prevent-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-changes-prevent-symbolic.svg")),
        ("redak-document-open-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-document-open-symbolic.svg")),
        ("redak-edit-cut-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-edit-cut-symbolic.svg")),
        ("redak-edit-redo-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-edit-redo-symbolic.svg")),
        ("redak-edit-undo-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-edit-undo-symbolic.svg")),
        ("redak-go-down-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-go-down-symbolic.svg")),
        ("redak-go-next-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-go-next-symbolic.svg")),
        ("redak-go-previous-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-go-previous-symbolic.svg")),
        ("redak-go-up-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-go-up-symbolic.svg")),
        ("redak-object-rotate-left-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-object-rotate-left-symbolic.svg")),
        ("redak-object-rotate-right-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-object-rotate-right-symbolic.svg")),
        ("redak-system-search-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-system-search-symbolic.svg")),
        ("redak-user-trash-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-user-trash-symbolic.svg")),
        ("redak-weather-clear-night-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-weather-clear-night-symbolic.svg")),
        ("redak-weather-clear-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-weather-clear-symbolic.svg")),
        ("redak-window-close-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-window-close-symbolic.svg")),
        ("redak-zoom-in-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-zoom-in-symbolic.svg")),
        ("redak-zoom-out-symbolic.svg", include_bytes!("../assets/icons/hicolor/scalable/actions/redak-zoom-out-symbolic.svg")),
    ];

    let root = glib::user_cache_dir().join("redak-icons-v1");
    let themed = root.join("hicolor/scalable/actions");
    if std::fs::create_dir_all(&themed).is_ok() {
        for &(name, bytes) in ICONS {
            let p_themed = themed.join(name);
            if !p_themed.exists() {
                let _ = std::fs::write(&p_themed, bytes);
            }
            let p_flat = root.join(name);
            if !p_flat.exists() {
                let _ = std::fs::write(&p_flat, bytes);
            }
        }
        if let Some(display) = gdk::Display::default() {
            let theme = gtk4::IconTheme::for_display(&display);
            theme.add_search_path(&root);
        }
    }
}

fn build_ui(app: &adw::Application) {
    register_bundled_icons();
    load_css();

    // White / light default theme
    let style_mgr = adw::StyleManager::default();
    style_mgr.set_color_scheme(adw::ColorScheme::PreferLight);

    let state = Rc::new(RefCell::new(AppState::new()));
    let syncing_ui = Rc::new(Cell::new(false));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Redak")
        .default_width(1260)
        .default_height(860)
        .build();

    let toast_overlay = adw::ToastOverlay::new();
    let active_toast: Rc<RefCell<Option<adw::Toast>>> = Rc::new(RefCell::new(None));
    let root_view = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();

    // Header buttons
    let open_btn = gtk4::Button::builder()
        .icon_name("redak-document-open-symbolic")
        .tooltip_text("Open PDF")
        .build();
    let close_btn = gtk4::Button::builder()
        .icon_name("redak-window-close-symbolic")
        .tooltip_text("Close PDF")
        .visible(false)
        .build();
    let redact_btn = gtk4::ToggleButton::builder()
        .label("Redact")
        .visible(false)
        .build();
    let crop_btn = gtk4::ToggleButton::builder()
        .icon_name("redak-edit-cut-symbolic")
        .tooltip_text("Crop")
        .visible(false)
        .build();
    let rotate_btn = gtk4::ToggleButton::builder()
        .icon_name("redak-object-rotate-right-symbolic")
        .tooltip_text("Rotate")
        .visible(false)
        .build();
    let undo_btn = gtk4::Button::builder()
        .icon_name("redak-edit-undo-symbolic")
        .tooltip_text("Undo (Ctrl+Z)")
        .sensitive(false)
        .visible(false)
        .build();
    let redo_btn = gtk4::Button::builder()
        .icon_name("redak-edit-redo-symbolic")
        .tooltip_text("Redo (Ctrl+Shift+Z)")
        .sensitive(false)
        .visible(false)
        .build();
    let pii_btn = gtk4::MenuButton::builder()
        .icon_name("redak-system-search-symbolic")
        .tooltip_text("Search & PII")
        .visible(false)
        .build();
    let lock_btn = gtk4::Button::builder()
        .icon_name("redak-changes-allow-symbolic")
        .tooltip_text("Set password")
        .visible(false)
        .build();
    let export_btn = gtk4::Button::builder()
        .label("Apply & Export")
        .css_classes(["suggested-action"])
        .visible(false)
        .build();
    let theme_btn = gtk4::Button::builder()
        .icon_name("redak-weather-clear-night-symbolic")
        .tooltip_text("Theme")
        .build();

    let title_widget = adw::WindowTitle::new("Redak", "");
    header.set_title_widget(Some(&title_widget));
    header.pack_start(&open_btn);
    header.pack_start(&close_btn);
    header.pack_start(&redact_btn);
    header.pack_start(&crop_btn);
    header.pack_start(&rotate_btn);
    header.pack_start(&undo_btn);
    header.pack_start(&redo_btn);
    header.pack_end(&theme_btn);
    header.pack_end(&export_btn);
    header.pack_end(&lock_btn);
    header.pack_end(&pii_btn);
    root_view.add_top_bar(&header);

    // Content stack: Home vs Editor
    let stack = gtk4::Stack::new();

    // --- Home Page (pure coded GTK4 + Cairo vector hero; responsive + full-area drag & drop) ---
    let home_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .halign(gtk4::Align::Fill)
        .valign(gtk4::Align::Fill)
        .hexpand(true)
        .vexpand(true)
        .css_classes(["home-canvas"])
        .build();
    let home_clamp = adw::Clamp::builder()
        .maximum_size(760)
        .tightening_threshold(460)
        .vexpand(true)
        .build();
    let home_inner = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .halign(gtk4::Align::Fill)
        .valign(gtk4::Align::Center)
        .vexpand(true)
        .margin_top(28)
        .margin_bottom(18)
        .margin_start(24)
        .margin_end(24)
        .spacing(12)
        .build();
    let home_title = gtk4::Label::builder()
        .label("Redak")
        .css_classes(["home-title"])
        .halign(gtk4::Align::Center)
        .build();

    let sub_row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .spacing(14)
        .margin_bottom(12)
        .build();
    let left_rule = gtk4::Box::builder()
        .valign(gtk4::Align::Center)
        .css_classes(["home-rule"])
        .build();
    let home_subtitle = gtk4::Label::builder()
        .label("PDF Redaction Tool")
        .css_classes(["home-subtitle"])
        .build();
    let right_rule = gtk4::Box::builder()
        .valign(gtk4::Align::Center)
        .css_classes(["home-rule"])
        .build();
    sub_row.append(&left_rule);
    sub_row.append(&home_subtitle);
    sub_row.append(&right_rule);

    let home_open_btn = gtk4::Button::builder()
        .label("Open PDF")
        .css_classes(["suggested-action", "pill"])
        .halign(gtk4::Align::Center)
        .margin_bottom(10)
        .build();

    let hero_area = gtk4::DrawingArea::builder()
        .hexpand(true)
        .vexpand(true)
        .content_width(480)
        .content_height(215)
        .build();
    {
        let mgr = style_mgr.clone();
        hero_area.set_draw_func(move |_area, cr, w, h| {
            draw_redak_hero_illustration(cr, w as f64, h as f64, mgr.is_dark());
        });
    }

    let home_pub = gtk4::Label::builder()
        .label(format!(
            "v{} (Build {}) • Published by LAKHYA • AGPL-3.0",
            env!("CARGO_PKG_VERSION"),
            BUILD_NUMBER
        ))
        .css_classes(["dim-label", "caption"])
        .halign(gtk4::Align::Center)
        .margin_bottom(12)
        .build();

    home_inner.append(&home_title);
    home_inner.append(&sub_row);
    home_inner.append(&home_open_btn);
    home_inner.append(&hero_area);
    home_clamp.set_child(Some(&home_inner));
    home_box.append(&home_clamp);
    home_box.append(&home_pub);
    stack.add_named(&home_box, Some("home"));

    // --- Editor Page (continuous scrollable pages + inline bottom bar) ---
    let editor_vbox = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .build();

    let scroller = gtk4::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .css_classes(["pdf-desk"])
        .build();
    let pages_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(18)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Start)
        .margin_top(20)
        .margin_bottom(24)
        .margin_start(24)
        .margin_end(24)
        .build();
    scroller.set_child(Some(&pages_box));
    editor_vbox.append(&scroller);

    // Inline bottom toolbar: page nav + zoom + active tool sub-menu ALL inline together
    let bottom_bar = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(10)
        .halign(gtk4::Align::Fill)
        .css_classes(["bottom-toolbar"])
        .visible(false)
        .build();
    let bottom_inner = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .halign(gtk4::Align::Center)
        .hexpand(true)
        .build();

    let prev_btn = gtk4::Button::builder()
        .icon_name("redak-go-previous-symbolic")
        .tooltip_text("Previous page")
        .build();
    let page_lbl = gtk4::Label::builder()
        .label("1 / 1")
        .width_chars(7)
        .build();
    let page_btn = gtk4::Button::builder()
        .child(&page_lbl)
        .css_classes(["flat"])
        .tooltip_text("Click to jump to page")
        .build();
    let page_entry = gtk4::Entry::builder()
        .width_chars(5)
        .max_width_chars(6)
        .xalign(0.5)
        .tooltip_text("Enter page number")
        .build();
    let page_stack = gtk4::Stack::new();
    page_stack.add_named(&page_btn, Some("view"));
    page_stack.add_named(&page_entry, Some("edit"));
    page_stack.set_visible_child_name("view");

    let next_btn = gtk4::Button::builder()
        .icon_name("redak-go-next-symbolic")
        .tooltip_text("Next page")
        .build();
    let del_page_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(4)
        .build();
    del_page_box.append(&gtk4::Image::from_icon_name("redak-user-trash-symbolic"));
    del_page_box.append(&gtk4::Label::new(Some("Delete Page")));
    let del_page_btn = gtk4::Button::builder()
        .child(&del_page_box)
        .tooltip_text("Delete current page")
        .sensitive(false)
        .build();
    let zoom_out_btn = gtk4::Button::builder()
        .icon_name("redak-zoom-out-symbolic")
        .tooltip_text("Zoom out (Ctrl + Wheel)")
        .build();
    let zoom_lbl = gtk4::Label::builder()
        .label("125%")
        .width_chars(5)
        .build();
    let zoom_btn = gtk4::Button::builder()
        .child(&zoom_lbl)
        .css_classes(["flat"])
        .tooltip_text("Click to edit zoom %")
        .build();
    let zoom_entry = gtk4::Entry::builder()
        .width_chars(5)
        .max_width_chars(6)
        .xalign(0.5)
        .tooltip_text("Enter zoom % (40–350)")
        .build();
    let zoom_stack = gtk4::Stack::new();
    zoom_stack.add_named(&zoom_btn, Some("view"));
    zoom_stack.add_named(&zoom_entry, Some("edit"));
    zoom_stack.set_visible_child_name("view");

    let zoom_in_btn = gtk4::Button::builder()
        .icon_name("redak-zoom-in-symbolic")
        .tooltip_text("Zoom in (Ctrl + Wheel)")
        .build();

    bottom_inner.append(&prev_btn);
    bottom_inner.append(&page_stack);
    bottom_inner.append(&next_btn);
    bottom_inner.append(&del_page_btn);
    bottom_inner.append(&gtk4::Separator::new(gtk4::Orientation::Vertical));
    bottom_inner.append(&zoom_out_btn);
    bottom_inner.append(&zoom_stack);
    bottom_inner.append(&zoom_in_btn);

    // Separator shown only when a tool sub-menu is visible
    let tool_sep = gtk4::Separator::builder()
        .orientation(gtk4::Orientation::Vertical)
        .visible(false)
        .build();
    bottom_inner.append(&tool_sep);

    // Inline Redact sub-bar
    let redact_bar = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .visible(false)
        .build();
    let color_lbl = gtk4::Label::new(Some("Color"));
    redact_bar.append(&color_lbl);
    let mut swatch_buttons = Vec::new();
    for (i, &(name, _rgb, _hex)) in SWATCH_COLORS.iter().enumerate() {
        let btn = gtk4::Button::builder()
            .tooltip_text(name)
            .valign(gtk4::Align::Center)
            .css_classes(["swatch-btn", &format!("swatch-{i}")])
            .build();
        redact_bar.append(&btn);
        swatch_buttons.push(btn);
    }
    let color_dialog = gtk4::ColorDialog::builder()
        .with_alpha(false)
        .title("Redaction Color")
        .build();
    let color_picker = gtk4::ColorDialogButton::builder()
        .dialog(&color_dialog)
        .rgba(&rgb_to_rgba([0.0, 0.0, 0.0]))
        .tooltip_text("Custom color")
        .build();
    let redact_del_btn = gtk4::Button::builder()
        .icon_name("redak-user-trash-symbolic")
        .tooltip_text("Delete selected (Del)")
        .sensitive(false)
        .build();
    let redact_clear_btn = gtk4::Button::builder()
        .label("Clear")
        .tooltip_text("Clear all redactions")
        .build();
    let redact_done_btn = gtk4::Button::builder()
        .label("Done")
        .css_classes(["suggested-action"])
        .build();
    redact_bar.append(&color_picker);
    redact_bar.append(&redact_del_btn);
    redact_bar.append(&redact_clear_btn);
    redact_bar.append(&redact_done_btn);
    bottom_inner.append(&redact_bar);

    // Inline Crop sub-bar
    let crop_bar = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .visible(false)
        .build();
    let crop_scope_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .css_classes(["linked"])
        .build();
    let crop_page_tog = gtk4::ToggleButton::builder()
        .label("Page")
        .active(true)
        .build();
    let crop_all_tog = gtk4::ToggleButton::builder()
        .label("All")
        .group(&crop_page_tog)
        .build();
    crop_scope_box.append(&crop_page_tog);
    crop_scope_box.append(&crop_all_tog);
    let crop_reset_btn = gtk4::Button::with_label("Reset");
    let crop_cancel_btn = gtk4::Button::with_label("Cancel");
    let crop_apply_btn = gtk4::Button::builder()
        .label("Apply")
        .css_classes(["suggested-action"])
        .build();
    crop_bar.append(&crop_scope_box);
    crop_bar.append(&crop_reset_btn);
    crop_bar.append(&crop_cancel_btn);
    crop_bar.append(&crop_apply_btn);
    bottom_inner.append(&crop_bar);

    // Inline Rotate sub-bar
    let rotate_bar = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .visible(false)
        .build();
    let rot_scope_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .css_classes(["linked"])
        .build();
    let rot_page_tog = gtk4::ToggleButton::builder()
        .label("Page")
        .active(true)
        .build();
    let rot_all_tog = gtk4::ToggleButton::builder()
        .label("All")
        .group(&rot_page_tog)
        .build();
    rot_scope_box.append(&rot_page_tog);
    rot_scope_box.append(&rot_all_tog);
    let rot_left_btn = gtk4::Button::builder()
        .icon_name("redak-object-rotate-left-symbolic")
        .tooltip_text("Rotate left 90°")
        .build();
    let rot_right_btn = gtk4::Button::builder()
        .icon_name("redak-object-rotate-right-symbolic")
        .tooltip_text("Rotate right 90°")
        .build();
    let rot_180_btn = gtk4::Button::with_label("180°");
    let rot_reset_btn = gtk4::Button::with_label("Reset");
    let rot_cancel_btn = gtk4::Button::with_label("Cancel");
    let rot_apply_btn = gtk4::Button::builder()
        .label("Apply")
        .css_classes(["suggested-action"])
        .build();
    rotate_bar.append(&rot_scope_box);
    rotate_bar.append(&rot_left_btn);
    rotate_bar.append(&rot_right_btn);
    rotate_bar.append(&rot_180_btn);
    rotate_bar.append(&rot_reset_btn);
    rotate_bar.append(&rot_cancel_btn);
    rotate_bar.append(&rot_apply_btn);
    bottom_inner.append(&rotate_bar);

    let bottom_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Never)
        .hexpand(true)
        .child(&bottom_inner)
        .build();
    bottom_bar.append(&bottom_scroll);

    stack.add_named(&editor_vbox, Some("editor"));
    stack.set_visible_child_name("home");
    // Place ToastOverlay inside root_view above bottom_bar so toasts NEVER cover bottom controls
    toast_overlay.set_child(Some(&stack));
    root_view.set_content(Some(&toast_overlay));
    root_view.add_bottom_bar(&bottom_bar);
    window.set_content(Some(&root_view));

    // Helper: refresh toolbar/status/page sizes without RefCell double borrow
    let refresh_ui: Rc<dyn Fn()> = {
        let state = state.clone();
        let stack = stack.clone();
        let title_widget = title_widget.clone();
        let close_btn = close_btn.clone();
        let redact_btn = redact_btn.clone();
        let crop_btn = crop_btn.clone();
        let rotate_btn = rotate_btn.clone();
        let undo_btn = undo_btn.clone();
        let redo_btn = redo_btn.clone();
        let pii_btn = pii_btn.clone();
        let lock_btn = lock_btn.clone();
        let export_btn = export_btn.clone();
        let tool_sep = tool_sep.clone();
        let bottom_bar = bottom_bar.clone();
        let redact_bar = redact_bar.clone();
        let crop_bar = crop_bar.clone();
        let rotate_bar = rotate_bar.clone();
        let redact_del_btn = redact_del_btn.clone();
        let color_picker = color_picker.clone();
        let del_page_btn = del_page_btn.clone();
        let page_lbl = page_lbl.clone();
        let zoom_lbl = zoom_lbl.clone();
        let crop_all_tog = crop_all_tog.clone();
        let rot_all_tog = rot_all_tog.clone();
        let syncing_ui = syncing_ui.clone();
        Rc::new(move || {
            let snapshot = {
                let mut st = state.borrow_mut();
                if !st.engine.is_loaded() {
                    None
                } else {
                    let count = st.engine.page_count().max(1);
                    let cur = st.current_page.min(count - 1);
                    st.current_page = cur;
                    let zoom = st.zoom;
                    let mut sizes = Vec::with_capacity(count);
                    for i in 0..count {
                        let (pw, ph) = st.page_dims_pdf(i);
                        let (vw, vh) = if st.tool != ActiveTool::Crop {
                            if let Some(c) = st.engine.pending_crop(i) {
                                (c.width(), c.height())
                            } else {
                                (pw, ph)
                            }
                        } else {
                            (pw, ph)
                        };
                        sizes.push(((vw * zoom).round() as i32, (vh * zoom).round() as i32));
                    }
                    let widgets = st.page_widgets.clone();
                    let active_col = st
                        .selected_redaction
                        .and_then(|idx| st.redactions.get(idx))
                        .map(|r| r.color)
                        .unwrap_or(st.active_color);
                    let has_sel = st.selected_redaction.is_some();
                    let can_undo = !st.undo_stack.is_empty();
                    let can_redo = !st.redo_stack.is_empty();
                    let protected = st.engine.is_password_protected();
                    Some((
                        st.engine.file_name().to_string(),
                        count,
                        cur,
                        zoom,
                        st.tool,
                        sizes,
                        widgets,
                        active_col,
                        has_sel,
                        can_undo,
                        can_redo,
                        protected,
                    ))
                }
            };

            let loaded = snapshot.is_some();
            close_btn.set_visible(loaded);
            redact_btn.set_visible(loaded);
            crop_btn.set_visible(loaded);
            rotate_btn.set_visible(loaded);
            undo_btn.set_visible(loaded);
            redo_btn.set_visible(loaded);
            pii_btn.set_visible(loaded);
            lock_btn.set_visible(loaded);
            export_btn.set_visible(loaded);
            bottom_bar.set_visible(loaded);

            let Some((
                file_name,
                count,
                cur,
                zoom,
                tool,
                sizes,
                widgets,
                active_col,
                has_sel,
                can_undo,
                can_redo,
                protected,
            )) = snapshot
            else {
                stack.set_visible_child_name("home");
                title_widget.set_title("Redak");
                title_widget.set_subtitle("");
                tool_sep.set_visible(false);
                redact_bar.set_visible(false);
                crop_bar.set_visible(false);
                rotate_bar.set_visible(false);
                undo_btn.set_sensitive(false);
                redo_btn.set_sensitive(false);
                del_page_btn.set_sensitive(false);
                return;
            };

            undo_btn.set_sensitive(can_undo);
            redo_btn.set_sensitive(can_redo);
            del_page_btn.set_sensitive(count > 1);
            if protected {
                lock_btn.set_icon_name("redak-changes-prevent-symbolic");
                lock_btn.set_tooltip_text(Some("Password protected (click to change or remove)"));
            } else {
                lock_btn.set_icon_name("redak-changes-allow-symbolic");
                lock_btn.set_tooltip_text(Some("Set password"));
            }

            stack.set_visible_child_name("editor");
            title_widget.set_title(&file_name);
            page_lbl.set_label(&format!("{} / {count}", cur + 1));
            zoom_lbl.set_label(&format!("{}%", (zoom * 100.0).round() as i32));
            crop_all_tog.set_label(&format!("All ({count})"));
            rot_all_tog.set_label(&format!("All ({count})"));

            syncing_ui.set(true);
            redact_btn.set_active(tool == ActiveTool::Redact);
            crop_btn.set_active(tool == ActiveTool::Crop);
            rotate_btn.set_active(tool == ActiveTool::Rotate);
            color_picker.set_rgba(&rgb_to_rgba(active_col));
            syncing_ui.set(false);

            tool_sep.set_visible(tool != ActiveTool::View);
            redact_bar.set_visible(tool == ActiveTool::Redact);
            crop_bar.set_visible(tool == ActiveTool::Crop);
            rotate_bar.set_visible(tool == ActiveTool::Rotate);
            redact_del_btn.set_sensitive(has_sel);

            for (da, (w, h)) in widgets.iter().zip(sizes.iter()) {
                da.set_content_width(*w);
                da.set_content_height(*h);
                da.queue_draw();
            }
        })
    };

    // Helper: scroll viewport smoothly to page index
    let scroll_to_page: Rc<dyn Fn(usize)> = {
        let state = state.clone();
        let scroller = scroller.clone();
        let pages_box = pages_box.clone();
        Rc::new(move |idx: usize| {
            let (da, fallback_y) = {
                let st = state.borrow();
                let z = st.zoom;
                let mut y = 0.0f64;
                for i in 0..idx.min(st.engine.page_count()) {
                    let h = if st.tool != ActiveTool::Crop {
                        if let Some(c) = st.engine.pending_crop(i) {
                            c.height()
                        } else {
                            st.page_dims_pdf(i).1
                        }
                    } else {
                        st.page_dims_pdf(i).1
                    };
                    y += (h * z).round() as f64 + 2.0 + 18.0;
                }
                (st.page_widgets.get(idx).cloned(), y)
            };
            let adj = scroller.vadjustment();
            let raw_y = da
                .and_then(|d| d.compute_bounds(&pages_box))
                .map(|b| b.y() as f64)
                .filter(|&y| idx == 0 || y > 0.5)
                .unwrap_or(fallback_y);
            let max_y = (adj.upper() - adj.page_size()).max(0.0);
            adj.set_value(raw_y.clamp(0.0, max_y));
        })
    };

    // Helper: rebuild all page DrawingAreas inside pages_box
    let rebuild_pages: Rc<dyn Fn()> = {
        let state = state.clone();
        let pages_box = pages_box.clone();
        let refresh_ui = refresh_ui.clone();
        let color_picker = color_picker.clone();
        let redact_del_btn = redact_del_btn.clone();
        let syncing_ui = syncing_ui.clone();
        Rc::new(move || {
            while let Some(child) = pages_box.first_child() {
                pages_box.remove(&child);
            }
            let (count, zoom) = {
                let mut st = state.borrow_mut();
                st.page_widgets.clear();
                st.page_cache.clear();
                (st.engine.page_count(), st.zoom)
            };

            let mut widgets = Vec::with_capacity(count);
            for page_idx in 0..count {
                let (pw, ph) = state.borrow().page_dims_pdf(page_idx);
                let frame = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Vertical)
                    .halign(gtk4::Align::Center)
                    .css_classes(["pdf-sheet"])
                    .build();
                let da = gtk4::DrawingArea::builder()
                    .content_width((pw * zoom).round() as i32)
                    .content_height((ph * zoom).round() as i32)
                    .build();

                // --- Draw function for this page ---
                {
                    let state = state.clone();
                    da.set_draw_func(move |_area, cr, w, h| {
                        // Always paint pure white paper behind page so dark theme never bleeds through
                        cr.set_source_rgb(1.0, 1.0, 1.0);
                        cr.rectangle(0.0, 0.0, w as f64, h as f64);
                        let _ = cr.fill();

                        let mut st = state.borrow_mut();
                        let rendered = st.ensure_rendered(page_idx).map(|img| {
                            let mut data = img.rgba.clone();
                            for px in data.chunks_exact_mut(4) {
                                px.swap(0, 2);
                                px[3] = 255;
                            }
                            (data, img.width, img.height, img.stride)
                        });
                        if let Some((data, img_w, img_h, stride)) = rendered {
                            let z = st.zoom as f64;
                            let pw = img_w as f64;
                            let ph = img_h as f64;
                            let (ox, oy) = st.applied_crop_origin(page_idx);

                            let _ = cr.save();
                            if ox != 0.0 || oy != 0.0 {
                                cr.translate(-(ox as f64) * z, -(oy as f64) * z);
                            }

                            if let Ok(surface) = cairo::ImageSurface::create_for_data(
                                data,
                                cairo::Format::ARgb32,
                                img_w,
                                img_h,
                                stride,
                            ) {
                                let _ = cr.set_source_surface(&surface, 0.0, 0.0);
                                let _ = cr.paint();
                            }

                            // Active search hit highlights
                            for hit in st.search_hits.iter().filter(|h| h.page_index == page_idx) {
                                cr.set_source_rgba(0.96, 0.62, 0.04, 0.28);
                                cr.rectangle(
                                    hit.rect.x0 as f64 * z,
                                    hit.rect.y0 as f64 * z,
                                    hit.rect.width() as f64 * z,
                                    hit.rect.height() as f64 * z,
                                );
                                let _ = cr.fill_preserve();
                                cr.set_source_rgba(0.96, 0.62, 0.04, 0.95);
                                cr.set_line_width(1.2);
                                let _ = cr.stroke();
                            }

                            // Pending redaction rectangles with chosen fill colors
                            for (idx, r) in st.redactions.iter().enumerate() {
                                if r.page_index != page_idx {
                                    continue;
                                }
                                let n = r.rect.normalized();
                                let x = n.x0 as f64 * z;
                                let y = n.y0 as f64 * z;
                                let rw = n.width() as f64 * z;
                                let rh = n.height() as f64 * z;
                                let [cr_r, cr_g, cr_b] = r.color;

                                cr.set_source_rgb(cr_r as f64, cr_g as f64, cr_b as f64);
                                cr.rectangle(x, y, rw, rh);
                                let _ = cr.fill_preserve();

                                let selected = st.selected_redaction == Some(idx);
                                if selected {
                                    cr.set_source_rgba(0.15, 0.39, 0.92, 1.0);
                                    cr.set_line_width(2.2);
                                } else {
                                    cr.set_source_rgba(0.86, 0.15, 0.15, 0.85);
                                    cr.set_line_width(1.0);
                                }
                                let _ = cr.stroke();

                                // Corner resize handles on selected redaction box
                                if selected {
                                    let hs = 8.0;
                                    for (hx, hy) in [
                                        (x, y),
                                        (x + rw, y),
                                        (x, y + rh),
                                        (x + rw, y + rh),
                                    ] {
                                        cr.set_source_rgb(1.0, 1.0, 1.0);
                                        cr.rectangle(hx - hs / 2.0, hy - hs / 2.0, hs, hs);
                                        let _ = cr.fill_preserve();
                                        cr.set_source_rgb(0.15, 0.39, 0.92);
                                        cr.set_line_width(1.5);
                                        let _ = cr.stroke();
                                    }
                                }
                            }

                            // Crop overlay — ONLY when user actually drew a crop box
                            if st.tool == ActiveTool::Crop {
                                let crop = if st.crop_all_pages {
                                    st.shared_crop
                                } else {
                                    st.page_crops.get(&page_idx).copied()
                                };
                                if let Some(c) = crop {
                                    let x0 = c.x0 as f64 * z;
                                    let y0 = c.y0 as f64 * z;
                                    let cw = c.width() as f64 * z;
                                    let ch = c.height() as f64 * z;

                                    cr.set_source_rgba(0.0, 0.0, 0.0, 0.50);
                                    cr.rectangle(0.0, 0.0, pw, y0);
                                    cr.rectangle(0.0, y0 + ch, pw, (ph - (y0 + ch)).max(0.0));
                                    cr.rectangle(0.0, y0, x0, ch);
                                    cr.rectangle(x0 + cw, y0, (pw - (x0 + cw)).max(0.0), ch);
                                    let _ = cr.fill();

                                    cr.set_source_rgba(0.94, 0.27, 0.27, 1.0);
                                    cr.set_line_width(2.0);
                                    cr.rectangle(x0, y0, cw, ch);
                                    let _ = cr.stroke();

                                    // Corner resize handles so the crop box is clearly editable
                                    let hs = 10.0;
                                    for (hx, hy) in [
                                        (x0, y0),
                                        (x0 + cw, y0),
                                        (x0, y0 + ch),
                                        (x0 + cw, y0 + ch),
                                    ] {
                                        cr.set_source_rgb(1.0, 1.0, 1.0);
                                        cr.rectangle(hx - hs / 2.0, hy - hs / 2.0, hs, hs);
                                        let _ = cr.fill_preserve();
                                        cr.set_source_rgba(0.94, 0.27, 0.27, 1.0);
                                        cr.set_line_width(2.0);
                                        let _ = cr.stroke();
                                    }
                                }
                            }

                            // Live drag preview for new redaction / crop
                            if let Some(op) = st.drag_op {
                                match op {
                                    DragOp::DrawNew { page, start, curr } if page == page_idx => {
                                        let rx = start.0.min(curr.0);
                                        let ry = start.1.min(curr.1);
                                        let rw = (curr.0 - start.0).abs();
                                        let rh = (curr.1 - start.1).abs();
                                        let [cr_r, cr_g, cr_b] = st.active_color;
                                        cr.set_source_rgba(
                                            cr_r as f64,
                                            cr_g as f64,
                                            cr_b as f64,
                                            0.55,
                                        );
                                        cr.rectangle(rx, ry, rw, rh);
                                        let _ = cr.fill_preserve();
                                        cr.set_source_rgba(0.15, 0.39, 0.92, 0.95);
                                        cr.set_line_width(1.6);
                                        let _ = cr.stroke();
                                    }
                                    DragOp::Crop { page, start, curr } if page == page_idx => {
                                        let rx = start.0.min(curr.0);
                                        let ry = start.1.min(curr.1);
                                        let rw = (curr.0 - start.0).abs();
                                        let rh = (curr.1 - start.1).abs();
                                        cr.set_source_rgba(0.23, 0.51, 0.96, 0.16);
                                        cr.rectangle(rx, ry, rw, rh);
                                        let _ = cr.fill_preserve();
                                        cr.set_source_rgba(0.94, 0.27, 0.27, 1.0);
                                        cr.set_line_width(2.0);
                                        let _ = cr.stroke();
                                    }
                                    _ => {}
                                }
                            }
                            let _ = cr.restore();
                        }
                    });
                }

                // --- Pointer drag controller: select, move, resize, draw ---
                let drag = gtk4::GestureDrag::new();
                {
                    let state = state.clone();
                    let cp = color_picker.clone();
                    let del = redact_del_btn.clone();
                    let syncing = syncing_ui.clone();
                    let da_clone = da.clone();
                    drag.connect_drag_begin(move |_, x, y| {
                        let mut ui_sync = None;
                        {
                            let mut st = state.borrow_mut();
                            st.current_page = page_idx;
                            match st.tool {
                                ActiveTool::Redact => {
                                    let (pw, ph) = st.page_dims_pdf(page_idx);
                                    if let Some((idx, corner)) = st.hit_corner(page_idx, x, y) {
                                        let orig = st.redactions[idx].rect;
                                        st.drag_snap = Some(st.take_snapshot());
                                        st.drag_op = Some(DragOp::Resize {
                                            idx,
                                            page: page_idx,
                                            corner,
                                            orig,
                                            page_w: pw,
                                            page_h: ph,
                                        });
                                    } else if let Some(idx) = st.hit_rect(page_idx, x, y) {
                                        let orig = st.redactions[idx].rect;
                                        let col = st.redactions[idx].color;
                                        st.selected_redaction = Some(idx);
                                        st.active_color = col;
                                        let z = st.zoom.max(0.1) as f32;
                                        st.drag_snap = Some(st.take_snapshot());
                                        st.drag_op = Some(DragOp::Move {
                                            idx,
                                            page: page_idx,
                                            start_pdf: (x as f32 / z, y as f32 / z),
                                            orig,
                                            page_w: pw,
                                            page_h: ph,
                                        });
                                        ui_sync = Some((Some(col), true));
                                    } else {
                                        st.selected_redaction = None;
                                        st.drag_snap = None;
                                        st.drag_op = Some(DragOp::DrawNew {
                                            page: page_idx,
                                            start: (x, y),
                                            curr: (x, y),
                                        });
                                        ui_sync = Some((None, false));
                                    }
                                    st.queue_redraw_all();
                                }
                                ActiveTool::Crop => {
                                    let (pw, ph) = st.page_dims_pdf(page_idx);
                                    if let Some(corner) = st.hit_crop_corner(page_idx, x, y) {
                                        if let Some(orig) = st.active_crop_for_page(page_idx) {
                                            st.drag_op = Some(DragOp::CropResize {
                                                page: page_idx,
                                                corner,
                                                orig,
                                                page_w: pw,
                                                page_h: ph,
                                            });
                                        }
                                    } else if st.hit_crop_rect(page_idx, x, y) {
                                        if let Some(orig) = st.active_crop_for_page(page_idx) {
                                            st.drag_op = Some(DragOp::CropMove {
                                                page: page_idx,
                                                orig,
                                                page_w: pw,
                                                page_h: ph,
                                            });
                                        }
                                    } else {
                                        st.drag_op = Some(DragOp::Crop {
                                            page: page_idx,
                                            start: (x, y),
                                            curr: (x, y),
                                        });
                                    }
                                    da_clone.queue_draw();
                                }
                                _ => {}
                            }
                        }
                        if let Some((col, has_sel)) = ui_sync {
                            if let Some(c) = col {
                                syncing.set(true);
                                cp.set_rgba(&rgb_to_rgba(c));
                                syncing.set(false);
                            }
                            del.set_sensitive(has_sel);
                        }
                    });
                }
                {
                    let state = state.clone();
                    let da_clone = da.clone();
                    drag.connect_drag_update(move |_, dx, dy| {
                        let mut st = state.borrow_mut();
                        let z = st.zoom.max(0.1) as f32;
                        if let Some(op) = st.drag_op {
                            match op {
                                DragOp::DrawNew { page, start, .. } if page == page_idx => {
                                    st.drag_op = Some(DragOp::DrawNew {
                                        page,
                                        start,
                                        curr: (start.0 + dx, start.1 + dy),
                                    });
                                    da_clone.queue_draw();
                                }
                                DragOp::Crop { page, start, .. } if page == page_idx => {
                                    st.drag_op = Some(DragOp::Crop {
                                        page,
                                        start,
                                        curr: (start.0 + dx, start.1 + dy),
                                    });
                                    da_clone.queue_draw();
                                }
                                DragOp::CropMove {
                                    page,
                                    orig,
                                    page_w,
                                    page_h,
                                } if page == page_idx => {
                                    let n = orig.normalized();
                                    let w = n.width();
                                    let h = n.height();
                                    let nx = (n.x0 + dx as f32 / z).clamp(0.0, (page_w - w).max(0.0));
                                    let ny = (n.y0 + dy as f32 / z).clamp(0.0, (page_h - h).max(0.0));
                                    st.set_active_crop_for_page(
                                        page_idx,
                                        PdfRect {
                                            x0: nx,
                                            y0: ny,
                                            x1: nx + w,
                                            y1: ny + h,
                                        },
                                    );
                                    st.queue_redraw_all();
                                }
                                DragOp::CropResize {
                                    page,
                                    corner,
                                    orig,
                                    page_w,
                                    page_h,
                                } if page == page_idx => {
                                    let rect = resize_rect(
                                        orig,
                                        corner,
                                        dx as f32 / z,
                                        dy as f32 / z,
                                        page_w,
                                        page_h,
                                        12.0,
                                    );
                                    st.set_active_crop_for_page(page_idx, rect);
                                    st.queue_redraw_all();
                                }
                                DragOp::Move {
                                    idx,
                                    page,
                                    start_pdf,
                                    orig,
                                    page_w,
                                    page_h,
                                } if page == page_idx => {
                                    let _ = start_pdf;
                                    let w = orig.width();
                                    let h = orig.height();
                                    let n = orig.normalized();
                                    let nx = (n.x0 + dx as f32 / z).clamp(0.0, (page_w - w).max(0.0));
                                    let ny = (n.y0 + dy as f32 / z).clamp(0.0, (page_h - h).max(0.0));
                                    if let Some(r) = st.redactions.get_mut(idx) {
                                        r.rect = PdfRect {
                                            x0: nx,
                                            y0: ny,
                                            x1: nx + w,
                                            y1: ny + h,
                                        };
                                    }
                                    da_clone.queue_draw();
                                }
                                DragOp::Resize {
                                    idx,
                                    page,
                                    corner,
                                    orig,
                                    page_w,
                                    page_h,
                                } if page == page_idx => {
                                    let rect = resize_rect(
                                        orig,
                                        corner,
                                        dx as f32 / z,
                                        dy as f32 / z,
                                        page_w,
                                        page_h,
                                        4.0,
                                    );
                                    if let Some(r) = st.redactions.get_mut(idx) {
                                        r.rect = rect;
                                    }
                                    da_clone.queue_draw();
                                }
                                _ => {}
                            }
                        }
                    });
                }
                {
                    let state = state.clone();
                    let refresh = refresh_ui.clone();
                    drag.connect_drag_end(move |_, dx, dy| {
                        let mut changed = false;
                        {
                            let mut st = state.borrow_mut();
                            if let Some(op) = st.drag_op.take() {
                                match op {
                                    DragOp::DrawNew { page, start, .. } if page == page_idx => {
                                        let ex = start.0 + dx;
                                        let ey = start.1 + dy;
                                        if (ex - start.0).abs() >= 6.0 && (ey - start.1).abs() >= 6.0
                                        {
                                            st.record_undo();
                                            let (ox, oy) = st.applied_crop_origin(page_idx);
                                            let mut rect = st.to_pdf_rect(start.0, start.1, ex, ey);
                                            rect.x0 += ox;
                                            rect.x1 += ox;
                                            rect.y0 += oy;
                                            rect.y1 += oy;
                                            let col = st.active_color;
                                            let mut item = PendingRedaction::new(
                                                page_idx,
                                                rect,
                                                "REDACTED".to_string(),
                                                None,
                                            );
                                            item.color = col;
                                            st.redactions.push(item);
                                            st.selected_redaction = Some(st.redactions.len() - 1);
                                        }
                                        st.drag_snap = None;
                                        changed = true;
                                    }
                                    DragOp::Crop { page, start, .. } if page == page_idx => {
                                        let ex = start.0 + dx;
                                        let ey = start.1 + dy;
                                        if (ex - start.0).abs() >= 6.0 && (ey - start.1).abs() >= 6.0
                                        {
                                            let rect = st.to_pdf_rect(start.0, start.1, ex, ey);
                                            st.set_active_crop_for_page(page_idx, rect);
                                        }
                                        st.drag_snap = None;
                                        changed = true;
                                    }
                                    DragOp::Move { idx, orig, .. }
                                    | DragOp::Resize { idx, orig, .. } => {
                                        let moved = st
                                            .redactions
                                            .get(idx)
                                            .is_some_and(|r| r.rect != orig);
                                        if let Some(snap) = st.drag_snap.take() {
                                            if moved {
                                                st.push_undo_snapshot(snap);
                                            }
                                        }
                                        changed = true;
                                    }
                                    DragOp::CropMove { .. } | DragOp::CropResize { .. } => {
                                        st.drag_snap = None;
                                        changed = true;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        if changed {
                            refresh();
                        }
                    });
                }
                da.add_controller(drag);

                // --- Cursor feedback on hover ---
                let motion = gtk4::EventControllerMotion::new();
                {
                    let state = state.clone();
                    let da_clone = da.clone();
                    motion.connect_motion(move |_, x, y| {
                        let st = state.borrow();
                        let name = match st.tool {
                            ActiveTool::Crop => {
                                if let Some(corner) = st.hit_crop_corner(page_idx, x, y) {
                                    match corner {
                                        Corner::TopLeft | Corner::BottomRight => "nwse-resize",
                                        Corner::TopRight | Corner::BottomLeft => "nesw-resize",
                                    }
                                } else if st.hit_crop_rect(page_idx, x, y) {
                                    "move"
                                } else {
                                    "crosshair"
                                }
                            }
                            ActiveTool::Redact => {
                                if let Some((_, corner)) = st.hit_corner(page_idx, x, y) {
                                    match corner {
                                        Corner::TopLeft | Corner::BottomRight => "nwse-resize",
                                        Corner::TopRight | Corner::BottomLeft => "nesw-resize",
                                    }
                                } else if st.hit_rect(page_idx, x, y).is_some() {
                                    "move"
                                } else {
                                    "crosshair"
                                }
                            }
                            _ => "default",
                        };
                        da_clone.set_cursor_from_name(Some(name));
                    });
                }
                da.add_controller(motion);

                frame.append(&da);
                pages_box.append(&frame);
                widgets.push(da);
            }

            state.borrow_mut().page_widgets = widgets;
            refresh_ui();
        })
    };

    // --- Track active page number automatically while scrolling ---
    {
        let state = state.clone();
        let pages_box = pages_box.clone();
        let page_lbl = page_lbl.clone();
        let vadj = scroller.vadjustment();
        vadj.connect_value_changed(move |adj| {
            let (widgets, count, prev_cur) = {
                let st = state.borrow();
                (st.page_widgets.clone(), st.engine.page_count(), st.current_page)
            };
            if widgets.is_empty() || count == 0 {
                return;
            }
            let view_mid = adj.value() + adj.page_size() * 0.35;
            let mut best = prev_cur;
            for (i, da) in widgets.iter().enumerate() {
                if let Some(b) = da.compute_bounds(&pages_box) {
                    let top = b.y() as f64;
                    let bot = top + b.height() as f64;
                    if view_mid >= top && view_mid <= bot {
                        best = i;
                        break;
                    }
                    if top > view_mid {
                        best = i.saturating_sub(1);
                        break;
                    }
                    best = i;
                }
            }
            if best != prev_cur {
                state.borrow_mut().current_page = best;
                page_lbl.set_label(&format!("{} / {count}", best + 1));
            }
        });
    }

    // --- Ctrl + Mouse Wheel zoom ---
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        let scroll_ctrl = gtk4::EventControllerScroll::builder()
            .flags(gtk4::EventControllerScrollFlags::VERTICAL)
            .propagation_phase(gtk4::PropagationPhase::Capture)
            .build();
        scroll_ctrl.connect_scroll(move |ctrl, _dx, dy| {
            if ctrl
                .current_event_state()
                .contains(gdk::ModifierType::CONTROL_MASK)
            {
                let mut st = state.borrow_mut();
                if st.engine.is_loaded() {
                    let factor = if dy < 0.0 { 1.12 } else { 1.0 / 1.12 };
                    let next = (st.zoom * factor).clamp(0.4, 3.5);
                    if (next - st.zoom).abs() > 0.005 {
                        st.zoom = next;
                        drop(st);
                        refresh();
                    }
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        scroller.add_controller(scroll_ctrl);
    }

    // --- Redact color swatches & custom color picker ---
    for (i, btn) in swatch_buttons.iter().enumerate() {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        let rgb = SWATCH_COLORS[i].1;
        btn.connect_clicked(move |_| {
            let mut st = state.borrow_mut();
            st.active_color = rgb;
            if let Some(idx) = st.selected_redaction {
                if st.redactions.get(idx).is_some_and(|r| r.color != rgb) {
                    st.record_undo();
                    if let Some(r) = st.redactions.get_mut(idx) {
                        r.color = rgb;
                    }
                }
            }
            drop(st);
            refresh();
        });
    }
    {
        let state = state.clone();
        let syncing = syncing_ui.clone();
        let refresh = refresh_ui.clone();
        color_picker.connect_rgba_notify(move |btn| {
            if syncing.get() {
                return;
            }
            let c = btn.rgba();
            let rgb = [c.red(), c.green(), c.blue()];
            let mut st = state.borrow_mut();
            st.active_color = rgb;
            if let Some(idx) = st.selected_redaction {
                if st.redactions.get(idx).is_some_and(|r| r.color != rgb) {
                    st.record_undo();
                    if let Some(r) = st.redactions.get_mut(idx) {
                        r.color = rgb;
                    }
                }
            }
            drop(st);
            refresh();
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        redact_del_btn.connect_clicked(move |_| {
            let mut st = state.borrow_mut();
            if let Some(idx) = st.selected_redaction.take() {
                if idx < st.redactions.len() {
                    st.record_undo();
                    st.redactions.remove(idx);
                }
            }
            drop(st);
            refresh();
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        redact_clear_btn.connect_clicked(move |_| {
            let mut st = state.borrow_mut();
            if !st.redactions.is_empty() {
                st.record_undo();
                st.redactions.clear();
                st.selected_redaction = None;
            }
            drop(st);
            refresh();
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        redact_done_btn.connect_clicked(move |_| {
            let mut st = state.borrow_mut();
            st.selected_redaction = None;
            st.tool = ActiveTool::View;
            drop(st);
            refresh();
        });
    }

    // --- Search & PII Popover Menu ---
    let pii_popover = gtk4::Popover::new();
    let pii_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(8)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(10)
        .margin_end(10)
        .width_request(260)
        .build();

    let search_entry = gtk4::SearchEntry::builder()
        .placeholder_text("Find text…")
        .hexpand(true)
        .build();
    let search_row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .build();
    let search_find_btn = gtk4::Button::builder()
        .label("Find")
        .css_classes(["suggested-action"])
        .build();
    search_row.append(&search_entry);
    search_row.append(&search_find_btn);

    let match_nav_row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .build();
    let search_prev_btn = gtk4::Button::builder()
        .icon_name("redak-go-up-symbolic")
        .tooltip_text("Previous match")
        .sensitive(false)
        .build();
    let search_next_btn = gtk4::Button::builder()
        .icon_name("redak-go-down-symbolic")
        .tooltip_text("Next match")
        .sensitive(false)
        .build();
    let search_status_lbl = gtk4::Label::builder()
        .label("")
        .hexpand(true)
        .halign(gtk4::Align::Start)
        .css_classes(["dim-label", "caption"])
        .build();
    let search_clear_btn = gtk4::Button::builder()
        .label("Clear")
        .sensitive(false)
        .build();
    match_nav_row.append(&search_prev_btn);
    match_nav_row.append(&search_next_btn);
    match_nav_row.append(&search_status_lbl);
    match_nav_row.append(&search_clear_btn);

    let search_redact_btn = gtk4::Button::builder()
        .label("Redact Matches")
        .sensitive(false)
        .build();

    let search_hit_idx: Rc<Cell<usize>> = Rc::new(Cell::new(0));
    let run_manual_search: Rc<dyn Fn()> = {
        let state = state.clone();
        let search_entry = search_entry.clone();
        let status_lbl = search_status_lbl.clone();
        let prev_b = search_prev_btn.clone();
        let next_b = search_next_btn.clone();
        let clear_b = search_clear_btn.clone();
        let redact_b = search_redact_btn.clone();
        let hit_idx = search_hit_idx.clone();
        let refresh = refresh_ui.clone();
        let scroll = scroll_to_page.clone();
        Rc::new(move || {
            let query = search_entry.text().to_string();
            if query.trim().is_empty() {
                state.borrow_mut().search_hits.clear();
                hit_idx.set(0);
                status_lbl.set_label("");
                prev_b.set_sensitive(false);
                next_b.set_sensitive(false);
                clear_b.set_sensitive(false);
                redact_b.set_sensitive(false);
                refresh();
                return;
            }
            let result = state.borrow().engine.search_custom(&query, false, false);
            match result {
                Ok(hits) => {
                    let n = hits.len();
                    let first_page = hits.first().map(|h| h.page_index);
                    state.borrow_mut().search_hits = hits;
                    hit_idx.set(0);
                    if n == 0 {
                        status_lbl.set_label("No matches");
                    } else {
                        status_lbl.set_label(&format!("1 / {n}"));
                    }
                    prev_b.set_sensitive(n > 1);
                    next_b.set_sensitive(n > 1);
                    clear_b.set_sensitive(n > 0);
                    redact_b.set_sensitive(n > 0);
                    refresh();
                    if let Some(p) = first_page {
                        scroll(p);
                    }
                }
                Err(e) => {
                    status_lbl.set_label(&e.to_string());
                }
            }
        })
    };

    {
        let f = run_manual_search.clone();
        search_find_btn.connect_clicked(move |_| f());
    }
    {
        let f = run_manual_search.clone();
        search_entry.connect_activate(move |_| f());
    }
    for (btn, step) in [(&search_prev_btn, -1isize), (&search_next_btn, 1isize)] {
        let state = state.clone();
        let hit_idx = search_hit_idx.clone();
        let status_lbl = search_status_lbl.clone();
        let scroll = scroll_to_page.clone();
        btn.connect_clicked(move |_| {
            let (n, target_page, new_idx) = {
                let st = state.borrow();
                let n = st.search_hits.len();
                if n == 0 {
                    return;
                }
                let cur = hit_idx.get() as isize;
                let next = (cur + step).rem_euclid(n as isize) as usize;
                (n, st.search_hits[next].page_index, next)
            };
            hit_idx.set(new_idx);
            status_lbl.set_label(&format!("{} / {n}", new_idx + 1));
            scroll(target_page);
        });
    }
    {
        let state = state.clone();
        let search_entry = search_entry.clone();
        let status_lbl = search_status_lbl.clone();
        let prev_b = search_prev_btn.clone();
        let next_b = search_next_btn.clone();
        let clear_b = search_clear_btn.clone();
        let redact_b = search_redact_btn.clone();
        let hit_idx = search_hit_idx.clone();
        let refresh = refresh_ui.clone();
        search_clear_btn.connect_clicked(move |_| {
            search_entry.set_text("");
            state.borrow_mut().search_hits.clear();
            hit_idx.set(0);
            status_lbl.set_label("");
            prev_b.set_sensitive(false);
            next_b.set_sensitive(false);
            clear_b.set_sensitive(false);
            redact_b.set_sensitive(false);
            refresh();
        });
    }
    {
        let state = state.clone();
        let status_lbl = search_status_lbl.clone();
        let prev_b = search_prev_btn.clone();
        let next_b = search_next_btn.clone();
        let clear_b = search_clear_btn.clone();
        let redact_b = search_redact_btn.clone();
        let pop = pii_popover.clone();
        let refresh = refresh_ui.clone();
        let toasts = toast_overlay.clone();
        let active_toast = active_toast.clone();
        search_redact_btn.connect_clicked(move |_| {
            let n = {
                let mut st = state.borrow_mut();
                let hits = std::mem::take(&mut st.search_hits);
                let n = hits.len();
                if n > 0 {
                    st.record_undo();
                    let col = st.active_color;
                    for h in hits {
                        let mut item =
                            PendingRedaction::new(h.page_index, h.rect, h.label, Some(h.text));
                        item.color = col;
                        st.redactions.push(item);
                    }
                    st.tool = ActiveTool::Redact;
                }
                n
            };
            status_lbl.set_label("");
            prev_b.set_sensitive(false);
            next_b.set_sensitive(false);
            clear_b.set_sensitive(false);
            redact_b.set_sensitive(false);
            pop.popdown();
            refresh();
            if n > 0 {
                if let Some(prev) = active_toast.borrow_mut().take() {
                    prev.dismiss();
                }
                let toast = adw::Toast::builder()
                    .title(format!("Marked {n}"))
                    .timeout(2)
                    .build();
                toasts.add_toast(toast.clone());
                *active_toast.borrow_mut() = Some(toast);
            }
        });
    }

    pii_box.append(&search_row);
    pii_box.append(&match_nav_row);
    pii_box.append(&search_redact_btn);
    pii_box.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

    for preset in all_presets()
        .into_iter()
        .filter(|p| p.id != "ssn" && p.id != "iban")
    {
        let btn = gtk4::Button::with_label(preset.name);
        let state = state.clone();
        let refresh = refresh_ui.clone();
        let toasts = toast_overlay.clone();
        let active_toast = active_toast.clone();
        let pop = pii_popover.clone();
        let pid = preset.id;
        btn.connect_clicked(move |_| {
            let msg = {
                let mut st = state.borrow_mut();
                let col = st.active_color;
                match st.engine.search_preset(pid) {
                    Ok(hits) => {
                        let n = hits.len();
                        if n > 0 {
                            st.record_undo();
                        }
                        for h in hits {
                            let mut item = PendingRedaction::new(
                                h.page_index,
                                h.rect,
                                h.label,
                                Some(h.text),
                            );
                            item.color = col;
                            st.redactions.push(item);
                        }
                        if n > 0 {
                            st.tool = ActiveTool::Redact;
                        }
                        format!("Marked {n}")
                    }
                    Err(e) => e.to_string(),
                }
            };
            pop.popdown();
            refresh();
            if let Some(prev) = active_toast.borrow_mut().take() {
                prev.dismiss();
            }
            let toast = adw::Toast::builder().title(msg).timeout(2).build();
            toasts.add_toast(toast.clone());
            *active_toast.borrow_mut() = Some(toast);
        });
        pii_box.append(&btn);
    }
    pii_popover.set_child(Some(&pii_box));
    pii_btn.set_popover(Some(&pii_popover));

    // --- Open PDF helper (shared by file dialog and drag & drop) ---
    let open_path_action: Rc<dyn Fn(PathBuf)> = {
        let window = window.clone();
        let state = state.clone();
        let rebuild = rebuild_pages.clone();
        let toasts = toast_overlay.clone();
        let active_toast = active_toast.clone();
        Rc::new(move |path: PathBuf| {
            let open_res = state.borrow_mut().engine.open_file(&path, None);
            match open_res {
                Ok(_) => {
                    state.borrow_mut().reset_doc_state();
                    rebuild();
                }
                Err(RedakError::PasswordRequired) => {
                    show_password_dialog(
                        &window,
                        path,
                        state.clone(),
                        rebuild.clone(),
                        toasts.clone(),
                    );
                }
                Err(e) => {
                    if let Some(prev) = active_toast.borrow_mut().take() {
                        prev.dismiss();
                    }
                    let toast = adw::Toast::builder()
                        .title(e.to_string())
                        .timeout(3)
                        .build();
                    toasts.add_toast(toast.clone());
                    *active_toast.borrow_mut() = Some(toast);
                }
            }
        })
    };

    let open_file_action: Rc<dyn Fn()> = {
        let window = window.clone();
        let open_path = open_path_action.clone();
        Rc::new(move || {
            let dialog = gtk4::FileDialog::builder().title("Open PDF").build();
            let filter = gtk4::FileFilter::new();
            filter.add_mime_type("application/pdf");
            filter.add_pattern("*.pdf");
            let filters = gtk4::gio::ListStore::new::<gtk4::FileFilter>();
            filters.append(&filter);
            dialog.set_filters(Some(&filters));

            let open_path = open_path.clone();
            dialog.open(Some(&window), gtk4::gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res {
                    if let Some(path) = file.path() {
                        open_path(path);
                    }
                }
            });
        })
    };

    // --- Drag & drop PDF onto home page ---
    {
        let drop_target =
            gtk4::DropTarget::new(gtk4::gio::File::static_type(), gdk::DragAction::COPY);
        let box_enter = home_box.clone();
        drop_target.connect_enter(move |_, _, _| {
            box_enter.add_css_class("drop-active");
            gdk::DragAction::COPY
        });
        let box_leave = home_box.clone();
        drop_target.connect_leave(move |_| {
            box_leave.remove_css_class("drop-active");
        });
        let box_drop = home_box.clone();
        let open_path = open_path_action.clone();
        let toasts = toast_overlay.clone();
        let active_toast = active_toast.clone();
        drop_target.connect_drop(move |_, value, _, _| {
            box_drop.remove_css_class("drop-active");
            let Ok(file) = value.get::<gtk4::gio::File>() else {
                return false;
            };
            let Some(path) = file.path() else {
                return false;
            };
            let is_pdf = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
            if !is_pdf {
                if let Some(prev) = active_toast.borrow_mut().take() {
                    prev.dismiss();
                }
                let toast = adw::Toast::builder()
                    .title("Only PDF files are supported")
                    .timeout(2)
                    .build();
                toasts.add_toast(toast.clone());
                *active_toast.borrow_mut() = Some(toast);
                return false;
            }
            open_path(path);
            true
        });
        home_box.add_controller(drop_target);
    }

    // Wire header buttons
    {
        let f = open_file_action.clone();
        open_btn.connect_clicked(move |_| f());
    }
    {
        let f = open_file_action.clone();
        home_open_btn.connect_clicked(move |_| f());
    }
    {
        let state = state.clone();
        let pages_box = pages_box.clone();
        let refresh = refresh_ui.clone();
        close_btn.connect_clicked(move |_| {
            while let Some(child) = pages_box.first_child() {
                pages_box.remove(&child);
            }
            let mut st = state.borrow_mut();
            st.engine.close();
            st.reset_doc_state();
            drop(st);
            refresh();
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        let syncing = syncing_ui.clone();
        redact_btn.connect_toggled(move |b| {
            if syncing.get() {
                return;
            }
            let mut st = state.borrow_mut();
            if b.is_active() {
                st.tool = ActiveTool::Redact;
            } else if st.tool == ActiveTool::Redact {
                st.tool = ActiveTool::View;
                st.selected_redaction = None;
            }
            drop(st);
            refresh();
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        let syncing = syncing_ui.clone();
        let crop_page_tog = crop_page_tog.clone();
        crop_btn.connect_toggled(move |b| {
            if syncing.get() {
                return;
            }
            let mut st = state.borrow_mut();
            if b.is_active() {
                st.tool = ActiveTool::Crop;
                // Pre-load only pages that already have an applied crop; uncropped pages stay blank!
                st.page_crops = st.engine.pending_view_crops_snapshot();
                st.shared_crop = None;
                st.crop_all_pages = false;
                st.selected_redaction = None;
                drop(st);
                syncing.set(true);
                crop_page_tog.set_active(true);
                syncing.set(false);
            } else if st.tool == ActiveTool::Crop {
                st.tool = ActiveTool::View;
                drop(st);
            } else {
                drop(st);
            }
            refresh();
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        let syncing = syncing_ui.clone();
        let rot_page_tog = rot_page_tog.clone();
        rotate_btn.connect_toggled(move |b| {
            if syncing.get() {
                return;
            }
            let mut st = state.borrow_mut();
            if b.is_active() {
                st.tool = ActiveTool::Rotate;
                st.rotate_all_pages = false;
                st.rotate_steps.clear();
                st.selected_redaction = None;
                drop(st);
                syncing.set(true);
                rot_page_tog.set_active(true);
                syncing.set(false);
            } else if st.tool == ActiveTool::Rotate {
                st.tool = ActiveTool::View;
                drop(st);
            } else {
                drop(st);
            }
            refresh();
        });
    }

    // Crop bar actions
    {
        let state = state.clone();
        let syncing = syncing_ui.clone();
        crop_all_tog.connect_toggled(move |b| {
            if syncing.get() {
                return;
            }
            let mut st = state.borrow_mut();
            st.crop_all_pages = b.is_active();
            if b.is_active() && st.shared_crop.is_none() {
                let cur = st.current_page;
                st.shared_crop = st
                    .page_crops
                    .get(&cur)
                    .copied()
                    .or_else(|| st.page_crops.values().next().copied());
            }
            st.queue_redraw_all();
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        crop_reset_btn.connect_clicked(move |_| {
            let mut st = state.borrow_mut();
            let count = st.engine.page_count();
            let cur = st.current_page;
            if st.crop_all_pages {
                if !st.engine.pending_crops_snapshot().is_empty() {
                    st.record_undo();
                }
                let all: Vec<usize> = (0..count).collect();
                st.engine.reset_crops(&all);
                st.shared_crop = None;
                st.page_crops.clear();
            } else {
                if st.engine.pending_crop(cur).is_some() {
                    st.record_undo();
                }
                st.engine.reset_crops(&[cur]);
                st.page_crops.remove(&cur);
            }
            st.tool = ActiveTool::View;
            drop(st);
            refresh();
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        crop_cancel_btn.connect_clicked(move |_| {
            let mut st = state.borrow_mut();
            st.page_crops.clear();
            st.shared_crop = None;
            st.tool = ActiveTool::View;
            drop(st);
            refresh();
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        let toasts = toast_overlay.clone();
        crop_apply_btn.connect_clicked(move |_| {
            let msg = {
                let mut st = state.borrow_mut();
                let count = st.engine.page_count();
                if st.crop_all_pages {
                    if let Some(rect) = st.shared_crop {
                        st.record_undo();
                        for p in 0..count {
                            st.engine.set_page_crop(p, rect);
                        }
                        st.tool = ActiveTool::View;
                        st.page_crops.clear();
                        st.shared_crop = None;
                        Some(format!("Cropped {count}"))
                    } else {
                        Some("Draw crop area".to_string())
                    }
                } else if !st.page_crops.is_empty() {
                    st.record_undo();
                    let entries: Vec<_> = st.page_crops.drain().collect();
                    let n = entries.len();
                    for (p, r) in entries {
                        st.engine.set_page_crop(p, r);
                    }
                    st.tool = ActiveTool::View;
                    Some(format!("Cropped {n}"))
                } else {
                    Some("Draw crop area".to_string())
                }
            };
            refresh();
            if let Some(m) = msg {
                toasts.add_toast(adw::Toast::new(&m));
            }
        });
    }

    // Rotate bar actions
    {
        let state = state.clone();
        let syncing = syncing_ui.clone();
        rot_all_tog.connect_toggled(move |b| {
            if syncing.get() {
                return;
            }
            state.borrow_mut().rotate_all_pages = b.is_active();
        });
    }
    for (btn, deg) in [(&rot_left_btn, -90), (&rot_right_btn, 90), (&rot_180_btn, 180)] {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        btn.connect_clicked(move |_| {
            let mut st = state.borrow_mut();
            st.record_undo();
            let count = st.engine.page_count();
            let targets = if st.rotate_all_pages {
                (0..count).collect::<Vec<_>>()
            } else {
                vec![st.current_page]
            };
            // Keep any applied crop aligned with the rotated page geometry
            let old_dims: Vec<(usize, f32, f32, Option<PdfRect>)> = targets
                .iter()
                .map(|&p| {
                    let (w, h) = st.page_dims_pdf(p);
                    let c = st.engine.pending_crop(p);
                    (p, w, h, c)
                })
                .collect();
            st.engine.set_page_rotation(&targets, deg);
            for (p, w, h, crop) in old_dims {
                if let Some(c) = crop {
                    st.engine.set_page_crop(p, rotate_rect_cw90(c, w, h, deg));
                }
            }
            st.rotate_steps.push((targets, deg));
            st.page_cache.clear();
            drop(st);
            refresh();
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        rot_reset_btn.connect_clicked(move |_| {
            let mut st = state.borrow_mut();
            let steps = std::mem::take(&mut st.rotate_steps);
            for (pages, deg) in steps.into_iter().rev() {
                let old_dims: Vec<(usize, f32, f32, Option<PdfRect>)> = pages
                    .iter()
                    .map(|&p| {
                        let (w, h) = st.page_dims_pdf(p);
                        let c = st.engine.pending_crop(p);
                        (p, w, h, c)
                    })
                    .collect();
                st.engine.set_page_rotation(&pages, -deg);
                for (p, w, h, crop) in old_dims {
                    if let Some(c) = crop {
                        st.engine.set_page_crop(p, rotate_rect_cw90(c, w, h, -deg));
                    }
                }
            }
            st.page_cache.clear();
            drop(st);
            refresh();
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        rot_cancel_btn.connect_clicked(move |_| {
            let mut st = state.borrow_mut();
            let steps = std::mem::take(&mut st.rotate_steps);
            for (pages, deg) in steps.into_iter().rev() {
                let old_dims: Vec<(usize, f32, f32, Option<PdfRect>)> = pages
                    .iter()
                    .map(|&p| {
                        let (w, h) = st.page_dims_pdf(p);
                        let c = st.engine.pending_crop(p);
                        (p, w, h, c)
                    })
                    .collect();
                st.engine.set_page_rotation(&pages, -deg);
                for (p, w, h, crop) in old_dims {
                    if let Some(c) = crop {
                        st.engine.set_page_crop(p, rotate_rect_cw90(c, w, h, -deg));
                    }
                }
            }
            st.tool = ActiveTool::View;
            st.page_cache.clear();
            drop(st);
            refresh();
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        rot_apply_btn.connect_clicked(move |_| {
            let mut st = state.borrow_mut();
            st.rotate_steps.clear();
            st.tool = ActiveTool::View;
            drop(st);
            refresh();
        });
    }

    // Navigation & zoom buttons
    // Inline editable page number: displays "X / Y", edits only "X"
    {
        let state = state.clone();
        let page_stack = page_stack.clone();
        let page_entry = page_entry.clone();
        page_btn.connect_clicked(move |_| {
            let cur = state.borrow().current_page + 1;
            page_entry.set_text(&cur.to_string());
            page_stack.set_visible_child_name("edit");
            page_entry.grab_focus();
            page_entry.select_region(0, -1);
        });
    }
    let commit_page_edit: Rc<dyn Fn()> = {
        let state = state.clone();
        let page_stack = page_stack.clone();
        let page_entry = page_entry.clone();
        let page_lbl = page_lbl.clone();
        let scroll = scroll_to_page.clone();
        Rc::new(move || {
            let raw = page_entry.text().to_string();
            let trimmed = raw.trim();
            let mut jump = None;
            if let Ok(num) = trimmed.parse::<usize>() {
                let mut st = state.borrow_mut();
                let count = st.engine.page_count().max(1);
                let target = num.clamp(1, count) - 1;
                st.current_page = target;
                jump = Some((target, count));
            }
            page_stack.set_visible_child_name("view");
            if let Some((target, count)) = jump {
                page_lbl.set_label(&format!("{} / {count}", target + 1));
                scroll(target);
            }
        })
    };
    {
        let f = commit_page_edit.clone();
        page_entry.connect_activate(move |_| f());
    }
    {
        let page_stack = page_stack.clone();
        let focus = gtk4::EventControllerFocus::new();
        focus.connect_leave(move |_| {
            page_stack.set_visible_child_name("view");
        });
        page_entry.add_controller(focus);
    }
    {
        let page_stack = page_stack.clone();
        let ekeys = gtk4::EventControllerKey::new();
        ekeys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                page_stack.set_visible_child_name("view");
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        page_entry.add_controller(ekeys);
    }

    // Inline editable zoom %
    {
        let state = state.clone();
        let zoom_stack = zoom_stack.clone();
        let zoom_entry = zoom_entry.clone();
        zoom_btn.connect_clicked(move |_| {
            let pct = (state.borrow().zoom * 100.0).round() as i32;
            zoom_entry.set_text(&pct.to_string());
            zoom_stack.set_visible_child_name("edit");
            zoom_entry.grab_focus();
            zoom_entry.select_region(0, -1);
        });
    }
    let commit_zoom_edit: Rc<dyn Fn()> = {
        let state = state.clone();
        let zoom_stack = zoom_stack.clone();
        let zoom_entry = zoom_entry.clone();
        let refresh = refresh_ui.clone();
        Rc::new(move || {
            let raw = zoom_entry.text().to_string();
            let cleaned = raw.trim().trim_end_matches('%').trim();
            let mut changed = false;
            if let Ok(pct) = cleaned.parse::<f32>() {
                let next = (pct / 100.0).clamp(0.4, 3.5);
                let mut st = state.borrow_mut();
                if (next - st.zoom).abs() > 0.001 {
                    st.zoom = next;
                    changed = true;
                }
            }
            zoom_stack.set_visible_child_name("view");
            if changed {
                refresh();
            }
        })
    };
    {
        let f = commit_zoom_edit.clone();
        zoom_entry.connect_activate(move |_| f());
    }
    {
        let zoom_stack = zoom_stack.clone();
        let focus = gtk4::EventControllerFocus::new();
        focus.connect_leave(move |_| {
            zoom_stack.set_visible_child_name("view");
        });
        zoom_entry.add_controller(focus);
    }
    {
        let zoom_stack = zoom_stack.clone();
        let ekeys = gtk4::EventControllerKey::new();
        ekeys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                zoom_stack.set_visible_child_name("view");
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        zoom_entry.add_controller(ekeys);
    }

    {
        let state = state.clone();
        let scroll = scroll_to_page.clone();
        let page_lbl = page_lbl.clone();
        prev_btn.connect_clicked(move |_| {
            let (target, count) = {
                let mut st = state.borrow_mut();
                let count = st.engine.page_count().max(1);
                if st.current_page > 0 {
                    st.current_page -= 1;
                }
                (st.current_page, count)
            };
            page_lbl.set_label(&format!("{} / {count}", target + 1));
            scroll(target);
        });
    }
    {
        let state = state.clone();
        let scroll = scroll_to_page.clone();
        let page_lbl = page_lbl.clone();
        next_btn.connect_clicked(move |_| {
            let (target, count) = {
                let mut st = state.borrow_mut();
                let count = st.engine.page_count().max(1);
                if st.current_page + 1 < count {
                    st.current_page += 1;
                }
                (st.current_page, count)
            };
            page_lbl.set_label(&format!("{} / {count}", target + 1));
            scroll(target);
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        zoom_out_btn.connect_clicked(move |_| {
            let mut st = state.borrow_mut();
            st.zoom = (st.zoom / 1.15).max(0.4);
            drop(st);
            refresh();
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        zoom_in_btn.connect_clicked(move |_| {
            let mut st = state.borrow_mut();
            st.zoom = (st.zoom * 1.15).min(3.5);
            drop(st);
            refresh();
        });
    }

    // Theme toggle (updates desk backdrop + home hero theme; PDF pages always stay bright white!)
    {
        let mgr = style_mgr.clone();
        let scroller = scroller.clone();
        let home_box = home_box.clone();
        let hero_area = hero_area.clone();
        let btn = theme_btn.clone();
        theme_btn.connect_clicked(move |_| {
            if mgr.is_dark() {
                mgr.set_color_scheme(adw::ColorScheme::PreferLight);
                scroller.remove_css_class("pdf-desk-dark");
                scroller.add_css_class("pdf-desk");
                home_box.remove_css_class("home-canvas-dark");
                btn.set_icon_name("redak-weather-clear-night-symbolic");
            } else {
                mgr.set_color_scheme(adw::ColorScheme::PreferDark);
                scroller.remove_css_class("pdf-desk");
                scroller.add_css_class("pdf-desk-dark");
                home_box.add_css_class("home-canvas-dark");
                btn.set_icon_name("redak-weather-clear-symbolic");
            }
            hero_area.queue_draw();
        });
    }

    // Safe Apply & Export (cancel leaves draft untouched & skips Leak Audit!)
    let export_action: Rc<dyn Fn()> = {
        let window = window.clone();
        let state = state.clone();
        let toasts = toast_overlay.clone();
        Rc::new(move || {
            let default_name = {
                let st = state.borrow();
                let stem = st.engine.file_name().trim_end_matches(".pdf");
                format!("{stem}.redacted.pdf")
            };
            let dialog = gtk4::FileDialog::builder()
                .title("Save redacted PDF")
                .initial_name(&default_name)
                .build();
            let filter = gtk4::FileFilter::new();
            filter.add_mime_type("application/pdf");
            filter.add_pattern("*.pdf");
            let filters = gtk4::gio::ListStore::new::<gtk4::FileFilter>();
            filters.append(&filter);
            dialog.set_filters(Some(&filters));

            let state = state.clone();
            let toasts = toasts.clone();
            let win = window.clone();
            dialog.save(Some(&window), gtk4::gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res {
                    if let Some(path) = file.path() {
                        let out = {
                            let st = state.borrow();
                            st.engine.export_and_audit(
                                &st.redactions,
                                &ExportOptions::default(),
                                &path,
                            )
                        };
                        match out {
                            Ok(report) => {
                                let heading = if report.passed() {
                                    "Leak Audit Passed"
                                } else {
                                    "Potential Leak Detected"
                                };
                                let body = format!(
                                    "{}\nLeaks: {} / {}\nMetadata keys: {}\nXMP: {}\nAnnotations: {}\nPassword: {}",
                                    report.output_file_name,
                                    report.leaks_found.len(),
                                    report.total_strings_checked,
                                    report.remaining_metadata.len(),
                                    if report.remaining_xmp { "Present" } else { "Stripped" },
                                    report.remaining_annotations,
                                    if report.encrypted { "AES-256" } else { "None" }
                                );
                                let alert = adw::AlertDialog::new(Some(heading), Some(&body));
                                alert.add_response("ok", "Done");
                                alert.present(Some(&win));
                            }
                            Err(e) => toasts.add_toast(adw::Toast::new(&e.to_string())),
                        }
                    }
                }
            });
        })
    };

    // Wire Set / Remove PDF Password dialog
    {
        let window = window.clone();
        let state = state.clone();
        let refresh = refresh_ui.clone();
        let toasts = toast_overlay.clone();
        let active_toast = active_toast.clone();
        let export_action = export_action.clone();
        lock_btn.connect_clicked(move |_| {
            show_set_password_dialog(
                &window,
                state.clone(),
                refresh.clone(),
                export_action.clone(),
                toasts.clone(),
                active_toast.clone(),
            );
        });
    }

    {
        let f = export_action.clone();
        export_btn.connect_clicked(move |_| f());
    }

    // Wire Delete Page button in bottom bar (undoable, keeps at least 1 page)
    {
        let state = state.clone();
        let rebuild = rebuild_pages.clone();
        let scroll = scroll_to_page.clone();
        let page_lbl = page_lbl.clone();
        let toasts = toast_overlay.clone();
        let active_toast = active_toast.clone();
        del_page_btn.connect_clicked(move |_| {
            let deleted = {
                let mut st = state.borrow_mut();
                if st.engine.page_count() <= 1 {
                    None
                } else {
                    let cur = st.current_page;
                    let orig_num = st.engine.orig_page_number(cur).unwrap_or(cur + 1);
                    st.record_undo();
                    if st.engine.delete_page(cur) {
                        st.redactions.retain_mut(|r| {
                            if r.page_index == cur {
                                false
                            } else {
                                if r.page_index > cur {
                                    r.page_index -= 1;
                                }
                                true
                            }
                        });
                        st.search_hits.clear();
                        st.selected_redaction = None;
                        st.page_crops = st.engine.pending_view_crops_snapshot();
                        st.shared_crop = None;
                        let new_count = st.engine.page_count();
                        st.current_page = cur.min(new_count.saturating_sub(1));
                        Some((orig_num, st.current_page))
                    } else {
                        st.undo_stack.pop();
                        None
                    }
                }
            };
            if let Some((removed_num, target_idx)) = deleted {
                let new_count = state.borrow().engine.page_count().max(1);
                rebuild();
                state.borrow_mut().current_page = target_idx;
                page_lbl.set_label(&format!("{} / {new_count}", target_idx + 1));
                let scroll_later = scroll.clone();
                let state_later = state.clone();
                let page_lbl_later = page_lbl.clone();
                glib::idle_add_local_once(move || {
                    scroll_later(target_idx);
                    state_later.borrow_mut().current_page = target_idx;
                    page_lbl_later.set_label(&format!("{} / {new_count}", target_idx + 1));
                });
                let scroll_later2 = scroll.clone();
                let state_later2 = state.clone();
                let page_lbl_later2 = page_lbl.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(60), move || {
                    scroll_later2(target_idx);
                    state_later2.borrow_mut().current_page = target_idx;
                    page_lbl_later2.set_label(&format!("{} / {new_count}", target_idx + 1));
                });
                if let Some(prev) = active_toast.borrow_mut().take() {
                    prev.dismiss();
                }
                let toast = adw::Toast::builder()
                    .title(format!("Deleted page {removed_num}"))
                    .timeout(2)
                    .build();
                toasts.add_toast(toast.clone());
                *active_toast.borrow_mut() = Some(toast);
            }
        });
    }

    // Wire Undo & Redo header buttons
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        let rebuild = rebuild_pages.clone();
        undo_btn.connect_clicked(move |_| {
            let outcome = state.borrow_mut().undo();
            match outcome {
                RestoreOutcome::Rebuild => rebuild(),
                RestoreOutcome::Refresh => refresh(),
                RestoreOutcome::None => {}
            }
        });
    }
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        let rebuild = rebuild_pages.clone();
        redo_btn.connect_clicked(move |_| {
            let outcome = state.borrow_mut().redo();
            match outcome {
                RestoreOutcome::Rebuild => rebuild(),
                RestoreOutcome::Refresh => refresh(),
                RestoreOutcome::None => {}
            }
        });
    }

    // Keyboard shortcuts: Ctrl+Z Undo, Ctrl+Shift+Z / Ctrl+Y Redo, Esc cancel, Delete remove
    let keys = gtk4::EventControllerKey::new();
    {
        let state = state.clone();
        let refresh = refresh_ui.clone();
        let rebuild = rebuild_pages.clone();
        let win_weak = window.downgrade();
        keys.connect_key_pressed(move |_, key, _, mods| {
            // Never intercept typing/editing shortcuts when focus is inside a text input
            let in_text_input = win_weak
                .upgrade()
                .and_then(|w| gtk4::prelude::GtkWindowExt::focus(&w))
                .is_some_and(|f| {
                    f.is::<gtk4::Text>()
                        || f.is::<gtk4::Entry>()
                        || f.is::<gtk4::SearchEntry>()
                        || f.is::<gtk4::PasswordEntry>()
                });
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
            if in_text_input && (key == gdk::Key::Delete || key == gdk::Key::BackSpace || ctrl) {
                return glib::Propagation::Proceed;
            }
            if ctrl && (key == gdk::Key::z || key == gdk::Key::Z) {
                let outcome = if shift {
                    state.borrow_mut().redo()
                } else {
                    state.borrow_mut().undo()
                };
                match outcome {
                    RestoreOutcome::Rebuild => {
                        rebuild();
                        return glib::Propagation::Stop;
                    }
                    RestoreOutcome::Refresh => {
                        refresh();
                        return glib::Propagation::Stop;
                    }
                    RestoreOutcome::None => {}
                }
            } else if ctrl && (key == gdk::Key::y || key == gdk::Key::Y) {
                let outcome = state.borrow_mut().redo();
                match outcome {
                    RestoreOutcome::Rebuild => {
                        rebuild();
                        return glib::Propagation::Stop;
                    }
                    RestoreOutcome::Refresh => {
                        refresh();
                        return glib::Propagation::Stop;
                    }
                    RestoreOutcome::None => {}
                }
            } else if key == gdk::Key::Escape {
                let mut st = state.borrow_mut();
                if st.tool == ActiveTool::Rotate {
                    let steps = std::mem::take(&mut st.rotate_steps);
                    for (pages, deg) in steps.into_iter().rev() {
                        let old_dims: Vec<(usize, f32, f32, Option<PdfRect>)> = pages
                            .iter()
                            .map(|&p| {
                                let (w, h) = st.page_dims_pdf(p);
                                let c = st.engine.pending_crop(p);
                                (p, w, h, c)
                            })
                            .collect();
                        st.engine.set_page_rotation(&pages, -deg);
                        for (p, w, h, crop) in old_dims {
                            if let Some(c) = crop {
                                st.engine.set_page_crop(p, rotate_rect_cw90(c, w, h, -deg));
                            }
                        }
                    }
                    st.page_cache.clear();
                }
                if st.tool != ActiveTool::View {
                    st.page_crops.clear();
                    st.shared_crop = None;
                    st.selected_redaction = None;
                    st.tool = ActiveTool::View;
                    drop(st);
                    refresh();
                    return glib::Propagation::Stop;
                }
            } else if key == gdk::Key::Delete || key == gdk::Key::BackSpace {
                let mut st = state.borrow_mut();
                if let Some(idx) = st.selected_redaction.take() {
                    if idx < st.redactions.len() {
                        st.record_undo();
                        st.redactions.remove(idx);
                        drop(st);
                        refresh();
                        return glib::Propagation::Stop;
                    }
                }
            }
            glib::Propagation::Proceed
        });
    }
    window.add_controller(keys);

    window.present();
}

fn show_password_dialog(
    window: &adw::ApplicationWindow,
    path: PathBuf,
    state: Rc<RefCell<AppState>>,
    rebuild: Rc<dyn Fn()>,
    toasts: adw::ToastOverlay,
) {
    let dialog = adw::Dialog::builder()
        .title("Password")
        .content_width(340)
        .build();

    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    let cancel_btn = gtk4::Button::with_label("Cancel");
    let unlock_btn = gtk4::Button::builder()
        .label("Unlock")
        .css_classes(["suggested-action"])
        .build();
    header.pack_start(&cancel_btn);
    header.pack_end(&unlock_btn);

    let vbox = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(10)
        .margin_top(16)
        .margin_bottom(20)
        .margin_start(18)
        .margin_end(18)
        .build();
    let entry = gtk4::PasswordEntry::builder()
        .show_peek_icon(true)
        .placeholder_text("Enter password")
        .build();
    let err_lbl = gtk4::Label::builder()
        .label("")
        .halign(gtk4::Align::Start)
        .css_classes(["error", "caption"])
        .visible(false)
        .build();
    vbox.append(&entry);
    vbox.append(&err_lbl);

    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&vbox));
    dialog.set_child(Some(&view));

    let try_unlock: Rc<dyn Fn()> = {
        let dialog = dialog.clone();
        let entry = entry.clone();
        let err_lbl = err_lbl.clone();
        let path = path.clone();
        let state = state.clone();
        let rebuild = rebuild.clone();
        let toasts = toasts.clone();
        Rc::new(move || {
            let pw = entry.text().to_string();
            let res = state.borrow_mut().engine.open_file(&path, Some(&pw));
            match res {
                Ok(_) => {
                    state.borrow_mut().reset_doc_state();
                    dialog.force_close();
                    rebuild();
                }
                Err(RedakError::InvalidPassword) | Err(RedakError::PasswordRequired) => {
                    err_lbl.set_label("Incorrect password");
                    err_lbl.set_visible(true);
                    entry.set_text("");
                    entry.grab_focus();
                }
                Err(e) => {
                    dialog.force_close();
                    toasts.add_toast(adw::Toast::new(&e.to_string()));
                }
            }
        })
    };

    {
        let dialog = dialog.clone();
        cancel_btn.connect_clicked(move |_| {
            dialog.force_close();
        });
    }
    {
        let f = try_unlock.clone();
        unlock_btn.connect_clicked(move |_| f());
    }
    {
        let f = try_unlock.clone();
        entry.connect_activate(move |_| f());
    }

    dialog.present(Some(window));
    entry.grab_focus();
}

fn show_set_password_dialog(
    window: &adw::ApplicationWindow,
    state: Rc<RefCell<AppState>>,
    refresh: Rc<dyn Fn()>,
    export_action: Rc<dyn Fn()>,
    toasts: adw::ToastOverlay,
    active_toast: Rc<RefCell<Option<adw::Toast>>>,
) {
    let is_protected = state.borrow().engine.is_password_protected();
    let dialog = adw::Dialog::builder()
        .title("PDF Password")
        .content_width(360)
        .build();

    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    let cancel_btn = gtk4::Button::with_label("Cancel");
    let set_btn = gtk4::Button::builder()
        .label("Set Password")
        .css_classes(["suggested-action"])
        .build();
    header.pack_start(&cancel_btn);
    header.pack_end(&set_btn);

    let vbox = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(10)
        .margin_top(16)
        .margin_bottom(20)
        .margin_start(18)
        .margin_end(18)
        .build();

    let status_lbl = gtk4::Label::builder()
        .label(if is_protected { "Status: Protected" } else { "Status: Unprotected" })
        .halign(gtk4::Align::Start)
        .css_classes(["dim-label", "caption"])
        .build();
    let new_entry = gtk4::PasswordEntry::builder()
        .show_peek_icon(true)
        .placeholder_text("New password")
        .build();
    let confirm_entry = gtk4::PasswordEntry::builder()
        .show_peek_icon(true)
        .placeholder_text("Confirm password")
        .build();
    let err_lbl = gtk4::Label::builder()
        .label("")
        .halign(gtk4::Align::Start)
        .css_classes(["error", "caption"])
        .visible(false)
        .build();
    let remove_btn = gtk4::Button::builder()
        .label("Remove Password")
        .css_classes(["destructive-action"])
        .visible(is_protected)
        .margin_top(6)
        .build();

    vbox.append(&status_lbl);
    vbox.append(&new_entry);
    vbox.append(&confirm_entry);
    vbox.append(&err_lbl);
    vbox.append(&remove_btn);

    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&vbox));
    dialog.set_child(Some(&view));

    let show_toast = {
        let toasts = toasts.clone();
        let active_toast = active_toast.clone();
        let export_action = export_action.clone();
        Rc::new(move |msg: &str| {
            if let Some(prev) = active_toast.borrow_mut().take() {
                prev.dismiss();
            }
            let toast = adw::Toast::builder()
                .title(msg)
                .button_label("Export")
                .timeout(5)
                .build();
            let f = export_action.clone();
            toast.connect_button_clicked(move |_| f());
            toasts.add_toast(toast.clone());
            *active_toast.borrow_mut() = Some(toast);
        })
    };

    let apply_set: Rc<dyn Fn()> = {
        let dialog = dialog.clone();
        let new_entry = new_entry.clone();
        let confirm_entry = confirm_entry.clone();
        let err_lbl = err_lbl.clone();
        let state = state.clone();
        let refresh = refresh.clone();
        let show_toast = show_toast.clone();
        Rc::new(move || {
            let p1 = new_entry.text().to_string();
            let p2 = confirm_entry.text().to_string();
            if p1.is_empty() {
                err_lbl.set_label("Enter a password");
                err_lbl.set_visible(true);
                new_entry.grab_focus();
                return;
            }
            if p1 != p2 {
                err_lbl.set_label("Passwords do not match");
                err_lbl.set_visible(true);
                confirm_entry.set_text("");
                confirm_entry.grab_focus();
                return;
            }
            state.borrow_mut().engine.set_output_password(Some(p1));
            dialog.force_close();
            refresh();
            show_toast("Password set — save with Export");
        })
    };

    {
        let dialog = dialog.clone();
        cancel_btn.connect_clicked(move |_| {
            dialog.force_close();
        });
    }
    {
        let f = apply_set.clone();
        set_btn.connect_clicked(move |_| f());
    }
    {
        let f = apply_set.clone();
        confirm_entry.connect_activate(move |_| f());
    }
    {
        let confirm_entry = confirm_entry.clone();
        new_entry.connect_activate(move |_| {
            confirm_entry.grab_focus();
        });
    }
    {
        let dialog = dialog.clone();
        let state = state.clone();
        let refresh = refresh.clone();
        let show_toast = show_toast.clone();
        remove_btn.connect_clicked(move |_| {
            state.borrow_mut().engine.set_output_password(None);
            dialog.force_close();
            refresh();
            show_toast("Password removed — save with Export");
        });
    }

    dialog.present(Some(window));
    new_entry.grab_focus();
}

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, CornerRadius, CursorIcon, FontId, Frame, Layout,
    Margin, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextureHandle,
    TextureOptions, Vec2,
};
use redak_core::{
    all_presets, AuditReport, ExportOptions, PdfRect, PendingRedaction, RedakEngine, RedakError,
    SearchHit,
};

const MAX_UNDO: usize = 50;
const BUILD_NUMBER: &str = "2000";

const SWATCH_COLORS: &[(&str, [f32; 3])] = &[
    ("Black", [0.0, 0.0, 0.0]),
    ("White", [1.0, 1.0, 1.0]),
    ("Red", [0.86, 0.15, 0.15]),
    ("Blue", [0.15, 0.39, 0.92]),
    ("Gray", [0.42, 0.45, 0.50]),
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
    DrawNew { page: usize, start: Pos2, curr: Pos2 },
    Move {
        idx: usize,
        page: usize,
        start_ptr: Pos2,
        orig: PdfRect,
        page_w: f32,
        page_h: f32,
    },
    Resize {
        idx: usize,
        page: usize,
        corner: Corner,
        start_ptr: Pos2,
        orig: PdfRect,
        page_w: f32,
        page_h: f32,
    },
    CropNew { page: usize, start: Pos2, curr: Pos2 },
    CropMove {
        page: usize,
        start_ptr: Pos2,
        orig: PdfRect,
        page_w: f32,
        page_h: f32,
    },
    CropResize {
        page: usize,
        corner: Corner,
        start_ptr: Pos2,
        orig: PdfRect,
        page_w: f32,
        page_h: f32,
    },
}

#[derive(Debug, Clone)]
struct DocSnapshot {
    page_order: Vec<usize>,
    redactions: Vec<PendingRedaction>,
    pending_crops: HashMap<usize, PdfRect>,
    page_rotations: Vec<i32>,
}

struct ToastState {
    message: String,
    expires_at: Instant,
    offer_export: bool,
}

struct PasswordPrompt {
    path: PathBuf,
    input: String,
    error: Option<String>,
    focus_input: bool,
}

struct SetPasswordDialog {
    new_pw: String,
    confirm_pw: String,
    error: Option<String>,
    focus_input: bool,
}

struct RedakWinApp {
    engine: RedakEngine,
    dark_mode: bool,
    current_page: usize,
    pending_scroll_to: Option<usize>,
    zoom: f32,
    tool: ActiveTool,

    redactions: Vec<PendingRedaction>,
    selected_redaction: Option<usize>,
    active_color: [f32; 3],

    search_open: bool,
    search_query: String,
    search_hits: Vec<SearchHit>,
    search_hit_idx: usize,
    search_status: String,

    page_crops: HashMap<usize, PdfRect>,
    crop_all_pages: bool,
    shared_crop: Option<PdfRect>,

    rotate_all_pages: bool,
    rotate_steps: Vec<(Vec<usize>, i32)>,

    drag_op: Option<DragOp>,
    drag_snap: Option<DocSnapshot>,
    undo_stack: Vec<DocSnapshot>,
    redo_stack: Vec<DocSnapshot>,

    editing_page: bool,
    page_edit_text: String,
    focus_page_edit: bool,
    editing_zoom: bool,
    zoom_edit_text: String,
    focus_zoom_edit: bool,

    textures: HashMap<(usize, i32), TextureHandle>,
    toast: Option<ToastState>,
    password_prompt: Option<PasswordPrompt>,
    set_password_dialog: Option<SetPasswordDialog>,
    audit_report: Option<AuditReport>,
}

impl Default for RedakWinApp {
    fn default() -> Self {
        Self {
            engine: RedakEngine::new(),
            dark_mode: false,
            current_page: 0,
            pending_scroll_to: None,
            zoom: 1.25,
            tool: ActiveTool::View,
            redactions: Vec::new(),
            selected_redaction: None,
            active_color: [0.0, 0.0, 0.0],
            search_open: false,
            search_query: String::new(),
            search_hits: Vec::new(),
            search_hit_idx: 0,
            search_status: String::new(),
            page_crops: HashMap::new(),
            crop_all_pages: false,
            shared_crop: None,
            rotate_all_pages: false,
            rotate_steps: Vec::new(),
            drag_op: None,
            drag_snap: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            editing_page: false,
            page_edit_text: String::new(),
            focus_page_edit: false,
            editing_zoom: false,
            zoom_edit_text: String::new(),
            focus_zoom_edit: false,
            textures: HashMap::new(),
            toast: None,
            password_prompt: None,
            set_password_dialog: None,
            audit_report: None,
        }
    }
}

impl RedakWinApp {
    fn show_toast(&mut self, msg: impl Into<String>, secs: u64, offer_export: bool) {
        self.toast = Some(ToastState {
            message: msg.into(),
            expires_at: Instant::now() + Duration::from_secs(secs),
            offer_export,
        });
    }

    fn reset_doc_state(&mut self) {
        self.current_page = 0;
        self.pending_scroll_to = Some(0);
        self.tool = ActiveTool::View;
        self.redactions.clear();
        self.selected_redaction = None;
        self.search_hits.clear();
        self.search_hit_idx = 0;
        self.search_status.clear();
        self.page_crops.clear();
        self.crop_all_pages = false;
        self.shared_crop = None;
        self.rotate_all_pages = false;
        self.rotate_steps.clear();
        self.drag_op = None;
        self.drag_snap = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.textures.clear();
        self.editing_page = false;
        self.editing_zoom = false;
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

    fn apply_snapshot(&mut self, snap: DocSnapshot) {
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
        if order_changed || rots_changed {
            self.textures.clear();
            self.search_hits.clear();
            self.search_status.clear();
        }
        let count = self.engine.page_count().max(1);
        if self.current_page >= count {
            self.current_page = count - 1;
        }
        if let Some(sel) = self.selected_redaction {
            if sel >= self.redactions.len() {
                self.selected_redaction = None;
            }
        }
    }

    fn undo(&mut self) {
        if let Some(prev) = self.undo_stack.pop() {
            let cur = self.take_snapshot();
            self.redo_stack.push(cur);
            self.apply_snapshot(prev);
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.redo_stack.pop() {
            let cur = self.take_snapshot();
            self.undo_stack.push(cur);
            self.apply_snapshot(next);
        }
    }

    fn open_file_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Open PDF")
            .add_filter("PDF", &["pdf"])
            .pick_file()
        {
            self.open_path(path);
        }
    }

    fn open_path(&mut self, path: PathBuf) {
        match self.engine.open_file(&path, None) {
            Ok(_) => {
                self.reset_doc_state();
            }
            Err(RedakError::PasswordRequired) => {
                self.password_prompt = Some(PasswordPrompt {
                    path,
                    input: String::new(),
                    error: None,
                    focus_input: true,
                });
            }
            Err(e) => self.show_toast(e.to_string(), 3, false),
        }
    }

    fn trigger_export(&mut self) {
        if !self.engine.is_loaded() {
            return;
        }
        let stem = self.engine.file_name().trim_end_matches(".pdf");
        let default_name = format!("{stem}.redacted.pdf");
        let Some(path) = rfd::FileDialog::new()
            .set_title("Save redacted PDF")
            .set_file_name(&default_name)
            .add_filter("PDF", &["pdf"])
            .save_file()
        else {
            return;
        };
        match self
            .engine
            .export_and_audit(&self.redactions, &ExportOptions::default(), &path)
        {
            Ok(report) => self.audit_report = Some(report),
            Err(e) => self.show_toast(e.to_string(), 4, false),
        }
    }

    fn page_dims_pdf(&self, page_index: usize) -> (f32, f32) {
        self.engine
            .page_info(page_index)
            .map(|p| (p.width, p.height))
            .unwrap_or((612.0, 792.0))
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

    fn ensure_texture(&mut self, ctx: &egui::Context, page_index: usize) -> Option<TextureHandle> {
        let zoom_key = (self.zoom * 100.0).round() as i32;
        let key = (page_index, zoom_key);
        if let Some(tex) = self.textures.get(&key) {
            return Some(tex.clone());
        }
        let img = self.engine.render_page(page_index, self.zoom).ok()?;
        let color_img =
            ColorImage::from_rgba_unmultiplied([img.width as usize, img.height as usize], &img.rgba);
        let tex = ctx.load_texture(
            format!("redak_page_{page_index}_{zoom_key}"),
            color_img,
            TextureOptions::LINEAR,
        );
        self.textures.insert(key, tex.clone());
        Some(tex)
    }

    fn rotate_pages(&mut self, targets: &[usize], deg: i32) {
        let old_dims: Vec<(usize, f32, f32, Option<PdfRect>)> = targets
            .iter()
            .map(|&p| {
                let (w, h) = self.page_dims_pdf(p);
                let c = self.engine.pending_crop(p);
                (p, w, h, c)
            })
            .collect();
        self.engine.set_page_rotation(targets, deg);
        for (p, w, h, crop) in old_dims {
            if let Some(c) = crop {
                self.engine.set_page_crop(p, rotate_rect_cw(c, w, h, deg));
            }
        }
        self.textures.clear();
    }

    fn revert_rotate_steps(&mut self) {
        let steps = std::mem::take(&mut self.rotate_steps);
        for (pages, deg) in steps.into_iter().rev() {
            self.rotate_pages(&pages, -deg);
        }
    }

    fn run_manual_search(&mut self) {
        let q = self.search_query.trim().to_string();
        if q.is_empty() {
            self.search_hits.clear();
            self.search_hit_idx = 0;
            self.search_status.clear();
            return;
        }
        match self.engine.search_custom(&q, false, false) {
            Ok(hits) => {
                let n = hits.len();
                let first = hits.first().map(|h| h.page_index);
                self.search_hits = hits;
                self.search_hit_idx = 0;
                self.search_status = if n == 0 {
                    "No matches".to_string()
                } else {
                    format!("1 / {n}")
                };
                if let Some(p) = first {
                    self.current_page = p;
                    self.pending_scroll_to = Some(p);
                }
            }
            Err(e) => self.search_status = e.to_string(),
        }
    }

    fn delete_current_page(&mut self) {
        if self.engine.page_count() <= 1 {
            return;
        }
        let cur = self.current_page;
        let orig_num = self.engine.orig_page_number(cur).unwrap_or(cur + 1);
        self.record_undo();
        if self.engine.delete_page(cur) {
            self.redactions.retain_mut(|r| {
                if r.page_index == cur {
                    false
                } else {
                    if r.page_index > cur {
                        r.page_index -= 1;
                    }
                    true
                }
            });
            self.search_hits.clear();
            self.search_status.clear();
            self.selected_redaction = None;
            self.page_crops = self.engine.pending_view_crops_snapshot();
            self.shared_crop = None;
            self.textures.clear();
            let new_count = self.engine.page_count();
            let target = cur.min(new_count.saturating_sub(1));
            self.current_page = target;
            self.pending_scroll_to = Some(target);
            self.show_toast(format!("Deleted page {orig_num}"), 2, false);
        } else {
            self.undo_stack.pop();
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let typing = ctx.egui_wants_keyboard_input();
        if typing {
            return;
        }
        let mut do_undo = false;
        let mut do_redo = false;
        let mut do_del = false;
        let mut do_esc = false;
        let mut zoom_delta = 0.0f32;

        ctx.input(|i| {
            let ctrl = i.modifiers.ctrl || i.modifiers.command;
            if ctrl && i.key_pressed(egui::Key::Z) {
                if i.modifiers.shift {
                    do_redo = true;
                } else {
                    do_undo = true;
                }
            } else if ctrl && i.key_pressed(egui::Key::Y) {
                do_redo = true;
            }
            if i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace) {
                do_del = true;
            }
            if i.key_pressed(egui::Key::Escape) {
                do_esc = true;
            }
            if ctrl && self.engine.is_loaded() && i.smooth_scroll_delta.y.abs() > 0.1 {
                zoom_delta = i.smooth_scroll_delta.y;
            }
        });

        if do_undo {
            self.undo();
        }
        if do_redo {
            self.redo();
        }
        if do_del {
            if let Some(idx) = self.selected_redaction.take() {
                if idx < self.redactions.len() {
                    self.record_undo();
                    self.redactions.remove(idx);
                }
            }
        }
        if do_esc && self.tool != ActiveTool::View {
            if self.tool == ActiveTool::Rotate {
                self.revert_rotate_steps();
            }
            self.page_crops.clear();
            self.shared_crop = None;
            self.selected_redaction = None;
            self.tool = ActiveTool::View;
        }
        if zoom_delta.abs() > 0.1 {
            let factor = if zoom_delta > 0.0 { 1.12 } else { 1.0 / 1.12 };
            let next = (self.zoom * factor).clamp(0.4, 3.5);
            if (next - self.zoom).abs() > 0.005 {
                self.zoom = next;
                self.textures.clear();
            }
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if let Some(path) = dropped.into_iter().next() {
            let is_pdf = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
            if is_pdf {
                self.open_path(path);
            } else {
                self.show_toast("Only PDF files are supported", 2, false);
            }
        }
    }
}

fn rotate_rect_cw(r: PdfRect, old_w: f32, old_h: f32, deg: i32) -> PdfRect {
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

fn resize_rect(
    orig: PdfRect,
    corner: Corner,
    dpx: f32,
    dpy: f32,
    page_w: f32,
    page_h: f32,
    min_sz: f32,
) -> PdfRect {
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

fn rgb_f32_to_color32(c: [f32; 3]) -> Color32 {
    Color32::from_rgb(
        (c[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[2].clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

fn bilerp_pos(pts: [Pos2; 4], u: f32, v: f32) -> Pos2 {
    let tx = pts[0].x + (pts[1].x - pts[0].x) * u;
    let ty = pts[0].y + (pts[1].y - pts[0].y) * u;
    let bx = pts[3].x + (pts[2].x - pts[3].x) * u;
    let by = pts[3].y + (pts[2].y - pts[3].y) * u;
    Pos2::new(tx + (bx - tx) * v, ty + (by - ty) * v)
}

fn draw_vector_sheet(
    painter: &egui::Painter,
    map: impl Fn(f32, f32) -> Pos2,
    pts: [(f32, f32); 4],
    spine_dx: f32,
    spine_dy: f32,
    redacted: bool,
    is_dark: bool,
) {
    let edge_pts: Vec<Pos2> = pts
        .iter()
        .map(|&(x, y)| map(x + spine_dx, y + spine_dy))
        .collect();
    let edge_col = if is_dark {
        Color32::from_rgb(84, 134, 212)
    } else {
        Color32::from_rgb(138, 178, 238)
    };
    painter.add(egui::Shape::convex_polygon(edge_pts, edge_col, Stroke::NONE));

    let face_pts_arr = [
        map(pts[0].0, pts[0].1),
        map(pts[1].0, pts[1].1),
        map(pts[2].0, pts[2].1),
        map(pts[3].0, pts[3].1),
    ];
    let face_col = if is_dark {
        Color32::from_rgb(236, 241, 249)
    } else {
        Color32::from_rgb(252, 254, 255)
    };
    painter.add(egui::Shape::convex_polygon(
        face_pts_arr.to_vec(),
        face_col,
        Stroke::new(1.2, Color32::from_rgb(148, 184, 230)),
    ));

    let rows: &[(f32, f32, f32, bool)] = if redacted {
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
    for &(u0, u1, v, is_redact) in rows {
        let hh = if is_redact { 0.036 } else { 0.017 };
        let q = vec![
            bilerp_pos(face_pts_arr, u0, v - hh),
            bilerp_pos(face_pts_arr, u1, v - hh),
            bilerp_pos(face_pts_arr, u1, v + hh),
            bilerp_pos(face_pts_arr, u0, v + hh),
        ];
        let col = if is_redact {
            Color32::from_rgb(8, 18, 43)
        } else {
            Color32::from_rgb(186, 204, 227)
        };
        painter.add(egui::Shape::convex_polygon(q, col, Stroke::NONE));
    }

    // Raised red "PDF" badge
    let badge = vec![
        bilerp_pos(face_pts_arr, 0.13, 0.085),
        bilerp_pos(face_pts_arr, 0.53, 0.085),
        bilerp_pos(face_pts_arr, 0.53, 0.215),
        bilerp_pos(face_pts_arr, 0.13, 0.215),
    ];
    let center = bilerp_pos(face_pts_arr, 0.33, 0.15);
    painter.add(egui::Shape::convex_polygon(
        badge,
        Color32::from_rgb(220, 18, 24),
        Stroke::NONE,
    ));
    painter.text(
        center,
        Align2::CENTER_CENTER,
        "PDF",
        FontId::proportional(13.5),
        Color32::WHITE,
    );
}

fn draw_home_hero(ui: &mut egui::Ui, is_dark: bool) {
    let avail = ui.available_size();
    let w = avail.x.min(620.0).max(260.0);
    let h = avail.y.min(265.0).max(150.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let painter = ui.painter_at(rect);

    let vw = 620.0f32;
    let vh = 270.0f32;
    let scale = (rect.width() / vw).min(rect.height() / vh).clamp(0.35, 1.3);
    let ox = rect.center().x - vw * scale * 0.5;
    let oy = rect.center().y - vh * scale * 0.5;
    let map = |x: f32, y: f32| Pos2::new(ox + x * scale, oy + y * scale);

    // Soft elliptical shadows
    let sh_col = if is_dark {
        Color32::from_rgba_unmultiplied(0, 0, 0, 95)
    } else {
        Color32::from_rgba_unmultiplied(36, 72, 128, 42)
    };
    painter.rect_filled(
        Rect::from_center_size(map(226.0, 236.0), Vec2::new(150.0 * scale, 18.0 * scale)),
        CornerRadius::same(12),
        sh_col,
    );
    painter.rect_filled(
        Rect::from_center_size(map(396.0, 236.0), Vec2::new(150.0 * scale, 18.0 * scale)),
        CornerRadius::same(12),
        sh_col,
    );

    let left_sheet = [(118.0, 22.0), (266.0, 48.0), (294.0, 214.0), (156.0, 232.0)];
    let right_sheet = [(356.0, 48.0), (506.0, 22.0), (468.0, 232.0), (328.0, 214.0)];
    draw_vector_sheet(&painter, map, left_sheet, -8.5, 3.0, false, is_dark);
    draw_vector_sheet(&painter, map, right_sheet, 8.5, 3.0, true, is_dark);

    // Sweeping blue arrow from left sheet -> right sheet
    let arrow = vec![
        map(258.0, 186.0),
        map(282.0, 166.0),
        map(310.0, 159.0),
        map(331.0, 159.0),
        map(330.0, 146.0),
        map(359.0, 164.0),
        map(330.0, 184.0),
        map(331.0, 172.0),
        map(308.0, 171.0),
        map(282.0, 176.0),
    ];
    painter.add(egui::Shape::convex_polygon(
        arrow,
        Color32::from_rgb(42, 108, 218),
        Stroke::NONE,
    ));
}

impl eframe::App for RedakWinApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let visuals = if self.dark_mode {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        ctx.set_visuals(visuals);

        if let Some(t) = &self.toast {
            if Instant::now() >= t.expires_at {
                self.toast = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(120));
            }
        }

        self.handle_shortcuts(&ctx);
        self.handle_dropped_files(&ctx);

        // --- Top header bar ---
        egui::Panel::top("header").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if ui.button("Open").on_hover_text("Open PDF").clicked() {
                    self.open_file_dialog();
                }

                if self.engine.is_loaded() {
                    if ui.button("Close").on_hover_text("Close PDF").clicked() {
                        self.engine.close();
                        self.reset_doc_state();
                    }
                    ui.separator();

                    let mut redact_on = self.tool == ActiveTool::Redact;
                    if ui.toggle_value(&mut redact_on, "Redact").clicked() {
                        self.tool = if redact_on {
                            ActiveTool::Redact
                        } else {
                            self.selected_redaction = None;
                            ActiveTool::View
                        };
                    }

                    let mut crop_on = self.tool == ActiveTool::Crop;
                    if ui.toggle_value(&mut crop_on, "Crop").clicked() {
                        if crop_on {
                            self.tool = ActiveTool::Crop;
                            self.page_crops = self.engine.pending_view_crops_snapshot();
                            self.shared_crop = None;
                            self.crop_all_pages = false;
                            self.selected_redaction = None;
                        } else {
                            self.tool = ActiveTool::View;
                        }
                    }

                    let mut rot_on = self.tool == ActiveTool::Rotate;
                    if ui.toggle_value(&mut rot_on, "Rotate").clicked() {
                        if rot_on {
                            self.tool = ActiveTool::Rotate;
                            self.rotate_all_pages = false;
                            self.rotate_steps.clear();
                            self.selected_redaction = None;
                        } else {
                            self.tool = ActiveTool::View;
                        }
                    }

                    ui.separator();
                    if ui
                        .add_enabled(!self.undo_stack.is_empty(), egui::Button::new("Undo"))
                        .on_hover_text("Ctrl+Z")
                        .clicked()
                    {
                        self.undo();
                    }
                    if ui
                        .add_enabled(!self.redo_stack.is_empty(), egui::Button::new("Redo"))
                        .on_hover_text("Ctrl+Shift+Z")
                        .clicked()
                    {
                        self.redo();
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let theme_lbl = if self.dark_mode { "Light" } else { "Dark" };
                        if ui.button(theme_lbl).clicked() {
                            self.dark_mode = !self.dark_mode;
                        }
                        let export_btn = egui::Button::new(
                            RichText::new("Apply & Export").color(Color32::WHITE).strong(),
                        )
                        .fill(Color32::from_rgb(28, 113, 216));
                        if ui.add(export_btn).clicked() {
                            self.trigger_export();
                        }
                        let lock_lbl = if self.engine.is_password_protected() {
                            "Locked"
                        } else {
                            "Password"
                        };
                        if ui.button(lock_lbl).clicked() {
                            self.set_password_dialog = Some(SetPasswordDialog {
                                new_pw: String::new(),
                                confirm_pw: String::new(),
                                error: None,
                                focus_input: true,
                            });
                        }
                        if ui
                            .toggle_value(&mut self.search_open, "Search & PII")
                            .clicked()
                        {}
                    });
                } else {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let theme_lbl = if self.dark_mode { "Light" } else { "Dark" };
                        if ui.button(theme_lbl).clicked() {
                            self.dark_mode = !self.dark_mode;
                        }
                    });
                }
            });
        });

        // --- Inline bottom toolbar (shown only when a PDF is loaded) ---
        if self.engine.is_loaded() {
            egui::Panel::bottom("bottom_bar").show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let count = self.engine.page_count().max(1);
                    if ui.button("<").on_hover_text("Previous page").clicked()
                        && self.current_page > 0
                    {
                        self.current_page -= 1;
                        self.pending_scroll_to = Some(self.current_page);
                    }

                    // Editable page number: displays "X / Y", edits only "X"
                    if self.editing_page {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.page_edit_text)
                                .desired_width(42.0),
                        );
                        if self.focus_page_edit {
                            resp.request_focus();
                            self.focus_page_edit = false;
                        }
                        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                        if enter {
                            if let Ok(n) = self.page_edit_text.trim().parse::<usize>() {
                                let target = n.clamp(1, count) - 1;
                                self.current_page = target;
                                self.pending_scroll_to = Some(target);
                            }
                            self.editing_page = false;
                        } else if esc || resp.lost_focus() {
                            self.editing_page = false;
                        }
                    } else if ui
                        .add(egui::Button::new(format!("{} / {count}", self.current_page + 1)).frame(false))
                        .on_hover_text("Click to jump to page")
                        .clicked()
                    {
                        self.page_edit_text = (self.current_page + 1).to_string();
                        self.editing_page = true;
                        self.focus_page_edit = true;
                    }

                    if ui.button(">").on_hover_text("Next page").clicked()
                        && self.current_page + 1 < count
                    {
                        self.current_page += 1;
                        self.pending_scroll_to = Some(self.current_page);
                    }

                    if ui
                        .add_enabled(count > 1, egui::Button::new("Delete Page"))
                        .on_hover_text("Delete current page")
                        .clicked()
                    {
                        self.delete_current_page();
                    }

                    ui.separator();

                    if ui.button("-").on_hover_text("Zoom out (Ctrl+Wheel)").clicked() {
                        self.zoom = (self.zoom / 1.15).max(0.4);
                        self.textures.clear();
                    }

                    if self.editing_zoom {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.zoom_edit_text)
                                .desired_width(48.0),
                        );
                        if self.focus_zoom_edit {
                            resp.request_focus();
                            self.focus_zoom_edit = false;
                        }
                        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                        if enter {
                            let cleaned = self.zoom_edit_text.trim().trim_end_matches('%').trim();
                            if let Ok(pct) = cleaned.parse::<f32>() {
                                self.zoom = (pct / 100.0).clamp(0.4, 3.5);
                                self.textures.clear();
                            }
                            self.editing_zoom = false;
                        } else if esc || resp.lost_focus() {
                            self.editing_zoom = false;
                        }
                    } else if ui
                        .add(
                            egui::Button::new(format!("{}%", (self.zoom * 100.0).round() as i32))
                                .frame(false),
                        )
                        .on_hover_text("Click to edit zoom %")
                        .clicked()
                    {
                        self.zoom_edit_text = format!("{}", (self.zoom * 100.0).round() as i32);
                        self.editing_zoom = true;
                        self.focus_zoom_edit = true;
                    }

                    if ui.button("+").on_hover_text("Zoom in (Ctrl+Wheel)").clicked() {
                        self.zoom = (self.zoom * 1.15).min(3.5);
                        self.textures.clear();
                    }

                    // Inline active tool controls right alongside zoom!
                    match self.tool {
                        ActiveTool::Redact => {
                            ui.separator();
                            ui.label("Color");
                            for &(name, rgb) in SWATCH_COLORS {
                                let col = rgb_f32_to_color32(rgb);
                                let resp = ui
                                    .add(
                                        egui::Button::new(" ")
                                            .min_size(Vec2::new(20.0, 20.0))
                                            .fill(col)
                                            .stroke(Stroke::new(1.5, Color32::GRAY)),
                                    )
                                    .on_hover_text(name);
                                if resp.clicked() {
                                    self.active_color = rgb;
                                    if let Some(idx) = self.selected_redaction {
                                        if self.redactions.get(idx).is_some_and(|r| r.color != rgb)
                                        {
                                            self.record_undo();
                                            if let Some(r) = self.redactions.get_mut(idx) {
                                                r.color = rgb;
                                            }
                                        }
                                    }
                                }
                            }
                            let mut edit_col = self
                                .selected_redaction
                                .and_then(|i| self.redactions.get(i))
                                .map(|r| r.color)
                                .unwrap_or(self.active_color);
                            if ui.color_edit_button_rgb(&mut edit_col).changed() {
                                self.active_color = edit_col;
                                if let Some(idx) = self.selected_redaction {
                                    if self
                                        .redactions
                                        .get(idx)
                                        .is_some_and(|r| r.color != edit_col)
                                    {
                                        self.record_undo();
                                        if let Some(r) = self.redactions.get_mut(idx) {
                                            r.color = edit_col;
                                        }
                                    }
                                }
                            }
                            if ui
                                .add_enabled(
                                    self.selected_redaction.is_some(),
                                    egui::Button::new("Delete"),
                                )
                                .clicked()
                            {
                                if let Some(idx) = self.selected_redaction.take() {
                                    if idx < self.redactions.len() {
                                        self.record_undo();
                                        self.redactions.remove(idx);
                                    }
                                }
                            }
                            if ui.button("Clear").clicked() && !self.redactions.is_empty() {
                                self.record_undo();
                                self.redactions.clear();
                                self.selected_redaction = None;
                            }
                            if ui.button("Done").clicked() {
                                self.selected_redaction = None;
                                self.tool = ActiveTool::View;
                            }
                        }
                        ActiveTool::Crop => {
                            ui.separator();
                            if ui.selectable_label(!self.crop_all_pages, "Page").clicked() {
                                self.crop_all_pages = false;
                            }
                            if ui
                                .selectable_label(self.crop_all_pages, format!("All ({count})"))
                                .clicked()
                            {
                                self.crop_all_pages = true;
                                if self.shared_crop.is_none() {
                                    let cur = self.current_page;
                                    self.shared_crop = self
                                        .page_crops
                                        .get(&cur)
                                        .copied()
                                        .or_else(|| self.page_crops.values().next().copied());
                                }
                            }
                            if ui.button("Reset").clicked() {
                                if self.crop_all_pages {
                                    if !self.engine.pending_crops_snapshot().is_empty() {
                                        self.record_undo();
                                    }
                                    let all: Vec<usize> = (0..count).collect();
                                    self.engine.reset_crops(&all);
                                    self.shared_crop = None;
                                    self.page_crops.clear();
                                } else {
                                    if self.engine.pending_crop(self.current_page).is_some() {
                                        self.record_undo();
                                    }
                                    self.engine.reset_crops(&[self.current_page]);
                                    self.page_crops.remove(&self.current_page);
                                }
                                self.tool = ActiveTool::View;
                            }
                            if ui.button("Cancel").clicked() {
                                self.page_crops.clear();
                                self.shared_crop = None;
                                self.tool = ActiveTool::View;
                            }
                            if ui.button("Apply").clicked() {
                                if self.crop_all_pages {
                                    if let Some(rect) = self.shared_crop {
                                        self.record_undo();
                                        for p in 0..count {
                                            self.engine.set_page_crop(p, rect);
                                        }
                                        self.page_crops.clear();
                                        self.shared_crop = None;
                                        self.tool = ActiveTool::View;
                                        self.show_toast(format!("Cropped {count}"), 2, false);
                                    } else {
                                        self.show_toast("Draw crop area", 2, false);
                                    }
                                } else if !self.page_crops.is_empty() {
                                    self.record_undo();
                                    let entries: Vec<_> = self.page_crops.drain().collect();
                                    let n = entries.len();
                                    for (p, r) in entries {
                                        self.engine.set_page_crop(p, r);
                                    }
                                    self.tool = ActiveTool::View;
                                    self.show_toast(format!("Cropped {n}"), 2, false);
                                } else {
                                    self.show_toast("Draw crop area", 2, false);
                                }
                            }
                        }
                        ActiveTool::Rotate => {
                            ui.separator();
                            if ui.selectable_label(!self.rotate_all_pages, "Page").clicked() {
                                self.rotate_all_pages = false;
                            }
                            if ui
                                .selectable_label(self.rotate_all_pages, format!("All ({count})"))
                                .clicked()
                            {
                                self.rotate_all_pages = true;
                            }
                            for (lbl, deg) in [("-90°", -90), ("+90°", 90), ("180°", 180)] {
                                if ui.button(lbl).clicked() {
                                    self.record_undo();
                                    let targets: Vec<usize> = if self.rotate_all_pages {
                                        (0..count).collect()
                                    } else {
                                        vec![self.current_page]
                                    };
                                    self.rotate_pages(&targets, deg);
                                    self.rotate_steps.push((targets, deg));
                                }
                            }
                            if ui.button("Reset").clicked() {
                                self.revert_rotate_steps();
                            }
                            if ui.button("Cancel").clicked() {
                                self.revert_rotate_steps();
                                self.tool = ActiveTool::View;
                            }
                            if ui.button("Apply").clicked() {
                                self.rotate_steps.clear();
                                self.tool = ActiveTool::View;
                            }
                        }
                        ActiveTool::View => {}
                    }
                });
            });
        }

        // --- Search & PII side panel ---
        if self.engine.is_loaded() && self.search_open {
            egui::Panel::right("search_panel")
                .default_size(250.0)
                .show(ui, |ui| {
                    ui.heading("Search & PII");
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.search_query)
                                .hint_text("Find text...")
                                .desired_width(155.0),
                        );
                        if (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                            || ui.button("Find").clicked()
                        {
                            self.run_manual_search();
                        }
                    });
                    ui.horizontal(|ui| {
                        let n = self.search_hits.len();
                        if ui.add_enabled(n > 1, egui::Button::new("<")).clicked() {
                            self.search_hit_idx =
                                (self.search_hit_idx as isize - 1).rem_euclid(n as isize) as usize;
                            let p = self.search_hits[self.search_hit_idx].page_index;
                            self.current_page = p;
                            self.pending_scroll_to = Some(p);
                            self.search_status = format!("{} / {n}", self.search_hit_idx + 1);
                        }
                        if ui.add_enabled(n > 1, egui::Button::new(">")).clicked() {
                            self.search_hit_idx = (self.search_hit_idx + 1) % n;
                            let p = self.search_hits[self.search_hit_idx].page_index;
                            self.current_page = p;
                            self.pending_scroll_to = Some(p);
                            self.search_status = format!("{} / {n}", self.search_hit_idx + 1);
                        }
                        ui.label(&self.search_status);
                        if ui.add_enabled(n > 0, egui::Button::new("Clear")).clicked() {
                            self.search_query.clear();
                            self.search_hits.clear();
                            self.search_hit_idx = 0;
                            self.search_status.clear();
                        }
                    });
                    if ui
                        .add_enabled(
                            !self.search_hits.is_empty(),
                            egui::Button::new("Redact Matches"),
                        )
                        .clicked()
                    {
                        let hits = std::mem::take(&mut self.search_hits);
                        let n = hits.len();
                        if n > 0 {
                            self.record_undo();
                            let col = self.active_color;
                            for h in hits {
                                let mut item = PendingRedaction::new(
                                    h.page_index,
                                    h.rect,
                                    h.label,
                                    Some(h.text),
                                );
                                item.color = col;
                                self.redactions.push(item);
                            }
                            self.tool = ActiveTool::Redact;
                            self.search_status.clear();
                            self.show_toast(format!("Marked {n}"), 2, false);
                        }
                    }

                    ui.separator();
                    for preset in all_presets()
                        .into_iter()
                        .filter(|p| p.id != "ssn" && p.id != "iban")
                    {
                        if ui.button(preset.name).clicked() {
                            match self.engine.search_preset(preset.id) {
                                Ok(hits) => {
                                    let n = hits.len();
                                    if n > 0 {
                                        self.record_undo();
                                        let col = self.active_color;
                                        for h in hits {
                                            let mut item = PendingRedaction::new(
                                                h.page_index,
                                                h.rect,
                                                h.label,
                                                Some(h.text),
                                            );
                                            item.color = col;
                                            self.redactions.push(item);
                                        }
                                        self.tool = ActiveTool::Redact;
                                    }
                                    self.show_toast(format!("Marked {n}"), 2, false);
                                }
                                Err(e) => self.show_toast(e.to_string(), 3, false),
                            }
                        }
                    }
                });
        }

        // --- Main content area: Home OR scrollable multi-page editor ---
        let bg = if self.engine.is_loaded() {
            if self.dark_mode {
                Color32::from_rgb(28, 28, 34)
            } else {
                Color32::from_rgb(233, 234, 239)
            }
        } else if self.dark_mode {
            Color32::from_rgb(27, 29, 35)
        } else {
            Color32::WHITE
        };

        egui::CentralPanel::default()
            .frame(Frame::default().fill(bg).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                if !self.engine.is_loaded() {
                    let hovering_file = ctx.input(|i| !i.raw.hovered_files.is_empty());
                    let frame = if hovering_file {
                        Frame::default()
                            .fill(Color32::from_rgba_unmultiplied(28, 113, 216, 16))
                            .stroke(Stroke::new(2.0, Color32::from_rgb(28, 113, 216)))
                            .corner_radius(CornerRadius::same(16))
                            .outer_margin(Margin::same(20))
                    } else {
                        Frame::default()
                    };
                    frame.show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            let h = ui.available_height();
                            ui.add_space((h * 0.08).max(18.0));
                            let title_col = if self.dark_mode {
                                Color32::from_rgb(241, 245, 255)
                            } else {
                                Color32::from_rgb(0, 18, 51)
                            };
                            let sub_col = if self.dark_mode {
                                Color32::from_rgb(180, 194, 220)
                            } else {
                                Color32::from_rgb(29, 45, 68)
                            };
                            ui.label(
                                RichText::new("Redak")
                                    .size(60.0)
                                    .strong()
                                    .color(title_col),
                            );
                            ui.horizontal(|ui| {
                                let w = ui.available_width();
                                let pad = ((w - 310.0) * 0.5).max(8.0);
                                ui.add_space(pad);
                                let line_col = sub_col.gamma_multiply(0.7);
                                let (r1, _) = ui.allocate_exact_size(Vec2::new(52.0, 16.0), Sense::hover());
                                ui.painter().line_segment(
                                    [Pos2::new(r1.left(), r1.center().y), Pos2::new(r1.right(), r1.center().y)],
                                    Stroke::new(1.5, line_col),
                                );
                                ui.label(RichText::new("PDF Redaction Tool").size(14.0).color(sub_col));
                                let (r2, _) = ui.allocate_exact_size(Vec2::new(52.0, 16.0), Sense::hover());
                                ui.painter().line_segment(
                                    [Pos2::new(r2.left(), r2.center().y), Pos2::new(r2.right(), r2.center().y)],
                                    Stroke::new(1.5, line_col),
                                );
                            });
                            ui.add_space(16.0);
                            let open_btn = egui::Button::new(
                                RichText::new("Open PDF").size(16.0).strong().color(Color32::WHITE),
                            )
                            .fill(Color32::from_rgb(28, 113, 216))
                            .corner_radius(CornerRadius::same(24))
                            .min_size(Vec2::new(150.0, 42.0));
                            if ui.add(open_btn).clicked() {
                                self.open_file_dialog();
                            }
                            ui.add_space(12.0);
                            draw_home_hero(ui, self.dark_mode);
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(format!(
                                    "v{} (Build {}) • Published by LAKHYA • AGPL-3.0",
                                    env!("CARGO_PKG_VERSION"),
                                    BUILD_NUMBER
                                ))
                                .size(12.0)
                                .color(Color32::GRAY),
                            );
                        });
                    });
                } else {
                    let count = self.engine.page_count();
                    let scroll_target = self.pending_scroll_to.take();
                    ScrollArea::both()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(18.0);
                                let mut best_page = self.current_page;
                                let view_mid = ui.clip_rect().center().y;
                                let mut best_dist = f32::INFINITY;

                                for page_idx in 0..count {
                                    let (pw_pdf, ph_pdf) = self.page_dims_pdf(page_idx);
                                    let (ox, oy) = self.applied_crop_origin(page_idx);
                                    let (vw_pdf, vh_pdf) = if self.tool != ActiveTool::Crop {
                                        if let Some(c) = self.engine.pending_crop(page_idx) {
                                            (c.width(), c.height())
                                        } else {
                                            (pw_pdf, ph_pdf)
                                        }
                                    } else {
                                        (pw_pdf, ph_pdf)
                                    };
                                    let size = Vec2::new(vw_pdf * self.zoom, vh_pdf * self.zoom);
                                    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());

                                    if scroll_target == Some(page_idx) {
                                        resp.scroll_to_me(Some(Align::TOP));
                                    }
                                    let dist = (rect.center().y - view_mid).abs();
                                    if dist < best_dist {
                                        best_dist = dist;
                                        best_page = page_idx;
                                    }

                                    let painter = ui.painter_at(rect);
                                    // Pure white opaque paper sheet in both light & dark mode
                                    painter.rect_filled(rect, CornerRadius::ZERO, Color32::WHITE);
                                    painter.rect_stroke(
                                        rect,
                                        CornerRadius::ZERO,
                                        Stroke::new(1.0, Color32::from_rgba_unmultiplied(0, 0, 0, 42)),
                                        StrokeKind::Outside,
                                    );

                                    if let Some(tex) = self.ensure_texture(&ctx, page_idx) {
                                        let full_rect = Rect::from_min_size(
                                            Pos2::new(
                                                rect.min.x - ox * self.zoom,
                                                rect.min.y - oy * self.zoom,
                                            ),
                                            Vec2::new(pw_pdf * self.zoom, ph_pdf * self.zoom),
                                        );
                                        painter.image(
                                            tex.id(),
                                            full_rect,
                                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                            Color32::WHITE,
                                        );
                                    }

                                    let z = self.zoom;
                                    let pdf_to_screen = |r: PdfRect| -> Rect {
                                        let n = r.normalized();
                                        Rect::from_min_max(
                                            Pos2::new(
                                                rect.min.x + (n.x0 - ox) * z,
                                                rect.min.y + (n.y0 - oy) * z,
                                            ),
                                            Pos2::new(
                                                rect.min.x + (n.x1 - ox) * z,
                                                rect.min.y + (n.y1 - oy) * z,
                                            ),
                                        )
                                    };

                                    // Search highlights
                                    for h in self.search_hits.iter().filter(|h| h.page_index == page_idx) {
                                        let sr = pdf_to_screen(h.rect);
                                        painter.rect_filled(
                                            sr,
                                            CornerRadius::ZERO,
                                            Color32::from_rgba_unmultiplied(245, 158, 11, 72),
                                        );
                                        painter.rect_stroke(
                                            sr,
                                            CornerRadius::ZERO,
                                            Stroke::new(1.2, Color32::from_rgb(245, 158, 11)),
                                            StrokeKind::Inside,
                                        );
                                    }

                                    // Pending redaction rectangles
                                    for (idx, r) in self.redactions.iter().enumerate() {
                                        if r.page_index != page_idx {
                                            continue;
                                        }
                                        let sr = pdf_to_screen(r.rect);
                                        let col = rgb_f32_to_color32(r.color);
                                        let selected = self.selected_redaction == Some(idx);
                                        painter.rect_filled(sr, CornerRadius::ZERO, col);
                                        painter.rect_stroke(
                                            sr,
                                            CornerRadius::ZERO,
                                            if selected {
                                                Stroke::new(2.2, Color32::from_rgb(38, 100, 235))
                                            } else {
                                                Stroke::new(1.0, Color32::from_rgb(220, 38, 38))
                                            },
                                            StrokeKind::Inside,
                                        );
                                        if selected {
                                            for hp in [
                                                sr.left_top(),
                                                sr.right_top(),
                                                sr.left_bottom(),
                                                sr.right_bottom(),
                                            ] {
                                                let hr = Rect::from_center_size(hp, Vec2::splat(8.0));
                                                painter.rect_filled(hr, CornerRadius::ZERO, Color32::WHITE);
                                                painter.rect_stroke(
                                                    hr,
                                                    CornerRadius::ZERO,
                                                    Stroke::new(1.5, Color32::from_rgb(38, 100, 235)),
                                                    StrokeKind::Inside,
                                                );
                                            }
                                        }
                                    }

                                    // Active crop overlay (ONLY when user drew or already applied a crop!)
                                    if self.tool == ActiveTool::Crop {
                                        if let Some(c) = self.active_crop_for_page(page_idx) {
                                            let cr_rect = pdf_to_screen(c);
                                            let dim = Color32::from_rgba_unmultiplied(0, 0, 0, 128);
                                            painter.rect_filled(
                                                Rect::from_min_max(rect.min, Pos2::new(rect.max.x, cr_rect.min.y)),
                                                CornerRadius::ZERO,
                                                dim,
                                            );
                                            painter.rect_filled(
                                                Rect::from_min_max(Pos2::new(rect.min.x, cr_rect.max.y), rect.max),
                                                CornerRadius::ZERO,
                                                dim,
                                            );
                                            painter.rect_filled(
                                                Rect::from_min_max(Pos2::new(rect.min.x, cr_rect.min.y), Pos2::new(cr_rect.min.x, cr_rect.max.y)),
                                                CornerRadius::ZERO,
                                                dim,
                                            );
                                            painter.rect_filled(
                                                Rect::from_min_max(Pos2::new(cr_rect.max.x, cr_rect.min.y), Pos2::new(rect.max.x, cr_rect.max.y)),
                                                CornerRadius::ZERO,
                                                dim,
                                            );
                                            painter.rect_stroke(
                                                cr_rect,
                                                CornerRadius::ZERO,
                                                Stroke::new(2.0, Color32::from_rgb(240, 68, 68)),
                                                StrokeKind::Inside,
                                            );
                                            for hp in [
                                                cr_rect.left_top(),
                                                cr_rect.right_top(),
                                                cr_rect.left_bottom(),
                                                cr_rect.right_bottom(),
                                            ] {
                                                let hr = Rect::from_center_size(hp, Vec2::splat(10.0));
                                                painter.rect_filled(hr, CornerRadius::ZERO, Color32::WHITE);
                                                painter.rect_stroke(
                                                    hr,
                                                    CornerRadius::ZERO,
                                                    Stroke::new(2.0, Color32::from_rgb(240, 68, 68)),
                                                    StrokeKind::Inside,
                                                );
                                            }
                                        }
                                    }

                                    // Live preview drag rect
                                    if let Some(op) = self.drag_op {
                                        match op {
                                            DragOp::DrawNew { page, start, curr } if page == page_idx => {
                                                let pr = Rect::from_two_pos(start, curr);
                                                let c = rgb_f32_to_color32(self.active_color)
                                                    .gamma_multiply(0.55);
                                                painter.rect_filled(pr, CornerRadius::ZERO, c);
                                                painter.rect_stroke(
                                                    pr,
                                                    CornerRadius::ZERO,
                                                    Stroke::new(1.5, Color32::from_rgb(38, 100, 235)),
                                                    StrokeKind::Inside,
                                                );
                                            }
                                            DragOp::CropNew { page, start, curr } if page == page_idx => {
                                                let pr = Rect::from_two_pos(start, curr);
                                                painter.rect_filled(
                                                    pr,
                                                    CornerRadius::ZERO,
                                                    Color32::from_rgba_unmultiplied(59, 130, 246, 40),
                                                );
                                                painter.rect_stroke(
                                                    pr,
                                                    CornerRadius::ZERO,
                                                    Stroke::new(2.0, Color32::from_rgb(240, 68, 68)),
                                                    StrokeKind::Inside,
                                                );
                                            }
                                            _ => {}
                                        }
                                    }

                                    // Pointer interaction for Redact & Crop
                                    if resp.hovered() {
                                        if self.tool == ActiveTool::Redact || self.tool == ActiveTool::Crop {
                                            ctx.set_cursor_icon(CursorIcon::Crosshair);
                                        }
                                    }
                                    if resp.drag_started() {
                                        if let Some(ptr) = resp.interact_pointer_pos() {
                                            self.current_page = page_idx;
                                            match self.tool {
                                                ActiveTool::Redact => {
                                                    let hit_corner = self.selected_redaction.and_then(|idx| {
                                                        let r = self.redactions.get(idx)?;
                                                        if r.page_index != page_idx {
                                                            return None;
                                                        }
                                                        let sr = pdf_to_screen(r.rect);
                                                        for (c, hp) in [
                                                            (Corner::TopLeft, sr.left_top()),
                                                            (Corner::TopRight, sr.right_top()),
                                                            (Corner::BottomLeft, sr.left_bottom()),
                                                            (Corner::BottomRight, sr.right_bottom()),
                                                        ] {
                                                            if (ptr - hp).length() <= 10.0 {
                                                                return Some((idx, c));
                                                            }
                                                        }
                                                        None
                                                    });
                                                    if let Some((idx, corner)) = hit_corner {
                                                        self.drag_snap = Some(self.take_snapshot());
                                                        self.drag_op = Some(DragOp::Resize {
                                                            idx,
                                                            page: page_idx,
                                                            corner,
                                                            start_ptr: ptr,
                                                            orig: self.redactions[idx].rect,
                                                            page_w: pw_pdf,
                                                            page_h: ph_pdf,
                                                        });
                                                    } else if let Some((idx, orig, col)) = self
                                                        .redactions
                                                        .iter()
                                                        .enumerate()
                                                        .rev()
                                                        .find(|(_, r)| {
                                                            r.page_index == page_idx
                                                                && pdf_to_screen(r.rect).contains(ptr)
                                                        })
                                                        .map(|(i, r)| (i, r.rect, r.color))
                                                    {
                                                        self.selected_redaction = Some(idx);
                                                        self.active_color = col;
                                                        self.drag_snap = Some(self.take_snapshot());
                                                        self.drag_op = Some(DragOp::Move {
                                                            idx,
                                                            page: page_idx,
                                                            start_ptr: ptr,
                                                            orig,
                                                            page_w: pw_pdf,
                                                            page_h: ph_pdf,
                                                        });
                                                    } else {
                                                        self.selected_redaction = None;
                                                        self.drag_op = Some(DragOp::DrawNew {
                                                            page: page_idx,
                                                            start: ptr,
                                                            curr: ptr,
                                                        });
                                                    }
                                                }
                                                ActiveTool::Crop => {
                                                    let cur_crop = self.active_crop_for_page(page_idx);
                                                    if let Some(orig) = cur_crop {
                                                        let sr = pdf_to_screen(orig);
                                                        let mut corner_hit = None;
                                                        for (c, hp) in [
                                                            (Corner::TopLeft, sr.left_top()),
                                                            (Corner::TopRight, sr.right_top()),
                                                            (Corner::BottomLeft, sr.left_bottom()),
                                                            (Corner::BottomRight, sr.right_bottom()),
                                                        ] {
                                                            if (ptr - hp).length() <= 11.0 {
                                                                corner_hit = Some(c);
                                                                break;
                                                            }
                                                        }
                                                        if let Some(corner) = corner_hit {
                                                            self.drag_op = Some(DragOp::CropResize {
                                                                page: page_idx,
                                                                corner,
                                                                start_ptr: ptr,
                                                                orig,
                                                                page_w: pw_pdf,
                                                                page_h: ph_pdf,
                                                            });
                                                        } else if sr.contains(ptr) {
                                                            self.drag_op = Some(DragOp::CropMove {
                                                                page: page_idx,
                                                                start_ptr: ptr,
                                                                orig,
                                                                page_w: pw_pdf,
                                                                page_h: ph_pdf,
                                                            });
                                                        } else {
                                                            self.drag_op = Some(DragOp::CropNew {
                                                                page: page_idx,
                                                                start: ptr,
                                                                curr: ptr,
                                                            });
                                                        }
                                                    } else {
                                                        self.drag_op = Some(DragOp::CropNew {
                                                            page: page_idx,
                                                            start: ptr,
                                                            curr: ptr,
                                                        });
                                                    }
                                                }
                                                _ => {}
                                            }
                                        }
                                    }
                                    if resp.dragged() {
                                        if let (Some(op), Some(ptr)) =
                                            (self.drag_op, resp.interact_pointer_pos())
                                        {
                                            match op {
                                                DragOp::DrawNew { page, start, .. }
                                                    if page == page_idx =>
                                                {
                                                    self.drag_op = Some(DragOp::DrawNew {
                                                        page,
                                                        start,
                                                        curr: ptr,
                                                    });
                                                }
                                                DragOp::CropNew { page, start, .. }
                                                    if page == page_idx =>
                                                {
                                                    self.drag_op = Some(DragOp::CropNew {
                                                        page,
                                                        start,
                                                        curr: ptr,
                                                    });
                                                }
                                                DragOp::Move {
                                                    idx,
                                                    page,
                                                    start_ptr,
                                                    orig,
                                                    page_w,
                                                    page_h,
                                                } if page == page_idx => {
                                                    let n = orig.normalized();
                                                    let w = n.width();
                                                    let h = n.height();
                                                    let nx = (n.x0 + (ptr.x - start_ptr.x) / z)
                                                        .clamp(0.0, (page_w - w).max(0.0));
                                                    let ny = (n.y0 + (ptr.y - start_ptr.y) / z)
                                                        .clamp(0.0, (page_h - h).max(0.0));
                                                    if let Some(r) = self.redactions.get_mut(idx) {
                                                        r.rect = PdfRect {
                                                            x0: nx,
                                                            y0: ny,
                                                            x1: nx + w,
                                                            y1: ny + h,
                                                        };
                                                    }
                                                }
                                                DragOp::Resize {
                                                    idx,
                                                    page,
                                                    corner,
                                                    start_ptr,
                                                    orig,
                                                    page_w,
                                                    page_h,
                                                } if page == page_idx => {
                                                    let nr = resize_rect(
                                                        orig,
                                                        corner,
                                                        (ptr.x - start_ptr.x) / z,
                                                        (ptr.y - start_ptr.y) / z,
                                                        page_w,
                                                        page_h,
                                                        4.0,
                                                    );
                                                    if let Some(r) = self.redactions.get_mut(idx) {
                                                        r.rect = nr;
                                                    }
                                                }
                                                DragOp::CropMove {
                                                    page,
                                                    start_ptr,
                                                    orig,
                                                    page_w,
                                                    page_h,
                                                } if page == page_idx => {
                                                    let n = orig.normalized();
                                                    let w = n.width();
                                                    let h = n.height();
                                                    let nx = (n.x0 + (ptr.x - start_ptr.x) / z)
                                                        .clamp(0.0, (page_w - w).max(0.0));
                                                    let ny = (n.y0 + (ptr.y - start_ptr.y) / z)
                                                        .clamp(0.0, (page_h - h).max(0.0));
                                                    self.set_active_crop_for_page(
                                                        page_idx,
                                                        PdfRect {
                                                            x0: nx,
                                                            y0: ny,
                                                            x1: nx + w,
                                                            y1: ny + h,
                                                        },
                                                    );
                                                }
                                                DragOp::CropResize {
                                                    page,
                                                    corner,
                                                    start_ptr,
                                                    orig,
                                                    page_w,
                                                    page_h,
                                                } if page == page_idx => {
                                                    let nr = resize_rect(
                                                        orig,
                                                        corner,
                                                        (ptr.x - start_ptr.x) / z,
                                                        (ptr.y - start_ptr.y) / z,
                                                        page_w,
                                                        page_h,
                                                        12.0,
                                                    );
                                                    self.set_active_crop_for_page(page_idx, nr);
                                                }
                                                _ => {}
                                            }
                                        }
                                    }
                                    if resp.drag_stopped() {
                                        if let Some(op) = self.drag_op.take() {
                                            match op {
                                                DragOp::DrawNew { page, start, curr }
                                                    if page == page_idx =>
                                                {
                                                    if (curr.x - start.x).abs() >= 6.0
                                                        && (curr.y - start.y).abs() >= 6.0
                                                    {
                                                        self.record_undo();
                                                        let pr = PdfRect {
                                                            x0: (start.x.min(curr.x) - rect.min.x) / z + ox,
                                                            y0: (start.y.min(curr.y) - rect.min.y) / z + oy,
                                                            x1: (start.x.max(curr.x) - rect.min.x) / z + ox,
                                                            y1: (start.y.max(curr.y) - rect.min.y) / z + oy,
                                                        };
                                                        let mut item = PendingRedaction::new(
                                                            page_idx,
                                                            pr,
                                                            "REDACTED".to_string(),
                                                            None,
                                                        );
                                                        item.color = self.active_color;
                                                        self.redactions.push(item);
                                                        self.selected_redaction =
                                                            Some(self.redactions.len() - 1);
                                                    }
                                                }
                                                DragOp::CropNew { page, start, curr }
                                                    if page == page_idx =>
                                                {
                                                    if (curr.x - start.x).abs() >= 6.0
                                                        && (curr.y - start.y).abs() >= 6.0
                                                    {
                                                        let pr = PdfRect {
                                                            x0: ((start.x.min(curr.x) - rect.min.x) / z)
                                                                .clamp(0.0, pw_pdf),
                                                            y0: ((start.y.min(curr.y) - rect.min.y) / z)
                                                                .clamp(0.0, ph_pdf),
                                                            x1: ((start.x.max(curr.x) - rect.min.x) / z)
                                                                .clamp(0.0, pw_pdf),
                                                            y1: ((start.y.max(curr.y) - rect.min.y) / z)
                                                                .clamp(0.0, ph_pdf),
                                                        };
                                                        self.set_active_crop_for_page(page_idx, pr);
                                                    }
                                                }
                                                DragOp::Move { idx, orig, .. }
                                                | DragOp::Resize { idx, orig, .. } => {
                                                    let moved = self
                                                        .redactions
                                                        .get(idx)
                                                        .is_some_and(|r| r.rect != orig);
                                                    if let Some(snap) = self.drag_snap.take() {
                                                        if moved {
                                                            self.push_undo_snapshot(snap);
                                                        }
                                                    }
                                                }
                                                _ => {
                                                    self.drag_snap = None;
                                                }
                                            }
                                        }
                                    }

                                    ui.add_space(18.0);
                                }

                                if scroll_target.is_none() && self.drag_op.is_none() {
                                    self.current_page = best_page;
                                }
                            });
                        });
                }

                // Floating non-overlapping toast inside CentralPanel (above bottom bar!)
                if let Some(t) = &self.toast {
                    let msg = t.message.clone();
                    let offer = t.offer_export;
                    egui::Area::new(egui::Id::unique("redak_toast"))
                        .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -14.0))
                        .show(&ctx, |ui| {
                            Frame::default()
                                .fill(Color32::from_rgba_unmultiplied(28, 30, 36, 235))
                                .corner_radius(CornerRadius::same(18))
                                .inner_margin(Margin::symmetric(16, 8))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(msg).color(Color32::WHITE));
                                        if offer && ui.button("Export").clicked() {
                                            self.toast = None;
                                            self.trigger_export();
                                        }
                                    });
                                });
                        });
                }
            });

        // --- Persistent Open Password Prompt ---
        if let Some(mut prompt) = self.password_prompt.take() {
            let mut keep = true;
            egui::Window::new("Password")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(&ctx, |ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut prompt.input)
                            .password(true)
                            .hint_text("Enter password"),
                    );
                    if prompt.focus_input {
                        resp.request_focus();
                        prompt.focus_input = false;
                    }
                    if let Some(err) = &prompt.error {
                        ui.label(RichText::new(err).color(Color32::from_rgb(220, 38, 38)));
                    }
                    let submit = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            keep = false;
                        }
                        if ui.button("Unlock").clicked() || submit {
                            match self.engine.open_file(&prompt.path, Some(&prompt.input)) {
                                Ok(_) => {
                                    self.reset_doc_state();
                                    keep = false;
                                }
                                Err(RedakError::InvalidPassword)
                                | Err(RedakError::PasswordRequired) => {
                                    prompt.error = Some("Incorrect password".to_string());
                                    prompt.input.clear();
                                    prompt.focus_input = true;
                                }
                                Err(e) => {
                                    self.show_toast(e.to_string(), 3, false);
                                    keep = false;
                                }
                            }
                        }
                    });
                });
            if keep {
                self.password_prompt = Some(prompt);
            }
        }

        // --- Set / Remove PDF Password Dialog ---
        if let Some(mut dlg) = self.set_password_dialog.take() {
            let mut keep = true;
            let is_protected = self.engine.is_password_protected();
            egui::Window::new("PDF Password")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(&ctx, |ui| {
                    ui.label(if is_protected {
                        "Status: Protected"
                    } else {
                        "Status: Unprotected"
                    });
                    let r1 = ui.add(
                        egui::TextEdit::singleline(&mut dlg.new_pw)
                            .password(true)
                            .hint_text("New password"),
                    );
                    if dlg.focus_input {
                        r1.request_focus();
                        dlg.focus_input = false;
                    }
                    let _r2 = ui.add(
                        egui::TextEdit::singleline(&mut dlg.confirm_pw)
                            .password(true)
                            .hint_text("Confirm password"),
                    );
                    if let Some(err) = &dlg.error {
                        ui.label(RichText::new(err).color(Color32::from_rgb(220, 38, 38)));
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            keep = false;
                        }
                        if is_protected && ui.button("Remove Password").clicked() {
                            self.engine.set_output_password(None);
                            self.show_toast("Password removed — save with Export", 5, true);
                            keep = false;
                        }
                        if ui.button("Set Password").clicked() {
                            if dlg.new_pw.is_empty() {
                                dlg.error = Some("Enter a password".to_string());
                            } else if dlg.new_pw != dlg.confirm_pw {
                                dlg.error = Some("Passwords do not match".to_string());
                                dlg.confirm_pw.clear();
                            } else {
                                self.engine.set_output_password(Some(dlg.new_pw.clone()));
                                self.show_toast("Password set — save with Export", 5, true);
                                keep = false;
                            }
                        }
                    });
                });
            if keep {
                self.set_password_dialog = Some(dlg);
            }
        }

        // --- Leak Audit Dialog ---
        if let Some(report) = self.audit_report.take() {
            let mut keep = true;
            let heading = if report.passed() {
                "Leak Audit Passed"
            } else {
                "Potential Leak Detected"
            };
            egui::Window::new(heading)
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(&ctx, |ui| {
                    ui.label(&report.output_file_name);
                    ui.label(format!(
                        "Leaks: {} / {}",
                        report.leaks_found.len(),
                        report.total_strings_checked
                    ));
                    ui.label(format!("Metadata keys: {}", report.remaining_metadata.len()));
                    ui.label(format!(
                        "XMP: {}",
                        if report.remaining_xmp {
                            "Present"
                        } else {
                            "Stripped"
                        }
                    ));
                    ui.label(format!("Annotations: {}", report.remaining_annotations));
                    ui.label(format!(
                        "Password: {}",
                        if report.encrypted { "AES-256" } else { "None" }
                    ));
                    if ui.button("Done").clicked() {
                        keep = false;
                    }
                });
            if keep {
                self.audit_report = Some(report);
            }
        }
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Redak")
            .with_inner_size([1240.0, 840.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Redak",
        options,
        Box::new(|_cc| Ok(Box::new(RedakWinApp::default()))),
    )
}

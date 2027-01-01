use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use mupdf::pdf::document::{Encryption, PdfDocument};
use mupdf::pdf::{PdfAnnotationType, PdfObject, PdfRedactOptions, PdfWriteOptions};
use mupdf::{Colorspace, Document, Matrix, MetadataName, Rect, TextPageFlags};
use regex::Regex;
use thiserror::Error;

use crate::presets::{all_presets, PiiPreset};

#[derive(Debug, Error)]
pub enum RedakError {
    #[error("No document loaded")]
    NoDocument,
    #[error("Password required")]
    PasswordRequired,
    #[error("Incorrect password")]
    InvalidPassword,
    #[error("Invalid page index: {0}")]
    InvalidPage(usize),
    #[error("Invalid regex: {0}")]
    InvalidRegex(#[from] regex::Error),
    #[error("PDF error: {0}")]
    Pdf(#[from] mupdf::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PdfRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl PdfRect {
    pub fn normalized(self) -> Self {
        Self {
            x0: self.x0.min(self.x1),
            y0: self.y0.min(self.y1),
            x1: self.x0.max(self.x1),
            y1: self.y0.max(self.y1),
        }
    }

    pub fn width(self) -> f32 {
        (self.x1 - self.x0).abs()
    }

    pub fn height(self) -> f32 {
        (self.y1 - self.y0).abs()
    }

    pub fn to_mupdf(self) -> Rect {
        let n = self.normalized();
        Rect::new(n.x0, n.y0, n.x1, n.y1)
    }
}

#[derive(Debug, Clone)]
pub struct PageInfo {
    pub index: usize,
    pub width: f32,
    pub height: f32,
    pub rotation: i32,
}

#[derive(Debug, Clone)]
pub struct DocumentSummary {
    pub file_name: String,
    pub file_size_bytes: usize,
    pub page_count: usize,
    pub metadata: HashMap<String, String>,
    pub has_xmp: bool,
    pub annotation_count: usize,
}

#[derive(Debug, Clone)]
pub struct PageImage {
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    /// Tightly packed RGBA bytes (compatible with Cairo / GDK)
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct PendingRedaction {
    pub page_index: usize,
    pub rect: PdfRect,
    pub label: String,
    pub matched_text: Option<String>,
    /// RGB fill color in 0.0..=1.0 (default black `[0.0, 0.0, 0.0]`)
    pub color: [f32; 3],
}

impl PendingRedaction {
    pub fn new(
        page_index: usize,
        rect: PdfRect,
        label: String,
        matched_text: Option<String>,
    ) -> Self {
        Self {
            page_index,
            rect,
            label,
            matched_text,
            color: [0.0, 0.0, 0.0],
        }
    }
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub page_index: usize,
    pub rect: PdfRect,
    pub text: String,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub rasterize: bool,
    pub rasterize_dpi: f32,
    pub strip_metadata: bool,
    pub strip_annotations: bool,
    pub strip_outlines: bool,
    /// Optional override for output PDF encryption password (AES-256).
    /// When `None`, falls back to `RedakEngine::output_password()`.
    pub encrypt_password: Option<String>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            rasterize: false,
            rasterize_dpi: 200.0,
            strip_metadata: true,
            strip_annotations: true,
            strip_outlines: true,
            encrypt_password: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LeakItem {
    pub page_index: usize,
    pub needle: String,
}

#[derive(Debug, Clone)]
pub struct AuditReport {
    pub output_file_name: String,
    pub input_size_bytes: usize,
    pub output_size_bytes: usize,
    pub redaction_count: usize,
    pub rasterized: bool,
    pub total_strings_checked: usize,
    pub leaks_found: Vec<LeakItem>,
    pub remaining_metadata: HashMap<String, String>,
    pub remaining_xmp: bool,
    pub remaining_annotations: usize,
    pub encrypted: bool,
    pub elapsed_ms: u128,
}

impl AuditReport {
    pub fn passed(&self) -> bool {
        self.leaks_found.is_empty()
    }
}

const META_KEYS: &[(&str, MetadataName)] = &[
    ("Title", MetadataName::Title),
    ("Author", MetadataName::Author),
    ("Subject", MetadataName::Subject),
    ("Keywords", MetadataName::Keywords),
    ("Creator", MetadataName::Creator),
    ("Producer", MetadataName::Producer),
    ("CreationDate", MetadataName::CreationDate),
    ("ModDate", MetadataName::ModDate),
];

/// Pure UI-free Rust PDF engine (redaction, crop, rotate, PII scan, audit).
/// Reuse directly from GTK4, Windows UI, macOS UI, or CLI.
pub struct RedakEngine {
    doc: Option<PdfDocument>,
    source_bytes: Option<Vec<u8>>,
    file_name: String,
    password: Option<String>,
    /// True if the source file had an `/Encrypt` dictionary (user or owner password).
    source_encrypted: bool,
    /// Desired password for the exported PDF (`Some(pw)` = AES-256 encrypt, `None` = no password).
    output_password: Option<String>,
    /// Maps visible page index -> original page index in `doc`/`source_bytes`.
    page_order: Vec<usize>,
    /// Keyed by original page index.
    pending_crops: HashMap<usize, PdfRect>,
    /// Keyed by original page index.
    pending_rotations: HashMap<usize, i32>,
}

impl Default for RedakEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl RedakEngine {
    pub fn new() -> Self {
        Self {
            doc: None,
            source_bytes: None,
            file_name: String::new(),
            password: None,
            source_encrypted: false,
            output_password: None,
            page_order: Vec::new(),
            pending_crops: HashMap::new(),
            pending_rotations: HashMap::new(),
        }
    }

    pub fn open_file(&mut self, path: &Path, password: Option<&str>) -> Result<DocumentSummary, RedakError> {
        let bytes = std::fs::read(path)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document.pdf".to_string());
        self.open_bytes(bytes, name, password)
    }

    pub fn open_bytes(
        &mut self,
        bytes: Vec<u8>,
        file_name: String,
        password: Option<&str>,
    ) -> Result<DocumentSummary, RedakError> {
        let mut base_doc = Document::from_bytes(&bytes, "application/pdf")?;
        if base_doc.needs_password()? {
            let pw = password.unwrap_or("");
            if !base_doc.authenticate(pw)? {
                return if password.is_some() {
                    Err(RedakError::InvalidPassword)
                } else {
                    Err(RedakError::PasswordRequired)
                };
            }
        }
        let pdf = PdfDocument::try_from(base_doc)?;
        let has_encrypt = pdf
            .trailer()
            .ok()
            .and_then(|t| t.get_dict("Encrypt").ok().flatten())
            .is_some_and(|o| !o.is_null().unwrap_or(true));
        let summary = Self::inspect_pdf(&pdf, bytes.len(), &file_name)?;
        self.doc = Some(pdf);
        self.source_bytes = Some(bytes);
        self.file_name = file_name;
        self.password = password.map(|s| s.to_string());
        self.source_encrypted = has_encrypt;
        self.output_password = password.filter(|s| !s.is_empty()).map(|s| s.to_string());
        self.page_order = (0..summary.page_count).collect();
        self.pending_crops.clear();
        self.pending_rotations.clear();
        Ok(summary)
    }

    pub fn open_sample(&mut self) -> Result<DocumentSummary, RedakError> {
        let bytes = generate_sample_pdf_bytes();
        self.open_bytes(bytes, "sample-confidential-report.pdf".to_string(), None)
    }

    pub fn close(&mut self) {
        self.doc = None;
        self.source_bytes = None;
        self.file_name.clear();
        self.password = None;
        self.source_encrypted = false;
        self.output_password = None;
        self.page_order.clear();
        self.pending_crops.clear();
        self.pending_rotations.clear();
    }

    pub fn is_loaded(&self) -> bool {
        self.doc.is_some()
    }

    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    pub fn set_output_password(&mut self, password: Option<String>) {
        self.output_password = password.filter(|s| !s.is_empty());
        // If user explicitly removes password, mark source_encrypted cleared for UI display
        if self.output_password.is_none() {
            self.source_encrypted = false;
        }
    }

    pub fn is_password_protected(&self) -> bool {
        self.output_password.is_some() || self.source_encrypted
    }

    pub fn has_output_password(&self) -> bool {
        self.output_password.is_some()
    }

    pub fn page_count(&self) -> usize {
        if self.doc.is_none() {
            0
        } else {
            self.page_order.len()
        }
    }

    fn orig_index(&self, view_index: usize) -> Option<usize> {
        self.page_order.get(view_index).copied()
    }

    /// Returns the original 1-based page number corresponding to `view_index`.
    pub fn orig_page_number(&self, view_index: usize) -> Option<usize> {
        self.orig_index(view_index).map(|i| i + 1)
    }

    /// Removes the visible page at `view_index` (non-destructive until export; fully undoable).
    /// Returns `false` if only one page remains or index is out of range.
    pub fn delete_page(&mut self, view_index: usize) -> bool {
        if self.page_order.len() <= 1 || view_index >= self.page_order.len() {
            return false;
        }
        self.page_order.remove(view_index);
        true
    }

    pub fn page_order_snapshot(&self) -> Vec<usize> {
        self.page_order.clone()
    }

    pub fn page_info(&self, page_index: usize) -> Result<PageInfo, RedakError> {
        let doc = self.doc.as_ref().ok_or(RedakError::NoDocument)?;
        let orig = self
            .orig_index(page_index)
            .ok_or(RedakError::InvalidPage(page_index))?;
        let page = doc.load_pdf_page(orig as i32)?;
        let bounds = page.bounds()?;
        let rot = page.rotation().unwrap_or(0).rem_euclid(360);
        Ok(PageInfo {
            index: page_index,
            width: bounds.width(),
            height: bounds.height(),
            rotation: rot,
        })
    }

    pub fn render_page(&self, page_index: usize, scale: f32) -> Result<PageImage, RedakError> {
        let doc = self.doc.as_ref().ok_or(RedakError::NoDocument)?;
        let orig = self
            .orig_index(page_index)
            .ok_or(RedakError::InvalidPage(page_index))?;
        let page = doc.load_pdf_page(orig as i32)?;
        let ctm = Matrix::new_scale(scale, scale);
        let cs = Colorspace::device_rgb();
        // Render opaque onto white paper (alpha = false) so dark themes never bleed through.
        let pixmap = page.to_pixmap(&ctm, &cs, false, true)?;
        let w = pixmap.width() as i32;
        let h = pixmap.height() as i32;
        let src_stride = pixmap.stride() as usize;
        let src = pixmap.samples();
        let stride = w * 4;
        let mut rgba = Vec::with_capacity((stride * h) as usize);
        for y in 0..h as usize {
            let row = &src[y * src_stride..];
            for x in 0..w as usize {
                let i = x * 3;
                rgba.push(row[i]);
                rgba.push(row[i + 1]);
                rgba.push(row[i + 2]);
                rgba.push(255);
            }
        }
        Ok(PageImage {
            width: w,
            height: h,
            stride,
            rgba,
        })
    }

    pub fn set_page_rotation(&mut self, pages: &[usize], delta_degrees: i32) {
        for &p in pages {
            let Some(orig) = self.orig_index(p) else {
                continue;
            };
            let entry = self.pending_rotations.entry(orig).or_insert(0);
            *entry = (*entry + delta_degrees).rem_euclid(360);
            if *entry == 0 {
                self.pending_rotations.remove(&orig);
            }
            if let Some(doc) = self.doc.as_ref() {
                if let Ok(mut page) = doc.load_pdf_page(orig as i32) {
                    let cur = page.rotation().unwrap_or(0);
                    let next = (cur + delta_degrees).rem_euclid(360);
                    let _ = page.set_rotation(next);
                }
            }
        }
    }

    pub fn reset_rotations(&mut self, pages: &[usize]) {
        for &p in pages {
            let Some(orig) = self.orig_index(p) else {
                continue;
            };
            if let Some(delta) = self.pending_rotations.remove(&orig) {
                if let Some(doc) = self.doc.as_ref() {
                    if let Ok(mut page) = doc.load_pdf_page(orig as i32) {
                        let cur = page.rotation().unwrap_or(0);
                        let orig_rot = (cur - delta).rem_euclid(360);
                        let _ = page.set_rotation(orig_rot);
                    }
                }
            }
        }
    }

    pub fn set_page_crop(&mut self, page_index: usize, rect: PdfRect) {
        if let Some(orig) = self.orig_index(page_index) {
            self.pending_crops.insert(orig, rect.normalized());
        }
    }

    pub fn pending_crop(&self, page_index: usize) -> Option<PdfRect> {
        let orig = self.orig_index(page_index)?;
        self.pending_crops.get(&orig).copied()
    }

    /// Pending crops keyed by **visible** page index (for Crop mode UI).
    pub fn pending_view_crops_snapshot(&self) -> HashMap<usize, PdfRect> {
        self.page_order
            .iter()
            .enumerate()
            .filter_map(|(view, orig)| self.pending_crops.get(orig).copied().map(|r| (view, r)))
            .collect()
    }

    /// Raw pending crops keyed by **original** page index (for Undo/Redo snapshots).
    pub fn pending_crops_snapshot(&self) -> HashMap<usize, PdfRect> {
        self.pending_crops.clone()
    }

    pub fn page_rotations_snapshot(&self) -> Vec<i32> {
        let Some(doc) = self.doc.as_ref() else {
            return Vec::new();
        };
        let count = doc.page_count().unwrap_or(0) as usize;
        (0..count)
            .map(|i| {
                doc.load_pdf_page(i as i32)
                    .ok()
                    .and_then(|p| p.rotation().ok())
                    .map(|r| r.rem_euclid(360))
                    .unwrap_or(0)
            })
            .collect()
    }

    /// Restores exact page order, pending crops, and page rotations (used by Undo/Redo).
    pub fn restore_edits(
        &mut self,
        page_order: Vec<usize>,
        crops: HashMap<usize, PdfRect>,
        target_rotations: &[i32],
    ) {
        self.page_order = page_order;
        self.pending_crops = crops;
        if let Some(doc) = self.doc.as_ref() {
            for (orig, &target) in target_rotations.iter().enumerate() {
                let target_norm = target.rem_euclid(360);
                if let Ok(mut page) = doc.load_pdf_page(orig as i32) {
                    let cur = page.rotation().unwrap_or(0).rem_euclid(360);
                    let delta = (target_norm - cur).rem_euclid(360);
                    if delta != 0 {
                        let _ = page.set_rotation(target_norm);
                        let entry = self.pending_rotations.entry(orig).or_insert(0);
                        *entry = (*entry + delta).rem_euclid(360);
                        if *entry == 0 {
                            self.pending_rotations.remove(&orig);
                        }
                    }
                }
            }
        }
    }

    pub fn reset_crops(&mut self, pages: &[usize]) {
        for &p in pages {
            if let Some(orig) = self.orig_index(p) {
                self.pending_crops.remove(&orig);
            }
        }
    }

    pub fn search_preset(&self, preset_id: &str) -> Result<Vec<SearchHit>, RedakError> {
        let preset = all_presets()
            .into_iter()
            .find(|p| p.id == preset_id)
            .ok_or_else(|| RedakError::InvalidRegex(regex::Error::Syntax("unknown preset".into())))?;
        let re = preset.compile()?;
        self.search_with_regex(&re, preset.label, Some(&preset))
    }

    pub fn search_custom(
        &self,
        query: &str,
        is_regex: bool,
        case_sensitive: bool,
    ) -> Result<Vec<SearchHit>, RedakError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let body = if is_regex {
            trimmed.to_string()
        } else {
            regex::escape(trimmed)
        };
        let pattern = if case_sensitive {
            body
        } else {
            format!("(?i){body}")
        };
        let re = Regex::new(&pattern)?;
        self.search_with_regex(&re, "REDACTED", None)
    }

    fn search_with_regex(
        &self,
        re: &Regex,
        label: &str,
        preset: Option<&PiiPreset>,
    ) -> Result<Vec<SearchHit>, RedakError> {
        let doc = self.doc.as_ref().ok_or(RedakError::NoDocument)?;
        let mut hits = Vec::new();

        for (page_index, &orig_index) in self.page_order.iter().enumerate() {
            let page = doc.load_page(orig_index as i32)?;
            let tp = page.to_text_page(TextPageFlags::PRESERVE_WHITESPACE)?;
            for block in tp.blocks() {
                for line in block.lines() {
                    let chars: Vec<_> = line.chars().collect();
                    let mut line_str = String::new();
                    let mut char_ranges: Vec<(usize, usize, Rect)> = Vec::with_capacity(chars.len());
                    for ch in &chars {
                        let start = line_str.len();
                        if let Some(c) = ch.char() {
                            line_str.push(c);
                            let end = line_str.len();
                            let q = ch.quad();
                            let r = Rect::new(
                                q.ul.x.min(q.ur.x).min(q.ll.x).min(q.lr.x),
                                q.ul.y.min(q.ur.y).min(q.ll.y).min(q.lr.y),
                                q.ul.x.max(q.ur.x).max(q.ll.x).max(q.lr.x),
                                q.ul.y.max(q.ur.y).max(q.ll.y).max(q.lr.y),
                            );
                            char_ranges.push((start, end, r));
                        }
                    }

                    for m in re.find_iter(&line_str) {
                        if let Some(p) = preset {
                            if !p.validate(&line_str, m.start(), m.end()) {
                                continue;
                            }
                        }
                        let mut x0 = f32::INFINITY;
                        let mut y0 = f32::INFINITY;
                        let mut x1 = f32::NEG_INFINITY;
                        let mut y1 = f32::NEG_INFINITY;
                        for &(cs, ce, r) in &char_ranges {
                            if ce > m.start() && cs < m.end() {
                                x0 = x0.min(r.x0);
                                y0 = y0.min(r.y0);
                                x1 = x1.max(r.x1);
                                y1 = y1.max(r.y1);
                            }
                        }
                        if x0.is_finite() && y0.is_finite() {
                            hits.push(SearchHit {
                                page_index,
                                rect: PdfRect {
                                    x0: x0 - 1.0,
                                    y0: y0 - 1.0,
                                    x1: x1 + 1.0,
                                    y1: y1 + 1.0,
                                },
                                text: m.as_str().to_string(),
                                label: label.to_string(),
                            });
                        }
                    }
                }
            }
        }
        Ok(hits)
    }

    /// Burns redactions, crops, rotations, and metadata scrub onto a **private copy**
    /// of the source bytes, writes to `output_path` only after succeeding, and returns
    /// an independent Leak Audit report computed from the saved bytes.
    pub fn export_and_audit(
        &self,
        redactions: &[PendingRedaction],
        options: &ExportOptions,
        output_path: &Path,
    ) -> Result<AuditReport, RedakError> {
        let src = self.source_bytes.as_ref().ok_or(RedakError::NoDocument)?;
        let start = Instant::now();
        let out_name = output_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "output.redacted.pdf".to_string());

        let mut base = Document::from_bytes(src, "application/pdf")?;
        if base.needs_password()? {
            let pw = self.password.as_deref().unwrap_or("");
            if !base.authenticate(pw)? {
                return Err(RedakError::InvalidPassword);
            }
        }
        let mut work = PdfDocument::try_from(base)?;
        let page_count = work.page_count()? as usize;

        // Apply pending rotations FIRST so display coords match redactions & crops
        for (&page_index, &delta) in &self.pending_rotations {
            if delta == 0 || page_index >= page_count {
                continue;
            }
            let mut page = work.load_pdf_page(page_index as i32)?;
            let base_rot = page.rotation().unwrap_or(0);
            let new_rot = (base_rot + delta).rem_euclid(360);
            page.set_rotation(new_rot)?;
        }

        // Group redactions by ORIGINAL page index (view index mapped via page_order)
        let mut by_page: HashMap<usize, Vec<&PendingRedaction>> = HashMap::new();
        for r in redactions {
            if let Some(orig) = self.orig_index(r.page_index) {
                by_page.entry(orig).or_default().push(r);
            }
        }

        // Apply true destructive content-stream redactions, then burn exact user fill colors
        for (page_index, items) in &by_page {
            if *page_index >= page_count {
                continue;
            }
            let mut page = work.load_pdf_page(*page_index as i32)?;
            for item in items {
                let mut annot = page.create_annotation(PdfAnnotationType::Redact)?;
                annot.set_rect(item.rect.to_mupdf())?;
                annot.update()?;
            }
            let opts = PdfRedactOptions::pymupdf_default();
            page.apply_redactions_with_options(opts)?;
            page.update()?;

            // Paint solid fill rectangles in the user's chosen color permanently into the page stream
            if let Some(inv) = page.ctm()?.invert() {
                let _ = page.wrap_contents(&mut work);
                let mut cmd = String::new();
                for item in items {
                    let n = item.rect.normalized();
                    let (ax, ay) = inv.transform_xy(n.x0, n.y0);
                    let (bx, by) = inv.transform_xy(n.x1, n.y1);
                    let x = ax.min(bx);
                    let y = ay.min(by);
                    let w = (ax - bx).abs();
                    let h = (ay - by).abs();
                    let [r, g, b] = item.color;
                    cmd.push_str(&format!(
                        "q {r:.3} {g:.3} {b:.3} rg {x:.2} {y:.2} {w:.2} {h:.2} re f Q\n"
                    ));
                }
                if !cmd.is_empty() {
                    page.insert_contents(&mut work, cmd.as_bytes(), true)?;
                }
            }
        }

        // Apply pending crops (mapped accurately through inverse page CTM for any rotation/MediaBox)
        for (&page_index, &crop) in &self.pending_crops {
            if page_index >= page_count {
                continue;
            }
            let page = work.load_pdf_page(page_index as i32)?;
            let ctm = page.ctm()?;
            let mut obj = page.object();
            if let Some(inv) = ctm.invert() {
                let n = crop.normalized();
                let (ax, ay) = inv.transform_xy(n.x0, n.y0);
                let (bx, by) = inv.transform_xy(n.x1, n.y1);
                let rx0 = ax.min(bx);
                let ry0 = ay.min(by);
                let rx1 = ax.max(bx);
                let ry1 = ay.max(by);
                let mut arr = work.new_array()?;
                arr.array_push(PdfObject::new_real(rx0)?)?;
                arr.array_push(PdfObject::new_real(ry0)?)?;
                arr.array_push(PdfObject::new_real(rx1)?)?;
                arr.array_push(PdfObject::new_real(ry1)?)?;
                let _ = obj.dict_put("CropBox", arr);
            }
        }

        // Scrub metadata, XMP, annotations, outlines, JS
        if options.strip_metadata {
            if let Ok(mut trailer) = work.trailer() {
                let _ = trailer.dict_delete("Info");
                if let Ok(Some(mut root)) = trailer.get_dict("Root") {
                    let _ = root.dict_delete("Metadata");
                    let _ = root.dict_delete("OpenAction");
                    let _ = root.dict_delete("AA");
                }
            }
        }
        if options.strip_outlines {
            let _ = work.delete_outlines();
            if let Ok(trailer) = work.trailer() {
                if let Ok(Some(mut root)) = trailer.get_dict("Root") {
                    let _ = root.dict_delete("Outlines");
                }
            }
        }
        if options.strip_annotations {
            for i in 0..page_count {
                let mut page = work.load_pdf_page(i as i32)?;
                let annots: Vec<_> = page.annotations().collect();
                for a in annots {
                    let _ = page.delete_annotation(a);
                }
                page.update()?;
            }
        }

        // Permanently remove deleted pages (descending order so indices remain valid)
        let keep: std::collections::HashSet<usize> = self.page_order.iter().copied().collect();
        for orig in (0..page_count).rev() {
            if !keep.contains(&orig) {
                let _ = work.delete_page(orig as i32);
            }
        }

        // Non-incremental garbage-collected sanitized write (+ AES-256 encryption or strip encryption)
        let mut write_opts = PdfWriteOptions::default();
        write_opts.set_garbage_level(4);
        write_opts.set_compress(true);
        write_opts.set_sanitize(true);
        let export_pw = options
            .encrypt_password
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(self.output_password.as_deref());
        if let Some(pw) = export_pw {
            write_opts.set_encryption(Encryption::Aes256);
            write_opts.set_user_password(pw);
            write_opts.set_owner_password(pw);
        } else {
            write_opts.set_encryption(Encryption::None);
        }
        work.save_with_options(output_path.to_string_lossy().as_ref(), write_opts)?;

        // Audit the saved file from disk (authenticating with export_pw if encrypted)
        let out_bytes = std::fs::read(output_path)?;
        let mut audit_base = Document::from_bytes(&out_bytes, "application/pdf")?;
        let output_encrypted = audit_base.needs_password()?;
        if output_encrypted {
            if let Some(pw) = export_pw {
                audit_base.authenticate(pw)?;
            }
        }
        let audit_pdf = PdfDocument::try_from(audit_base)?;
        let audit_summary = Self::inspect_pdf(&audit_pdf, out_bytes.len(), &out_name)?;

        let mut page_texts = Vec::with_capacity(audit_summary.page_count);
        for i in 0..audit_summary.page_count {
            let p = audit_pdf.load_page(i as i32)?;
            let text = p.to_text_page(TextPageFlags::empty())?.to_text()?;
            page_texts.push(
                text.to_lowercase()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }

        let mut leaks = Vec::new();
        let mut checked = 0usize;
        for item in redactions {
            if let Some(raw) = &item.matched_text {
                let norm = raw
                    .to_lowercase()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if norm.len() < 3 {
                    continue;
                }
                checked += 1;
                if let Some(hay) = page_texts.get(item.page_index) {
                    if hay.contains(&norm) {
                        leaks.push(LeakItem {
                            page_index: item.page_index,
                            needle: raw.clone(),
                        });
                    }
                }
            }
        }

        Ok(AuditReport {
            output_file_name: out_name,
            input_size_bytes: src.len(),
            output_size_bytes: out_bytes.len(),
            redaction_count: redactions.len(),
            rasterized: options.rasterize,
            total_strings_checked: checked,
            leaks_found: leaks,
            remaining_metadata: audit_summary.metadata,
            remaining_xmp: audit_summary.has_xmp,
            remaining_annotations: audit_summary.annotation_count,
            encrypted: output_encrypted,
            elapsed_ms: start.elapsed().as_millis(),
        })
    }

    fn inspect_pdf(
        pdf: &PdfDocument,
        file_size_bytes: usize,
        file_name: &str,
    ) -> Result<DocumentSummary, RedakError> {
        let page_count = pdf.page_count()? as usize;
        let mut metadata = HashMap::new();
        for &(label, key) in META_KEYS {
            if let Ok(val) = pdf.metadata(key) {
                if !val.trim().is_empty() {
                    metadata.insert(label.to_string(), val);
                }
            }
        }
        let has_xmp = pdf
            .trailer()
            .ok()
            .and_then(|t| t.get_dict("Root").ok().flatten())
            .and_then(|r| r.get_dict("Metadata").ok().flatten())
            .is_some_and(|o| !o.is_null().unwrap_or(true));

        let mut annotation_count = 0usize;
        for i in 0..page_count {
            if let Ok(p) = pdf.load_pdf_page(i as i32) {
                annotation_count += p.annotations().count();
            }
        }

        Ok(DocumentSummary {
            file_name: file_name.to_string(),
            file_size_bytes,
            page_count,
            metadata,
            has_xmp,
            annotation_count,
        })
    }
}

/// Generates a synthetic confidential PDF with fake PII and metadata.
pub fn generate_sample_pdf_bytes() -> Vec<u8> {
    let content = "\
BT /F1 18 Tf 48 740 Td (CONFIDENTIAL INCIDENT REPORT) Tj ET
BT /F1 11 Tf 48 700 Td (Name: Alice M. Carter) Tj ET
BT /F1 11 Tf 48 680 Td (Email: alice.carter@example.com) Tj ET
BT /F1 11 Tf 48 660 Td (Phone: +1 555-234-8910) Tj ET
BT /F1 11 Tf 48 640 Td (SSN: 123-45-6789) Tj ET
BT /F1 11 Tf 48 620 Td (IP: 192.168.42.108) Tj ET
BT /F1 11 Tf 48 600 Td (Card: 4532 0151 1283 0366) Tj ET
BT /F1 11 Tf 48 560 Td (Secret Token: KEY-LIVE-9842-DEMO-ONLY-XZ7) Tj ET
";
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n");
    let objs = [
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
        b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n".to_vec(),
        b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_vec(),
        format!(
            "5 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
            content.len(),
            content
        )
        .into_bytes(),
        b"6 0 obj\n<< /Title (Confidential Demo) /Author (Jane Doe) >>\nendobj\n".to_vec(),
    ];
    let mut offsets = vec![0usize];
    for obj in &objs {
        offsets.push(out.len());
        out.extend_from_slice(obj);
    }
    let xref_pos = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info 6 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn sample_pdf_pii_detection_and_phone_card_boundary() {
        let mut engine = RedakEngine::new();
        let summary = engine.open_sample().expect("open sample pdf");
        assert_eq!(summary.page_count, 1);
        assert_eq!(
            summary.metadata.get("Title").map(String::as_str),
            Some("Confidential Demo")
        );

        let emails = engine.search_preset("email").unwrap();
        assert_eq!(emails.len(), 1);
        assert_eq!(emails[0].text, "alice.carter@example.com");

        let phones = engine.search_preset("phone").unwrap();
        assert_eq!(phones.len(), 1);
        assert_eq!(phones[0].text, "+1 555-234-8910");

        let ssns = engine.search_preset("ssn").unwrap();
        assert_eq!(ssns.len(), 1);
        assert_eq!(ssns[0].text, "123-45-6789");

        let cards = engine.search_preset("credit_card").unwrap();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].text, "4532 0151 1283 0366");

        let ips = engine.search_preset("ipv4").unwrap();
        assert_eq!(ips.len(), 1);
        assert_eq!(ips[0].text, "192.168.42.108");
    }

    #[test]
    fn true_redaction_strips_text_and_metadata_verified_by_pdftotext() {
        let mut engine = RedakEngine::new();
        engine.open_sample().expect("open sample");

        let mut redactions = Vec::new();
        for preset in ["email", "phone", "ssn", "credit_card", "ipv4"] {
            for hit in engine.search_preset(preset).unwrap() {
                redactions.push(PendingRedaction::new(
                    hit.page_index,
                    hit.rect,
                    hit.label,
                    Some(hit.text),
                ));
            }
        }
        for hit in engine
            .search_custom("KEY-LIVE-9842-DEMO-ONLY-XZ7", false, true)
            .unwrap()
        {
            redactions.push(PendingRedaction::new(
                hit.page_index,
                hit.rect,
                hit.label,
                Some(hit.text),
            ));
        }
        assert!(redactions.len() >= 6);

        let out = std::env::temp_dir().join("redak_core_test_redacted.pdf");
        let report = engine
            .export_and_audit(&redactions, &ExportOptions::default(), &out)
            .expect("export and audit");

        assert!(
            report.passed(),
            "leak audit failed: {:?}",
            report.leaks_found
        );
        assert!(
            report.remaining_metadata.is_empty(),
            "metadata left behind: {:?}",
            report.remaining_metadata
        );
        assert!(!report.remaining_xmp);
        assert_eq!(report.remaining_annotations, 0);

        // External independent verification via poppler pdftotext
        if let Ok(output) = Command::new("pdftotext").arg(&out).arg("-").output() {
            assert!(output.status.success());
            let txt = String::from_utf8_lossy(&output.stdout);
            for secret in [
                "alice.carter@example.com",
                "555-234-8910",
                "123-45-6789",
                "4532 0151 1283 0366",
                "192.168.42.108",
                "KEY-LIVE-9842-DEMO-ONLY-XZ7",
            ] {
                assert!(!txt.contains(secret), "pdftotext leaked secret: {secret}\n{txt}");
            }
            assert!(txt.contains("Alice M. Carter"), "non-redacted text vanished: {txt}");
        }

        // Also ensure raw file bytes do not contain the redacted token
        let raw = std::fs::read(&out).unwrap();
        let raw_lossy = String::from_utf8_lossy(&raw);
        assert!(!raw_lossy.contains("KEY-LIVE-9842-DEMO-ONLY-XZ7"));
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn crop_and_rotate_apply_accurately() {
        let mut engine = RedakEngine::new();
        engine.open_sample().expect("open sample");

        // Rotate 90° clockwise: US Letter 612x792 -> 792x612
        engine.set_page_rotation(&[0], 90);
        let info = engine.page_info(0).unwrap();
        assert_eq!(info.rotation, 90);
        assert!((info.width - 792.0).abs() < 1.0);
        assert!((info.height - 612.0).abs() < 1.0);

        // Crop visual top-left 400x300 box inside the rotated 792x612 view
        engine.set_page_crop(
            0,
            PdfRect {
                x0: 50.0,
                y0: 40.0,
                x1: 450.0,
                y1: 340.0,
            },
        );

        let out = std::env::temp_dir().join("redak_core_test_crop_rotate.pdf");
        engine
            .export_and_audit(&[], &ExportOptions::default(), &out)
            .expect("export cropped & rotated");

        let mut check = RedakEngine::new();
        check.open_file(&out, None).expect("reopen exported");
        let after = check.page_info(0).unwrap();
        assert_eq!(after.rotation, 90);
        assert!(
            (after.width - 400.0).abs() < 2.0 && (after.height - 300.0).abs() < 2.0,
            "unexpected cropped rotated dims: {}x{}",
            after.width,
            after.height
        );
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn owner_encrypted_pdf_opens_and_redacts() {
        let src = std::env::temp_dir().join("redak_core_test_src.pdf");
        let enc = std::env::temp_dir().join("redak_core_test_owner_enc.pdf");
        let out = std::env::temp_dir().join("redak_core_test_owner_out.pdf");
        std::fs::write(&src, generate_sample_pdf_bytes()).unwrap();

        let status = Command::new("qpdf")
            .args(["--encrypt", "", "owner-secret", "256", "--"])
            .arg(&src)
            .arg(&enc)
            .status();

        if let Ok(st) = status {
            if st.success() {
                let mut engine = RedakEngine::new();
                engine.open_file(&enc, None).expect("open owner-encrypted");
                let hits = engine.search_preset("ssn").unwrap();
                assert_eq!(hits.len(), 1);
                let redactions = vec![PendingRedaction::new(
                    hits[0].page_index,
                    hits[0].rect,
                    hits[0].label.clone(),
                    Some(hits[0].text.clone()),
                )];
                let report = engine
                    .export_and_audit(&redactions, &ExportOptions::default(), &out)
                    .expect("redact owner-encrypted");
                assert!(report.passed());
            }
        }
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&enc);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn render_page_produces_valid_rgba() {
        let mut engine = RedakEngine::new();
        engine.open_sample().expect("open sample");
        let img = engine.render_page(0, 1.0).expect("render page");
        assert_eq!(img.width, 612);
        assert_eq!(img.height, 792);
        assert_eq!(img.rgba.len(), (img.stride * img.height) as usize);
        // Must be opaque white paper (not transparent) so dark themes stay readable
        assert_eq!(img.rgba[0], 255);
        assert_eq!(img.rgba[1], 255);
        assert_eq!(img.rgba[2], 255);
        assert_eq!(img.rgba[3], 255);
    }

    #[test]
    fn colored_redaction_burns_exact_fill_color() {
        let mut engine = RedakEngine::new();
        engine.open_sample().expect("open sample");
        let mut r = PendingRedaction::new(
            0,
            PdfRect {
                x0: 40.0,
                y0: 40.0,
                x1: 140.0,
                y1: 90.0,
            },
            "RED".to_string(),
            None,
        );
        r.color = [1.0, 0.0, 0.0];
        let out = std::env::temp_dir().join("redak_core_test_red_box.pdf");
        engine
            .export_and_audit(&[r], &ExportOptions::default(), &out)
            .expect("export colored redaction");

        let mut check = RedakEngine::new();
        check.open_file(&out, None).expect("reopen colored");
        let img = check.render_page(0, 1.0).expect("render colored");
        let idx = ((65 * img.width + 90) * 4) as usize;
        assert!(img.rgba[idx] > 230, "expected red R>230, got {}", img.rgba[idx]);
        assert!(img.rgba[idx + 1] < 25, "expected red G<25, got {}", img.rgba[idx + 1]);
        assert!(img.rgba[idx + 2] < 25, "expected red B<25, got {}", img.rgba[idx + 2]);
        assert_eq!(img.rgba[idx + 3], 255);
        let _ = std::fs::remove_file(&out);
    }

    fn make_three_page_pdf() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");
        let p1 = "BT /F1 14 Tf 50 700 Td (PAGE-ONE-KEEP) Tj ET\n";
        let p2 = "BT /F1 14 Tf 50 700 Td (PAGE-TWO-DELETE-SECRET) Tj ET\n";
        let p3 = "BT /F1 14 Tf 50 700 Td (PAGE-THREE-KEEP) Tj ET\n";
        let objs = [
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R 5 0 R 7 0 R] /Count 3 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 9 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_vec(),
            format!("4 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n", p1.len(), p1).into_bytes(),
            b"5 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 9 0 R >> >> /Contents 6 0 R >>\nendobj\n".to_vec(),
            format!("6 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n", p2.len(), p2).into_bytes(),
            b"7 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 9 0 R >> >> /Contents 8 0 R >>\nendobj\n".to_vec(),
            format!("8 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n", p3.len(), p3).into_bytes(),
            b"9 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_vec(),
        ];
        let mut offsets = vec![0usize];
        for obj in &objs {
            offsets.push(out.len());
            out.extend_from_slice(obj);
        }
        let xref_pos = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
                objs.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn delete_page_undo_and_export_removes_page_completely() {
        let mut engine = RedakEngine::new();
        engine
            .open_bytes(make_three_page_pdf(), "three.pdf".to_string(), None)
            .expect("open 3-page pdf");
        assert_eq!(engine.page_count(), 3);

        // Save snapshot before delete, then delete page 2 (index 1)
        let saved_order = engine.page_order_snapshot();
        let saved_crops = engine.pending_crops_snapshot();
        let saved_rots = engine.page_rotations_snapshot();
        assert!(engine.delete_page(1));
        assert_eq!(engine.page_count(), 2);

        // Restore via Undo snapshot -> back to 3 pages
        engine.restore_edits(saved_order, saved_crops, &saved_rots);
        assert_eq!(engine.page_count(), 3);

        // Delete page 2 again and rotate page 3 (now view index 1) by 90°
        assert!(engine.delete_page(1));
        engine.set_page_rotation(&[1], 90);
        assert_eq!(engine.page_count(), 2);

        // Cannot delete the final page if only 1 remains
        assert!(engine.delete_page(0));
        assert_eq!(engine.page_count(), 1);
        assert!(!engine.delete_page(0));

        // Undo deleting page 1 so pages 1 and 3 remain
        engine.restore_edits(vec![0, 2], HashMap::new(), &[0, 0, 90]);
        assert_eq!(engine.page_count(), 2);

        let out = std::env::temp_dir().join("redak_core_test_deleted_page.pdf");
        engine
            .export_and_audit(&[], &ExportOptions::default(), &out)
            .expect("export 2-page pdf");

        let mut check = RedakEngine::new();
        let sum = check.open_file(&out, None).expect("reopen exported");
        assert_eq!(sum.page_count, 2);
        assert_eq!(check.page_info(1).unwrap().rotation, 90);

        if let Ok(output) = Command::new("pdftotext").arg(&out).arg("-").output() {
            assert!(output.status.success());
            let txt = String::from_utf8_lossy(&output.stdout);
            assert!(txt.contains("PAGE-ONE-KEEP"));
            assert!(!txt.contains("PAGE-TWO-DELETE-SECRET"), "deleted page leaked: {txt}");
            assert!(txt.contains("PAGE-THREE-KEEP"));
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn set_and_remove_aes256_password_roundtrip() {
        let mut engine = RedakEngine::new();
        engine.open_sample().expect("open sample");
        assert!(!engine.is_password_protected());

        // Set password & export
        engine.set_output_password(Some("top-secret-42".to_string()));
        assert!(engine.is_password_protected());

        let locked = std::env::temp_dir().join("redak_core_test_locked.pdf");
        let report = engine
            .export_and_audit(&[], &ExportOptions::default(), &locked)
            .expect("export locked pdf");
        assert!(report.passed());
        assert!(report.encrypted);

        // Reopen without password must require password
        let mut check = RedakEngine::new();
        assert!(matches!(
            check.open_file(&locked, None),
            Err(RedakError::PasswordRequired)
        ));
        // Wrong password must fail with InvalidPassword
        assert!(matches!(
            check.open_file(&locked, Some("wrong")),
            Err(RedakError::InvalidPassword)
        ));
        // Right password must succeed and preserve protected status
        check
            .open_file(&locked, Some("top-secret-42"))
            .expect("open locked with right password");
        assert!(check.is_password_protected());

        // Remove password & export unlocked copy
        check.set_output_password(None);
        assert!(!check.is_password_protected());
        let unlocked = std::env::temp_dir().join("redak_core_test_unlocked.pdf");
        let unlocked_report = check
            .export_and_audit(&[], &ExportOptions::default(), &unlocked)
            .expect("export unlocked pdf");
        assert!(!unlocked_report.encrypted);

        let mut verify = RedakEngine::new();
        verify
            .open_file(&unlocked, None)
            .expect("open unlocked without password");
        assert!(!verify.is_password_protected());

        let _ = std::fs::remove_file(&locked);
        let _ = std::fs::remove_file(&unlocked);
    }
}

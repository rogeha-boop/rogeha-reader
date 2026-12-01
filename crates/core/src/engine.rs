//! Synchronous document engine. Everything here runs on the worker thread
//! (MuPDF documents are not `Send`), or directly in tests.

use std::path::{Path, PathBuf};

use mupdf::pdf::{InsertPdfOptions, InsertPosition, PdfDocument, PdfPage, PdfWriteOptions};
use mupdf::{Colorspace, Document, Matrix, TextPageFlags};

pub type Result<T> = std::result::Result<T, String>;

pub(crate) fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// A save's error in words a person understands.
fn plain_io_error(e: &std::io::Error) -> &'static str {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => "Windows did not allow the file to be replaced (it may be open in another program, or read-only)",
        std::io::ErrorKind::NotFound => "the folder no longer exists",
        _ => "the file could not be replaced",
    }
}

/// Move a written but unplaced copy into the temporary folder, where the reader can keep reading
/// from it until the next save. `None` if that fails.
fn rescue_copy(written: &Path) -> Option<PathBuf> {
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let place = std::env::temp_dir().join(format!("rogeha-unsaved-{}-{n}.pdf", std::process::id()));
    if std::fs::rename(written, &place).is_ok() {
        return Some(place);
    }
    let copied = std::fs::copy(written, &place).is_ok();
    let _ = std::fs::remove_file(written);
    copied.then_some(place)
}

enum Doc {
    Pdf(PdfDocument),
    Other(Document),
}

impl Doc {
    fn base(&self) -> &Document {
        match self {
            Doc::Pdf(d) => d,
            Doc::Other(d) => d,
        }
    }
}

/// This thread's raw MuPDF context.
///
/// The safe wrapper keeps the pointer private, so we read it out of its one-field
/// `Context` struct. The compile-time check below fails if that struct ever changes size.
pub(crate) fn raw_context() -> *mut mupdf_sys::fz_context {
    const _: () = assert!(
        std::mem::size_of::<mupdf::Context>() == std::mem::size_of::<*mut mupdf_sys::fz_context>()
    );
    // SAFETY: `mupdf::Context` is a struct with a single `*mut fz_context` field.
    unsafe { std::mem::transmute::<mupdf::Context, *mut mupdf_sys::fz_context>(mupdf::Context::get()) }
}

/// Free MuPDF's cache of decoded images and other page resources.
///
/// MuPDF keeps up to 256 MB of these to speed up re-rendering. The reader already keeps
/// the rendered pages it needs, so once rendering goes idle this cache is just memory.
/// Call on the document thread.
pub fn release_render_cache() {
    // SAFETY: valid context for this thread; shrinking the store is always allowed.
    unsafe {
        mupdf_sys::fz_shrink_store(raw_context(), 0);
    }
}

/// A rendered page: one `u32` per pixel as `0x00RRGGBB`, row by row.
/// This is exactly the format the window's frame buffer uses, so drawing a page is a row copy.
pub struct PageImage {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

impl PageImage {
    pub fn bytes(&self) -> usize {
        self.pixels.len() * 4
    }
}

/// Render an SVG picture (for example a logo) to `width` pixels wide, keeping its shape.
/// Transparent areas come out white.
pub fn render_svg(svg: &[u8], width: usize) -> Result<PageImage> {
    let doc = Document::from_bytes(svg, "svg").map_err(err)?;
    let page = doc.load_page(0).map_err(err)?;
    let bounds = page.bounds().map_err(err)?;
    let scale = width as f32 / (bounds.x1 - bounds.x0).max(1.0);
    let pix = page
        .to_pixmap(&Matrix::new_scale(scale, scale), &Colorspace::device_rgb(), false, true)
        .map_err(err)?;
    pixmap_to_image(&pix)
}

fn pixmap_to_image(pix: &mupdf::Pixmap) -> Result<PageImage> {
    let (w, h) = (pix.width() as usize, pix.height() as usize);
    let n = pix.n() as usize;
    let stride = pix.stride() as usize;
    let samples = pix.samples();
    if n < 3 || samples.len() < stride * h {
        return Err("Unexpected pixmap format".into());
    }
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        let row = &samples[y * stride..y * stride + w * n];
        pixels.extend(
            row.chunks_exact(n)
                .map(|p| (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32),
        );
    }
    Ok(PageImage { width: w, height: h, pixels })
}

/// A rendered page as bytes: red, green and blue for each pixel, row by row. This is how
/// MuPDF draws it, so making one is a plain copy, and it is a quarter smaller than a
/// [`PageImage`]. The reader keeps its pages in this form.
pub struct PageRgb {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
}

fn pixmap_to_rgb(pix: &mupdf::Pixmap) -> Result<PageRgb> {
    let (w, h) = (pix.width() as usize, pix.height() as usize);
    let n = pix.n() as usize;
    let stride = pix.stride() as usize;
    let samples = pix.samples();
    if n < 3 || samples.len() < stride * h {
        return Err("Unexpected pixmap format".into());
    }
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        let row = &samples[y * stride..y * stride + w * n];
        if n == 3 {
            rgb.extend_from_slice(row);
        } else {
            row.chunks_exact(n).for_each(|p| rgb.extend_from_slice(&p[..3]));
        }
    }
    Ok(PageRgb { width: w, height: h, rgb })
}

/// Error text when a document cannot be opened without a password.
pub const NEEDS_PASSWORD: &str = "This document needs a password";
/// Error text when the given password does not open the document.
pub const WRONG_PASSWORD: &str = "That password does not open this document";

/// One line of the document's outline (table of contents), flattened: `level` 0 is a
/// top entry, 1 sits under the entry before it, and so on.
#[derive(Clone, Debug, PartialEq)]
pub struct OutlineItem {
    pub title: String,
    /// The page it leads to (0-based), if it leads to one.
    pub page: Option<usize>,
    pub level: usize,
}

/// Where a link on a page leads.
#[derive(Clone, Debug, PartialEq)]
pub enum LinkTarget {
    /// Another page of this document (0-based).
    Page(usize),
    /// A web or mail address, as written in the document.
    Url(String),
}

/// A clickable area on a page, in page points: (x0, y0, x1, y1).
#[derive(Clone, Debug, PartialEq)]
pub struct PageLink {
    pub rect: (f32, f32, f32, f32),
    pub target: LinkTarget,
}

/// A search hit as a quad in page points: [ul, ur, ll, lr] as (x, y).
pub type HitQuad = [(f32, f32); 4];

pub struct Engine {
    doc: Doc,
    path: PathBuf,
    /// Page sizes in points (1/72 inch), with page rotation applied.
    sizes: Vec<(f32, f32)>,
    dirty: bool,
    /// Set when content was removed: the next save rewrites the whole file so the removed
    /// pages are really gone, instead of appending an update to the old bytes.
    removed_content: bool,
    /// The password this document was opened with, kept to reopen the file after a save.
    password: Option<String>,
    /// MuPDF's undo journal is on (it is switched on by the first [`Engine::edit`]).
    journal: bool,
}

impl Engine {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with(path, None)
    }

    /// Open a document, with the password for a protected one. Without the right password
    /// the error is [`NEEDS_PASSWORD`] or [`WRONG_PASSWORD`].
    pub fn open_with(path: &Path, password: Option<&str>) -> Result<Self> {
        let path_str = path.to_str().ok_or("File path is not valid Unicode")?;
        crate::fonts::install();
        let mut doc = Document::open(path_str).map_err(err)?;
        let mut used = None;
        if doc.needs_password().map_err(err)? {
            match password {
                None => return Err(NEEDS_PASSWORD.into()),
                Some(pw) => {
                    if !doc.authenticate(pw).map_err(err)? {
                        return Err(WRONG_PASSWORD.into());
                    }
                    used = Some(pw.to_owned());
                }
            }
        }
        let doc = if doc.is_pdf() {
            Doc::Pdf(PdfDocument::try_from(doc).map_err(err)?)
        } else {
            Doc::Other(doc)
        };
        let mut engine = Self {
            doc,
            path: path.to_path_buf(),
            sizes: Vec::new(),
            dirty: false,
            removed_content: false,
            password: used,
            journal: false,
        };
        engine.refresh_sizes()?;
        Ok(engine)
    }

    fn refresh_sizes(&mut self) -> Result<()> {
        let doc = self.doc.base();
        let count = doc.page_count().map_err(err)?;
        let mut sizes = Vec::with_capacity(count.max(0) as usize);
        for i in 0..count {
            let size = match doc.load_page(i).and_then(|p| p.bounds()) {
                Ok(b) => ((b.x1 - b.x0).max(1.0), (b.y1 - b.y0).max(1.0)),
                // A broken page shouldn't stop the whole document from opening.
                Err(_) => sizes.last().copied().unwrap_or((595.0, 842.0)),
            };
            sizes.push(size);
        }
        self.sizes = sizes;
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_pdf(&self) -> bool {
        matches!(self.doc, Doc::Pdf(_))
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn page_count(&self) -> usize {
        self.sizes.len()
    }

    pub fn page_sizes(&self) -> &[(f32, f32)] {
        &self.sizes
    }

    pub fn title(&self) -> String {
        self.doc
            .base()
            .metadata(mupdf::MetadataName::Title)
            .unwrap_or_default()
    }

    /// Render a page at `scale` (1.0 = 72 dpi).
    /// The raw MuPDF handle of an open PDF, for the few calls the safe wrapper lacks.
    fn raw_pdf(&self) -> Option<*mut mupdf_sys::pdf_document> {
        let Doc::Pdf(doc) = &self.doc else { return None };
        const _: () = assert!(std::mem::size_of::<Document>() == std::mem::size_of::<*mut mupdf_sys::fz_document>());
        let base: &Document = doc;
        // SAFETY: `mupdf::Document` is a struct with a single `*mut fz_document` field (checked
        // above), and the document is alive for as long as `self` is borrowed.
        let pdf = unsafe {
            let fz = *(base as *const Document as *const *mut mupdf_sys::fz_document);
            mupdf_sys::pdf_document_from_fz_document(raw_context(), fz)
        };
        (!pdf.is_null()).then_some(pdf)
    }

    /// Make a change that can be undone: everything `change` does to the document becomes
    /// one undo step. If it fails, whatever it had already changed is rolled back.
    pub fn edit<T>(&mut self, change: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let Some(pdf) = self.raw_pdf() else { return change(self) };
        // SAFETY: valid context and document; an operation is always closed below.
        unsafe {
            if !self.journal {
                mupdf_sys::pdf_enable_journal(raw_context(), pdf);
                self.journal = true;
            }
            mupdf_sys::pdf_begin_operation(raw_context(), pdf, c"Edit".as_ptr());
        }
        let result = change(self);
        // The change may have replaced the document (it must not, but stay safe).
        if let Some(pdf) = self.raw_pdf() {
            // SAFETY: closes the operation opened above.
            unsafe {
                if result.is_ok() {
                    mupdf_sys::pdf_end_operation(raw_context(), pdf);
                } else {
                    mupdf_sys::pdf_abandon_operation(raw_context(), pdf);
                }
            }
        }
        if result.is_err() {
            let _ = self.refresh_sizes();
        }
        result
    }

    pub fn can_undo(&self) -> bool {
        // SAFETY: valid context and document.
        self.journal && self.raw_pdf().is_some_and(|pdf| unsafe { mupdf_sys::pdf_can_undo(raw_context(), pdf) != 0 })
    }

    pub fn can_redo(&self) -> bool {
        // SAFETY: valid context and document.
        self.journal && self.raw_pdf().is_some_and(|pdf| unsafe { mupdf_sys::pdf_can_redo(raw_context(), pdf) != 0 })
    }

    /// Take back the last change made through [`Engine::edit`].
    pub fn undo(&mut self) -> Result<()> {
        self.step_history(false)
    }

    /// Make the last undone change again.
    pub fn redo(&mut self) -> Result<()> {
        self.step_history(true)
    }

    fn step_history(&mut self, forward: bool) -> Result<()> {
        let possible = if forward { self.can_redo() } else { self.can_undo() };
        let Some(pdf) = self.raw_pdf().filter(|_| possible) else {
            return Err(if forward { "Nothing to redo" } else { "Nothing to undo" }.into());
        };
        // SAFETY: valid context and document; we checked that the step exists, which is the
        // only reason these calls fail.
        let position = unsafe {
            if forward {
                mupdf_sys::pdf_redo(raw_context(), pdf);
            } else {
                mupdf_sys::pdf_undo(raw_context(), pdf);
            }
            let mut steps = 0;
            mupdf_sys::pdf_undoredo_state(raw_context(), pdf, &mut steps)
        };
        // Back at the start of the history means back at what is in the file.
        self.dirty = position > 0;
        self.refresh_sizes()
    }

    /// The outline (bookmarks, table of contents) as a flat list. Empty when there is none.
    pub fn outline(&self) -> Vec<OutlineItem> {
        // Read through MuPDF directly: the safe wrapper's `outlines()` reads every entry's title
        // without checking it is there, and a damaged file whose entry has none ends the reader.
        /// # Safety
        /// `item` is null or an entry of an outline that stays alive during the walk.
        unsafe fn walk(
            fz: *mut mupdf_sys::fz_document,
            mut item: *mut mupdf_sys::fz_outline,
            level: usize,
            count: usize,
            out: &mut Vec<OutlineItem>,
        ) {
            // A broken file can nest or chain without end; stop at a sensible depth and size.
            while !item.is_null() && out.len() < 20_000 {
                // SAFETY: `item` is a live entry (see above); its strings are null or NUL-terminated.
                unsafe {
                    let raw = (*item).title;
                    let title = if raw.is_null() {
                        String::new()
                    } else {
                        std::ffi::CStr::from_ptr(raw).to_string_lossy().split_whitespace().collect::<Vec<_>>().join(" ")
                    };
                    let page = ((*item).page.page >= 0)
                        .then(|| mupdf_sys::fz_page_number_from_location(raw_context(), fz, (*item).page))
                        .filter(|p| *p >= 0)
                        .map(|p| p as usize)
                        .filter(|p| *p < count);
                    out.push(OutlineItem { title, page, level });
                    if level < 12 {
                        walk(fz, (*item).down, level + 1, count, out);
                    }
                    item = (*item).next;
                }
            }
        }
        let base: &Document = self.doc.base();
        let mut out = Vec::new();
        // SAFETY: `mupdf::Document` is a single `*mut fz_document` (asserted in `raw_pdf`) that
        // stays alive while `self` is borrowed. The outline is dropped once, after the walk.
        unsafe {
            let fz = *(base as *const Document as *const *mut mupdf_sys::fz_document);
            let mut error = std::ptr::null_mut();
            let outline = mupdf_sys::mupdf_load_outline(raw_context(), fz, &mut error);
            if !error.is_null() {
                mupdf_sys::mupdf_drop_error(error);
                return out;
            }
            walk(fz, outline, 0, self.sizes.len(), &mut out);
            if !outline.is_null() {
                mupdf_sys::fz_drop_outline(raw_context(), outline);
            }
        }
        out
    }

    /// The links on a page.
    pub fn links(&self, page: usize) -> Result<Vec<PageLink>> {
        let loaded = self.doc.base().load_page(page as i32).map_err(err)?;
        let mut out = Vec::new();
        for link in loaded.links().map_err(err)? {
            let target = match link.dest {
                Some(dest) if (dest.loc.page_number as usize) < self.sizes.len() => LinkTarget::Page(dest.loc.page_number as usize),
                Some(_) => continue,
                None if link.uri.is_empty() => continue,
                None => LinkTarget::Url(link.uri),
            };
            let b = link.bounds;
            out.push(PageLink { rect: (b.x0, b.y0, b.x1, b.y1), target });
        }
        Ok(out)
    }

    pub fn render(&self, page: usize, scale: f32) -> Result<PageImage> {
        pixmap_to_image(&self.pixmap(page, scale)?)
    }

    /// Render a page at `scale` as red-green-blue bytes.
    pub fn render_rgb(&self, page: usize, scale: f32) -> Result<PageRgb> {
        pixmap_to_rgb(&self.pixmap(page, scale)?)
    }

    /// A page as it is printed: its content and form fields always, its comments and other
    /// markup only when `comments` is set. With comments it is the same picture as [`render`](Self::render).
    pub fn render_for_print(&self, page: usize, scale: f32, comments: bool) -> Result<PageImage> {
        let p = self.doc.base().load_page(page as i32).map_err(err)?;
        let ctm = Matrix::new_scale(scale, scale);
        let area = p.bounds().map_err(err)?.transform(&ctm).round();
        let mut pix = mupdf::Pixmap::new_with_rect(&Colorspace::device_rgb(), area, false).map_err(err)?;
        pix.clear_with(255).map_err(err)?;
        {
            let device = mupdf::Device::from_pixmap(&pix).map_err(err)?;
            p.run_contents(&device, &ctm).map_err(err)?;
            if comments {
                p.run_annotations(&device, &ctm).map_err(err)?;
            }
            p.run_widgets(&device, &ctm).map_err(err)?;
        }
        pixmap_to_image(&pix)
    }

    fn pixmap(&self, page: usize, scale: f32) -> Result<mupdf::Pixmap> {
        let p = self.doc.base().load_page(page as i32).map_err(err)?;
        let ctm = Matrix::new_scale(scale, scale);
        p.to_pixmap(&ctm, &Colorspace::device_rgb(), false, true).map_err(err)
    }

    pub fn page_text(&self, page: usize) -> Result<String> {
        let p = self.doc.base().load_page(page as i32).map_err(err)?;
        let tp = p.to_text_page(TextPageFlags::empty()).map_err(err)?;
        tp.to_text().map_err(err)
    }

    /// The text of pages `from..=to` (0-based), each introduced by `=== Page N ===`.
    /// Stops before `max_chars` is exceeded; returns the text and the last page included.
    pub fn pages_text(&self, from: usize, to: usize, max_chars: usize) -> Result<(String, usize)> {
        if from > to || to >= self.page_count() {
            return Err(format!("Pages {}-{} are not in this document (it has {} pages)", from + 1, to + 1, self.page_count()));
        }
        let mut out = String::new();
        let mut last = from;
        for page in from..=to {
            let text = self.page_text(page).unwrap_or_default();
            let text = text.trim();
            let body = if text.is_empty() { "(no text on this page; it may be a scan or a picture)" } else { text };
            if page > from && out.len() + body.len() > max_chars {
                break;
            }
            out.push_str(&format!("=== Page {} ===\n{body}\n\n", page + 1));
            last = page;
        }
        Ok((out, last))
    }

    /// The text of a page line by line, in reading order, each with its box in page points
    /// (x0, y0, x1, y1). For screen readers. Empty lines are left out.
    pub fn page_lines(&self, page: usize) -> Result<Vec<(String, (f32, f32, f32, f32))>> {
        let p = self.doc.base().load_page(page as i32).map_err(err)?;
        let tp = p.to_text_page(TextPageFlags::empty()).map_err(err)?;
        let mut lines = Vec::new();
        for block in tp.blocks() {
            for line in block.lines() {
                let text: String = line.chars().filter_map(|c| c.char()).collect();
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if !text.is_empty() {
                    let b = line.bounds();
                    lines.push((text, (b.x0, b.y0, b.x1, b.y1)));
                }
            }
        }
        Ok(lines)
    }

    pub fn search_page(&self, page: usize, needle: &str) -> Result<Vec<HitQuad>> {
        let p = self.doc.base().load_page(page as i32).map_err(err)?;
        let tp = p.to_text_page(TextPageFlags::empty()).map_err(err)?;
        let quads = tp.search(needle).map_err(err)?;
        Ok(quads
            .iter()
            .map(|q| {
                [
                    (q.ul.x, q.ul.y),
                    (q.ur.x, q.ur.y),
                    (q.ll.x, q.ll.y),
                    (q.lr.x, q.lr.y),
                ]
            })
            .collect())
    }

    /// Like [`Engine::search_page`], with a word broken over two lines by a hyphen found as one.
    pub(crate) fn search_page_joined(&self, page: usize, needle: &str) -> Result<Vec<HitQuad>> {
        let p = self.doc.base().load_page(page as i32).map_err(err)?;
        let tp = p.to_text_page(TextPageFlags::DEHYPHENATE).map_err(err)?;
        let quads = tp.search(needle).map_err(err)?;
        Ok(quads.iter().map(|q| [(q.ul.x, q.ul.y), (q.ur.x, q.ur.y), (q.ll.x, q.ll.y), (q.lr.x, q.lr.y)]).collect())
    }

    /// Switch every layer of the document on, in memory only (the file's own setting is not
    /// changed), so text on a hidden layer can be found. Returns the old states for
    /// [`Engine::restore_layers`].
    pub(crate) fn show_all_layers(&mut self) -> Vec<(i32, bool)> {
        let Some(pdf) = self.raw_pdf() else { return Vec::new() };
        // SAFETY: valid context and document; the indices come from MuPDF's own count.
        unsafe {
            let count = mupdf_sys::pdf_count_layers(raw_context(), pdf);
            (0..count)
                .map(|i| {
                    let on = mupdf_sys::pdf_layer_is_enabled(raw_context(), pdf, i) != 0;
                    if !on {
                        mupdf_sys::pdf_enable_layer(raw_context(), pdf, i, 1);
                    }
                    (i, on)
                })
                .collect()
        }
    }

    pub(crate) fn restore_layers(&mut self, states: &[(i32, bool)]) {
        let Some(pdf) = self.raw_pdf() else { return };
        // SAFETY: as above; a layer count does not change in between.
        unsafe {
            let count = mupdf_sys::pdf_count_layers(raw_context(), pdf);
            for &(i, on) in states.iter().filter(|(i, _)| *i < count) {
                mupdf_sys::pdf_enable_layer(raw_context(), pdf, i, on as i32);
            }
        }
    }

    pub(crate) fn base(&self) -> &Document {
        self.doc.base()
    }

    pub(crate) fn pdf(&self) -> Option<&PdfDocument> {
        match &self.doc {
            Doc::Pdf(d) => Some(d),
            Doc::Other(_) => None,
        }
    }

    /// Let go of the opened file (needed on Windows before replacing it).
    pub(crate) fn release_file(&mut self) {
        self.doc = Doc::Pdf(PdfDocument::new());
    }

    pub(crate) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Content was taken out: the next save rewrites the whole file so it is really gone.
    pub(crate) fn mark_removed_content(&mut self) {
        self.dirty = true;
        self.removed_content = true;
    }

    pub(crate) fn pdf_mut(&mut self) -> Result<&mut PdfDocument> {
        match &mut self.doc {
            Doc::Pdf(d) => Ok(d),
            Doc::Other(_) => Err("Page editing only works on PDF files".into()),
        }
    }

    fn check_pages(&self, pages: &[usize]) -> Result<()> {
        match pages.iter().find(|&&p| p >= self.sizes.len()) {
            Some(p) => Err(format!("Page {} does not exist", p + 1)),
            None => Ok(()),
        }
    }

    /// Rotate pages by `delta` degrees (a multiple of 90, may be negative).
    /// This changes the page's /Rotate entry, so it is saved with the file.
    pub fn rotate_pages(&mut self, pages: &[usize], delta: i32) -> Result<()> {
        if delta % 90 != 0 {
            return Err("Rotation must be a multiple of 90 degrees".into());
        }
        self.check_pages(pages)?;
        let doc = self.pdf_mut()?;
        for &page in pages {
            let mut p: PdfPage = doc.load_pdf_page(page as i32).map_err(err)?;
            let current = p.rotation().map_err(err)?;
            p.set_rotation((current + delta).rem_euclid(360)).map_err(err)?;
        }
        self.dirty = true;
        self.refresh_sizes()
    }

    pub fn delete_pages(&mut self, pages: &[usize]) -> Result<()> {
        self.check_pages(pages)?;
        let mut unique: Vec<usize> = pages.to_vec();
        unique.sort_unstable();
        unique.dedup();
        if unique.len() >= self.sizes.len() {
            return Err("Can't delete every page of a document".into());
        }
        let doc = self.pdf_mut()?;
        doc.delete_pages(unique).map_err(err)?;
        self.dirty = true;
        self.removed_content = true;
        self.refresh_sizes()
    }

    /// Move the page at `from` so that it ends up at index `to`.
    pub fn move_page(&mut self, from: usize, to: usize) -> Result<()> {
        self.check_pages(&[from, to])?;
        let doc = self.pdf_mut()?;
        doc.move_page(from, to).map_err(err)?;
        self.dirty = true;
        self.refresh_sizes()
    }

    /// Move several pages at once: they are taken out and put back together, keeping their
    /// order, in front of the page that is at index `before` now (`before == page_count()`
    /// puts them at the end). Dragging a selection in the Pages panel does this.
    pub fn reorder_pages(&mut self, pages: &[usize], before: usize) -> Result<()> {
        let count = self.sizes.len();
        self.check_pages(pages)?;
        if before > count {
            return Err(format!("Page {} does not exist", before + 1));
        }
        let mut moving: Vec<usize> = pages.to_vec();
        moving.sort_unstable();
        moving.dedup();
        // The wanted order, as indices into the current order.
        let staying = |p: &usize| !moving.contains(p);
        let mut order: Vec<usize> = (0..before).filter(staying).collect();
        order.extend(&moving);
        order.extend((before..count).filter(staying));
        if order.iter().copied().eq(0..count) {
            return Ok(()); // nothing actually moves
        }
        // Get there one page at a time, tracking where each original page currently is.
        let doc = self.pdf_mut()?;
        let mut current: Vec<usize> = (0..count).collect();
        for (target, wanted) in order.iter().enumerate() {
            let at = current.iter().position(|p| p == wanted).expect("every page is in the list");
            if at != target {
                doc.move_page(at, target).map_err(err)?;
                let page = current.remove(at);
                current.insert(target, page);
            }
        }
        self.dirty = true;
        self.refresh_sizes()
    }

    /// Merge: copy every page of another PDF into this one. `before = None` appends at the
    /// end, `Some(i)` inserts before page `i`. Returns the number of pages added.
    pub fn insert_pdf(&mut self, other: &Path, before: Option<usize>) -> Result<usize> {
        if let Some(i) = before {
            if i > self.sizes.len() {
                return Err(format!("Page {} does not exist", i + 1));
            }
        }
        let other_str = other.to_str().ok_or("File path is not valid Unicode")?;
        let source = Document::open(other_str).map_err(err)?;
        if !source.is_pdf() {
            return Err("Only PDF files can be merged (for now)".into());
        }
        if source.needs_password().map_err(err)? {
            return Err("That PDF is password protected".into());
        }
        let source = PdfDocument::try_from(source).map_err(err)?;
        let added = source.page_count().map_err(err)?.max(0) as usize;
        let at_end = before.is_none_or(|i| i >= self.sizes.len());
        let options = InsertPdfOptions {
            target: match before {
                Some(i) if !at_end => InsertPosition::Before(i),
                _ => InsertPosition::Append,
            },
            ..Default::default()
        };
        let doc = self.pdf_mut()?;
        doc.insert_pdf(&source, options).map_err(err)?;
        self.dirty = true;
        self.refresh_sizes()?;
        Ok(added)
    }

    /// Write the document as it is now to `target` (a recovery copy), leaving everything else
    /// alone: the document stays unsaved, keeps its undo history and keeps reading from its
    /// own file. PDF only.
    pub fn write_copy(&self, target: &Path) -> Result<()> {
        let Doc::Pdf(doc) = &self.doc else { return Err("Only PDF files can be saved".into()) };
        let mut tmp = target.as_os_str().to_owned();
        tmp.push(".rr-saving");
        let tmp = PathBuf::from(tmp);
        // No clean-up options: they would renumber the objects of the document in memory.
        doc.save_with_options(tmp.to_str().ok_or("File path is not valid Unicode")?, PdfWriteOptions::default()).map_err(err)?;
        std::fs::rename(&tmp, target).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })
    }

    /// Save changes. `target = None` overwrites the opened file.
    ///
    /// MuPDF reads the open file lazily, so we never write over it directly: the new file
    /// is written next to the target, then swapped in, and the document is reopened.
    ///
    /// A failed save never loses the changes: the document stays as it was, still unsaved,
    /// with its undo history, so it can be saved again or saved under another name.
    pub fn save(&mut self, target: Option<&Path>) -> Result<PathBuf> {
        let target = target.unwrap_or(&self.path).to_path_buf();
        let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let Doc::Pdf(doc) = &self.doc else {
            return Err("Only PDF files can be saved".into());
        };
        // A file another program holds open cannot be replaced. Find out now, while the
        // document in memory is still whole.
        let others = crate::inuse::other_programs_using(&target);
        if !others.is_empty() {
            return Err(format!(
                "Could not save \"{name}\": it is open in {}. Close it there, or use Save as to save a copy. \
                 Your changes are still here.",
                others.join(", ")
            ));
        }
        let mut tmp = target.clone().into_os_string();
        tmp.push(".rr-saving");
        let tmp = PathBuf::from(tmp);
        let tmp_str = tmp.to_str().ok_or("File path is not valid Unicode")?;

        // Two ways to save:
        // * Incremental: copy the original bytes and append only what changed. Fast, keeps the
        //   file size, and keeps existing digital signatures valid.
        // * Full rewrite: needed when pages were deleted (so their content is really removed)
        //   or when the file can't be updated incrementally (e.g. it was repaired on open).
        let incremental = !self.removed_content && doc.can_be_saved_incrementally();
        let mut opts = PdfWriteOptions::default();
        let written = if incremental {
            opts.set_incremental(true);
            std::fs::copy(&self.path, &tmp)
                .map_err(err)
                .and_then(|_| doc.save_with_options(tmp_str, opts).map_err(err))
        } else {
            // Drop unreferenced objects and keep streams compressed.
            opts.set_garbage_level(3).set_compress(true);
            doc.save_with_options(tmp_str, opts).map_err(err)
        };
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "Could not save \"{name}\": the folder cannot be written to, or the disk is full. \
                 Use Save as to save it somewhere else. Your changes are still here. ({e})"
            ));
        }

        // Release the old file handle before replacing the file (required on Windows).
        self.doc = Doc::Pdf(PdfDocument::new());
        let password = self.password.clone();
        if let Err(e) = std::fs::rename(&tmp, &target) {
            // Rare: the check above found nobody using the file, yet it could not be replaced.
            // The written copy holds every change, so carry on from it instead of from the old
            // file; the undo history is lost, the changes are not.
            let message = format!(
                "Could not save \"{name}\": {}. Your changes are still here; save again, or use Save as.",
                plain_io_error(&e)
            );
            let original = self.path.clone();
            if let Some(mut rescued) = rescue_copy(&tmp).and_then(|p| Engine::open_with(&p, password.as_deref()).ok()) {
                rescued.path = original;
                rescued.dirty = true;
                // The copy is not the file at `path`, so the next save must write everything.
                rescued.removed_content = true;
                *self = rescued;
            } else {
                let _ = std::fs::remove_file(&tmp);
                *self = Engine::open_with(&original, password.as_deref())?;
                return Err(format!("Could not save \"{name}\": {}. The file is unchanged.", plain_io_error(&e)));
            }
            return Err(message);
        }
        *self = Engine::open_with(&target, password.as_deref())?;
        Ok(target)
    }
}

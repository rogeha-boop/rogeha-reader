//! Background document thread. The GUI never touches MuPDF directly: it sends
//! [`Request`]s and receives [`Event`]s, so opening, rendering and saving never block a frame.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;

use crate::annotations::{AnnotInfo, MarkupKind, TextSelection};
use crate::engine::{Engine, HitQuad, NEEDS_PASSWORD, OutlineItem, PageImage, PageLink, WRONG_PASSWORD};
use crate::dsig::{Identity, SignOptions, SignatureInfo};
use crate::forms::FormField;
use crate::redact::{RedactArea, RedactReport};
use crate::signature::SignatureArt;

/// Identifies one rendered image: which page, at which scale, for which document state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RenderKey {
    pub page: usize,
    /// Scale in 1/1000ths (1000 = 72 dpi), so the key is hashable.
    pub scale_milli: u32,
    /// Bumped every time the document changes (open, rotate, delete, ...).
    pub generation: u64,
    /// A small picture for the Pages panel rather than the page view.
    pub thumb: bool,
}

#[derive(Clone, Debug)]
pub struct DocInfo {
    pub path: PathBuf,
    pub title: String,
    pub is_pdf: bool,
    pub dirty: bool,
    /// There is a change to take back / to make again.
    pub can_undo: bool,
    pub can_redo: bool,
    pub generation: u64,
    /// Page sizes in points, rotation applied.
    pub page_sizes: Vec<(f32, f32)>,
}

/// Work to run on the document thread with the open document (printing uses this).
pub type EngineJob = Box<dyn FnOnce(&Engine) -> Result<String, String> + Send>;

pub enum Request {
    Open(PathBuf),
    /// Open a protected document with the password the user typed.
    OpenWithPassword { path: PathBuf, password: String },
    /// The links on a page; answered with [`Event::Links`].
    Links { page: usize },
    /// Take back the last change, or make it again. The history starts over after a save.
    Undo,
    Redo,
    /// Run a job with the open document; answered with [`Event::Done`] or [`Event::Error`].
    WithEngine(EngineJob),
    /// Replace the set of wanted renders. Listed first = most urgent.
    Want(Vec<RenderKey>),
    Rotate { pages: Vec<usize>, delta: i32 },
    Delete { pages: Vec<usize> },
    Move { from: usize, to: usize },
    /// Take these pages out and put them back, in order, before page `before`
    /// (an index into the current order; the page count means "at the end").
    Reorder { pages: Vec<usize>, before: usize },
    /// Merge other PDFs into the open one, in order. `before = None` appends.
    InsertPdfs { paths: Vec<PathBuf>, before: Option<usize> },
    Save { target: Option<PathBuf> },
    Search { query: String },
    PageText { page: usize },
    /// The text of a page line by line, with positions (for screen readers).
    PageLines { page: usize },
    /// Text between two page points; answered with [`Event::Selection`] carrying `seq`.
    SelectText { page: usize, a: (f32, f32), b: (f32, f32), seq: u64 },
    /// Send the list of comments now, and again after every change.
    ListAnnotations,
    AddMarkup { page: usize, kind: MarkupKind, quads: Vec<HitQuad>, author: String, contents: String, color: [u8; 3] },
    AddNote { page: usize, at: (f32, f32), contents: String, author: String, color: [u8; 3] },
    EditAnnotation { page: usize, xref: i32, contents: String },
    DeleteAnnotation { page: usize, xref: i32 },
    /// Stamp a visual signature; `rect` is (x0, y0, x1, y1) in displayed page points.
    StampSignature { page: usize, rect: (f32, f32, f32, f32), art: SignatureArt, ink: [u8; 3] },
    /// Text of a range of pages (0-based, inclusive), for the assistant.
    PagesText { from: usize, to: usize },
    /// Highlight every occurrence of a text on a page.
    HighlightText { page: usize, text: String, author: String, comment: String, color: [u8; 3] },
    /// Send the document's form fields now, and again after every change.
    ListFields,
    /// Type into a text field or choose a dropdown / list option.
    SetField { page: usize, xref: i32, value: String },
    /// Tick or clear a checkbox, or select a radio button.
    SetChecked { page: usize, xref: i32, checked: bool },
    /// Digitally sign with a PKCS#12 identity and write to `target` (`None`: the opened file).
    SignDocument { target: Option<PathBuf>, p12: Vec<u8>, password: String, options: SignOptions },
    /// Send the document's digital signatures now, and again after every change.
    ListSignatures,
    /// Black out these areas for good, and everything that holds one of `terms` (the texts given
    /// to "Mark everywhere"), and write the result to `target` (a new file); answered with
    /// [`Event::Redacted`], which says where a term could still be found in the copy. Nothing is
    /// written when the redaction fails.
    Redact { areas: Vec<RedactArea>, terms: Vec<String>, target: PathBuf },
    /// Write the document as it is now to `target`, changing nothing else (a recovery copy).
    /// Not answered.
    WriteCopy { target: PathBuf },
    /// Every place a text occurs, also on hidden layers and across a hyphen at a line end, for
    /// marking it to black out; answered with [`Event::FoundAll`].
    FindAll { query: String },
    Close,
}

pub enum Event {
    /// Sent after open and after every change to the document.
    Doc(DocInfo),
    /// A thumbnail (`key.thumb`).
    Rendered { key: RenderKey, image: PageImage },
    /// A page for the document area.
    Page { key: RenderKey, page: crate::engine::PageRgb },
    /// The GUI should not ask for this key again.
    RenderFailed { key: RenderKey, message: String },
    Saved(PathBuf),
    SearchResults { query: String, hits: Vec<(usize, HitQuad)> },
    PageText { page: usize, text: String },
    PageLines { generation: u64, page: usize, lines: Vec<(String, (f32, f32, f32, f32))> },
    Selection { page: usize, seq: u64, selection: TextSelection },
    /// All comments in the document, for the given document generation.
    Annotations { generation: u64, list: Vec<AnnotInfo> },
    /// A comment was just created (so the GUI can select it).
    AnnotationAdded { page: usize, xref: i32 },
    /// Answer to [`Request::PagesText`]: the text, or why it could not be read.
    PagesText(Result<String, String>),
    /// The document's form fields, for the given document generation.
    Fields { generation: u64, list: Vec<FormField> },
    /// The document's digital signatures, checked, for the given document generation.
    Signatures { generation: u64, list: Vec<SignatureInfo> },
    /// The document was signed and written to this file.
    Signed(PathBuf),
    /// Areas were blacked out and the document was written to this file.
    Redacted { path: PathBuf, report: RedactReport },
    /// Answer to [`Request::FindAll`].
    FoundAll { query: String, hits: Vec<(usize, HitQuad)> },
    Closed,
    /// The file needs a password; `wrong` when one was tried and did not fit.
    PasswordNeeded { path: PathBuf, wrong: bool },
    /// The document's outline; sent after opening and when pages were added, removed or moved.
    Outline(Vec<OutlineItem>),
    Links { generation: u64, page: usize, links: Vec<PageLink> },
    /// A job finished; the text is for the status bar.
    Done(String),
    Error(String),
}

pub struct Worker {
    tx: Sender<Request>,
    pub events: Receiver<Event>,
}

impl Worker {
    /// `wake` is called from the worker thread whenever an event is ready
    /// (the GUI uses it to request a repaint).
    pub fn spawn(wake: impl Fn() + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let (etx, events) = mpsc::channel();
        thread::Builder::new()
            .name("rr-document".into())
            // MuPDF can recurse deeply on complex pages.
            .stack_size(8 * 1024 * 1024)
            .spawn(move || run(rx, etx, wake))
            .expect("could not start the document thread");
        Self { tx, events }
    }

    pub fn send(&self, req: Request) {
        let _ = self.tx.send(req);
    }
}

struct State {
    engine: Option<Engine>,
    generation: u64,
    queue: Vec<RenderKey>,
    /// The GUI asked for the comment list, so keep it up to date.
    wants_annotations: bool,
    wants_signatures: bool,
    wants_fields: bool,
    /// The outline was sent for this many pages; `None` sends it again.
    outline_for: Option<usize>,
}

fn run(rx: Receiver<Request>, etx: Sender<Event>, wake: impl Fn()) {
    let mut st = State {
        engine: None,
        generation: 0,
        queue: Vec::new(),
        wants_annotations: false,
        wants_signatures: false,
        wants_fields: false,
        outline_for: None,
    };
    let emit = |e: Event| {
        let ok = etx.send(e).is_ok();
        wake();
        ok
    };

    let mut rendered_since_idle = false;
    loop {
        // Block only when there is nothing left to render.
        let first = if st.queue.is_empty() {
            if std::mem::take(&mut rendered_since_idle) {
                crate::engine::release_render_cache();
            }
            match rx.recv() {
                Ok(r) => Some(r),
                Err(_) => return,
            }
        } else {
            match rx.try_recv() {
                Ok(r) => Some(r),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return,
            }
        };

        if let Some(req) = first {
            if !handle(&mut st, req, &emit) {
                return;
            }
            continue; // drain all pending requests before rendering
        }

        let key = st.queue.remove(0);
        if key.generation != st.generation {
            continue;
        }
        let Some(engine) = &st.engine else { continue };
        rendered_since_idle = true;
        let scale = key.scale_milli as f32 / 1000.0;
        let rendered = if key.thumb {
            engine.render(key.page, scale).map(|image| Event::Rendered { key, image })
        } else {
            engine.render_rgb(key.page, scale).map(|page| Event::Page { key, page })
        };
        match rendered {
            Ok(event) => {
                if !emit(event) {
                    return;
                }
            }
            Err(message) => {
                emit(Event::RenderFailed { key, message });
            }
        }
    }
}

fn doc_info(st: &State) -> Option<DocInfo> {
    st.engine.as_ref().map(|e| DocInfo {
        path: e.path().to_path_buf(),
        title: e.title(),
        is_pdf: e.is_pdf(),
        dirty: e.is_dirty(),
        can_undo: e.can_undo(),
        can_redo: e.can_redo(),
        generation: st.generation,
        page_sizes: e.page_sizes().to_vec(),
    })
}

fn changed(st: &mut State, emit: &impl Fn(Event) -> bool) -> bool {
    st.generation += 1;
    st.queue.clear();
    match doc_info(st) {
        Some(info) => emit(Event::Doc(info)) && send_outline(st, emit) && send_annotations(st, emit) && send_signatures(st, emit) && send_fields(st, emit),
        None => true,
    }
}

fn send_outline(st: &mut State, emit: &impl Fn(Event) -> bool) -> bool {
    let Some(engine) = &st.engine else { return true };
    if st.outline_for == Some(engine.page_count()) {
        return true;
    }
    st.outline_for = Some(engine.page_count());
    emit(Event::Outline(engine.outline()))
}

fn open(st: &mut State, path: PathBuf, password: Option<&str>, emit: &impl Fn(Event) -> bool) -> bool {
    match Engine::open_with(&path, password) {
        Ok(engine) => {
            st.engine = Some(engine);
            st.outline_for = None;
            changed(st, emit)
        }
        Err(e) if e == NEEDS_PASSWORD => emit(Event::PasswordNeeded { path, wrong: false }),
        Err(e) if e == WRONG_PASSWORD => emit(Event::PasswordNeeded { path, wrong: true }),
        Err(e) => emit(Event::Error(format!("Could not open {}: {e}", path.display()))),
    }
}

fn send_fields(st: &State, emit: &impl Fn(Event) -> bool) -> bool {
    match &st.engine {
        Some(engine) if st.wants_fields => emit(Event::Fields {
            generation: st.generation,
            list: engine.form_fields(),
        }),
        _ => true,
    }
}

fn send_signatures(st: &State, emit: &impl Fn(Event) -> bool) -> bool {
    match &st.engine {
        Some(engine) if st.wants_signatures => emit(Event::Signatures {
            generation: st.generation,
            list: engine.signatures(),
        }),
        _ => true,
    }
}

fn send_annotations(st: &State, emit: &impl Fn(Event) -> bool) -> bool {
    match &st.engine {
        Some(engine) if st.wants_annotations => emit(Event::Annotations {
            generation: st.generation,
            list: engine.all_annotations(),
        }),
        _ => true,
    }
}

fn find_all(engine: &Engine, query: &str) -> Vec<(usize, HitQuad)> {
    let mut hits = Vec::new();
    if !query.is_empty() {
        for page in 0..engine.page_count() {
            if let Ok(quads) = engine.search_page(page, query) {
                hits.extend(quads.into_iter().map(|q| (page, q)));
            }
        }
    }
    hits
}

fn handle(st: &mut State, req: Request, emit: &impl Fn(Event) -> bool) -> bool {
    // Run an edit on the open document, then announce the new state.
    macro_rules! edit {
        ($f:expr) => {{
            let Some(engine) = st.engine.as_mut() else {
                return emit(Event::Error("No document is open".into()));
            };
            #[allow(clippy::redundant_closure_call)]
            match engine.edit($f) {
                Ok(_) => changed(st, emit),
                Err(e) => emit(Event::Error(e)),
            }
        }};
    }

    match req {
        Request::Undo | Request::Redo => {
            let Some(engine) = st.engine.as_mut() else { return true };
            let result = if matches!(req, Request::Redo) { engine.redo() } else { engine.undo() };
            st.outline_for = None;
            match result {
                Ok(()) => changed(st, emit),
                Err(e) => emit(Event::Error(e)),
            }
        }
        Request::Open(path) => open(st, path, None, emit),
        Request::OpenWithPassword { path, password } => open(st, path, Some(&password), emit),
        Request::Links { page } => match &st.engine {
            // A page whose links cannot be read simply has none.
            Some(engine) => emit(Event::Links {
                generation: st.generation,
                page,
                links: engine.links(page).unwrap_or_default(),
            }),
            None => true,
        },
        Request::WithEngine(job) => match &st.engine {
            Some(engine) => match job(engine) {
                Ok(text) => emit(Event::Done(text)),
                Err(e) => emit(Event::Error(e)),
            },
            None => emit(Event::Error("No document is open".into())),
        },
        Request::Want(keys) => {
            st.queue = keys
                .into_iter()
                .filter(|k| k.generation == st.generation)
                .collect();
            true
        }
        Request::Rotate { pages, delta } => edit!(|e: &mut Engine| e.rotate_pages(&pages, delta)),
        Request::Delete { pages } => edit!(|e: &mut Engine| e.delete_pages(&pages)),
        Request::Move { from, to } => {
            st.outline_for = None;
            edit!(|e: &mut Engine| e.move_page(from, to))
        }
        Request::Reorder { pages, before } => {
            st.outline_for = None;
            edit!(|e: &mut Engine| e.reorder_pages(&pages, before))
        }
        Request::InsertPdfs { paths, before } => edit!(|e: &mut Engine| {
            let mut at = before;
            for path in &paths {
                let added = e
                    .insert_pdf(path, at)
                    .map_err(|err| format!("{}: {err}", path.display()))?;
                at = at.map(|i| i + added);
            }
            Ok::<(), String>(())
        }),
        Request::Save { target } => {
            let Some(engine) = st.engine.as_mut() else {
                return emit(Event::Error("No document is open".into()));
            };
            match engine.save(target.as_deref()) {
                Ok(path) => changed(st, emit) && emit(Event::Saved(path)),
                Err(e) => {
                    // The engine may have been reopened from disk; resync the GUI either way.
                    changed(st, emit) && emit(Event::Error(e))
                }
            }
        }
        Request::Search { query } => {
            let Some(engine) = &st.engine else { return true };
            let hits = find_all(engine, &query);
            emit(Event::SearchResults { query, hits })
        }
        Request::WriteCopy { target } => {
            if let Some(engine) = &st.engine {
                let _ = engine.write_copy(&target);
            }
            true
        }
        Request::FindAll { query } => {
            let Some(engine) = st.engine.as_mut() else { return true };
            let hits = engine.find_everywhere(&query);
            emit(Event::FoundAll { query, hits })
        }
        Request::Redact { areas, terms, target } => {
            let Some(engine) = st.engine.as_mut() else {
                return emit(Event::Error("No document is open".into()));
            };
            let mut report = match engine.edit(|e| e.redact_for_sending(&areas, &terms)) {
                Ok(report) => report,
                Err(e) => return emit(Event::Error(e)),
            };
            match engine.save(Some(&target)) {
                Ok(path) => {
                    // Check the written copy, so the person knows before sending it.
                    report.left = engine.find_left(&terms);
                    changed(st, emit) && emit(Event::Redacted { path, report })
                }
                Err(e) => {
                    // Nothing was written: the document in the window goes back to how it was.
                    let _ = engine.undo();
                    changed(st, emit) && emit(Event::Error(e))
                }
            }
        }
        Request::PageText { page } => {
            let Some(engine) = &st.engine else { return true };
            match engine.page_text(page) {
                Ok(text) => emit(Event::PageText { page, text }),
                Err(e) => emit(Event::Error(e)),
            }
        }
        Request::PageLines { page } => {
            let Some(engine) = &st.engine else { return true };
            let lines = engine.page_lines(page).unwrap_or_default();
            emit(Event::PageLines { generation: st.generation, page, lines })
        }
        Request::SelectText { page, a, b, seq } => {
            let Some(engine) = &st.engine else { return true };
            let selection = engine.select_text(page, a, b).unwrap_or_default();
            emit(Event::Selection { page, seq, selection })
        }
        Request::ListAnnotations => {
            st.wants_annotations = true;
            send_annotations(st, emit)
        }
        Request::AddMarkup { page, kind, quads, author, contents, color } => {
            let Some(engine) = st.engine.as_mut() else { return true };
            match engine.edit(|e| e.add_markup(page, kind, &quads, &author, &contents, color)) {
                Ok(xref) => changed(st, emit) && emit(Event::AnnotationAdded { page, xref }),
                Err(e) => emit(Event::Error(e)),
            }
        }
        Request::AddNote { page, at, contents, author, color } => {
            let Some(engine) = st.engine.as_mut() else { return true };
            match engine.edit(|e| e.add_note(page, at, &contents, &author, color)) {
                Ok(xref) => changed(st, emit) && emit(Event::AnnotationAdded { page, xref }),
                Err(e) => emit(Event::Error(e)),
            }
        }
        Request::EditAnnotation { page, xref, contents } => {
            edit!(|e: &mut Engine| e.set_annotation_contents(page, xref, &contents))
        }
        Request::DeleteAnnotation { page, xref } => {
            edit!(|e: &mut Engine| e.delete_annotation(page, xref))
        }
        Request::StampSignature { page, rect, art, ink } => {
            edit!(|e: &mut Engine| e.stamp_signature(page, rect, &art, ink))
        }
        Request::PagesText { from, to } => {
            let Some(engine) = &st.engine else { return emit(Event::PagesText(Err("No document is open".into()))) };
            let result = engine.pages_text(from, to, 60_000).map(|(mut text, last)| {
                if last < to {
                    text.push_str(&format!("(Stopped after page {}. Call again from page {} for more.)\n", last + 1, last + 2));
                }
                text
            });
            emit(Event::PagesText(result))
        }
        Request::HighlightText { page, text, author, comment, color } => {
            edit!(|e: &mut Engine| e.highlight_text(page, &text, &author, &comment, color))
        }
        Request::ListFields => {
            st.wants_fields = true;
            send_fields(st, emit)
        }
        Request::SetField { page, xref, value } => {
            edit!(|e: &mut Engine| e.set_field_value(page, xref, &value))
        }
        Request::SetChecked { page, xref, checked } => {
            edit!(|e: &mut Engine| e.set_field_checked(page, xref, checked))
        }
        Request::ListSignatures => {
            st.wants_signatures = true;
            send_signatures(st, emit)
        }
        Request::SignDocument { target, p12, password, options } => {
            let Some(engine) = st.engine.as_mut() else {
                return emit(Event::Error("No document is open".into()));
            };
            let result = Identity::from_pkcs12(&p12, &password)
                .and_then(|identity| engine.sign_document(target.as_deref(), &identity, &options));
            match result {
                Ok(path) => changed(st, emit) && emit(Event::Signed(path)),
                // The engine may have gone back to the file on disk; resync the GUI either way.
                Err(e) => changed(st, emit) && emit(Event::Error(e)),
            }
        }
        Request::Close => {
            st.engine = None;
            st.generation += 1;
            st.queue.clear();
            emit(Event::Closed)
        }
    }
}

//! rogeha-core: the document engine behind Rogeha Reader.
//!
//! * [`engine`]: synchronous MuPDF wrapper (open, render, page operations, save, text).
//! * [`annotations`]: comments and markup as standard PDF annotations, and text selection.
//! * [`compress`]: shrink scanned PDFs by re-encoding their images (run in a helper process).
//! * [`ocr`]: recognise text in scans and add it as an invisible layer (run in a helper process).
//! * [`signature`]: stamp a drawn, typed or photographed signature onto a page.
//! * [`dsig`]: digital (certificate) signatures: sign with a PKCS#12 identity, verify.
//! * [`fonts`]: fonts installed on the computer, for documents that do not carry their own.
//! * [`forms`]: fill out PDF forms (text, checkboxes, radio buttons, dropdowns).
//! * [`worker`]: a background thread that owns the engine and talks to the GUI over channels.

pub mod annotations;
pub mod compress;
pub mod dsig;
pub mod engine;
pub mod fonts;
pub mod forms;
pub mod inuse;
pub mod ocr;
pub mod redact;
pub mod signature;
pub mod worker;

pub use annotations::{AnnotInfo, AnnotKind, COMMENT_PALETTE, MarkupKind, TextSelection, author_color};
pub use dsig::{Identity, SignOptions, SignatureInfo, SignatureStatus, format_time};
pub use compress::{CompressStats, Preset, compress_pdf, compress_pdf_with, subset_fonts};
pub use signature::{INK_BLACK, INK_BLUE, SignatureArt, load_signature_image, render_signature};
pub use ocr::{OcrStats, ocr_pdf};
pub use redact::{RedactArea, RedactReport};
pub use forms::{FieldKind, FormField};
pub use engine::{Engine, HitQuad, LinkTarget, OutlineItem, PageImage, PageLink, PageRgb, render_svg};
pub use worker::{DocInfo, Event, RenderKey, Request, Worker};

/// The SHA-256 of some bytes, as 64 lower-case hex digits (checking downloaded files).
pub fn sha256_hex(bytes: &[u8]) -> String {
    use rsa::sha2::{Digest, Sha256};
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

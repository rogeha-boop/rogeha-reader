//! Redaction: blacking out parts of pages for good.
//!
//! A black box drawn on top of a page hides nothing: the text under it can still be selected,
//! copied and read by any program. Redaction takes the content out instead. Under each marked
//! area MuPDF removes the text (visible text and the invisible text layer of a scan), the
//! picture dots (they are replaced in the picture itself, the rest of the picture stays) and the
//! drawings, and paints a black box where it was. Comments, links and form fields that overlap
//! an area are deleted too, and page thumbnails, which would still show the old page, are
//! dropped. The next save rewrites the whole file, so the removed content is not left in the
//! old bytes of the file either.

use mupdf::pdf::{PdfAnnotationType, PdfObject, PdfRedactImageMethod, PdfRedactLineArtMethod, PdfRedactOptions, PdfRedactTextMethod};
use mupdf::Rect;

use crate::engine::{Engine, HitQuad, Result, err};

/// An area to black out, in page points with the origin at the top left (as everywhere in
/// the engine), as (x0, y0, x1, y1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RedactArea {
    pub page: usize,
    pub rect: (f32, f32, f32, f32),
}

/// What a redaction did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RedactReport {
    pub areas: usize,
    pub pages: usize,
    /// Comments, links and form fields that overlapped an area or held a marked text, deleted.
    pub annotations_removed: usize,
    /// The hidden parts of the file that were taken out of the copy, in words.
    pub cleaned: Vec<String>,
    /// Where a marked text was still found in the written copy, in words. Empty is the goal.
    pub left: Vec<String>,
}

/// A text reduced to its letters and digits in lower case, so "CH93 0076" matches the
/// "ch930076" in a web address and "Hans+Zebrafink" matches "Hans Zebrafink".
fn squeezed(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// A PDF string as text: UTF-16 with its byte order mark, or one byte per letter.
fn text_of(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        bytes.iter().map(|&b| b as char).collect()
    }
}

fn string_of(obj: &PdfObject) -> Option<String> {
    obj.is_string().ok().filter(|s| *s)?;
    obj.as_bytes().ok().map(|b| text_of(&b))
}

/// Does a text hold any of the marked texts (each already [`squeezed`])?
fn holds(text: &str, terms: &[String]) -> bool {
    let text = squeezed(text);
    terms.iter().any(|t| !t.is_empty() && text.contains(t.as_str()))
}

/// Every string in an object and what it contains, a few levels deep, without following
/// references (those are looked at as objects of their own).
fn strings_in(obj: &PdfObject, depth: usize, out: &mut Vec<String>) {
    if depth > 6 || obj.is_indirect().unwrap_or(true) && depth > 0 {
        return;
    }
    if let Some(s) = string_of(obj) {
        out.push(s);
    } else if obj.is_array().unwrap_or(false) {
        for i in 0..obj.len().unwrap_or(0) as i32 {
            if let Ok(Some(item)) = obj.get_array(i) {
                strings_in(&item, depth + 1, out);
            }
        }
    } else if obj.is_dict().unwrap_or(false) {
        for i in 0..obj.dict_len().unwrap_or(0) as i32 {
            if let Ok(Some(value)) = obj.get_dict_val(i) {
                strings_in(&value, depth + 1, out);
            }
        }
    }
}

fn name_is(obj: Option<PdfObject>, name: &[u8]) -> bool {
    obj.and_then(|o| o.as_name().ok()).is_some_and(|n| n == name)
}

/// The value of a form field's widget, from the widget or from the field it belongs to.
fn field_value(widget: &PdfObject) -> Option<String> {
    let own = widget.get_dict("V").ok().flatten().and_then(|v| string_of(&v));
    own.or_else(|| {
        let parent = widget.get_dict("Parent").ok().flatten()?.resolve().ok().flatten()?;
        string_of(&parent.get_dict("V").ok().flatten()?)
    })
}

/// Delete `keys` from a dictionary; true if one was there.
fn drop_keys(obj: &mut PdfObject, keys: &[&str]) -> bool {
    let mut any = false;
    for key in keys {
        if obj.get_dict(*key).ok().flatten().is_some() && obj.dict_delete(*key).is_ok() {
            any = true;
        }
    }
    any
}

const OPTIONS: PdfRedactOptions = PdfRedactOptions {
    black_boxes: true,
    // Only the dots under the area are blacked out; the rest of a picture (a logo, a scan) stays.
    image_method: PdfRedactImageMethod::Pixels,
    // Lines and shapes inside an area go; a table's frame running through it stays.
    line_art: PdfRedactLineArtMethod::RemoveIfCovered,
    text: PdfRedactTextMethod::Remove,
};

fn normalised((x0, y0, x1, y1): (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
}

fn overlaps(a: (f32, f32, f32, f32), b: &Rect) -> bool {
    a.0 < b.x1 && b.x0 < a.2 && a.1 < b.y1 && b.y0 < a.3
}

impl Engine {
    /// Black out the given areas for good (see the module notes). Areas smaller than half a
    /// point are ignored. Works on PDF files only; one undo step.
    pub fn redact(&mut self, areas: &[RedactArea]) -> Result<RedactReport> {
        let areas: Vec<RedactArea> = areas
            .iter()
            .map(|a| RedactArea { page: a.page, rect: normalised(a.rect) })
            .filter(|a| a.rect.2 - a.rect.0 >= 0.5 && a.rect.3 - a.rect.1 >= 0.5)
            .collect();
        if areas.is_empty() {
            return Err("Mark an area to black out first".into());
        }
        if let Some(a) = areas.iter().find(|a| a.page >= self.page_count()) {
            return Err(format!("Page {} does not exist", a.page + 1));
        }
        self.pdf_mut()?;
        let mut pages: Vec<usize> = areas.iter().map(|a| a.page).collect();
        pages.sort_unstable();
        pages.dedup();

        let mut report = RedactReport { areas: areas.len(), pages: pages.len(), ..Default::default() };
        for &page in &pages {
            let here: Vec<(f32, f32, f32, f32)> = areas.iter().filter(|a| a.page == page).map(|a| a.rect).collect();
            let mut p = self.pdf_mut()?.load_pdf_page(page as i32).map_err(err)?;

            // Whatever sits on top of the page in an area goes first: a comment there could
            // quote what is being hidden, a link could point at it, a field could hold it.
            let covered: Vec<_> = p
                .annotations()
                .filter(|a| a.r#type().is_ok_and(|t| t != PdfAnnotationType::Redact))
                .filter(|a| a.rect().or_else(|_| a.bounds()).is_ok_and(|r| here.iter().any(|&h| overlaps(h, &r))))
                .collect();
            report.annotations_removed += covered.len();
            for annot in covered {
                p.delete_annotation(annot).map_err(err)?;
            }
            // Links are stored as annotations too, but MuPDF keeps them apart: take them out of
            // the page's /Annots list by hand. Their /Rect is in PDF space (origin bottom left).
            let ctm = p.ctm().map_err(err)?;
            if let Some(mut list) = p.object().get_dict("Annots").map_err(err)?.and_then(|a| a.resolve().ok().flatten()) {
                for i in (0..list.len().map_err(err)? as i32).rev() {
                    let Some(entry) = list.get_array(i).map_err(err)?.and_then(|e| e.resolve().ok().flatten()) else { continue };
                    let is_link = entry.get_dict("Subtype").ok().flatten().and_then(|s| s.as_name().ok()).is_some_and(|n| n == b"Link");
                    let Some(r) = entry.get_dict("Rect").ok().flatten().filter(|_| is_link) else { continue };
                    let n = |k: i32| r.get_array(k).ok().flatten().and_then(|v| v.as_float().ok()).unwrap_or(0.0);
                    let (a, b, c, d) = (n(0), n(1), n(2), n(3));
                    let rect = Rect::new(a.min(c), b.min(d), a.max(c), b.max(d)).transform(&ctm);
                    if here.iter().any(|&h| overlaps(h, &rect)) {
                        list.array_delete(i).map_err(err)?;
                        report.annotations_removed += 1;
                    }
                }
            }

            for &(x0, y0, x1, y1) in &here {
                let mut annot = p.create_annotation(PdfAnnotationType::Redact).map_err(err)?;
                annot.set_rect(Rect::new(x0, y0, x1, y1)).map_err(err)?;
            }
            p.apply_redactions_with_options(OPTIONS).map_err(err)?;

            // A thumbnail picture stored with the page would still show what was there.
            let mut obj = p.object();
            if obj.get_dict("Thumb").ok().flatten().is_some() {
                obj.dict_delete("Thumb").map_err(err)?;
            }
            let _ = p.update();
        }
        self.mark_removed_content();
        Ok(report)
    }

    /// Every place a text appears on the pages, also on layers that are switched off and where
    /// a word is broken over two lines with a hyphen. For marking it to black out.
    pub fn find_everywhere(&mut self, query: &str) -> Vec<(usize, HitQuad)> {
        let query = query.trim();
        if query.is_empty() {
            return Vec::new();
        }
        let layers = self.show_all_layers();
        let mut hits = Vec::new();
        for page in 0..self.page_count() {
            for quad in self.search_page_joined(page, query).unwrap_or_default() {
                hits.push((page, quad));
            }
        }
        self.restore_layers(&layers);
        hits
    }

    /// Black out a copy for sending: the marked `areas`, and everything that holds one of the
    /// `terms` given to "Mark everywhere", wherever it is in the file. One undo step; save the
    /// result to a new file, then check it with [`Engine::find_left`].
    ///
    /// * The terms are found on the pages with hidden layers switched on and hyphenated words
    ///   joined, and blacked out there.
    /// * Comments and links that mention a term are deleted, wherever they are. Form fields that
    ///   hold one are deleted, and blacked out where they were shown.
    /// * Bookmarks and document properties that mention a term are deleted.
    /// * What a reader never shows as part of a page is taken out of the copy: document
    ///   scripts, private application data, the metadata block, and the tag tree with its
    ///   alternative and replacement texts.
    pub fn redact_for_sending(&mut self, areas: &[RedactArea], terms: &[String]) -> Result<RedactReport> {
        self.pdf_mut()?;
        let squeezed_terms: Vec<String> = terms.iter().map(|t| squeezed(t)).filter(|t| !t.is_empty()).collect();
        let mut areas = areas.to_vec();
        let mut removed = 0;
        let mut cleaned: Vec<String> = Vec::new();
        let layers = self.show_all_layers();
        let result = (|| -> Result<()> {
            for term in terms {
                for (page, quad) in self.find_everywhere_shown(term) {
                    let xs = quad.iter().map(|p| p.0);
                    let ys = quad.iter().map(|p| p.1);
                    let (x0, x1) = (xs.clone().fold(f32::MAX, f32::min), xs.fold(f32::MIN, f32::max));
                    let (y0, y1) = (ys.clone().fold(f32::MAX, f32::min), ys.fold(f32::MIN, f32::max));
                    areas.push(RedactArea { page, rect: (x0 - 1.0, y0 - 1.0, x1 + 1.0, y1 + 1.0) });
                }
            }
            if !squeezed_terms.is_empty() {
                for page in 0..self.page_count() {
                    removed += self.drop_mentions(page, &squeezed_terms, &mut areas)?;
                }
                cleaned.extend(self.drop_named_parts(&squeezed_terms)?);
            }
            Ok(())
        })();
        let applied = result.and_then(|()| match areas.is_empty() {
            true => Ok(RedactReport::default()),
            false => self.redact(&areas),
        });
        self.restore_layers(&layers);
        let mut report = applied?;
        report.annotations_removed += removed;
        cleaned.extend(self.drop_hidden_parts()?);
        cleaned.sort();
        cleaned.dedup();
        report.cleaned = cleaned;
        self.mark_removed_content();
        Ok(report)
    }

    /// Like [`Engine::find_everywhere`], for when the layers are already all shown.
    fn find_everywhere_shown(&self, query: &str) -> Vec<(usize, HitQuad)> {
        (0..self.page_count())
            .flat_map(|page| self.search_page_joined(page, query.trim()).unwrap_or_default().into_iter().map(move |q| (page, q)))
            .collect()
    }

    /// Delete the comments, links and form fields of a page that mention a term. A field that
    /// was shown on the page gets a box where it was. Returns how many were deleted.
    fn drop_mentions(&mut self, page: usize, terms: &[String], areas: &mut Vec<RedactArea>) -> Result<usize> {
        let mut removed = 0;
        let mut p = self.pdf_mut()?.load_pdf_page(page as i32).map_err(err)?;
        let mut doomed = Vec::new();
        for annot in p.annotations() {
            let kind = annot.r#type().ok();
            if kind == Some(PdfAnnotationType::Redact) {
                continue;
            }
            let obj = annot.object();
            let mut texts = Vec::new();
            for key in ["Contents", "T", "Subj", "RC", "TU"] {
                if let Some(s) = obj.get_dict(key).ok().flatten().and_then(|v| string_of(&v)) {
                    texts.push(s);
                }
            }
            let is_widget = kind == Some(PdfAnnotationType::Widget);
            if is_widget {
                texts.extend(field_value(&obj));
            }
            if texts.iter().any(|t| holds(t, terms)) {
                // A field shown on the page drew its value there: black out where it was.
                let hidden = annot.flags().map(|f| f.bits() & 2 != 0).unwrap_or(false);
                if is_widget && !hidden {
                    if let Ok(r) = annot.rect() {
                        areas.push(RedactArea { page, rect: (r.x0, r.y0, r.x1, r.y1) });
                    }
                }
                doomed.push(annot);
            }
        }
        removed += doomed.len();
        for annot in doomed {
            p.delete_annotation(annot).map_err(err)?;
        }
        // Links and form fields are not in MuPDF's list of annotations; look at the page's
        // /Annots by hand. Their /Rect is in PDF space (origin bottom left).
        let ctm = p.ctm().map_err(err)?;
        if let Some(mut list) = p.object().get_dict("Annots").map_err(err)?.and_then(|a| a.resolve().ok().flatten()) {
            for i in (0..list.len().map_err(err)? as i32).rev() {
                let Some(entry) = list.get_array(i).map_err(err)?.and_then(|e| e.resolve().ok().flatten()) else { continue };
                let subtype = entry.get_dict("Subtype").ok().flatten();
                let is_widget = name_is(subtype.as_ref().and_then(|s| s.try_clone().ok()), b"Widget");
                let mut texts = Vec::new();
                if name_is(subtype, b"Link") {
                    strings_in(&entry, 0, &mut texts);
                    if let Some(action) = entry.get_dict("A").ok().flatten().and_then(|a| a.resolve().ok().flatten()) {
                        strings_in(&action, 0, &mut texts);
                    }
                } else if is_widget {
                    texts.extend(field_value(&entry));
                    for key in ["TU", "Contents"] {
                        texts.extend(entry.get_dict(key).ok().flatten().and_then(|v| string_of(&v)));
                    }
                } else {
                    continue;
                }
                if !texts.iter().any(|t| holds(t, terms)) {
                    continue;
                }
                // A field shown on the page drew its value there: black out where it was.
                let hidden = entry.get_dict("F").ok().flatten().and_then(|f| f.as_int().ok()).is_some_and(|f| f & 2 != 0);
                if is_widget && !hidden {
                    if let Some(r) = entry.get_dict("Rect").ok().flatten() {
                        let n = |k: i32| r.get_array(k).ok().flatten().and_then(|v| v.as_float().ok()).unwrap_or(0.0);
                        let (a, b, c, d) = (n(0), n(1), n(2), n(3));
                        let rect = Rect::new(a.min(c), b.min(d), a.max(c), b.max(d)).transform(&ctm);
                        areas.push(RedactArea { page, rect: (rect.x0, rect.y0, rect.x1, rect.y1) });
                    }
                }
                list.array_delete(i).map_err(err)?;
                removed += 1;
            }
        }
        let _ = p.update();
        Ok(removed)
    }

    /// Form field values, bookmarks and document properties that mention a term.
    fn drop_named_parts(&mut self, terms: &[String]) -> Result<Vec<String>> {
        let mut cleaned = Vec::new();
        let doc = self.pdf_mut()?;
        let catalog = doc.catalog().map_err(err)?;

        // Fields whose widgets were deleted are still listed in the form, with their value.
        if let Some(fields) = catalog.get_dict("AcroForm").ok().flatten().and_then(|f| f.get_dict("Fields").ok().flatten()) {
            fn walk(field: PdfObject, terms: &[String], depth: usize, found: &mut bool) {
                let Ok(Some(mut field)) = field.resolve() else { return };
                for key in ["V", "DV"] {
                    if field.get_dict(key).ok().flatten().and_then(|v| string_of(&v)).is_some_and(|v| holds(&v, terms)) {
                        let _ = field.dict_delete(key);
                        // The field's picture still shows the value.
                        let _ = field.dict_delete("AP");
                        *found = true;
                    }
                }
                if depth < 8 {
                    if let Some(kids) = field.get_dict("Kids").ok().flatten() {
                        for i in 0..kids.len().unwrap_or(0) as i32 {
                            if let Ok(Some(kid)) = kids.get_array(i) {
                                walk(kid, terms, depth + 1, found);
                            }
                        }
                    }
                }
            }
            let mut found = false;
            let mut fields = fields.resolve().ok().flatten().unwrap_or(fields);
            for i in (0..fields.len().unwrap_or(0) as i32).rev() {
                let Ok(Some(field)) = fields.get_array(i) else { continue };
                let own = field.resolve().ok().flatten().and_then(|f| f.get_dict("V").ok().flatten()).and_then(|v| string_of(&v));
                if own.is_some_and(|v| holds(&v, terms)) {
                    // The whole field goes, so no form lists it any more.
                    let _ = fields.array_delete(i);
                    found = true;
                } else {
                    walk(field, terms, 0, &mut found);
                }
            }
            if found {
                cleaned.push("the marked text in form fields".to_owned());
            }
        }

        // Bookmarks: one that names the text could be renamed, but the rest of the list says
        // what the document is about; all go.
        let mut outline_texts = Vec::new();
        if let Some(outlines) = catalog.get_dict("Outlines").ok().flatten() {
            let mut item = outlines.get_dict("First").ok().flatten();
            let mut steps = 0;
            while let Some(it) = item.and_then(|i| i.resolve().ok().flatten()) {
                strings_in(&it, 0, &mut outline_texts);
                item = it.get_dict("Next").ok().flatten();
                steps += 1;
                if steps > 10_000 {
                    break;
                }
            }
        }
        if outline_texts.iter().any(|t| holds(t, terms)) {
            doc.delete_outlines().map_err(err)?;
            let mut catalog = doc.catalog().map_err(err)?;
            drop_keys(&mut catalog, &["Outlines"]);
            cleaned.push("the bookmarks".to_owned());
        }

        // Document properties (title, subject, keywords, author...).
        if let Some(mut info) = doc.trailer().map_err(err)?.get_dict("Info").ok().flatten().and_then(|i| i.resolve().ok().flatten()) {
            let mut doomed = Vec::new();
            for i in 0..info.dict_len().unwrap_or(0) as i32 {
                let (Ok(Some(key)), Ok(Some(value))) = (info.get_dict_key(i), info.get_dict_val(i)) else { continue };
                if string_of(&value).is_some_and(|v| holds(&v, terms)) {
                    if let Ok(name) = key.as_name() {
                        doomed.push(String::from_utf8_lossy(&name).into_owned());
                    }
                }
            }
            for key in &doomed {
                let _ = info.dict_delete(key.as_str());
            }
            if !doomed.is_empty() {
                cleaned.push("document properties that mentioned it".to_owned());
            }
        }
        Ok(cleaned)
    }

    /// The parts of a file a reader never shows on a page, taken out of a copy for sending.
    fn drop_hidden_parts(&mut self) -> Result<Vec<String>> {
        let mut cleaned = Vec::new();
        let count = self.page_count();
        let doc = self.pdf_mut()?;
        let mut catalog = doc.catalog().map_err(err)?;
        let mut scripts = drop_keys(&mut catalog, &["AA"]);
        if let Some(action) = catalog.get_dict("OpenAction").ok().flatten().and_then(|a| a.resolve().ok().flatten()) {
            if name_is(action.get_dict("S").ok().flatten(), b"JavaScript") {
                scripts |= drop_keys(&mut catalog, &["OpenAction"]);
            }
        }
        if let Some(mut names) = catalog.get_dict("Names").ok().flatten().and_then(|n| n.resolve().ok().flatten()) {
            scripts |= drop_keys(&mut names, &["JavaScript"]);
        }
        if drop_keys(&mut catalog, &["Metadata"]) {
            cleaned.push("the metadata block".to_owned());
        }
        let mut private = drop_keys(&mut catalog, &["PieceInfo"]);
        if drop_keys(&mut catalog, &["StructTreeRoot", "MarkInfo"]) {
            cleaned.push("the tags for screen readers, with their alternative and replacement texts".to_owned());
        }
        for page in 0..count {
            let Ok(Some(mut p)) = doc.find_page(page as i32).map(Some) else { continue };
            scripts |= drop_keys(&mut p, &["AA"]);
            private |= drop_keys(&mut p, &["PieceInfo"]);
            drop_keys(&mut p, &["Metadata", "StructParents"]);
            if let Some(list) = p.get_dict("Annots").ok().flatten().and_then(|a| a.resolve().ok().flatten()) {
                for i in 0..list.len().unwrap_or(0) as i32 {
                    if let Ok(Some(mut annot)) = list.get_array(i).map(|a| a.and_then(|a| a.resolve().ok().flatten())) {
                        scripts |= drop_keys(&mut annot, &["AA"]);
                        let script_action = annot
                            .get_dict("A")
                            .ok()
                            .flatten()
                            .and_then(|a| a.resolve().ok().flatten())
                            .is_some_and(|a| name_is(a.get_dict("S").ok().flatten(), b"JavaScript"));
                        if script_action {
                            scripts |= drop_keys(&mut annot, &["A"]);
                        }
                    }
                }
            }
        }
        if scripts {
            cleaned.push("document scripts".to_owned());
        }
        if private {
            cleaned.push("private application data".to_owned());
        }
        Ok(cleaned)
    }

    /// Where the marked texts can still be found in this (written) document: on the pages,
    /// with hidden layers shown, and anywhere in the file's objects. In words, for the person
    /// about to send it. Empty is the goal.
    pub fn find_left(&mut self, terms: &[String]) -> Vec<String> {
        let terms: Vec<&String> = terms.iter().filter(|t| !squeezed(t).is_empty()).collect();
        if terms.is_empty() || !self.is_pdf() {
            return Vec::new();
        }
        let mut left = Vec::new();
        let layers = self.show_all_layers();
        for page in 0..self.page_count() {
            if terms.iter().any(|t| !self.search_page_joined(page, t.trim()).unwrap_or_default().is_empty()) {
                left.push(format!("the text of page {}", page + 1));
            }
        }
        self.restore_layers(&layers);

        let squeezed_terms: Vec<String> = terms.iter().map(|t| squeezed(t)).collect();
        // In stream bytes, look for the text as written, with and without its spaces; squeezing
        // a stream would match numbers that only happen to stand next to each other.
        let raw_terms: Vec<Vec<u8>> = terms
            .iter()
            .flat_map(|t| [t.trim().to_lowercase(), t.split_whitespace().collect::<String>().to_lowercase()])
            .filter(|t| t.len() >= 4)
            .map(String::into_bytes)
            .collect();
        let Some(doc) = self.pdf() else { return left };
        let mut objects = 0;
        for i in 1..doc.count_objects().unwrap_or(0) as i32 {
            let Ok(Some(obj)) = doc.new_indirect(i, 0).and_then(|o| o.resolve()) else { continue };
            let mut texts = Vec::new();
            strings_in(&obj, 0, &mut texts);
            let mut found = texts.iter().any(|t| holds(t, &squeezed_terms));
            // Picture dots are no text, and random bytes would match a short text by chance.
            let picture = name_is(obj.get_dict("Subtype").ok().flatten(), b"Image");
            // MuPDF knows a stream by its reference, not by the dictionary it resolves to.
            let stream = doc.new_indirect(i, 0).and_then(|o| o.is_stream()).unwrap_or(false);
            if !found && !picture && stream {
                if let Ok(bytes) = doc.new_indirect(i, 0).and_then(|o| o.read_stream()) {
                    let lower = bytes.to_ascii_lowercase();
                    let utf16 = text_of(&[&[0xFE, 0xFF][..], &bytes].concat()).to_lowercase().into_bytes();
                    found = raw_terms.iter().any(|t| {
                        lower.windows(t.len()).any(|w| w == t.as_slice()) || utf16.windows(t.len()).any(|w| w == t.as_slice())
                    });
                }
            }
            if found {
                objects += 1;
            }
        }
        if objects > 0 {
            left.push(format!("{objects} place{} inside the file", if objects == 1 { "" } else { "s" }));
        }
        left
    }
}

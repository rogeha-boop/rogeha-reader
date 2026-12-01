//! Damaged files must give an error or an empty answer, never end the reader.

use std::path::PathBuf;

fn scratch(name: &str, bytes: &[u8]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rogeha-damaged-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

/// A one-page PDF whose only table-of-contents entry has no title (no cross-reference table,
/// so MuPDF rebuilds it, as it does for a damaged file).
const UNTITLED_OUTLINE: &[u8] = b"%PDF-1.7
1 0 obj
<</Type/Catalog/Pages 2 0 R/Outlines 4 0 R>>
endobj
2 0 obj
<</Type/Pages/Count 1/Kids[3 0 R]>>
endobj
3 0 obj
<</Type/Page/MediaBox[0 0 200 200]/Parent 2 0 R>>
endobj
4 0 obj
<</Type/Outlines/Count 2/First 5 0 R/Last 6 0 R>>
endobj
5 0 obj
<</Parent 4 0 R/Next 6 0 R/Dest[3 0 R/XYZ 0 200 0]>>
endobj
6 0 obj
<</Parent 4 0 R/Prev 5 0 R/Title(Second)/Dest[3 0 R/XYZ 0 100 0]>>
endobj
trailer
<</Root 1 0 R>>
%%EOF
";

#[test]
fn an_outline_entry_without_a_title_is_read_not_fatal() {
    let path = scratch("untitled-outline.pdf", UNTITLED_OUTLINE);
    let engine = rogeha_core::Engine::open(&path).expect("the file opens");
    let outline = engine.outline();
    let titles: Vec<&str> = outline.iter().map(|item| item.title.as_str()).collect();
    assert_eq!(titles, ["", "Second"]);
    assert!(outline.iter().all(|item| item.page == Some(0)), "{outline:?}");
    let _ = std::fs::remove_file(path);
}

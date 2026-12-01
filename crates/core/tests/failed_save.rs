//! A save that cannot replace the file keeps every change, still unsaved.
//!
//! In a file of its own: it starts another program to hold the document open, and a program
//! started on Windows takes along the files other tests in the same run have open.

#![cfg(windows)]

use std::os::windows::fs::OpenOptionsExt;

use mupdf::Size;
use mupdf::pdf::PdfDocument;
use rogeha_core::Engine;

#[test]
fn a_failed_save_keeps_the_changes() {
    let dir = std::env::temp_dir().join("rogeha-reader-tests");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("busy-{}.pdf", std::process::id()));
    let mut doc = PdfDocument::new();
    doc.new_page(Size::new(100.0, 200.0)).unwrap();
    doc.save(path.to_str().unwrap()).unwrap();
    drop(doc);

    let mut engine = Engine::open(&path).unwrap();
    engine.edit(|e| e.rotate_pages(&[0], 90)).unwrap();
    let turned = |e: &Engine| e.page_sizes()[0] == (200.0, 100.0);

    // Another program holds the file open, as a second reader window does.
    let ready = path.with_extension("ready");
    let script = format!(
        "$f=[IO.File]::Open('{}','Open','Read','Read'); New-Item -ItemType File '{}' | Out-Null; Start-Sleep 60",
        path.display(),
        ready.display()
    );
    let mut other = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &script]).spawn().unwrap();
    let started = std::time::Instant::now();
    while !ready.exists() && started.elapsed().as_secs() < 30 {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let message = engine.save(None).unwrap_err();
    other.kill().unwrap();
    other.wait().unwrap();
    let _ = std::fs::remove_file(&ready);
    assert!(message.contains("is open in") && message.contains("Save as"), "a plain message: {message}");
    assert!(engine.is_dirty() && engine.can_undo() && turned(&engine), "still unsaved, Undo still works");

    // This program's own other handle (another tab) is not found by asking Windows; the swap
    // fails, and the reader carries on from the written copy.
    let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
    let message = engine.save(None).unwrap_err();
    assert!(message.contains("Your changes are still here"), "{message}");
    assert!(engine.is_dirty() && turned(&engine), "still unsaved, still turned");
    assert_eq!(Engine::open(&path).unwrap().page_sizes()[0], (100.0, 200.0), "the file is unchanged");
    drop(held);

    // A recovery copy can be written meanwhile without touching the document.
    let copy = path.with_extension("recovery.pdf");
    engine.edit(|e| e.rotate_pages(&[0], 90)).unwrap();
    engine.write_copy(&copy).unwrap();
    assert!(engine.is_dirty() && engine.can_undo(), "still unsaved, Undo still there");
    assert_eq!(Engine::open(&copy).unwrap().page_sizes()[0], (100.0, 200.0), "the copy has both turns");
    engine.undo().unwrap();
    assert!(turned(&engine), "undo after writing a copy works");
    std::fs::remove_file(&copy).unwrap();

    // Once the file is free, saving works and writes the change.
    engine.save(None).unwrap();
    assert!(!engine.is_dirty());
    drop(engine);
    assert_eq!(Engine::open(&path).unwrap().page_sizes()[0], (200.0, 100.0));
    std::fs::remove_file(path).unwrap();
}

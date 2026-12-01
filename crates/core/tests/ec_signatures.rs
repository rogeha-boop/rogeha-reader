//! Signatures made with elliptic-curve keys (ECDSA on P-256, P-384 and P-521), checked on files
//! signed by another program (pyHanko; see `fixtures/ec/make_ec_signed.py`).

use std::path::{Path, PathBuf};

use rogeha_core::{COMMENT_PALETTE, Engine, SignatureStatus};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ec").join(name)).unwrap()
}

/// A copy to work on, so the fixture itself never changes.
fn scratch(test: &str, name: &str, bytes: &[u8]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rogeha-ec-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{test}-{name}"));
    std::fs::write(&path, bytes).unwrap();
    path
}

const SIGNED: [(&str, &str); 3] = [
    ("p256-sha256.pdf", "EC Test p256-sha256"),
    ("p384-sha384.pdf", "EC Test p384-sha384"),
    ("p521-sha512.pdf", "EC Test p521-sha512"),
];

#[test]
fn elliptic_curve_signatures_are_checked() {
    for (name, signer) in SIGNED {
        let path = scratch("checked", name, &fixture(name));
        let sigs = Engine::open(&path).unwrap().signatures();
        assert_eq!(sigs.len(), 1, "{name}");
        let s = &sigs[0];
        assert_eq!(s.status, SignatureStatus::Intact, "{name}");
        assert_eq!(s.signer, signer);
        assert!(s.covers_whole_file && s.self_signed && s.certificate_valid_at_signing, "{name}: {s:?}");
        let _ = std::fs::remove_file(path);
    }
}

#[test]
fn a_changed_byte_breaks_an_elliptic_curve_signature() {
    for (name, _) in SIGNED {
        let mut bytes = fixture(name);
        // A digit of the page size, which lies in the signed part (the page text is compressed).
        let mediabox = bytes.windows(9).position(|w| w == b"/MediaBox").expect("a page size in the file");
        let digit = mediabox + bytes[mediabox..].iter().position(|b| (b'1'..=b'8').contains(b)).unwrap();
        bytes[digit] += 1;
        let path = scratch("changed", name, &bytes);
        let sigs = Engine::open(&path).unwrap().signatures();
        assert!(matches!(&sigs[0].status, SignatureStatus::Broken(_)), "{name}: {:?}", sigs[0].status);
        let _ = std::fs::remove_file(path);
    }
}

#[test]
fn a_comment_added_later_keeps_an_elliptic_curve_signature_intact() {
    let (name, _) = SIGNED[0];
    let path = scratch("comment", name, &fixture(name));
    let mut engine = Engine::open(&path).unwrap();
    engine.add_note(0, (300.0, 300.0), "Seen", "Bob", COMMENT_PALETTE[1]).unwrap();
    engine.save(None).unwrap();
    let sigs = engine.signatures();
    assert_eq!(sigs[0].status, SignatureStatus::Intact);
    assert!(!sigs[0].covers_whole_file);
    assert_eq!(sigs[0].added_after, vec!["comments or markup".to_owned()]);
    drop(engine);
    let _ = std::fs::remove_file(path);
}

#[test]
fn other_curves_are_named_as_not_checkable_with_their_signer() {
    let path = scratch("other", "ed25519.pdf", &fixture("ed25519.pdf"));
    let sigs = Engine::open(&path).unwrap().signatures();
    assert!(matches!(&sigs[0].status, SignatureStatus::Unsupported(why) if why.contains("P-256")), "{:?}", sigs[0].status);
    assert_eq!(sigs[0].signer, "EC Test ed25519");
    let _ = std::fs::remove_file(path);
}

//! A small log file, `log.txt` in the data folder, that a person can send when something went
//! wrong. It holds the reader's version when it starts and the messages it showed as errors,
//! with the time. Messages can name a file; no document's content is ever written to it. It
//! is kept below half a megabyte: when it grows past that, the older half goes.

use std::io::Write;

const LIMIT: u64 = 512 * 1024;

fn file() -> std::path::PathBuf {
    super::app_data_dir().join("log.txt")
}

/// Add a line, with the time (UTC).
pub(super) fn line(text: &str) {
    let path = file();
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LIMIT) {
        if let Ok(old) = std::fs::read(&path) {
            let half = &old[old.len() / 2..];
            let start = half.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
            let _ = super::write_file_safely(&path, &half[start..]);
        }
    }
    let _ = std::fs::create_dir_all(super::app_data_dir());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let one_line = text.replace(['\r', '\n'], " ");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {one_line}", rogeha_core::format_time(now));
    }
}

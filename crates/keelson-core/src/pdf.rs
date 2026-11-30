//! Keelson's own PDF writer for block layouts: not yet (the next step).
use crate::blocks::Doc;

/// A PDF made, with what drawing it noted.
pub struct Output {
    pub bytes: Vec<u8>,
    pub pages: usize,
    pub warnings: Vec<String>,
}

/// Draws a document as a PDF.
pub fn render(_d: &Doc) -> Result<Output, String> {
    Err("Keelson does not draw PDFs yet; open the HTML and print it from the browser".into())
}

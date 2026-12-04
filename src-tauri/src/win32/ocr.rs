//! Offline OCR (`Windows.Media.Ocr`) and the PII redactor (PRD §8.2, §11.2). 100% local.
//! Owner: WS-4.

use crate::imaging::Frame;
use crate::ipc::{OcrResult, Redaction};

/// Recognize text in `frame` with the user's profile languages. Blocking (wrap in
/// `spawn_blocking`). Rectangles are in the frame's pixel space. Frames larger than
/// `OcrEngine::MaxImageDimension` are scaled down internally and rectangles scaled back.
pub fn recognize(_frame: &Frame) -> anyhow::Result<OcrResult> {
    todo!("WS-4")
}

/// `true` when at least one OCR language pack is installed.
pub fn available() -> bool {
    todo!("WS-4")
}

/// Find emails, phone numbers and credit-card numbers (Luhn-checked) in OCR output and return
/// the bounding boxes of the words that make them up, padded by a couple of px.
pub fn find_pii(_ocr: &OcrResult) -> Vec<Redaction> {
    todo!("WS-4")
}

/// OCR + `find_pii` + `Frame::black_out` in one step. Returns how many regions were masked.
/// Used for the optional pre-send auto-redaction.
pub fn redact_frame(_frame: &mut Frame) -> anyhow::Result<usize> {
    todo!("WS-4")
}

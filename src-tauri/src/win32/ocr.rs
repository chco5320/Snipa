//! Offline OCR (`Windows.Media.Ocr`) and the PII redactor (PRD §8.2, §11.2). 100% local.
//! Owner: WS-4.

use std::borrow::Cow;
use std::ops::Range;

use anyhow::{anyhow, bail, Context};
use fast_image_resize as fir;
use once_cell::sync::Lazy;
use regex::Regex;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

use crate::imaging::Frame;
use crate::ipc::{ImgRect, OcrLine, OcrResult, OcrWord, PiiKind, Redaction};

/// Screen text is small, and the recognizer needs more pixels per glyph than a 9 pt UI font
/// has. Enlarging the image first fixes much of that. Measured with `perf_ocr_upscale_table`
/// (Segoe UI, words of a 28 word paragraph read exactly, as is -> doubled): 9 px 4 -> 14,
/// 10 px 6 -> 19, 11 px 23 -> 25, 12 px and larger unchanged. Tripling gains a little more at
/// 9 px for twice the time. So every frame that stays within the limits below is doubled.
const UPSCALE: f32 = 2.0;
/// Pixel budget for the enlarged image; keeps recognition time bounded on large captures.
const UPSCALE_MAX_PIXELS: u64 = 8_000_000;
/// Padding around a redaction, in image px, so anti-aliased glyph edges are covered too.
const REDACTION_PAD: f32 = 2.0;

/// Recognize text in `frame` with the user's profile languages. Blocking (wrap in
/// `spawn_blocking`). Rectangles are in the frame's pixel space. Frames larger than
/// `OcrEngine::MaxImageDimension` are scaled down internally and rectangles scaled back.
pub fn recognize(frame: &Frame) -> anyhow::Result<OcrResult> {
    with_engine(|engine| {
        let max_dimension = OcrEngine::MaxImageDimension().context("query the OCR size limit")?;
        recognize_scaled(engine, frame, pick_scale(frame.width, frame.height, max_dimension))
    })
}

/// `true` when at least one OCR language pack is installed.
pub fn available() -> bool {
    with_engine(|_| Ok(())).is_ok()
}

/// Find emails, phone numbers and credit-card numbers (Luhn-checked) in OCR output and return
/// the bounding boxes of the words that make them up, padded by a couple of px.
///
/// Only what the recognizer read can be found. Known gap: the Windows recognizer discards a
/// whole line when it contains four or more identical thin strokes in a row ("1111", "llll",
/// "IIII"), at any size or scale, so a card number such as 4111 1111 1111 1111 is never seen.
pub fn find_pii(ocr: &OcrResult) -> Vec<Redaction> {
    let mut found = Vec::new();
    for line in &ocr.lines {
        // The recognizer splits "(555) 123-4567" and "4111 1111 1111 1111" into several words,
        // so matching runs over the whole line; each match is then mapped back to the words
        // it touches. The line is rebuilt from its words to know exactly where each one sits.
        let mut text = String::new();
        let mut spans: Vec<(Range<usize>, ImgRect)> = Vec::with_capacity(line.words.len());
        for word in &line.words {
            if !text.is_empty() {
                text.push(' ');
            }
            let start = text.len();
            text.push_str(&word.text);
            spans.push((start..text.len(), word.rect));
        }
        if spans.is_empty() {
            text.push_str(&line.text);
            spans.push((0..text.len(), line.rect));
        }
        for (kind, range) in pii_spans(&text) {
            let covered = spans.iter().filter(|(span, _)| span.start < range.end && range.start < span.end).map(|(_, rect)| *rect);
            if let Some(rect) = covered.reduce(union) {
                found.push(Redaction { kind, rect: pad(rect), text: text[range].to_string() });
            }
        }
    }
    found
}

/// Black out every PII span from an already-computed `OcrResult` in `frame`. Returns how many
/// regions were masked.
pub fn redact_frame_with_ocr(frame: &mut Frame, ocr: &OcrResult) -> usize {
    let rects: Vec<ImgRect> = find_pii(ocr).into_iter().map(|r| r.rect).collect();
    if !rects.is_empty() {
        frame.black_out(&rects);
    }
    rects.len()
}

/// OCR + `find_pii` + `Frame::black_out` in one step. Returns how many regions were masked.
/// Used for the optional pre-send auto-redaction.
///
/// Fails when no OCR language pack is installed: a caller that promised the user redaction
/// must not upload an unchecked image.
pub fn redact_frame(frame: &mut Frame) -> anyhow::Result<usize> {
    let ocr = recognize(frame)?;
    Ok(redact_frame_with_ocr(frame, &ocr))
}

/// Replace emails, phone numbers, and credit-card numbers in recognized text using the same
/// PII patterns as image redaction (line by line, without using image bounding boxes).
pub fn redact_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for segment in text.split_inclusive('\n') {
        let (line, ending) = if let Some(stripped) = segment.strip_suffix("\r\n") {
            (stripped, "\r\n")
        } else if let Some(stripped) = segment.strip_suffix('\n') {
            (stripped, "\n")
        } else {
            (segment, "")
        };
        let matches = pii_spans(line);
        if matches.is_empty() {
            out.push_str(line);
        } else {
            let mut cursor = 0;
            for (kind, range) in matches {
                if range.start < cursor {
                    continue;
                }
                if range.start > cursor {
                    out.push_str(&line[cursor..range.start]);
                }
                let replacement = match kind {
                    PiiKind::Email => "[REDACTED: email]",
                    PiiKind::Phone => "[REDACTED: phone]",
                    PiiKind::CreditCard => "[REDACTED: card]",
                };
                out.push_str(replacement);
                cursor = range.end;
            }
            if cursor < line.len() {
                out.push_str(&line[cursor..]);
            }
        }
        out.push_str(ending);
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Recognition
// ---------------------------------------------------------------------------------------------

/// Run `work` with an OCR engine on a short-lived worker thread.
///
/// The caller may be any thread, including a single-threaded-apartment UI thread, where
/// blocking on a WinRT async operation is not allowed. A fresh thread has no apartment, and
/// the first WinRT activation there joins the process-wide multithreaded apartment (the
/// `windows` crate sets it up on demand), which is where waiting on `RecognizeAsync` is safe.
fn with_engine<T: Send>(work: impl FnOnce(&OcrEngine) -> anyhow::Result<T> + Send) -> anyhow::Result<T> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("snipa-ocr".into())
            .spawn_scoped(scope, || work(&create_engine()?))
            .context("start the OCR worker thread")?
            .join()
            .map_err(|_| anyhow!("the OCR worker thread panicked"))?
    })
}

fn create_engine() -> anyhow::Result<OcrEngine> {
    if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() {
        return Ok(engine);
    }
    // None of the user's display languages has a recognizer; any installed one beats nothing.
    let installed = OcrEngine::AvailableRecognizerLanguages().context("list installed OCR languages")?;
    for index in 0..installed.Size().unwrap_or(0) {
        if let Ok(engine) = installed.GetAt(index).and_then(|language| OcrEngine::TryCreateFromLanguage(&language)) {
            return Ok(engine);
        }
    }
    bail!("No OCR language pack is installed. Add one under Windows Settings, Time & language, Language & region.")
}

/// The factor to resize a `width` x `height` frame by before recognition.
fn pick_scale(width: u32, height: u32, max_dimension: u32) -> f32 {
    let longest = width.max(height).max(1) as f32;
    let limit = max_dimension.max(1) as f32;
    if longest > limit {
        return limit / longest;
    }
    let enlarged_pixels = (u64::from(width) * u64::from(height)) as f32 * UPSCALE * UPSCALE;
    if longest * UPSCALE <= limit && enlarged_pixels <= UPSCALE_MAX_PIXELS as f32 {
        UPSCALE
    } else {
        1.0
    }
}

/// Recognize `frame` resized by `scale`, with every rectangle mapped back to frame pixels.
fn recognize_scaled(engine: &OcrEngine, frame: &Frame, scale: f32) -> anyhow::Result<OcrResult> {
    let expected = frame.width as usize * frame.height as usize * 4;
    if frame.bgra.len() != expected {
        bail!("frame buffer holds {} bytes, expected {expected} for {}x{}", frame.bgra.len(), frame.width, frame.height);
    }
    let language = engine.RecognizerLanguage().and_then(|l| l.LanguageTag()).map(|tag| tag.to_string()).unwrap_or_default();
    if frame.width == 0 || frame.height == 0 {
        return Ok(OcrResult { language, ..Default::default() });
    }

    let (width, height) = if scale == 1.0 {
        (frame.width, frame.height)
    } else {
        (((frame.width as f32 * scale).round() as u32).max(1), ((frame.height as f32 * scale).round() as u32).max(1))
    };
    let pixels: Cow<'_, [u8]> = if (width, height) == (frame.width, frame.height) {
        Cow::Borrowed(&frame.bgra)
    } else {
        Cow::Owned(resize(frame, width, height)?)
    };

    let writer = DataWriter::new()?;
    writer.WriteBytes(&pixels)?;
    // `Ignore`: freeform snips carry alpha 0 outside the lasso; the colour channels are what
    // should be read either way.
    let bitmap =
        SoftwareBitmap::CreateCopyWithAlphaFromBuffer(&writer.DetachBuffer()?, BitmapPixelFormat::Bgra8, width as i32, height as i32, BitmapAlphaMode::Ignore)
            .context("create the OCR bitmap")?;
    let recognized = engine.RecognizeAsync(&bitmap).context("start text recognition")?.join().context("text recognition")?;

    // Per-axis factors: rounding the resized size makes them differ slightly from `scale`.
    let (to_x, to_y) = (frame.width as f32 / width as f32, frame.height as f32 / height as f32);
    let clamp = |rect: ImgRect| {
        let x = rect.x.clamp(0.0, frame.width as f32);
        let y = rect.y.clamp(0.0, frame.height as f32);
        ImgRect { x, y, w: (rect.x + rect.w).clamp(x, frame.width as f32) - x, h: (rect.y + rect.h).clamp(y, frame.height as f32) - y }
    };
    let mut lines = Vec::new();
    for line in recognized.Lines()? {
        let mut words = Vec::new();
        for word in line.Words()? {
            let b = word.BoundingRect()?;
            words.push(OcrWord {
                text: word.Text()?.to_string(),
                rect: clamp(ImgRect { x: b.X * to_x, y: b.Y * to_y, w: b.Width * to_x, h: b.Height * to_y }),
            });
        }
        let Some(rect) = words.iter().map(|w| w.rect).reduce(union) else {
            continue;
        };
        lines.push(OcrLine { text: line.Text()?.to_string(), rect, words });
    }
    let text = lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n");
    Ok(OcrResult { text, lines, language })
}

fn resize(frame: &Frame, width: u32, height: u32) -> anyhow::Result<Vec<u8>> {
    let source = fir::images::ImageRef::new(frame.width, frame.height, &frame.bgra, fir::PixelType::U8x4).map_err(|e| anyhow!("OCR resize: {e}"))?;
    let mut target = fir::images::Image::new(width, height, fir::PixelType::U8x4);
    // Bicubic keeps glyph edges smooth when enlarging; Lanczos keeps small text legible when
    // shrinking an oversized frame. Alpha is constant, so skip the premultiply round trip.
    let filter = if width >= frame.width { fir::FilterType::CatmullRom } else { fir::FilterType::Lanczos3 };
    let options = fir::ResizeOptions::new().resize_alg(fir::ResizeAlg::Convolution(filter)).use_alpha(false);
    fir::Resizer::new().resize(&source, &mut target, &options).map_err(|e| anyhow!("OCR resize: {e}"))?;
    Ok(target.into_vec())
}

fn union(a: ImgRect, b: ImgRect) -> ImgRect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    ImgRect { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
}

fn pad(rect: ImgRect) -> ImgRect {
    let (x, y) = ((rect.x - REDACTION_PAD).max(0.0), (rect.y - REDACTION_PAD).max(0.0));
    ImgRect { x, y, w: rect.x + rect.w + REDACTION_PAD - x, h: rect.y + rect.h + REDACTION_PAD - y }
}

// ---------------------------------------------------------------------------------------------
// PII patterns
// ---------------------------------------------------------------------------------------------

static EMAIL: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)[a-z0-9][a-z0-9._%+\-]*@(?:[a-z0-9](?:[a-z0-9\-]*[a-z0-9])?\.)+[a-z]{2,24}").expect("email pattern")
});
/// `+` and 10 to 15 digits, with up to two separator characters between digits ("1 (555) 123").
static PHONE_INTERNATIONAL: Lazy<Regex> = Lazy::new(|| Regex::new(r"\+\d(?:[ .\-()]{0,2}\d){9,14}").expect("international phone pattern"));
/// North American shape: optional 1, then 3-3-4 digits with optional separators.
static PHONE_NANP: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:1[ .\-]?)?(?:\(\d{3}\) ?|\d{3}[ .\-]?)\d{3}[ .\-]?\d{4}").expect("North American phone pattern"));

/// Byte ranges of every email, card number and phone number in one line of text, in reading
/// order. Where candidates overlap, an email wins over a card number and a card number over a
/// phone number.
fn pii_spans(text: &str) -> Vec<(PiiKind, Range<usize>)> {
    type Finder = fn(&str) -> Vec<Range<usize>>;
    let finders: [(PiiKind, Finder); 3] = [
        (PiiKind::Email, |text| EMAIL.find_iter(text).map(|m| m.range()).collect()),
        (PiiKind::CreditCard, card_spans),
        (PiiKind::Phone, phone_spans),
    ];
    // Each pattern only sees what the earlier ones left: a match is blanked out (same byte
    // length), so a phone candidate cannot run on into the card number next to it.
    let mut rest = text.to_string();
    let mut found = Vec::new();
    for (kind, finder) in finders {
        for range in finder(&rest) {
            rest.replace_range(range.clone(), &"_".repeat(range.len()));
            found.push((kind, range));
        }
    }
    found.sort_by_key(|(_, range)| range.start);
    found
}

/// Luhn checksum over ASCII digits.
fn luhn(digits: &[u8]) -> bool {
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, d)| {
            let d = u32::from(d - b'0');
            match (i % 2, d * 2) {
                (0, _) => d,
                (_, doubled) if doubled > 9 => doubled - 9,
                (_, doubled) => doubled,
            }
        })
        .sum();
    !digits.is_empty() && sum % 10 == 0
}

/// Card numbers: 13 to 19 digits, written solid or in groups separated by single spaces or
/// dashes, passing the Luhn check, and starting with a digit the card networks actually issue
/// (2 to 6), which keeps Unix timestamps and most order numbers out. Every group but the last
/// has at least four digits (4-4-4-4, 4-6-5, 4-4-4-4-3): one line of a table or a phone number
/// followed by other numbers passes the checksum by chance far too often otherwise.
fn card_spans(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        // One run: digit groups joined by single separators.
        let mut groups: Vec<Range<usize>> = Vec::new();
        loop {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            groups.push(start..i);
            let separated = i + 1 < bytes.len() && matches!(bytes[i], b' ' | b'-') && bytes[i + 1].is_ascii_digit();
            if !separated {
                break;
            }
            i += 1;
        }
        // Other numbers often sit right next to a card number ("... 1111 12/27", "Card 1 4111 ..."),
        // so every window of whole groups is tried; 16 digits first, then the other lengths.
        let mut candidates: Vec<(usize, usize, usize)> = Vec::new();
        for first in 0..groups.len() {
            let mut digits: Vec<u8> = Vec::new();
            for last in first..groups.len() {
                // One number uses one separator: "2671 4111-1111-1111-1111" is two numbers.
                let separator = |group: usize| bytes[groups[group].start - 1];
                if last > first && (groups[last - 1].len() < 4 || separator(last) != separator(first + 1)) {
                    break;
                }
                digits.extend_from_slice(&bytes[groups[last].clone()]);
                if digits.len() > 19 {
                    break;
                }
                let plausible = digits.len() >= 13 && (b'2'..=b'6').contains(&digits[0]) && digits.iter().any(|d| *d != digits[0]);
                if plausible && luhn(&digits) {
                    candidates.push((digits.len().abs_diff(16), first, last));
                }
            }
        }
        candidates.sort();
        let mut taken: Vec<(usize, usize)> = Vec::new();
        for (_, first, last) in candidates {
            if taken.iter().all(|(a, b)| last < *a || first > *b) {
                taken.push((first, last));
                spans.push(groups[first].start..groups[last].end);
            }
        }
    }
    spans.sort_by_key(|range| range.start);
    spans
}

/// Phone numbers: `+` followed by 10 to 15 digits, or the North American 3-3-4 shape. Dates,
/// times, IP addresses, version numbers and longer digit strings do not fit either shape; a
/// bare 10 or 11 digit run must additionally be a valid North American number (area code and
/// exchange both starting 2 to 9), since an unformatted run is far more often an id.
fn phone_spans(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let digit_at = |index: Option<usize>| index.and_then(|i| bytes.get(i)).is_some_and(u8::is_ascii_digit);
    let letter_at = |index: Option<usize>| index.and_then(|i| bytes.get(i)).is_some_and(u8::is_ascii_alphabetic);
    let joiner_at = |index: Option<usize>| index.and_then(|i| bytes.get(i)).is_some_and(|b| b".-/:".contains(b));
    // Part of a longer number: a digit touching the match, or joined to one by `. - / :`.
    let continues_before =
        |start: usize| digit_at(start.checked_sub(1)) || (joiner_at(start.checked_sub(1)) && digit_at(start.checked_sub(2)));
    let continues_after = |end: usize| digit_at(Some(end)) || (joiner_at(Some(end)) && digit_at(Some(end + 1)));
    let digits_in = |range: &Range<usize>| bytes[range.clone()].iter().filter(|b| b.is_ascii_digit()).count();

    let mut spans: Vec<Range<usize>> = Vec::new();

    let mut from = 0;
    while let Some(found) = PHONE_INTERNATIONAL.find_at(text, from) {
        let mut range = found.range();
        if digit_at(Some(range.end)) {
            // The 15 digit cap cut a number in two: another number follows the phone number.
            // Give back the partial last group.
            while range.end > range.start && bytes[range.end - 1].is_ascii_digit() {
                range.end -= 1;
            }
            while range.end > range.start && !bytes[range.end - 1].is_ascii_digit() {
                range.end -= 1;
            }
        }
        if digits_in(&range) >= 10 && !continues_after(range.end) {
            from = range.end;
            spans.push(range);
        } else {
            from = found.start() + 1;
        }
    }

    let mut from = 0;
    while let Some(found) = PHONE_NANP.find_at(text, from) {
        let range = found.range();
        let digits: Vec<u8> = found.as_str().bytes().filter(u8::is_ascii_digit).collect();
        let national = &digits[digits.len().saturating_sub(10)..];
        let bare = found.as_str().bytes().all(|b| b.is_ascii_digit());
        let valid_bare = national.len() == 10
            && (b'2'..=b'9').contains(&national[0])
            && (b'2'..=b'9').contains(&national[3])
            && !letter_at(range.start.checked_sub(1))
            && !letter_at(Some(range.end));
        let accepted = !continues_before(range.start) && !continues_after(range.end) && (!bare || valid_bare);
        if accepted && !spans.iter().any(|taken| taken.start < range.end && range.start < taken.end) {
            from = range.end;
            spans.push(range);
        } else {
            // A rejected candidate may hide a valid one starting a little later.
            from = range.start + 1;
        }
    }
    spans.sort_by_key(|range| range.start);
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(text: &str) -> Vec<(PiiKind, &str)> {
        pii_spans(text).into_iter().map(|(kind, range)| (kind, &text[range])).collect()
    }

    fn only(kind: PiiKind, text: &str) -> Vec<&str> {
        spans(text).into_iter().filter(|(k, _)| *k == kind).map(|(_, s)| s).collect()
    }

    #[test]
    fn luhn_checksum() {
        for valid in ["4111111111111111", "5555555555554444", "378282246310005", "6011111111111117", "30569309025904", "0"] {
            assert!(luhn(valid.as_bytes()), "{valid}");
        }
        for invalid in ["4111111111111112", "1234567890123456", "378282246310006", "1", ""] {
            assert!(!luhn(invalid.as_bytes()), "{invalid}");
        }
    }

    #[test]
    fn emails() {
        assert_eq!(only(PiiKind::Email, "Contact jane.doe+billing@mail.example.co.uk today."), ["jane.doe+billing@mail.example.co.uk"]);
        assert_eq!(only(PiiKind::Email, "<A_B-c%1@x-y.io>, second@EXAMPLE.ORG;"), ["A_B-c%1@x-y.io", "second@EXAMPLE.ORG"]);
        assert_eq!(only(PiiKind::Email, "mailto:ops@snipa.app."), ["ops@snipa.app"]);
        for clean in ["user@localhost", "@handle and #tag", "a @ b.com", "price@", "3 @ 5.00 each", "node@v18", "x@y.z"] {
            assert!(only(PiiKind::Email, clean).is_empty(), "{clean}");
        }
    }

    #[test]
    fn credit_cards() {
        let card = |text| only(PiiKind::CreditCard, text);
        assert_eq!(card("Card: 4111 1111 1111 1111 exp 12/27"), ["4111 1111 1111 1111"]);
        assert_eq!(card("4111-1111-1111-1111"), ["4111-1111-1111-1111"]);
        assert_eq!(card("pay with 5555555555554444."), ["5555555555554444"]);
        assert_eq!(card("Amex 3782 822463 10005"), ["3782 822463 10005"]);
        assert_eq!(card("Diners 3056 930902 5904"), ["3056 930902 5904"]);
        assert_eq!(card("19 digits 6011000000000000001 ok"), ["6011000000000000001"]);
        assert_eq!(card("4444 4444 4444 4448x"), ["4444 4444 4444 4448"]);
        // Neighbouring numbers on the same line do not hide the card.
        assert_eq!(card("4111 1111 1111 1111 123"), ["4111 1111 1111 1111"]);
        assert_eq!(card("item 2 4111 1111 1111 1111 2027"), ["4111 1111 1111 1111"]);
        assert_eq!(card("5555 5555 5555 4444 4111 1111 1111 1111"), ["5555 5555 5555 4444", "4111 1111 1111 1111"]);
        // Groups the recognizer ran together still add up.
        assert_eq!(card("41111111 1111 1111"), ["41111111 1111 1111"]);
        assert_eq!(card("4111 1111 1111 1111 3"), ["4111 1111 1111 1111"]);
        // "2671 4111-1111-1111" passes the checksum too, but mixes separators.
        assert_eq!(card("ref 2671 4111-1111-1111-1111"), ["4111-1111-1111-1111"]);

        // Passes the checksum, and still is not a card number.
        for valid_luhn in ["1733333333339", "0000000000000000", "41 11 11 11 11 11 11 11", "411 111 111 111 111 1"] {
            let digits: Vec<u8> = valid_luhn.bytes().filter(u8::is_ascii_digit).collect();
            assert!(luhn(&digits), "{valid_luhn}");
        }
        for clean in [
            "4111 1111 1111 1112",      // fails Luhn
            "1234 5678 9012 3456",      // fails Luhn
            "Order 4111111111111",      // 13 digits, fails Luhn
            "1733333333339",            // a millisecond timestamp: no network issues a leading 1
            "0000 0000 0000 0000",
            "41 11 11 11 11 11 11 11",  // eight cells of a table row
            "411 111 111 111 111 1",    // no card is grouped in threes
            "411111111111111111111111", // 24 digits
            "4111 1111",                // too short
            "2026-12-04 14:15:02",
            "v10.0.26200.1234",
        ] {
            assert!(card(clean).is_empty(), "{clean} -> {:?}", card(clean));
        }
    }

    #[test]
    fn phone_numbers() {
        let phone = |text| only(PiiKind::Phone, text);
        // North American shapes.
        assert_eq!(phone("Call (555) 123-4567 now"), ["(555) 123-4567"]);
        assert_eq!(phone("555-123-4567"), ["555-123-4567"]);
        assert_eq!(phone("555.123.4567, 555 123 4567"), ["555.123.4567", "555 123 4567"]);
        assert_eq!(phone("Tel:1-800-555-0199."), ["1-800-555-0199"]);
        assert_eq!(phone("1 (415) 555-2671 ext 12"), ["1 (415) 555-2671"]);
        assert_eq!(phone("(415)555-2671"), ["(415)555-2671"]);
        assert_eq!(phone("cell 4155552671"), ["4155552671"]);
        assert_eq!(phone("14155552671"), ["14155552671"]);
        // International shapes.
        assert_eq!(phone("+1 415 555 2671"), ["+1 415 555 2671"]);
        assert_eq!(phone("+44 20 7946 0958"), ["+44 20 7946 0958"]);
        assert_eq!(phone("+49 (0) 30 901820-0 Berlin"), ["+49 (0) 30 901820-0"]);
        assert_eq!(phone("+81-3-1234-5678"), ["+81-3-1234-5678"]);
        assert_eq!(phone("WhatsApp: +8613800138000"), ["+8613800138000"]);
        assert_eq!(phone("+358 40 123 4567 and +61 2 9374 4000"), ["+358 40 123 4567", "+61 2 9374 4000"]);
        // A number right after the phone number is not swallowed, and does not hide it.
        assert_eq!(phone("+44 20 7946 0958 2027"), ["+44 20 7946 0958"]);
        assert_eq!(phone("+1 415 555 2671 4111-1111-1111-1111"), ["+1 415 555 2671"]);

        for clean in [
            "2026-12-04",
            "2026-12-04 14:15:02",
            "12/04/2026 10:30",
            "192.168.100.200",
            "10.0.26200.1234",
            "v1.555.123.45678",
            "1234567890",                 // not a valid area code: an id
            "Order 4151552671",           // exchange cannot start with 1: an id
            "id4155552671",               // glued to letters: an id
            "20261204141502",             // timestamp
            "978-3-16-148410-0",          // ISBN
            "550e8400-e29b-41d4-a716-446655440000",
            "555-123-4567-8901",          // longer dashed number
            "12:555-123-4567",
            "3.1415926535",
            "$1,234,567,890.00",
            "+1 555 123",                 // too few digits
            "+1234567890123456",          // more than 15 digits
            "555-1234",                   // seven digits: too ambiguous to mask
            "UTC+2 2026-12-04 14:15",
        ] {
            assert!(phone(clean).is_empty(), "{clean} -> {:?}", phone(clean));
        }
    }

    #[test]
    fn overlapping_candidates_keep_the_more_specific_kind() {
        assert_eq!(spans("4155552671@example.com"), [(PiiKind::Email, "4155552671@example.com")]);
        assert_eq!(spans("4111 1111 1111 1111"), [(PiiKind::CreditCard, "4111 1111 1111 1111")]);
        assert_eq!(
            spans("a@b.io +44 20 7946 0958 4111-1111-1111-1111"),
            [(PiiKind::Email, "a@b.io"), (PiiKind::Phone, "+44 20 7946 0958"), (PiiKind::CreditCard, "4111-1111-1111-1111")]
        );
        assert!(spans("Nothing private here: build 1234, 50% done.").is_empty());
    }

    fn word(text: &str, x: f32) -> OcrWord {
        OcrWord { text: text.into(), rect: ImgRect { x, y: 10.0, w: text.len() as f32 * 10.0, h: 20.0 } }
    }

    fn line(words: Vec<OcrWord>) -> OcrLine {
        let rect = words.iter().map(|w| w.rect).reduce(union).unwrap();
        OcrLine { text: words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "), rect, words }
    }

    #[test]
    fn matches_map_back_to_the_words_they_cover() {
        // x positions leave a gap after each word, as real layouts do.
        let ocr = OcrResult {
            text: String::new(),
            language: "en-US".into(),
            lines: vec![
                line(vec![word("Call", 0.0), word("(555)", 60.0), word("123-4567", 130.0), word("or", 230.0), word("mail", 270.0), word("joe@x.org", 330.0)]),
                line(vec![word("Visa", 0.0), word("4111", 60.0), word("1111", 110.0), word("1111", 160.0), word("1111", 210.0), word("exp", 260.0)]),
                line(vec![word("nothing", 0.0), word("here", 90.0)]),
            ],
        };
        let found = find_pii(&ocr);
        assert_eq!(found.iter().map(|r| (r.kind, r.text.as_str())).collect::<Vec<_>>(), [
            (PiiKind::Phone, "(555) 123-4567"),
            (PiiKind::Email, "joe@x.org"),
            (PiiKind::CreditCard, "4111 1111 1111 1111"),
        ]);
        // Phone: the union of "(555)" and "123-4567", padded by 2 px, and not the words around it.
        assert_eq!(found[0].rect, ImgRect { x: 58.0, y: 8.0, w: 154.0, h: 24.0 });
        assert_eq!(found[1].rect, ImgRect { x: 328.0, y: 8.0, w: 94.0, h: 24.0 });
        assert_eq!(found[2].rect, ImgRect { x: 58.0, y: 8.0, w: 194.0, h: 24.0 });

        // Padding never pushes a rectangle off the top-left of the image.
        let edge = OcrResult { lines: vec![line(vec![word("a@b.io", 0.0)])], ..Default::default() };
        let mut at_origin = edge.clone();
        at_origin.lines[0].words[0].rect.y = 0.0;
        assert_eq!(find_pii(&at_origin)[0].rect, ImgRect { x: 0.0, y: 0.0, w: 62.0, h: 22.0 });

        // A line with text but no word boxes falls back to the line box.
        let mut no_words = edge;
        no_words.lines[0].words.clear();
        assert_eq!(find_pii(&no_words)[0].rect, ImgRect { x: 0.0, y: 8.0, w: 62.0, h: 24.0 });
        assert!(find_pii(&OcrResult::default()).is_empty());
    }

    #[test]
    fn scale_policy() {
        // Small captures are doubled.
        assert_eq!(pick_scale(640, 480, 10_000), 2.0);
        assert_eq!(pick_scale(1920, 1040, 10_000), 2.0);
        // Too many pixels once doubled: left alone.
        assert_eq!(pick_scale(1920, 1200, 10_000), 1.0);
        assert_eq!(pick_scale(3840, 2160, 10_000), 1.0);
        // Doubling would exceed the recognizer's limit on one edge.
        assert_eq!(pick_scale(6000, 100, 10_000), 1.0);
        assert_eq!(pick_scale(100, 5001, 10_000), 1.0);
        // Over the limit: shrink so the longest edge fits exactly.
        assert_eq!(pick_scale(20_000, 1000, 10_000), 0.5);
        assert_eq!(pick_scale(500, 12_500, 10_000), 0.8);
        assert_eq!(pick_scale(10_000, 10, 10_000), 1.0);
        assert_eq!(pick_scale(0, 0, 10_000), 2.0);
    }

    // ----- Tests against the real recognizer -------------------------------------------------

    const INK: [u8; 3] = [24, 24, 24];
    const PAPER: [u8; 4] = [250, 250, 250, 255];

    struct Page {
        frame: Frame,
        font: fontdue::Font,
    }

    impl Page {
        fn new(width: u32, height: u32) -> Self {
            let bytes = std::fs::read("C:\\Windows\\Fonts\\segoeui.ttf").expect("Segoe UI is part of Windows");
            let font = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()).unwrap();
            Self { frame: Frame::solid(width, height, PAPER), font }
        }

        /// Draw `text` with its baseline at `baseline`; returns the box of the inked pixels.
        fn draw(&mut self, text: &str, x: f32, baseline: f32, px: f32) -> ImgRect {
            self.draw_run(text, x, baseline, px).0
        }

        /// Draw `parts` as one line of text, a space apart; returns the ink box of each part.
        fn line(&mut self, parts: &[&str], x: f32, baseline: f32, px: f32) -> Vec<ImgRect> {
            let space = self.font.metrics(' ', px).advance_width;
            let mut pen = x;
            parts
                .iter()
                .map(|part| {
                    let (ink, end) = self.draw_run(part, pen, baseline, px);
                    pen = end + space;
                    ink
                })
                .collect()
        }

        fn draw_run(&mut self, text: &str, x: f32, baseline: f32, px: f32) -> (ImgRect, f32) {
            let mut pen = x;
            let (mut left, mut top, mut right, mut bottom) = (f32::MAX, f32::MAX, 0f32, 0f32);
            for ch in text.chars() {
                let (metrics, coverage) = self.font.rasterize(ch, px);
                let gx = pen.round() as i32 + metrics.xmin;
                let gy = baseline.round() as i32 - metrics.ymin - metrics.height as i32;
                for row in 0..metrics.height {
                    for col in 0..metrics.width {
                        let alpha = u32::from(coverage[row * metrics.width + col]);
                        let (px_x, px_y) = (gx + col as i32, gy + row as i32);
                        if alpha == 0 || px_x < 0 || px_y < 0 || px_x >= self.frame.width as i32 || px_y >= self.frame.height as i32 {
                            continue;
                        }
                        let i = ((px_y as u32 * self.frame.width + px_x as u32) * 4) as usize;
                        for c in 0..3 {
                            let paper = u32::from(self.frame.bgra[i + c]);
                            self.frame.bgra[i + c] = ((u32::from(INK[c]) * alpha + paper * (255 - alpha)) / 255) as u8;
                        }
                        left = left.min(px_x as f32);
                        top = top.min(px_y as f32);
                        right = right.max(px_x as f32 + 1.0);
                        bottom = bottom.max(px_y as f32 + 1.0);
                    }
                }
                pen += metrics.advance_width;
            }
            (ImgRect { x: left, y: top, w: right - left, h: bottom - top }, pen)
        }
    }

    fn overlap(a: ImgRect, b: ImgRect) -> f32 {
        let w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
        let h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
        if w > 0.0 && h > 0.0 { w * h } else { 0.0 }
    }

    fn area(r: ImgRect) -> f32 {
        r.w * r.h
    }

    /// `true` (after printing why) when the machine has no OCR language pack.
    fn skip_without_ocr() -> bool {
        if available() {
            return false;
        }
        eprintln!("SKIPPED: no Windows OCR language pack is installed, so recognition cannot be tested here.");
        true
    }

    /// Four lines of ordinary screen text with one email, one phone number and one card number.
    const PARAGRAPH: [&str; 4] = [
        "The quarterly revenue report was approved yesterday",
        "Please restart the service before applying updates",
        "Contact maria.keller@example.com or (415) 555-2671",
        "Card 4012 8888 8888 1881 total 1,284.50 on 2026-12-04",
    ];

    fn paragraph_page(px: f32) -> Page {
        let line_height = (px * 1.8).ceil();
        let mut page = Page::new((px * 30.0) as u32 + 40, (line_height * PARAGRAPH.len() as f32 + px) as u32 + 10);
        for (i, sentence) in PARAGRAPH.iter().enumerate() {
            page.draw(sentence, 12.0, px + 6.0 + line_height * i as f32, px);
        }
        page
    }

    /// How many of the 28 words of `PARAGRAPH` were read exactly (ignoring case).
    fn paragraph_words_read(ocr: &OcrResult) -> usize {
        let read: Vec<String> = ocr.lines.iter().flat_map(|l| &l.words).map(|w| w.text.to_lowercase()).collect();
        PARAGRAPH.iter().flat_map(|s| s.split(' ')).filter(|word| read.contains(&word.to_lowercase())).count()
    }

    #[test]
    fn recognizes_rendered_text_and_finds_all_three_pii_kinds() {
        if skip_without_ocr() {
            return;
        }
        let mut page = Page::new(760, 260);
        let px = 20.0;
        page.draw("The quick brown fox jumps over the lazy dog", 24.0, 50.0, px);
        let email_line = page.line(&["Send the invoice to", "maria.keller@example.com", "today"], 24.0, 100.0, px);
        let phone_line = page.line(&["or call", "(415) 555-2671", "before Friday"], 24.0, 150.0, px);
        let card_line = page.line(&["Card number", "4012 8888 8888 1881", "expires 12/27"], 24.0, 200.0, px);

        let ocr = recognize(&page.frame).unwrap();
        println!("language {:?}\n{}", ocr.language, ocr.text);
        assert!(!ocr.language.is_empty());
        let text = ocr.text.to_lowercase();
        for expected in ["quick", "brown", "fox", "jumps", "lazy", "dog", "invoice", "today", "friday", "card", "number", "expires"] {
            assert!(text.contains(expected), "{expected:?} missing from:\n{}", ocr.text);
        }
        assert_eq!(ocr.lines.len(), 4, "four lines of text");
        assert_eq!(ocr.text.lines().count(), 4);
        for line in &ocr.lines {
            assert!(!line.words.is_empty());
            // The line box is the union of its word boxes, and everything lies inside the frame.
            assert_eq!(line.rect, line.words.iter().map(|w| w.rect).reduce(union).unwrap());
            for word in &line.words {
                assert!(word.rect.w > 0.0 && word.rect.h > 0.0, "{word:?}");
                assert!(word.rect.x >= 0.0 && word.rect.x + word.rect.w <= 760.0 && word.rect.y >= 0.0 && word.rect.y + word.rect.h <= 260.0);
            }
        }
        // A word box sits where that word was drawn (frame pixels, despite the internal resize).
        let first = &ocr.lines[0].words[0];
        assert_eq!(first.text, "The");
        assert!((first.rect.x - 24.0).abs() < 4.0 && first.rect.y > 28.0 && first.rect.y + first.rect.h < 58.0, "{first:?}");

        let found = find_pii(&ocr);
        println!("{found:#?}");
        assert_eq!(found.iter().map(|r| r.kind).collect::<Vec<_>>(), [PiiKind::Email, PiiKind::Phone, PiiKind::CreditCard]);
        assert_eq!(found[0].text, "maria.keller@example.com");
        assert_eq!(found[1].text, "(415) 555-2671");
        assert_eq!(found[2].text, "4012 8888 8888 1881");
        for (redaction, drawn) in found.iter().zip([&email_line, &phone_line, &card_line]) {
            // The mask covers the pixels of the item, is not much bigger than the item, and
            // leaves the words before and after it on the same line alone.
            let (before, item, after) = (drawn[0], drawn[1], drawn[2]);
            assert!(overlap(redaction.rect, item) >= 0.97 * area(item), "{:?} must cover {item:?}", redaction.rect);
            assert!(area(redaction.rect) <= 1.9 * area(item), "{:?} is far larger than {item:?}", redaction.rect);
            assert!(overlap(redaction.rect, before) <= 0.05 * area(before), "{:?} reaches into {before:?}", redaction.rect);
            assert!(overlap(redaction.rect, after) <= 0.05 * area(after), "{:?} reaches into {after:?}", redaction.rect);
        }
    }

    #[test]
    fn small_text_is_enlarged_before_recognition() {
        if skip_without_ocr() {
            return;
        }
        // 10 px Segoe UI: smaller than the 12 px body text of Windows apps at 100 % scaling.
        let page = paragraph_page(10.0);
        let limit = OcrEngine::MaxImageDimension().unwrap();
        assert_eq!(pick_scale(page.frame.width, page.frame.height, limit), UPSCALE);
        let as_is = paragraph_words_read(&with_engine(|engine| recognize_scaled(engine, &page.frame, 1.0)).unwrap());
        let ocr = recognize(&page.frame).unwrap();
        let enlarged = paragraph_words_read(&ocr);
        println!("10 px text: {as_is}/28 words read as is, {enlarged}/28 enlarged\n{}", ocr.text);
        assert!(enlarged >= 14, "only {enlarged} of 28 words read:\n{}", ocr.text);
        assert!(enlarged >= as_is + 5, "enlarging should help: {as_is} -> {enlarged}");
        // Boxes are reported in frame pixels, not in the enlarged image's.
        for word in ocr.lines.iter().flat_map(|l| &l.words) {
            assert!(word.rect.x + word.rect.w <= page.frame.width as f32 && word.rect.y + word.rect.h <= page.frame.height as f32, "{word:?}");
            assert!(word.rect.h < 20.0, "{word:?}");
        }
    }

    /// Documents the recognizer gap described on `find_pii`; asserts only what must hold.
    #[test]
    fn lines_with_runs_of_ones_do_not_disturb_their_neighbours() {
        if skip_without_ocr() {
            return;
        }
        let mut page = Page::new(520, 150);
        page.draw("Card 4111 1111 1111 1111 expires 12/27", 20.0, 45.0, 20.0);
        let card = page.line(&["Card", "5555 5555 5555 4444", "expires 01/29"], 20.0, 105.0, 20.0)[1];
        let ocr = recognize(&page.frame).unwrap();
        let found = find_pii(&ocr);
        let seen = found.iter().any(|r| r.text == "4111 1111 1111 1111");
        println!("the recognizer {} the line with 4111 1111 1111 1111:\n{}", if seen { "READ" } else { "DROPPED" }, ocr.text);
        let other = found.iter().find(|r| r.text == "5555 5555 5555 4444").expect("the second card number");
        assert_eq!(other.kind, PiiKind::CreditCard);
        assert!(overlap(other.rect, card) >= 0.97 * area(card));
        assert_eq!(found.len(), 1 + usize::from(seen), "{found:?}");
    }

    #[test]
    fn oversized_frames_are_scaled_down_and_boxes_scaled_back() {
        if skip_without_ocr() {
            return;
        }
        let limit = OcrEngine::MaxImageDimension().unwrap();
        // 20 % wider than the recognizer accepts, with large type that survives the shrink.
        let width = limit + limit / 5;
        let mut page = Page::new(width, 220);
        let near_left = page.draw("Left margin", 40.0, 140.0, 72.0);
        let far_right_x = width as f32 - 900.0;
        let far_right = page.draw("zoe@example.net", far_right_x, 140.0, 72.0);
        assert!(far_right.x > limit as f32, "the email lies beyond the size limit");

        let ocr = recognize(&page.frame).unwrap();
        println!("limit {limit}, frame {width}x220: {}", ocr.text);
        assert!(ocr.text.to_lowercase().contains("left margin"), "{}", ocr.text);
        let left_box = ocr.lines.iter().flat_map(|l| &l.words).find(|w| w.text == "Left").expect("the word Left").rect;
        assert!(overlap(left_box, near_left) > 0.0 && (left_box.x - near_left.x).abs() < 12.0, "{left_box:?} vs {near_left:?}");

        let found = find_pii(&ocr);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].text, "zoe@example.net");
        // Mapped back into frame pixels: well past the limit, where the email was drawn.
        assert!(found[0].rect.x > limit as f32);
        assert!(overlap(found[0].rect, far_right) >= 0.95 * area(far_right), "{:?} must cover {far_right:?}", found[0].rect);
        assert!(found[0].rect.x + found[0].rect.w <= width as f32);
    }

    #[test]
    fn blank_tiny_and_malformed_frames() {
        if skip_without_ocr() {
            return;
        }
        let blank = recognize(&Frame::solid(300, 120, PAPER)).unwrap();
        assert!(blank.text.is_empty() && blank.lines.is_empty());
        assert!(!blank.language.is_empty());
        for (w, h) in [(1, 1), (3, 40), (40, 2), (0, 0), (0, 10)] {
            let result = recognize(&Frame::solid(w, h, PAPER)).unwrap_or_else(|e| panic!("{w}x{h}: {e:#}"));
            assert!(result.lines.is_empty(), "{w}x{h}");
        }
        let broken = Frame { width: 10, height: 10, bgra: vec![0; 17] };
        assert!(recognize(&broken).unwrap_err().to_string().contains("expected 400"));
    }

    #[test]
    fn works_from_any_thread_including_a_single_threaded_apartment() {
        if skip_without_ocr() {
            return;
        }
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        let mut page = Page::new(360, 60);
        page.draw("Apartment check 2468", 12.0, 38.0, 22.0);
        let frame = page.frame;

        // A UI thread: single-threaded apartment, where blocking on WinRT async work is refused.
        let sta = std::thread::spawn({
            let frame = frame.clone();
            move || unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
                let result = recognize(&frame).map(|r| r.text);
                let also_available = available();
                CoUninitialize();
                (result, also_available)
            }
        });
        let (text, also_available) = sta.join().unwrap();
        assert!(text.unwrap().to_lowercase().contains("apartment check"));
        assert!(also_available);

        // Several plain threads at once.
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let frame = frame.clone();
                std::thread::spawn(move || recognize(&frame).unwrap().text)
            })
            .collect();
        for worker in workers {
            assert!(worker.join().unwrap().contains("2468"));
        }
    }

    /// The measurement behind `UPSCALE`: how much of `PARAGRAPH` the recognizer gets right at
    /// each text size, with and without enlarging the image first.
    #[test]
    #[ignore]
    fn perf_ocr_upscale_table() {
        if skip_without_ocr() {
            return;
        }
        println!("{:>5} | {:>21} | {:>21} | {:>21} | {:>21}", "px", "x1.0", "x1.5", "x2.0", "x3.0");
        for px in [7.0f32, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 16.0, 20.0, 28.0] {
            let page = paragraph_page(px);
            let mut row = format!("{px:>5}");
            for scale in [1.0f32, 1.5, 2.0, 3.0] {
                let started = std::time::Instant::now();
                let ocr = with_engine(|engine| recognize_scaled(engine, &page.frame, scale)).unwrap();
                let elapsed = started.elapsed();
                row.push_str(&format!(" | {:>2}/28 pii {}/3 {:>4} ms", paragraph_words_read(&ocr), find_pii(&ocr).len(), elapsed.as_millis()));
            }
            println!("{row}");
        }
    }

    /// Recognition time for capture-sized frames (the pre-send redaction path).
    #[test]
    #[ignore]
    fn perf_ocr_recognize_time() {
        if skip_without_ocr() {
            return;
        }
        let limit = OcrEngine::MaxImageDimension().unwrap();
        for (width, height, px) in [(640u32, 360u32, 14.0f32), (1280, 720, 14.0), (1920, 1040, 14.0), (1920, 1200, 14.0), (3840, 2160, 24.0)] {
            let mut page = Page::new(width, height);
            let mut y = px * 2.0;
            while y < height as f32 - px {
                let mut x = 16.0;
                while x < width as f32 - px * 26.0 {
                    page.draw("Revenue grew 14% to 4,210 units", x, y, px);
                    x += px * 26.0;
                }
                y += px * 2.2;
            }
            let mut times = Vec::new();
            let mut words = 0;
            for _ in 0..3 {
                let started = std::time::Instant::now();
                words = recognize(&page.frame).unwrap().lines.iter().map(|l| l.words.len()).sum::<usize>();
                times.push(started.elapsed().as_millis());
            }
            times.sort();
            println!(
                "{width}x{height}: scale x{}, {words} words, median {} ms (min {}, max {})",
                pick_scale(width, height, limit),
                times[1],
                times[0],
                times[2]
            );
        }
    }

    #[test]
    fn redact_text_masks_emails_phones_and_cards_line_by_line() {
        let input = "Reach maria.keller@example.com or (415) 555-2671.\r\nCard: 4012 8888 8888 1881 exp 12/27\nClean line 1234";
        let expected = "Reach [REDACTED: email] or [REDACTED: phone].\r\nCard: [REDACTED: card] exp 12/27\nClean line 1234";
        assert_eq!(redact_text(input), expected);
        assert_eq!(redact_text(""), "");
        assert_eq!(redact_text("No PII here: build 42, 100%"), "No PII here: build 42, 100%");
        assert_eq!(redact_text("Mail 4155552671@example.com or +44 20 7946 0958"), "Mail [REDACTED: email] or [REDACTED: phone]");
    }
}

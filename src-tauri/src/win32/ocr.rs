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

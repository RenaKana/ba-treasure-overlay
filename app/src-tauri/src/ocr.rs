//! Local HUD reader. Printed digits first, then bounded Windows OCR only for
//! fields without a reliable visual reading. Never synthesize a value from play.
#[path = "hud_digits.rs"]
mod digits;
use digits::Field;
use image::{imageops::FilterType, Rgba, RgbaImage};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};
use windows::{
    Globalization::Language,
    Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::{OcrEngine, OcrResult},
    Storage::Streams::DataWriter,
};

#[derive(Default, Clone, Debug)]
pub struct Hud {
    pub remaining: Option<u32>,
    pub round: Option<String>,
    pub counts: [Option<u32>; 3],
    pub count_errors: [Option<String>; 3],
    pub error: Option<String>,
    pub round_error: Option<String>,
    pub ocr_calls: u32,
    pub model_counts: [bool; 3],
    pub round_pending: bool,
    pub fraction_pending: bool,
    pub remaining_ocr: bool,
}

thread_local! {
    // Count submissions, not crops or the number of fields in a shared row.
    static OCR_CALLS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

const REMAINING_VIEWS: [[f64; 4]; 2] = [[0.649, 0.222, 0.153, 0.035], [0.736, 0.222, 0.055, 0.035]];
const ROUND_VIEWS: [[f64; 4]; 2] = [[0.651, 0.18, 0.156, 0.046], [0.729, 0.18, 0.050, 0.046]];
const COUNT_X: [f64; 3] = [0.153, 0.264, 0.371];
fn count_region(x: f64) -> [f64; 4] {
    [x + 0.002, 0.931, 0.030, 0.037]
}

const TEXT_HEIGHT: f64 = 80.0;
const COUNT_PAPER: u8 = 250;
const EMPTY_COUNT: &str = "OCR返回空文本";
const INVALID_COUNT: &str = "识别结果不是有效数字";
// Shared by all fields; return before the 5-second capture watchdog so the
// caller can report the OCR failure instead of a missing-frame error.
const READ_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, PartialEq, Eq)]
enum ReadError {
    Empty,
    Service,
    Timeout,
}
impl ReadError {
    fn message(&self) -> &'static str {
        match self {
            Self::Empty => "数量裁剪区域无效",
            Self::Service => "OCR服务读取失败",
            Self::Timeout => "识别超时，请重试或校正",
        }
    }
}

impl Hud {
    fn failed_field(&mut self, error: ReadError) {
        // The remaining-cell fraction is a mandatory cross-check. Counts
        // can instead be supplied by a visible Finish banner or a matching
        // explicit correction in the host. Never invent the missing digit.
        if self.remaining.is_none() {
            self.error = Some(error.message().into());
        }
        if self.round.is_none() {
            self.round_error = Some(error.message().into());
        }
        for (value, reason) in self.counts.iter().zip(&mut self.count_errors) {
            if value.is_none() && reason.is_none() {
                *reason = Some(error.message().into());
            }
        }
    }
}
fn time_left(deadline: Instant) -> Result<Duration, ReadError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or(ReadError::Timeout)
}
fn wait_for_completion<T>(
    receiver: mpsc::Receiver<Result<T, ReadError>>,
    deadline: Instant,
    cancel: impl FnOnce(),
) -> Result<T, ReadError> {
    let result = time_left(deadline).and_then(|left| {
        receiver.recv_timeout(left).map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => ReadError::Timeout,
            mpsc::RecvTimeoutError::Disconnected => ReadError::Service,
        })?
    });
    if matches!(result, Err(ReadError::Timeout)) {
        // A cancellation request is cleanup, not a completion acknowledgement.
        // Never join the operation after this request.
        cancel();
    }
    result
}

fn otsu_threshold(histogram: &[u64; 256]) -> u8 {
    let total = histogram.iter().sum::<u64>();
    let sum = histogram
        .iter()
        .enumerate()
        .map(|(v, n)| v as f64 * *n as f64)
        .sum::<f64>();
    let (mut below, mut below_sum, mut best, mut threshold) = (0_u64, 0.0, 0.0, 0);
    for (level, count) in histogram.iter().enumerate() {
        below += count;
        below_sum += level as f64 * *count as f64;
        if below == 0 || below == total {
            continue;
        }
        let above = total - below;
        let delta = below_sum / below as f64 - (sum - below_sum) / above as f64;
        let variance = below as f64 * above as f64 * delta * delta;
        if variance > best {
            best = variance;
            threshold = level as u8;
        }
    }
    threshold
}

fn luminance(p: &Rgba<u8>) -> u8 {
    (p[0] as f64 * 0.299 + p[1] as f64 * 0.587 + p[2] as f64 * 0.114).round() as u8
}

fn normalize_count_plate(crop: &mut RgbaImage) -> bool {
    let mut levels: Vec<_> = crop.pixels().map(luminance).collect();
    levels.sort_unstable();
    let background = levels[levels.len() / 2];
    let light = levels[levels.len() * 95 / 100];
    // The backdrop occupies most of this field. Keep the established raster
    // for dark ink; for light ink, retain the bright strokes and discard the
    // middle tones of the card behind the count plate.
    if light - background <= background - levels[levels.len() / 10] {
        return false;
    }
    let cutoff = background as f64 + (light - background) as f64 * 0.55;
    for pixel in crop.pixels_mut() {
        let strength = ((luminance(pixel) as f64 - cutoff) / (light as f64 - cutoff)).clamp(0.0, 1.0);
        let value = COUNT_PAPER - (160.0 * strength).round() as u8;
        *pixel = Rgba([value, value, value, 255]);
    }
    // The card divider can run up a crop edge as a false extra glyph. Clear
    // only components confined to the side margin and reaching a corner
    // edge, never a digit entering the inner part of the count field.
    let (w, h) = (crop.width() as usize, crop.height() as usize);
    let margin = w / 7;
    let mut seen = vec![false; w * h];
    for edge in [0, w - 1] {
        for y in 0..h {
            let start = y * w + edge;
            if seen[start] || crop.get_pixel(edge as u32, y as u32)[0] == COUNT_PAPER {
                continue;
            }
            let mut component = vec![start];
            seen[start] = true;
            let (mut cursor, mut in_margin, mut touches_end) = (0, true, false);
            while cursor < component.len() {
                let p = component[cursor];
                let (x, y) = (p % w, p / w);
                in_margin &= if edge == 0 { x < margin } else { x >= w - margin };
                touches_end |= y == 0 || y == h - 1;
                for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                    for nx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                        let next = ny * w + nx;
                        if !seen[next] && crop.get_pixel(nx as u32, ny as u32)[0] < COUNT_PAPER {
                            seen[next] = true;
                            component.push(next);
                        }
                    }
                }
                cursor += 1;
            }
            if in_margin && touches_end {
                for p in component {
                    crop.put_pixel(
                        (p % w) as u32,
                        (p / w) as u32,
                        Rgba([COUNT_PAPER, COUNT_PAPER, COUNT_PAPER, 255]),
                    );
                }
            }
        }
    }
    true
}

fn light_count_has_ink(crop: &RgbaImage) -> bool {
    // The fixed crop includes the plate's rim. Contrast confined to that
    // rim tells us nothing about the digits; a nonblank plate keeps its
    // entire crop, including every digit and the optional prefix.
    let (w, h) = crop.dimensions();
    let (side, end) = (w / 7, h / 6);
    (end..h - end).any(|y| (side..w - side).any(|x| crop.get_pixel(x, y)[0] < COUNT_PAPER))
}

fn crop_text(frame: &RgbaImage, content: [f64; 4], r: [f64; 4]) -> Result<RgbaImage, ReadError> {
    let [x, y, w, h] = content;
    let rx = (x + r[0] * w).floor() as u32;
    let ry = (y + r[1] * h).floor() as u32;
    let right = (x + (r[0] + r[2]) * w).ceil() as u32;
    let bottom = (y + (r[1] + r[3]) * h).ceil() as u32;
    if right > frame.width() || bottom > frame.height() || right <= rx || bottom <= ry {
        return Err(ReadError::Empty);
    }
    Ok(image::imageops::crop_imm(frame, rx, ry, right - rx, bottom - ry).to_image())
}

fn scale_text(
    crop: &RgbaImage,
    target_height: Option<f64>,
    contrast: bool,
) -> Result<RgbaImage, ReadError> {
    let (rw, rh) = crop.dimensions();
    // Normalize both small and large text, bounded by the OCR engine's real
    // image limit rather than an arbitrary maximum enlargement factor.
    let max_dimension = OcrEngine::MaxImageDimension().map_err(|_| ReadError::Service)?;
    let source_height = rh as f64;
    let requested_scale = target_height.map_or(1.0, |height| height / source_height);
    let requested_padding = target_height.unwrap_or(rh as f64) / 10.0;
    let scale_limit = max_dimension as f64
        / (rw as f64 + 2.0 * requested_padding / requested_scale)
            .max(rh as f64 + 2.0 * requested_padding / requested_scale);
    let scale = requested_scale.min(scale_limit);
    let padding = (requested_padding * scale / requested_scale).floor() as u32;
    let mut data = image::imageops::resize(
        crop,
        ((rw as f64 * scale).floor() as u32).max(1),
        ((rh as f64 * scale).floor() as u32).max(1),
        FilterType::CatmullRom,
    );
    if contrast {
        let mut histogram = [0_u64; 256];
        for p in data.pixels_mut() {
            let gray = luminance(p);
            histogram[gray as usize] += 1;
            *p = Rgba([gray, gray, gray, 255]);
        }
        let threshold = otsu_threshold(&histogram);
        for p in data.pixels_mut() {
            let value = if p[0] > threshold { 255 } else { 0 };
            *p = Rgba([value, value, value, 255]);
        }
    }
    // Leave a background-colored margin so a digit touching a crop edge is
    // still separated from the OCR image boundary after enlargement.
    let mut background_bins = std::collections::BTreeMap::<[u8; 3], (usize, [u64; 3])>::new();
    for p in data.pixels() {
        let key = [p[0] / 32, p[1] / 32, p[2] / 32];
        let entry = background_bins.entry(key).or_default();
        entry.0 += 1;
        for channel in 0..3 {
            entry.1[channel] += p[channel] as u64;
        }
    }
    let (count, sum) = background_bins
        .into_values()
        .max_by_key(|(count, _)| *count)
        .ok_or(ReadError::Empty)?;
    let background = Rgba([
        (sum[0] / count as u64) as u8,
        (sum[1] / count as u64) as u8,
        (sum[2] / count as u64) as u8,
        255,
    ]);
    let mut padded = RgbaImage::from_pixel(
        data.width() + 2 * padding,
        data.height() + 2 * padding,
        background,
    );
    image::imageops::overlay(&mut padded, &data, padding as i64, padding as i64);
    Ok(padded)
}

fn recognize<T: Send + 'static>(
    engine: &OcrEngine,
    mut data: RgbaImage,
    deadline: Instant,
    read_result: fn(OcrResult) -> windows::core::Result<T>,
) -> Result<T, ReadError> {
    time_left(deadline)?;
    for p in data.pixels_mut() {
        p.0.swap(0, 2);
    }
    let writer = DataWriter::new().map_err(|_| ReadError::Service)?;
    writer
        .WriteBytes(data.as_raw())
        .map_err(|_| ReadError::Service)?;
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &writer.DetachBuffer().map_err(|_| ReadError::Service)?,
        BitmapPixelFormat::Bgra8,
        data.width() as i32,
        data.height() as i32,
        BitmapAlphaMode::Ignore,
    )
    .map_err(|_| ReadError::Service)?;
    time_left(deadline)?;
    let operation = engine
        .RecognizeAsync(&bitmap)
        .map_err(|_| ReadError::Service)?;
    OCR_CALLS.set(OCR_CALLS.get() + 1);
    let (sender, receiver) = mpsc::channel();
    // Each callback owns only this read's resources and completion channel.
    // Timeout discards the receiver; a late completion cannot publish a Hud.
    // Cancellation cannot authorize reuse of this engine or channel.
    let keep_engine = engine.clone();
    operation
        .when(move |result| {
            let _resources = (keep_engine, bitmap);
            let result = result.and_then(read_result).map_err(|_| ReadError::Service);
            let _ = sender.send(result);
        })
        .map_err(|_| ReadError::Service)?;
    wait_for_completion(receiver, deadline, || {
        let _ = operation.Cancel();
    })
}

fn result_text(result: OcrResult) -> windows::core::Result<String> {
    result.Text().map(|text| text.to_string())
}

fn text_at_scale(
    engine: &OcrEngine,
    frame: &RgbaImage,
    content: [f64; 4],
    r: [f64; 4],
    target_height: Option<f64>,
    contrast: bool,
    deadline: Instant,
) -> Result<String, ReadError> {
    time_left(deadline)?;
    let crop = crop_text(frame, content, r)?;
    let data = scale_text(&crop, target_height, contrast)?;
    recognize(engine, data, deadline, result_text)
}

fn consensus(readings: &[Option<u32>]) -> Option<u32> {
    let first = readings.iter().flatten().next()?;
    readings
        .iter()
        .flatten()
        .all(|value| value == first)
        .then_some(*first)
}

fn number_from_views(
    engine: &OcrEngine,
    frame: &RgbaImage,
    content: [f64; 4],
    views: &[[f64; 4]],
    parse: fn(&str, bool) -> Option<u32>,
    deadline: Instant,
) -> Result<Option<u32>, ReadError> {
    let read_views = |height, contrast, retry| -> Result<Vec<Option<u32>>, ReadError> {
        views
            .iter()
            .map(
                |r| match text_at_scale(engine, frame, content, *r, height, contrast, deadline) {
                    Ok(text) => Ok(parse(&text, retry)),
                    Err(ReadError::Empty) => Ok(None),
                    Err(error) => Err(error),
                },
            )
            .collect()
    };
    let readings = read_views(Some(TEXT_HEIGHT), false, false)?;
    if readings.iter().any(Option::is_some) {
        return Ok(consensus(&readings));
    }
    // Keep the existing round/remaining retries, including native large text.
    if views.iter().any(|r| r[3] * content[3] > TEXT_HEIGHT) {
        let readings = read_views(None, false, false)?;
        if readings.iter().any(Option::is_some) {
            return Ok(consensus(&readings));
        }
    }
    for (height, contrast) in [(60.0, false), (120.0, false), (TEXT_HEIGHT, true)] {
        let readings = read_views(Some(height), contrast, true)?;
        if readings.iter().any(Option::is_some) {
            return Ok(consensus(&readings));
        }
    }
    // Small fractions such as 44/45 need the established 40px final view.
    Ok(consensus(&read_views(Some(40.0), false, true)?))
}

fn count_number(text: &str, legacy_one: bool) -> Option<u32> {
    let field = text.trim();
    let field = field.strip_prefix(['×', 'x', 'X']).unwrap_or(field).trim();
    let digits: String = field
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| if legacy_one && matches!(c, 'L' | 'l') { '1' } else { c })
        .collect();
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

struct CountWord {
    left: f32,
    right: f32,
    text: String,
}

fn result_words(result: OcrResult) -> windows::core::Result<Vec<CountWord>> {
    let mut located = Vec::new();
    let lines = result.Lines()?;
    for i in 0..lines.Size()? {
        let words = lines.GetAt(i)?.Words()?;
        for j in 0..words.Size()? {
            let word = words.GetAt(j)?;
            let rect = word.BoundingRect()?;
            located.push(CountWord {
                left: rect.X,
                right: rect.X + rect.Width,
                text: word.Text()?.to_string(),
            });
        }
    }
    Ok(located)
}

fn record_count(hud: &mut Hud, slot: usize, text: &str, legacy_one: bool) {
    hud.counts[slot] = count_number(text, legacy_one);
    if hud.counts[slot].is_none() {
        let error = if text.trim().is_empty() {
            EMPTY_COUNT
        } else {
            INVALID_COUNT
        };
        hud.count_errors[slot] = Some(error.into());
    }
}

fn record_count_row(hud: &mut Hud, columns: &[(usize, [f32; 2])], words: &[CountWord]) {
    for &(slot, [left, right]) in columns {
        if hud.counts[slot].is_some() {
            continue; // a context tile, already read by the specialized classifier
        }
        let mut field: Vec<_> = words
            .iter()
            .filter(|w| w.left < right && w.right > left)
            .collect();
        if field.iter().any(|w| w.left < left || w.right > right) {
            // A word crossing the field edge is not a complete reading of
            // either field. Do not just drop it and parse the other words.
            hud.count_errors[slot] = Some(INVALID_COUNT.into());
            continue;
        }
        field.sort_by(|a, b| a.left.total_cmp(&b.left));
        let text = field
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        record_count(hud, slot, &text, false);
    }
}

fn read_counts(
    engine: &OcrEngine,
    frame: &RgbaImage,
    content: [f64; 4],
    deadline: Instant,
    hud: &mut Hud,
) -> Result<(), ReadError> {
    let mut light_tiles = Vec::with_capacity(3);
    for (slot, x) in COUNT_X.into_iter().enumerate() {
        time_left(deadline)?;
        let mut crop = match crop_text(frame, content, count_region(x)) {
            Ok(crop) => crop,
            Err(ReadError::Empty) => {
                hud.count_errors[slot] = Some(ReadError::Empty.message().into());
                continue;
            }
            Err(error) => return Err(error),
        };
        let light_ink = normalize_count_plate(&mut crop);
        if !light_ink && hud.counts[slot].is_some() {
            continue;
        }
        let empty = if light_ink {
            !light_count_has_ink(&crop)
        } else {
            crop.pixels().all(|p| p == crop.get_pixel(0, 0))
        };
        if empty {
            // A blank slot contributes no text or gap to the row.
            if hud.counts[slot].is_none() {
                hud.count_errors[slot] = Some("数量栏没有可读数字".into());
            }
            continue;
        }
        let data = scale_text(&crop, Some(TEXT_HEIGHT), false)?;
        if light_ink {
            light_tiles.push((slot, data));
        } else {
            let text = recognize(engine, data, deadline, result_text)?;
            record_count(hud, slot, &text, true);
        }
    }

    if light_tiles
        .iter()
        .any(|(slot, _)| hud.counts[*slot].is_none())
    {
        // The OCR line detector can omit a lone ×1 even with the full glyph
        // visible. Give the normalized plates a shared text line, retaining
        // their original slot indices when a card is empty or uses dark ink.
        const GUTTER: u32 = 12;
        let height = light_tiles
            .iter()
            .map(|(_, data)| data.height())
            .max()
            .unwrap();
        let width = GUTTER
            + light_tiles
                .iter()
                .map(|(_, data)| data.width() + GUTTER)
                .sum::<u32>();
        let mut row = RgbaImage::from_pixel(
            width,
            height,
            Rgba([COUNT_PAPER, COUNT_PAPER, COUNT_PAPER, 255]),
        );
        let mut left = GUTTER;
        let mut columns = Vec::with_capacity(light_tiles.len());
        for (slot, data) in light_tiles {
            let right = left + data.width();
            image::imageops::overlay(
                &mut row,
                &data,
                left as i64,
                ((height - data.height()) / 2) as i64,
            );
            columns.push((slot, [left as f32, right as f32]));
            left = right + GUTTER;
        }
        let words = recognize(engine, row, deadline, result_words)?;
        record_count_row(hud, &columns, &words);
    }
    Ok(())
}

pub fn numbers(s: &str) -> Vec<u32> {
    s.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect()
}

fn remaining_number(s: &str) -> Option<u32> {
    // Windows OCR may split one number into words, e.g. "1 5 / 4 5".
    // Join whitespace only inside the fraction payload, after its label.
    // A malformed or competing fraction stays unread instead of selecting
    // the last numeric word (which would silently turn 15 into 5).
    if s.matches(['/', '／']).count() != 1 {
        return None;
    }
    let payload = s.rsplit([':', '：']).next()?;
    let (numerator, denominator) = payload.split_once(['/', '／'])?;
    let parse_field = |field: &str| {
        let digits = field
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>();
        if !digits.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        digits.parse::<u32>().ok()
    };
    if parse_field(denominator)? != 45 {
        return None;
    }
    parse_field(numerator).filter(|n| *n <= 45)
}

pub fn read(frame: &RgbaImage) -> Hud {
    crate::vision::locate_content(frame)
        .map_or_else(Hud::default, |content| read_in_content(frame, content))
}

pub fn read_in_content(frame: &RgbaImage, content: [f64; 4]) -> Hud {
    Reader::default().read(frame, content)
}

#[derive(Default)]
pub struct Reader {
    geometry: Option<((u32, u32), crate::vision::Layout)>,
    // Store the actual input pixels, not a perceptual hash or the last good
    // number. An unread or changed field can never borrow another frame's value.
    previous: Option<(Inputs, Hud)>,
    failed_twice: bool,
}

// A visual-only check for competing, otherwise credible viewport hypotheses.
// Do not start Windows OCR or change caches during localization.
pub(crate) fn printed_remaining(frame: &RgbaImage, content: [f64; 4]) -> Option<u32> {
    digits::read(&fraction_crop(frame, content)?, Field::Remaining)
}

// At high render scales the enlarged filtered texture can join adjacent
// digits while the slash breaks into isolated subpixels. At some phases
// the upper loop of 8 also resembles an open 6. Require three full,
// consistent parses of the colon, numerator, slash and denominator in a
// scale band around the descriptor (12 rows, glyph ~half the strip).
fn normalized_fraction(crop: &RgbaImage) -> Option<u32> {
    const ROWS: u32 = 12;
    // Include smaller windows when there are still enough distinct
    // downscales. Never upsample a small glyph into new evidence.
    let last = (3 * ROWS).min(crop.height().saturating_sub(1));
    if last < 2 * ROWS || crop.width() == 0 {
        return None;
    }
    let parse = |h| {
        let w = (crop.width() * h + crop.height() / 2) / crop.height();
        let view = image::imageops::resize(crop, w, h, image::imageops::FilterType::Triangle);
        digits::read(&view, Field::Remaining)
    };
    let mut answer = None;
    let mut votes = 0;
    // One step per effective row of the digit, not subpixel duplicates.
    for h in (2 * ROWS..=last).step_by(2) {
        if let Some(n) = parse(h) {
            if answer.is_some_and(|old| old != n) {
                return None;
            }
            answer = Some(n);
            votes += 1;
        }
    }
    answer.filter(|_| votes >= 3)
}

fn fraction_crop(frame: &RgbaImage, content: [f64; 4]) -> Option<RgbaImage> {
    let center = crate::vision::layout_region(content, crate::vision::LayoutAnchor::Center);
    crop_text(frame, center, [0.706, 0.222, 0.096, 0.035]).ok()
}

// The locator can only nominate a duplicate measured layout for a later
// check. This callback never calls WinRT while holding the locator lock.
pub(crate) fn paired_fraction(frame: &RgbaImage, content: [f64; 4]) -> Option<u32> {
    let crop = fraction_crop(frame, content)?;
    digits::read(&crop, Field::Remaining).or_else(|| digits::fraction_support(&crop))
}

fn verified_fraction(
    frame: &RgbaImage,
    board: [f64; 4],
    peer: [f64; 4],
    mut read: impl FnMut([f64; 4], [f64; 4]) -> Result<String, ReadError>,
) -> Result<Option<u32>, ReadError> {
    let Some(value) = paired_fraction(frame, board) else { return Ok(None) };
    if paired_fraction(frame, peer) != Some(value) {
        return Ok(None);
    }
    // A wide and a tight crop for EACH camera. These overlap, so neither
    // voting nor filling a missing digit from another view is legitimate.
    let expected = format!("{value}/45");
    for canvas in [board, peer] {
        let center = crate::vision::layout_region(canvas, crate::vision::LayoutAnchor::Center);
        for view in REMAINING_VIEWS {
            let text = read(center, view)?;
            let (label, payload) = text.split_once([':', '：']).unwrap_or(("", &text));
            if label.chars().any(|c| c.is_ascii_digit()) {
                return Ok(None);
            }
            let compact: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
            if remaining_number(&text) != Some(value) || compact.replace('／', "/") != expected {
                return Ok(None);
            }
        }
    }
    Ok(Some(value))
}

// Reuse the same visual reader and, when needed, the same Windows OCR
// deadline for both proposals. Missing + missing is never agreement.
fn read_round(
    frame: &RgbaImage,
    layout: crate::vision::Layout,
    mut fallback: impl FnMut([f64; 4]) -> Result<Option<u32>, ReadError>,
) -> Result<Option<String>, ReadError> {
    let mut read = |canvas| {
        let center = crate::vision::layout_region(canvas, crate::vision::LayoutAnchor::Center);
        let crop = crop_text(frame, center, [0.704, 0.18, 0.103, 0.046])?;
        match digits::read(&crop, Field::Round) {
            Some(n) => Ok(Some(n)),
            None => fallback(center),
        }
    };
    let Some(round) = read(layout.board)? else {
        return Ok(None);
    };
    if let Some(peer) = layout.peer {
        if read(peer)? != Some(round) {
            return Ok(None);
        }
    }
    Ok(Some(round.to_string()))
}

type PlateReader<'a> = dyn FnMut(&RgbaImage) -> Result<Option<u32>, String> + 'a;

impl Reader {
    pub fn read(&mut self, frame: &RgbaImage, content: [f64; 4]) -> Hud {
        self.read_layout(frame, crate::vision::Layout::original(content), None)
    }

    pub(crate) fn read_layout(
        &mut self, frame: &RgbaImage, layout: crate::vision::Layout,
        mut model: Option<&mut PlateReader<'_>>,
    ) -> Hud {
        let content = layout.board;
        let geometry = (frame.dimensions(), layout);
        if self.geometry != Some(geometry) {
            self.previous = None;
            self.geometry = Some(geometry);
        }
        let Some(inputs) = field_inputs(frame, layout) else {
            self.previous = None;
            return Hud::default();
        };
        let same = |index: usize| {
            self.previous.as_ref().is_some_and(|(old, _)| {
                old.crops[index] == inputs.crops[index]
                    && (index != 0 || old.peer_remaining == inputs.peer_remaining)
                    && (index != 1 || old.peer_round == inputs.peer_round)
            })
        };
        let old = self.previous.as_ref().map(|(_, hud)| hud);
        let retry = old.is_some_and(|h| h.error.is_some()) && (0..5).all(same);
        if retry && self.failed_twice {
            // An unavailable service must not turn an unchanged screen into
            // an infinite timeout loop. Pixel changes and new refreshes reset it.
            return Hud {
                ocr_calls: 0,
                ..old.unwrap().clone()
            };
        }
        let mut hud = Hud::default();
        if same(0) {
            hud.remaining = old.and_then(|h| h.remaining);
            hud.remaining_ocr = old.is_some_and(|h| h.remaining_ocr);
        }
        if same(1) {
            hud.round = old.and_then(|h| h.round.clone());
        }
        // Cache keys include the full outer OCR views. The narrower visual
        // views skip the localized label, retaining the colon and /45.
        if hud.remaining.is_none() {
            hud.remaining = printed_remaining(frame, content).filter(|&n| {
                layout.peer.is_none_or(|other| printed_remaining(frame, other) == Some(n))
            });
            // Never settle a two-canvas disagreement this way. A new or
            // differing multi-scale reading also needs an independent count
            // from the board, not more views of the same printed text.
            if layout.peer.is_none() && model.is_some() {
                if let Some(n) = fraction_crop(frame, content).as_ref().and_then(normalized_fraction) {
                    hud.remaining_ocr = hud.remaining != Some(n);
                    hud.remaining = Some(n);
                }
            }
        }
        if hud.round.is_none() {
            hud.round = read_round(frame, layout, |_| Ok(None)).ok().flatten();
        }
        // A light-ink OCR line has three dependencies; invalidate all three
        // on any changed plate, including changes in the Finish state.
        if (2..5).all(same) {
            if let Some(old) = old {
                hud.counts = old.counts;
                hud.model_counts = old.model_counts;
            }
        }
        let mut veto: [Option<String>; 3] = Default::default();
        for (slot, count) in hud.counts.iter_mut().enumerate() {
            if count.is_some() {
                continue;
            }
            let plate = &inputs.crops[slot + 2];
            *count = digits::read(plate, Field::Count);
            if count.is_some() {
                continue;
            }
            // The worker gets only the unmodified plate, never the geometry
            // reader's suggestion, the other slots or a prior inventory.
            if let Some(reader) = model.as_deref_mut() {
                if let Some(physical) = digits::corroboration(plate) {
                    match reader(plate) {
                        Ok(Some(n)) if n == physical => {
                            *count = Some(n);
                            hud.model_counts[slot] = true;
                        }
                        Ok(_) => veto[slot] = Some("数量模型与字形未能共同确认".into()),
                        Err(reason) => veto[slot] = Some(reason),
                    }
                }
            }
        }
        let needs_count = (0..3).any(|i| hud.counts[i].is_none() && veto[i].is_none());
        if hud.remaining.is_none() || hud.round.is_none() || needs_count {
            OCR_CALLS.set(0);
            if let Err(error) = fallback(frame, layout, &mut hud) {
                hud.failed_field(error);
            }
            hud.ocr_calls = OCR_CALLS.get();
        }
        // Windows OCR of a shared row must not undo a per-slot rejection.
        for (i, reason) in veto.into_iter().enumerate() {
            if reason.is_some() {
                hud.counts[i] = None;
                hud.count_errors[i] = reason;
            }
        }
        // A single-canvas read can leave the round optional. A duplicate
        // cannot: geometry alone must never permit a conflicting header.
        if layout.peer.is_some() && hud.round.is_none() && hud.error.is_none() {
            hud.round_pending = hud.round_error.is_none();
            hud.error = Some(hud.round_error.clone()
                .unwrap_or_else(|| "正在确认轮次，暂停推荐".into()));
        }
        if layout.peer.is_some() && hud.remaining.is_none() && hud.error.is_none() {
            hud.fraction_pending = true;
            hud.error = Some("未读到剩余格数，等待清晰画面".into());
        }
        self.failed_twice = retry && hud.error.is_some();
        self.previous = Some((inputs, hud.clone()));
        hud
    }
}

struct Inputs {
    crops: [RgbaImage; 5],
    peer_round: Option<RgbaImage>,
    peer_remaining: Option<RgbaImage>,
}

fn field_inputs(frame: &RgbaImage, layout: crate::vision::Layout) -> Option<Inputs> {
    let content = layout.board;
    let [x, y, w, h] = content;
    if content.iter().any(|n| !n.is_finite())
        || x < 0.0
        || y < 0.0
        || w <= 0.0
        || h <= 0.0
        || x + w > frame.width() as f64
        || y + h > frame.height() as f64
    {
        return None;
    }
    let center = crate::vision::layout_region(content, crate::vision::LayoutAnchor::Center);
    let bottom = crate::vision::layout_region(layout.cards, crate::vision::LayoutAnchor::Bottom);
    let (peer_round, peer_remaining) = match layout.peer {
        Some(other) => {
            let peer = crate::vision::layout_region(other, crate::vision::LayoutAnchor::Center);
            (Some(crop_text(frame, peer, ROUND_VIEWS[0]).ok()?),
             Some(crop_text(frame, peer, REMAINING_VIEWS[0]).ok()?))
        }
        None => (None, None),
    };
    let crops = [
        crop_text(frame, center, REMAINING_VIEWS[0]).ok()?,
        crop_text(frame, center, ROUND_VIEWS[0]).ok()?,
        crop_text(frame, bottom, count_region(COUNT_X[0])).ok()?,
        crop_text(frame, bottom, count_region(COUNT_X[1])).ok()?,
        crop_text(frame, bottom, count_region(COUNT_X[2])).ok()?,
    ];
    Some(Inputs { crops, peer_round, peer_remaining })
}

fn fallback(frame: &RgbaImage, layout: crate::vision::Layout, hud: &mut Hud) -> Result<(), ReadError> {
    let deadline = Instant::now() + READ_TIMEOUT;
    // New engine per read: a previously timed-out operation owns no shared
    // engine or mutex needed by this capture.
    let engine = Language::CreateLanguage(&"zh-Hans".into())
        .ok()
        .and_then(|l| OcrEngine::TryCreateFromLanguage(&l).ok())
        .or_else(|| OcrEngine::TryCreateFromUserProfileLanguages().ok());
    let engine = engine.ok_or(ReadError::Service)?;
    read_fields(&engine, frame, layout, deadline, hud)
}

fn read_fields(
    engine: &OcrEngine,
    frame: &RgbaImage,
    layout: crate::vision::Layout,
    deadline: Instant,
    hud: &mut Hud,
) -> Result<(), ReadError> {
    let centered = crate::vision::layout_region(layout.board, crate::vision::LayoutAnchor::Center);
    let bottom = crate::vision::layout_region(layout.cards, crate::vision::LayoutAnchor::Bottom);
    if hud.remaining.is_none() {
        if let Some(peer) = layout.peer {
            hud.remaining = verified_fraction(frame, layout.board, peer, |center, view| {
                text_at_scale(engine, frame, center, view, Some(TEXT_HEIGHT), false, deadline)
            })?;
            hud.remaining_ocr = hud.remaining.is_some();
        } else {
            hud.remaining = number_from_views(
                engine, frame, centered, &REMAINING_VIEWS,
                |text, _| remaining_number(text), deadline,
            )?;
        }
    }
    if hud.counts.contains(&None) {
        read_counts(engine, frame, bottom, deadline, hud)?;
    }
    // A missing round cannot starve the required fraction or inventory.
    if hud.round.is_none() {
        hud.round = read_round(frame, layout, |view| {
            number_from_views(
                engine,
                frame,
                view,
                &ROUND_VIEWS,
                |text, _| {
                    numbers(text)
                        .last()
                        .copied()
                        .filter(|n| *n > 0 && *n < 10000)
                },
                deadline,
            )
        })?;
    }
    Ok(())
}

#[cfg(all(test, feature = "capture-fixtures"))]
#[path = "fraction_checks.rs"]
mod fraction_checks;

#[cfg(all(test, feature = "capture-fixtures"))]
#[path = "round_checks.rs"]
mod round_checks;

#[cfg(test)]
mod tests {
    use super::*;
    fn real(name: &str) -> RgbaImage {
        image::open(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(format!("{name}.png")),
        )
        .unwrap()
        .into_rgba8()
    }

    #[cfg(feature = "capture-fixtures")]
    #[test]
    fn printed_round_preserves_blended_strokes_on_a_small_blue_header() {
        let opening = real("pc-global-printed-20261213-4k");
        let small = image::imageops::thumbnail(&opening, 960, 540);
        let mut label = crop_text(
            &small,
            [0., 0., 960., 540.],
            [0.704, 0.18, 0.103, 0.046],
        )
        .unwrap();
        assert_eq!(digits::read(&label, Field::Round), Some(1));
        // Remove the number, keeping the real yellow suffix and blue band.
        for (x, _, pixel) in label.enumerate_pixels_mut() {
            if (35..43).contains(&x) {
                *pixel = Rgba([45, 76, 114, 255]);
            }
        }
        assert_eq!(digits::read(&label, Field::Round), None);
    }

    #[test]
    fn printed_fields_read_failed_huds_without_starting_windows_ocr() {
        let mut reader = Reader::default();
        for (name, round, remaining, counts) in [
            ("vision-other-items", "1", 25, [1, 4, 1]),
            ("vision-after-realtime-flip", "1", 24, [1, 4, 1]),
            ("vision-waterguns-finished", "1", 19, [0, 4, 1]),
            ("vision-user-20261007-bow", "3", 44, [1, 4, 3]),
            (
                "vision-pc-user-20261008-remaining44-partial",
                "6",
                44,
                [1, 4, 3],
            ),
            #[cfg(feature = "capture-fixtures")]
            ("pc-jp-20261201-fullscreen-initial", "1", 45, [4, 3, 1]),
        ] {
            let frame = real(name);
            let content = crate::vision::locate_content(&frame).unwrap();
            let hud = reader.read(&frame, content);
            assert_eq!(hud.round.as_deref(), Some(round), "{name}: {hud:?}");
            assert_eq!(hud.remaining, Some(remaining), "{name}: {hud:?}");
            assert_eq!(hud.counts, counts.map(Some), "{name}: {hud:?}");
            assert_eq!(hud.ocr_calls, 0, "{name}: {hud:?}");
        }
    }

    #[test]
    fn unread_pixels_never_borrow_an_earlier_count_and_clean_input_recovers() {
        let _com = pixel_test_engine();
        let mut reader = Reader::default();
        let frame = real("vision-pc-user-20261008-count-one-round6");
        let content = crate::vision::locate_content(&frame).unwrap();
        let original = reader.read(&frame, content);
        assert_eq!(original.counts, [Some(1), Some(4), Some(3)]);
        let mut blank = frame.clone();
        for y in 713..745 {
            for x in 340..385 {
                blank.put_pixel(x, y, Rgba([246, 246, 246, 255]));
            }
        }
        for _ in 0..2 {
            let missed = reader.read(&blank, content);
            assert_eq!(missed.counts, [Some(1), None, Some(3)]);
            assert!(missed.count_errors[1].is_some());
            assert_eq!(missed.remaining, Some(45));
        }
        assert_eq!(reader.read(&frame, content).counts, original.counts);
        assert_eq!(reader.read(&frame, content).ocr_calls, 0);
    }

    #[test]
    fn failure_reports_only_unavailable_fields_and_preserves_mandatory_checks() {
        let mut hud = Hud {
            remaining: Some(19),
            counts: [None, Some(4), Some(1)],
            ..Hud::default()
        };
        hud.failed_field(ReadError::Service);
        assert!(hud.error.is_none());
        assert!(hud.round_error.is_some());
        assert_eq!(hud.counts, [None, Some(4), Some(1)]);
        assert!(hud.count_errors[0].is_some() && hud.count_errors[1].is_none());
        hud.remaining = None;
        hud.failed_field(ReadError::Timeout);
        assert_eq!(hud.error.as_deref(), Some(ReadError::Timeout.message()));
    }

    #[test]
    fn fraction_requires_real_suffix_and_count_requires_both_glyphs() {
        let frame = real("vision-initial");
        let content = crate::vision::locate_content(&frame).unwrap();
        let mut fraction = crop_text(&frame, content, [0.706, 0.222, 0.096, 0.035]).unwrap();
        assert_eq!(digits::read(&fraction, Field::Remaining), Some(45));
        for y in 0..fraction.height() {
            for x in fraction.width() * 7 / 10..fraction.width() {
                fraction.put_pixel(x, y, Rgba([220, 225, 230, 255]));
            }
        }
        assert_eq!(digits::read(&fraction, Field::Remaining), None);
        let mut count = crop_text(&frame, content, count_region(COUNT_X[0])).unwrap();
        assert_eq!(digits::read(&count, Field::Count), Some(2));
        for y in 0..count.height() {
            for x in 0..count.width() * 55 / 100 {
                count.put_pixel(x, y, Rgba([245, 245, 245, 255]));
            }
        }
        assert_eq!(digits::read(&count, Field::Count), None);
    }

    fn pixel_test_engine() -> OcrEngine {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
        Language::CreateLanguage(&"zh-Hans".into())
            .ok()
            .and_then(|language| OcrEngine::TryCreateFromLanguage(&language).ok())
            .or_else(|| OcrEngine::TryCreateFromUserProfileLanguages().ok())
            .expect("local Windows OCR engine")
    }
    #[test]
    fn count_field_requires_the_complete_numeric_payload() {
        for (text, expected) in [
            ("1", 1),
            ("L", 1),
            ("xl", 1),
            ("× 12", 12),
            ("X1 2", 12),
            ("0", 0),
            ("4294967295", u32::MAX),
        ] {
            assert_eq!(count_number(text, true), Some(expected), "{text}");
        }
        for text in [
            "",
            "x",
            "xx1",
            "第7轮 ×1",
            "1/45",
            "-1",
            "+1",
            "1?",
            "1 ×2",
            "4294967296",
        ] {
            assert_eq!(count_number(text, true), None, "{text}");
        }
    }

    fn count_word(text: &str, left: f32, right: f32) -> CountWord {
        CountWord {
            left,
            right,
            text: text.into(),
        }
    }

    #[test]
    fn light_count_row_omits_blank_rims_but_keeps_interior_ink() {
        let mut crop = RgbaImage::from_fn(116, 81, |x, y| {
            let shade = if y < 9 || (x < 5 && y < 50) { 90 } else { COUNT_PAPER };
            Rgba([shade, shade, shade, 255])
        });
        assert!(!light_count_has_ink(&crop));
        for y in 23..67 {
            crop.put_pixel(65, y, Rgba([90, 90, 90, 255]));
        }
        assert!(light_count_has_ink(&crop));
    }

    #[test]
    fn count_row_keeps_original_slots_and_all_digits_in_horizontal_order() {
        let mut hud = Hud::default();
        // An independently read shallow plate is not part of the light-ink row.
        record_count(&mut hud, 1, "× 0", true);
        record_count_row(
            &mut hud,
            &[(0, [12.0, 142.0]), (2, [154.0, 284.0])],
            &[
                count_word("3", 228.0, 251.0),
                count_word("4", 84.0, 110.0),
                count_word("×", 185.0, 208.0),
                count_word("1", 212.0, 225.0),
                count_word("×", 54.0, 81.0),
            ],
        );
        assert_eq!(hud.counts, [Some(4), Some(0), Some(13)]);
        assert_eq!(hud.count_errors, [None, None, None]);
    }

    #[test]
    fn count_row_rejects_a_crossing_word_and_never_repairs_a_one() {
        let mut hud = Hud::default();
        let columns = [(0, [12.0, 142.0]), (2, [154.0, 284.0])];
        for text in ["xl", "xL", "xI", "×"] {
            record_count_row(
                &mut hud,
                &columns,
                &[count_word("4", 84.0, 110.0), count_word(text, 185.0, 208.0)],
            );
            assert_eq!(hud.counts, [Some(4), None, None]);
            assert_eq!(hud.count_errors[2].as_deref(), Some(INVALID_COUNT));
        }

        let mut hud = Hud::default();
        record_count_row(
            &mut hud,
            &columns,
            &[
                count_word("4", 84.0, 110.0),
                count_word("1", 130.0, 160.0),
                count_word("3", 215.0, 241.0),
            ],
        );
        assert_eq!(hud.counts, [None, None, None]);
        assert_eq!(hud.count_errors[0].as_deref(), Some(INVALID_COUNT));
        assert_eq!(hud.count_errors[2].as_deref(), Some(INVALID_COUNT));
    }

    #[test]
    fn timeout_releases_caller_and_late_results_are_isolated() {
        let (old_sender, old_receiver) = mpsc::channel::<Result<u32, ReadError>>();
        let start = Instant::now();
        let cancelled = std::cell::Cell::new(false);
        assert_eq!(
            wait_for_completion(old_receiver, start + Duration::from_millis(20), || {
                cancelled.set(true)
            }),
            Err(ReadError::Timeout)
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(cancelled.get()); // Model Cancel acknowledged while old operation stays pending.
        let (new_sender, new_receiver) = mpsc::channel();
        new_sender.send(Ok(4)).unwrap();
        assert!(old_sender.send(Ok(1)).is_err());
        assert_eq!(
            wait_for_completion(
                new_receiver,
                Instant::now() + Duration::from_secs(1),
                || panic!("successful read cancelled")
            ),
            Ok(4)
        );
        assert_eq!(time_left(start), Err(ReadError::Timeout));
    }
    #[test]
    fn expired_read_stops_fields_and_a_new_read_succeeds() {
        let engine = pixel_test_engine();
        let frame = image::open(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/vision-pc-user-20261008-remaining22-third-one.png"
        ))
        .unwrap()
        .to_rgba8();
        let content = crate::vision::locate_content(&frame).unwrap();
        let mut expired = Hud::default();
        assert_eq!(
            read_fields(&engine, &frame, crate::vision::Layout::original(content), Instant::now(), &mut expired),
            Err(ReadError::Timeout)
        );
        assert_eq!(expired.remaining, None);
        assert_eq!(expired.round, None);
        assert_eq!(expired.counts, [None; 3]);
        let (old_sender, old_receiver) = mpsc::channel::<Result<String, ReadError>>();
        assert_eq!(
            wait_for_completion(
                old_receiver,
                Instant::now() + Duration::from_millis(10),
                || {}
            ),
            Err(ReadError::Timeout)
        );
        // The simulated operation ignores cancellation and completes only after
        // another real Windows OCR read. It cannot reach that read's Hud.
        let current = read(&frame);
        assert!(old_sender.send(Ok("99".into())).is_err());
        assert_eq!(current.remaining, Some(22));
        assert_eq!(current.round.as_deref(), Some("6"));
        assert_eq!(current.counts, [Some(0), Some(4), Some(1)]);
        assert_eq!(current.error, None);
    }
    #[test]
    fn complete_multi_digit_field_and_empty_field_keep_other_hud_values() {
        let _engine = pixel_test_engine();
        let mut frame = image::open(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/vision-pc-user-20261008-remaining22-third-one.png"
        ))
        .unwrap()
        .to_rgba8();
        // Derived-pixel fixture: form x11 from the real third card's x1. This
        // tests a complete multi-digit field, not a real captured inventory of 11.
        let prefix = image::imageops::crop_imm(&frame, 487, 722, 9, 16).to_image();
        let digit = image::imageops::crop_imm(&frame, 496, 722, 10, 16).to_image();
        let background = *frame.get_pixel(510, 722);
        for y in 720..740 {
            for x in 481..515 {
                frame.put_pixel(x, y, background);
            }
        }
        image::imageops::overlay(&mut frame, &prefix, 482, 722);
        image::imageops::overlay(&mut frame, &digit, 492, 722);
        image::imageops::overlay(&mut frame, &digit, 502, 722);
        let hud = read(&frame);
        assert_eq!(hud.remaining, Some(22), "{hud:?}");
        assert_eq!(hud.round.as_deref(), Some("6"), "{hud:?}");
        assert_eq!(hud.counts, [Some(0), Some(4), Some(11)], "{hud:?}");
        let bottom = crate::vision::layout_region(
            crate::vision::locate_content(&frame).unwrap(),
            crate::vision::LayoutAnchor::Bottom,
        );
        for y in (bottom[1] + 0.931 * bottom[3]).floor() as u32
            ..(bottom[1] + 0.968 * bottom[3]).ceil() as u32
        {
            for x in (bottom[0] + 0.155 * bottom[2]).floor() as u32
                ..(bottom[0] + 0.185 * bottom[2]).ceil() as u32
            {
                frame.put_pixel(x, y, background);
            }
        }
        let hud = read(&frame);
        assert_eq!(hud.remaining, Some(22), "{hud:?}");
        assert_eq!(hud.round.as_deref(), Some("6"), "{hud:?}");
        assert_eq!(hud.counts, [None, Some(4), Some(11)], "{hud:?}");
        assert_eq!(
            hud.count_errors,
            [Some("数量栏没有可读数字".into()), None, None]
        );
        assert_eq!(hud.error, None);
    }

    #[test]
    fn an_empty_ocr_reply_is_distinct_from_a_visually_blank_plate() {
        let mut hud = Hud::default();
        record_count(&mut hud, 0, "", false);
        assert_eq!(hud.count_errors[0].as_deref(), Some("OCR返回空文本"));
        assert_eq!(hud.counts, [None; 3]);
    }
    #[test]
    fn real_pc_failed_quantity_frames_read_complete_hud() {
        let _engine = pixel_test_engine();
        for (name, round, remaining, counts) in [
            (
                "vision-pc-user-20261006-count-one-window.png",
                "1",
                19,
                [0, 1, 2],
            ),
            (
                "vision-pc-user-20261008-count-one-round6.png",
                "6",
                45,
                [1, 4, 3],
            ),
            (
                "vision-pc-user-20261008-remaining22-third-one.png",
                "6",
                22,
                [0, 4, 1],
            ),
            (
                "vision-pc-global-fullscreen-initial.png",
                "2",
                45,
                [1, 2, 5],
            ),
        ] {
            let frame = image::open(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures")
                    .join(name),
            )
            .unwrap()
            .to_rgba8();
            let hud = read(&frame);
            eprintln!("{name}: {hud:?}");
            assert_eq!(hud.remaining, Some(remaining), "{name}: {hud:?}");
            assert_eq!(hud.round.as_deref(), Some(round), "{name}: {hud:?}");
            assert_eq!(hud.counts, counts.map(Some), "{name}: {hud:?}");
            assert_eq!(hud.count_errors, [None, None, None], "{name}");
            assert_eq!(hud.error, None, "{name}");
        }
    }
    #[test]
    fn round_seven_quantity_one_survives_window_scaling() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
        let frame = image::open(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/vision-resolution-round-seven.png"
        ))
        .unwrap()
        .to_rgba8();
        for width in [1960, 960, 1440, 2560, 3840] {
            let height =
                (frame.height() as f64 * width as f64 / frame.width() as f64).round() as u32;
            let resized = image::imageops::resize(&frame, width, height, FilterType::CatmullRom);
            let hud = read(&resized);
            assert_eq!(hud.remaining, Some(32), "width={width}: {hud:?}");
            assert_eq!(hud.round.as_deref(), Some("7"), "width={width}: {hud:?}");
            assert_eq!(
                hud.counts,
                [Some(1), Some(2), Some(5)],
                "width={width}: {hud:?}"
            );
        }
    }
    #[test]
    fn numeric_fields_are_separate() {
        assert_eq!(numbers("剩余格子 44 / 45"), vec![44, 45]);
        assert_eq!(numbers("×2"), vec![2]);
    }
    #[test]
    fn remaining_fraction_joins_only_its_ocr_spaced_digits() {
        assert_eq!(remaining_number("剩 余 格 子 数 量 ： 1 5 / 45"), Some(15));
        assert_eq!(remaining_number("1 5 / 4 5"), Some(15));
        assert_eq!(
            remaining_number("第 3 轮 剩余格子数量：1 5 / 4 5"),
            Some(15)
        );
        assert_eq!(remaining_number("0 / 45"), Some(0));
        assert_eq!(remaining_number("45 / 45"), Some(45));
        assert_eq!(remaining_number("： 44 ／ 45"), Some(44));
    }
    #[test]
    fn remaining_fraction_rejects_invalid_or_ambiguous_fields() {
        for text in [
            "15 45",
            "15 / 44",
            "46 / 45",
            "15 / 45 / 45",
            "15 / 45：5 / 45",
            "15 / 45：5 ／ 45",
            "： ／ 45",
            "1?5 / 45",
            "15 / 4?5",
            "+15 / 45",
            "1 5 4 5 / 45",
            "第3轮 1 5 / 45",
            "： / 45",
            "15 / 45 3",
        ] {
            assert_eq!(remaining_number(text), None, "{text}");
        }
    }
    #[test]
    fn conflicting_numeric_views_stay_unread() {
        assert_eq!(consensus(&[Some(15), None]), Some(15));
        assert_eq!(consensus(&[Some(15), Some(15)]), Some(15));
        assert_eq!(consensus(&[Some(15), Some(5)]), None);
        assert_eq!(consensus(&[None, None]), None);
    }
    #[test]
    fn real_round6_remaining44_keeps_fraction_and_partial_board_consistent() {
        let _engine = pixel_test_engine();
        let frame = image::open(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/vision-pc-user-20261008-remaining44-partial.png"
        ))
        .unwrap()
        .to_rgba8();
        let hud = read(&frame);
        assert_eq!(hud.remaining, Some(44));
        assert_eq!(hud.round.as_deref(), Some("6"));
        assert_eq!(hud.counts, [Some(1), Some(4), Some(3)]);
    }
    #[test]
    fn invalid_content_does_not_read_or_guess_hud() {
        let frame = RgbaImage::new(960, 570);
        for content in [
            [0.0, 0.0, 0.0, 0.0],
            [-1.0, 0.0, 960.0, 540.0],
            [0.0, 0.0, 961.0, 540.0],
            [0.0, 31.0, 960.0, 540.0],
            [0.0, 0.0, f64::NAN, 540.0],
        ] {
            let hud = read_in_content(&frame, content);
            assert_eq!(hud.remaining, None);
            assert_eq!(hud.round, None);
            assert_eq!(hud.counts, [None; 3]);
        }
    }
    #[test]
    fn real_mid_round_card_counts_are_remaining_counts() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
        let frame = image::open(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/vision-phones-completed.png"
        ))
        .unwrap()
        .to_rgba8();
        let hud = read(&frame);
        assert_eq!(hud.remaining, Some(13));
        assert_eq!(hud.round.as_deref(), Some("1"));
        assert_eq!(hud.counts, [Some(0), Some(1), Some(1)]);
    }
    #[test]
    fn real_round_three_remaining_keeps_the_split_tens_digit() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
        let frame = image::open(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/vision-ocr-round-three-remaining-15.png"
        ))
        .unwrap()
        .to_rgba8();
        let hud = read(&frame);
        assert_eq!(hud.remaining, Some(15));
        assert_eq!(hud.round.as_deref(), Some("3"));
        assert_eq!(hud.counts, [Some(0), Some(0), Some(2)]);
    }
    #[test]
    fn small_round_three_hud_reads_all_current_numbers() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
        let frame = image::open(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/vision-ocr-round-three-remaining-15.png"
        ))
        .unwrap()
        .to_rgba8();
        for (width, height) in [(1440, 855), (960, 570)] {
            let resized = image::imageops::resize(&frame, width, height, FilterType::CatmullRom);
            let hud = read(&resized);
            assert_eq!(hud.remaining, Some(15), "{width}x{height}: {hud:?}");
            assert_eq!(hud.round.as_deref(), Some("3"), "{width}x{height}: {hud:?}");
            assert_eq!(
                hud.counts,
                [Some(0), Some(0), Some(2)],
                "{width}x{height}: {hud:?}"
            );
        }
    }
    #[test]
    fn real_fullscreen_hud_is_normalized_to_window_ocr_scale() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
        let frame = image::open(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/vision-ocr-fullscreen-3840.png"
        ))
        .unwrap()
        .to_rgba8();
        let hud = read(&frame);
        assert_eq!(hud.remaining, Some(13));
        assert_eq!(hud.round.as_deref(), Some("1"));
        assert_eq!(hud.counts, [Some(0), Some(1), Some(1)]);
    }
    #[test]
    fn real_round_two_hud_reads_window_and_fullscreen_counts() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
        for (filename, remaining, counts) in [
            ("vision-round-two-initial.png", 45, [1, 2, 5]),
            ("vision-ocr-round-two-fullscreen-3840.png", 42, [1, 2, 4]),
        ] {
            let frame = image::open(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures")
                    .join(filename),
            )
            .unwrap()
            .to_rgba8();
            let hud = read(&frame);
            assert_eq!(hud.remaining, Some(remaining), "{filename}");
            assert_eq!(hud.round.as_deref(), Some("2"), "{filename}");
            assert_eq!(hud.counts, counts.map(Some), "{filename}");
        }
    }
    #[test]
    fn window_hud_survives_larger_viewport_scales() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
        let frame = image::open(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/vision-phones-completed.png"
        ))
        .unwrap()
        .to_rgba8();
        for width in [2560, 3840] {
            let height =
                (frame.height() as f64 * width as f64 / frame.width() as f64).round() as u32;
            let resized = image::imageops::resize(&frame, width, height, FilterType::CatmullRom);
            let hud = read(&resized);
            assert_eq!(hud.remaining, Some(13), "width={width}");
            assert_eq!(hud.round.as_deref(), Some("1"), "width={width}");
            assert_eq!(hud.counts, [Some(0), Some(1), Some(1)], "width={width}");
        }
    }
}

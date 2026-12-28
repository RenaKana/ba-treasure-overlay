//! Control-window preview only. Recognition and cover sampling always see the
//! source raster. A scanline is enough for separable triangle filtering.
use image::{codecs::jpeg::JpegEncoder, RgbImage, RgbaImage};
use tauri::{http, Manager};

struct Axis {
    spans: Vec<(usize, std::ops::Range<usize>)>,
    weights: Vec<f32>,
}

impl Axis {
    // Match image::imageops::FilterType::Triangle at pixel centres, including
    // its order of f32 operations. Quantize only after both passes.
    fn new(src: usize, dst: usize) -> Self {
        let ratio = src as f32 / dst as f32;
        let radius = ratio.max(1.);
        let mut weights = Vec::with_capacity(2 * (src + dst));
        let mut spans = Vec::with_capacity(dst);
        for i in 0..dst {
            let center = (i as f32 + 0.5) * ratio;
            let left = ((center - radius).floor() as usize).min(src - 1);
            let right = ((center + radius).ceil() as usize).clamp(left + 1, src);
            let begin = weights.len();
            let mut total = 0.;
            for j in left..right {
                let value = (1. - ((j as f32 - (center - 0.5)) / radius).abs()).max(0.);
                weights.push(value);
                total += value;
            }
            for w in &mut weights[begin..] {
                *w /= total;
            }
            let end = weights.len();
            let skip = usize::from(weights[begin] == 0.);
            let trim = usize::from(weights[end - 1] == 0.);
            spans.push((left + skip, begin + skip..end - trim));
        }
        Self { spans, weights }
    }

    fn iter(&self) -> impl Iterator<Item = (usize, &[f32])> {
        self.spans
            .iter()
            .map(|(left, range)| (*left, &self.weights[range.clone()]))
    }
}

fn resize(image: &RgbaImage, width: usize, height: usize) -> RgbImage {
    let source_width = image.width() as usize;
    let stride = source_width * 4;
    let x = Axis::new(source_width, width);
    let y = Axis::new(image.height() as usize, height);
    let mut line = vec![0f32; stride];
    let mut output = RgbImage::new(width as u32, height as u32);
    let data = image.as_raw();
    for ((first, weights), dest) in y.iter().zip(output.as_mut().chunks_exact_mut(3 * width)) {
        line.fill(0.);
        for (k, &weight) in weights.iter().enumerate() {
            let offset = (first + k) * stride;
            let row = &data[offset..offset + stride];
            for (acc, &v) in line.iter_mut().zip(row) {
                *acc += v as f32 * weight;
            }
        }
        for ((left, weights), pixel) in x.iter().zip(dest.chunks_exact_mut(3)) {
            let mut rgb = [0f32; 3];
            let strip = &line[4 * left..4 * (left + weights.len())];
            for (source, &weight) in strip.chunks_exact(4).zip(weights) {
                for c in 0..3 {
                    rgb[c] += source[c] * weight;
                }
            }
            for c in 0..3 {
                pixel[c] = rgb[c].round() as u8;
            }
        }
    }
    output
}

pub fn encode(image: &RgbaImage) -> Result<Vec<u8>, image::ImageError> {
    let ratio = (960.0 / image.width() as f64).min(600.0 / image.height() as f64);
    let scaled = resize(
        image,
        (image.width() as f64 * ratio).round().max(1.) as usize,
        (image.height() as f64 * ratio).round().max(1.) as usize,
    );
    let mut jpg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpg, 72).encode_image(&scaled)?;
    Ok(jpg)
}

// No image data in the JavaScript event source. Keep the visible frame and
// its replacement while WebView2 fetches them. Never serve a newer frame for
// a retired URL, even after a reconnect.
#[derive(Default)]
pub struct Frames {
    sequence: u64,
    slots: [Option<(u64, Vec<u8>)>; 2],
}

impl Frames {
    pub fn install(&mut self, bytes: Vec<u8>) -> String {
        // A geometry preview and its first confirmed board can carry
        // the very same JPEG. Give identical bytes the same image source.
        let last = self.slots[(self.sequence & 1) as usize].as_ref();
        if !last.is_some_and(|(_, prev)| *prev == bytes) {
            self.sequence += 1;
            self.slots[(self.sequence & 1) as usize] = Some((self.sequence, bytes));
        }
        format!("http://ba-preview.localhost/{}", self.sequence)
    }
    pub fn clear(&mut self) {
        self.slots = [None, None];
    }
    fn get(&self, id: u64) -> Option<Vec<u8>> {
        let (key, bytes) = self.slots[(id & 1) as usize].as_ref()?;
        (*key == id).then(|| bytes.clone())
    }
}

pub fn serve(
    ctx: tauri::UriSchemeContext<'_, tauri::Wry>,
    req: http::Request<Vec<u8>>,
) -> http::Response<Vec<u8>> {
    let bytes = if ctx.webview_label() == "main" && req.method() == http::Method::GET {
        req.uri()
            .path()
            .strip_prefix('/')
            .and_then(|s| s.parse::<u64>().ok())
            .and_then(|id| {
                ctx.app_handle()
                    .state::<super::AppState>()
                    .previews
                    .lock()
                    .unwrap()
                    .get(id)
            })
    } else {
        None
    };
    http::Response::builder()
        .status(if bytes.is_some() { 200 } else { 410 })
        .header(http::header::CACHE_CONTROL, "no-store")
        .header(http::header::CONTENT_TYPE, "image/jpeg")
        .body(bytes.unwrap_or_default())
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_rgb_as_full_float_resize() {
        for (w, h, x, y) in [
            (1, 1, 37, 20),
            (60, 39, 113, 73),
            (1280, 720, 960, 540),
            (1924, 1142, 960, 570),
            (3840, 2160, 960, 540),
        ] {
            let img = RgbaImage::from_fn(w, h, |x, y| {
                image::Rgba([
                    (x * y) as u8,
                    (y * 173 + x * 37) as u8,
                    (x ^ y) as u8,
                    x as u8,
                ])
            });
            let expected =
                image::imageops::resize(&img, x, y, image::imageops::FilterType::Triangle);
            let expected = image::DynamicImage::ImageRgba8(expected).to_rgb8();
            assert!(
                resize(&img, x as usize, y as usize) == expected,
                "{w} x {h}"
            );
        }
    }

    #[test]
    fn old_urls_cannot_show_newer_pixels() {
        let mut frames = Frames::default();
        for n in 1..=3 {
            frames.install(vec![n]);
        }
        assert_eq!(frames.install(vec![3]), "http://ba-preview.localhost/3");
        assert_eq!(frames.get(1), None);
        assert_eq!(frames.get(2), Some(vec![2]));
        assert_eq!(frames.get(3), Some(vec![3]));
        frames.clear();
        frames.install(vec![4]);
        assert!(frames.get(2).is_none() && frames.get(3).is_none());
        assert_eq!(frames.get(4), Some(vec![4]));
    }
}

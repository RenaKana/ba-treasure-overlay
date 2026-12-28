//! The model observes the board and 3 card crops only. Keep the source
//! coordinates for the original subpixel rounding and native-resolution fits.
use image::RgbaImage;
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, PartialEq)]
pub(super) struct Pixels(Arc<Vec<u8>>);

impl From<RgbaImage> for Pixels {
    fn from(image: RgbaImage) -> Self {
        Self(Arc::new(image.into_raw()))
    }
}

impl Pixels {
    pub(super) fn as_raw(&self) -> &[u8] {
        &self.0
    }
}

#[derive(PartialEq)]
pub(super) struct Input {
    pub(super) packet: Value,
    pub(super) pixels: Pixels,
    epoch: u64,
}

#[derive(Default)]
pub(crate) struct Confirmation(Option<(u64, Input, Value)>);

impl Confirmation {
    // Only the immediately following verification frame can consume the
    // result. A hash, a sparse match or a reused revision is not enough.
    pub(super) fn take_if_equal(&mut self, generation: u64, input: &Input) -> Option<Value> {
        let (previous_generation, prev, answer) = self.0.take()?;
        (previous_generation == generation && prev == *input).then_some(answer)
    }
    pub(super) fn remember(&mut self, generation: u64, input: Input, answer: &Value) {
        if answer["status"] == "confirmed" {
            self.0 = Some((generation, input, answer.clone()));
        }
    }
}

impl Input {
    pub(super) fn pack(
        frame: &RgbaImage,
        board: [f64; 4],
        content: [f64; 4],
        epoch: u64,
        mut packet: Value,
    ) -> Option<Self> {
        let (w, h) = (frame.width() as usize, frame.height() as usize);
        let [x, y, bw, bh] = board;
        let [u, mut v, cw, mut ch] = content;
        // Use the model reader's exact 4:3 test. The screenshot includes
        // window borders; neither the frame nor the cards are resized here.
        if (cw / ch - 4. / 3.).abs() < 0.001 {
            let height = cw * 9. / 16.;
            v += ch - height;
            ch = height;
        }
        let sx = cw / 1920.;
        let sy = ch / 1080.;
        let boxes = std::iter::once([x * w as f64, y * h as f64, bw * w as f64, bh * h as f64])
            .chain(
                [182., 389., 595.].map(|left| [u + left * sx, v + 880. * sy, 154. * sx, 124. * sy]),
            );
        let mut regions = Vec::with_capacity(4);
        let mut size = 0;
        for [x, y, dx, dy] in boxes {
            // Enclose the reader's rounded start AND end. It still slices
            // each individual tile and can retry a one-pixel inset.
            let left = x.floor() as usize;
            let top = y.floor() as usize;
            let right = ((x + dx).ceil() as usize).min(w);
            let bottom = ((y + dy).ceil() as usize).min(h);
            if left >= right || top >= bottom {
                return None;
            }
            size += (right - left) * (bottom - top) * 4;
            regions.push([left, top, right, bottom]);
        }
        let mut buffer = Vec::with_capacity(size);
        for &[left, top, right, bottom] in &regions {
            for row in top..bottom {
                buffer.extend_from_slice(
                    &frame.as_raw()[(row * w + left) * 4..(row * w + right) * 4],
                );
            }
        }
        packet["regions"] = serde_json::json!(regions);
        Some(Self {
            packet,
            pixels: Pixels(Arc::new(buffer)),
            epoch,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn confirmation_checks_every_pixel_and_header_and_is_one_use() {
        let board = [0.45, 0.28, 0.48, 0.5];
        let content = [0., 0., 1920., 1080.];
        let mut frame = RgbaImage::new(1920, 1080);
        let pack = |f: &RgbaImage, epoch, n| {
            Input::pack(f, board, content, epoch, json!({"header":{"remaining":n}})).unwrap()
        };
        let ok = json!({"status":"confirmed"});
        let mut memo = Confirmation::default();
        let original = pack(&frame, 1, 42);
        assert!(original.pixels.as_raw().len() < frame.len() / 3);
        let boxes = original.packet["regions"].clone();
        memo.remember(1, original, &ok);
        assert_eq!(memo.take_if_equal(1, &pack(&frame, 1, 42)), Some(ok.clone()));
        assert_eq!(memo.take_if_equal(1, &pack(&frame, 1, 42)), None);
        memo.remember(1, pack(&frame, 1, 42), &ok);
        assert!(memo.take_if_equal(2, &pack(&frame, 1, 42)).is_none());
        for area in boxes.as_array().unwrap() {
            memo.remember(1, pack(&frame, 1, 42), &ok);
            let px = frame.get_pixel_mut(
                area[2].as_u64().unwrap() as u32 - 1,
                area[3].as_u64().unwrap() as u32 - 1,
            );
            px.0[0] ^= 1;
            assert!(memo.take_if_equal(1, &pack(&frame, 1, 42)).is_none());
        }
        for key in [(1, 41), (2, 42)] {
            memo.remember(1, pack(&frame, 1, 42), &ok);
            assert!(memo.take_if_equal(1, &pack(&frame, key.0, key.1)).is_none());
        }
        memo.remember(1, pack(&frame, 1, 42), &json!({"status":"paused"}));
        assert!(memo.take_if_equal(1, &pack(&frame, 1, 42)).is_none());
    }
}

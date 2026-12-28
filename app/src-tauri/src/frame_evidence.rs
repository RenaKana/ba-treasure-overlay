//! Comparison of recognition inputs on the WGC mapping, before
//! depadding, cloning, OCR, matching, preview encoding or publication.
use crate::vision::{layout_region, LayoutAnchor};
use image::RgbaImage;
#[path = "watch.rs"]
mod watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameChange {
    /// Exact repeat or bounded rounding against a confirmed, non-sliding reference.
    Identical,
    /// One update to the control window; the observed plays are unchanged.
    Selection,
    /// A two-button confirmation obstructs the board. Withdraw the overlay.
    Notice,
    /// The confirmation has closed but its tile is still turning.
    Turning,
    /// Re-read the new frame, but do not blank a settled overlay in advance.
    Recheck,
    /// No matching baseline, or a possible change of play: hide immediately.
    Changed,
}

// Observed peak channel drift in the stationary translucent board, including
// the animated water underneath it. This is a presentation boundary only.
// Pending boards and every substantive change still take the recognition path.
const COMPOSITOR_DRIFT: u8 = 3;

#[derive(Clone, Copy)]
struct Region {
    left: usize,
    right: usize,
    top: usize,
    bottom: usize,
}

impl Region {
    fn new([x, y, w, h]: [f64; 4], [l, t, r, b]: [f64; 4], (width, height): (u32, u32)) -> Self {
        // Include both neighbors of bilinear samples along the outside edges.
        Self {
            left: ((x + l * w).floor() as usize).saturating_sub(1) * 4,
            right: ((x + r * w).ceil() as usize + 1).min(width as usize) * 4,
            top: ((y + t * h).floor() as usize).saturating_sub(1),
            bottom: ((y + b * h).ceil() as usize + 1).min(height as usize),
        }
    }

    fn rows<'a>(self, raw: &'a [u8], pitch: usize) -> impl Iterator<Item = &'a [u8]> {
        (self.top..self.bottom).map(move |y| &raw[y * pitch + self.left..y * pitch + self.right])
    }
}

#[derive(Default)]
pub struct FrameEvidence {
    dimensions: (u32, u32),
    revision: u64,
    regions: Vec<Region>,
    pixels: Vec<u8>,
    pub settled: bool,
    watch: watch::Watch,
}

impl FrameEvidence {
    // This object belongs to one native capture generation. All control
    // changes (correction, pause, calibration, selection, new round) bump
    // the session revision. A new WGC frame is still required to confirm.
    pub fn compare(
        &self,
        revision: u64,
        size: (u32, u32),
        raw: &[u8],
        pitch: usize,
    ) -> FrameChange {
        if self.revision != revision
            || self.dimensions != size
            || pitch < size.0 as usize * 4
            || raw.len() < pitch.saturating_mul(size.1 as usize)
        {
            return FrameChange::Changed;
        }
        let mut change = FrameChange::Identical;
        if let Some(notice) = self.watch.notice(raw, pitch, size) {
            if notice == FrameChange::Changed && self.tile_turning(raw, pitch) {
                return FrameChange::Turning;
            }
            return notice;
        }
        if self.regions.is_empty() {
            return FrameChange::Changed;
        }
        let mut bytes = self.watch.active(&self.pixels);
        for region in &self.regions {
            for row in region.rows(raw, pitch) {
                let Some((prior, rest)) = bytes.split_at_checked(row.len()) else {
                    return FrameChange::Changed;
                };
                if prior != row && !self.watch.stationary(prior, row) {
                    // A single high-contrast pixel anywhere (including a
                    // later region) overrides an earlier subtle difference.
                    if (!self.settled && !self.watch.moving)
                        || prior
                            .iter()
                            .zip(row)
                            .any(|(&a, &b)| a.abs_diff(b) > COMPOSITOR_DRIFT)
                    {
                        return FrameChange::Changed;
                    }
                    change = FrameChange::Recheck;
                }
                bytes = rest;
            }
        }
        if bytes.is_empty() {
            change
        } else {
            FrameChange::Changed
        }
    }

    #[cfg(test)]
    pub fn remember(&mut self, revision:u64, image:&RgbaImage, content:Option<[f64;4]>,
                    board:Option<[f64;4]>, settled:bool) {
        self.remember_layout(revision,image,content,content,board,settled)
    }

    pub fn remember_layout(
        &mut self,
        revision: u64,
        image: &RgbaImage,
        content: Option<[f64; 4]>,
        cards: Option<[f64; 4]>,
        board: Option<[f64; 4]>,
        settled: bool,
    ) {
        self.watch = watch::Watch::new(content);
        self.revision = revision;
        self.dimensions = image.dimensions();
        self.settled = settled;
        let was_full_frame = self.regions.len() == 1;
        self.regions.clear();
        let (width, height) = self.dimensions;
        if let (Some(content), Some([bx, by, bw, bh])) = (content, board) {
            // Keep the actual measured anchors, not the broad search area:
            // the character and clouds animate behind the panel. A valid
            // grid remains a witness at the same coordinates while *all*
            // tile pixels and the separator flanks are byte-identical.
            let center = layout_region(content, LayoutAnchor::Center);
            let bottom = layout_region(cards.unwrap_or(content), LayoutAnchor::Bottom);
            self.regions.push(Region::new(
                center,
                [0.647, 0.177, 0.810, 0.260],
                self.dimensions,
            ));
            // A tenth of a cell covers the registration offsets (3/104)
            // and the two-sided separator test (1/32) on both axes.
            let halo = bw / 90.;
            // The currency divider above the first two columns is an
            // independent paper-color witness on printed boards.
            self.regions.push(Region::new(
                [0., 0., width as f64, height as f64],
                [bx, by - bh / 10., bx + 2. * bw / 9., by],
                self.dimensions,
            ));
            let actual = Region::new(
                [0., 0., width as f64, height as f64],
                [bx - halo, by - bh / 50., bx + bw + halo, by + bh + bh / 50.],
                self.dimensions,
            );
            self.regions.push(actual);
            // The plate crops include a little background. Observe the
            // whole face (art, shape and count) up to the same measured
            // sides used by registration, not animated gaps outside them.
            let [u, _, cw, _] = bottom;
            for [left, right] in crate::registration::CARD_SIDES {
                let mut card = Region::new(bottom, [left/1920., 0.810, right/1920., 0.970], self.dimensions);
                // Exclude the blended outer bevel, including its left edge.
                let edge = |x: f64| u + x * cw / 1920.;
                card.right = card.right.min(edge(right).floor() as usize * 4);
                card.left = card.right.min((edge(left).round() as usize + 1) * 4);
                self.regions.push(card);
            }
        } else {
            // Without validated coordinates *any* changed pixel must retry
            // localization, including a moving border or disappearing dialog.
            self.regions.push(Region {
                left: 0,
                right: width as usize * 4,
                top: 0,
                bottom: height as usize,
            });
        }
        let len = self
            .regions
            .iter()
            .map(|r| (r.right - r.left) * (r.bottom - r.top))
            .sum();
        self.pixels.clear();
        // Don't retain a full-size 4K buffer for the rest of the session
        // after returning from a modal to the three small input regions.
        if was_full_frame && self.regions.len() > 1 {
            self.pixels.shrink_to(len);
        }
        self.pixels.reserve_exact(len);
        for region in &self.regions {
            for row in region.rows(image.as_raw(), width as usize * 4) {
                self.pixels.extend_from_slice(row);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_padding_and_outside_animation_do_not_obscure_a_one_pixel_change() {
        let frame = RgbaImage::new(1284, 1007);
        let pitch = 5376;
        let mut raw = vec![0; pitch * 1007];
        let mut prev = FrameEvidence::default();
        prev.remember(
            7,
            &frame,
            Some([2., 45., 1280., 960.]),
            Some([0.47, 0.35, 0.49, 0.35]),
            true,
        );
        let same =
            |raw: &[u8]| prev.compare(7, frame.dimensions(), raw, pitch) == FrameChange::Identical;
        raw[pitch - 1] = 255;
        raw[100 * pitch + 40] = 120;
        raw[320 * pitch + 540 * 4] = 187; // animated decoration, not a field
        assert!(same(&raw));
        assert_eq!(
            prev.compare(8, frame.dimensions(), &raw, pitch),
            FrameChange::Changed
        );
        assert_eq!(
            prev.compare(7, (1284, 767), &raw, pitch),
            FrameChange::Changed
        );
        assert!(!same(&raw[..1000]));
        for (x, y) in [
            (920, 310),
            (948, 338),
            (612, 359),
            (1229, 698),
            (213, 900),
            (225, 971),
            (491, 974),
        ] {
            let index = y * pitch + x * 4;
            raw[index] = 1;
            assert!(!same(&raw), "{x},{y}");
            raw[index] = 0;
        }
        prev.remember(8, &frame, None, None, true);
        assert_ne!(
            prev.compare(8, frame.dimensions(), &raw, pitch),
            FrameChange::Identical
        );
    }

    #[test]
    fn moving_a_count_outside_the_board_canvas_invalidates_the_solution() {
        let mut image = RgbaImage::new(3440, 1440);
        let mut proof = FrameEvidence::default();
        proof.remember_layout(
            1, &image, Some([880., 0., 2560., 1440.]), Some([0., 0., 2560., 1440.]),
            Some([0.61, 0.26, 0.36, 0.48]), true,
        );
        let status = |i: &RgbaImage| proof.compare(1, i.dimensions(), i.as_raw(), 3440 * 4);
        assert_eq!(status(&image), FrameChange::Identical);
        image.get_pixel_mut(420, 1360).0[0] = 200;
        assert_eq!(status(&image), FrameChange::Changed);
    }

    #[test]
    fn slight_drift_needs_recognition_but_one_changed_tile_or_count_must_hide() {
        let frame = RgbaImage::new(1280, 720);
        let mut prev = FrameEvidence::default();
        let mut raw = frame.as_raw().clone();
        let pitch = 1280 * 4;
        let header = 140 * pitch + 950 * 4;
        let divider = 175 * pitch + 692 * 4;
        let tile = 200 * pitch + 613 * 4;
        let plate = 677 * pitch + 490 * 4;
        prev.remember(
            3,
            &frame,
            Some([0., 0., 1280., 720.]),
            Some([0.475, 0.268, 0.485, 0.48]),
            true,
        );
        raw[header] = 1;
        raw[tile] = 3;
        raw[plate] = 1;
        assert_eq!(
            prev.compare(3, frame.dimensions(), &raw, pitch),
            FrameChange::Recheck
        );
        for index in [plate, tile, header, divider] {
            let old = raw[index];
            raw[index] = COMPOSITOR_DRIFT + 1;
            assert_eq!(
                prev.compare(3, frame.dimensions(), &raw, pitch),
                FrameChange::Changed
            );
            raw[index] = old;
        }
        prev.settled = false;
        assert_eq!(
            prev.compare(3, frame.dimensions(), &raw, pitch),
            FrameChange::Changed
        );
    }
}

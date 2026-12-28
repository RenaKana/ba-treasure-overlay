//! Automatic capture only. These caches belong to one capture generation and
//! are discarded on any revision, geometry, activity or confirmation change.
use super::{FrameChange, FrameEvidence, Region};
use crate::performance_state::REPEATED_PREVIEW_INTERVAL_MS;
use crate::vision::{self, layout_region, LayoutAnchor};
use crate::{CaptureState, Session};
use image::RgbaImage;
use std::time::{Duration, Instant};

// Largest per-channel deviation in a stationary translucent board in the
// ocean event. Compare to the last verified raster, never to a rolling frame.
const ROUNDING: u8 = 1;

#[derive(Default)]
pub(super) struct Watch {
    center: Option<[f64; 4]>,
    panel: bool,
    returning: bool,
    suspended: Option<Box<Suspended>>,
    turn_started: Option<Instant>,
    pub(super) moving: bool,
    play: Option<Play>,
}

// A two-frame cancellation can restore the verified board (but never a
// solver response). Losing the revision or observing motion drops the proof.
struct Suspended {
    snapshot: CaptureState,
    pending: String,
    published: String,
}

// Header and currency divider precede the grid, followed by the three cards.
const GRID_REGION: usize = 2;

struct Play {
    grid: [f64; 4],
    covered: u64,
    // Only present while the player's ticks differ from the verified board.
    // Never use this display cache to validate a newly revealed tile.
    marked: Vec<u8>,
}

impl Watch {
    pub(super) fn new(content: Option<[f64; 4]>) -> Self {
        Self {
            center: content.map(|c| layout_region(c, LayoutAnchor::Center)),
            ..Self::default()
        }
    }

    pub(super) fn active<'a>(&'a self, verified: &'a [u8]) -> &'a [u8] {
        self.play
            .as_ref()
            .map(|p| p.marked.as_slice())
            .filter(|m| !m.is_empty())
            .unwrap_or(verified)
    }

    pub(super) fn stationary(&self, old: &[u8], new: &[u8]) -> bool {
        self.play.is_some() && rounding_only(old, new)
    }

    pub(super) fn notice(&self, raw: &[u8], pitch: usize, size: (u32, u32)) -> Option<FrameChange> {
        let center = self.center?;
        if confirmation_panel(center, raw, pitch, size) {
            Some(if self.panel && !self.returning {
                FrameChange::Identical
            } else {
                FrameChange::Notice
            })
        } else {
            self.panel.then_some(FrameChange::Changed)
        }
    }
}

fn rounding_only(old: &[u8], new: &[u8]) -> bool {
    old == new || old.iter().zip(new).all(|(a, b)| a.abs_diff(*b) <= ROUNDING)
}

// The centered two-button confirmation covers the grid and invalidates its
// locator. Witness the pale panel, the darkened surface outside BOTH edges,
// and the opposed cancel/confirm fills, not a word, language or item color.
// Recheck on every capture. The first non-match leaves the modal state.
fn confirmation_panel([x, y, w, h]: [f64; 4], raw: &[u8], pitch: usize, size: (u32, u32)) -> bool {
    // The dialog shares the game's 1920 x 1080 center canvas even in 4:3.
    let pixel = |u: f64, v: f64| {
        let a = (x + u * w / 1920.).round() as usize;
        let b = (y + v * h / 1080.).round() as usize;
        if a >= size.0 as usize || b >= size.1 as usize {
            return [0u8; 3];
        }
        let i = b * pitch + a * 4;
        [raw[i], raw[i + 1], raw[i + 2]]
    };
    let paper =
        |[r, g, b]: [u8; 3]| r.min(g).min(b) > 210 && r.max(g).max(b) - r.min(g).min(b) < 32;
    let cancel = |[r, g, b]: [u8; 3]| r > 185 && g > 195 && b > 205 && b > r && b - r < 58;
    let dim = |p: [u8; 3]| p.into_iter().all(|v| v < 170);
    let cyan = |[r, g, b]: [u8; 3]| b > 215 && g > 165 && r < 165 && g.saturating_sub(r) > 55;
    [395., 600.].into_iter().all(|v| {
        paper(pixel(580., v))
            && paper(pixel(1340., v))
            && dim(pixel(515., v))
            && dim(pixel(1405., v))
    }) && [738., 787.].into_iter().all(|v| {
        cancel(pixel(660., v))
            && cancel(pixel(865., v))
            && cyan(pixel(1040., v))
            && cyan(pixel(1270., v))
    })
}

impl FrameEvidence {
    pub(crate) fn arm(&mut self, board: [f64; 4], cells: &[String]) {
        if !self.settled || cells.len() != 45 || self.regions.is_empty() {
            return;
        }
        let covered = cells
            .iter()
            .enumerate()
            .filter(|(_, s)| s.as_str() == "unknown")
            .fold(0u64, |m, (i, _)| m | (1 << i));
        self.watch.play = Some(Play {
            grid: board,
            covered,
            marked: Vec::new(),
        });
    }

    pub(crate) fn cold_notice(&mut self, img: &RgbaImage) -> bool {
        if self.watch.center.is_some() {
            return false;
        }
        let pitch = img.width() as usize * 4;
        let Some(center) = vision::modal_canvases(img)
            .find(|c| confirmation_panel(*c, img.as_raw(), pitch, img.dimensions()))
        else {
            return false;
        };
        self.dimensions = img.dimensions();
        self.watch.center = Some(center);
        true
    }

    pub(crate) fn hold_notice(&mut self, revision: u64) {
        self.revision = revision;
        self.settled = true;
        self.watch.panel = true;
        self.watch.returning = false;
        self.watch.moving = false;
    }

    pub(crate) fn suspend(&mut self, s: &Session) {
        if self.watch.play.is_some() && self.settled {
            if let Some(snap) = s.latest.as_ref().filter(|snap| snap.status == "ready") {
                self.watch.suspended = Some(Box::new(Suspended {
                    snapshot: snap.clone(),
                    pending: s.pending.clone(),
                    published: s.published.clone(),
                }));
            }
        }
    }

    pub(crate) fn still_obscured(&mut self) -> bool {
        self.watch.returning = false;
        self.watch.panel
    }

    pub(crate) fn matches_suspended(&self, revision: u64, img: &RgbaImage) -> bool {
        if !self.watch.panel
            || revision != self.revision
            || self.watch.suspended.is_none()
            || img.dimensions() != self.dimensions
        {
            return false;
        }
        let mut bytes = self.watch.active(&self.pixels);
        for region in &self.regions {
            for row in region.rows(img.as_raw(), img.width() as usize * 4) {
                let Some((prior, rest)) = bytes.split_at_checked(row.len()) else {
                    return false;
                };
                if !rounding_only(prior, row) {
                    return false;
                }
                bytes = rest;
            }
        }
        bytes.is_empty()
    }

    pub(crate) fn resume(&mut self, s: &mut Session) -> Option<CaptureState> {
        if !std::mem::replace(&mut self.watch.returning, true) {
            return None;
        }
        let saved = self.watch.suspended.take()?;
        self.watch.panel = false;
        self.watch.returning = false;
        s.pending = saved.pending;
        s.pending_frames = 2;
        s.published = saved.published;
        s.revision += 1;
        self.revision = s.revision;
        let mut snap = saved.snapshot;
        snap.revision = s.revision;
        s.latest = Some(snap.clone());
        Some(snap)
    }

    // While a modal is up there is no live solver result. When it disappears,
    // a cancel restores the old grid, a completed flip changes the counter
    // and an activity switch changes the tray. Only a *moving* grid with the
    // same HUD and cards may wait. Its samples never count as confirmation.
    pub(super) fn tile_turning(&self, raw: &[u8], pitch: usize) -> bool {
        if self.regions.len() <= GRID_REGION {
            return false;
        }
        if self.watch.turn_started.is_some_and(|start| {
            start.elapsed() >= Duration::from_millis(REPEATED_PREVIEW_INTERVAL_MS)
        }) {
            return false; // Never defer a fresh read past one preview interval.
        }
        let mut rest = self.watch.active(&self.pixels);
        let mut moved = false;
        for (index, area) in self.regions.iter().enumerate() {
            for row in area.rows(raw, pitch) {
                let Some((prior, tail)) = rest.split_at_checked(row.len()) else {
                    return false;
                };
                rest = tail;
                if rounding_only(prior, row) {
                    continue;
                }
                if index != GRID_REGION {
                    return false;
                }
                moved = true;
            }
        }
        moved
    }

    pub(crate) fn note_motion(&mut self, img: &RgbaImage) {
        self.watch.turn_started.get_or_insert_with(Instant::now);
        self.watch.play = None;
        self.watch.suspended = None;
        self.watch.returning = false;
        let pitch = img.width() as usize * 4;
        let mut rest = self.pixels.as_mut_slice();
        // Keep the pre-dialog HUD and tray pinned. Only change the motion
        // reference, and relinquish it on the first stable observation.
        for (index, area) in self.regions.iter().enumerate() {
            for row in area.rows(img.as_raw(), pitch) {
                let (prior, tail) = rest.split_at_mut(row.len());
                if index == GRID_REGION {
                    prior.copy_from_slice(row);
                }
                rest = tail;
            }
        }
    }

    pub(crate) fn wait_for_motion(&mut self) {
        self.settled = false;
        self.watch.moving = true;
    }

    // A green pixel is never sufficient. Require the tick and all four
    // borders on a *previously covered* cell. Every unmasked pixel in all
    // regions must still agree, including the tray, HUD and grid margins.
    pub(crate) fn selection_only(&mut self, revision: u64, img: &RgbaImage) -> bool {
        if self.watch.panel
            || !self.settled
            || revision != self.revision
            || img.dimensions() != self.dimensions
        {
            return false;
        }
        let Some(play) = self.watch.play.as_mut() else {
            return false;
        };
        let marks = vision::selected_tiles(img, play.grid, play.covered);
        if marks == 0 && play.marked.is_empty() {
            return false;
        }
        let (width, height) = self.dimensions;
        let pitch = width as usize * 4;
        let [x, y, w, h] = play.grid;
        let grid = [
            x * width as f64,
            y * height as f64,
            w * width as f64,
            h * height as f64,
        ];
        // The frame stroke scales with a tile, not with WGC pixels. Its
        // outer blend occupies up to three design pixels per 104px tile
        // (two captured pixels at 720p, up to five at 2160p). Region::new
        // already includes the outermost bilinear tap. Use the measured
        // grid scale; do not enlarge the mask for neighbouring tiles.
        let extra = |side: f64| ((side * 3. / 104.).ceil() as usize).saturating_sub(1);
        let x_pad = extra(grid[2] / 9.) * 4;
        let y_pad = extra(grid[3] / 5.);
        let mut ticks: Vec<_> = (0..45)
            .filter(|i| marks & (1 << i) != 0)
            .map(|i| {
                let col = (i % 9) as f64;
                let row = (i / 9) as f64;
                let mut r = Region::new(
                    grid,
                    [col / 9., row / 5., (col + 1.) / 9., (row + 1.) / 5.],
                    self.dimensions,
                );
                r.left = r.left.saturating_sub(x_pad);
                r.top = r.top.saturating_sub(y_pad);
                r.right = (r.right + x_pad).min(pitch);
                r.bottom = (r.bottom + y_pad).min(height as usize);
                r
            })
            .collect();
        // The interpolation fringes of adjacent rows overlap. On those
        // scanlines cell index order is not horizontal order.
        ticks.sort_unstable_by_key(|t| t.left);
        let mut rest = self.pixels.as_slice();
        for &area in &self.regions {
            for (j, row) in area.rows(img.as_raw(), pitch).enumerate() {
                let Some((base, tail)) = rest.split_at_checked(row.len()) else {
                    return false;
                };
                rest = tail;
                if base == row {
                    continue;
                }
                let y = j + area.top;
                let mut at = 0;
                for t in &ticks {
                    if t.top > y || y >= t.bottom || t.right <= area.left || t.left >= area.right {
                        continue;
                    }
                    let to = t.left.saturating_sub(area.left);
                    if at < to && !rounding_only(&base[at..to], &row[at..to]) {
                        return false;
                    }
                    at = at.max(t.right.min(area.right) - area.left);
                }
                if !rounding_only(&base[at..], &row[at..]) {
                    return false;
                }
            }
        }
        if !rest.is_empty() {
            return false;
        }
        play.marked.clear();
        if marks != 0 {
            play.marked.reserve(self.pixels.len());
            for &area in &self.regions {
                for row in area.rows(img.as_raw(), pitch) {
                    play.marked.extend_from_slice(row);
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    const CANVAS: [f64; 4] = [0., 0., 1920., 1080.];
    const GRID: [f64; 4] = [912. / 1920., 288. / 1080., 936. / 1920., 520. / 1080.];

    fn stable() -> (RgbaImage, FrameEvidence) {
        let mut e = FrameEvidence::default();
        let image = RgbaImage::from_pixel(1920, 1080, Rgba([90, 110, 170, 255]));
        e.remember(3, &image, Some(CANVAS), Some(GRID), true);
        let mut labels = vec!["unknown".to_string(); 45];
        labels[1] = "empty".into();
        e.arm(GRID, &labels);
        (image, e)
    }

    fn check(e: &FrameEvidence, image: &RgbaImage) -> FrameChange {
        e.compare(3, image.dimensions(), image.as_raw(), 1920 * 4)
    }

    fn mark(image: &mut RgbaImage, index: u32) {
        let tick = image::load_from_memory(include_bytes!(
            "../tests/fixtures/vision-selected-cover.png"
        ))
        .unwrap()
        .to_rgba8();
        image::imageops::replace(
            image,
            &tick,
            912 + (index % 9) as i64 * 104,
            288 + (index / 9) as i64 * 104,
        );
    }

    #[test]
    fn rounding_does_not_accumulate_or_confirm_a_pending_board() {
        let (mut a, mut e) = stable();
        a.get_pixel_mut(1112, 500).0[0] += 1;
        assert_eq!(check(&e, &a), FrameChange::Identical);
        assert_eq!(
            e.compare(4, a.dimensions(), a.as_raw(), 1920 * 4),
            FrameChange::Changed
        );
        a.get_pixel_mut(1112, 500).0[0] += 1;
        assert_eq!(check(&e, &a), FrameChange::Recheck);
        e.remember(3, &a, Some(CANVAS), Some(GRID), false);
        e.arm(GRID, &vec!["unknown".to_string(); 45]);
        a.get_pixel_mut(1112, 500).0[0] += 1;
        assert_eq!(check(&e, &a), FrameChange::Changed);
        e.wait_for_motion();
        assert!(!e.settled);
        assert_eq!(check(&e, &a), FrameChange::Recheck);
        e.remember(3, &a, Some(CANVAS), Some(GRID), false);
        e.wait_for_motion();
        assert_eq!(check(&e, &a), FrameChange::Identical);
        assert!(!e.settled, "the second observation still needs recognition");
    }

    #[test]
    fn animated_gutters_do_not_hide_changes_in_any_art_badge_or_count() {
        let (a, e) = stable();
        let mut next = a.clone();
        for x in [160, 361, 568, 772] {
            next.get_pixel_mut(x, 930).0[2] = 0;
        }
        assert_eq!(check(&e, &next), FrameChange::Identical);
        for x in [180, 240, 340, 385, 418, 554, 594, 641, 752] {
            let mut changed = next.clone();
            let y = if [240, 418, 641].contains(&x) {
                935
            } else {
                1021
            };
            changed.get_pixel_mut(x, y).0[2] = 0;
            assert_eq!(check(&e, &changed), FrameChange::Changed, "{x} {y}");
        }
    }

    #[test]
    fn ticks_do_not_hide_a_reveal_a_new_tray_or_a_round_change() {
        let (a, mut e) = stable();
        let mut selected = a.clone();
        mark(&mut selected, 0);
        mark(&mut selected, 2);
        mark(&mut selected, 17);
        mark(&mut selected, 19);
        assert_eq!(check(&e, &selected), FrameChange::Changed);
        assert!(!e.selection_only(4, &selected));
        assert!(e.selection_only(3, &selected));
        assert_eq!(check(&e, &selected), FrameChange::Identical);
        for (x, y) in [(1080, 341), (1330, 230), (276, 988), (1660, 619)] {
            let mut mixed = selected.clone();
            mixed.get_pixel_mut(x, y).0[1] += 40;
            assert_eq!(check(&e, &mixed), FrameChange::Changed, "{x} {y}");
            assert!(!e.selection_only(3, &mixed), "{x} {y}");
        }
        assert_eq!(check(&e, &a), FrameChange::Changed);
        assert!(e.selection_only(3, &a));
        assert_eq!(check(&e, &a), FrameChange::Identical);
        // Only a marked tile previously confirmed to be covered qualifies.
        let mut exposed = a.clone();
        mark(&mut exposed, 1);
        assert!(!e.selection_only(3, &exposed));
        let mut plain = a;
        for y in 288..392 {
            for x in 912..1016 {
                plain.put_pixel(x, y, Rgba([110, 248, 40, 255]));
            }
        }
        assert!(!e.selection_only(3, &plain));
    }

    #[test]
    fn scaled_mark_fringe_keeps_the_next_cover_and_header_observable() {
        let mut e = FrameEvidence::default();
        let mut image = RgbaImage::from_pixel(3840, 2160, Rgba([90, 110, 170, 255]));
        e.remember(3, &image, Some([0., 0., 3840., 2160.]), Some(GRID), true);
        e.arm(GRID, &vec!["unknown".to_string(); 45]);
        let tile = image::load_from_memory(include_bytes!(
            "../tests/fixtures/vision-selected-cover.png"
        ))
        .unwrap()
        .to_rgba8();
        let tile = image::imageops::resize(&tile, 208, 208, image::imageops::FilterType::Triangle);
        image::imageops::replace(&mut image, &tile, 1824, 576);
        // This fringe was visible on native 2160p WGC captures.
        image.get_pixel_mut(2032 + 4, 666).0[1] += 30;
        assert!(e.selection_only(3, &image));
        image.get_pixel_mut(2032 + 7, 666).0[1] += 30;
        assert!(!e.selection_only(3, &image));
        image.get_pixel_mut(2032 + 7, 666).0[1] -= 30;
        image.get_pixel_mut(2660, 460).0[1] += 30;
        assert!(!e.selection_only(3, &image));
    }

    #[test]
    fn panel_requires_all_witnesses_and_cannot_hold_the_next_frame() {
        let (a, mut e) = stable();
        let mut notice = a.clone();
        for y in [395, 600] {
            for x in [580, 1340] {
                notice.put_pixel(x, y, Rgba([240, 240, 239, 255]));
            }
            for x in [515, 1405] {
                notice.put_pixel(x, y, Rgba([55, 78, 95, 255]));
            }
        }
        for y in [738, 787] {
            for x in [660, 865] {
                notice.put_pixel(x, y, Rgba([217, 237, 242, 255]));
            }
            for x in [1040, 1270] {
                notice.put_pixel(x, y, Rgba([119, 222, 255, 255]));
            }
        }
        assert_eq!(check(&e, &notice), FrameChange::Notice);
        let mut cold = FrameEvidence::default();
        assert!(cold.cold_notice(&notice));
        cold.hold_notice(3);
        assert_eq!(check(&cold, &notice), FrameChange::Identical);
        assert_eq!(check(&cold, &a), FrameChange::Changed);
        e.hold_notice(4);
        let held = |im: &RgbaImage| e.compare(4, im.dimensions(), im.as_raw(), 1920 * 4);
        notice.get_pixel_mut(495, 321).0[1] += 40;
        assert_eq!(held(&notice), FrameChange::Identical);
        assert_eq!(check(&e, &notice), FrameChange::Changed);
        assert_eq!(held(&a), FrameChange::Changed);
        notice.put_pixel(1040, 787, Rgba([240, 240, 239, 255]));
        assert_ne!(held(&notice), FrameChange::Identical);
    }

    #[test]
    fn motion_stops_waiting_on_stable_tiles_new_counter_new_card_or_timeout() {
        let (a, mut e) = stable();
        e.hold_notice(4);
        let mut b = a.clone();
        b.put_pixel(1010, 335, Rgba([255, 0, 30, 255]));
        let current = |e: &FrameEvidence, img: &RgbaImage| {
            e.compare(4, img.dimensions(), img.as_raw(), 1920 * 4)
        };
        assert_eq!(current(&e, &b), FrameChange::Turning);
        e.note_motion(&b);
        assert_eq!(current(&e, &b), FrameChange::Changed);
        for (x, y) in [(1400, 240), (200, 980)] {
            let mut c = a.clone();
            c.get_pixel_mut(x, y).0[1] += 55;
            assert_eq!(current(&e, &c), FrameChange::Changed);
        }
        assert_eq!(current(&e, &a), FrameChange::Turning);
        e.watch.turn_started =
            Some(Instant::now() - Duration::from_millis(REPEATED_PREVIEW_INTERVAL_MS));
        assert_eq!(current(&e, &a), FrameChange::Changed);
    }
}

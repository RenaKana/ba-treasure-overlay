//! Register a one-pixel raster shift before any crop, OCR or inference.
//! A reference contains only sparse edge colours. All pixels (including a
//! moving digit, missing badge or newly exposed tile) come from THIS frame.
use crate::vision::{layout_region, LayoutAnchor};
use crate::CaptureState;
use image::RgbaImage;

type Offset = (i32, i32);
const STILL: Offset = (0, 0);
// Same measured compositing noise as FrameEvidence. This is only a vote for
// geometry. Only a complete, stable play may apply the separate rounding gate.
const NOISE: u8 = 3;
// Left and right sides of each card in the bottom-anchored design canvas.
pub(crate) const CARD_SIDES: [[f64; 2]; 3] = [[161., 357.], [367., 564.], [574., 770.]];

// A displaced badge does not imply displaced artwork. On the first
// observation, ask the vertical card sides or horizontal artwork divider
// to independently corroborate the offset of the three badge grids.
pub fn align_art(img: &mut RgbaImage, content: [f64; 4]) {
    let (dx, dy) = crate::vision::card_offset(img, content);
    if (dx, dy) == STILL {
        return;
    }
    let [u, v, w, h] = layout_region(content, LayoutAnchor::Bottom);
    let sx = w / 1920.;
    let sy = h / 1080.;
    let Some(art) = Area::inside(
        img,
        [u + 150. * sx, v + 870. * sy, u + 780. * sx, v + 1006. * sy],
    ) else {
        return;
    };
    let agrees = |vertical: bool, anchor: f64, start: f64, extent: f64, displacement: i32| {
        let mut scores = [0u32; 3];
        for (i, score) in scores.iter_mut().enumerate() {
            let at = (anchor.round() as i32 + i as i32 - 1) as u32;
            for j in 0..32 {
                let along = (start + extent * (j as f64 + 0.5) / 32.) as u32;
                let (a, b) = if vertical {
                    (img.get_pixel(at - 1, along), img.get_pixel(at, along))
                } else {
                    (img.get_pixel(along, at - 1), img.get_pixel(along, at))
                };
                *score += (0..3).map(|k| a[k].abs_diff(b[k]) as u32).sum::<u32>();
            }
        }
        let peak = scores[(displacement + 1) as usize];
        peak > 32 * 3 * 4 * NOISE as u32
            && peak > scores[1]
            && peak > scores[(1 - displacement) as usize]
    };
    let right = dx != 0
        && CARD_SIDES.iter().flatten()
            .filter(|&&x| agrees(true, u + x * sx, v + 885. * sy, 115. * sy, dx))
            .count()
            >= 4;
    let down = dy != 0
        && [182., 389., 595.]
            .iter()
            .filter(|&&x| agrees(false, v + 1003. * sy, u + x * sx, 154. * sx, dy))
            .count()
            >= 2;
    art.align(img, (if right { dx } else { 0 }, if down { dy } else { 0 }));
}

#[derive(Clone, Copy)]
struct Area {
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
}
impl Area {
    fn inside(img: &RgbaImage, [l, t, r, b]: [f64; 4]) -> Option<Self> {
        let area = Self {
            left: l.floor() as usize,
            top: t.floor() as usize,
            right: r.ceil() as usize,
            bottom: b.ceil() as usize,
        };
        // Need a neighbour in every direction. Never wrap to another row.
        (area.left >= 1
            && area.top >= 1
            && area.right < img.width() as usize
            && area.bottom < img.height() as usize
            && area.right > area.left
            && area.bottom > area.top)
            .then_some(area)
    }

    fn align(self, img: &mut RgbaImage, (dx, dy): Offset) {
        if (dx, dy) == STILL {
            return;
        }
        let stride = img.width() as usize * 4;
        let bytes: &mut [u8] = img.as_mut();
        for i in 0..self.bottom - self.top {
            // memmove within a row and process rows opposite the copy direction.
            let y = if dy < 0 {
                self.bottom - 1 - i
            } else {
                self.top + i
            };
            let dst = y * stride + self.left * 4;
            let src = (y as i32 + dy) as usize * stride + (self.left as i32 + dx) as usize * 4;
            bytes.copy_within(src..src + (self.right - self.left) * 4, dst);
        }
    }
}

// Independent sectors stop a moving highlight or a single changing item
// from dragging an entire crop around. Require distributed, unique support.
struct Witness {
    at: usize,
    rgb: [u8; 3],
}
struct Band {
    area: Area,
    sectors: [Vec<Witness>; 3],
}
impl Band {
    fn sample(img: &RgbaImage, area: Area) -> Self {
        let w = area.right - area.left;
        let h = area.bottom - area.top;
        let stride = img.width() as usize * 4;
        let bytes = img.as_raw();
        let mut sectors = std::array::from_fn(|_| Vec::new());
        // Fixed sampling budget independent of 720p/4K; retain edges rather
        // than the flat interiors that would vote for every translation.
        for y in (area.top..area.bottom).step_by((h / 40).max(1)) {
            for x in (area.left..area.right).step_by((w / 96).max(1)) {
                let at = y * stride + x * 4;
                if [at - 4, at + 4, at - stride, at + stride]
                    .iter()
                    .any(|&other| {
                        (0..3).any(|c| bytes[at + c].abs_diff(bytes[other + c]) > 4 * NOISE)
                    })
                {
                    sectors[(x - area.left) * 3 / w].push(Witness {
                        at,
                        rgb: [bytes[at], bytes[at + 1], bytes[at + 2]],
                    });
                }
            }
        }
        Self { area, sectors }
    }

    fn motion(&self, img: &RgbaImage) -> Offset {
        let bytes = img.as_raw();
        let stride = img.width() as isize * 4;
        let mut vote = None;
        let mut support = 0;
        for sector in &self.sectors {
            // Never infer a translation from a lone edge or a tie.
            if sector.len() < 12 {
                continue;
            }
            let mut best = (0, STILL);
            let mut second = 0;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let delta = dy as isize * stride + dx as isize * 4;
                    let hits = sector
                        .iter()
                        .filter(|p| {
                            let i = p.at.wrapping_add_signed(delta);
                            (0..3).all(|c| p.rgb[c].abs_diff(bytes[i + c]) <= NOISE)
                        })
                        .count();
                    if hits > best.0 {
                        second = best.0;
                        best = (hits, (dx, dy));
                    } else {
                        second = second.max(hits);
                    }
                }
            }
            // At least 3/4 match on this side and 1/8 distinguish the
            // winner from the runner-up. A contradictory side vetoes it.
            if 4 * best.0 < 3 * sector.len() || 8 * (best.0 - second) < sector.len() {
                continue;
            }
            if best.1 == STILL || vote.is_some_and(|offset| offset != best.1) {
                return STILL;
            }
            support += 1;
            vote = Some(best.1);
        }
        if support >= 2 {
            vote.unwrap()
        } else {
            STILL
        }
    }
}

struct Reference {
    size: (u32, u32),
    epoch: u64,
    board: Band,
    art: Band,
    badges: Band,
    header: Band,
}
#[derive(Default)]
pub(crate) struct Tracker(Option<Reference>);

impl Tracker {
    pub fn remember(&mut self, img: &RgbaImage, snap: &CaptureState, cards: [f64;4]) {
        // A first complete reading may anchor the *coordinates* of its
        // second observation. It cannot supply that observation's labels.
        if !snap.confirmed
            || !matches!(snap.status.as_str(), "ready" | "searching")
            || snap.review.is_some()
            || snap.remaining.is_none()
        {
            return;
        }
        self.0 = Self::reference(img, snap, cards);
    }

    fn reference(img: &RgbaImage, snap: &CaptureState, cards: [f64;4]) -> Option<Reference> {
        let [x, y, w, h] = snap.board?.array();
        let (fw, fh) = (img.width() as f64, img.height() as f64);
        let content = snap.content_rect_px?;
        let [u, v, cw, ch] = layout_region(cards, LayoutAnchor::Bottom);
        let [cx, cy, mw, mh] = layout_region(content, LayoutAnchor::Center);
        let bottom = |a: f64, b: f64| {
            Area::inside(
                img,
                [
                    u + 150. * cw / 1920.,
                    (v + a * ch / 1080.).round(),
                    u + 780. * cw / 1920.,
                    (v + b * ch / 1080.).round(),
                ],
            )
        };
        // Include the bilinear halo around the grid, not the HUD above it.
        let pad = w * fw / 90.;
        Some(Reference {
            size: img.dimensions(),
            epoch: snap.round_epoch,
            board: Band::sample(
                img,
                Area::inside(
                    img,
                    [
                        x * fw - pad,
                        y * fh - pad,
                        (x + w) * fw + pad,
                        (y + h) * fh + pad,
                    ],
                )?,
            ),
            art: Band::sample(img, bottom(866., 1006.)?),
            badges: Band::sample(img, bottom(1006., 1052.)?),
            header: Band::sample(
                img,
                Area::inside(
                    img,
                    [
                        cx + mw * 0.647,
                        cy + mh * 0.177,
                        cx + mw * 0.81,
                        cy + mh * 0.26,
                    ],
                )?,
            ),
        })
    }

    pub fn align(&mut self, img: &mut RgbaImage, epoch: u64) -> bool {
        let Some(r) = &self.0 else { return false };
        if r.size != img.dimensions() || epoch != r.epoch {
            self.0 = None;
            return false;
        }
        let board = r.board.motion(img);
        let art = r.art.motion(img);
        let row = r.badges.motion(img);
        if board == STILL && art == STILL && row == STILL {
            return false;
        }
        if board != STILL && board == art && art == row && r.header.motion(img) == board {
            // The entire content moved, including the window margins.
            Area {
                left: 1,
                top: 1,
                right: r.size.0 as usize - 1,
                bottom: r.size.1 as usize - 1,
            }
            .align(img, board);
            return true;
        }
        r.board.area.align(img, board);
        // Do not overwrite source pixels across the art/count boundary.
        if art.1 > 0 && row.1 < 0 {
            return board != STILL;
        }
        if row.1 < 0 {
            r.badges.area.align(img, row);
            r.art.area.align(img, art);
        } else {
            r.art.area.align(img, art);
            r.badges.area.align(img, row);
        }
        true
    }
}

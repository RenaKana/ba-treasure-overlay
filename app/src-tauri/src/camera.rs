//! Re-localise a previously measured opening when many dividers disappear.
//! This cache is geometry only. No prediction, cover mask or solver cell is
//! read back from it. It does not survive a round reset or a new transform.
use super::{sample, Rect, RgbaImage, CELL_COUNT, COLS, ROWS};

const SIDE: usize = 6;
type Signature = [[u8; 3]; SIDE * SIDE];

fn central_samples(image: &RgbaImage, rect: Rect) -> Signature {
    std::array::from_fn(|i| {
        // Ignore the outer eighth: adjacent artwork can cover the bevel
        // or a folded corner even though the tile itself has not moved.
        let fraction = |i: usize| (i as f64 + 1.5) / (SIDE + 2) as f64;
        sample(image, rect.x + rect.w*fraction(i%SIDE), rect.y + rect.h*fraction(i/SIDE))
    })
}

#[derive(Clone)]
pub(super) struct Opening {
    size: (u32, u32),
    viewport: Rect,
    board: Rect,
    samples: Vec<Signature>,
}

impl Opening {
    pub(super) fn new(image: &RgbaImage, viewport: Rect, board: Rect) -> Self {
        let samples = (0..CELL_COUNT)
            .map(|i| central_samples(image, board.cell(i)))
            .collect();
        Self { size: image.dimensions(), viewport, board, samples }
    }

    pub(super) fn locate(&self, image: &RgbaImage, viewport: Rect, anchors: usize) -> Option<(Rect,u32)> {
        if anchors!=3 || image.dimensions()!=self.size || viewport!=self.viewport {
            return None;
        }
        // Each witness must be textured, in the corresponding cell, and
        // unchanged within the live capture's compositing noise.
        let hits = self.samples.iter().enumerate().filter(|(i, old)| {
            let current = central_samples(image, self.board.cell(*i));
            old.iter().any(|v| (0..3).any(|c| v[c].abs_diff(old[0][c]) > 6))
                && old.iter().zip(current).all(|(a,b)| (0..3).all(|c| a[c].abs_diff(b[c]) <= 3))
        }).count() as u32;
        (hits>0).then_some((self.board,hits))
    }
}

// The empty floor may have four uniform interiors. If BOTH crossing
// separators are still visible along all four arms, that group is not an
// opaque sheet. Require continuous, two-sided contrast, not a shadow edge.
pub(super) fn cross(image: &RgbaImage, board: Rect, x: usize, y: usize) -> bool {
    let pitch = (board.w/COLS as f64).min(board.h/ROWS as f64);
    let flank = (pitch/32.).round().max(2.) as u32;
    let x = board.x + board.w * x as f64/COLS as f64;
    let y = board.y + board.h * y as f64/ROWS as f64;
    let radius = (pitch/8.).ceil() as i32;
    [(true,x,y), (false,y,x)].into_iter().all(|(vertical,at,along)| {
        (-radius..=radius).any(|d| {
            let p = (at.round() as i32 + d) as u32;
            if p < flank || p + flank >= if vertical { image.width() } else { image.height() } {
                return false;
            }
            [-1.,1.].into_iter().all(|sign| {
                let hits=(1..=12).filter(|i| {
                    let pos = (along + sign * pitch * (0.1 + f64::from(*i)/16.)).round() as u32;
                    super::grid::stripe(image,vertical,p,pos,flank) > 3
                }).count();
                hits>=10
            })
        })
    })
}

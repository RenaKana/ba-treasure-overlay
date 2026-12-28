//! Two source-pixel transforms, not a resized desktop. The board canvas is
//! the basis for the HUD and grid search. The tray canvas maps *only* the
//! lower-left panel. Neither one determines the other one's origin.
use super::{anchored_viewport, badges, content_rect, round_header, LayoutAnchor, Rect};
use image::RgbaImage;

#[path = "tray.rs"]
mod tray;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Layout {
    pub board: [f64; 4],
    pub cards: [f64; 4],
    // A second header crop is mandatory until both round numbers agree.
    // The actual measured board and tray have already been matched.
    pub peer: Option<[f64; 4]>,
}

fn coords(r: Rect) -> [f64; 4] {
    [r.x, r.y, r.w, r.h]
}

impl Layout {
    pub(crate) fn original(rect: [f64; 4]) -> Self {
        Self {
            board: rect,
            cards: rect,
            peer: None,
        }
    }
}

// The virtual 1920x1080 origin of a shifted tray can be outside the window.
// Check the entire actual measurement footprint (including the OCR views,
// shape masks, artwork, and registration halo), not the unused virtual area.
pub(super) fn card_rect(img: &RgbaImage, v: [f64; 4]) -> Option<Rect> {
    if let Some(r) = content_rect(img, v) {
        return Some(r);
    }
    let [x, y, w, h] = v;
    let s = w / 1920.;
    (v.iter().all(|a| a.is_finite())
        && s > 0.
        && (h - s * 1080.).abs() < 0.001
        && x + s * 140. >= 1.
        && y + s * 850. >= 1.
        && x + s * 790. < img.width() as f64
        && y + s * 1054. < img.height() as f64)
        .then_some(Rect { x, y, w, h })
}

fn complete(frame: &RgbaImage, tray: Rect) -> bool {
    let (shapes, count) = badges::read_shapes(frame, tray);
    count == 3 && shapes.iter().all(|d| !d.contains(&0))
}

type Validate<'a> = dyn FnMut(Rect, Rect) -> bool + 'a;

fn pair(img: &RgbaImage, game: Rect, client: Rect, valid: &mut Validate) -> Option<Layout> {
    if content_rect(img, coords(game)).is_none() || !round_header(img, game) {
        return None;
    }
    let nominal = anchored_viewport(game, LayoutAnchor::Bottom);
    // Exact HUD-centric, bottom-anchored, and left-anchored canvases are
    // cheap proposals, never grounds for publishing an observation.
    let bottom = Rect {
        x: client.x,
        y: client.y + client.h - nominal.h,
        ..nominal
    };
    for (index, r) in [nominal, bottom].into_iter().enumerate() {
        if index == 1 && coords(nominal) == coords(bottom) {
            continue;
        }
        if complete(img, r) && (index == 0 || tray::art_support(img, r)) {
            return valid(game, r).then_some(Layout {
                board: coords(game),
                cards: coords(r),
                peer: None,
            });
        }
    }
    let r = tray::search(img, nominal)?;
    valid(game, r).then_some(Layout {
        board: coords(game),
        cards: coords(r),
        peer: None,
    })
}

// Both margins must really be matte. A 16:10 capture with a bottom-aligned
// tray must NOT inherit the centered tray of a letterboxed 16:9 stream.
fn bars(img: &RgbaImage, r: Rect) -> bool {
    let f = |vertical: bool, size: u32, across: u32, edge: f64| {
        let far = size as f64 - edge;
        if edge < 1. || far >= size as f64 {
            return false;
        }
        let point = |x, y| {
            if vertical {
                img.get_pixel(x, y)
            } else {
                img.get_pixel(y, x)
            }
        };
        let last = edge.round() as u32 - 1;
        let first = far.round() as u32;
        let bg = point(0, 0);
        for at in [0, last / 2, last, first, (first + size) / 2, size - 1] {
            for k in 0..64 {
                let p = point(at, (k * across + across / 2) / 64);
                if (0..3).any(|c| p[c].abs_diff(bg[c]) > 3) {
                    return false;
                }
            }
        }
        true
    };
    f(true, img.width(), img.height(), r.x) || f(false, img.height(), img.width(), r.y)
}

// A maximized client can have a title bar, a narrow bottom border and
// two broad matte columns. Measure their inside edges; do not subtract a
// hypothetical window border from a known content width.
fn inset(img: &RgbaImage) -> Option<Rect> {
    let (w, h) = img.dimensions();
    let distance = |a: &image::Rgba<u8>, b: &image::Rgba<u8>| {
        (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap()
    };
    // Use the same flat-region tolerance as content_edges. The first
    // interior row may itself be uniform but different from the border.
    let side = |x: u32| {
        let bg = img.get_pixel(0, h / 2);
        [h / 4, h / 2, 3 * h / 4]
            .into_iter()
            .all(|y| distance(bg, img.get_pixel(x, y)) < 12)
    };
    let x = (0..w / 2).find(|&i| !side(i))?;
    if x == 0 || (0..w / 2).find(|&i| !side(w - 1 - i))? != x {
        return None;
    }
    let bg = img.get_pixel(w / 2, h - 1);
    let b = (0..h).rev().find(|&y| {
        [w / 4, w / 2, 3 * w / 4]
            .into_iter()
            .any(|i| distance(bg, img.get_pixel(i, y)) >= 12)
    })? + 1;
    // A title bar ends at a coherent horizontal edge after several
    // stable lines, unlike text strokes or a single shadow.
    let mut quiet = 0;
    for y in 1..b / 4 {
        let votes = (0..32)
            .filter(|i| {
                let u = w / 4 + (2 * i + 1) * w / 128;
                distance(img.get_pixel(u, y - 1), img.get_pixel(u, y)) > 3
            })
            .count();
        if votes >= 24 && quiet >= 3 {
            return Some(Rect {
                x: x as f64,
                y: y as f64,
                w: (w - 2 * x) as f64,
                h: (b - y) as f64,
            });
        }
        quiet = if votes <= 8 { quiet + 1 } else { 0 };
    }
    None
}
pub(super) enum Probe {
    Found(Layout),
    // A measured matte is authoritative. Never reinterpret its edges as
    // title bar pixels just to make one of the crops pass.
    Blocked,
    Other,
}

pub(crate) type Fraction = fn(&RgbaImage, [f64; 4]) -> Option<u32>;

pub(super) fn probe(
    img: &RgbaImage, valid: &mut Validate, (fraction, paired): (Fraction, Fraction),
) -> Probe {
    let (w, h) = (img.width() as f64, img.height() as f64);
    // Same image domain as game_viewport_at_aspect.
    if w < 640. || h < 360. || w <= h {
        return Probe::Other;
    }
    let full = Rect { x: 0., y: 0., w, h };
    let center = canvas(full);
    let matte = bars(img, center);
    if matte || (w * 9. / 16. - h).abs() <= 0.5 {
        if let Some(layout) = pair(img, center, center, valid) {
            return Probe::Found(layout);
        }
        return if matte { Probe::Blocked } else { Probe::Other };
    }
    if (w * 3. / 4. - h).abs() <= 0.5 {
        if let Some(layout) = pair(img, full, full, valid) {
            return Probe::Found(layout);
        }
    }
    if let Some(client) = inset(img) {
        // Preserve native fractional bottom alignment when title chrome
        // and the inner matte disagree by less than the grid phase margin.
        let tolerance =
            104. * client.w / 1920. * super::GRID_PHASE_MARGIN as f64 / super::PATCH_SIZE as f64;
        for aspect in [16. / 9., 4. / 3.] {
            let height = client.w / aspect;
            if (height - client.h).abs() <= tolerance {
                let r = Rect {
                    y: client.y + client.h - height,
                    h: height,
                    ..client
                };
                if r.y >= 0. {
                    if let Some(layout) = pair(img, r, r, valid) {
                        return Probe::Found(layout);
                    }
                }
            }
        }
        // Only equivalent views of a measured client may request OCR.
        // The competing fullscreen/chrome hypotheses below stay print-only.
        match wide(img, client, valid, paired) {
            Probe::Other => {}
            r => return r,
        }
    }
    // No measured title bar or matte. Extra height alone cannot establish
    // a window border: it can also be a full-height game with a bottom tray.
    // The centred camera still needs real grid and independent card support.
    let natural = wide(img, full, valid, fraction);
    if matches!(natural, Probe::Blocked) {
        return natural;
    }
    // Keep legacy proposals for low-contrast chrome. If both cameras pass,
    // require a *printed* remaining fraction with a complete /45 suffix.
    // The round label's contrast alone also matches the line below it.
    // Do not use game state, previous counts or the solver as a tie-break.
    for aspect in [16. / 9., 4. / 3.] {
        if let Some(window) = super::game_viewport_at_aspect(img, aspect) {
            if window.x > 0. {
                if let Some(layout) = pair(img, window, window, valid) {
                    if let Probe::Found(other) = natural {
                        return match (fraction(img, other.board), fraction(img, layout.board)) {
                            (Some(_), None) => Probe::Found(other),
                            (None, Some(_)) => Probe::Found(layout),
                            _ => Probe::Blocked,
                        };
                    }
                    return Probe::Found(layout);
                }
            }
        }
    }
    natural
}

#[cfg(test)]
#[path = "candidate_identity.rs"]
mod candidate_identity;

fn canvas(client: Rect) -> Rect {
    let w = client.w.min(client.h * 16. / 9.);
    let h = client.h.min(client.w * 9. / 16.);
    Rect {
        x: client.x + (client.w - w) * 0.5,
        y: client.y + (client.h - h) * 0.5,
        w,
        h,
    }
}

// Distinct proposed camera origins can land on the very same distributed
// grid. Do not infer identity from proximity, cell colours or equal counts.
// Identical tray coordinates mean identical inputs to all three card readers.
fn reconcile(
    img: &RgbaImage,
    (mut first, a): (Layout, super::BoardGeometry),
    (second, b): (Layout, super::BoardGeometry),
    fraction: Fraction,
) -> Probe {
    if !a.measured || a != b || first.cards != second.cards {
        return Probe::Blocked;
    }
    let Some(left) = fraction(img, first.board) else {
        return Probe::Blocked;
    };
    if fraction(img, second.board) != Some(left) {
        return Probe::Blocked;
    }
    // The first proposal is the centred canvas. Keep its original pixels,
    // never the average of two crops. Validate rounds outside the locator lock.
    first.peer = Some(second.board);
    Probe::Found(first)
}

fn wide(img: &RgbaImage, client: Rect, valid: &mut Validate, fraction: Fraction) -> Probe {
    let center = canvas(client);
    // A wide HUD can make a partial board at the other horizontal
    // anchor look plausible. Require a distributed grid or independently
    // verified bevel colours across rows and columns. Two credible
    // proposals need the stronger identity check above.
    let mut found = None;
    for camera in [
        center,
        Rect {
            x: client.x + client.w - center.w,
            ..center
        },
    ] {
        if let Some(layout) = pair(img, camera, client, valid) {
            let board = super::board_geometry(img, camera, false);
            if board.measured || super::phase::supported(img, board.rect) {
                if let Some(first) = found {
                    return reconcile(img, first, (layout, board), fraction);
                }
                found = Some((layout, board));
            }
        }
        if center.w == client.w {
            break;
        }
    }
    found.map_or(Probe::Other, |(layout, _)| Probe::Found(layout))
}

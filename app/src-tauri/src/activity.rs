//! An activity can change without a new HWND, round number or inventory.
//! Compare the artwork above the counts, never the character or the solver.
use super::{card_rect, dynamic, read_shapes, Layout, RgbaImage};

pub(crate) struct Scene {
    art: [RgbaImage; 3],
    round: String,
    remaining: u32,
    counts: [Option<u32>; 3],
}

impl Scene {
    pub(crate) fn read(
        frame: &RgbaImage, layout: Layout, round: Option<&str>, remaining: Option<u32>,
        counts: [Option<u32>; 3],
    ) -> Option<Self> {
        let (round, remaining) = (round?, remaining?);
        let cards = card_rect(frame, layout.cards)?;
        Some(Self {
            art: std::array::from_fn(|i| dynamic::art_thumbnail(frame, cards, i)),
            round: round.to_owned(), remaining, counts,
        })
    }

    // Use a majority of the tray, not exact fingerprint inequality: rendering
    // phase can change on resize, and a Finish banner replaces a single icon.
    // 15 is the medium pixel difference used by the cover comparison. Here it
    // must hold on average across the entire icon, including its background.
    fn changes_art(&self, old: &Self) -> bool {
        (0..3).filter(|&i| {
            let visible = |s: &Self| s.counts[i].is_some_and(|n| n > 0);
            if !visible(self) || !visible(old) { return false; }
            let a = &self.art[i];
            let b = &old.art[i];
            let error: u32 = a.as_raw().iter().zip(b.as_raw())
                .map(|(x, y)| u32::from(x.abs_diff(*y))).sum();
            // The resampler always supplies opaque alpha.
            error > 15 * 3 * a.width() * a.height()
        }).count() >= 2
    }
}

#[derive(Default)]
pub(crate) struct Tracker {
    current: Option<Scene>,
    pending: Option<Scene>,
}

#[derive(PartialEq, Debug)]
pub(crate) enum Decision { Same, Incomplete, Checking, Changed }

impl Tracker {
    pub(crate) fn active(&self) -> bool { self.current.is_some() }
    pub(crate) fn interrupt(&mut self) { self.pending = None; }

    pub(crate) fn remember(&mut self, scene: Option<Scene>) {
        // Keep the unoccluded row when later turns finish one or more items.
        if self.current.is_none() { self.current = scene; }
    }

    pub(crate) fn observe(&mut self, scene: &mut Option<Scene>, valid_tray: impl FnOnce() -> bool) -> Decision {
        let pending = self.pending.take();
        let (Some(old), Some(now)) = (&self.current, scene.as_ref()) else { return Decision::Same };
        if !now.changes_art(old) { return Decision::Same; }
        if !valid_tray() { return Decision::Incomplete; }
        if pending.is_some_and(|first| first.round == now.round && first.remaining == now.remaining
                            && first.counts == now.counts && !now.changes_art(&first)) {
            Decision::Changed
        } else {
            self.pending = scene.take();
            Decision::Checking
        }
    }
}

pub(crate) fn complete_tray(frame: &RgbaImage, layout: Layout) -> bool {
    card_rect(frame, layout.cards).is_some_and(|rect| {
        let (shapes, anchors) = read_shapes(frame, rect);
        anchors == 3 && shapes.iter().all(|s| !s.contains(&0))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(colors: [u8; 3]) -> Scene {
        Scene {
            art: colors.map(|c| RgbaImage::from_pixel(16, 12, image::Rgba([c,c,c,255]))),
            round: "1".into(), remaining: 44, counts: [Some(2);3],
        }
    }

    #[test]
    fn two_matching_observations_must_belong_to_the_same_new_tray() {
        let mut t = Tracker::default();
        t.remember(Some(scene([0;3])));
        let read = |t: &mut Tracker, c| t.observe(&mut Some(scene([c;3])), || true);
        assert_eq!(read(&mut t, 8), Decision::Same);
        assert_eq!(read(&mut t, 100), Decision::Checking);
        assert_eq!(read(&mut t, 0), Decision::Same);
        assert_eq!(read(&mut t, 100), Decision::Checking);
        assert_eq!(read(&mut t, 200), Decision::Checking);
        assert_eq!(t.observe(&mut Some(scene([200;3])), || false), Decision::Incomplete);
        assert_eq!(read(&mut t, 200), Decision::Checking);
        assert_eq!(read(&mut t, 201), Decision::Changed);
    }

    #[test]
    fn one_icon_or_finished_cards_cannot_end_a_round() {
        let mut finished = scene([200,200,0]);
        finished.counts[0] = Some(0);
        assert!(!finished.changes_art(&scene([0;3])));
        assert!(!scene([0,0,200]).changes_art(&scene([0;3])));
    }
}

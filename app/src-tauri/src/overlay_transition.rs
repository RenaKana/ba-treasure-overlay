//! Last paint, never a solver input. A new version retires its calculation
//! immediately, but the window need not disappear between two WebView paints.
use super::{overlay_payload, stable_grid, CaptureState, OverlayState, Rect, Session, UpdateMode};

pub(super) struct Transition {
    old: OverlayState,
    grid: Rect,
    remaining: u32,
    round: Option<String>,
    mode: UpdateMode,
    started: u64,
}

impl Transition {
    pub fn from_result(s: &Session, now: u64) -> Option<Self> {
        s.result.as_ref()?;
        let snap = s.latest.as_ref()?;
        let old = overlay_payload(s)?;
        if old.probabilities.len() != 45 {
            return None;
        }
        Some(Self {
            old,
            grid: snap.board?,
            remaining: snap.remaining?,
            round: snap.round.clone(),
            mode: snap.update_mode,
            started: now,
        })
    }

    pub fn compatible(&self, s: &Session, next: &CaptureState, now: u64) -> bool {
        self.old.session_id == s.id
            && self.old.round_epoch == s.round_epoch
            && next.update_mode == self.mode
            && s.pending_round.is_none()
            && s.full_cover_reads == 0
            && next.round == self.round
            && next.remaining.is_some_and(|left| left <= self.remaining)
            && now.saturating_sub(self.started) < super::FRAME_STALE_MS
            && matches!(
                next.status.as_str(),
                "searching" | "ready" | "waiting_item" | "uncertain"
            )
            && next.board.is_some_and(|grid| {
                stable_grid(self.grid, grid.array(), (next.width, next.height)) == self.grid.array()
            })
    }

    pub fn display(&self, s: &Session, next: &CaptureState, now: u64) -> Option<OverlayState> {
        if !self.compatible(s, next, now) {
            return None;
        }
        let mut view = self.old.clone();
        // A check/cancel animation can temporarily obscure a cover. Neither
        // its tint nor a one-frame warning is evidence of a reveal.
        if self.mode == UpdateMode::Auto
            && next.remaining == Some(self.remaining)
            && s.pending_frames < 2
        {
            return Some(view);
        }
        view.revision = next.revision;
        view.precision = "updating".into();
        view.emphasize_best = false;
        view.message = "更新中".into();
        let seen = next.review.as_ref().map_or(&next.cells, |r| &r.cells);
        for (i, cell) in seen.iter().enumerate().take(45) {
            if cell != "unknown" {
                view.cells[i] = cell.clone();
                view.probabilities[i] = 0.;
            }
        }
        // Once confirmed, only draw boxes that still exist. Never show
        // odds under a newly reserved rectangle, even for a provisional plan.
        if next.can_solve() {
            view.review = next.review.clone();
            view.inferred_placements = next.drawing_placements().to_vec();
            if let Some((projected, _)) = next.projection() {
                for (i, cell) in projected.into_iter().enumerate() {
                    if cell != "unknown" {
                        view.cells[i] = cell;
                        view.probabilities[i] = 0.;
                    }
                }
            }
        }
        Some(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{changed_snapshot, OverlayResult};

    #[test]
    fn selection_keeps_paint_and_reveal_masks_only_the_opened_cell() {
        let mut s = Session::default();
        s.profile.update_mode = UpdateMode::Auto;
        let mut snap = changed_snapshot(&mut s, "ready", "ready");
        snap.board = Some(Rect::from([0.47, 0.26, 0.48, 0.48]));
        snap.width = 1280;
        snap.height = 720;
        snap.round = Some("2".into());
        snap.remaining = Some(45);
        snap.cells = vec!["unknown".into(); 45];
        s.latest = Some(snap.clone());
        s.result = Some(OverlayResult {
            session_id: s.id,
            round_epoch: s.round_epoch,
            revision: s.revision,
            cells: snap.cells.clone(),
            probabilities: vec![0.4; 45],
            precision: "exact".into(),
            message: String::new(),
            inferred_placements: vec![],
            emphasize_best: true,
        });
        let t = Transition::from_result(&s, 1000).unwrap();
        s.result = None;
        s.revision += 1;
        snap.revision = s.revision;
        snap.status = "searching".into();
        snap.cells[36] = "uncertain".into();
        s.pending_frames = 1;
        assert!(t.display(&s, &snap, 1100).unwrap() == t.old);
        snap.remaining = Some(44);
        let view = t.display(&s, &snap, 1200).unwrap();
        assert_eq!(view.precision, "updating");
        assert!(!view.emphasize_best);
        assert_eq!(view.probabilities[36], 0.);
        assert_eq!(view.cells[36], "uncertain");
        assert_eq!(view.probabilities[35], 0.4);
        assert_eq!(t.old.probabilities[36], 0.4);
        assert!(s.result.is_none() && !snap.can_solve());
        assert!(t.display(&s, &snap, 1000 + crate::FRAME_STALE_MS).is_none());
        snap.board.as_mut().unwrap().x += 0.1;
        assert!(t.display(&s, &snap, 1300).is_none());
        snap.board = Some(t.grid);
        s.pending_round = Some("3".into());
        assert!(t.display(&s, &snap, 1300).is_none());
        s.pending_round = None;
        s.round_epoch += 1;
        assert!(t.display(&s, &snap, 1300).is_none());
    }
}

//! Corrections apply to the current connection and round, never to the OCR cache.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ParameterEdit {
    remaining: Option<u32>,
    #[serde(default)]
    auto_remaining: bool,
    round: Option<String>,
    #[serde(default)]
    auto_round: bool,
    #[serde(default)]
    finish: Vec<FinishEdit>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FinishEdit {
    index: usize,
    value: Option<bool>,
    count: Option<i32>,
}

#[derive(Clone, PartialEq)]
pub(super) struct RoundEdit {
    value: String,
    // Ignore only the specific misreading the player just corrected.
    misread: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct CountTrack {
    value: u32,
    covered: Option<u64>,
    verified_move: bool,
}

fn cover_mask(cells: &[String]) -> Option<u64> {
    (cells.len() == 45).then(|| {
        cells.iter().enumerate().fold(0, |mask, (i, cell)| {
            mask | (u64::from(cell == "unknown") << i)
        })
    })
}

fn visible_cells(snap: &CaptureState) -> &[String] {
    snap.review.as_ref().map_or(&snap.cells, |r| &r.cells)
}

impl CountTrack {
    fn new(value: u32, snap: &CaptureState) -> Self {
        let cells = visible_cells(snap);
        let covered = cover_mask(cells).filter(|m| {
            snap.board.is_some()
                && m.count_ones() == value
                && !cells.iter().any(|c| c == "uncertain" || c == "blocked")
        });
        Self {
            value,
            covered,
            verified_move: false,
        }
    }

    // A valid move only removes covers. A missing digit, a repeated frame or
    // the same number of covers in different positions is not a new move.
    fn permits(self, mask: u64) -> bool {
        self.covered
            .map_or(mask.count_ones() == self.value, |old| mask & !old == 0)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CountObservation {
    track: CountTrack,
}

impl CountObservation {
    pub(crate) fn hint(self) -> u32 {
        self.track.value
    }

    pub(crate) fn covered(self) -> Option<u64> {
        self.track.covered
    }

    pub(crate) fn model_count(self, prediction: &serde_json::Value) -> Option<u32> {
        let cells = prediction.get("cells")?.as_array()?;
        if cells.len() != 45 {
            return None;
        }
        let mut mask = 0;
        for (i, cell) in cells.iter().enumerate() {
            match cell.as_str()? {
                "unknown" => mask |= 1u64 << i,
                "empty" | "completed" | "fragment" => (),
                _ => return None, // blocked pixels cannot spend a cover
            }
        }
        self.track.permits(mask).then_some(mask.count_ones())
    }

    pub(crate) fn observed_count(self, a: &vision::Analysis, raw: Option<u32>) -> Option<u32> {
        let mask = cover_mask(&a.cells)?;
        let n = a.observed_covers()?;
        if self.track.permits(mask) && raw == Some(n) {
            // Even with an unread fragment, two independent measurements
            // agree about the covers. No solver/placement decision is implied.
            return Some(n);
        }
        self.native_count(&a.cells)
    }

    pub(crate) fn native_count(self, cells: &[String]) -> Option<u32> {
        let mask = cover_mask(cells)?;
        (self.track.permits(mask)
            && cells.iter().all(|c| {
                matches!(
                    c.as_str(),
                    "unknown" | "empty" | "completed" | "item0" | "item1" | "item2"
                )
            }))
        .then_some(mask.count_ones())
    }
}

impl Tracker {
    pub(super) fn edit_parameters(
        &mut self,
        snap: &CaptureState,
        patch: ParameterEdit,
    ) -> Result<(), String> {
        if snap.captured_at_ms.is_none() {
            return Err("请先读取游戏画面".into());
        }
        let invalid = "请核对校正参数";
        let mut next = self.edits.clone();
        if patch.auto_remaining && patch.remaining.is_some()
            || patch.auto_round && patch.round.is_some()
        {
            return Err(invalid.into());
        }
        if let Some(n) = patch.remaining {
            if n > 45 {
                return Err("剩余格数须为 0–45 的整数".into());
            }
            next.remaining = Some(CountTrack::new(n, snap));
        } else if patch.auto_remaining {
            next.remaining = None;
        }
        if let Some(value) = patch.round {
            let n = value
                .parse::<u32>()
                .ok()
                .filter(|n| (1..=9999).contains(n))
                .ok_or("轮次须为 1–9999 的整数")?;
            next.round = Some(RoundEdit {
                value: n.to_string(),
                misread: self.raw_round.clone(),
            });
        } else if patch.auto_round {
            next.round = None;
        }
        let mut seen = [false; 3];
        for change in patch.finish {
            let i = change.index;
            if i >= 3 || seen[i] {
                return Err(invalid.into());
            }
            seen[i] = true;
            let card = &mut next.cards[i];
            card.finish = change.value;
            card.count = match change.value {
                Some(false) => Some(
                    change
                        .count
                        .filter(|n| (1..=7).contains(n))
                        .ok_or("未完成的物品请填写 1–7 件")?,
                ),
                Some(true) if change.count.unwrap_or(0) == 0 => None,
                None if change.count.is_none() => None,
                _ => return Err(invalid.into()),
            };
        }
        self.commit(next);
        Ok(())
    }

    pub(super) fn round_reading(&self) -> Option<String> {
        if let Some(edit) = &self.edits.round {
            if self.raw_round.is_none() || self.raw_round == edit.misread {
                return Some(edit.value.clone());
            }
        }
        self.raw_round.clone()
    }

    pub(crate) fn tracking(&self) -> Option<CountObservation> {
        self.edits.remaining.map(|track| CountObservation { track })
    }

    pub(crate) fn apply_header(&mut self, hud: &mut ocr::Hud, paired: bool) {
        self.raw_round = hud.round.clone();
        self.raw_remaining = hud.remaining;
        hud.round = self.round_reading();
        if self.edits.round.is_none() && self.edits.remaining.is_none() {
            return;
        }
        // Only release the specific missing-field gate covered by an edit.
        // A paired layout still requires a round AND a usable counter.
        if hud.remaining.is_none() && self.edits.remaining.is_none() {
            if paired {
                hud.fraction_pending = true;
                hud.error = Some("未读到剩余格数，等待清晰画面".into());
            }
        } else if paired && hud.round.is_none() {
            hud.round_pending = true;
            hud.error = Some("正在确认轮次，暂停推荐".into());
        } else {
            hud.error = None;
            hud.round_pending = false;
            hud.fraction_pending = false;
        }
    }

    pub(crate) fn corrected_finish(&self, a: &mut vision::Analysis, counts: [Option<u32>; 3]) {
        let grey = a.cells.iter().filter(|c| c.as_str() == "completed").count();
        for (i, card) in self.edits.cards.iter().enumerate() {
            if let Some(done) = card.finish {
                // A real completion can supersede a corrected false Finish.
                let area = card
                    .shape
                    .or_else(|| a.shapes.get(i).map(|s| (s[0], s[1])))
                    .map_or(0, |(w, h)| (w * h) as usize);
                let completed_now = a.finish[i]
                    && counts[i].is_none_or(|n| n == 0)
                    && self.last_counts[i].is_some_and(|n| n > 0)
                    && area > 0
                    && self
                        .completed
                        .is_some_and(|prev| grey.saturating_sub(prev) >= area);
                a.finish[i] = done || completed_now;
            }
        }
    }

    pub(crate) fn verify_count(&mut self, cells: &[String], remaining: Option<u32>) -> bool {
        let Some(track) = self.edits.remaining else {
            return true;
        };
        let valid = cover_mask(cells)
            .is_some_and(|m| track.permits(m) && Some(m.count_ones()) == remaining);
        if !valid {
            self.notice = "剩余格数与棋盘不符，请核对格子或重新校正".into();
        }
        valid
    }

    // A stable cover map can advance while the item underneath is still
    // uncertain. Never commit provisional placements or counts here.
    pub(crate) fn remember_visibility(&mut self, cells: &[String], remaining: Option<u32>) {
        let mask = cover_mask(cells);
        for edits in std::iter::once(&mut self.edits).chain(&mut self.undo) {
            if let (Some(t), Some(m)) = (&mut edits.remaining, mask) {
                let n = m.count_ones();
                if t.permits(m) && remaining == Some(n) {
                    let advanced = t.covered.is_some() && n < t.value;
                    t.value = n;
                    t.covered = Some(m);
                    if self.raw_remaining != Some(n) {
                        t.verified_move = false;
                    } else if advanced {
                        // Two different moves corroborated by the real HUD;
                        // refreshing the same picture twice doesn't count.
                        if t.verified_move {
                            edits.remaining = None;
                        } else {
                            t.verified_move = true;
                        }
                    }
                }
            }
        }
    }

    pub(super) fn remember_parameters(&mut self, snap: &CaptureState) {
        self.remember_visibility(visible_cells(snap), snap.remaining);
        for edits in std::iter::once(&mut self.edits).chain(&mut self.undo) {
            if let Some(round) = &mut edits.round {
                if self.raw_round.as_ref() == Some(&round.value) {
                    round.misread = None;
                }
            }
        }
    }
}

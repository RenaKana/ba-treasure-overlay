//! Same-round edits belong to the published board, never to the raster cache.
use super::*;
use std::collections::BTreeMap;
use InferredPlacement as BoxOnBoard;

#[path = "reconcile.rs"]
mod reconcile;
#[path = "parameters.rs"]
mod parameters;
use parameters::{CountTrack, RoundEdit};
use parameters::ParameterEdit;
pub(super) use reconcile::reconcile;

#[derive(Clone, Debug, Default, Serialize)]
pub(super) struct View {
    can_undo: bool,
    marks: Vec<usize>,
    notice: String,
    edited_items: Vec<usize>,
    tracking_remaining: bool,
    manual_round: bool,
    finish_overrides: [Option<bool>; 3],
    excluded_placements: Vec<BoxOnBoard>,
}
impl View {
    pub(super) fn filter_exclusions(&mut self, items: &[ItemSpec]) {
        self.excluded_placements.retain(|p| fits(p, items));
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(super) enum Action {
    Parameters(ParameterEdit),
    Retry,
    Reanalyze,
    Undo,
    Auto { index: usize },
    Label { index: usize, cell: String },
    Place { index: usize, placement: BoxOnBoard },
    Reject { index: usize, placement: BoxOnBoard },
}

#[derive(Clone, Default, PartialEq)]
struct Card {
    shape: Option<(u32, u32)>,
    count: Option<i32>,
    finish: Option<bool>,
}

#[derive(Clone, Default, PartialEq)]
struct Edits {
    labels: BTreeMap<usize, String>,
    fixed: Vec<BoxOnBoard>,
    rejected: Vec<BoxOnBoard>,
    cards: [Card; 3],
    remaining: Option<CountTrack>,
    round: Option<RoundEdit>,
}

#[derive(Default)]
pub(super) struct Tracker {
    edits: Edits,
    undo: Vec<Edits>,
    // Only verified objects. A review's violet rectangles never enter this set.
    trusted: Vec<BoxOnBoard>,
    // Last *accepted* raw card readings and grey area, not a history of OCR guesses.
    last_counts: [Option<u32>; 3],
    completed: Option<usize>,
    raw_round: Option<String>,
    raw_remaining: Option<u32>,
    pub(super) notice: String,
    pub(super) fresh: bool,
    pub(super) check_count: bool,
}

fn indices(p: &BoxOnBoard) -> impl Iterator<Item = usize> + '_ {
    (p.y..p.y + p.height).flat_map(move |r| (p.x..p.x + p.width).map(move |c| r * 9 + c))
}
fn contains(p: &BoxOnBoard, i: usize) -> bool {
    (p.x..p.x + p.width).contains(&(i % 9)) && (p.y..p.y + p.height).contains(&(i / 9))
}
fn overlaps(a: &BoxOnBoard, b: &BoxOnBoard) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}
fn fits(p: &BoxOnBoard, items: &[ItemSpec]) -> bool {
    if p.width == 0
        || p.height == 0
        || p.width > 9
        || p.height > 5
        || p.x > 9 - p.width
        || p.y > 5 - p.height
    {
        return false;
    }
    items.get(p.item_index).is_some_and(|it| {
        let shape = (it.width as usize, it.height as usize);
        it.remaining_count > 0 && (shape == (p.width, p.height) || shape == (p.height, p.width))
    })
}
fn fragment(c: &str) -> bool {
    matches!(c, "uncertain" | "item0" | "item1" | "item2")
}

impl Edits {
    fn clear_at(&mut self, i: usize) {
        self.labels.remove(&i);
        self.fixed.retain(|p| !contains(p, i));
        self.rejected.retain(|p| !contains(p, i));
    }

    fn change(&mut self, snap: &CaptureState, action: Action) -> Result<(), String> {
        let index = match &action {
            Action::Place { index, .. }
            | Action::Reject { index, .. }
            | Action::Label { index, .. }
            | Action::Auto { index } => *index,
            _ => unreachable!(),
        };
        if index >= 45 || snap.board.is_none() {
            return Err("请先识别当前棋盘".into());
        }
        let cells = snap.review.as_ref().map_or(&snap.cells, |r| &r.cells);
        match action {
            Action::Auto { .. } => self.clear_at(index),
            Action::Label { cell, .. } => {
                if !matches!(
                    cell.as_str(),
                    "empty" | "completed" | "unknown" | "item0" | "item1" | "item2"
                ) {
                    return Err("无效的格子状态".into());
                }
                self.fixed.retain(|p| !contains(p, index));
                self.labels.insert(index, cell);
            }
            Action::Reject { placement, .. } => {
                if !contains_checked(&placement, index, &snap.items)
                    || !(snap.drawing_placements().contains(&placement)
                        || snap
                            .review
                            .as_ref()
                            .is_some_and(|r| r.tentative.contains(&placement)))
                {
                    return Err("占格已变化，请重新选择".into());
                }
                self.fixed.retain(|p| p != &placement);
                if !self.rejected.contains(&placement) {
                    self.rejected.push(placement);
                }
            }
            Action::Place { placement: p, .. } => {
                if !fits(&p, &snap.items) {
                    return Err("请核对物品尺寸、剩余件数和棋盘边界".into());
                }
                if !indices(&p).any(|j| fragment(&cells[j])) {
                    return Err("请让矩形覆盖已露出的物品碎片".into());
                }
                if indices(&p).any(|j| matches!(cells[j].as_str(), "empty" | "completed")) {
                    return Err("矩形覆盖了空格或已完成区域，请先核对格子".into());
                }
                self.fixed.retain(|old| !contains(old, index));
                if self.fixed.iter().any(|old| overlaps(old, &p)) {
                    return Err("与另一件手动物品重叠，请先调整已有占格".into());
                }
                if self
                    .fixed
                    .iter()
                    .filter(|old| old.item_index == p.item_index)
                    .count()
                    >= snap.items[p.item_index].remaining_count as usize
                {
                    return Err("手动物品超过剩余件数".into());
                }
                self.rejected.retain(|old| old != &p);
                // An explicit type may be the only evidence that an incorrectly
                // classified empty tile is the visible tip of this piece.
                for (&j, label) in &mut self.labels {
                    if contains(&p, j) && fragment(label) {
                        *label = format!("item{}", p.item_index);
                    }
                }
                self.fixed.push(p);
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}
fn contains_checked(p: &BoxOnBoard, index: usize, items: &[ItemSpec]) -> bool {
    fits(p, items) && contains(p, index)
}
impl Tracker {
    pub(super) fn forget_failed_solve(&mut self) {
        self.trusted.clear();
        self.notice.clear();
    }
    pub(super) fn view(&self) -> View {
        let e = &self.edits;
        let mut marks: Vec<_> = e
            .labels
            .keys()
            .copied()
            .chain(e.fixed.iter().chain(e.rejected.iter()).flat_map(indices))
            .collect();
        marks.sort_unstable();
        marks.dedup();
        View {
            can_undo: !self.undo.is_empty(),
            marks,
            tracking_remaining: e.remaining.is_some(),
            manual_round: e.round.is_some(),
            finish_overrides: std::array::from_fn(|i| e.cards[i].finish),
            notice: self.notice.clone(),
            excluded_placements: e.rejected.clone(),
            edited_items: (0..3).filter(|&i| e.cards[i] != Card::default()).collect(),
        }
    }
    fn commit(&mut self, edits: Edits) {
        if self.edits != edits {
            self.undo.push(std::mem::replace(&mut self.edits, edits));
        }
    }
    pub(super) fn card_edits(&self) -> bool {
        self.edits.cards.iter().any(|c| *c != Card::default())
    }
    pub(super) fn count_edited(&self, i: usize) -> bool {
        self.edits.cards[i].count.is_some() || self.edits.cards[i].finish == Some(true)
    }
    pub(super) fn apply_cards(&self, items: &mut [ItemSpec], finish: [bool; 3]) {
        for (i, it) in items.iter_mut().enumerate() {
            let pin = &self.edits.cards[i];
            if let Some((w, h)) = pin.shape {
                it.width = w;
                it.height = h;
            }
            if let Some(n) = pin.count {
                if !finish[i] {
                    it.remaining_count = n;
                }
            }
        }
    }
    // A decrease on this card plus newly completed area may supersede a
    // pinned count. A change on another card or a transient OCR miss cannot.
    pub(super) fn follow_counts(
        &self,
        items: &mut [ItemSpec],
        raw: [Option<u32>; 3],
        cells: &[String],
    ) {
        let Some(previous) = self.completed else { return; };
        let grey = cells.iter().filter(|c| c.as_str() == "completed").count();
        for (i, item) in items.iter_mut().enumerate() {
            let Some(pin) = self.edits.cards[i].count else {
                continue;
            };
            if let Some(n) = raw[i].filter(|&n| n < pin as u32 && self.last_counts[i] != Some(n)) {
                if item.width > 0 && item.height > 0 && grey.saturating_sub(previous) >= (item.width * item.height) as usize {
                    item.remaining_count = n as i32;
                }
            }
        }
    }
    // Do not resurrect a retired item when undoing an unrelated edit later.
    pub(super) fn remember(&mut self, snap: &CaptureState, raw: [Option<u32>; 3]) {
        if !snap.can_solve() {
            return;
        }
        let cells = snap.review.as_ref().map_or(&snap.cells, |r| &r.cells);
        self.remember_parameters(snap);
        self.completed = Some(cells.iter().filter(|c| c.as_str() == "completed").count());
        self.last_counts = raw;
        let solid = snap
            .review
            .as_ref()
            .map_or(&snap.partial_placements, |r| &r.placed);
        self.trusted = solid
            .iter()
            .filter(|p| !self.edits.fixed.contains(p))
            .cloned()
            .collect();
        let completed = |p: &BoxOnBoard| indices(p).all(|j| cells[j] == "completed");
        for edit in std::iter::once(&mut self.edits).chain(&mut self.undo) {
            edit.fixed.retain(|p| !completed(p));
            edit.rejected.retain(|p| !completed(p));
            edit.labels.retain(|&i, label| {
                (cells[i] != "completed" || label == "completed")
                    && (label != "unknown" || cells[i] == "unknown")
            });
            for (i, card) in edit.cards.iter_mut().enumerate() {
                if snap.finish[i]
                    || card.count.is_some_and(|n| {
                        snap.items[i].remaining_count < n
                            && raw[i].map(|v| v as i32) == Some(snap.items[i].remaining_count)
                    })
                {
                    card.count = None;
                    if card.finish == Some(false) {
                        card.finish = None;
                    }
                }
            }
        }
        self.undo.dedup();
        while self.undo.last() == Some(&self.edits) {
            self.undo.pop();
        }
        self.check_count = false;
    }
}

pub(super) fn edit_cards(s: &mut Session, items: &[ItemSpec]) {
    let mut edits = s.recovery.edits.clone();
    for (i, (old, new)) in s.items.iter().zip(items).enumerate() {
        if (old.width, old.height) != (new.width, new.height) {
            edits.cards[i].shape = Some((new.width, new.height));
        }
        if old.remaining_count != new.remaining_count {
            edits.cards[i].count = Some(new.remaining_count);
            if edits.cards[i].finish.is_some() {
                edits.cards[i].finish = Some(new.remaining_count == 0);
            }
        }
    }
    s.recovery.commit(edits);
}

// Read once even if the controller has focus. Use the same bounded WGC path
// as a manual refresh without persisting a change of update mode.
pub(super) fn request(s: &mut Session) -> CaptureState {
    s.paused = false;
    s.recovery.fresh = true;
    s.recovery.notice.clear();
    s.started_ms = now_ms();
    let mut snap = changed_snapshot(s, "searching", "正在重新识别本轮棋盘");
    s.refresh_deadline_ms = Some(s.started_ms + 15000);
    snap.refreshing = true;
    snap.recovery = s.recovery.view();
    s.latest = Some(snap.clone());
    snap
}

pub(super) fn apply_action(s: &mut Session, action: Action) -> Result<CaptureState, String> {
    if s.cover_selection.is_some() {
        return Err("正在选择未翻开样本".into());
    }
    let old_round = s.recovery.edits.round.clone();
    let old_count = s.recovery.edits.remaining;
    match action {
        Action::Parameters(patch) => {
            let snap = s.latest.as_ref().ok_or("请先读取游戏画面")?;
            s.recovery.edit_parameters(snap, patch)?;
        }
        Action::Retry => s.recovery.check_count = true,
        Action::Reanalyze => {
            s.recovery.trusted.clear();
            s.recovery.check_count = true;
            s.remaining = None;
            s.round_badges = None;
            s.recognizer = Arc::new(Mutex::new(vision::Recognizer::with_cover_samples(
                &s.cover_samples,
            )));
        }
        Action::Undo => {
            s.recovery.edits = s.recovery.undo.pop().ok_or("没有可撤销的校正")?;
        }
        _ => {
            if s.pending_round.is_some() || s.full_cover_reads != 0 {
                return Err("正在确认轮次，暂停校正".into());
            }
            let mut next = s.recovery.edits.clone();
            let snap = s.latest.as_ref().ok_or("请先识别当前棋盘")?;
            next.change(snap, action)?;
            s.recovery.commit(next);
        }
    }
    if old_round != s.recovery.edits.round {
        // Correcting the displayed number is not a change of game round.
        s.round = s.recovery.round_reading();
        s.pending_round = None;
        s.round_reads = 0;
    }
    if old_count != s.recovery.edits.remaining {
        // An accepted but misread low count must not veto a higher correction.
        // The new baseline still needs an independently observed matching board.
        s.remaining = None;
        s.recovery.check_count = true;
    }
    Ok(request(s))
}

#[tauri::command]
pub(super) fn recovery_action(
    app: tauri::AppHandle,
    expected_session: u64,
    expected_round_epoch: u64,
    expected_revision: u64,
    action: Action,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let snap = {
        let mut s = state.session.lock().unwrap();
        require_version(
            &s,
            expected_session,
            expected_round_epoch,
            expected_revision,
        )?;
        apply_action(&mut s, action)?
    };
    hide_overlay(&app);
    let _ = app.emit_to("main", "capture-state", snap);
    refresh_overlay(&app);
    Ok(())
}

pub(super) fn retire_for_restart(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    let snap = {
        let mut s = state.session.lock().unwrap();
        if s.hwnd == 0 {
            return;
        }
        changed_snapshot(&mut s, "searching", "正在重新启动识别模型")
    };
    hide_overlay(app);
    let _ = app.emit_to("main", "capture-state", snap);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(index: usize, cell: &str) -> Action {
        Action::Label {
            index,
            cell: cell.into(),
        }
    }

    // Run both stabilization reads from pixels, using the same round's reader.
    // Replaying a cloned Analysis would hide stale raster samples.
    fn read_watergun(s: &mut Session, frame: &RgbaImage) -> CaptureState {
        let hud = ocr::Hud {
            remaining: Some(36),
            counts: [Some(1), Some(5), Some(2)],
            ..Default::default()
        };
        let mut snap = s
            .latest
            .clone()
            .unwrap_or_else(|| changed_snapshot(s, "searching", ""));
        for _ in 0..2 {
            let (mut board, partial) = {
                let mut reader = s.recognizer.lock().unwrap();
                let content = reader.locate_content(frame).unwrap();
                let board = reader.analyze_completed_in_content(
                    frame,
                    content,
                    None,
                    hud.remaining,
                    hud.counts,
                );
                let partial = reader.resolve_partial(frame, &board, Some(content), hud.counts);
                (board, partial)
            };
            assert!(board.present && partial.placements.is_empty());
            update_card_items(s, &board.shapes, hud.counts, board.finish);
            let resolved =
                partial.complete && project_partial_board(&board.cells, &s.items, &[]).is_some();
            let mut placed = Vec::new();
            let mut review = None;
            let resolved = reconcile(
                s,
                &mut board,
                hud.remaining,
                &mut placed,
                &mut review,
                resolved,
            );
            let (status, _) = assess_observation(
                s,
                &board,
                &hud,
                &placed,
                resolved,
                review.as_ref(),
                frame.dimensions(),
                now_ms(),
            );
            snap.status = status.into();
            snap.board = board.board.map(Rect::from);
            snap.cells = board.cells;
            snap.completed_objects = board.completed_objects;
            snap.items = s.items.clone();
            snap.remaining = hud.remaining;
            snap.partial_placements = placed;
            snap.review = review;
            if snap.can_solve() {
                s.recovery.remember(&snap, hud.counts);
            }
            snap.recovery = s.recovery.view();
            s.latest = Some(snap.clone());
        }
        snap
    }

    #[test]
    fn reverting_an_empty_correction_restores_the_whole_item() {
        // Anong0u0, PR #1: after editing tile 24 the other five tiles used
        // to stay uncertain, even after reverting the edit on the next read.
        let frame = image::open("tests/fixtures/vision-full-watergun.png")
            .unwrap()
            .into_rgba8();
        let mut s = Session::default();
        let initial = read_watergun(&mut s, &frame);
        let mut expected = vec!["unknown"; 45];
        for i in [11, 15, 29] {
            expected[i] = "empty";
        }
        for i in [24, 25, 33, 34, 42, 43] {
            expected[i] = "completed";
        }
        assert_eq!(initial.cells, expected);
        assert_eq!(initial.completed_objects.len(), 1);
        let projection = initial.projection().unwrap();
        assert_eq!(projection.0, expected);
        assert_eq!(
            projection
                .1
                .iter()
                .map(|it| it.remaining_count)
                .collect::<Vec<_>>(),
            [1, 5, 2]
        );

        for restore in [Action::Undo, label(24, "completed")] {
            let undo = matches!(restore, Action::Undo);
            let request = apply_action(&mut s, label(24, "empty")).unwrap();
            assert!(request.refreshing && !request.can_solve());
            let wrong = read_watergun(&mut s, &frame);
            assert_eq!(wrong.cells[24], "empty");
            assert!(wrong.completed_objects.is_empty() && wrong.recovery.can_undo);
            assert_ne!(wrong.projection().unwrap(), projection);

            apply_action(&mut s, restore).unwrap();
            let restored = read_watergun(&mut s, &frame);
            assert_eq!(restored.status, "ready");
            assert_eq!(restored.cells, expected);
            assert_eq!(restored.completed_objects, initial.completed_objects);
            assert_eq!(restored.projection().unwrap(), projection);
            assert_eq!(restored.round_epoch, initial.round_epoch);
            assert_eq!(restored.recovery.marks.is_empty(), undo);
        }
    }

    #[test]
    fn invalid_labels_and_inconsistent_reveal_counts_cannot_produce_a_solution() {
        let mut s = Session::default();
        assert!(apply_action(&mut s, label(15, "item0")).is_err());
        let frame = image::open("tests/fixtures/vision-full-watergun.png")
            .unwrap()
            .into_rgba8();
        read_watergun(&mut s, &frame);
        assert!(apply_action(&mut s, label(45, "empty")).is_err());
        assert!(apply_action(&mut s, label(15, "invalid")).is_err());
        assert!(!s.recovery.view().can_undo);

        // A covered tile may be mislabeled by the reader. Only the next
        // independent count can authorize a change to the revealed area.
        apply_action(&mut s, label(0, "empty")).unwrap();
        let conflict = read_watergun(&mut s, &frame);
        assert!(!conflict.can_solve() && conflict.projection().is_none());
        assert!(conflict.recovery.notice.contains("剩余格数"));
        let previous = Arc::clone(&s.recognizer);
        apply_action(&mut s, Action::Reanalyze).unwrap();
        assert!(!Arc::ptr_eq(&s.recognizer, &previous));
        assert!(!read_watergun(&mut s, &frame).can_solve());
        clear_round(&mut s);
        assert!(!s.recovery.view().can_undo && s.recovery.view().marks.is_empty());
        assert_eq!(read_watergun(&mut s, &frame).status, "ready");
    }

    #[test]
    fn corrected_cells_discard_conflicting_object_and_candidate_metadata() {
        let frame = image::open("tests/fixtures/vision-other-items.png")
            .unwrap()
            .into_rgba8();
        let mut s = Session::default();
        let counts = [Some(1), Some(4), Some(1)];
        let read = |s: &Session| {
            s.recognizer
                .lock()
                .unwrap()
                .analyze_snapshot(&frame, None, Some(25), counts)
        };
        let initial = read(&s);
        update_card_items(&mut s, &initial.shapes, counts, initial.finish);
        let mut snap = changed_snapshot(&mut s, "uncertain", "");
        snap.board = initial.board.map(Rect::from);
        snap.cells = initial.cells;
        s.latest = Some(snap);
        apply_action(&mut s, label(1, "empty")).unwrap();
        apply_action(&mut s, label(13, "item2")).unwrap();
        let mut board = read(&s);
        // A typed fragment need not yield a unique footprint on this image.
        // Seed the stale geometric suggestion to exercise its removal too.
        assert_eq!(board.cells[13], "item0");
        board
            .candidate_constraints
            .push(vision::PlacementConstraint {
                anchor: 13,
                item_index: 0,
                placements: vec![vision::GridPlacement {
                    x: 3,
                    y: 0,
                    width: 3,
                    height: 2,
                }],
            });
        let mut review = None;
        assert!(!reconcile(
            &mut s,
            &mut board,
            Some(25),
            &mut vec![],
            &mut review,
            false
        ));
        assert_eq!(board.cells[1], "empty");
        assert!(!board.completed_objects.iter().any(|o| o.x == 1 && o.y == 0));
        assert!(board.candidate_constraints.is_empty());
        assert_eq!(review.unwrap().input.unwrap().cells[13], "item2");

        // A fragment cannot replace a measured, completed silhouette.
        apply_action(&mut s, label(1, "item2")).unwrap();
        let mut board = read(&s);
        reconcile(&mut s, &mut board, Some(25), &mut vec![], &mut None, false);
        assert_eq!(board.cells[1], "completed");
        assert_eq!(board.completed_objects, initial.completed_objects);
    }

    #[test]
    fn changing_a_different_card_cannot_clear_a_pin_or_freeze_its_own_count() {
        let mut s = Session::default();
        let shapes = [[3, 1], [4, 1], [2, 4]];
        let raw = [Some(1), Some(2), Some(1)];
        update_card_items(&mut s, &shapes, raw, [false; 3]);
        let mut corrected = s.items.clone();
        corrected[0].remaining_count = 2;
        edit_cards(&mut s, &corrected);
        let changed = [Some(1), Some(1), Some(1)];
        update_card_items(&mut s, &shapes, changed, [false; 3]);
        assert_eq!(s.items[0].remaining_count, 2);
        assert_eq!(s.items[1].remaining_count, 1);
        assert_eq!(s.recovery.view().edited_items, vec![0]);
        let snap = changed_snapshot(&mut s, "ready", "ok");
        s.recovery.remember(&snap, changed);
        let mut cells = vec!["unknown".into(); 45];
        cells[..4].fill("completed".into());
        s.recovery.follow_counts(&mut s.items, changed, &cells);
        assert_eq!(s.items[0].remaining_count, 2);
        let mut solved = snap;
        solved.cells = cells.clone();
        s.recovery.remember(&solved, [Some(2), Some(1), Some(1)]);
        cells[4..7].fill("completed".into());
        s.recovery.follow_counts(&mut s.items, changed, &cells);
        assert_eq!(s.items[0].remaining_count, 1);
        solved.items = s.items.clone();
        solved.cells = cells;
        s.recovery.remember(&solved, changed);
        assert!(!s.recovery.card_edits());
    }

    #[test]
    fn explicit_retry_rechecks_wrong_low_count_with_two_matching_observations() {
        let frame = image::open("tests/fixtures/vision-phones-completed.png")
            .unwrap()
            .into_rgba8();
        let mut s = Session::default();
        s.profile.update_mode = UpdateMode::Auto;
        s.round = Some("1".into());
        s.remaining = Some(12);
        let hud = ocr::Hud {
            remaining: Some(13),
            round: s.round.clone(),
            counts: [Some(0), Some(1), Some(1)],
            ..Default::default()
        };
        let board = s.recognizer.lock().unwrap().analyze_completed_snapshot(
            &frame,
            None,
            hud.remaining,
            hud.counts,
        );
        update_card_items(&mut s, &board.shapes, hud.counts, board.finish);
        let read = |s: &mut Session| {
            assess_observation(
                s,
                &board,
                &hud,
                &[],
                true,
                None,
                frame.dimensions(),
                now_ms(),
            )
            .0
        };
        assert_eq!(read(&mut s), "uncertain");
        assert_eq!(read(&mut s), "uncertain");
        let request = apply_action(&mut s, Action::Retry).unwrap();
        assert!(request.refreshing && request.update_mode == UpdateMode::Auto);
        assert_eq!(read(&mut s), "uncertain");
        assert_eq!(s.remaining, Some(12));
        assert_eq!(read(&mut s), "ready");
        assert_eq!(s.remaining, Some(13));
        assert_eq!(s.round_epoch, 0);
    }

    #[test]
    fn completion_retires_a_manual_box_even_when_another_edit_is_undone() {
        let mut s = Session::default();
        let mut snap = changed_snapshot(&mut s, "ready", "ok");
        let p = BoxOnBoard {
            item_index: 0,
            x: 0,
            y: 0,
            width: 2,
            height: 1,
        };
        s.recovery.edits.fixed.push(p);
        let mut edited = s.recovery.edits.clone();
        edited.labels.insert(9, "empty".into());
        s.recovery.commit(edited);
        snap.cells[..2].fill("completed".into());
        s.recovery.remember(&snap, [Some(1); 3]);
        assert_eq!(s.recovery.view().marks, vec![9]);
        apply_action(&mut s, Action::Undo).unwrap();
        assert!(s.recovery.view().marks.is_empty());
    }

    fn parameter_action(input: serde_json::Value) -> Action {
        serde_json::from_value(input).unwrap()
    }

    fn captured(s: &mut Session, n: usize) -> CaptureState {
        let mut snap = changed_snapshot(s, "ready", "ok");
        snap.captured_at_ms = Some(123);
        snap.board = Some(Rect::from([0.1, 0.1, 0.8, 0.6]));
        snap.remaining = Some(n as u32);
        snap.cells = vec!["empty".into(); 45];
        snap.cells[..n].fill("unknown".into());
        s.latest = Some(snap.clone());
        snap
    }


    #[test]
    fn unread_artwork_advances_only_an_independently_corroborated_cover_mask() {
        let mut s = Session::default();
        let snap = captured(&mut s, 44);
        apply_action(&mut s, parameter_action(serde_json::json!({"kind":"parameters","remaining":44}))).unwrap();
        let mut raw = s.recognizer.lock().unwrap().missing_content();
        raw.cells = snap.cells;
        raw.cells[43] = "uncertain".into();
        let tracking = s.recovery.tracking().unwrap();
        assert_eq!(tracking.observed_count(&raw,Some(43)),None);
        raw.present = true;
        raw.board = Some([0.1,0.1,0.8,0.6]);
        assert_eq!(tracking.observed_count(&raw,Some(44)),None);
        assert_eq!(tracking.observed_count(&raw,None),None);
        raw.manual_cover_mismatch = true;
        assert_eq!(tracking.observed_count(&raw,Some(43)),None);
        raw.manual_cover_mismatch = false;
        assert_eq!(tracking.observed_count(&raw,Some(43)),Some(43));
        s.recovery.remember_visibility(&raw.cells,Some(43));
        let next = s.recovery.tracking().unwrap();
        assert_eq!(next.hint(),43);
        raw.cells.swap(41,43);
        assert_eq!(next.observed_count(&raw,Some(43)),None);
        assert!(!s.recovery.verify_count(&raw.cells,Some(43)));
        raw.cells.swap(41,43);
        raw.cells[42] = "empty".into();
        assert_eq!(next.observed_count(&raw,Some(42)),Some(42));
        assert!(s.recovery.trusted.is_empty());
    }

    #[test]
    fn a_contradictory_model_preview_cannot_replace_an_editable_observation() {
        let mut s = Session::default();
        let snap=captured(&mut s,44);
        s.confirmed=true;
        s.items=vec![ItemSpec{width:2,height:1,remaining_count:1};3];
        let mut raw=s.recognizer.lock().unwrap().missing_content();
        raw.cells=snap.cells;
        raw.cells[44]="uncertain".into();
        raw.present=true;
        raw.board=Some([0.1,0.1,0.8,0.6]);
        let mut review=Some(BoardReview {
            reason:"cover_count_mismatch".into(), cells:vec!["uncertain".into();45],
            unread:vec![], rejected:vec![], placed:vec![], tentative:vec![],input:None,
        });
        let mut boxes=Vec::new();
        assert!(!reconcile(&mut s,&mut raw,Some(43),&mut boxes,&mut review,false));
        assert!(review.is_some());
        assert!(!reconcile(&mut s,&mut raw,Some(44),&mut boxes,&mut review,false));
        assert!(review.is_none());
        assert_eq!(raw.cells[44],"uncertain");
        apply_action(&mut s,label(44,"empty")).unwrap();
        assert!(reconcile(&mut s,&mut raw,Some(44),&mut boxes,&mut review,false));
        assert_eq!(raw.cells[44],"empty");
        assert!(boxes.is_empty() && review.is_none());
    }

    #[test]
    fn manual_remaining_follows_actual_covers_not_frames_or_a_stuck_digit() {
        let mut s = Session::default();
        let mut snap = captured(&mut s, 37);
        s.latest.as_mut().unwrap().remaining = Some(31);
        s.remaining = Some(31);
        let edit = parameter_action(serde_json::json!({"kind":"parameters","remaining":37}));
        let pending = apply_action(&mut s, edit).unwrap();
        assert!(pending.refreshing && !pending.can_solve() && pending.recovery.tracking_remaining);
        assert_eq!(s.remaining, None);
        for n in [37, 37, 36, 36, 33, 32, 1, 0] {
            let track = s.recovery.tracking().unwrap();
            snap.cells[n..].fill("empty".into());
            let mut hud = ocr::Hud { remaining: Some(31), ..Default::default() };
            s.recovery.apply_header(&mut hud, false);
            let prediction = serde_json::json!({"cells":snap.cells});
            let value = track.model_count(&prediction);
            assert_eq!(value, Some(n as u32));
            assert_eq!(track.native_count(&snap.cells), value);
            assert!(s.recovery.verify_count(&snap.cells, value));
            snap.remaining = value;
            s.recovery.remember(&snap, [None; 3]);
            assert_eq!(s.recovery.tracking().unwrap().hint(), n as u32);
        }
        apply_action(&mut s, Action::Undo).unwrap();
        assert!(!s.recovery.view().tracking_remaining);
    }

    #[test]
    fn missing_digits_allow_explicit_baseline_but_not_an_occlusion_or_cover_swap() {
        let mut s = Session::default();
        let mut snap = captured(&mut s, 37);
        s.latest.as_mut().unwrap().board = None;
        apply_action(&mut s, parameter_action(serde_json::json!({"kind":"parameters","remaining":37}))).unwrap();
        let mut hud = ocr::Hud { error: Some("missing".into()), fraction_pending: true, ..Default::default() };
        s.recovery.apply_header(&mut hud, true);
        assert!(hud.error.is_some(), "paired geometry still needs the round");
        hud.round = Some("4".into());
        s.recovery.apply_header(&mut hud, true);
        assert!(hud.error.is_none());
        assert!(!s.recovery.verify_count(&snap.cells, Some(36)));
        assert!(!s.recovery.verify_count(&vec!["unknown".into(); 45], Some(45)));
        s.recovery.remember(&snap, [None; 3]);
        let track = s.recovery.tracking().unwrap();
        snap.cells[0] = "blocked".into();
        assert!(track.model_count(&serde_json::json!({"cells":snap.cells})).is_none());
        snap.cells[0] = "empty".into();
        snap.cells[38] = "unknown".into();
        assert!(track.native_count(&snap.cells).is_none());
        assert!(!s.recovery.verify_count(&snap.cells, Some(37)));
        assert_eq!(s.recovery.tracking().unwrap().hint(), 37);
    }

    #[test]
    fn undoing_another_edit_does_not_rewind_progress_and_reliable_ocr_takes_over() {
        let mut s = Session::default();
        let mut snap = captured(&mut s, 37);
        apply_action(&mut s, parameter_action(serde_json::json!({"kind":"parameters","remaining":37}))).unwrap();
        apply_action(&mut s, parameter_action(serde_json::json!({"kind":"parameters","round":"5"}))).unwrap();
        for n in [36, 36, 36] {
            snap.cells[n..].fill("empty".into());
            snap.remaining = Some(n as u32);
            s.recovery.raw_remaining = snap.remaining;
            s.recovery.remember(&snap, [None; 3]);
        }
        apply_action(&mut s, Action::Undo).unwrap();
        assert_eq!(s.recovery.tracking().unwrap().hint(), 36);
        snap.cells[35] = "empty".into();
        snap.remaining = Some(35);
        s.recovery.raw_remaining = Some(35);
        s.recovery.remember(&snap, [None; 3]);
        assert!(!s.recovery.view().tracking_remaining);
        assert!(!s.recovery.view().can_undo);
    }

    #[test]
    fn correcting_a_round_preserves_edits_but_a_real_new_round_clears_them() {
        let mut s = Session::default();
        captured(&mut s, 37);
        s.recovery.raw_round = Some("7".into());
        s.round = Some("7".into());
        apply_action(&mut s, parameter_action(serde_json::json!({
            "kind":"parameters","remaining":37,"round":"12",
            "finish":[{"index":0,"value":true},{"index":1,"value":false,"count":2}]
        }))).unwrap();
        let mut a = s.recognizer.lock().unwrap().missing_content();
        a.finish = [false, true, false];
        a.shapes = vec![[1,2];3];
        let counts = [Some(4), None, Some(1)];
        s.recovery.corrected_finish(&mut a, counts);
        update_card_items(&mut s, &a.shapes, counts, a.finish);
        assert_eq!(a.finish, [true, false, false]);
        assert_eq!(s.items.iter().map(|it|it.remaining_count).collect::<Vec<_>>(), [0,2,1]);
        assert_eq!(s.recovery.view().finish_overrides, [Some(true),Some(false),None]);
        for (reading, expected) in [("7", "12"), ("12", "12"), ("13", "13"), ("13", "13")] {
            let mut hud = ocr::Hud { round: Some(reading.into()), ..Default::default() };
            s.recovery.apply_header(&mut hud, false);
            assert_eq!(hud.round.as_deref(), Some(expected));
            observe_round(&mut s, hud.round);
        }
        assert_eq!(s.round_epoch, 1);
        assert_eq!(s.round.as_deref(), Some("13"));
        assert!(!s.recovery.view().manual_round && !s.recovery.view().tracking_remaining);
        assert_eq!(s.recovery.view().finish_overrides, [None;3]);
    }

    #[test]
    fn unfinished_correction_requires_new_evidence_before_the_item_can_finish() {
        let mut s = Session::default();
        let mut snap = captured(&mut s, 37);
        apply_action(&mut s, parameter_action(serde_json::json!({
            "kind":"parameters","finish":[{"index":0,"value":false,"count":1}]
        }))).unwrap();
        let mut a = s.recognizer.lock().unwrap().missing_content();
        a.shapes = vec![[1,2];3];
        a.finish[0] = true;
        a.cells = snap.cells.clone();
        a.cells[42..].fill("completed".into());
        let mut counts = [Some(0), Some(1), Some(1)];
        s.recovery.corrected_finish(&mut a, counts);
        update_card_items(&mut s, &a.shapes, counts, a.finish);
        s.recovery.follow_counts(&mut s.items, counts, &a.cells);
        assert!(!a.finish[0]);
        assert_eq!(s.items[0].remaining_count, 1);
        snap.cells = a.cells.clone();
        snap.items = s.items.clone();
        counts[0] = Some(1);
        s.recovery.remember(&snap, counts);
        assert_eq!(s.recovery.view().finish_overrides[0], Some(false));
        a.finish[0] = true;
        a.cells[40..42].fill("completed".into());
        counts[0] = None;
        s.recovery.corrected_finish(&mut a, counts);
        assert!(a.finish[0]);
        snap.finish = a.finish;
        snap.items[0].remaining_count = 0;
        s.recovery.remember(&snap, counts);
        assert!(!s.recovery.card_edits());
    }

    #[test]
    fn parameter_validation_is_atomic_and_auto_is_per_field() {
        let mut s = Session::default();
        captured(&mut s, 45);
        for invalid in [
            serde_json::json!({"kind":"parameters","remaining":46}),
            serde_json::json!({"kind":"parameters","round":"0"}),
            serde_json::json!({"kind":"parameters","round":"10000"}),
            serde_json::json!({"kind":"parameters","remaining":0,"auto_remaining":true}),
            serde_json::json!({"kind":"parameters","remaining":45,"finish":[{"index":3,"value":true}]}),
            serde_json::json!({"kind":"parameters","round":"1","finish":[{"index":0,"value":false,"count":0}]}),
        ] {
            assert!(apply_action(&mut s, parameter_action(invalid)).is_err());
            assert!(!s.recovery.view().can_undo);
        }
        for n in [0,45] {
            apply_action(&mut s, parameter_action(serde_json::json!({
                "kind":"parameters","remaining":n,"round":"9999","finish":[{"index":0,"value":false,"count":7}]
            }))).unwrap();
            assert_eq!(s.recovery.tracking().unwrap().hint(),n);
            apply_action(&mut s, parameter_action(serde_json::json!({"kind":"parameters","auto_remaining":true}))).unwrap();
            assert!(s.recovery.tracking().is_none() && s.recovery.view().manual_round);
            assert_eq!(s.recovery.view().finish_overrides[0], Some(false));
            apply_action(&mut s, parameter_action(serde_json::json!({
                "kind":"parameters","auto_round":true,"finish":[{"index":0,"value":null}]
            }))).unwrap();
            assert!(!s.recovery.card_edits() && !s.recovery.view().manual_round);
        }
    }
}

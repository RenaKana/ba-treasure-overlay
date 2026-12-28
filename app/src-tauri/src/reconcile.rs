//! Project only the current frame. A known item consumes one copy iff its
//! whole footprint is reserved. A type-only observation instead goes to the
//! exact solver as a hit; unknown artwork never becomes a confirmed empty.
use super::*;
use crate::board_review::ReviewInput;

fn supports(p: &BoxOnBoard, cells: &[String], items: &[ItemSpec]) -> bool {
    if !fits(p, items) {
        return false;
    }
    let label = format!("item{}", p.item_index);
    indices(p).all(|i| matches!(cells[i].as_str(), "unknown" | "uncertain") || cells[i] == label)
        && indices(p).any(|i| fragment(&cells[i]))
}

fn conflict(t: &mut Tracker, why: &str, review: &mut Option<BoardReview>) -> bool {
    t.notice = why.into();
    if let Some(r) = review {
        r.input = None;
    }
    false
}

// Proof from the detector (or a checked review) precedes player constraints.
// In particular, an edit is never evidence for paired-window fraction OCR.
pub(crate) fn reconcile(
    s: &mut Session,
    a: &mut vision::Analysis,
    remaining: Option<u32>,
    placed: &mut Vec<BoxOnBoard>,
    review: &mut Option<BoardReview>,
    resolved: bool,
) -> bool {
    let t = &mut s.recovery;
    t.notice.clear();
    let e = &t.edits;
    // A model preview with a contradictory cover count is not an editable
    // board. If native visibility agrees with the counter, keep its observed
    // cells (including unresolved fragments), not an incompatible proposal.
    if remaining.is_some() && a.observed_covers() == remaining
        && review.as_ref().is_some_and(|r| r.reason == "cover_count_mismatch")
    {
        *review = None;
    }
    let manual = !e.fixed.is_empty() || !e.labels.is_empty() || !e.rejected.is_empty();
    if !manual && (resolved || t.trusted.is_empty()) {
        return resolved;
    }
    if s.pending_round.is_some()
        || s.full_cover_reads != 0
        || !s.confirmed
        || a.board.is_none()
        || remaining.is_none()
    {
        if manual {
            t.notice = "识别暂时中断，已保留本轮校正".into();
        }
        return resolved;
    }
    let model_review = review.as_ref().filter(|_| !resolved);
    if let Some(r) = model_review {
        if r.input.is_none() && !(manual && r.reason == "cover_count_mismatch" && a.present) {
            if manual {
                t.notice = "识别暂时中断，已保留本轮校正".into();
            }
            return false;
        }
    } else if !a.present || (!resolved && !manual) {
        return resolved;
    }

    let mut cells = model_review.map_or_else(|| a.cells.clone(), |r| r.cells.clone());
    if cells.len() != 45 {
        return false;
    }
    let count = |cs: &[String]| cs.iter().filter(|c| c.as_str() == "unknown").count() as u32;
    let before = count(&cells);
    for (&i, label) in &e.labels {
        // A subsequent real reveal supersedes a 'covered' correction. A
        // completed grey item also retires any earlier fragment annotation.
        if cells[i] == "completed" && fragment(label) {
            continue;
        }
        if label == "unknown"
            && cells[i] != "unknown"
            && Some(before) == remaining
            && s.remaining
                .zip(remaining)
                .is_some_and(|(old, new)| new < old)
        {
            continue;
        }
        cells[i] = label.clone();
    }
    if Some(count(&cells)) != remaining {
        return conflict(t, "校正后的翻格数与剩余格数不一致", review);
    }

    let mut solid = Vec::new();
    let mut tentative = Vec::new();
    for p in &e.fixed {
        if indices(p).all(|i| cells[i] == "completed") {
            continue;
        }
        if !supports(p, &cells, &s.items) {
            return conflict(t, "手动占格与当前画面冲突，请调整或恢复自动", review);
        }
        solid.push(p.clone());
    }
    let current = model_review.map_or(placed.as_slice(), |r| r.placed.as_slice());
    // The current verified model beats history; history beats a guess.
    // In all three cases new empty cells, card changes, completion, vetoes,
    // typed fragments and manual footprints can disqualify a rectangle.
    let eligible = |p: &BoxOnBoard| !e.rejected.contains(p) && supports(p, &cells, &s.items);
    for p in current.iter().chain(t.trusted.iter().filter(|_| !resolved)) {
        if eligible(p)
            && !solid.iter().any(|b| overlaps(b, p))
            && solid
                .iter()
                .filter(|b| b.item_index == p.item_index)
                .count()
                < s.items[p.item_index].remaining_count as usize
        {
            solid.push(p.clone());
        }
    }
    if let Some(r) = model_review {
        for p in &r.tentative {
            if eligible(p)
                && !solid.iter().chain(&tentative).any(|b| overlaps(b, p))
                && !indices(p).any(|i| e.labels.contains_key(&i))
                && solid
                    .iter()
                    .chain(&tentative)
                    .filter(|b| b.item_index == p.item_index)
                    .count()
                    < s.items[p.item_index].remaining_count as usize
            {
                tentative.push(p.clone());
            }
        }
    }
    let all: Vec<_> = solid.iter().chain(&tentative).cloned().collect();
    let mut input_cells = cells.clone();
    let mut unread = Vec::new();
    let mut rejected = Vec::new();
    let mut hits = Vec::new();
    for (i, c) in cells.iter().enumerate() {
        if !fragment(c) || solid.iter().any(|p| contains(p, i)) {
            continue;
        }
        if tentative.iter().any(|p| contains(p, i)) {
            rejected.push(i);
            continue;
        }
        if c == "uncertain" {
            unread.push(i);
        } else {
            hits.push(i);
        }
        input_cells[i] = "unknown".into();
    }
    let Some((mut projected, items)) = project_partial_board(&input_cells, &s.items, &all) else {
        return conflict(t, "物品占格与剩余件数冲突", review);
    };
    for &i in &hits {
        projected[i] = cells[i].clone();
    }
    a.cells = cells.clone();
    a.candidate_constraints.clear();
    a.completed_objects.retain(|o| {
        (o.y..o.y + o.height).all(|r| (o.x..o.x + o.width).all(|c| cells[r * 9 + c] == "completed"))
    });
    *placed = solid.clone();
    // Keep the geometry, but do not turn a still-unplaced observation into
    // a full-confidence recommendation. A rejected guess cannot re-enter.
    if !tentative.is_empty() || !unread.is_empty() || !hits.is_empty() {
        t.notice = "尚未确定完整占格，显示参考概率".into();
        *review = Some(BoardReview {
            reason: "local_review".into(),
            cells,
            unread,
            rejected,
            placed: solid,
            tentative,
            input: Some(ReviewInput {
                cells: projected,
                items,
                placements: all,
            }),
        });
        return false;
    }
    if manual {
        t.notice = "本轮校正已应用".into();
    }
    *review = None;
    a.present = true;
    true
}

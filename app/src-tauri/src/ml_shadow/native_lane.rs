//! The partial matcher is a fallback, never a speculative parallel job.
//! Run it outside the session lock, on the same pixels the model saw.
use crate::{
    project_partial_board,
    vision::{
        partial::{Placement, Recognition},
        Analysis,
    },
    BoardReview, InferredPlacement,
};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct Output {
    status: String,
    cells: Vec<String>,
    placements: Vec<[usize; 5]>,
}

// Keep real cover cells intact, even inside the footprint of a located item.
pub fn primary(
    raw: &Analysis,
    result: Option<&Value>,
    counts: [Option<u32>; 3],
    remaining: Option<u32>,
) -> Option<(Analysis, Recognition)> {
    let o: Output = serde_json::from_value(result?.clone()).ok()?;
    if o.status != "confirmed"
        || raw.board.is_none()
        || o.cells.len() != 45
        || remaining != Some(o.cells.iter().filter(|s| s.as_str() == "unknown").count() as u32)
        || raw.shapes.len() != 3
    {
        return None;
    }
    let items: Vec<_> = raw
        .shapes
        .iter()
        .zip(counts)
        .map(|(shape, n)| crate::ItemSpec {
            width: shape[0],
            height: shape[1],
            remaining_count: n.map_or(-1, |v| v as i32),
        })
        .collect();
    let mut a = raw.clone();
    a.cells = o
        .cells
        .into_iter()
        .map(|s| {
            if s == "fragment" {
                "uncertain".to_string()
            } else {
                s
            }
        })
        .collect();
    let projected: Vec<_> = o
        .placements
        .iter()
        .map(|&[item_index, x, y, width, height]| InferredPlacement {
            item_index,
            x,
            y,
            width,
            height,
        })
        .collect();
    project_partial_board(&a.cells, &items, &projected)?;
    a.present = true;
    a.candidate_constraints.clear();
    a.completed_objects.retain(|r| {
        (r.y..r.y + r.height)
            .all(|y| (r.x..r.x + r.width).all(|x| a.cells[y * 9 + x] == "completed"))
    });
    let placements = o
        .placements
        .into_iter()
        .map(|[item_index, x, y, width, height]| Placement {
            item_index,
            x,
            y,
            width,
            height,
        })
        .collect();
    Some((
        a,
        Recognition {
            complete: true,
            placements,
            message: "模型已确认".into(),
        },
    ))
}

/// A model plan that can reserve its items belongs to the solver, even
/// when the placement is provisional. An all-unread plan may still gain
/// a position from the native reader.
pub fn needs_fallback(review: Option<&BoardReview>) -> bool {
    review.is_none_or(|r| {
        r.input
            .as_ref()
            .is_none_or(|i| i.placements.is_empty() && !r.unread.is_empty())
    })
}

#[derive(Default)]
pub struct Lane {
    pub(crate) confirmation: super::Confirmation,
    pub prediction: Option<Value>,
    pub used_fallback: bool,
}

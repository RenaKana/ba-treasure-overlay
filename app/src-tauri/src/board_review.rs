//! A per-frame solve may assume the model's proposed footprints. It must
//! never write that assumption back to the pixel tracker or HUD.
use super::{project_partial_board, CaptureState, InferredPlacement, ItemSpec};
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct ReviewInput {
    pub cells: Vec<String>,
    pub items: Vec<ItemSpec>,
    pub placements: Vec<InferredPlacement>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct BoardReview {
    pub reason: String,
    pub cells: Vec<String>,
    pub unread: Vec<usize>,
    pub rejected: Vec<usize>,
    pub placed: Vec<InferredPlacement>,
    pub tentative: Vec<InferredPlacement>,
    pub input: Option<ReviewInput>,
}

impl CaptureState {
    pub fn provisional(&self) -> bool {
        matches!(self.status.as_str(), "uncertain" | "waiting_item")
            && self.review.as_ref().is_some_and(|r| r.input.is_some())
    }

    pub fn can_solve(&self) -> bool {
        self.status == "ready" || self.provisional()
    }

    pub fn drawing_placements(&self) -> &[InferredPlacement] {
        if self.status != "ready" {
            if let Some(r) = &self.review {
                return r.input.as_ref().map_or(&r.placed, |input| &input.placements);
            }
        }
        &self.partial_placements
    }

    pub fn projection(&self) -> Option<(Vec<String>, Vec<ItemSpec>)> {
        if self.status == "ready" {
            return project_partial_board(&self.cells, &self.items, &self.partial_placements);
        }
        let input = self.review.as_ref()?.input.as_ref()?;
        Some((input.cells.clone(), input.items.clone()))
    }
}

impl BoardReview {
    pub fn from_model(
        prediction: &serde_json::Value,
        items: &[ItemSpec],
        remaining: Option<u32>,
    ) -> Option<Self> {
        #[derive(serde::Deserialize, Default)]
        struct Marks {
            unread: Vec<usize>,
            rejected: Vec<usize>,
            placed: Vec<InferredPlacement>,
            tentative: Vec<InferredPlacement>,
        }
        #[derive(serde::Deserialize)]
        struct Prediction {
            cells: Vec<String>,
            reason: Option<String>,
            placements: Vec<InferredPlacement>,
            #[serde(default)]
            preview: Marks,
        }
        let Prediction {
            mut cells,
            reason,
            placements,
            mut preview,
        } = serde_json::from_value(prediction.clone()).ok()?;
        if cells.len() != 45 {
            return None;
        }
        // A model decision can also be vetoed by the desktop projection.
        if reason.is_none() {
            preview.tentative = placements;
            preview.rejected = (0..45).filter(|&i| cells[i] == "fragment").collect();
        }
        let reason = reason.unwrap_or_else(|| "projection".into());
        let Marks {
            mut unread,
            rejected,
            placed,
            tentative,
        } = preview;
        if unread.iter().chain(&rejected).any(|&i| i >= 45)
            || placed.iter().chain(&tentative).any(|p| {
                p.item_index >= 3
                    || p.x >= 9
                    || p.y >= 5
                    || p.width == 0
                    || p.height == 0
                    || p.width > 9 - p.x
                    || p.height > 5 - p.y
            })
        {
            return None;
        }
        for (i, cell) in cells.iter_mut().enumerate() {
            match cell.as_str() {
                "unknown" | "empty" | "completed" => (),
                "fragment" | "blocked" => {
                    if !rejected.contains(&i)
                        && !unread.contains(&i)
                        && !placed.iter().any(|p| {
                            (p.x..p.x + p.width).contains(&(i % 9))
                                && (p.y..p.y + p.height).contains(&(i / 9))
                        })
                    {
                        unread.push(i);
                    }
                    *cell = "uncertain".into();
                }
                _ => return None,
            }
        }
        // Violet is a visual warning, not a second solver policy. Reserve
        // every proposed rectangle just like a verified one. Only orange
        // observations without a placement remain unconstrained.
        let mut input = None;
        if remaining == Some(cells.iter().filter(|c| c.as_str() == "unknown").count() as u32)
            && !matches!(
                reason.as_str(),
                "invalid_hud"
                    | "stale_reference"
                    | "projection"
                    | "incomplete_silhouette"
                    | "cover_count_mismatch"
                    | "fit_timeout"
            )
        {
            let mut relaxed = cells.clone();
            for &i in &unread {
                relaxed[i] = "unknown".into();
            }
            let mut placements = placed.clone();
            for p in &tentative {
                if !placements.contains(p) {
                    placements.push(p.clone());
                }
            }
            input = project_partial_board(&relaxed, items, &placements)
                .map(|(cells, items)| ReviewInput { cells, items, placements });
        }
        Some(Self {
            reason,
            cells,
            unread,
            rejected,
            placed,
            tentative,
            input,
        })
    }
}

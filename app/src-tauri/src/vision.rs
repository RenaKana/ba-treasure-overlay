//! Conservative, local-only recognition of the current 9 by 5 treasure board.
//!
//! Embedded references are pixels from the captured game, not solver
//! predictions. Empty tiles require positive evidence of the exposed surface.
//! Unrecognized item fragments stay uncertain.

use image::RgbaImage;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
#[path = "raster.rs"]
mod raster;
#[path = "vision_dynamic.rs"]
mod dynamic;
pub(crate) use dynamic::experiment;
use dynamic::CardTemplate;
#[path = "vision_badges.rs"]
mod badges;
#[path = "anchors.rs"]
mod anchors;
pub(crate) use anchors::Layout;
use anchors::card_rect;
#[path = "bevel.rs"]
mod bevel;
#[path = "phase.rs"]
mod phase;
use badges::read_shapes;
#[path = "cover_reference.rs"]
pub mod cover_reference;
#[path = "vision_grid.rs"]
mod grid;
#[path = "camera.rs"]
mod camera;
#[path = "activity.rs"]
pub(crate) mod activity;
#[path = "vision_initial.rs"]
mod initial;
#[path = "vision_floor.rs"]
mod floor;
#[path = "partial_recognition.rs"]
pub mod partial;
use cover_reference::CoverSample;

pub(crate) const COLS: usize = 9;
pub(crate) const ROWS: usize = 5;
const CELL_COUNT: usize = COLS * ROWS;
const PATCH_SIZE: usize = cover_reference::SAMPLE_SIZE;
// Maximum separator displacement, expressed in normalized tile samples.
const GRID_PHASE_MARGIN: usize = PATCH_SIZE / 16;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GridPlacement {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CompletedObject {
    pub item_index: Option<usize>,
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PlacementConstraint {
    pub anchor: usize,
    pub item_index: usize,
    pub placements: Vec<GridPlacement>,
}

#[derive(Clone)]
pub struct Analysis {
    // Raw observations shared with the partial-item tracker.
    // A repeated "uncertain" label does not imply repeated artwork.
    patches: Arc<[Patch]>,
    // A source-pixel obstruction is not a license to try weaker item
    // matches against a resampled version of the same evidence.
    obstructed: u64,
    panel_rule: Option<[u8; 3]>,
    /// Current-frame full-cover evidence for round reset only. It must not
    /// turn a mismatch against a learned cell into a covered-cell label.
    pub fresh_initial_grid: bool,
    /// Hint only: positive initial-board geometry confirms unopened cells that
    /// the fixed player samples cannot explain. It never changes references.
    pub manual_cover_mismatch: bool,
    pub completed_objects: Vec<CompletedObject>,
    pub candidate_constraints: Vec<PlacementConstraint>,
    pub reference_ready: [bool; 3],
    pub card_fingerprints: [Option<String>; 3],
    pub finish: [bool; 3],
    /// Normalized x, y, width and height in the complete captured frame.
    pub board: Option<[f64; 4]>,
    pub cells: Vec<String>,
    pub present: bool,
    pub message: String,
    /// Observed width/height of each card's small shape mask. Zero means unknown.
    pub shapes: Vec<[u32; 2]>,
}

impl Analysis {
    // Visibility is a separate observation from what an opened tile depicts.
    // An unknown fragment can delay solving without invalidating all covers.
    pub(crate) fn observed_covers(&self) -> Option<u32> {
        (self.present && self.board.is_some() && self.cells.len() == CELL_COUNT
            && self.obstructed == 0 && !self.manual_cover_mismatch)
            .then(|| self.cells.iter().filter(|c| *c == "unknown").count() as u32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Rect {
    fn cell(self, index: usize) -> Self {
        let w = self.w / COLS as f64;
        let h = self.h / ROWS as f64;
        Self {
            x: self.x + (index % COLS) as f64 * w,
            y: self.y + (index / COLS) as f64 * h,
            w,
            h,
        }
    }

    fn normalized(self, frame: &RgbaImage) -> [f64; 4] {
        [
            self.x / frame.width() as f64,
            self.y / frame.height() as f64,
            self.w / frame.width() as f64,
            self.h / frame.height() as f64,
        ]
    }
}

#[derive(Clone)]
struct Patch {
    rgb: Vec<[u8; 3]>,
    average: [f64; 3],
    source_size: Option<[f64; 2]>,
}

impl Patch {
    fn read(frame: &RgbaImage, rect: Rect) -> Self {
        let mut patch = Self::from_rgb(raster::patch(frame, rect));
        patch.source_size = Some([rect.w, rect.h]);
        patch
    }

    fn from_rgb(rgb: Vec<[u8; 3]>) -> Self {
        let mut average = [0.0; 3];
        for y in 3..29 {
            for x in 3..29 {
                for channel in 0..3 {
                    average[channel] += rgb[y * PATCH_SIZE + x][channel] as f64;
                }
            }
        }
        for value in &mut average {
            *value /= 26.0 * 26.0;
        }
        Self {
            rgb,
            average,
            source_size: None,
        }
    }
}

struct References {
    hidden: Vec<Patch>,
    cover_channels: Vec<CoverSignal>,
    selected_cover: Patch,
}

impl References {
    fn load() -> Option<Self> {
        let hidden =
            image::load_from_memory(include_bytes!("../tests/fixtures/vision-hidden-tiles.png"))
                .ok()?
                .to_rgba8();
        let selected_cover = image::load_from_memory(include_bytes!(
            "../tests/fixtures/vision-selected-cover.png"
        ))
        .ok()?
        .to_rgba8();
        let tile_w = hidden.width() as f64 / 5.0;
        let hidden: Vec<_> = (0..5)
            .map(|i| {
                Patch::read(
                    &hidden,
                    Rect {
                        x: i as f64 * tile_w,
                        y: 0.0,
                        w: tile_w,
                        h: hidden.height() as f64,
                    },
                )
            })
            .collect();
        Some(Self {
            selected_cover: Patch::read(
                &selected_cover,
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: selected_cover.width() as f64,
                    h: selected_cover.height() as f64,
                },
            ),
            cover_channels: hidden.iter().flat_map(CoverSignal::channels).collect(),
            hidden,
        })
    }

    fn hidden_error(&self, patch: &Patch) -> Difference {
        let exact = self
            .hidden
            .iter()
            .map(|r| difference(patch, r, 4, 28))
            .min_by(|a, b| a.mean.total_cmp(&b.mean))
            .unwrap_or_default();
        if exact.mean < 15.0 && exact.large_fraction < 0.09 {
            return exact;
        }
        CoverSignal::observed(patch)
            .and_then(|signal| {
                self.cover_channels
                    .iter()
                    .filter_map(|reference| signal.error(reference))
                    .min_by(f64::total_cmp)
            })
            .map_or(exact, |mean| Difference {
                mean,
                medium_fraction: 0.0,
                large_fraction: 0.0,
            })
    }
}

/// One explicit opening image supplies only position-specific cover pixels.
/// The metadata is for validating the live board; it is never published as
/// current inventory or installed into the production recognizer.
pub(crate) struct OpenCoverSeed {
    covers: initial::InitialCovers,
    shapes: Vec<[u32; 2]>,
    counts: [u32; 3],
}

fn opening_surface(
    frame: &RgbaImage,
    viewport: Rect,
    board: Rect,
    geometry: &BoardGeometry,
    shapes: &[[u32; 2]],
    anchors: usize,
    pixels: &[Patch],
    refs: &References,
) -> Option<bool> {
    if anchors != 3
        || shapes.len() != 3
        || !shapes.iter().all(|&[w, h]| {
            w > 0
                && h > 0
                && ((w <= COLS as u32 && h <= ROWS as u32)
                    || (h <= COLS as u32 && w <= ROWS as u32))
        })
        || dynamic::finished_cards(frame, viewport)
            .into_iter()
            .any(|f| f)
        || pixels
            .iter()
            .enumerate()
            .any(|(i, p)| selected_cover_present(frame, board.cell(i), p, refs, viewport.w / 1920.))
    {
        return None;
    }
    if initial::plausible_initial_grid(pixels) {
        return Some(false);
    }
    (geometry.measured && same_sample_rect(board, geometry.rect)
        && ((geometry.complete && initial::shared_surface(pixels))
            || initial::repeated_surface(pixels))).then_some(true)
}

impl OpenCoverSeed {
    pub(crate) fn from_initial(
        frame: &RgbaImage,
        content: [f64; 4],
        remaining: Option<u32>,
        counts: [Option<u32>; 3],
    ) -> Result<Self, String> {
        if remaining != Some(CELL_COUNT as u32) {
            return Err("参考图必须是 45/45 的完整开局".into());
        }
        let [Some(a), Some(b), Some(c)] = counts else {
            return Err("开局图的三张物品数量必须全部可读".into());
        };
        let counts = [a, b, c];
        let viewport = content_rect(frame, content).ok_or("参考图游戏区域无效")?;
        if !round_header(frame, viewport) {
            return Err("参考图没有可验证的寻宝标题".into());
        }
        let geometry = board_geometry(frame, viewport, false);
        let (shapes, anchors) = read_shapes(frame, viewport);
        let occupied: u64 = shapes
            .iter()
            .zip(counts)
            .map(|(&[w, h], n)| u64::from(w) * u64::from(h) * u64::from(n))
            .sum();
        // Same per-slot range as the desktop and solver input contract; a
        // full opening with no Finish cards cannot have a zero count.
        if !counts.iter().all(|n| (1..=7).contains(n)) || occupied > CELL_COUNT as u64 {
            return Err("开局数量和物品占格不符合棋盘容量".into());
        }
        let pixels = (0..CELL_COUNT)
            .map(|i| Patch::read(frame, geometry.rect.cell(i)))
            .collect::<Vec<_>>();
        let refs = References::load().ok_or("本地棋盘图像参考无法解码")?;
        let shared = opening_surface(
            frame,
            viewport,
            geometry.rect,
            &geometry,
            &shapes,
            anchors,
            &pixels,
            &refs,
        )
        .ok_or("参考图未同时确认三张完整物品卡和 45 个未翻盖面")?;
        Ok(Self {
            covers: initial::InitialCovers::from_opening(pixels, shared),
            shapes,
            counts,
        })
    }

    pub(crate) fn locate_content(&self, frame: &RgbaImage) -> Option<[f64; 4]> {
        locate_content_with_covers(frame, Some(&self.covers), &[], false, None)
    }

    /// Return exactly the positions whose present pixels match the opening.
    /// Missing/zero coverage cannot prove identity. Never derive opened-cell
    /// labels from the complement; the ordinary live recognizer does that.
    pub(crate) fn verify_current(
        &self,
        frame: &RgbaImage,
        content: [f64; 4],
        board_override: Option<[f64; 4]>,
        remaining: Option<u32>,
        counts: [Option<u32>; 3],
    ) -> Result<u64, String> {
        let remaining = remaining
            .filter(|n| (1..=CELL_COUNT as u32).contains(n))
            .ok_or("当前没有可核对的剩余盖面数")?;
        let mut completed_area = 0;
        for ((current, opening), &[w, h]) in counts.into_iter().zip(self.counts).zip(&self.shapes) {
            let current = current
                .filter(|n| *n <= opening)
                .ok_or("当前物品数量无法与开局图核对")?;
            completed_area += (opening - current) * w * h;
        }
        // Inventory drops only when an entire object's footprint is exposed.
        if completed_area > CELL_COUNT as u32 - remaining {
            return Err("当前物品数量的减少超过已翻开的格数".into());
        }
        let viewport = content_rect(frame, content).ok_or("当前游戏区域无效")?;
        let (shapes, anchors) = read_shapes(frame, viewport);
        if !round_header(frame, viewport) || anchors != 3 || shapes != self.shapes {
            return Err("当前三张物品卡形状与开局图不符".into());
        }
        let geometry = board_geometry(frame, viewport, self.covers.uses_shared_surface());
        if !geometry.measured {
            return Err("当前帧未独立测得 9×5 格线".into());
        }
        let board = match board_override {
            Some(norm) => manual_board(frame, norm, geometry.rect).ok_or("当前手动棋盘范围无效")?,
            None => geometry.rect,
        };
        let pixels: Vec<_> = (0..CELL_COUNT)
            .map(|i| Patch::read(frame, board.cell(i)))
            .collect();
        let mask = pixels.iter().enumerate().fold(0u64, |m, (i, p)| {
            m | (u64::from(self.covers.matches(i, p)) << i)
        });
        if mask.count_ones() != remaining {
            return Err(format!(
                "开局图逐格匹配 {} 格，当前画面剩余 {remaining} 格",
                mask.count_ones()
            ));
        }
        if !geometry.complete {
            let cells = (0..CELL_COUNT)
                .map(|i| {
                    if mask & (1 << i) != 0 {
                        "unknown"
                    } else {
                        "uncertain"
                    }
                    .to_owned()
                })
                .collect::<Vec<_>>();
            if flat_overlay(&pixels, &cells, None) {
                return Err("当前棋盘被遮挡".into());
            }
        }
        Ok(mask)
    }
}

pub struct Recognizer {
    references: Option<References>,
    initial_covers: initial::InitialCovers,
    printed_run: Option<initial::PrintedRun>,
    manual_covers: Vec<Patch>,
    last_board: Option<Rect>,
    opening: Option<camera::Opening>,
    last_size: (u32, u32),
    last_pixels: Arc<[Patch]>,
    // Only independently observed, patch-local matches. A selected tile,
    // shifted search, neighbor vote, human override or solver result is
    // never a reusable classification for a later image.
    direct_covers: u64,
    pub(crate) reused_covers: u32,
    last_remaining: Option<u32>,
    templates: [Option<CardTemplate>; 3],
    partial: partial::Recognizer,
}

impl Default for Recognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Recognizer {
    pub fn new() -> Self {
        Self {
            references: References::load(),
            initial_covers: initial::InitialCovers::default(),
            printed_run: None,
            manual_covers: Vec::new(),
            last_board: None,
            opening: None,
            last_size: (0, 0),
            last_pixels: Arc::default(),
            direct_covers: 0,
            reused_covers: 0,
            last_remaining: None,
            templates: std::array::from_fn(|_| None),
            partial: partial::Recognizer::default(),
        }
    }

    pub fn with_cover_samples(samples: &[CoverSample]) -> Self {
        let mut recognizer = Self::new();
        recognizer.manual_covers = samples
            .iter()
            .filter(|s| s.valid())
            .map(|s| Patch::from_rgb(s.rgb.clone()))
            .collect();
        recognizer
    }

    pub(crate) fn can_install_cover_seed(&self) -> bool {
        self.manual_covers.is_empty() && !self.initial_covers.is_ready()
    }

    pub(crate) fn install_cover_seed(&mut self, seed: &OpenCoverSeed) -> bool {
        if !self.can_install_cover_seed() {
            return false;
        }
        self.opening = None;
        self.initial_covers = seed.covers.clone();
        self.printed_run = None;
        self.direct_covers = 0;
        true
    }

    // Called only after a stable opening and an independent 45/45 reading.
    // Keep the actual raster, never the pinned display rectangle or a user edit.
    pub(crate) fn register_opening(&mut self, frame: &RgbaImage, content: [f64;4], normalized: [f64;4]) {
        if self.opening.is_some() || !self.manual_covers.is_empty() { return; }
        let Some(viewport) = content_rect(frame, content) else {return;};
        let geometry = board_geometry(frame, viewport, self.initial_covers.uses_shared_surface());
        let rect = geometry.rect;
        if geometry.measured && rect.normalized(frame)==normalized {
            self.opening=Some(camera::Opening::new(frame,viewport,rect));
        }
    }

    fn still_covered(&self, index: usize, patch: &Patch) -> bool {
        self.direct_covers & (1 << index) != 0
            && self.last_pixels.get(index).is_some_and(|previous| {
                previous.source_size == patch.source_size && previous.rgb == patch.rgb
            })
    }

    pub fn analyze(
        &mut self,
        frame: &RgbaImage,
        board_override: Option<[f64; 4]>,
        remaining: Option<u32>,
    ) -> Analysis {
        self.analyze_snapshot(frame, board_override, remaining, [None; 3])
    }

    pub fn analyze_snapshot(
        &mut self,
        frame: &RgbaImage,
        board_override: Option<[f64; 4]>,
        remaining: Option<u32>,
        remaining_counts: [Option<u32>; 3],
    ) -> Analysis {
        let content = self.locate_content(frame);
        self.analyze_internal(
            frame,
            content.map(Layout::original),
            board_override,
            remaining,
            remaining_counts,
            None,
            false,
        )
    }

    /// Raw observations stop at covers, empty cells and complete silhouettes.
    /// resolve_partial handles the remaining artwork without changing labels.
    pub fn analyze_completed_snapshot(
        &mut self,
        frame: &RgbaImage,
        board_override: Option<[f64; 4]>,
        remaining: Option<u32>,
        remaining_counts: [Option<u32>; 3],
    ) -> Analysis {
        let content = self.locate_content(frame);
        self.analyze_internal(
            frame,
            content.map(Layout::original),
            board_override,
            remaining,
            remaining_counts,
            None,
            true,
        )
    }

    /// Analyze using the same absolute content rectangle as the OCR pass.
    pub fn analyze_completed_in_content(
        &mut self,
        frame: &RgbaImage,
        content: [f64; 4],
        board_override: Option<[f64; 4]>,
        remaining: Option<u32>,
        counts: [Option<u32>; 3],
    ) -> Analysis {
        self.analyze_internal(
            frame,
            Some(Layout::original(content)),
            board_override,
            remaining,
            counts,
            None,
            true,
        )
    }

    /// On a cold printed layout the native lane can stop at the grid,
    /// before it has isolated any grey silhouettes. After the reader has
    /// confirmed every cell, measure those silhouettes on the original
    /// raster with the usual shape, outline and colour tests. Do not add,
    /// relabel, or borrow a single completed cell.
    pub(crate) fn measure_finished(&self, frame:&RgbaImage, reading:&mut Analysis) {
        let Some([x,y,w,h]) = reading.board else {return;};
        let (sx,sy)=(frame.width() as f64,frame.height() as f64);
        let area = Rect{x:x*sx,y:y*sy,w:w*sx,h:h*sy};
        let mut mask:Vec<String>=reading.cells.iter().map(|c|
            if c=="completed" {"uncertain".into()} else {"unknown".into()}).collect();
        let observed = dynamic::completed_objects(frame,area,&self.templates,&reading.shapes,&mut mask);
        // If neutral components touch, their union alone cannot establish
        // the partition into separate items. Preserve the original result.
        let isolated = observed.iter().enumerate().all(|(i,a)| {
            observed[..i].iter().all(|b|
                a.x+a.width < b.x || b.x+b.width < a.x ||
                a.y+a.height < b.y || b.y+b.height < a.y)
        });
        let n=reading.cells.iter().filter(|c| *c=="completed").count();
        if isolated && observed.iter().map(|o|o.width*o.height).sum::<usize>() == n &&
            mask.iter().zip(&reading.cells).all(|(a,b)| (a=="completed")== (b=="completed")) {
            reading.completed_objects=observed;
        }
    }

    pub(crate) fn analyze_layout(
        &mut self, frame: &RgbaImage, layout: Layout, board_override: Option<[f64;4]>,
        remaining: Option<u32>, counts: [Option<u32>;3], previous_covers: Option<u64>,
    ) -> Analysis {
        self.analyze_internal(frame, Some(layout), board_override, remaining, counts, previous_covers, true)
    }

    /// Resolve item footprints separately from the raw pixel observations.
    /// The caller supplies the same content rectangle, effective shapes, and
    /// remaining inventory used by the current OCR/correction pass.
    pub fn resolve_partial(
        &mut self,
        frame: &RgbaImage,
        analysis: &Analysis,
        content: Option<[f64; 4]>,
        counts: [Option<u32>; 3],
    ) -> partial::Recognition {
        self.partial.resolve(frame, analysis, content, counts)
    }

    fn analyze_internal(
        &mut self,
        frame: &RgbaImage,
        layout: Option<Layout>,
        board_override: Option<[f64; 4]>,
        remaining: Option<u32>,
        remaining_counts: [Option<u32>; 3],
        previous_covers: Option<u64>,
        completed_only: bool,
    ) -> Analysis {
        let Some((viewport, cards)) = layout.and_then(|l| {
            Some((content_rect(frame,l.board)?, card_rect(frame,l.cards)?))
        }) else {
            return self.missing_content();
        };
        let (shapes, card_anchors) = read_shapes(frame, cards);
        if card_anchors < 2 || !round_header(frame, viewport) {
            self.initial_covers.clear_pending();
            return self.absent("当前画面不是可识别的寻宝棋盘，或棋盘被弹窗遮挡", shapes);
        }
        // A previously validated cover mask can lose multiple cells between
        // captures. Do not require the *old* total to locate the *new* grid.
        let matches_count = |mask: u64| previous_covers.map_or_else(
            || Some(mask.count_ones()) == remaining,
            |old| mask & !old == 0,
        );
        let mut geometry = board_geometry(frame, viewport, self.initial_covers.uses_shared_surface());
        let witness = self.opening.as_ref()
            .filter(|_| board_override.is_none() && !geometry.complete)
            .and_then(|o| o.locate(frame, viewport, card_anchors))
            .filter(|&(_,n)| n >= COLS as u32 || remaining == Some(n));
        if !geometry.measured {
            if let Some((grid,_)) = witness {
                geometry.rect = grid;
            } else if self.initial_covers.uses_shared_surface() {
                self.initial_covers.clear_pending();
                return self.absent("棋盘方格被遮挡或没有可验证的 9×5 网格", shapes);
            }
        }
        if self.last_size != frame.dimensions() || board_override.is_some()
            || matches!((self.last_remaining, remaining), (Some(a), Some(b)) if b > a)
        {
            self.printed_run = None;
        }
        let read = |board: Rect| (0..CELL_COUNT)
            .map(|index| Patch::read(frame, board.cell(index))).collect::<Vec<_>>();
        let tracked = self.printed_run.as_ref()
            .filter(|_| geometry.measured && card_anchors == 3 && remaining.is_some_and(|n| n > 0))
            .and_then(|run| {
                let board = run.aligned(frame.dimensions(), geometry.rect, &shapes)?;
                let pixels = read(board);
                let mask = pixels.iter().enumerate().fold(0u64, |m, (i, p)| {
                    m | (u64::from(run.matches(i, p)) << i)
                });
                matches_count(mask).then_some((board, mask, pixels))
            });
        let reused_run = tracked.is_some();
        let verified = tracked.or_else(|| {
            // A strict majority of the entire board is now impossible.
            // Independently identified completed silhouettes can still
            // establish a majority among the remaining candidate tiles.
            let remaining = remaining? as usize;
            if !(COLS..=CELL_COUNT / 2).contains(&remaining) || card_anchors != 3
                || board_override.is_some() || !self.manual_covers.is_empty()
                || self.initial_covers.is_ready()
            {
                return None;
            }
            let board = geometry.printed_fit?;
            let pixels = read(board);
            let references = self.references.as_ref()?;
            if pixels.iter().enumerate().any(|(i, p)| {
                self.still_covered(i, p) || references.hidden_error(p).is_cover()
            }) {
                return None;
            }
            let mask = completed_cover_evidence(frame, cards, board, &shapes, &pixels)?;
            matches_count(mask).then_some((board, mask, pixels))
        });
        let expected = verified.as_ref().map_or(geometry.rect, |t| t.0);
        let board = if let Some(normalized) = board_override {
            let Some(manual) = manual_board(frame, normalized, expected) else {
                self.initial_covers.clear_pending();
                return self.absent("手动棋盘范围不符合当前 9×5 方格区域", shapes);
            };
            manual
        } else {
            expected
        };
        if self.last_size != frame.dimensions()
            || self.last_board.is_some_and(|old| {
                [
                    old.x - board.x,
                    old.y - board.y,
                    old.w - board.w,
                    old.h - board.h,
                ]
                .iter()
                .any(|delta| delta.abs() > 0.01)
            })
        {
            // Discard cached cover pixels, but keep card templates across a resize.
            self.last_pixels = Arc::default();
        }
        let Some(references) = self.references.as_ref() else {
            self.initial_covers.clear_pending();
            return self.absent("本地棋盘图像参考无法解码", shapes);
        };
        if board.x < 0.0
            || board.y < 0.0
            || board.x + board.w > frame.width() as f64
            || board.y + board.h > frame.height() as f64
        {
            self.initial_covers.clear_pending();
            return self.absent("棋盘范围超出当前游戏画面", shapes);
        }

        let (verified, pixels) = match verified {
            Some((_, mask, pixels)) => (Some(mask), pixels),
            None => (None, read(board)),
        };
        // The counter permits learning but cannot certify a single cover.
        let surface = (remaining == Some(CELL_COUNT as u32))
            .then(|| {
                opening_surface(
                    frame,
                    cards,
                    board,
                    &geometry,
                    &shapes,
                    card_anchors,
                    &pixels,
                    references,
                )
            })
            .flatten();
        let full_grid = surface.is_some();
        let printed = surface == Some(true);
        let fresh_initial_grid = self.initial_covers.is_ready() && full_grid;
        if self.manual_covers.is_empty() && !self.initial_covers.is_ready() {
            self.initial_covers
                .observe_supported(&pixels, full_grid, printed);
            if self.initial_covers.is_ready() {
                if printed && geometry.measured && board_override.is_none() {
                    self.opening=Some(camera::Opening::new(frame, viewport, board));
                }
                self.direct_covers = 0; // opening references replace the structural path
            }
        }
        let unseeded = self.manual_covers.is_empty() && !self.initial_covers.is_ready();
        if unseeded && printed {
            // A first printed opening needs a second independent capture.
            // Trying 169 subpixel bevel offsets on every tile cannot confirm it.
            return self.absent("等待画面稳定", shapes);
        }
        // A printed skin can be entered mid-round. Require measured grid
        // lines, all three card anchors, no competing conventional cover and
        // an exact, independently read count. Never learn the complement:
        // those cells still have to pass the object/empty/fragment tests.
        let relief = if let Some(mask) = verified {
            Some(mask)
        } else if unseeded
            && geometry.measured
            && card_anchors == 3
            && board_override.is_none()
            && remaining.is_some_and(|n| n > 0 && n < CELL_COUNT as u32)
            && !pixels
                .iter()
                .enumerate()
                .any(|(i, p)| self.still_covered(i, p) || references.hidden_error(p).is_cover())
        {
            initial::mid_round_surface(&pixels).filter(|&mask| matches_count(mask))
        } else {
            None
        };
        let mut cells = Vec::with_capacity(CELL_COUNT);
        let mut direct_covers = 0;
        self.reused_covers = 0;
        for (index, patch) in pixels.iter().enumerate() {
            let tile = board.cell(index);
            let cached = self.still_covered(index, patch);
            self.reused_covers += u32::from(cached);
            let direct = cached
                || self
                    .manual_covers
                    .iter()
                    .any(|r| initial::manual_reference_matches(r, patch))
                || self.initial_covers.matches(index, patch)
                || (unseeded && relief.is_none() && references.hidden_error(patch).is_cover());
            if direct {
                direct_covers |= 1 << index;
            }
            let cell = if direct
                || relief.is_some_and(|mask| mask & (1 << index) != 0)
                || (unseeded
                    && relief.is_none()
                    && ordinary_cover_registered(
                        frame,
                        tile,
                        patch,
                        references,
                        viewport.w / 1920.0,
                    ))
                || selected_cover_present(frame, tile, patch, references, viewport.w / 1920.0)
            {
                "unknown"
            } else {
                "uncertain"
            };
            cells.push(cell.to_owned());
        }
        if !geometry.complete && flat_overlay(&pixels, &cells, witness.map(|(board,_)| (frame,board))) {
            self.initial_covers.clear_pending();
            return self.absent("棋盘中央有连续遮挡区域", shapes);
        }
        // Covers independently confirmed by the fixed bevel/check structure
        // teach this frame's actual raster phases and hues. This second pass
        // still requires the same contour bounds; counts never create covers.
        let visible_covers: Vec<_> = pixels
            .iter()
            .zip(&cells)
            .filter_map(|(p, s)| (s == "unknown").then_some(p))
            .collect();
        for (i, p) in pixels.iter().enumerate() {
            if cells[i] == "uncertain"
                && unseeded
                && relief.is_none()
                && !visible_covers.is_empty()
                && CoverSignal::observed(p).is_some_and(|signal| {
                    visible_covers.iter().any(|reference| {
                        CoverSignal::channels(reference).any(|r| signal.error(&r).is_some())
                    })
                })
            {
                cells[i] = "unknown".to_owned();
            }
        }
        // Any of the 45 cells can anchor the grid, including a selected cover.
        // A fixed nine-cell sample loses its anchors as those cells are opened.
        // With only one/two covers left, require that many observed contours;
        // the counter lowers the required evidence count but never labels a cell.
        // Zero covers still needs header/cards, positive opened-cell evidence,
        // and the full counter/uncertainty checks below and in the capture host.
        // In follow mode the previous count can be higher than the last
        // one or two covers. The host verifies the observed mask separately.
        let required_covers = if previous_covers.is_some_and(|old| old.count_ones() <= 3) && geometry.measured && card_anchors == 3 {
            0
        } else {
            remaining.unwrap_or(3).min(3) as usize
        };
        if cells.iter().filter(|cell| *cell == "unknown").count() < required_covers {
            let mut result = self.absent("方格纹理与 9×5 棋盘位置无法相互验证", shapes);
            result.fresh_initial_grid = fresh_initial_grid;
            // A mixed surface may not have a single shared bevel even at 45.
            // Nominate a measured crop only; native stays rejected. The reader
            // still has to account for all tiles and independently match the HUD.
            if let Some((grid, _)) = witness {
                result.board = Some(grid.normalized(frame));
                result.finish = dynamic::update_cards(frame, cards, &mut [None, None, None]);
            } else if unseeded && geometry.measured && card_anchors == 3 && board_override.is_none()
                && remaining.is_some_and(|n| (1..=CELL_COUNT as u32).contains(&n))
                && result.shapes.iter().all(|s| s[0] > 0 && s[1] > 0)
            {
                let repeating = initial::mid_round_surface(&pixels).is_some();
                if let Some(grid) = geometry.printed_fit.filter(|_| remaining != Some(45) || repeating)
                    .or_else(|| repeating.then_some(board))
                {
                    result.board = Some(grid.normalized(frame));
                    result.finish = dynamic::update_cards(frame, cards, &mut [None, None, None]);
                }
            }
            return result;
        }
        let finish = dynamic::update_cards(frame, cards, &mut self.templates);
        let reference_ready = std::array::from_fn(|i| self.templates[i].is_some());
        let card_fingerprints =
            std::array::from_fn(|i| self.templates[i].as_ref().map(|t| t.fingerprint.clone()));
        let mut completed_objects =
            dynamic::completed_objects(frame, board, &self.templates, &shapes, &mut cells);
        // Validate full neutral silhouettes before the interior-only automatic
        // background test: a thin tail at a cell edge is still observed art.
        dynamic::background_cells(&pixels, &mut cells);
        let mut obstructed = 0u64;
        let mut panel_rule = None;
        if relief.is_some() || self.initial_covers.uses_shared_surface() {
            // A cold Finish can hide artwork, but not a card still in play.
            if cells.iter().any(|cell| cell == "uncertain")
                && (0..3).all(|i| reference_ready[i] || (finish[i] && remaining_counts[i] == Some(0)))
            {
                panel_rule = floor::divider(frame, board);
            }
            floor::classify(
                frame, board, &pixels, &completed_objects, &self.templates, panel_rule, &mut cells,
            );
            for (i, cell) in cells.iter_mut().enumerate() {
                if matches!(cell.as_str(), "uncertain" | "empty")
                    && floor::isolated_stroke(frame, board.cell(i))
                {
                    obstructed |= 1 << i;
                    *cell = "uncertain".into();
                }
            }
        }
        let mut candidate_constraints = if completed_only || obstructed != 0 {
            Vec::new()
        } else {
            dynamic::colored_observations(frame, board, &self.templates, &shapes, &mut cells)
        };
        let hidden = cells.iter().filter(|cell| *cell == "unknown").count();
        let empty = cells.iter().filter(|cell| *cell == "empty").count();
        // A rectangle at expected coordinates is not enough. At least nine
        // cells must independently exhibit a known, observed tile texture.
        let completed = cells.iter().filter(|cell| *cell == "completed").count();
        if hidden + empty + completed < 9 {
            let mut result = self.absent("棋盘方格被大面积遮挡或当前主题尚未验证", shapes);
            result.fresh_initial_grid = fresh_initial_grid;
            return result;
        }

        completed_objects.retain(|object| {
            (object.y..object.y + object.height).all(|y| {
                (object.x..object.x + object.width).all(|x| cells[y * COLS + x] == "completed")
            })
        });
        candidate_constraints.retain(|constraint| {
            cells[constraint.anchor] == format!("item{}", constraint.item_index)
        });
        // OCR is a cross-check, not a source of invented revealed cells.
        // An unreadable count remains an explicit limitation.
        let unresolved = cells.iter().filter(|cell| *cell == "uncertain").count();
        let new_cover_subset = previous_covers.is_some_and(|old| {
            unresolved == 0 && cells.iter().enumerate().all(|(i, c)| c != "unknown" || old & (1 << i) != 0)
        });
        let counter_consistent = new_cover_subset || remaining.map_or(true, |count| {
            count <= CELL_COUNT as u32
                && count as usize >= hidden
                && count as usize <= hidden + unresolved
        });
        self.last_board = Some(board);
        self.last_size = frame.dimensions();
        self.last_remaining = remaining;
        let manual_cover_mismatch = !self.manual_covers.is_empty() && unresolved > 0 && full_grid;
        self.last_pixels = pixels.into();
        self.direct_covers = if counter_consistent { direct_covers } else { 0 };
        if let Some(mask) = relief.filter(|_| counter_consistent) {
            if let (true, Some(run)) = (reused_run, &mut self.printed_run) {
                run.retain(mask);
                self.reused_covers += mask.count_ones();
            } else {
                self.printed_run = Some(initial::PrintedRun::observe(
                    self.printed_run.as_ref(), self.last_size, board, &shapes, &self.last_pixels, mask,
                ));
            }
        } else {
            self.printed_run = None;
        }
        let message = if !counter_consistent {
            "剩余格数与已观察的格子状态不一致，请等待画面稳定或检查计数".to_owned()
        } else if manual_cover_mismatch {
            "未翻开样本不匹配，请检查画面或更新样本".to_owned()
        } else if unresolved > 0 {
            format!("有 {unresolved} 格无法从真实像素确认类型，请手动校正")
        } else if remaining.is_none() {
            "棋盘已定位，但剩余格数未识别，未推测计数".to_owned()
        } else {
            format!(
                "已观察 {hidden} 格未翻开、{} 格为空",
                cells.iter().filter(|cell| *cell == "empty").count()
            )
        };
        Analysis {
            patches: Arc::clone(&self.last_pixels),
            obstructed,
            panel_rule,
            fresh_initial_grid,
            manual_cover_mismatch,
            board: Some(board.normalized(frame)),
            cells,
            present: counter_consistent,
            message,
            shapes,
            completed_objects,
            candidate_constraints,
            reference_ready,
            card_fingerprints,
            finish,
        }
    }

    pub fn reset(&mut self) {
        self.initial_covers.reset();
        self.opening = None;
        self.printed_run = None;
        self.last_board = None;
        self.last_size = (0, 0);
        self.last_pixels = Arc::default();
        self.direct_covers = 0;
        self.reused_covers = 0;
        self.last_remaining = None;
        self.templates = std::array::from_fn(|_| None);
        self.partial.reset();
    }

    /// Use this round's observed covers when locating a partially opened board.
    pub fn locate_content(&mut self, frame: &RgbaImage) -> Option<[f64; 4]> {
        let content = locate_content_with_covers(
            frame,
            Some(&self.initial_covers),
            &self.manual_covers,
            false,
            Some(self),
        );
        if content.is_none() {
            self.initial_covers.clear_pending();
        }
        content
    }

    #[cfg(test)]
    pub(crate) fn locate_layout(
        &mut self, frame: &RgbaImage, fraction: anchors::Fraction,
    ) -> Option<Layout> {
        self.locate_with_readers(frame, fraction, fraction)
    }

    pub(crate) fn locate_with_readers(
        &mut self, frame: &RgbaImage, direct: anchors::Fraction, paired: anchors::Fraction,
    ) -> Option<Layout> {
        let result = locate_pair(frame, Some(&self.initial_covers), &self.manual_covers,
                                 false, Some(self), Some((direct, paired)));
        if result.is_none() {
            self.initial_covers.clear_pending();
        }
        result
    }

    pub(crate) fn missing_content(&mut self) -> Analysis {
        self.initial_covers.clear_pending();
        self.printed_run = None;
        self.absent("画面尺寸不足或不是横向游戏画面", vec![[0, 0]; 3])
    }

    fn absent(&mut self, message: &str, shapes: Vec<[u32; 2]>) -> Analysis {
        // A modal or failed frame must not erase the round's card templates.
        self.last_board = None;
        self.last_pixels = Arc::default();
        self.direct_covers = 0;
        self.reused_covers = 0;
        Analysis {
            patches: Arc::default(),
            obstructed: 0,
            panel_rule: None,
            fresh_initial_grid: false,
            manual_cover_mismatch: false,
            board: None,
            cells: vec!["uncertain".to_owned(); CELL_COUNT],
            present: false,
            message: if self.manual_covers.is_empty() {
                message.to_owned()
            } else {
                "未翻开样本不匹配，请检查画面或更新样本".to_owned()
            },
            shapes,
            completed_objects: Vec::new(),
            candidate_constraints: Vec::new(),
            reference_ready: std::array::from_fn(|i| self.templates[i].is_some()),
            card_fingerprints: std::array::from_fn(|i| {
                self.templates[i].as_ref().map(|t| t.fingerprint.clone())
            }),
            finish: [false; 3],
        }
    }
}

pub(crate) fn card_offset(frame: &RgbaImage, content: [f64; 4]) -> (i32, i32) {
    card_rect(frame, content).map_or((0,0), |v| badges::aligned(frame, v).2)
}

/// Locate the supported 16:9 or 4:3 game content inside the captured window.
/// Frame borders are proposals only: independent header, card masks and board
/// textures must agree before OCR or recognition receives this rectangle.
pub fn locate_content(frame: &RgbaImage) -> Option<[f64; 4]> {
    locate_content_with_covers(frame, None, &[], false, None)
}

/// Capture proposals are for the player's sample picker only. Passing header
/// and card geometry here never authorizes OCR, cell labels, or probabilities.
pub fn sample_cover_candidates(
    frame: &RgbaImage,
    content: Option<[f64; 4]>,
    profile_board: Option<[f64; 4]>,
) -> Option<Vec<CoverSample>> {
    let content = content.or_else(|| locate_content_with_covers(frame, None, &[], true, None))?;
    let viewport = content_rect(frame, content)?;
    let expected = board_geometry(frame, viewport, false).rect;
    let board = if let Some([x, y, w, h]) = profile_board {
        let region = anchored_viewport(viewport, LayoutAnchor::Center);
        manual_board(
            frame,
            [
                (region.x + x * region.w) / frame.width() as f64,
                (region.y + y * region.h) / frame.height() as f64,
                w * region.w / frame.width() as f64,
                h * region.h / frame.height() as f64,
            ],
            expected,
        )?
    } else {
        expected
    };
    Some(
        (0..CELL_COUNT)
            .map(|index| CoverSample {
                rgb: Patch::read(frame, board.cell(index)).rgb,
            })
            .collect(),
    )
}

fn locate_content_with_covers(
    frame: &RgbaImage,
    initial_covers: Option<&initial::InitialCovers>,
    manual_covers: &[Patch],
    sampling_only: bool,
    previous: Option<&Recognizer>,
) -> Option<[f64; 4]> {
    locate_pair(frame, initial_covers, manual_covers, sampling_only, previous, None).map(|l|l.board)
}

fn shared_references() -> Option<&'static References> {
    static REFERENCES: std::sync::OnceLock<Option<References>> = std::sync::OnceLock::new();
    REFERENCES.get_or_init(References::load).as_ref()
}

// A stale learned opening can reject a different printed surface before the
// HUD has even been read. Probe without it, but install no pixel references.
pub(crate) fn locate_unseeded(
    frame: &RgbaImage, direct: anchors::Fraction, paired: anchors::Fraction,
) -> Option<Layout> {
    locate_pair(frame, None, &[], false, None, Some((direct, paired)))
}

fn locate_pair(
    frame: &RgbaImage,
    initial_covers: Option<&initial::InitialCovers>,
    manual_covers: &[Patch],
    sampling_only: bool,
    previous: Option<&Recognizer>,
    fraction: Option<(anchors::Fraction, anchors::Fraction)>,
) -> Option<Layout> {
    if frame.width() == 0 || frame.height() == 0 {
        return None;
    }
    let references = shared_references()?;
    let mut variation = vec![Vec::new(); frame.height() as usize];
    let mut inspected = std::collections::HashSet::new();
    let mut verify = |rect: Rect, cards: Rect| {
        if content_rect(frame, [rect.x, rect.y, rect.w, rect.h]).is_none() {
            return false;
        }
        if !header_possible(frame, rect, &mut variation)
            || !round_header(frame, rect)
            || !inspected.insert([rect.x, rect.y, rect.w, rect.h, cards.x, cards.y, cards.w, cards.h].map(f64::to_bits))
        {
            return false;
        }
        let (shapes, anchors) = read_shapes(frame, cards);
        if anchors < 2 {
            return false;
        }
        let learned_surface = initial_covers.is_some_and(|c| c.uses_shared_surface());
        let mut geometry = board_geometry(frame, rect, learned_surface);
        let witness = previous.and_then(|r| r.opening.as_ref())
            .filter(|_| !geometry.complete)
            .and_then(|o| o.locate(frame,rect,anchors));
        if !geometry.measured {
            if let Some((grid,_)) = witness {
                geometry.rect = grid;
            } else if learned_surface {
                return false;
            }
        }
        if sampling_only {
            return anchors == 3 && shapes.iter().all(|s| s[0] > 0 && s[1] > 0);
        }
        // Same-phase matches here can locate content for a HUD read only.
        // Analysis independently checks the measured grid and exact count.
        let printed = previous.and_then(|r| r.printed_run.as_ref())
            .filter(|_| geometry.measured && anchors == 3)
            .and_then(|run| Some((run, run.aligned(frame.dimensions(), geometry.rect, &shapes)?)));
        let board = printed.map_or(geometry.rect, |(_, rect)| rect);
        let mut pixels = Vec::with_capacity(CELL_COUNT);
        let mut cells = Vec::with_capacity(CELL_COUNT);
        for index in 0..CELL_COUNT {
            let tile = board.cell(index);
            let patch = Patch::read(frame, tile);
            let cell = if printed.is_some_and(|(run, _)| run.matches(index, &patch))
                || previous.is_some_and(|reader| reader.still_covered(index, &patch))
                || manual_covers
                .iter()
                .any(|r| initial::manual_reference_matches(r, &patch))
                || initial_covers.is_some_and(|covers| covers.matches(index, &patch))
                || (manual_covers.is_empty()
                    && !patch.rgb.iter().all(|p| *p == patch.rgb[0])
                    && references.hidden_error(&patch).is_cover())
            {
                "unknown"
            } else {
                "uncertain"
            };
            pixels.push(patch);
            cells.push(cell.to_owned());
        }
        if !geometry.complete && flat_overlay(&pixels, &cells, witness.map(|(board,_)| (frame,board))) {
            return false;
        }
        let observed = cells.iter().filter(|c| c.as_str() == "unknown").count();
        if observed >= 9 {
            return true;
        }
        // The last few covers are allowed to locate a previously measured
        // board only with independent current fraction evidence.
        if let Some((_,count)) = witness {
            if count >= COLS as u32 || fraction.is_some_and(|(read,_)|
                read(frame,[rect.x,rect.y,rect.w,rect.h]) == Some(count)) {
                return true;
            }
        }
        // This only admits a candidate to same-frame OCR. Committing all 45
        // references additionally requires count=45, valid cards, no Finish,
        // and consecutive stable observations in analyze_internal.
        if anchors == 3
            && (initial::plausible_initial_grid(&pixels)
                || (geometry.complete && initial::shared_surface(&pixels))
                || (geometry.measured && initial::repeated_surface(&pixels))
                || (manual_covers.is_empty()
                    && !initial_covers.is_some_and(|c| c.is_ready())
                    && geometry.measured
                    && initial::mid_round_surface(&pixels).is_some()))
        {
            return true;
        }
        // A flat popup has no texture. Reject it before testing for objects;
        // at least nine observed cells are mandatory.
        let has_texture = |patch: &Patch| {
            (4..28).any(|y| {
                (4..28).any(|x| patch.rgb[y * PATCH_SIZE + x] != patch.rgb[4 * PATCH_SIZE + 4])
            })
        };
        if pixels.iter().filter(|p| has_texture(p)).count() < 9 {
            return false;
        }
        dynamic::background_cells(&pixels, &mut cells);
        if cells.iter().filter(|c| c.as_str() != "uncertain").count() >= 9 {
            return true;
        }
        // Fully opened boards still need positive texture/object evidence.
        dynamic::completed_objects(
            frame,
            board,
            &std::array::from_fn(|_| None),
            &shapes,
            &mut cells,
        );
        cells.iter().filter(|c| c.as_str() != "uncertain").count() >= 9
    };
    if let Some(read) = fraction {
        match anchors::probe(frame, &mut verify, read) {
            anchors::Probe::Found(pair) => {
                // A learned surface uses a different grid fit than the cold
                // locator. It must not split an otherwise identical pair.
                if let Some(peer) = pair.peer {
                    if initial_covers.is_some_and(|c| c.uses_shared_surface()) {
                        let fit = |r| board_geometry(frame, r, true);
                        let a = fit(content_rect(frame, pair.board)?);
                        let b = fit(content_rect(frame, peer)?);
                        if !a.measured || a != b {
                            return None;
                        }
                    }
                }
                return Some(pair);
            }
            anchors::Probe::Blocked => return None,
            anchors::Probe::Other => {}
        }
    }
    let mut valid = |r: Rect| verify(r, r);
    let output = |r: Rect| Layout::original([r.x, r.y, r.w, r.h]);
    // A borderless 16:9 frame has exact geometry. For window captures, measure
    // the actual borders first: resizing a capture also scales its chrome,
    // so assuming a persistent two-pixel border shifts small card masks.
    let legacy = game_viewport(frame);
    if let Some(rect) = legacy {
        if rect.x == 0.0 && rect.y == 0.0 && valid(rect) {
            return Some(output(rect));
        }
    }
    let four_three = game_viewport_at_aspect(frame, 4.0 / 3.0);
    if let Some(rect) = four_three {
        if rect.x == 0.0 && rect.y == 0.0 && valid(rect) {
            return Some(output(rect));
        }
    }
    let xs = content_edges(frame, true);
    let ys = content_edges(frame, false);
    // A light title bar can blend into the HUD. In either window layout,
    // prefer the native client if BOTH sides and one horizontal boundary
    // are measured, before pairing unrelated edges from animated artwork.
    for rect in [four_three, legacy].into_iter().flatten() {
        if xs.contains(&rect.x)
            && xs.contains(&(rect.x + rect.w))
            && (ys.contains(&rect.y) || ys.contains(&(rect.y + rect.h)))
            && valid(rect)
        {
            return Some(output(rect));
        }
    }
    for aspect in [16.0 / 9.0, 4.0 / 3.0] {
        for (i, &a) in xs.iter().enumerate() {
            for &b in &xs[i + 1..] {
                let (left, right) = (a.min(b), a.max(b));
                let w = right - left;
                let h = w / aspect;
                for &edge in &ys {
                    for y in [edge, edge - h] {
                        let rect = Rect { x: left, y, w, h };
                        if valid(rect) {
                            return Some(output(rect));
                        }
                    }
                }
            }
        }
        for (i, &a) in ys.iter().enumerate() {
            for &b in &ys[i + 1..] {
                let (top, bottom) = (a.min(b), a.max(b));
                let h = bottom - top;
                let w = h * aspect;
                for &edge in &xs {
                    for x in [edge, edge - w] {
                        let rect = Rect { x, y: top, w, h };
                        if valid(rect) {
                            return Some(output(rect));
                        }
                    }
                }
            }
        }
    }
    // The historical geometry remains a candidate for frames whose border
    // contrast is too low to appear in the measured edge proposals.
    legacy
        .filter(|rect| valid(*rect))
        .or_else(|| four_three.filter(|rect| valid(*rect)))
        .map(output)
}

fn content_rect(frame: &RgbaImage, [x, y, w, h]: [f64; 4]) -> Option<Rect> {
    if [x, y, w, h].iter().any(|v| !v.is_finite())
        || x < 0.0
        || y < 0.0
        || w <= 0.0
        || h <= 0.0
        || x + w > frame.width() as f64 + 0.01
        || y + h > frame.height() as f64 + 0.01
        || ![16.0 / 9.0, 4.0 / 3.0]
            .iter()
            .any(|aspect| (w / h - aspect).abs() <= 0.001)
    {
        return None;
    }
    Some(Rect { x, y, w, h })
}

fn content_edges(frame: &RgbaImage, vertical: bool) -> Vec<f64> {
    let (length, across) = if vertical {
        frame.dimensions()
    } else {
        (frame.height(), frame.width())
    };
    // Sampling budget controls search cost, not supported capture dimensions.
    const LINE_SAMPLES: u32 = 128;
    const EDGE_CANDIDATES: usize = 24;
    let stride = (across / LINE_SAMPLES).max(1);
    let mut energies = Vec::new();
    let mut transitions = Vec::new();
    let mut previous_flat = None;
    for coordinate in 0..length {
        let mut low = [255u8; 3];
        let mut high = [0u8; 3];
        let mut energy = 0u64;
        for other in (0..across).step_by(stride as usize) {
            let (x, y) = if vertical {
                (coordinate, other)
            } else {
                (other, coordinate)
            };
            let pixel = frame.get_pixel(x, y);
            for c in 0..3 {
                low[c] = low[c].min(pixel[c]);
                high[c] = high[c].max(pixel[c]);
            }
            if coordinate > 0 {
                let prior = if vertical {
                    frame.get_pixel(x - 1, y)
                } else {
                    frame.get_pixel(x, y - 1)
                };
                energy += (0..3)
                    .map(|c| pixel[c].abs_diff(prior[c]) as u64)
                    .sum::<u64>();
            }
        }
        let flat = (0..3).all(|c| high[c] - low[c] < 12);
        if previous_flat.is_some_and(|prior| prior != flat) {
            transitions.push((energy, coordinate));
        }
        previous_flat = Some(flat);
        if coordinate > 0 {
            energies.push((energy, coordinate));
        }
    }
    energies.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let mut edges = vec![(0, 0), (0, length)];
    edges.extend(transitions);
    edges.extend(
        energies
            .into_iter()
            .take(EDGE_CANDIDATES)
            .filter(|(energy, _)| *energy > 0),
    );
    // Border discontinuities outrank a geometry formula that only happens to
    // leave nine recognizable covers. This also keeps fractional bottom
    // alignment instead of rounding the 16:9 content height independently.
    edges.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut coordinates = Vec::new();
    for (_, coordinate) in edges {
        if !coordinates.contains(&(coordinate as f64)) {
            coordinates.push(coordinate as f64);
        }
    }
    coordinates
}

// Coarse window proposals may establish that a modal is blocking the board.
// They never establish a board, measurements or an identity for solving.
pub(crate) fn modal_canvases(frame: &RgbaImage) -> impl Iterator<Item = [f64; 4]> {
    [game_viewport(frame), game_viewport_at_aspect(frame, 4. / 3.)]
        .into_iter().flatten().map(|r| layout_region([r.x, r.y, r.w, r.h], LayoutAnchor::Center))
}

fn game_viewport(frame: &RgbaImage) -> Option<Rect> {
    game_viewport_at_aspect(frame, 16.0 / 9.0)
}

fn game_viewport_at_aspect(frame: &RgbaImage, aspect: f64) -> Option<Rect> {
    let (width, height) = frame.dimensions();
    if width < 640 || height < 360 || width <= height {
        return None;
    }
    let chrome = height as f64 > width as f64 / aspect + 8.0;
    let w = width as f64 - if chrome { 4.0 } else { 0.0 };
    let h = w / aspect;
    let y = height as f64 - h - if chrome { 2.0 } else { 0.0 };
    if !chrome && y.abs() <= 0.5 {
        // A rounded client height is not a strip of window chrome. Anchor
        // at the image origin and never pass a crop beyond the last row.
        // Prefer the actual width if still within the layout tolerance;
        // otherwise fit the largest in-bounds rectangle of this aspect.
        let h = h.min(height as f64);
        return content_rect(frame, [0., 0., w, h]).or(Some(Rect {
            x: 0.,
            y: 0.,
            w: w.min(h * aspect),
            h,
        }));
    }
    if y < -2.0 || y > height as f64 * 0.25 {
        return None;
    }
    Some(Rect {
        x: (width as f64 - w) / 2.0,
        y: y.max(0.0),
        w,
        h,
    })
}

fn expected_board(viewport: Rect) -> Rect {
    let viewport = anchored_viewport(viewport, LayoutAnchor::Center);
    // A search seed, never an unconditional positive detection.
    Rect {
        x: viewport.x + viewport.w * 908.0 / 1920.0,
        y: viewport.y + viewport.h * 286.0 / 1080.0,
        w: viewport.w * 936.0 / 1920.0,
        h: viewport.h * 520.0 / 1080.0,
    }
}

fn manual_board(frame: &RgbaImage, normalized: [f64; 4], expected: Rect) -> Option<Rect> {
    if normalized.iter().any(|n| !n.is_finite()) {
        return None;
    }
    let [x, y, w, h] = normalized;
    if x < 0.0 || y < 0.0 || w <= 0.0 || h <= 0.0 || x + w > 1.0 || y + h > 1.0 {
        return None;
    }
    let rect = Rect {
        x: x * frame.width() as f64,
        y: y * frame.height() as f64,
        w: w * frame.width() as f64,
        h: h * frame.height() as f64,
    };
    let square_ratio = rect.w / 9.0 / (rect.h / 5.0);
    if !(0.95..=1.05).contains(&square_ratio)
        || (rect.x - expected.x).abs() > expected.w * 0.12
        || (rect.y - expected.y).abs() > expected.h * 0.12
        || (rect.w / expected.w - 1.0).abs() > 0.07
        || (rect.h / expected.h - 1.0).abs() > 0.07
    {
        return None;
    }
    Some(rect)
}

/// Four neighboring unresolved interiors occupied by the same solid panel
/// cannot be validated by authentic covers left around its perimeter.
fn flat_overlay(patches: &[Patch], cells: &[String], registered: Option<(&RgbaImage,Rect)>) -> bool {
    let flats: Vec<_> = patches
        .iter()
        .zip(cells)
        .map(|(p, label)| {
            if label != "uncertain" {
                return None;
            }
            let sample = p.rgb[PATCH_SIZE * 16 + 16];
            let same = (4..28)
                .step_by(2)
                .flat_map(|y| (4..28).step_by(2).map(move |x| p.rgb[y * PATCH_SIZE + x]))
                .filter(|rgb| (0..3).all(|c| rgb[c].abs_diff(sample[c]) <= 2))
                .count();
            (same >= 132).then_some(sample)
        })
        .collect();
    (0..ROWS - 1).any(|row| {
        (0..COLS - 1).any(|col| {
            let i = row * COLS + col;
            flats[i].is_some_and(|a| {
                [i + 1, i + COLS, i + COLS + 1]
                    .into_iter()
                    .all(|j| flats[j].is_some_and(|b| (0..3).all(|c| a[c].abs_diff(b[c]) <= 2)))
                    && !registered.is_some_and(|(frame,board)| camera::cross(frame, board, col+1, row+1))
            })
        })
    })
}

#[derive(PartialEq)]
struct BoardGeometry {
    rect: Rect,
    // Preserve the measured phase separately from the legacy bevel crop.
    // It is only usable after independently verifying the printed surface.
    printed_fit: Option<Rect>,
    complete: bool,
    measured: bool,
}

// Late entry or lost history: on a printed board the unopened tiles can
// be a minority. Establish independent landmarks before estimating relief.
// This probe cannot change tracked templates or labels.
fn completed_cover_evidence(
    frame: &RgbaImage,
    viewport: Rect,
    board: Rect,
    shapes: &[[u32; 2]],
    pixels: &[Patch],
) -> Option<u64> {
    let mut cards = [None, None, None];
    dynamic::update_cards(frame, viewport, &mut cards);
    let mut cells = vec!["uncertain".to_owned(); CELL_COUNT];
    let objects = dynamic::completed_objects(frame, board, &cards, shapes, &mut cells);
    let mut completed = 0u64;
    let mut verified = 0;
    for object in objects.iter().filter(|o| o.item_index.is_some()) {
        for y in object.y..object.y + object.height {
            for x in object.x..object.x + object.width {
                let bit = 1u64 << (y * COLS + x);
                if completed & bit != 0 {
                    return None;
                }
                completed |= bit;
            }
        }
        verified += 1;
    }
    if verified < 2 {
        return None;
    }
    initial::remaining_surface(pixels, completed)
}

fn same_sample_rect(a: Rect, b: Rect) -> bool {
    let tol = b.w / COLS as f64 * GRID_PHASE_MARGIN as f64 / PATCH_SIZE as f64;
    (a.x - b.x).abs() < tol
        && (a.y - b.y).abs() < tol
        && (a.x + a.w - b.x - b.w).abs() < tol
        && (a.y + a.h - b.y - b.h).abs() < tol
}

fn board_geometry(frame: &RgbaImage, viewport: Rect, learned_surface: bool) -> BoardGeometry {
    let prior = expected_board(viewport);
    let seed = if learned_surface { prior } else { phase::fit(frame, prior) };
    // The older cell crop includes its bevel. Preserve the calibrated raster
    // only if the expected cells themselves have the four-sided inset frame
    // or if sparse revealed artwork prevents a distributed measurement.
    let fallback = BoardGeometry {
        rect: seed,
        printed_fit: None,
        complete: false,
        measured: false,
    };
    let Some(fit) = grid::measure(frame, seed).filter(|g| g.distributed) else {
        // A sparse classic grid can lose a separator. Only refine the
        // existing prior. This does not turn a failed fit into a measurement.
        if !learned_surface {
            return BoardGeometry { rect: bevel::refine(frame, seed), ..fallback };
        }
        return fallback;
    };
    if !learned_surface && same_sample_rect(fit.rect, seed) {
        let framed = [0, 4, 8, 18, 22, 26, 36, 40, 44]
            .into_iter()
            .filter(|&i| initial::has_inset_frame(&Patch::read(frame, seed.cell(i))))
            .take(3)
            .count();
        // Sparse artwork can break individual separators on a printed board.
        // Keep the actual fit (including phase) only with majority relief;
        // a border around a popup or the legacy bevel is not that evidence.
        let printed = framed < 3
            && !fit.complete
            && initial::mid_round_surface(
                &(0..CELL_COUNT)
                    .map(|i| Patch::read(frame, fit.rect.cell(i)))
                    .collect::<Vec<_>>(),
            )
            .is_some();
        if framed >= 3 || (!fit.complete && !printed) {
            return BoardGeometry {
                rect: bevel::refine(frame, seed),
                printed_fit: (framed < 3).then_some(fit.rect),
                complete: false,
                measured: true,
            };
        }
    }
    BoardGeometry {
        rect: fit.rect,
        printed_fit: Some(fit.rect),
        complete: fit.complete,
        measured: true,
    }
}

// Invalid scenes can yield tens of thousands of edge combinations. Bound
// the contrast available to the *same* header test before interpolating 1106
// RGB triples per candidate. No positive decision comes from this bound.
const HEADER_X: std::ops::Range<usize> = 1260..1496;
const HEADER_Y: std::ops::Range<usize> = 200..242;
const HEADER_STEP: usize = 3;
const STROKE_DELTA: i32 = 40;
const MIN_STROKES: usize = (HEADER_X.end - HEADER_X.start).div_ceil(HEADER_STEP)
    * (HEADER_Y.end - HEADER_Y.start).div_ceil(HEADER_STEP)
    / 8
    + 1;

fn header_possible(frame: &RgbaImage, rect: Rect, cache: &mut [Vec<u64>]) -> bool {
    let v = anchored_viewport(rect, LayoutAnchor::Center);
    // A step of >=41 after dividing the rounded channel sum by three
    // needs >=121 in that sum. Allow three units for bilinear rounding
    // at the two endpoints, and a unit for floating point boundaries.
    const MIN_VARIATION: u64 = (STROKE_DELTA as u64 * 3 - 3) * MIN_STROKES as u64;
    const BLOCK: usize = 16;
    let x = |p: usize| v.x + p as f64 * v.w / 1920.;
    let left = x(HEADER_X.start).floor() as usize / BLOCK;
    let right = (x(HEADER_X.end).ceil() as usize)
        .min(frame.width() as usize - 1)
        .div_ceil(BLOCK);
    let mut variation = |row: usize| {
        let prefix = &mut cache[row];
        if prefix.is_empty() {
            let w = frame.width() as usize;
            let bytes = &frame.as_raw()[row * w * 4..(row + 1) * w * 4];
            let sum = |p: &[u8]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
            let mut previous = sum(bytes);
            let mut total = 0;
            prefix.reserve(w.div_ceil(BLOCK) + 1);
            prefix.push(0);
            for block in bytes[4..].chunks(BLOCK * 4) {
                for p in block.chunks_exact(4) {
                    let level = sum(p);
                    total += u64::from(level.abs_diff(previous));
                    previous = level;
                }
                prefix.push(total);
            }
        }
        prefix[right] - prefix[left]
    };
    let mut available = 0;
    for y in HEADER_Y.step_by(HEADER_STEP) {
        let row = (v.y + y as f64 * v.h / 1080.).floor() as usize;
        // Interpolation cannot increase total variation beyond the larger
        // variation of the two contributing source rows.
        available += variation(row).max(variation((row + 1).min(frame.height() as usize - 1)));
        if available >= MIN_VARIATION {
            return true;
        }
    }
    false
}

fn round_header(frame: &RgbaImage, viewport: Rect) -> bool {
    // Horizontal strokes in the round label cheaply eliminate non-HUD
    // viewport proposals. No palette or text language selects a board.
    let viewport = anchored_viewport(viewport, LayoutAnchor::Center);
    let mut strokes = 0;
    for y in HEADER_Y.step_by(HEADER_STEP) {
        let mut previous: Option<i32> = None;
        for x in HEADER_X.step_by(HEADER_STEP) {
            let [r, g, b] = viewport_sample(frame, viewport, x as f64, y as f64);
            let level = (i32::from(r) + i32::from(g) + i32::from(b)) / 3;
            strokes += usize::from(previous.is_some_and(|old| (old - level).abs() > STROKE_DELTA));
            previous = Some(level);
        }
        if strokes >= MIN_STROKES {
            return true;
        }
    }
    false
}

fn selection_green([r, g, b]: [u8; 3]) -> bool {
    // The selection marker is yellow/lime green. Ordinary green covered
    // blocks and cyan item edges do not by themselves meet this signature.
    g > 175 && r > 85 && b < 155 && g > r.saturating_add(20) && g > b.saturating_add(55)
}

fn green_mask_iou(a: &Patch, b: &Patch, region: [usize; 4]) -> f64 {
    let [x0, y0, x1, y1] = region;
    let (mut intersection, mut union) = (0, 0);
    for y in y0..y1 {
        for x in x0..x1 {
            let index = y * PATCH_SIZE + x;
            let aa = selection_green(a.rgb[index]);
            let bb = selection_green(b.rgb[index]);
            intersection += usize::from(aa && bb);
            union += usize::from(aa || bb);
        }
    }
    intersection as f64 / union.max(1) as f64
}

fn cover_contour_agrees(
    observed: &Patch,
    reference: &Patch,
    reference_channel: Option<usize>,
) -> bool {
    // Ignore the tick and its shadow while testing the inset square/bevel.
    // An affine grayscale fit tolerates the cover color's selected tint, but
    // still requires the actual contour and contrast instead of a flat fill.
    let points = (4..28)
        .flat_map(|y| (4..28).map(move |x| (x, y)))
        .filter(|(x, y)| !((8..25).contains(x) && (8..25).contains(y)));
    let mut values = Vec::new();
    for (x, y) in points {
        let index = y * PATCH_SIZE + x;
        let gray = |patch: &Patch| {
            patch.rgb[index]
                .iter()
                .map(|channel| *channel as f64)
                .sum::<f64>()
                / 3.0
        };
        let reference_value = reference_channel.map_or_else(
            || gray(reference),
            |channel| reference.rgb[index][channel] as f64,
        );
        values.push((reference_value, gray(observed)));
    }
    let count = values.len() as f64;
    let reference_mean = values.iter().map(|(value, _)| value).sum::<f64>() / count;
    let observed_mean = values.iter().map(|(_, value)| value).sum::<f64>() / count;
    let mut reference_variance = 0.0;
    let mut observed_variance = 0.0;
    let mut covariance = 0.0;
    for (reference, observed) in &values {
        let a = reference - reference_mean;
        let b = observed - observed_mean;
        reference_variance += a * a;
        observed_variance += b * b;
        covariance += a * b;
    }
    if reference_variance <= 0.0 || (observed_variance / count).sqrt() < 3.0 {
        return false;
    }
    let gain = covariance / reference_variance;
    let correlation = covariance / (reference_variance * observed_variance).sqrt();
    if !(0.4..2.5).contains(&gain) || correlation < 0.86 {
        return false;
    }
    let residual = values
        .iter()
        .map(|(reference, observed)| {
            let predicted = observed_mean + gain * (reference - reference_mean);
            (observed - predicted).powi(2)
        })
        .sum::<f64>();
    (residual / count).sqrt() < 4.5
}

// The fixed bevel comparison is a centered affine fit over the same 24×24
// interior for each reference channel. A registered tile used to allocate
// and center 20 lists of pairs per offset, even on a flat, non-cover crop.
const COVER_SIDE: usize = PATCH_SIZE - 8;
struct CoverSignal {
    centered: [f64; COVER_SIDE * COVER_SIDE],
    energy: f64,
}

impl CoverSignal {
    fn new(patch: &Patch, channel: usize) -> Self {
        let mut centered = std::array::from_fn(|i| {
            let rgb = patch.rgb[(i / COVER_SIDE + 4) * PATCH_SIZE + i % COVER_SIDE + 4];
            if channel == 3 {
                (rgb[0] as f64 + rgb[1] as f64 + rgb[2] as f64) / 3.
            } else {
                rgb[channel] as f64
            }
        });
        let mean = centered.iter().sum::<f64>() / centered.len() as f64;
        for value in &mut centered {
            *value -= mean;
        }
        let energy = centered.iter().map(|v| v * v).sum();
        Self { centered, energy }
    }

    fn channels(patch: &Patch) -> impl Iterator<Item = Self> + '_ {
        (0..4).map(|channel| Self::new(patch, channel))
    }

    fn observed(patch: &Patch) -> Option<Self> {
        if patch
            .rgb
            .iter()
            .filter(|p| selection_green(**p))
            .nth(20)
            .is_some()
        {
            return None;
        }
        let signal = Self::new(patch, 3);
        ((signal.energy / signal.centered.len() as f64).sqrt() >= 3.).then_some(signal)
    }

    fn error(&self, reference: &Self) -> Option<f64> {
        if reference.energy < 1. {
            return None;
        }
        let pairs = reference.centered.iter().zip(&self.centered);
        let cov = pairs.clone().map(|(a, b)| a * b).sum::<f64>();
        let gain = cov / reference.energy;
        if !(0.25..4.).contains(&gain) || cov / (reference.energy * self.energy).sqrt() < 0.94 {
            return None;
        }
        let residual = pairs.map(|(a, b)| (b - gain * a).powi(2)).sum::<f64>();
        let rms = (residual / self.centered.len() as f64).sqrt();
        (rms < 4.5).then_some(rms)
    }
}

fn ordinary_cover_registered(
    frame: &RgbaImage,
    tile: Rect,
    patch: &Patch,
    references: &References,
    scale: f64,
) -> bool {
    let max = patch
        .average
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    let min = patch.average.iter().copied().fold(f64::INFINITY, f64::min);
    if max - min < 20.0
        || patch
            .rgb
            .iter()
            .filter(|p| selection_green(**p))
            .nth(20)
            .is_some()
    {
        return false;
    }
    // Fixed viewport geometry can place the far cell edge a few source
    // pixels from the rasterized bevel. Register that UI contour locally.
    for dy in [
        0.0, -0.5, 0.5, -1.0, 1.0, -1.5, 1.5, -2.0, 2.0, -2.5, 2.5, -3.0, 3.0,
    ] {
        for dx in [
            0.0, -0.5, 0.5, -1.0, 1.0, -1.5, 1.5, -2.0, 2.0, -2.5, 2.5, -3.0, 3.0,
        ] {
            if dx == 0. && dy == 0. {
                continue; // the unshifted patch already failed hidden_error
            }
            let p = Patch::read(
                frame,
                Rect {
                    x: tile.x + dx * scale,
                    y: tile.y + dy * scale,
                    ..tile
                },
            );
            if CoverSignal::observed(&p).is_some_and(|signal| {
                references
                    .cover_channels
                    .iter()
                    .any(|r| signal.error(r).is_some())
            }) {
                return true;
            }
        }
    }
    false
}

// On already confirmed covers the fill is artwork-dependent. Check the four
// uninterrupted border strokes, then register just the centre tick (it can
// float slightly inside the frame). Neither green art nor a border suffices.
fn tick_center(patch: &Patch) -> Option<(f64, f64)> {
    let (mut x_sum, mut y_sum, mut count) = (0, 0, 0);
    for y in 8..25 {
        for x in 8..25 {
            if selection_green(patch.rgb[y * PATCH_SIZE + x]) {
                x_sum += x;
                y_sum += y;
                count += 1;
            }
        }
    }
    // Same independent central-ink requirement as selected_cover_present.
    (count >= 20).then(|| (x_sum as f64 / count as f64, y_sum as f64 / count as f64))
}

pub(crate) fn selected_tiles(frame: &RgbaImage, grid: [f64; 4], covered: u64) -> u64 {
    let Some(reference) = shared_references().map(|r| &r.selected_cover) else { return 0 };
    let Some((cx, cy)) = tick_center(reference) else { return 0 };
    let (w, h) = (frame.width() as f64, frame.height() as f64);
    let board = Rect { x: grid[0] * w, y: grid[1] * h, w: grid[2] * w, h: grid[3] * h };
    let mut marks = 0;
    for i in 0..CELL_COUNT {
        if covered & (1 << i) == 0 { continue; }
        let tile = board.cell(i);
        let patch = Patch::read(frame, tile);
        let Some((x, y)) = tick_center(&patch) else { continue };
        let green = |u: usize, v: usize| selection_green(patch.rgb[v * PATCH_SIZE + u]);
        // A different subpixel sampling phase can shift a stroke one row
        // inside the three-pixel edge band. Exclude the rounded corners.
        if !(4..28).all(|i| {
            (0..3).any(|j| green(i,j)) && (29..32).any(|j| green(i,j))
                && (0..3).any(|j| green(j,i)) && (29..32).any(|j| green(j,i))
        }) { continue; }
        let centered = Patch::read(frame, Rect {
            x: tile.x + (x - cx) * tile.w / PATCH_SIZE as f64,
            y: tile.y + (y - cy) * tile.h / PATCH_SIZE as f64,
            ..tile
        });
        if green_mask_iou(&centered, reference, [8, 8, 25, 25]) >= 0.78 {
            marks |= 1 << i;
        }
    }
    marks
}

fn selected_cover_present(
    frame: &RgbaImage,
    tile: Rect,
    initial: &Patch,
    references: &References,
    scale: f64,
) -> bool {
    let lime_pixels = initial
        .rgb
        .iter()
        .filter(|pixel| selection_green(**pixel))
        .count();
    let center_lime = (8..25)
        .flat_map(|y| (8..25).map(move |x| y * PATCH_SIZE + x))
        .filter(|index| selection_green(initial.rgb[*index]))
        .count();
    if lime_pixels < 100 || center_lime < 20 {
        return false;
    }
    const OFFSETS: [f64; 13] = [
        0.0, -0.5, 0.5, -1.0, 1.0, -1.5, 1.5, -2.0, 2.0, -2.5, 2.5, -3.0, 3.0,
    ];
    for dx in OFFSETS {
        for dy in OFFSETS {
            let shifted = Rect {
                x: tile.x + dx * scale,
                y: tile.y + dy * scale,
                ..tile
            };
            let patch = Patch::read(frame, shifted);
            let reference = &references.selected_cover;
            // All four frame sides and the exact tick-shaped mask must agree.
            // Green sprites, a border alone, or a tick alone are insufficient.
            if green_mask_iou(&patch, reference, [8, 8, 25, 25]) < 0.78 {
                continue;
            }
            if [
                [0, 0, 32, 3],
                [0, 29, 32, 32],
                [0, 0, 3, 32],
                [29, 0, 32, 32],
            ]
            .iter()
            .any(|region| green_mask_iou(&patch, reference, *region) < 0.65)
            {
                continue;
            }
            // Cover colors have different bevel contrast in each channel.
            // Reuse their grayscale/RGB contours with identical affine-fit
            // bounds; the observed grayscale must still exhibit that shape.
            if cover_contour_agrees(&patch, reference, None)
                || references.hidden.iter().any(|cover| {
                    [None, Some(0), Some(1), Some(2)]
                        .iter()
                        .any(|channel| cover_contour_agrees(&patch, cover, *channel))
                })
            {
                return true;
            }
        }
    }
    false
}

#[derive(Clone, Copy)]
struct Difference {
    mean: f64,
    medium_fraction: f64,
    large_fraction: f64,
}

fn mean_rgb_difference(a: &Patch, b: &Patch) -> f64 {
    a.average
        .iter()
        .zip(b.average.iter())
        .map(|(a, b)| (a - b).abs())
        .sum::<f64>()
        / 3.0
}

impl Difference {
    fn is_cover(&self) -> bool {
        self.mean < 15.0 && self.large_fraction < 0.09
    }
}

impl Default for Difference {
    fn default() -> Self {
        Self {
            mean: 255.0,
            medium_fraction: 1.0,
            large_fraction: 1.0,
        }
    }
}

fn difference(a: &Patch, b: &Patch, begin: usize, end: usize) -> Difference {
    let (mut total, mut medium, mut large, mut count) = (0.0, 0, 0, 0);
    for y in begin..end {
        for x in begin..end {
            let i = y * PATCH_SIZE + x;
            let mut delta = 0;
            for channel in 0..3 {
                delta += (a.rgb[i][channel] as i32 - b.rgb[i][channel] as i32).unsigned_abs();
            }
            let delta = delta as f64 / 3.0;
            total += delta;
            medium += usize::from(delta > 15.0);
            large += usize::from(delta > 40.0);
            count += 1;
        }
    }
    Difference {
        mean: total / count as f64,
        medium_fraction: medium as f64 / count as f64,
        large_fraction: large as f64 / count as f64,
    }
}

#[derive(Clone, Copy)]
pub(crate) enum LayoutAnchor {
    Center,
    Bottom,
}

/// The native 4:3 client keeps the 16:9 artwork scale: the board/HUD are
/// vertically centered and the three cards are bottom anchored. Keep the
/// actual content rectangle separate from these shared vision/OCR regions.
/// See fixtures/pc-global-four-three-provenance.md for measured native pairs.
pub(crate) fn layout_region(content: [f64; 4], anchor: LayoutAnchor) -> [f64; 4] {
    let [x, y, w, h] = content;
    if (w / h - 4.0 / 3.0).abs() > 0.001 {
        return content;
    }
    let layout_height = w * 9.0 / 16.0;
    let extra = h - layout_height;
    let offset = match anchor {
        LayoutAnchor::Center => extra / 2.0,
        LayoutAnchor::Bottom => extra,
    };
    [x, y + offset, w, layout_height]
}

fn anchored_viewport(viewport: Rect, anchor: LayoutAnchor) -> Rect {
    let [x, y, w, h] = layout_region([viewport.x, viewport.y, viewport.w, viewport.h], anchor);
    Rect { x, y, w, h }
}

fn viewport_sample(frame: &RgbaImage, viewport: Rect, x: f64, y: f64) -> [u8; 3] {
    sample(
        frame,
        viewport.x + x * viewport.w / 1920.0,
        viewport.y + y * viewport.h / 1080.0,
    )
}

fn sample(frame: &RgbaImage, x: f64, y: f64) -> [u8; 3] {
    let x = x.clamp(0.0, frame.width().saturating_sub(1) as f64);
    let y = y.clamp(0.0, frame.height().saturating_sub(1) as f64);
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = (x0 + 1).min(frame.width() - 1);
    let y1 = (y0 + 1).min(frame.height() - 1);
    let tx = x - x0 as f64;
    let ty = y - y0 as f64;
    let (a, b) = (frame.get_pixel(x0, y0), frame.get_pixel(x1, y0));
    let (c, d) = (frame.get_pixel(x0, y1), frame.get_pixel(x1, y1));
    std::array::from_fn(|channel| {
        let top = a[channel] as f64 * (1.0 - tx) + b[channel] as f64 * tx;
        let bottom = c[channel] as f64 * (1.0 - tx) + d[channel] as f64 * tx;
        (top * (1.0 - ty) + bottom * ty).round() as u8
    })
}

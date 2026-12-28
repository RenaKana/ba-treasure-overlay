export const BOARD_COLUMNS = 9;
export const BOARD_ROWS = 5;
export const BOARD_SIZE = BOARD_COLUMNS * BOARD_ROWS;

export interface CoverReferenceInfo {
  count: number;
  images: string[];
  error?: string;
}

export interface CoverSelection {
  token: number;
  images: string[];
}

/** Coordinates are normalized against the complete captured frame. */
export interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface ItemSpec {
  width: number;
  height: number;
  remaining_count: number;
}

/** Coordinates are zero-based cells within the 9 by 5 board. */
export interface GridPlacement {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface CompletedObject extends GridPlacement {
  item_index: number | null;
}

export interface PlacementConstraint {
  anchor: number;
  item_index: number;
  placements: GridPlacement[];
}

export interface InferredPlacement extends GridPlacement {
  item_index: number;
}

/** The per-frame projection includes both solid and dashed footprints. */
export interface BoardReview {
  reason: string;
  cells: CellState[];
  unread: number[];
  rejected: number[];
  placed: InferredPlacement[];
  tentative: InferredPlacement[];
  input: { cells: ObservedCell[]; items: ItemSpec[]; placements: InferredPlacement[] } | null;
}

export interface CaptureVersion {
  session_id: number;
  round_epoch: number;
  revision: number;
}

export type CellState =
  | 'unknown'
  | 'empty'
  | 'item0'
  | 'item1'
  | 'item2'
  | 'completed'
  | 'uncertain';

export type ObservedCell = Exclude<CellState, 'uncertain'>;
export type FinishCorrection =
  | { index: number; value: true | null }
  | { index: number; value: false; count: number };
export interface ParameterCorrection {
  kind: 'parameters';
  remaining?: number;
  auto_remaining?: true;
  round?: string;
  auto_round?: true;
  finish?: FinishCorrection[];
}

export type RecoveryAction =
  | ParameterCorrection
  | { kind: 'retry' | 'undo' | 'reanalyze' }
  | { kind: 'place' | 'reject'; index: number; placement: InferredPlacement }
  | { kind: 'label'; index: number; cell: ObservedCell }
  | { kind: 'auto'; index: number };

export type UpdateMode = 'manual' | 'auto';
export type CaptureStatus =
  | 'manual'
  | 'searching'
  | 'ready'
  | 'uncertain'
  | 'waiting_item'
  | 'paused'
  | 'away'
  | 'error';

export interface CaptureState extends CaptureVersion {
  recovery?: {
    can_undo: boolean;
    marks: number[];
    notice: string;
    edited_items: number[];
    tracking_remaining?: boolean;
    manual_round?: boolean;
    finish_overrides?: [boolean | null, boolean | null, boolean | null];
    excluded_placements?: InferredPlacement[];
  };
  review?: BoardReview;
  status: CaptureStatus;
  update_mode: UpdateMode;
  refreshing: boolean;
  captured_at_ms: number | null;
  message: string;
  frame_url: string;
  width: number;
  height: number;
  board: Rect | null;
  /** Absolute source-frame pixels, shared by native vision and OCR. */
  content_rect_px?: [number, number, number, number] | null;
  cells: CellState[];
  items: ItemSpec[];
  completed_objects: CompletedObject[];
  candidate_constraints: PlacementConstraint[];
  /** Resolved partial-item footprints, separate from the observed cells. */
  partial_placements: InferredPlacement[];
  reference_ready: [boolean, boolean, boolean];
  card_fingerprints: [string | null, string | null, string | null];
  finish: [boolean, boolean, boolean];
  remaining: number | null;
  round: string | null;
  confirmed: boolean;
}

export interface WindowChoice {
  hwnd: number;
  title: string;
}

export type Precision = 'exact' | 'sampled';

export interface SolverInput {
  items: ItemSpec[];
  cells: ObservedCell[];
  candidate_constraints: PlacementConstraint[];
  excluded_placements?: InferredPlacement[];
}

export interface SolverResult {
  probs: number[][];
  error: string;
  precision: Precision | null;
  total_patterns: string;
  samples: number;
  inferred_placements: InferredPlacement[];
}

export interface SolverRequest extends CaptureVersion {
  input: SolverInput;
}

export interface SolverResponse extends SolverResult, CaptureVersion {}

export interface OverlayResult extends CaptureVersion {
  probabilities: number[];
  cells: CellState[];
  precision: Precision | 'reference';
  message: string;
  inferred_placements: InferredPlacement[];
  emphasize_best: boolean;
}

export interface OverlayState extends CaptureVersion {
  client_board?: Rect | null;
  review?: BoardReview;
  probabilities: number[];
  cells: CellState[];
  precision: string;
  message: string;
  visible: boolean;
  inferred_placements: InferredPlacement[];
  emphasize_best: boolean;
}

export interface RefreshControlState extends CaptureVersion {
  refreshing: boolean;
  enabled: boolean;
  attention: boolean;
  message: string;
}

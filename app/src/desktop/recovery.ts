import {
  BOARD_COLUMNS, BOARD_ROWS, type CaptureState, type InferredPlacement, type ItemSpec,
} from './contracts.ts';
import { itemFitsBoard } from './logic.ts';

// Switching focus to the helper can advance the revision without changing the board.
export function editBoardKey(state: CaptureState): string {
  return JSON.stringify([
    state.session_id, state.round_epoch, state.round, state.remaining, state.cells,
    state.finish, state.recovery?.manual_round, state.recovery?.tracking_remaining,
    state.recovery?.finish_overrides,
    state.review?.cells, state.items, state.board, state.recovery?.marks,
    state.review?.placed ?? state.partial_placements, state.review?.tentative,
  ]);
}

export function placementAt(state: CaptureState, index: number) {
  const x = index % BOARD_COLUMNS;
  const y = Math.floor(index / BOARD_COLUMNS);
  const placements = state.review
    ? [...state.review.placed, ...state.review.tentative]
    : state.partial_placements;
  return placements.find(p => x >= p.x && x < p.x + p.width && y >= p.y && y < p.y + p.height);
}

// A covered end selects its item, not a new reveal. The clicked cell remains
// the target for explicit single-cell edits and for replacing the old box.
export function categoryAnchor(state: CaptureState, index: number): number | null {
  const cells = state.review?.cells ?? state.cells;
  if (cells[index] !== 'unknown') return index;
  const p = placementAt(state, index);
  if (!p) return null;
  let distance = Infinity;
  let nearest = null;
  for (let y = p.y; y < p.y + p.height; y++) {
    for (let x = p.x; x < p.x + p.width; x++) {
      const i = y * BOARD_COLUMNS + x;
      if (cells[i] !== 'uncertain' && !cells[i].startsWith('item')) continue;
      const d = (x - index % BOARD_COLUMNS) ** 2 + (y - Math.floor(index / BOARD_COLUMNS)) ** 2;
      if (d < distance) { nearest = i; distance = d; }
    }
  }
  return nearest;
}

export function movePlacement(p: InferredPlacement, x: number, y: number): InferredPlacement {
  return {
    ...p,
    x: Math.max(0, Math.min(BOARD_COLUMNS - p.width, x)),
    y: Math.max(0, Math.min(BOARD_ROWS - p.height, y)),
  };
}

export function rotatePlacement(p: InferredPlacement): InferredPlacement {
  if (p.width > BOARD_ROWS || p.height > BOARD_COLUMNS || p.width === p.height) return p;
  return movePlacement({ ...p, width: p.height, height: p.width },
    p.x + Math.trunc((p.width - p.height) / 2), p.y + Math.trunc((p.height - p.width) / 2));
}

export function previewPlacement(item: ItemSpec, item_index: number, index: number) {
  let { width, height } = item;
  if (!itemFitsBoard(width, height)) return null;
  if (height > BOARD_ROWS) [width, height] = [height, width];
  return movePlacement({ item_index, width, height, x: 0, y: 0 },
    index % BOARD_COLUMNS - Math.floor(width / 2),
    Math.floor(index / BOARD_COLUMNS) - Math.floor(height / 2));
}

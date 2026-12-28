import { BOARD_SIZE, type CaptureState, type ParameterCorrection } from './contracts.ts';

// Untouched fields are absent, even if another reading is unavailable or invalid.
// A deliberate null releases just that override. Zero is a valid remaining count.
export interface ParameterDraft {
  remaining?: string | null;
  round?: string | null;
  finish?: Record<number, { value: boolean; count: string } | null>;
}

export function canEditParameters(capture: CaptureState | null): boolean {
  return capture?.captured_at_ms != null;
}

function integer(value: string, min: number, max: number): boolean {
  return /^[0-9]+$/.test(value) && Number(value) >= min && Number(value) <= max;
}

export function parameterChange(draft: ParameterDraft): { action: ParameterCorrection | null; error?: string } {
  const action: ParameterCorrection = { kind: 'parameters' };
  if (draft.remaining === null) action.auto_remaining = true;
  else if (draft.remaining !== undefined) {
    if (!integer(draft.remaining, 0, BOARD_SIZE)) return { action: null, error: '剩余格数须为 0–45 的整数' };
    action.remaining = Number(draft.remaining);
  }
  if (draft.round === null) action.auto_round = true;
  else if (draft.round !== undefined) {
    if (!integer(draft.round, 1, 9999)) return { action: null, error: '轮次须为 1–9999 的整数' };
    action.round = String(Number(draft.round));
  }
  for (const [key, edit] of Object.entries(draft.finish ?? {})) {
    const index = Number(key);
    const finish = action.finish ??= [];
    if (edit?.value === false) {
      if (!integer(edit.count, 1, 7)) return { action: null, error: '未完成的物品请填写 1–7 件' };
      finish.push({ index, value: false, count: Number(edit.count) });
    } else {
      finish.push({ index, value: edit?.value ?? null });
    }
  }
  return { action: Object.keys(action).length > 1 ? action : null };
}

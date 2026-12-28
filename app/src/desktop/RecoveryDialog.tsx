import { forwardRef, useImperativeHandle, useRef, useState, type PointerEvent } from 'react';
import { BOARD_COLUMNS, BOARD_ROWS, BOARD_SIZE, type CaptureState, type InferredPlacement, type RecoveryAction } from './contracts.ts';
import { translateDesktopMessage, useDesktopI18n } from './desktopI18n.ts';
import { categoryAnchor, editBoardKey, movePlacement, placementAt, previewPlacement, rotatePlacement } from './recovery.ts';

const types = ['item0', 'item1', 'item2'] as const;

interface Draft {
  boardKey: string;
  index: number;
  anchor: number | null;
  item: number;
  placement: InferredPlacement | null;
}

function FootprintPreview({ capture, draft, onMove }: {
  capture: CaptureState;
  draft: Draft;
  onMove: (placement: InferredPlacement) => void;
}) {
  const { t } = useDesktopI18n();
  const { placement, index, anchor } = draft;
  const board = capture.board;
  const drag = useRef<{ x: number; y: number; id: number } | null>(null);
  const point = (event: PointerEvent<HTMLDivElement>) => {
    const bounds = event.currentTarget.getBoundingClientRect();
    return {
      x: Math.floor((event.clientX - bounds.left) * BOARD_COLUMNS / bounds.width),
      y: Math.floor((event.clientY - bounds.top) * BOARD_ROWS / bounds.height),
    };
  };
  const cells = capture.review?.cells ?? capture.cells;
  return <div className="ba-edit-board" tabIndex={0} role="group" aria-label={t('拖动或用方向键移动占格')}
    onKeyDown={event => {
      if (!placement || !['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].includes(event.key)) return;
      event.preventDefault();
      onMove(movePlacement(placement,
        placement.x + Number(event.key === 'ArrowRight') - Number(event.key === 'ArrowLeft'),
        placement.y + Number(event.key === 'ArrowDown') - Number(event.key === 'ArrowUp')));
    }}
    onPointerDown={event => {
      if (!placement || event.button !== 0 || !event.isPrimary) return;
      const { x, y } = point(event);
      const inside = x >= placement.x && x < placement.x + placement.width &&
        y >= placement.y && y < placement.y + placement.height;
      const next = inside ? placement : movePlacement(placement, x - Math.floor(placement.width / 2), y - Math.floor(placement.height / 2));
      drag.current = { x: x - next.x, y: y - next.y, id: event.pointerId };
      event.currentTarget.setPointerCapture(event.pointerId);
      if (!inside) onMove(next);
    }}
    onPointerMove={event => {
      if (!placement || drag.current?.id !== event.pointerId) return;
      const { x, y } = point(event);
      const next = movePlacement(placement, x - drag.current.x, y - drag.current.y);
      if (next.x !== placement.x || next.y !== placement.y) onMove(next);
    }}
    onLostPointerCapture={() => { drag.current = null; }}
  >
    {board && capture.frame_url && <img draggable={false} alt="" src={capture.frame_url} style={{
      width: `${100 / board.width}%`, height: `${100 / board.height}%`,
      left: `${-100 * board.x / board.width}%`, top: `${-100 * board.y / board.height}%`,
    }} />}
    {Array.from({ length: BOARD_SIZE }, (_, i) => <span key={i}
      className={(anchor ?? index) === i ? 'is-origin' : index === i ? 'is-clicked' : undefined}>
      {!capture.frame_url && cells[i] !== 'unknown' && (cells[i] === 'completed' ? '✓' : cells[i] === 'empty' ? t('空') : '?')}
    </span>)}
    {placement && <div className="ba-edit-footprint" data-item={draft.item} style={{
      left: `${placement.x * 100 / BOARD_COLUMNS}%`, top: `${placement.y * 100 / BOARD_ROWS}%`,
      width: `${placement.width * 100 / BOARD_COLUMNS}%`, height: `${placement.height * 100 / BOARD_ROWS}%`,
    }} />}
  </div>;
}

interface Props {
  capture: CaptureState;
  error: string;
  busy: boolean;
  recover: (action: RecoveryAction, key: string) => Promise<boolean>;
  resetRound: (expectedEpoch: number) => Promise<boolean>;
}

export interface RecoveryDialogHandle { open: (index: number | null) => void }

export default forwardRef<RecoveryDialogHandle, Props>(function RecoveryDialog({ capture, error, busy, recover, resetRound }, ref) {
  const { t } = useDesktopI18n();
  const dialog = useRef<HTMLDialogElement>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [resetEpoch, setResetEpoch] = useState(0);

  useImperativeHandle(ref, () => ({
    open(index) {
      if (index === null) {
        setResetEpoch(capture.round_epoch);
        setDraft(null);
      } else {
        const current = placementAt(capture, index);
        const cell = (capture.review?.cells ?? capture.cells)[index];
        const item = current?.item_index ?? Math.max(0, types.findIndex(type => type === cell));
        setDraft({
          index, item, anchor: categoryAnchor(capture, index), boardKey: editBoardKey(capture),
          placement: current ?? previewPlacement(capture.items[item], item, index),
        });
      }
      dialog.current?.showModal();
    },
  }), [capture]);

  const stale = draft ? draft.boardKey !== editBoardKey(capture) : resetEpoch !== capture.round_epoch;
  const disabled = busy || stale;
  const close = () => dialog.current?.close();
  async function submit(action: RecoveryAction) {
    if (!disabled && draft && await recover(action, draft.boardKey)) close();
  }
  const { index = 0, placement, anchor = null } = draft ?? {};
  const redirected = anchor !== null && anchor !== index;
  const position = (i: number) => ({ row: Math.floor(i / BOARD_COLUMNS) + 1, column: i % BOARD_COLUMNS + 1 });
  const original = draft && placementAt(capture, index);
  const canReject = original && placement && original.item_index === placement.item_index &&
    original.x === placement.x && original.y === placement.y && original.width === placement.width && original.height === placement.height;
  return <dialog ref={dialog} className={`ba-recovery-dialog${draft ? '' : ' is-reset'}`} aria-labelledby="ba-edit-title"
    onCancel={event => { if (busy) event.preventDefault(); }}>
    <header>
      <h2 id="ba-edit-title">{!draft ? t('重置轮次') : redirected
        ? t('物品类别：第 {{row}} 行，第 {{column}} 列（白色虚线）', position(anchor))
        : t('校正第 {{row}} 行，第 {{column}} 列', position(index))}</h2>
      <button type="button" className="ba-button ba-icon-button" aria-label={t('关闭')} disabled={busy} onClick={close}>×</button>
    </header>
    {draft ? <>
      <div className="ba-edit-items">
        {capture.items.map((item, i) => <button key={i} type="button" disabled={disabled}
          className={`ba-item-filter ba-item-${i}${draft.item === i ? ' is-selected' : ''}`}
          aria-pressed={draft.item === i}
          onClick={() => setDraft({ ...draft, item: i, placement: previewPlacement(item, i, anchor ?? index) })}>
          <span className="ba-item-chip">{i + 1}</span>{t('物品 {{item}}', { item: i + 1 })}
          <span>{item.width > 0 && item.height > 0 ? `${item.width} × ${item.height}` : '—'}</span>
        </button>)}
      </div>
      <FootprintPreview capture={capture} draft={draft} onMove={next => !disabled && setDraft({ ...draft, placement: next })} />
      <div className="ba-edit-tools">
        <span>{t(placement ? '拖动或用方向键移动占格' : '请先校正物品尺寸')}</span>
        <button type="button" className="ba-button" disabled={disabled || !placement || rotatePlacement(placement) === placement}
          onClick={() => placement && setDraft({ ...draft, placement: rotatePlacement(placement) })}>{t('旋转')}</button>
        <button type="button" className="ba-button" disabled={disabled || !canReject}
          onClick={() => original && void submit({ kind: 'reject', index, placement: original })}>{t('否决此占格')}</button>
      </div>
      <div className="ba-edit-tools ba-edit-cell">
        <span>{redirected ? t('单格：第 {{row}} 行，第 {{column}} 列（白点）', position(index)) : t('白色虚线格')}</span>
        {(['empty', 'completed', 'unknown'] as const).map(cell => <button type="button" key={cell} className="ba-button"
          disabled={disabled} onClick={() => { void submit({ kind: 'label', index, cell }); }}>
          {t(cell === 'empty' ? '空格' : cell === 'completed' ? '已完成' : '未翻')}
        </button>)}
        <button type="button" className="ba-button" disabled={disabled}
          onClick={() => { void submit({ kind: 'auto', index }); }}>{t('恢复自动')}</button>
      </div>
    </> : <p>{t('将清除本轮所有手动校正和撤销记录，不会切换游戏轮次。')}</p>}
    {!busy && (stale || error) && <div className="ba-error" role="alert">
      {stale ? t('棋盘已变化，请重新打开校正窗口') : translateDesktopMessage(error, t)}
    </div>}
    <footer>
      <button className="ba-button" type="button" disabled={busy} onClick={close}>{t('取消')}</button>
      {draft ? <>
        <button className="ba-button" type="button" disabled={disabled || anchor === null}
          title={anchor === null ? t('请先选择已露出的物品碎片') : undefined}
          onClick={() => { if (anchor !== null) void submit({ kind: 'label', index: anchor, cell: types[draft.item] }); }}>{t('仅确认类别')}</button>
        <button className="ba-button ba-button-primary" type="button" disabled={disabled || !placement}
          onClick={() => placement && void submit({ kind: 'place', index, placement })}>{t('确认占格')}</button>
      </> : <button className="ba-button" type="button" disabled={disabled} onClick={async () => {
        if (await resetRound(resetEpoch)) close();
      }}>{t('清除校正并重置')}</button>}
    </footer>
  </dialog>;
});

import { BOARD_COLUMNS, BOARD_SIZE, type BoardReview, type InferredPlacement, type OverlayState } from './contracts.ts';
import { bestCells, percent } from './logic.ts';
import { useDesktopI18n } from './desktopI18n.ts';

export function InferenceLayer({ placements, tentative = false }: { placements: InferredPlacement[]; tentative?: boolean }) {
  const { t } = useDesktopI18n();
  if (placements.length === 0) return null;
  return <div className={`ba-inference-layer${tentative ? ' is-tentative' : ''}`} aria-label={t(tentative ? '模型候选' : '已定位物品占格')}>
    {placements.map((placement) => <div
      className="ba-inferred-placement"
      key={`${placement.item_index}:${placement.x}:${placement.y}:${placement.width}:${placement.height}`}
      data-inferred-item={placement.item_index}
      title={t(tentative ? '物品 {{item}} 的候选占格' : '物品 {{item}} 的已定位占格', { item: placement.item_index + 1 })}
      style={{
        gridColumn: `${placement.x + 1} / span ${placement.width}`,
        gridRow: `${placement.y + 1} / span ${placement.height}`,
      }}
    ><span>{t(tentative ? '候选 {{item}}' : '物品 {{item}}', { item: placement.item_index + 1 })}</span></div>)}
  </div>;
}

export function ReviewLayer({ review }: { review?: BoardReview }) {
  const { t } = useDesktopI18n();
  if (!review) return null;
  return <>
    <InferenceLayer placements={review.tentative} tentative />
    <div className="ba-inference-layer ba-review-layer">
      {(['unread', 'rejected'] as const).map(kind => review[kind].map(index => <div
        key={kind + index} className={`ba-review-mark is-${kind}`} data-cell={index}
        aria-label={t(kind === 'unread' ? '未识别' : '未通过校验')}
        style={{ gridColumn: index % BOARD_COLUMNS + 1, gridRow: Math.floor(index / BOARD_COLUMNS) + 1 }}
      ><b>{kind === 'unread' ? '?' : '!'}</b></div>))}
    </div>
  </>;
}

export function OverlayView({ overlay }: { overlay: OverlayState }) {
  const { t } = useDesktopI18n();
  const updating = overlay.precision === 'updating';
  const reference = overlay.precision === 'reference';
  const best = bestCells(overlay.probabilities, overlay.cells, overlay.review?.cells, overlay.precision);
  const complete = overlay.probabilities.length === BOARD_SIZE && overlay.cells.length === BOARD_SIZE;
  return <main className="ba-overlay" aria-label={t('棋盘概率提示')}>
    {overlay.visible && <>
      {complete && <>
        <div className={reference ? 'ba-overlay-grid is-reference' : 'ba-overlay-grid'}>{overlay.cells.map((cell, index) => <div key={index} className={`ba-overlay-cell${cell === 'unknown' && best.has(index) ? ' is-best' : ''}${overlay.emphasize_best && best.has(index) ? ' is-emphasized' : ''}`}>
          {cell === 'unknown' && (!overlay.review || overlay.review.cells[index] === 'unknown') &&
            Number.isFinite(overlay.probabilities[index]) && <span>{percent(overlay.probabilities[index])}</span>}
        </div>)}</div>
      </>}
      <InferenceLayer placements={overlay.review?.input ? overlay.review.placed : overlay.inferred_placements} />
      <ReviewLayer review={overlay.review} />
      {updating && <span className="ba-overlay-updating">{t('更新中')}</span>}
      {reference && complete && <span className="ba-overlay-updating ba-overlay-reference">{t('参考概率')}</span>}
    </>}
  </main>;
}


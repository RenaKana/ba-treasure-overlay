import { forwardRef, useImperativeHandle, useLayoutEffect, useRef, useState } from 'react';
import type { CaptureState, RecoveryAction } from './contracts.ts';
import { translateDesktopMessage, useDesktopI18n } from './desktopI18n.ts';
import { canEditParameters, parameterChange, type ParameterDraft } from './parameters.ts';
import { editBoardKey } from './recovery.ts';

interface Props {
  capture: CaptureState;
  error: string;
  busy: boolean;
  recover: (action: RecoveryAction, key: string) => Promise<boolean>;
}

export interface ParameterDialogHandle { open: () => void }

export default forwardRef<ParameterDialogHandle, Props>(function ParameterDialog({ capture, error, busy, recover }, ref) {
  const { t } = useDesktopI18n();
  const dialog = useRef<HTMLDialogElement>(null);
  const remainingInput = useRef<HTMLInputElement>(null);
  // Keep the readings the user opened, not the latest background recognition.
  const [snapshot, setSnapshot] = useState<{ source: CaptureState; key: string } | null>(null);
  const [draft, setDraft] = useState<ParameterDraft>({});
  useImperativeHandle(ref, () => ({
    open() {
      setSnapshot({ source: capture, key: editBoardKey(capture) });
      setDraft({});
    },
  }), [capture]);
  useLayoutEffect(() => {
    if (!snapshot) return;
    dialog.current?.showModal();
    remainingInput.current?.focus();
    remainingInput.current?.select();
  }, [snapshot]);

  const source = snapshot?.source ?? capture;
  const stale = snapshot && snapshot.key !== editBoardKey(capture);
  const disabled = busy || !!stale || !canEditParameters(capture);
  const close = () => dialog.current?.close();
  const { action, error: invalid } = parameterChange(draft);
  const problem = stale ? '棋盘已变化，请重新打开校正窗口'
    : !canEditParameters(capture) ? '请先读取游戏画面' : invalid || error;
  const tracking = draft.remaining !== undefined ? draft.remaining !== null : !!source.recovery?.tracking_remaining;
  const manualRound = draft.round !== undefined ? draft.round !== null : !!source.recovery?.manual_round;
  const restore = (manual: boolean, onRestore: () => void) =>
    <button className="ba-button ba-button-small ba-parameter-auto" type="button"
      disabled={disabled || !manual} onClick={onRestore}>{t(manual ? '恢复自动' : '自动')}</button>;

  return <dialog ref={dialog} className="ba-recovery-dialog ba-parameter-dialog" aria-labelledby="ba-parameter-title"
    onCancel={event => { if (busy) event.preventDefault(); }}>
    <form noValidate onSubmit={async event => {
      event.preventDefault();
      if (!disabled && action && snapshot && await recover(action, snapshot.key)) close();
    }}>
      <header>
        <h2 id="ba-parameter-title">{t('校正参数')}</h2>
        <button type="button" className="ba-button ba-icon-button" aria-label={t('关闭')} disabled={busy} onClick={close}>×</button>
      </header>
      <div className="ba-parameter-row" role="group" aria-labelledby="ba-remaining-label">
        <label id="ba-remaining-label" htmlFor="ba-remaining">{t('剩余格数')} <span>{t(tracking ? '跟随翻格' : '校正后跟随翻格')}</span></label>
        <input id="ba-remaining" ref={remainingInput} inputMode="numeric" placeholder={draft.remaining === null ? t('自动') : '0–45'}
          aria-label={t('剩余格数')} disabled={disabled} onFocus={event => event.target.select()}
          value={draft.remaining === null ? '' : draft.remaining ?? (source.remaining != null && source.remaining >= 0 ? source.remaining : '')}
          onChange={event => setDraft({ ...draft, remaining: event.target.value })} />
        {restore(tracking, () => setDraft({ ...draft, remaining: source.recovery?.tracking_remaining ? null : undefined }))}
      </div>
      <div className="ba-parameter-row" role="group" aria-labelledby="ba-round-label">
        <label id="ba-round-label" htmlFor="ba-round">{t('当前轮次')}</label>
        <input id="ba-round" inputMode="numeric" placeholder={draft.round === null ? t('自动') : '1–9999'}
          disabled={disabled} onFocus={event => event.target.select()}
          value={draft.round === null ? '' : draft.round ?? source.round ?? ''}
          onChange={event => setDraft({ ...draft, round: event.target.value })} />
        {restore(manualRound, () => setDraft({ ...draft, round: source.recovery?.manual_round ? null : undefined }))}
      </div>
      <div className="ba-finish-head"><span>{t('物品完成状态')}</span><span>{t('剩余件数')}</span></div>
      {source.finish.map((finish, index) => {
        const original = source.recovery?.finish_overrides?.[index];
        const edit = draft.finish?.[index];
        const manual = edit === undefined ? original != null : edit !== null;
        const done = edit === null ? null : edit?.value ?? original ?? finish;
        const reading = source.items[index]?.remaining_count;
        const count = edit?.count ?? (reading > 0 ? String(reading) : '');
        const item = t('物品 {{item}}', { item: index + 1 });
        const change = (value: boolean, next = count) => {
          setDraft({ ...draft, finish: { ...draft.finish, [index]: { value, count: next } } });
        };
        return <div key={index} role="group" aria-label={item} className="ba-parameter-row ba-finish-row">
          <span className={`ba-item-${index} is-selected`}><span className="ba-item-chip">{index + 1}</span>{item}</span>
          <div className="ba-mode-switch" data-finished={done}>
            {([false, true] as const).map(value => <button key={String(value)} type="button"
              className="ba-mode-button" aria-pressed={value === done} disabled={disabled}
              onClick={() => change(value)}>{t(value ? '已完成' : '未完成')}</button>)}
          </div>
          <input inputMode="numeric" aria-label={t('物品 {{item}} 的剩余件数', { item: index + 1 })}
            value={done === true ? '0' : done === null ? '' : count} disabled={disabled || done === true}
            placeholder={done === null ? t('自动') : '1–7'} onFocus={event => event.target.select()}
            onChange={event => change(false, event.target.value)} />
          {restore(manual, () => {
            const finish = { ...draft.finish };
            if (original == null) delete finish[index];
            else finish[index] = null;
            setDraft({ ...draft, finish });
          })}
        </div>;
      })}
      {!busy && problem && <div className="ba-error" role="alert">{translateDesktopMessage(problem, t)}</div>}
      <footer>
        <button className="ba-button" type="button" disabled={busy} onClick={close}>{t('取消')}</button>
        <button className="ba-button ba-button-primary" type="submit" disabled={disabled || !action}>{t('应用校正')}</button>
      </footer>
    </form>
  </dialog>;
});

import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { useDesktopI18n } from './desktopI18n.ts';
import './ShadowStatus.css';

type GpuState =
  | { mode: 'off' }
  | { mode: 'warming' | 'active'; adapter: string }
  | { mode: 'failed'; reason: string };

const GPU_PREFERENCE = 'ba-directml-enabled';

function savedGpu(): boolean {
  try { return localStorage.getItem(GPU_PREFERENCE) === '1'; }
  catch { return false; }
}

function rememberGpu(value: boolean) {
  try {
    if (value) localStorage.setItem(GPU_PREFERENCE, '1');
    else localStorage.removeItem(GPU_PREFERENCE);
  } catch { /* Private storage unavailable: session only. */ }
}

interface Status {
  gpu: GpuState;
  revision: number;
  ready: boolean;
  error: string | null;
}

export default function ShadowStatus({ restart, disabled }: { restart: () => Promise<boolean>; disabled: boolean }) {
  const { t } = useDesktopI18n();
  const [status, setStatus] = useState<Status | null>(null);
  const [fault, setFault] = useState('');
  const [reload, setReload] = useState(0);
  useEffect(() => {
    let disposed = false;
    let unlisten: UnlistenFn | undefined;
    const accept = (next: Status) => {
      if (disposed) return;
      setStatus((prev) => prev === null || prev.revision < next.revision ? next : prev);
    };
    // Subscribe first so a slower initial snapshot cannot replace newer status.
    void listen<Status>('ml-shadow-state', ({ payload }) => accept(payload)).then(async (off) => {
      if (disposed) { off(); return; }
      unlisten = off;
      // The window can mount before setup launches the child. Its first
      // status read waits for the handshake, including an early spawn failure.
      accept(await invoke<Status>('model_startup_status'));
    }).catch((cause) => { if (!disposed) setFault(String(cause)); });
    return () => { disposed = true; unlisten?.(); };
  }, [reload]);

  const [request, setRequest] = useState<boolean | null>(null);
  const [switchError, setSwitchError] = useState('');
  const restored = useRef(false);
  const serial = useRef(Promise.resolve());
  const last = useRef(0);

  const selectGpu = useCallback((enabled: boolean) => {
    const id = ++last.current;
    setRequest(enabled);
    setSwitchError('');
    if (!enabled) rememberGpu(false);
    // Keep quick reversals in order, even if DXGI enumeration is still running.
    serial.current = serial.current.then(async () => {
      if (id !== last.current) return;
      try {
        const next = await invoke<Status>('set_gpu_acceleration', { enabled });
        setStatus(prev => prev === null || prev.revision < next.revision ? next : prev);
      } catch (cause) {
        if (id === last.current) setSwitchError(String(cause));
      } finally {
        if (id === last.current) setRequest(null);
      }
    });
  }, []);

  useEffect(() => {
    if (!status?.ready || request !== null) return;
    if (!restored.current) {
      restored.current = true;
      if (status.gpu.mode === 'off' && savedGpu()) {
        selectGpu(true);
        return;
      }
    }
    // A failed startup is not a preference to keep retrying on every launch.
    if (status.gpu.mode !== 'warming') rememberGpu(status.gpu.mode === 'active');
  }, [status, request, selectGpu]);

  const error = fault || status?.error;
  const gpu = status?.gpu;
  const active = gpu?.mode === 'active';
  const selected = request ?? (active || gpu?.mode === 'warming');
  const warming = selected && !active;
  const failure = switchError || (gpu?.mode === 'failed' && !selected ? gpu.reason : '');
  const label = error ? t('模型已停止') : !status?.ready ? t('正在加载模型')
    : warming ? t('GPU 预热中，正使用 CPU') : active ? t('DirectML 就绪') : t('模型就绪');
  const adapter = gpu && 'adapter' in gpu ? gpu.adapter : '';

  return <>
    <div className="ba-dual">
      <div className="ba-processor" role="group" aria-label={t('推理设备')} data-gpu={selected}>
        <button type="button" aria-pressed={!selected} disabled={!status?.ready}
          onClick={() => selectGpu(false)}>CPU</button>
        <button type="button" aria-pressed={selected} disabled={!status?.ready}
          title={adapter ? `DirectML · ${adapter}` : t('使用 DirectML 加速读格')}
          onClick={() => { if (!selected) selectGpu(true); }}>{t('GPU 加速')}</button>
      </div>
      <span className="ba-dual-state" role="status"
        title={adapter || t('模型优先，仅在无法定位或计算时调用原生物品识别')}
        data-state={error ? 'error' : warming ? 'warming' : status?.ready ? 'ready' : 'loading'}>
        {label}
      </span>
    </div>
    {!error && failure && <div className="ba-dual-error ba-gpu-error" role="alert">
      <details><summary>{switchError ? t('无法切换推理设备') : t('GPU 加速不可用，已使用 CPU')}</summary>
        <span>{failure}</span>
      </details>
      <button type="button" className="ba-button ba-button-small"
        onClick={() => switchError ? setSwitchError('') : selectGpu(false)}>{t('关闭')}</button>
    </div>}
    {error && <div className="ba-error ba-dual-error" role="alert">{error}
      <button type="button" className="ba-button" disabled={disabled} onClick={async () => {
        if (await restart()) {
          setFault('');
          setStatus(null);
          setReload(value => value + 1);
        }
      }}>{t('重启模型')}</button>
    </div>}
  </>;
}

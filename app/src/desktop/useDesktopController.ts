import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type {
  CaptureState,
  CaptureVersion,
  CoverReferenceInfo,
  CoverSelection,
  ItemSpec,
  OverlayResult,
  RecoveryAction,
  Rect,
  SolverResponse,
  SolverResult,
  UpdateMode,
  WindowChoice,
} from './contracts.ts';
import {
  calculationKey,
  canStartCalculation,
  chooseWindow,
  filterMask,
  isCurrentResult,
  isReference,
  projectSolverSnapshot,
  projectionKey,
  selectedProbabilities,
  shouldAcceptCapture,
  uniquePartialPlacements,
  validItems,
  validSolverResult,
} from './logic.ts';
import { armSolverTimeout } from './solverTimeout.ts';
import { editBoardKey } from './recovery.ts';

const initialItems = (): ItemSpec[] =>
  Array.from({ length: 3 }, () => ({ width: 0, height: 0, remaining_count: -1 }));

type SolverPhase = 'waiting' | 'calculating' | 'ready' | 'error';
const EMPHASIZE_BEST_STORAGE_KEY = 'ba-emphasize-best';

function storedEmphasizeBest(): boolean {
  try {
    return localStorage.getItem(EMPHASIZE_BEST_STORAGE_KEY) !== 'false';
  } catch {
    return true;
  }
}

function errorMessage(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

function solverErrorMessage(message: string): string {
  if (message.startsWith('no_valid_configuration')) return '棋盘与物品设置不一致，请校正格子或参数';
  if (message.startsWith('input_error')) return '物品参数无效，请检查尺寸和数量';
  if (message.startsWith('configuration_count_overflow')) return '棋盘布局过多，暂时无法计算';
  return message;
}

function stateToken(state: CaptureState | null): string {
  return state === null
    ? ''
    : `${state.session_id}:${state.round_epoch}:${state.revision}:${state.status}:${state.confirmed}:${state.update_mode}:${state.refreshing}`;
}

export function useDesktopController() {
  const native = isTauri();
  const [listening, setListening] = useState(false);
  const [windows, setWindows] = useState<WindowChoice[]>([]);
  const [selectedWindow, setSelectedWindow] = useState('');
  const [capture, setCapture] = useState<CaptureState | null>(null);
  const [capturing, setCapturing] = useState(false);
  const [items, setItems] = useState<ItemSpec[]>(initialItems);
  const [dirty, setDirty] = useState(false);
  const [calibrating, setCalibrating] = useState(false);
  const [overlayVisible, setOverlayVisible] = useState(true);
  const [emphasizeBest, setEmphasizeBest] = useState(storedEmphasizeBest);
  const [filters, setFilters] = useState([true, true, true]);
  const [busy, setBusy] = useState('');
  const [awaitingChange, setAwaitingChange] = useState(false);
  const [error, setError] = useState('');
  const [solverPhase, setSolverPhase] = useState<SolverPhase>('waiting');
  const [solverMessage, setSolverMessage] = useState('');
  const [result, setResult] = useState<SolverResponse | null>(null);
  const [coverReference, setCoverReference] = useState<CoverReferenceInfo>({ count: 0, images: [] });
  const [coverSelection, setCoverSelection] = useState<CoverSelection | null>(null);
  const coverSelectionRef = useRef<CoverSelection | null>(null);

  const captureRef = useRef<CaptureState | null>(null);
  const sessionRef = useRef<number | null>(null);
  const workerRef = useRef<Worker | null>(null);
  // Reuse only a worker whose last reply was complete and validated.
  // In-flight jobs keep the original cancellation and timeout paths.
  const idleWorkerRef = useRef<Worker | null>(null);
  const solvedRef = useRef<{ key: string; result: SolverResult } | null>(null);
  const manualJobRef = useRef<string | null>(null);
  const generationRef = useRef(0);
  const publishTokenRef = useRef(0);
  const publishQueueRef = useRef<Promise<void>>(Promise.resolve());
  const dirtyRef = useRef(false);
  const itemDraftRef = useRef<ItemSpec[] | undefined>(undefined);
  const calibratingRef = useRef(false);
  const overlayVisibleRef = useRef(true);
  const emphasizeBestRef = useRef(emphasizeBest);
  const barrierRef = useRef<string | null>(null);
  const filtersRef = useRef(filters);
  const busyRef = useRef('');

  useEffect(() => {
    if (!native) return;
    let disposed = false;
    void invoke<CoverReferenceInfo>('get_cover_reference').then((info) => {
      if (!disposed) setCoverReference(info);
    }).catch((cause) => { if (!disposed) setError(errorMessage(cause)); });
    return () => { disposed = true; };
  }, [native]);

  const reportSolverFailure = useCallback((version: CaptureVersion, message: string) => {
    if (!native || !isCurrentResult(version, captureRef.current)) return;
    const generation = generationRef.current;
    publishQueueRef.current = publishQueueRef.current.catch(() => undefined).then(async () => {
      if (generation !== generationRef.current || !isCurrentResult(version, captureRef.current)) return;
      await invoke('solver_failed', {
        sessionId: version.session_id,
        roundEpoch: version.round_epoch,
        revision: version.revision,
        message,
      });
    }).catch((cause) => {
      if (generation === generationRef.current && isCurrentResult(version, captureRef.current)) setError(errorMessage(cause));
    });
  }, [native]);

  const invalidate = useCallback((keepProjection = false, nativeOwnsDisplay = false) => {
    if (!keepProjection) solvedRef.current = null;
    generationRef.current += 1;
    publishTokenRef.current += 1;
    workerRef.current?.terminate();
    workerRef.current = null;
    setResult(null);
    setSolverPhase('waiting');
    setSolverMessage('');
    if (native && !nativeOwnsDisplay) {
      const token = publishTokenRef.current;
      publishQueueRef.current = publishQueueRef.current.catch(() => undefined).then(async () => {
        if (token !== publishTokenRef.current) return;
        await invoke('clear_overlay');
      }).catch((cause) => {
        if (token === publishTokenRef.current) setError(errorMessage(cause));
      });
    }
  }, [native]);

  const refreshWindows = useCallback(async () => {
    if (!native) return;
    try {
      const choices = await invoke<WindowChoice[]>('list_windows');
      setWindows(choices);
      setSelectedWindow((previous) => chooseWindow(choices, previous));
    } catch (cause) {
      setError(errorMessage(cause));
    }
  }, [native]);

  useEffect(() => {
    if (!native) return;
    let disposed = false;
    let unlisten: UnlistenFn | undefined;
    void listen<CaptureState>('capture-state', ({ payload }) => {
      if (disposed || !shouldAcceptCapture(captureRef.current, payload, sessionRef.current)) {
        return;
      }
      const previous = captureRef.current;
      const newSession = previous?.session_id !== payload.session_id;
      const newRound = previous?.round_epoch !== payload.round_epoch;
      if (newSession || newRound) {
        coverSelectionRef.current = null;
        setCoverSelection(null);
        dirtyRef.current = false;
        calibratingRef.current = false;
        setDirty(false);
        setCalibrating(false);
      }
      if (
        newSession ||
        newRound ||
        previous?.revision !== payload.revision ||
        calculationKey(previous) !== calculationKey(payload)
      ) {
        // Rust already retired the stale solve. A second, unversioned
        // clear here would also erase its display-only transition buffer.
        invalidate(!newSession && !newRound && payload.update_mode === 'auto' &&
          payload.board !== null && (payload.status === 'searching' || payload.status === 'ready'),
          true);
      }
      if (barrierRef.current !== null && barrierRef.current !== stateToken(payload)) {
        barrierRef.current = null;
        setAwaitingChange(false);
      }
      captureRef.current = payload;
      setCapture(payload);
      if (!dirtyRef.current && payload.items.length === 3) {
        setItems(payload.items.map((item) => ({ ...item })));
      }
    }).then((off) => {
      if (disposed) off();
      else {
        unlisten = off;
        setListening(true);
        void refreshWindows();
      }
    }).catch((cause) => setError(errorMessage(cause)));
    return () => {
      disposed = true;
      unlisten?.();
      idleWorkerRef.current?.terminate();
      idleWorkerRef.current = null;
      workerRef.current?.terminate();
      generationRef.current += 1;
      publishTokenRef.current += 1;
    };
  }, [native, invalidate, refreshWindows]);

  const publishResult = useCallback((response: SolverResponse) => {
    const state = captureRef.current;
    const input = projectSolverSnapshot(state);
    const probabilities = selectedProbabilities(response.probs, filterMask(filtersRef.current));
    if (
      !native ||
      !isCurrentResult(response, state) ||
      state === null ||
      input === null ||
      probabilities === null ||
      response.precision === null ||
      dirtyRef.current ||
      calibratingRef.current ||
      coverSelectionRef.current !== null ||
      barrierRef.current !== null
    ) return;

    const token = ++publishTokenRef.current;
    const generation = generationRef.current;
    const result: OverlayResult = {
      session_id: response.session_id,
      round_epoch: response.round_epoch,
      revision: response.revision,
      probabilities,
      cells: input.cells,
      precision: isReference(state) ? 'reference' : response.precision,
      message: isReference(state) ? '参考概率' : response.precision === 'exact' ? '精确概率' : '估计概率',
      inferred_placements: uniquePartialPlacements(state),
      emphasize_best: emphasizeBestRef.current,
    };
    // Serial publication prevents a quickly changed filter from being overwritten.
    publishQueueRef.current = publishQueueRef.current.catch(() => undefined).then(async () => {
      if (token !== publishTokenRef.current || generation !== generationRef.current) return;
      await invoke('render_overlay', { result });
      if (
        token !== publishTokenRef.current ||
        generation !== generationRef.current ||
        !isCurrentResult(response, captureRef.current) ||
        dirtyRef.current ||
        calibratingRef.current ||
        coverSelectionRef.current !== null ||
        barrierRef.current !== null
      ) return;
      await invoke('set_overlay_visible', { visible: overlayVisibleRef.current });
    }).catch((cause) => {
      const message = errorMessage(cause);
      if (token === publishTokenRef.current && isCurrentResult(response, captureRef.current)) {
        setError(message);
        reportSolverFailure(response, message);
      }
    });
  }, [native, reportSolverFailure]);

  const jobKey = !dirty && !calibrating && coverSelection === null && !awaitingChange && capturing
    ? calculationKey(capture)
    : null;

  useEffect(() => {
    if (!native || jobKey === null) return;
    const state = captureRef.current;
    if (state === null || calculationKey(state) !== jobKey || !canStartCalculation(state, manualJobRef.current)) return;
    const input = projectSolverSnapshot(state);
    if (input === null) return;
    const generation = ++generationRef.current;
    const key = projectionKey(state, input);
    const present = (response: SolverResponse) => {
      setResult(response);
      setSolverPhase('ready');
      setSolverMessage(isReference(state) ? '参考概率' : response.precision === 'exact' ? '精确概率' : '估计概率');
      publishResult(response);
    };
    if (key !== null && solvedRef.current?.key === key) {
      const { session_id, round_epoch, revision } = state;
      present({ ...solvedRef.current.result, session_id, round_epoch, revision });
      return;
    }
    solvedRef.current = null;
    if (state.update_mode === 'manual') manualJobRef.current = jobKey;
    setSolverPhase('calculating');
    setSolverMessage('正在计算当前棋盘');
    const fail = (message: string) => {
      if (generation !== generationRef.current || !isCurrentResult(state, captureRef.current)) return;
      setResult(null);
      setSolverPhase('error');
      setSolverMessage(message);
      reportSolverFailure(state, message);
    };
    let worker: Worker;
    try {
      worker = idleWorkerRef.current ?? new Worker(new URL('./solver.worker.ts', import.meta.url), { type: 'module' });
      idleWorkerRef.current = null;
    } catch (cause) {
      fail(errorMessage(cause));
      return;
    }
    workerRef.current = worker;
    const currentWorker = () => generation === generationRef.current && workerRef.current === worker &&
      isCurrentResult(state, captureRef.current) && !dirtyRef.current && !calibratingRef.current && barrierRef.current === null;
    const cancelTimeout = armSolverTimeout(
      currentWorker,
      () => {
        worker.terminate();
        workerRef.current = null;
        fail('计算超时，请点击刷新重试');
      },
    );
    worker.onmessage = (event: MessageEvent<SolverResponse>) => {
      const response = event.data;
      if (
        generation !== generationRef.current ||
        workerRef.current !== worker ||
        !isCurrentResult(response, captureRef.current) ||
        dirtyRef.current ||
        calibratingRef.current ||
        barrierRef.current !== null
      ) return;
      cancelTimeout();
      workerRef.current = null;
      if (!validSolverResult(response)) {
        worker.terminate();
        fail(solverErrorMessage(response.error) || '计算结果不完整，请检查棋盘和物品');
        return;
      }
      worker.onmessage = null;
      worker.onerror = null;
      idleWorkerRef.current = worker;
      if (key !== null) {
        const { probs, error, precision, total_patterns, samples, inferred_placements } = response;
        solvedRef.current = { key, result: { probs, error, precision, total_patterns, samples, inferred_placements } };
      }
      present(response);
    };
    worker.onerror = (event) => {
      if (workerRef.current !== worker) return;
      cancelTimeout();
      worker.terminate();
      workerRef.current = null;
      fail(event.message || '计算程序未能启动');
    };
    publishQueueRef.current = publishQueueRef.current.catch(() => undefined).then(async () => {
      if (!currentWorker()) return;
      await invoke('solver_started', { sessionId: state.session_id, roundEpoch: state.round_epoch, revision: state.revision });
      if (!currentWorker()) return;
      worker.postMessage({
        session_id: state.session_id,
        round_epoch: state.round_epoch,
        revision: state.revision,
        input,
      });
    }).catch((cause) => {
      if (!currentWorker()) return;
      cancelTimeout();
      worker.terminate();
      workerRef.current = null;
      fail(errorMessage(cause));
    });
    return () => {
      cancelTimeout();
      if (workerRef.current === worker) {
        worker.terminate();
        workerRef.current = null;
      }
      generationRef.current += 1;
    };
  }, [native, jobKey, publishResult, reportSolverFailure]);

  async function mutate(command: string, args?: Record<string, unknown>): Promise<boolean> {
    if (!native || busyRef.current !== '') return false;
    const snapshot = captureRef.current;
    let commandArgs = args;
    if (
      command === 'confirm_items' || command === 'calibrate' ||
      command === 'set_update_mode' || command === 'reset_round'
    ) {
      if (snapshot === null) {
        setError('尚无捕获画面，请连接后重试');
        return false;
      }
      commandArgs = {
        ...args,
        expectedSession: snapshot.session_id,
        expectedRevision: snapshot.revision,
        expectedRoundEpoch: snapshot.round_epoch,
      };
    }
    barrierRef.current = stateToken(snapshot);
    setAwaitingChange(true);
    invalidate();
    busyRef.current = command;
    setBusy(command);
    setError('');
    try {
      await invoke(command, commandArgs);
      return true;
    } catch (cause) {
      barrierRef.current = null;
      setAwaitingChange(false);
      const message = errorMessage(cause);
      setError(command === 'calibrate'
        ? `操作未保存，请重试：${message}`
        : message);
      return false;
    } finally {
      busyRef.current = '';
      setBusy('');
    }
  }

  const connectToWindow = useCallback(async (hwnd: string, refreshOnConnect = false) => {
    if (!native || hwnd === '' || busyRef.current !== '') return;
    invalidate();
    captureRef.current = null;
    manualJobRef.current = null;
    sessionRef.current = null;
    barrierRef.current = null;
    dirtyRef.current = false;
    calibratingRef.current = false;
    coverSelectionRef.current = null;
    setCoverSelection(null);
    setCapture(null);
    setDirty(false);
    setCalibrating(false);
    setAwaitingChange(false);
    setItems(initialItems());
    busyRef.current = 'start_capture';
    setBusy('start_capture');
    setError('');
    try {
      const session = await invoke<number>('start_capture', {
        hwnd: Number(hwnd), ...(refreshOnConnect ? { refreshOnConnect: true } : {}),
      });
      sessionRef.current = session;
      // Capture events may arrive while invoke is awaited.
      const arrived = captureRef.current as CaptureState | null;
      if (arrived !== null && arrived.session_id !== session) {
        captureRef.current = null;
        setCapture(null);
      }
      setCapturing(true);
    } catch (cause) {
      setCapturing(false);
      setError(errorMessage(cause));
    } finally {
      busyRef.current = '';
      setBusy('');
    }
  }, [native, invalidate]);

  useEffect(() => {
    if (!native || !listening) return;
    let disposed = false;
    void invoke<number | null>('take_launch_target').then((hwnd) => {
      if (disposed || hwnd === null || sessionRef.current !== null || busyRef.current !== '') return;
      setSelectedWindow(String(hwnd));
      void connectToWindow(String(hwnd), true);
    }).catch((cause) => { if (!disposed) setError(errorMessage(cause)); });
    return () => { disposed = true; };
  }, [native, listening, connectToWindow]);

  function startCapture() {
    return connectToWindow(selectedWindow);
  }

  async function stopCapture() {
    if (!native || busyRef.current !== '') return;
    invalidate();
    idleWorkerRef.current?.terminate();
    idleWorkerRef.current = null;
    busyRef.current = 'stop_capture';
    setBusy('stop_capture');
    try {
      await invoke('stop_capture');
      coverSelectionRef.current = null;
      setCoverSelection(null);
      captureRef.current = null;
      sessionRef.current = null;
      barrierRef.current = null;
      dirtyRef.current = false;
      calibratingRef.current = false;
      setCapture(null);
      setCapturing(false);
      setDirty(false);
      setCalibrating(false);
      setAwaitingChange(false);
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      busyRef.current = '';
      setBusy('');
    }
  }

  function editItem(index: number, field: keyof ItemSpec, value: number) {
    if (!dirtyRef.current) itemDraftRef.current = capture?.items;
    dirtyRef.current = true;
    setDirty(true);
    invalidate();
    setItems((previous) => previous.map((item, itemIndex) =>
      itemIndex === index ? { ...item, [field]: value } : item,
    ));
  }

  function cancelItems() {
    const current = captureRef.current?.items;
    setItems(current?.length === 3 ? current : initialItems());
    dirtyRef.current = false;
    // The draft cancelled the previous worker; restore this manual snapshot too.
    manualJobRef.current = null;
    setDirty(false);
  }

  async function confirmItems() {
    if (!validItems(items)) return;
    if (dirtyRef.current && JSON.stringify(itemDraftRef.current) !== JSON.stringify(captureRef.current?.items)) {
      setError('物品参数已变化，请取消修改后重新校正');
      return;
    }
    dirtyRef.current = false;
    setDirty(false);
    if (!(await mutate('confirm_items', { items }))) {
      dirtyRef.current = true;
      setDirty(true);
    }
  }

  function toggleCalibration() {
    const next = !calibratingRef.current;
    calibratingRef.current = next;
    setCalibrating(next);
    invalidate();
  }

  async function calibrate(rect: Rect) {
    calibratingRef.current = false;
    setCalibrating(false);
    await mutate('calibrate', { rect });
  }

  async function recover(action: RecoveryAction | 'restart_model', expectedBoard?: string): Promise<boolean> {
    if (!native || busyRef.current !== '') return false;
    const restart = action === 'restart_model';
    busyRef.current = restart ? action : action.kind;
    setBusy(busyRef.current);
    setError('');
    try {
      if (restart) await invoke('restart_model');
      const snapshot = captureRef.current;
      if (!snapshot) return restart;
      if (expectedBoard !== undefined && editBoardKey(snapshot) !== expectedBoard) {
        setError('棋盘已变化，请核对当前画面后重试');
        return false;
      }
      // Only the accepted capture-state retires the solve. A rejected edit keeps
      // the current manual result and leaves the draft available for correction.
      await invoke('recovery_action', {
        expectedSession: snapshot.session_id, expectedRevision: snapshot.revision,
        expectedRoundEpoch: snapshot.round_epoch, action: restart ? { kind: 'retry' } : action,
      });
      return true;
    } catch (cause) {
      setError(errorMessage(cause));
      return false;
    } finally {
      busyRef.current = '';
      setBusy('');
    }
  }

  async function changeCoverReference(command: 'begin_cover_selection' | 'save_cover_selection' | 'cancel_cover_selection' | 'clear_cover_reference', indices?: number[]) {
    if (!native || busyRef.current !== '') return;
    const snapshot = captureRef.current;
    const selection = coverSelectionRef.current;
    if (command === 'begin_cover_selection' && (!capturing || snapshot === null)) {
      setError('请先刷新游戏画面，再选择未翻开样本');
      return;
    }
    if ((command === 'save_cover_selection' || command === 'cancel_cover_selection') && selection === null) return;
    invalidate();
    busyRef.current = command;
    setBusy(command);
    setError('');
    try {
      if (command === 'begin_cover_selection') {
        const next = await invoke<CoverSelection>(command, {
          expectedSession: snapshot!.session_id,
          expectedRoundEpoch: snapshot!.round_epoch,
          expectedRevision: snapshot!.revision,
        });
        coverSelectionRef.current = next;
        setCoverSelection(next);
      } else if (command === 'cancel_cover_selection') {
        await invoke(command, { token: selection!.token });
        coverSelectionRef.current = null;
        setCoverSelection(null);
      } else {
        const info = await invoke<CoverReferenceInfo>(command,
          command === 'save_cover_selection' ? { token: selection!.token, indices } : undefined);
        setCoverReference(info);
        coverSelectionRef.current = null;
        setCoverSelection(null);
      }
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      busyRef.current = '';
      setBusy('');
    }
  }

  async function resetRound(expectedEpoch: number) {
    if (captureRef.current?.round_epoch !== expectedEpoch ||
      captureRef.current?.session_id !== capture?.session_id) {
      setError('棋盘已变化，请核对当前画面后重试');
      return false;
    }
    dirtyRef.current = false;
    calibratingRef.current = false;
    setDirty(false);
    setCalibrating(false);
    return mutate('reset_round');
  }

  async function setUpdateMode(mode: UpdateMode) {
    if (captureRef.current?.update_mode === mode) return;
    await mutate('set_update_mode', { mode });
  }

  function toggleFilter(index: number) {
    const next = filtersRef.current.map((enabled, itemIndex) => itemIndex === index ? !enabled : enabled);
    if (filterMask(next) === 0) return;
    filtersRef.current = next;
    setFilters(next);
    if (result !== null) publishResult(result);
  }

  function toggleEmphasizeBest() {
    const next = !emphasizeBestRef.current;
    emphasizeBestRef.current = next;
    setEmphasizeBest(next);
    try {
      localStorage.setItem(EMPHASIZE_BEST_STORAGE_KEY, String(next));
    } catch {
      // The preference still works for this session when storage is unavailable.
    }
    if (result !== null) publishResult(result);
  }

  async function toggleOverlay() {
    const visible = !overlayVisibleRef.current;
    overlayVisibleRef.current = visible;
    setOverlayVisible(visible);
    if (!native) return;
    // Preserve the user's display intent after any queued invalidation clears old probabilities.
    publishQueueRef.current = publishQueueRef.current.catch(() => undefined).then(async () => {
      if (overlayVisibleRef.current !== visible) return;
      await invoke('set_overlay_visible', { visible });
    }).catch((cause) => {
      if (overlayVisibleRef.current === visible) setError(errorMessage(cause));
    });
    await publishQueueRef.current;
  }

  const showBoard = !dirty && !calibrating && coverSelection === null && !awaitingChange;
  const probabilities = showBoard && result !== null && isCurrentResult(result, capture)
    ? selectedProbabilities(result.probs, filterMask(filters))
    : null;
  const projectedInput = showBoard && calculationKey(capture) !== null
    ? projectSolverSnapshot(capture)
    : null;
  const inferredPlacements = showBoard && capture !== null
    ? uniquePartialPlacements(capture)
    : [];

  return {
    native, listening, windows, selectedWindow, setSelectedWindow, refreshWindows,
    capture, capturing, items, dirty, editItem, confirmItems, calibrating,
    toggleCalibration, calibrate, resetRound, overlayVisible,
    toggleOverlay, filters, toggleFilter, busy, awaitingChange, error,
    emphasizeBest, toggleEmphasizeBest, recover, cancelItems,
    clearError: () => setError(''), solverPhase, solverMessage, result, probabilities, inferredPlacements,
    projectedCells: projectedInput?.cells ?? null,
    startCapture, stopCapture, setUpdateMode,
    setPaused: (paused: boolean) => mutate('set_paused', { paused }),
    coverReference, coverSelection,
    beginCoverSelection: () => changeCoverReference('begin_cover_selection'),
    saveCoverSelection: (indices: number[]) => changeCoverReference('save_cover_selection', indices),
    cancelCoverSelection: () => changeCoverReference('cancel_cover_selection'),
    clearCoverReference: () => changeCoverReference('clear_cover_reference'),
  };
}

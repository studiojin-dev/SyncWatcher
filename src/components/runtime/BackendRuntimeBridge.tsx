import { useCallback, useEffect, useMemo, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '../../utils/tauriEvents';
import { useTranslation } from 'react-i18next';
import { useSyncTasksContext } from '../../context/SyncTasksContext';
import { useExclusionSetsContext } from '../../context/ExclusionSetsContext';
import { useSettings } from '../../hooks/useSettings';
import { useSyncTaskStatusStore } from '../../hooks/useSyncTaskStatus';
import type { TaskStatus } from '../../hooks/useSyncTaskStatus';
import { useToast } from '../ui/Toast';
import {
    RuntimeDryRunStateEvent,
    RuntimeState,
    RuntimeSyncQueueStateEvent,
    RuntimeSyncStateEvent,
    RuntimeWatchStateEvent,
} from '../../types/runtime';
import {
    DryRunDiffBatchEvent,
    DryRunProgressEvent,
    SyncProgressEvent,
    SyncSessionFinishedEventPayload,
    isTerminalDryRunSessionStatus,
    isTerminalSyncSessionStatus,
} from '../../types/syncEngine';
import { listenConfigStoreChanged } from '../../utils/configStore';
import { isUuidSourceResolutionError } from '../../utils/syncTaskSourceRecommendations';

export type InitialRuntimeSyncState = 'idle' | 'pending' | 'success' | 'error';

interface BackendRuntimeBridgeProps {
    onInitialRuntimeSyncChange?: (state: InitialRuntimeSyncState) => void;
    onUuidSourceResolutionError?: (taskId: string) => void;
}

const QUEUED_STATUS_DEMOTION_DELAY_MS = 80;
const INITIAL_RUNTIME_SYNC_TIMEOUT_MS = 10_000;
const RUNTIME_SYNC_ERROR_TOAST_DEDUP_WINDOW_MS = 3_000;
const AUTO_UNMOUNT_STATUS_KEYS = [
    'syncTasks.autoUnmountPendingStatus',
    'syncTasks.autoUnmountCancelledStatus',
    'syncTasks.autoUnmountConfirmedStatus',
    'syncTasks.autoUnmountSuppressedStatus',
] as const;

function isProtectedRuntimeStatus(status: TaskStatus['status'] | undefined): boolean {
    return status === 'syncing' || status === 'queued' || status === 'dryRunning';
}

function applyRuntimeSnapshotToStore(state: RuntimeState) {
    const store = useSyncTaskStatusStore.getState();
    store.setWatchingTasks(state.watchingTasks);
    store.setSyncingTasks(state.syncingTasks);
    store.setQueuedTasks(state.queuedTasks);
    store.setDryRunningTasks(state.dryRunningTasks);

    for (const taskId of state.watchingTasks) {
        const currentStatus = store.getStatus(taskId)?.status;
        if (!isProtectedRuntimeStatus(currentStatus)) {
            store.setStatus(taskId, 'watching');
        }
    }

    for (const taskId of state.queuedTasks) {
        const currentStatus = store.getStatus(taskId)?.status;
        if (currentStatus !== 'syncing') {
            store.setStatus(taskId, 'queued');
        }
    }

    for (const taskId of state.syncingTasks) {
        store.setStatus(taskId, 'syncing');
    }

    for (const taskId of state.dryRunningTasks) {
        const currentStatus = store.getStatus(taskId)?.status;
        if (currentStatus !== 'syncing' && currentStatus !== 'queued') {
            store.setStatus(taskId, 'dryRunning');
        }
    }
}

function hasTauriInvokeBridge(): boolean {
    const maybeWindow = globalThis as typeof globalThis & {
        __TAURI_INTERNALS__?: {
            invoke?: unknown;
        };
    };
    return typeof maybeWindow.__TAURI_INTERNALS__?.invoke === 'function';
}

function withTimeout<T>(promise: Promise<T>, timeoutMs: number, timeoutMessage: string): Promise<T> {
    return new Promise<T>((resolve, reject) => {
        const timeoutId = setTimeout(() => {
            reject(new Error(timeoutMessage));
        }, timeoutMs);

        promise
            .then((value) => {
                clearTimeout(timeoutId);
                resolve(value);
            })
            .catch((error) => {
                clearTimeout(timeoutId);
                reject(error);
            });
    });
}

function shouldShowRuntimeSyncErrorToast(
    previous: { message: string; at: number } | null,
    nextMessage: string,
    now: number
): boolean {
    if (!previous) {
        return true;
    }
    if (previous.message !== nextMessage) {
        return true;
    }
    return now - previous.at > RUNTIME_SYNC_ERROR_TOAST_DEDUP_WINDOW_MS;
}

function dryRunLogLevel(
    dryRunning: boolean,
    reason: string
): 'info' | 'success' | 'warning' | 'error' {
    if (dryRunning) {
        return 'info';
    }

    const normalized = reason.toLowerCase();
    if (normalized.includes('cancel')) {
        return 'warning';
    }
    if (normalized.includes('failed') || normalized.includes('error')) {
        return 'error';
    }
    return 'success';
}

function BackendRuntimeBridge({
    onInitialRuntimeSyncChange,
    onUuidSourceResolutionError,
}: BackendRuntimeBridgeProps) {
    const { t } = useTranslation();
    // syncRuntimeState 가 t 에 의존하면 언어·테마 변경 때마다 런타임 상태를 다시 읽는다. ref 로 읽는다.
    const tRef = useRef(t);
    useEffect(() => {
        tRef.current = t;
    }, [t]);
    const { loaded: tasksLoaded } = useSyncTasksContext();
    const { loaded: setsLoaded } = useExclusionSetsContext();
    const { loaded: settingsLoaded } = useSettings();
    const { showToast } = useToast();
    const ready = tasksLoaded && setsLoaded && settingsLoaded;
    const watchingTasksRef = useRef<Set<string>>(new Set());
    const initialSyncResolvedRef = useRef(false);
    const runtimeStateRequestSeqRef = useRef(0);
    const latestRuntimeStateRequestSeqRef = useRef(0);
    const runtimeStateMountedRef = useRef(true);
    const queuedStatusDemotionTimersRef = useRef<Map<string, ReturnType<typeof setTimeout>>>(new Map());
    const lastRuntimeSyncErrorToastRef = useRef<{ message: string; at: number } | null>(null);
    const autoUnmountStatusMessages = useMemo(() => {
        const localized = AUTO_UNMOUNT_STATUS_KEYS.map((key) => t(key));
        return new Set<string>([...AUTO_UNMOUNT_STATUS_KEYS, ...localized]);
    }, [t]);

    useEffect(() => {
        runtimeStateMountedRef.current = true;

        return () => {
            runtimeStateMountedRef.current = false;
        };
    }, []);

    useEffect(() => {
        const unlistenProgress = listen<SyncProgressEvent>('sync-progress', (event) => {
            if (!event.payload.taskId) {
                return;
            }

            const store = useSyncTaskStatusStore.getState();
            const taskId = event.payload.taskId;
            const message = event.payload.message || 'Syncing...';
            store.setProgress(taskId, {
                current: event.payload.current || 0,
                total: event.payload.total || 0,
                currentFile: event.payload.message,
                processedBytes: event.payload.processedBytes || 0,
                totalBytes: event.payload.totalBytes || 0,
                currentFileBytesCopied: event.payload.currentFileBytesCopied || 0,
                currentFileTotalBytes: event.payload.currentFileTotalBytes || 0,
            });

            const previousMessage = store.getStatus(taskId)?.lastLog?.message;
            if (previousMessage !== message) {
                store.setLastLog(taskId, {
                    message,
                    timestamp: new Date().toLocaleTimeString(),
                    level: 'info',
                });
            }

            if (
                event.payload.origin === 'manual' &&
                store.getSyncSession(taskId) &&
                !isTerminalSyncSessionStatus(store.getSyncSession(taskId)?.status)
            ) {
                store.setSyncProgress(taskId, event.payload);
            }
        });

        const unlistenDryRunState = listen<RuntimeDryRunStateEvent>('runtime-dry-run-state', (event) => {
            const { taskId, dryRunning, reason } = event.payload;
            const store = useSyncTaskStatusStore.getState();

            store.setDryRunning(taskId, dryRunning);

            if (reason) {
                store.setLastLog(taskId, {
                    message: reason,
                    timestamp: new Date().toLocaleTimeString(),
                    level: dryRunLogLevel(dryRunning, reason),
                });
            }

            if (!dryRunning) {
                store.setProgress(taskId, {
                    current: 0,
                    total: 0,
                    currentFile: undefined,
                    processedBytes: 0,
                    totalBytes: 0,
                    currentFileBytesCopied: 0,
                    currentFileTotalBytes: 0,
                });
            }
        });

        const unlistenDryRunProgress = listen<DryRunProgressEvent>('dry-run-progress', (event) => {
            if (!event.payload.taskId) {
                return;
            }

            const store = useSyncTaskStatusStore.getState();
            const taskId = event.payload.taskId;
            if (isTerminalDryRunSessionStatus(store.getDryRunSession(taskId)?.status)) {
                return;
            }
            store.setDryRunning(taskId, true);
            store.setDryRunProgress(taskId, event.payload);

            if (event.payload.message) {
                const previousMessage = store.getStatus(taskId)?.lastLog?.message;
                if (previousMessage !== event.payload.message) {
                    store.setLastLog(taskId, {
                        message: event.payload.message,
                        timestamp: new Date().toLocaleTimeString(),
                        level: 'info',
                    });
                }
            }
        });

        const unlistenDryRunDiffBatch = listen<DryRunDiffBatchEvent>('dry-run-diff-batch', (event) => {
            if (!event.payload.taskId) {
                return;
            }

            const store = useSyncTaskStatusStore.getState();
            const taskId = event.payload.taskId;
            if (isTerminalDryRunSessionStatus(store.getDryRunSession(taskId)?.status)) {
                return;
            }

            store.setDryRunning(taskId, true);
            store.appendDryRunDiffBatch(taskId, event.payload);
        });

        const unlistenSyncSessionFinished = listen<SyncSessionFinishedEventPayload>(
            'sync-session-finished',
            (event) => {
                const { taskId, origin } = event.payload;
                if (!taskId || origin !== 'manual') {
                    return;
                }

                const store = useSyncTaskStatusStore.getState();
                const currentSession = store.getSyncSession(taskId);
                if (!currentSession || isTerminalSyncSessionStatus(currentSession.status)) {
                    return;
                }
                // 수치 필드 이름이 백엔드(camelCase)와 달라 그대로 넘기면 undefined 가 되어
                // 결과 화면에 "NaN undefined" 가 나온다. 두 이름을 모두 받는다.
                const { filesCopied, bytesCopied, ...payload } = event.payload;
                store.completeSyncSession(taskId, {
                    ...payload,
                    files_copied: payload.files_copied ?? filesCopied ?? 0,
                    bytes_copied: payload.bytes_copied ?? bytesCopied ?? 0,
                });
            },
        );

        const unlistenWatchState = listen<RuntimeWatchStateEvent>('runtime-watch-state', (event) => {
            const { taskId, watching, reason } = event.payload;
            const store = useSyncTaskStatusStore.getState();

            store.setWatching(taskId, watching);
            if (watching) {
                watchingTasksRef.current.add(taskId);
                const currentStatus = store.getStatus(taskId)?.status;
                if (!isProtectedRuntimeStatus(currentStatus)) {
                    store.setStatus(taskId, 'watching');
                }
            } else {
                watchingTasksRef.current.delete(taskId);
                const currentStatus = store.getStatus(taskId)?.status;
                if (!isProtectedRuntimeStatus(currentStatus)) {
                    store.setStatus(taskId, 'idle');
                }
            }

            if (reason) {
                store.setLastLog(taskId, {
                    message: reason,
                    timestamp: new Date().toLocaleTimeString(),
                    level: 'warning',
                });
            }
        });

        const unlistenQueueState = listen<RuntimeSyncQueueStateEvent>('runtime-sync-queue-state', (event) => {
            const { taskId, queued, reason } = event.payload;
            const store = useSyncTaskStatusStore.getState();

            store.setQueued(taskId, queued);

            const previousTimer = queuedStatusDemotionTimersRef.current.get(taskId);
            if (previousTimer) {
                clearTimeout(previousTimer);
                queuedStatusDemotionTimersRef.current.delete(taskId);
            }

            if (!queued && store.getStatus(taskId)?.status === 'queued') {
                const demotionTimer = setTimeout(() => {
                    queuedStatusDemotionTimersRef.current.delete(taskId);

                    const nextStore = useSyncTaskStatusStore.getState();
                    if (nextStore.queuedTaskIds.has(taskId) || nextStore.syncingTaskIds.has(taskId)) {
                        return;
                    }

                    if (nextStore.getStatus(taskId)?.status === 'queued') {
                        const isWatching = watchingTasksRef.current.has(taskId);
                        nextStore.setStatus(taskId, isWatching ? 'watching' : 'idle');
                    }
                }, QUEUED_STATUS_DEMOTION_DELAY_MS);
                queuedStatusDemotionTimersRef.current.set(taskId, demotionTimer);
            }

            if (reason) {
                store.setLastLog(taskId, {
                    message: reason,
                    timestamp: new Date().toLocaleTimeString(),
                    level: 'info',
                });
            }
        });

        const unlistenSyncState = listen<RuntimeSyncStateEvent>('runtime-sync-state', (event) => {
            const { taskId, syncing, reason } = event.payload;
            const store = useSyncTaskStatusStore.getState();

            const pendingDemotion = queuedStatusDemotionTimersRef.current.get(taskId);
            if (pendingDemotion) {
                clearTimeout(pendingDemotion);
                queuedStatusDemotionTimersRef.current.delete(taskId);
            }
            store.setSyncing(taskId, syncing);

            if (syncing) {
                store.setQueued(taskId, false);
                store.setStatus(taskId, 'syncing');
                return;
            }

            store.setProgress(taskId, {
                current: 0,
                total: 0,
                currentFile: undefined,
                processedBytes: 0,
                totalBytes: 0,
                currentFileBytesCopied: 0,
                currentFileTotalBytes: 0,
            });

            const currentLastLog = store.getStatus(taskId)?.lastLog?.message;
            const hasExplicitAutoUnmountStatus = Boolean(
                currentLastLog && autoUnmountStatusMessages.has(currentLastLog)
            );

            if (reason) {
                if (!hasExplicitAutoUnmountStatus) {
                    store.setLastLog(taskId, {
                        message: reason,
                        timestamp: new Date().toLocaleTimeString(),
                        level: 'error',
                    });
                }
                if (isUuidSourceResolutionError(reason)) {
                    onUuidSourceResolutionError?.(taskId);
                }
            } else if (!hasExplicitAutoUnmountStatus) {
                store.setLastLog(taskId, {
                    message: t('sync.syncComplete', { defaultValue: 'Sync complete' }),
                    timestamp: new Date().toLocaleTimeString(),
                    level: 'success',
                });
            }

            const isQueued = store.queuedTaskIds.has(taskId);
            if (isQueued) {
                store.setStatus(taskId, 'queued');
                return;
            }

            const isWatching = watchingTasksRef.current.has(taskId);
            store.setStatus(taskId, isWatching ? 'watching' : 'idle');
        });

        return () => {
            queuedStatusDemotionTimersRef.current.forEach((timer) => clearTimeout(timer));
            queuedStatusDemotionTimersRef.current.clear();
            unlistenProgress.then((fn) => fn());
            unlistenDryRunState.then((fn) => fn());
            unlistenDryRunProgress.then((fn) => fn());
            unlistenDryRunDiffBatch.then((fn) => fn());
            unlistenSyncSessionFinished.then((fn) => fn());
            unlistenWatchState.then((fn) => fn());
            unlistenQueueState.then((fn) => fn());
            unlistenSyncState.then((fn) => fn());
        };
    }, [autoUnmountStatusMessages, onUuidSourceResolutionError, t]);

    const syncRuntimeState = useCallback(async (options?: { initial?: boolean }) => {
        const isInitialSyncAttempt = options?.initial ?? false;
        const requestSeq = runtimeStateRequestSeqRef.current + 1;
        runtimeStateRequestSeqRef.current = requestSeq;
        latestRuntimeStateRequestSeqRef.current = requestSeq;

        if (isInitialSyncAttempt) {
            onInitialRuntimeSyncChange?.('pending');
        }

        const isStaleRequest = () =>
            !runtimeStateMountedRef.current || latestRuntimeStateRequestSeqRef.current !== requestSeq;

        try {
            const invokePromise = invoke<RuntimeState>('runtime_get_state');
            const nextState = isInitialSyncAttempt
                ? await withTimeout(
                    invokePromise,
                    INITIAL_RUNTIME_SYNC_TIMEOUT_MS,
                    `runtime_get_state timed out after ${INITIAL_RUNTIME_SYNC_TIMEOUT_MS}ms`
                )
                : await invokePromise;

            if (isStaleRequest()) {
                return;
            }

            watchingTasksRef.current = new Set(nextState.watchingTasks);
            applyRuntimeSnapshotToStore(nextState);

            if (isInitialSyncAttempt) {
                initialSyncResolvedRef.current = true;
                onInitialRuntimeSyncChange?.('success');
            }
        } catch (err) {
            if (isStaleRequest()) {
                return;
            }

            const errorMessage = err instanceof Error ? err.message : String(err);
            console.error('Runtime state sync command failed', {
                command: 'runtime_get_state',
                error: errorMessage,
            });
            useSyncTaskStatusStore.getState().setLastLog('__runtime__', {
                message: `[runtime_get_state] ${errorMessage}`,
                timestamp: new Date().toLocaleTimeString(),
                level: 'error',
            });
            const now = Date.now();
            if (shouldShowRuntimeSyncErrorToast(lastRuntimeSyncErrorToastRef.current, errorMessage, now)) {
                showToast(
                    tRef.current('errors.runtimeStateReadFailed', { defaultValue: 'Failed to read runtime state' }),
                    'error',
                );
                lastRuntimeSyncErrorToastRef.current = {
                    message: errorMessage,
                    at: now,
                };
            }

            if (isInitialSyncAttempt) {
                initialSyncResolvedRef.current = true;
                onInitialRuntimeSyncChange?.('error');
            }
        }
    }, [onInitialRuntimeSyncChange, showToast]);

    useEffect(() => {
        if (!ready) {
            return;
        }

        if (!hasTauriInvokeBridge()) {
            if (!initialSyncResolvedRef.current) {
                initialSyncResolvedRef.current = true;
                onInitialRuntimeSyncChange?.('error');
            }
            return;
        }

        let cancelled = false;
        const refreshRuntimeState = async () => {
            await syncRuntimeState({ initial: !initialSyncResolvedRef.current });
        };

        void refreshRuntimeState();

        const unlistenPromise = listenConfigStoreChanged(['settings', 'syncTasks', 'exclusionSets', 'saveRuleTemplates'], () => {
            if (!cancelled) {
                void refreshRuntimeState();
            }
        });

        return () => {
            cancelled = true;
            void unlistenPromise
                .then((unlisten) => unlisten())
                .catch((error) => {
                    console.warn('Failed to unlisten config-store-changed for runtime bridge', error);
                });
        };
    }, [ready, onInitialRuntimeSyncChange, syncRuntimeState]);

    return null;
}

export default BackendRuntimeBridge;

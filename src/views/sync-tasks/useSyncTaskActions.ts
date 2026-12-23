import { Channel, invoke } from '@tauri-apps/api/core';
import { listen } from '../../utils/tauriEvents';
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type Dispatch,
  type FormEvent,
  type SetStateAction,
} from 'react';
import { fetchDistributionInfo } from '../../context/DistributionContext';
import type { SyncTask, SyncTaskExtraSource } from '../../hooks/useSyncTasks';
import { useSyncTaskStatusStore, type TaskStatus } from '../../hooks/useSyncTaskStatus';
import { toRuntimeTask } from '../../types/runtime';
import { getDistributionPolicy } from '../../utils/distributionPolicy';
import { shouldEnableAutoUnmount } from '../../utils/autoUnmount';
import { capturePathAccess } from '../../utils/pathAccess';
import { isUuidSourceResolutionError } from '../../utils/syncTaskSourceRecommendations';
import {
  isTerminalDryRunSessionStatus,
  isTerminalSyncSessionStatus,
} from '../../types/syncEngine';
import type {
  ConflictReviewQueueChangedEvent,
  ConflictSessionSummary,
  DryRunDiffBatchEvent,
  DryRunResult,
  DryRunSessionState,
  SyncExecutionResult,
  SyncFileBatchEvent,
} from '../../types/syncEngine';
import type {
  RuntimeTaskValidationIssue,
  RuntimeTaskValidationResult,
} from '../../types/runtime';
import {
  buildUuidOptionValue,
  buildUuidSourceToken,
  inferUuidTypeFromVolumes,
  isSourceUuidType,
  normalizeUuidSubPath,
  parseUuidSourceToken,
  type SourceUuidType,
  type UuidTokenType,
} from '../syncTaskUuid';
import {
  getErrorMessage,
  getValidationSummary,
  isDryRunArtifactReuseError,
  showTargetPreflightToast,
  waitForWatchState,
  type CancelConfirmState,
  type ShowToastFn,
  type SubView,
  type TranslateFn,
} from './helpers';
import type { SyncTaskFormController } from './useSyncTaskFormController';

interface UseSyncTaskActionsOptions {
  tasks: SyncTask[];
  statuses: Map<string, TaskStatus>;
  dryRunSessions: Map<string, DryRunSessionState>;
  clearDryRunSession: (taskId: string) => void;
  addTask: (task: Omit<SyncTask, 'id'>) => Promise<unknown>;
  updateTask: (id: string, updates: Partial<SyncTask>) => Promise<unknown>;
  deleteTask: (id: string) => Promise<unknown>;
  reload: () => Promise<unknown> | unknown;
  editingTask: SyncTask | null;
  setEditingTask: Dispatch<SetStateAction<SyncTask | null>>;
  setShowForm: Dispatch<SetStateAction<boolean>>;
  setValidationErrorModal: Dispatch<
    SetStateAction<RuntimeTaskValidationIssue | null>
  >;
  setSubView: Dispatch<SetStateAction<SubView>>;
  getPatternsForSets: (setIds: string[]) => string[];
  form: SyncTaskFormController;
  showToast: ShowToastFn;
  t: TranslateFn;
  onRequestSourceRecommendationReview?: (taskId: string) => void;
}

type PendingSyncRequest = {
  task: SyncTask;
  mode: 'fresh' | 'dryRunArtifact';
};

interface InlineConfirmState {
  title: string;
  message: string;
  confirmLabel?: string;
  cancelLabel?: string;
  onConfirm: () => Promise<void> | void;
}

export function useSyncTaskActions({
  tasks,
  statuses,
  dryRunSessions,
  clearDryRunSession,
  addTask,
  updateTask,
  deleteTask,
  reload,
  editingTask,
  setEditingTask,
  setShowForm,
  setValidationErrorModal,
  setSubView,
  getPatternsForSets,
  form,
  showToast,
  t,
  onRequestSourceRecommendationReview,
}: UseSyncTaskActionsOptions) {
  const [syncing, setSyncing] = useState<string | null>(null);
  const [pendingSyncRequest, setPendingSyncRequest] =
    useState<PendingSyncRequest | null>(null);
  const [watchTogglePendingIds, setWatchTogglePendingIds] = useState<
    Set<string>
  >(new Set());
  const [cancelConfirm, setCancelConfirm] =
    useState<CancelConfirmState | null>(null);
  const [pendingDryRunTask, setPendingDryRunTask] = useState<SyncTask | null>(
    null,
  );
  const [inlineConfirm, setInlineConfirm] = useState<InlineConfirmState | null>(
    null,
  );
  const [savingTask, setSavingTask] = useState(false);
  const savingTaskRef = useRef(false);
  const [conflictSessions, setConflictSessions] = useState<
    ConflictSessionSummary[]
  >([]);
  const [conflictSessionsLoading, setConflictSessionsLoading] = useState(false);

  const normalizeBookmarkForSubmission = useCallback(
    (bookmark: string | null | undefined): string | undefined => {
      const trimmed = bookmark?.trim() ?? '';
      return trimmed || undefined;
    },
    [],
  );

  const clearCancelConfirm = useCallback(() => {
    setCancelConfirm(null);
  }, []);

  const cancelPendingDryRun = useCallback(() => {
    setPendingDryRunTask(null);
  }, []);

  const cancelPendingSync = useCallback(() => {
    setPendingSyncRequest(null);
  }, []);

  const requestCancel = useCallback(
    (type: CancelConfirmState['type'], taskId: string) => {
      setCancelConfirm({ type, taskId });
    },
    [],
  );

  const closeForm = useCallback(() => {
    setValidationErrorModal(null);
    setShowForm(false);
    setEditingTask(null);
  }, [setEditingTask, setShowForm, setValidationErrorModal]);

  const openCreateForm = useCallback(() => {
    setValidationErrorModal(null);
    setShowForm(true);
    setEditingTask(null);
  }, [setEditingTask, setShowForm, setValidationErrorModal]);

  const openEditTask = useCallback(
    (task: SyncTask) => {
      setValidationErrorModal(null);
      setEditingTask(task);
      setShowForm(true);
    },
    [setEditingTask, setShowForm, setValidationErrorModal],
  );

  const openLogsView = useCallback(
    (task: SyncTask) => {
      setSubView({
        kind: 'logs',
        taskId: task.id,
        taskName: task.name,
      });
    },
    [setSubView],
  );

  const openOrphansView = useCallback(
    async (task: SyncTask, excludePatterns: string[]) => {
      try {
        const validation = await invoke<RuntimeTaskValidationResult>(
          'runtime_validate_orphan_scan',
          {
            taskId: task.id,
            tasks: tasks.map(toRuntimeTask),
          },
        );

        if (
          !validation.ok &&
          validation.issue &&
          (validation.issue.code === 'duplicateTarget' ||
            validation.issue.code === 'targetSubdirConflict')
        ) {
          setValidationErrorModal(validation.issue);
          return;
        }

        setValidationErrorModal(null);
        setSubView({
          kind: 'orphans',
          taskId: task.id,
          source: task.source,
          target: task.target,
          excludePatterns,
          saveRuleId: task.saveRuleId ?? null,
        });
      } catch (error) {
        showToast(getErrorMessage(error), 'error');
      }
    },
    [setSubView, setValidationErrorModal, showToast, tasks],
  );

  const openDryRunSession = useCallback(
    (task: SyncTask) => {
      setSubView({
        kind: 'dryRun',
        taskId: task.id,
        taskName: task.name,
      });
    },
    [setSubView],
  );

  const openSyncSession = useCallback(
    (task: SyncTask) => {
      setSubView({
        kind: 'sync',
        taskId: task.id,
        taskName: task.name,
      });
    },
    [setSubView],
  );

  const loadConflictSessions = useCallback(async () => {
    try {
      setConflictSessionsLoading(true);
      const sessions = await invoke<ConflictSessionSummary[]>(
        'list_conflict_review_sessions',
      );
      setConflictSessions(sessions);
    } catch (error) {
      console.error('Failed to load conflict sessions:', error);
    } finally {
      setConflictSessionsLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadConflictSessions();

    const unlistenPromise = listen<ConflictReviewQueueChangedEvent>(
      'conflict-review-queue-changed',
      (event) => {
        setConflictSessions(event.payload.sessions);
      },
    );

    return () => {
      void unlistenPromise
        .then((unlisten) => unlisten())
        .catch((error) => {
          console.warn(
            'Failed to unlisten conflict-review-queue-changed',
            error,
          );
        });
    };
  }, [loadConflictSessions]);

  const handleSubmit = useCallback(
    async (event: FormEvent<HTMLFormElement>) => {
      event.preventDefault();
      if (savingTaskRef.current) {
        return;
      }
      savingTaskRef.current = true;
      setSavingTask(true);
      try {
        const formData = new FormData(event.currentTarget);

        let finalSource = form.sourcePath || (formData.get('source') as string);
        const normalizedSourceSubPath = normalizeUuidSubPath(form.sourceSubPath);
        const parsedEditingSourceToken =
          editingTask?.sourceType === 'uuid'
            ? parseUuidSourceToken(editingTask.source || '')
            : null;
        const editingSourceUuid =
          editingTask?.sourceUuid || parsedEditingSourceToken?.uuid || '';
        const editingSourceTokenType =
          editingTask?.sourceUuidType ||
          parsedEditingSourceToken?.tokenType ||
          '';
        const editingSourceSubPath = normalizeUuidSubPath(
          editingTask?.sourceSubPath ?? parsedEditingSourceToken?.subPath ?? '/',
        );
        const resolvedSourceTokenType: UuidTokenType | undefined =
          form.sourceType === 'uuid'
            ? form.sourceTokenType ||
              inferUuidTypeFromVolumes(form.sourceUuid, form.volumes) ||
              (editingSourceTokenType as UuidTokenType | '') ||
              'disk'
            : undefined;
        const selectedMountedUuidOption =
          form.selectedUuidOption?.mounted ?? false;
        const selectedSourceMountPoint = form.selectedUuidOption?.mountPoint ?? null;
        const isEditingExistingUuidSource = Boolean(
          editingTask &&
            (editingTask.sourceType === 'uuid' || parsedEditingSourceToken),
        );
        const sourceSelectionChanged =
          form.sourceType === 'uuid' &&
          isEditingExistingUuidSource &&
          (form.sourceUuid !== editingSourceUuid ||
            resolvedSourceTokenType !== editingSourceTokenType);
        const sourceSubPathChanged =
          form.sourceType === 'uuid' &&
          isEditingExistingUuidSource &&
          normalizedSourceSubPath !== editingSourceSubPath;
        const shouldReuseExistingUuidSource = Boolean(
          isEditingExistingUuidSource &&
            !sourceSelectionChanged &&
            !sourceSubPathChanged,
        );
        const resolvedSourceUuidType: SourceUuidType | undefined =
          isSourceUuidType(resolvedSourceTokenType)
            ? resolvedSourceTokenType
            : undefined;

        if (form.sourceType === 'uuid') {
          const canKeepUnmountedUuidSource =
            Boolean(editingTask) &&
            isEditingExistingUuidSource &&
            !sourceSelectionChanged;

          if (
            !form.sourceUuid ||
            !resolvedSourceTokenType ||
            (!selectedMountedUuidOption && !canKeepUnmountedUuidSource)
          ) {
            showToast(
              t('syncTasks.selectVolume', { defaultValue: '볼륨 선택' }),
              'warning',
            );
            return;
          }

          finalSource = shouldReuseExistingUuidSource && editingTask
            ? editingTask.source
            : buildUuidSourceToken(
                resolvedSourceTokenType,
                form.sourceUuid,
                normalizedSourceSubPath,
              );
        }

        const distribution = await fetchDistributionInfo();
        const policy = getDistributionPolicy(distribution);
        const ensureBookmarkAccess = async (
          path: string,
          existingBookmark: string | null | undefined,
          label: string,
        ): Promise<{ path: string; bookmark: string } | null> => {
          const trimmedBookmark = existingBookmark?.trim() ?? '';
          if (!policy.requiresSecurityScopedBookmarks) {
            return { path, bookmark: trimmedBookmark };
          }
          if (trimmedBookmark) {
            return { path, bookmark: trimmedBookmark };
          }
          if (!path.trim()) {
            showToast(
              `${label}: ${t('syncTasks.errors.pathRequired', {
                defaultValue: 'Path is required.',
              })}`,
              'warning',
            );
            return null;
          }

          try {
            const captured = await capturePathAccess(path);
            const bookmark = captured.bookmark?.trim() ?? '';
            if (!bookmark) {
              showToast(
                `${label}: ${t('syncTasks.errors.folderAccessRequired', {
                  defaultValue: 'Select the folder again with Browse to grant access.',
                })}`,
                'warning',
              );
              return null;
            }
            return {
              path: captured.path,
              bookmark,
            };
          } catch (error) {
            showToast(`${label}: ${getErrorMessage(error)}`, 'error');
            return null;
          }
        };

        let sourceBookmark = form.sourceBookmark ?? '';
        if (form.sourceType === 'path') {
          const capturedSource = await ensureBookmarkAccess(
            finalSource,
            form.sourceBookmark,
            t('syncTasks.source'),
          );
          if (!capturedSource) {
            return;
          }
          finalSource = capturedSource.path;
          sourceBookmark = capturedSource.bookmark;
        } else if (selectedMountedUuidOption && selectedSourceMountPoint) {
          const capturedSource = await ensureBookmarkAccess(
            selectedSourceMountPoint,
            form.sourceBookmark,
            t('syncTasks.source'),
          );
          if (!capturedSource) {
            return;
          }
          sourceBookmark = capturedSource.bookmark;
        } else if (
          policy.requiresSecurityScopedBookmarks &&
          !(form.sourceBookmark ?? '').trim()
        ) {
          showToast(
            t('syncTasks.volumeNotMounted', {
              defaultValue:
                'Mount the source volume and select it again to grant folder access.',
            }),
            'warning',
          );
          return;
        }

        let targetPath = form.targetPath || (formData.get('target') as string);
        let targetBookmark = form.targetBookmark ?? '';
        const capturedTarget = await ensureBookmarkAccess(
          targetPath,
          form.targetBookmark,
          t('syncTasks.target'),
        );
        if (!capturedTarget) {
          return;
        }
        targetPath = capturedTarget.path;
        targetBookmark = capturedTarget.bookmark;

        // 추가 소스 (ADR-0039). 비어 있는 행은 무시한다.
        const extraSources: SyncTaskExtraSource[] = [];
        for (const [index, draft] of form.extraSources.entries()) {
          const label = t('syncTasks.extraSourceLabel', {
            letter: String.fromCharCode('b'.charCodeAt(0) + index).toUpperCase(),
            defaultValue: `Source ${index + 2}`,
          });
          if (draft.sourceType === 'path') {
            if (!draft.sourcePath.trim()) {
              continue;
            }
            const captured = await ensureBookmarkAccess(
              draft.sourcePath,
              draft.sourceBookmark,
              label,
            );
            if (!captured) {
              return;
            }
            const bookmark = normalizeBookmarkForSubmission(captured.bookmark);
            extraSources.push({
              source: captured.path,
              sourceType: 'path',
              ...(bookmark ? { sourceBookmark: bookmark } : {}),
            });
            continue;
          }

          if (!draft.sourceUuid || !draft.sourceTokenType) {
            continue;
          }
          const subPath = normalizeUuidSubPath(draft.sourceSubPath);
          const mountPoint =
            form.uuidSourceOptions.find(
              (option) =>
                option.value ===
                buildUuidOptionValue(draft.sourceTokenType || 'disk', draft.sourceUuid),
            )?.mountPoint ?? null;
          let bookmark = draft.sourceBookmark ?? draft.saved?.sourceBookmark ?? '';
          if (mountPoint) {
            const captured = await ensureBookmarkAccess(mountPoint, bookmark, label);
            if (!captured) {
              return;
            }
            bookmark = captured.bookmark;
          }
          const normalizedBookmark = normalizeBookmarkForSubmission(bookmark);
          extraSources.push({
            source: buildUuidSourceToken(draft.sourceTokenType, draft.sourceUuid, subPath),
            sourceType: 'uuid',
            sourceUuid: draft.sourceUuid,
            ...(isSourceUuidType(draft.sourceTokenType)
              ? { sourceUuidType: draft.sourceTokenType }
              : {}),
            sourceSubPath: subPath,
            ...(normalizedBookmark ? { sourceBookmark: normalizedBookmark } : {}),
          });
        }

        const normalizedSourceBookmark =
          normalizeBookmarkForSubmission(sourceBookmark);
        const normalizedTargetBookmark =
          normalizeBookmarkForSubmission(targetBookmark);
        const normalizedSourceNetworkMount =
          form.sourceType === 'path' ? form.sourceNetworkMount ?? undefined : undefined;
        const normalizedTargetNetworkMount =
          form.targetNetworkMount ?? undefined;

        const taskData = {
          name: formData.get('name') as string,
          source: finalSource,
          ...(normalizedSourceBookmark
            ? { sourceBookmark: normalizedSourceBookmark }
            : {}),
          ...(normalizedSourceNetworkMount
            ? { sourceNetworkMount: normalizedSourceNetworkMount }
            : {}),
          target: targetPath,
          ...(normalizedTargetBookmark
            ? { targetBookmark: normalizedTargetBookmark }
            : {}),
          ...(normalizedTargetNetworkMount
            ? { targetNetworkMount: normalizedTargetNetworkMount }
            : {}),
          checksumMode: formData.get('checksumMode') === 'on',
          skipPreviouslyCopied: formData.get('skipPreviouslyCopied') === 'on',
          exclusionSets: form.selectedSets,
          saveRuleId: form.saveRuleId || null,
          extraSources,
          watchMode: form.watchMode,
          autoUnmount: shouldEnableAutoUnmount({
            source: finalSource,
            sourceType: form.sourceType,
            watchMode: form.watchMode,
            autoUnmount: form.autoUnmount,
          }),
          sourceType: form.sourceType,
          sourceUuid:
            form.sourceType === 'uuid'
              ? shouldReuseExistingUuidSource
                ? editingTask?.sourceUuid
                : resolvedSourceUuidType
                  ? form.sourceUuid
                  : undefined
              : undefined,
          sourceUuidType:
            form.sourceType === 'uuid'
              ? shouldReuseExistingUuidSource
                ? editingTask?.sourceUuidType
                : resolvedSourceUuidType
              : undefined,
          sourceSubPath:
            form.sourceType === 'uuid'
              ? shouldReuseExistingUuidSource
                ? editingTask?.sourceSubPath
                : normalizedSourceSubPath
              : undefined,
        };
        const taskCommandPayload = {
          ...taskData,
          ...(form.sourceNetworkPassword
            ? { sourceCredential: { password: form.sourceNetworkPassword } }
            : {}),
          ...(form.targetNetworkPassword
            ? { targetCredential: { password: form.targetNetworkPassword } }
            : {}),
        };

        const provisionalTask: SyncTask = editingTask
          ? { ...editingTask, ...taskData }
          : { id: crypto.randomUUID(), ...taskData };
        const allTasks = editingTask
          ? tasks.map((task) =>
              task.id === editingTask.id ? provisionalTask : task,
            )
          : [...tasks, provisionalTask];

        const validation = await invoke<RuntimeTaskValidationResult>(
          'runtime_validate_tasks',
          {
            tasks: allTasks.map(toRuntimeTask),
          },
        );

        if (!validation.ok && validation.issue) {
          if (editingTask) {
            useSyncTaskStatusStore.getState().setLastLog(editingTask.id, {
              message: getValidationSummary(validation.issue, t),
              timestamp: new Date().toLocaleTimeString(),
              level: 'error',
            });
          }
          setValidationErrorModal(validation.issue);
          return;
        }

        if (editingTask) {
          await updateTask(editingTask.id, taskCommandPayload);
          showToast(t('syncTasks.editTask') + ': ' + taskData.name, 'success');
        } else {
          await addTask(taskCommandPayload);
          showToast(t('syncTasks.addTask') + ': ' + taskData.name, 'success');
        }

        closeForm();
      } catch (error) {
        showToast(getErrorMessage(error), 'error');
      } finally {
        savingTaskRef.current = false;
        setSavingTask(false);
      }
    },
    [
      addTask,
      closeForm,
      editingTask,
      form,
      savingTask,
      setValidationErrorModal,
      showToast,
      t,
      tasks,
      updateTask,
      normalizeBookmarkForSubmission,
    ],
  );

  const runSync = useCallback(
    async (request: PendingSyncRequest) => {
      const { task, mode } = request;
      const store = useSyncTaskStatusStore.getState();
      store.beginSyncSession(task.id, task.name);
      openSyncSession(task);

      const fileBatchChannel = new Channel<
        SyncFileBatchEvent | SyncFileBatchEvent['entries']
      >();

      try {
        setSyncing(task.id);
        showToast(
          mode === 'dryRunArtifact'
            ? t('syncTasks.syncNowFromDryRun', {
                defaultValue: 'Sync Now',
              }) +
                ': ' +
                task.name
            : t('syncTasks.startSync') + ': ' + task.name,
          'info',
        );

        fileBatchChannel.onmessage = (payload) => {
          const currentSession = store.getSyncSession(task.id);
          if (!currentSession || isTerminalSyncSessionStatus(currentSession.status)) {
            return;
          }

          const batch =
            Array.isArray(payload)
              ? {
                  taskId: task.id,
                  origin: 'manual' as const,
                  entries: payload,
                }
              : {
                  ...payload,
                  taskId: payload.taskId ?? task.id,
                  origin: payload.origin ?? 'manual',
                };

          store.appendSyncFileBatch(task.id, {
            ...batch,
            taskId: batch.taskId ?? task.id,
            origin: batch.origin ?? 'manual',
          });
        };

        const execution =
          mode === 'dryRunArtifact'
            ? await invoke<SyncExecutionResult>('start_sync_from_dry_run', {
                taskId: task.id,
                fileBatchChannel,
              })
            : await invoke<SyncExecutionResult>('start_sync', {
                taskId: task.id,
                taskName: task.name,
                source: task.source,
                target: task.target,
                checksumMode: task.checksumMode,
                verifyAfterCopy: task.verifyAfterCopy ?? true,
                excludePatterns: getPatternsForSets(task.exclusionSets || []),
                saveRuleId: task.saveRuleId ?? null,
                fileBatchChannel,
              });
        showTargetPreflightToast(execution.targetPreflight, showToast, t);

        if (execution.hasPendingConflicts) {
          showToast(
            t('conflict.detectedAfterSync', {
              count: execution.conflictCount,
              defaultValue: `동기화 완료. ${execution.conflictCount}개 항목은 타겟이 더 최신하여 검토가 필요합니다.`,
            }),
            'warning',
          );
          await loadConflictSessions();

          if (execution.conflictSessionId) {
            setInlineConfirm({
              title: t('conflict.queueTitle', {
                defaultValue: '확인이 필요한 목록',
              }),
              message: t('conflict.openNowPrompt', {
                defaultValue: '지금 검토 창을 열어 처리하시겠습니까?',
              }),
              confirmLabel: t('common.open', { defaultValue: 'Open' }),
              cancelLabel: t('common.cancel', { defaultValue: 'Cancel' }),
              onConfirm: async () => {
                await invoke('open_conflict_review_window', {
                  sessionId: execution.conflictSessionId,
                });
              },
            });
          }
        } else {
          showToast(t('sync.syncComplete'), 'success');
        }

        if (shouldEnableAutoUnmount(task)) {
          if (execution.hasPendingConflicts) {
            showToast(
              t('conflict.autoUnmountSkipped', {
                defaultValue:
                  '충돌 검토가 남아 있어 자동 unmount를 생략했습니다.',
              }),
              'warning',
            );
          } else {
            const isSessionDisabled = await invoke<boolean>(
              'is_auto_unmount_session_disabled',
              {
                taskId: task.id,
              },
            );
            if (isSessionDisabled) {
              const suppressedMessage = t(
                'syncTasks.autoUnmountSuppressedStatus',
                {
                  defaultValue:
                    '이번 세션에서는 auto-unmount가 비활성화되어 마운트를 유지합니다.',
                },
              );
              useSyncTaskStatusStore.getState().setLastLog(task.id, {
                message: suppressedMessage,
                timestamp: new Date().toLocaleTimeString(),
                level: 'warning',
              });
              showToast(suppressedMessage, 'info');
              return;
            }

            try {
              await invoke('unmount_volume', { path: task.source });
              useSyncTaskStatusStore.getState().setLastLog(task.id, {
                message: t('syncTasks.autoUnmountConfirmedStatus', {
                  defaultValue: 'Unmount 확인 완료',
                }),
                timestamp: new Date().toLocaleTimeString(),
                level: 'success',
              });
              showToast(
                t('syncTasks.unmountSuccess', {
                  defaultValue: '볼륨이 안전하게 제거되었습니다.',
                }),
                'success',
              );
            } catch (unmountError) {
              console.error('Auto unmount failed:', unmountError);
              useSyncTaskStatusStore.getState().setLastLog(task.id, {
                message: t('syncTasks.autoUnmountFailedStatus', {
                  defaultValue: 'Unmount 실패',
                }),
                timestamp: new Date().toLocaleTimeString(),
                level: 'warning',
              });
              showToast(
                t('syncTasks.unmountFailed', {
                  defaultValue: '볼륨 제거 실패',
                }),
                'warning',
              );
            }
          }
        }
      } catch (error) {
        console.error('Sync failed:', error);
        const errorMessage = getErrorMessage(error);
        if (mode === 'dryRunArtifact' && isDryRunArtifactReuseError(errorMessage)) {
          useSyncTaskStatusStore.getState().clearSyncSession(task.id);
          openDryRunSession(task);
          showToast(
            t('syncTasks.dryRunSyncRequiresRerun', {
              defaultValue:
                'Dry Run result is stale or unavailable. Run Dry Run again before syncing.',
            }),
            'warning',
          );
          return;
        }
        if (!isTerminalSyncSessionStatus(store.getSyncSession(task.id)?.status)) {
          store.failSyncSession(task.id, errorMessage);
        }
        showToast(errorMessage, 'error');
        if (isUuidSourceResolutionError(errorMessage)) {
          onRequestSourceRecommendationReview?.(task.id);
        }
      } finally {
        setSyncing(null);
      }
    },
    [
      getPatternsForSets,
      loadConflictSessions,
      onRequestSourceRecommendationReview,
      openDryRunSession,
      openSyncSession,
      showToast,
      t,
    ],
  );

  const startSync = useCallback(
    (task: SyncTask, mode: PendingSyncRequest['mode'] = 'fresh') => {
      setPendingSyncRequest({ task, mode });
    },
    [],
  );

  const startSyncFromDryRun = useCallback(
    (task: SyncTask) => {
      setPendingSyncRequest({ task, mode: 'dryRunArtifact' });
    },
    [],
  );

  const confirmPendingSync = useCallback(async () => {
    if (!pendingSyncRequest) {
      return;
    }

    const request = pendingSyncRequest;
    setPendingSyncRequest(null);
    await runSync(request);
  }, [pendingSyncRequest, runSync]);

  const handleSync = useCallback(
    async (task: SyncTask) => {
      if (syncing === task.id) {
        requestCancel('sync', task.id);
        return;
      }

      if (syncing) {
        return;
      }

      startSync(task, 'fresh');
    },
    [requestCancel, startSync, syncing],
  );

  const handleToggleWatchMode = useCallback(
    async (task: SyncTask) => {
      if (watchTogglePendingIds.has(task.id)) {
        return;
      }

      const previousWatchMode = task.watchMode ?? false;
      const nextWatchMode = !previousWatchMode;

      if (previousWatchMode && !nextWatchMode) {
        setInlineConfirm({
          title: t('syncTasks.watchToggleOff'),
          message: t('syncTasks.confirmWatchDisable', {
            defaultValue: 'Watch Mode를 끄시겠습니까?',
          }),
          onConfirm: async () => {
            setWatchTogglePendingIds((previous) => {
              const next = new Set(previous);
              next.add(task.id);
              return next;
            });

            try {
              await updateTask(task.id, { watchMode: nextWatchMode });
              const reflected = await waitForWatchState(task.id, nextWatchMode);

              if (!reflected) {
                await updateTask(task.id, { watchMode: previousWatchMode });
                showToast(t('syncTasks.watchToggleFailed'), 'error');
                return;
              }

              showToast(
                nextWatchMode
                  ? t('syncTasks.watchStarting')
                  : t('syncTasks.watchStopping'),
                'success',
              );
            } catch (error) {
              try {
                await updateTask(task.id, { watchMode: previousWatchMode });
              } catch (rollbackError) {
                console.error('Watch toggle rollback failed:', rollbackError);
              }

              console.error('Watch toggle failed:', error);
              showToast(getErrorMessage(error), 'error');
            } finally {
              setWatchTogglePendingIds((previous) => {
                const next = new Set(previous);
                next.delete(task.id);
                return next;
              });
            }
          },
        });
        return;
      }

      setWatchTogglePendingIds((previous) => {
        const next = new Set(previous);
        next.add(task.id);
        return next;
      });

      try {
        await updateTask(task.id, { watchMode: nextWatchMode });
        const reflected = await waitForWatchState(task.id, nextWatchMode);

        if (!reflected) {
          await updateTask(task.id, { watchMode: previousWatchMode });
          showToast(t('syncTasks.watchToggleFailed'), 'error');
          return;
        }

        showToast(
          nextWatchMode
            ? t('syncTasks.watchStarting')
            : t('syncTasks.watchStopping'),
          'success',
        );
      } catch (error) {
        try {
          await updateTask(task.id, { watchMode: previousWatchMode });
        } catch (rollbackError) {
          console.error('Watch toggle rollback failed:', rollbackError);
        }

        console.error('Watch toggle failed:', error);
        showToast(getErrorMessage(error), 'error');
      } finally {
        setWatchTogglePendingIds((previous) => {
          const next = new Set(previous);
          next.delete(task.id);
          return next;
        });
      }
    },
    [showToast, t, updateTask, watchTogglePendingIds],
  );

  const runDryRun = useCallback(
    async (task: SyncTask) => {
      const store = useSyncTaskStatusStore.getState();
      store.beginDryRunSession(task.id, task.name);
      store.setDryRunning(task.id, true);
      openDryRunSession(task);
      showToast(t('syncTasks.dryRun') + '...', 'info');

      const diffBatchChannel = new Channel<DryRunDiffBatchEvent>((batch) => {
        if (isTerminalDryRunSessionStatus(store.getDryRunSession(task.id)?.status)) {
          return;
        }

        store.setDryRunning(task.id, true);
        store.appendDryRunDiffBatch(task.id, {
          ...batch,
          taskId: batch.taskId ?? task.id,
        });
      });

      try {
        const result = await invoke<DryRunResult>('sync_dry_run', {
          taskId: task.id,
          source: task.source,
          target: task.target,
          checksumMode: task.checksumMode,
          excludePatterns: getPatternsForSets(task.exclusionSets || []),
          saveRuleId: task.saveRuleId ?? null,
          diffBatchChannel,
        });
        store.completeDryRunSession(task.id, result);
        showTargetPreflightToast(result.targetPreflight, showToast, t);
        showToast(t('syncTasks.dryRun') + ' ' + t('common.success'), 'success');
      } catch (error) {
        console.error('Dry run failed:', error);
        const errorMessage = getErrorMessage(error);
        store.failDryRunSession(task.id, errorMessage);
        if (errorMessage.toLowerCase().includes('cancel')) {
          return;
        }
        showToast(errorMessage, 'error');
        if (isUuidSourceResolutionError(errorMessage)) {
          onRequestSourceRecommendationReview?.(task.id);
        }
      } finally {
        store.setDryRunning(task.id, false);
      }
    },
    [
      getPatternsForSets,
      onRequestSourceRecommendationReview,
      openDryRunSession,
      showToast,
      t,
    ],
  );

  const confirmPendingDryRun = useCallback(async () => {
    if (!pendingDryRunTask) {
      return;
    }

    const task = pendingDryRunTask;
    setPendingDryRunTask(null);
    await runDryRun(task);
  }, [pendingDryRunTask, runDryRun]);

  const startDryRun = useCallback((task: SyncTask) => {
    setPendingDryRunTask(task);
  }, []);

  const handleDryRun = useCallback(
    async (task: SyncTask) => {
      const taskStatus = statuses.get(task.id);
      const existingSession = dryRunSessions.get(task.id);

      if (existingSession) {
        openDryRunSession(task);
        return;
      }

      if (taskStatus?.status === 'dryRunning') {
        requestCancel('dryRun', task.id);
        return;
      }

      await startDryRun(task);
    },
    [dryRunSessions, openDryRunSession, requestCancel, startDryRun, statuses],
  );

  const handleDelete = useCallback(
    async (task: SyncTask) => {
      setInlineConfirm({
        title: t('syncTasks.deleteTask', { defaultValue: 'Delete Task' }),
        message: t('syncTasks.confirmDelete', {
          defaultValue: 'Are you sure you want to delete this task?',
        }),
        onConfirm: async () => {
          try {
            await deleteTask(task.id);
            clearDryRunSession(task.id);
            useSyncTaskStatusStore.getState().clearSyncSession(task.id);
            showToast(t('syncTasks.deleteTask') + ': ' + task.name, 'warning');
          } catch (error) {
            showToast(getErrorMessage(error), 'error');
          }
        },
      });
    },
    [clearDryRunSession, deleteTask, showToast, t],
  );

  const handleEditorClose = useCallback(async () => {
    await reload();
  }, [reload]);

  const handleCancelConfirm = useCallback(async () => {
    if (!cancelConfirm) {
      return;
    }

    try {
      await invoke('cancel_operation', {
        taskId: cancelConfirm.taskId,
        operationType: cancelConfirm.type,
      });
      showToast(
        t('syncTasks.cancelled', { defaultValue: '작업이 취소되었습니다.' }),
        'warning',
      );
    } catch (error) {
      console.error('Cancel failed:', error);
      showToast(String(error), 'error');
    } finally {
      if (cancelConfirm.type === 'sync') {
        setSyncing(null);
      }
      setCancelConfirm(null);
    }
  }, [cancelConfirm, showToast, t]);

  const handleOpenConflictSession = useCallback(
    async (sessionId: string) => {
      try {
        await invoke('open_conflict_review_window', { sessionId });
      } catch (error) {
        showToast(getErrorMessage(error), 'error');
      }
    },
    [showToast],
  );

  const clearInlineConfirm = useCallback(() => {
    setInlineConfirm(null);
  }, []);

  const handleInlineConfirm = useCallback(async () => {
    if (!inlineConfirm) {
      return;
    }

    const request = inlineConfirm;
    setInlineConfirm(null);
    await request.onConfirm();
  }, [inlineConfirm]);

  return {
    syncing,
    pendingSyncRequest,
    watchTogglePendingIds,
    cancelConfirm,
    pendingDryRunTask,
    inlineConfirm,
    savingTask,
    conflictSessions,
    conflictSessionsLoading,
    clearCancelConfirm,
    clearInlineConfirm,
    cancelPendingSync,
    cancelPendingDryRun,
    confirmPendingSync,
    confirmPendingDryRun,
    requestCancel,
    closeForm,
    openCreateForm,
    openEditTask,
    openLogsView,
    openOrphansView,
    loadConflictSessions,
    handleSubmit,
    startSync,
    startSyncFromDryRun,
    handleSync,
    handleToggleWatchMode,
    startDryRun,
    handleDryRun,
    handleDelete,
    handleEditorClose,
    handleCancelConfirm,
    handleInlineConfirm,
    handleOpenConflictSession,
  };
}

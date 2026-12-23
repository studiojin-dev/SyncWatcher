import {
  IconDisc,
  IconEye,
  IconFlask,
  IconGhost,
  IconList,
  IconPlayerPlay,
  IconPlayerStop,
} from '@tabler/icons-react';
import { CardAnimation } from '../../components/ui/Animations';
import ConflictSessionListPanel from '../../components/features/ConflictSessionListPanel';
import { formatBytes, type DataUnitSystem } from '../../utils/formatBytes';
import type { SyncTask } from '../../hooks/useSyncTasks';
import type { TaskStatus } from '../../hooks/useSyncTaskStatus';
import type {
  ConflictSessionSummary,
  DryRunSessionState,
} from '../../types/syncEngine';
import type { TranslateFn } from './helpers';

interface SyncTaskListProps {
  tasks: SyncTask[];
  statuses: Map<string, TaskStatus>;
  dryRunSessions: Map<string, DryRunSessionState>;
  watchingTaskIds: Set<string>;
  queuedTaskIds: Set<string>;
  watchTogglePendingIds: Set<string>;
  syncing: string | null;
  conflictSessions: ConflictSessionSummary[];
  conflictSessionsLoading: boolean;
  dataUnitSystem: DataUnitSystem;
  getPatternsForSets: (setIds: string[]) => string[];
  getSaveRuleName?: (id: string | null | undefined) => string | null;
  t: TranslateFn;
  onRefreshConflictSessions: () => void;
  onOpenConflictSession: (sessionId: string) => void;
  onDryRun: (task: SyncTask) => void;
  onSync: (task: SyncTask) => void;
  onToggleWatchMode: (task: SyncTask) => void;
  onEditTask: (task: SyncTask) => void;
  onDeleteTask: (task: SyncTask) => void;
  onShowOrphans: (task: SyncTask, excludePatterns: string[]) => void;
  onShowLogs: (task: SyncTask) => void;
}

function renderLastLog(
  taskStatus: TaskStatus | undefined,
  dataUnitSystem: DataUnitSystem,
  t: TranslateFn,
) {
  const progress = taskStatus?.progress;
  let progressSuffix = '';

  if (progress) {
    const overallPercent =
      progress.totalBytes && progress.totalBytes > 0
        ? Math.min(
            100,
            Math.round(
              ((progress.processedBytes || 0) / progress.totalBytes) * 100,
            ),
          )
        : progress.total > 0
          ? Math.min(
              100,
              Math.round((progress.current / progress.total) * 100),
            )
          : 0;
    const currentFileSize = progress.currentFileTotalBytes || 0;
    const currentFilePercent =
      currentFileSize > 0
        ? Math.min(
            100,
            Math.round(
              ((progress.currentFileBytesCopied || 0) / currentFileSize) * 100,
            ),
          )
        : 0;

    if (currentFileSize > 0) {
      progressSuffix = ` | ${formatBytes(currentFileSize, dataUnitSystem)} • ${currentFilePercent}% • ${overallPercent}%`;
    } else if (overallPercent > 0) {
      progressSuffix = ` | ${overallPercent}%`;
    }
  }

  if (!taskStatus?.lastLog) {
    const fallbackKey =
      taskStatus?.status === 'watching'
        ? 'syncTasks.watchStatusWatching'
        : taskStatus?.status === 'queued'
          ? 'syncTasks.watchStatusQueued'
          : taskStatus?.status === 'syncing'
            ? 'syncTasks.watchStatusSyncing'
            : taskStatus?.status === 'dryRunning'
              ? 'syncTasks.watchStatusDryRunning'
              : 'syncTasks.watchStatusIdle';

    return (
      <span className="text-[var(--text-secondary)] shrink-0">
        {t(fallbackKey, {
          defaultValue:
            taskStatus?.status === 'watching'
              ? 'Watching for changes...'
              : taskStatus?.status === 'queued'
                ? 'Queued for watch sync...'
                : taskStatus?.status === 'syncing'
                  ? 'Syncing...'
                  : taskStatus?.status === 'dryRunning'
                    ? 'Dry Run in progress...'
                    : 'No logs yet',
        })}
      </span>
    );
  }

  const renderedMessage = `${taskStatus.lastLog.message}${progressSuffix}`;
  const toneClass =
    taskStatus.lastLog.level === 'success'
      ? 'text-[var(--accent-success-text)]'
      : taskStatus.lastLog.level === 'error'
        ? 'text-[var(--accent-error-text)]'
        : taskStatus.lastLog.level === 'warning'
          ? 'text-[var(--accent-warning-text)]'
          : 'text-[var(--text-primary)]';

  return (
    <div className="flex-1 min-w-0 flex items-center">
      <span className="text-[var(--text-secondary)] mr-2 shrink-0 whitespace-nowrap">
        [{taskStatus.lastLog.timestamp}]
      </span>
      <span className={`block truncate flex-1 min-w-0 ${toneClass}`} title={renderedMessage}>
        {renderedMessage}
      </span>
    </div>
  );
}

function SyncTaskList({
  tasks,
  statuses,
  dryRunSessions,
  watchingTaskIds,
  queuedTaskIds,
  watchTogglePendingIds,
  syncing,
  conflictSessions,
  conflictSessionsLoading,
  dataUnitSystem,
  getPatternsForSets,
  getSaveRuleName,
  t,
  onRefreshConflictSessions,
  onOpenConflictSession,
  onDryRun,
  onSync,
  onToggleWatchMode,
  onEditTask,
  onDeleteTask,
  onShowOrphans,
  onShowLogs,
}: SyncTaskListProps) {
  return (
    <div className="grid gap-6">
      <ConflictSessionListPanel
        sessions={conflictSessions}
        loading={conflictSessionsLoading}
        onRefresh={onRefreshConflictSessions}
        onOpenSession={onOpenConflictSession}
      />
      {tasks.map((task, index) => {
        const taskStatus = statuses.get(task.id);
        const hasDryRunSession = dryRunSessions.has(task.id);
        const isDryRunning = taskStatus?.status === 'dryRunning';

        return (
          <CardAnimation key={task.id} index={index}>
            <div className="neo-box p-5 relative transition-opacity">
              <div className="flex flex-col md:flex-row justify-between items-start gap-4">
                <div className="min-w-0 flex-1 w-full">
                  <div className="flex items-center gap-3 mb-2">
                    <h3 className="text-lg font-heading font-black uppercase tracking-tight truncate">
                      {task.name}
                    </h3>
                    <div className="flex gap-1.5 items-center">
                      <span
                        className={`px-1.5 py-0.5 text-[10px] font-bold border-2 transition-colors ${
                          task.checksumMode
                            ? 'border-black bg-[var(--color-accent-warning)] text-black'
                            : 'border-[var(--border-main)] bg-[var(--bg-secondary)] border-dashed text-[var(--text-secondary)] grayscale'
                        }`}
                        role="img"
                        aria-label={`${t('syncTasks.checksumMode', { defaultValue: 'Checksum Mode' })}: ${task.checksumMode ? t('common.on', { defaultValue: 'On' }) : t('common.off', { defaultValue: 'Off' })}`}
                        title={t('syncTasks.checksumMode', { defaultValue: 'Checksum Mode' })}
                      >
                        CHK
                      </span>
                      <span
                        className={`p-0.5 border-2 transition-colors flex items-center justify-center ${
                          task.watchMode
                            ? 'border-black bg-[var(--accent-success)] text-black'
                            : 'border-[var(--border-main)] bg-[var(--bg-secondary)] border-dashed text-[var(--text-secondary)] grayscale'
                        }`}
                        role="img"
                        aria-label={`${t('syncTasks.watchMode', { defaultValue: 'Watch Mode' })}: ${task.watchMode ? t('common.on', { defaultValue: 'On' }) : t('common.off', { defaultValue: 'Off' })}`}
                        title={t('syncTasks.watchMode', { defaultValue: 'Watch Mode' })}
                      >
                        <IconEye size={12} stroke={3} aria-hidden="true" />
                      </span>
                      <span
                        className={`p-0.5 border-2 transition-colors flex items-center justify-center ${
                          task.autoUnmount
                            ? 'border-black bg-[var(--accent-main)] text-white'
                            : 'border-[var(--border-main)] bg-[var(--bg-secondary)] border-dashed text-[var(--text-secondary)] grayscale'
                        }`}
                        role="img"
                        aria-label={`${t('syncTasks.autoUnmount', { defaultValue: 'Auto Unmount' })}: ${task.autoUnmount ? t('common.on', { defaultValue: 'On' }) : t('common.off', { defaultValue: 'Off' })}`}
                        title={t('syncTasks.autoUnmount', { defaultValue: 'Auto Unmount' })}
                      >
                        <IconDisc size={12} stroke={3} aria-hidden="true" />
                      </span>
                      {task.saveRuleId ? (
                        <span
                          className="px-1.5 py-0.5 text-[10px] font-bold border-2 border-black bg-[var(--accent-info)] text-white truncate max-w-[160px]"
                          title={`${t('syncTasks.saveRule', {
                            defaultValue: 'Save rule',
                          })}: ${getSaveRuleName?.(task.saveRuleId) ?? task.saveRuleId}`}
                          data-testid={`save-rule-badge-${task.id}`}
                        >
                          {getSaveRuleName?.(task.saveRuleId) ?? task.saveRuleId}
                        </span>
                      ) : null}
                    </div>
                  </div>
                  <div className="flex gap-2 pb-2 shrink-0 md:self-start self-end mt-2 md:mt-0">
                    <button
                      className={`p-2 border-2 border-[var(--border-main)] transition-all ${
                        isDryRunning
                          ? 'bg-[var(--color-accent-warning)] text-black animate-pulse'
                          : 'hover:bg-[var(--bg-tertiary)]'
                      }`}
                      type="button"
                      onClick={() => onDryRun(task)}
                      aria-label={
                        hasDryRunSession
                          ? t('syncTasks.dryRun')
                          : isDryRunning
                            ? t('syncTasks.cancelDryRun', { defaultValue: 'Cancel Dry Run' })
                            : t('syncTasks.dryRun')
                      }
                      title={
                        hasDryRunSession
                          ? t('syncTasks.dryRun')
                          : isDryRunning
                            ? t('common.cancel', { defaultValue: '취소' })
                            : t('syncTasks.dryRun')
                      }
                    >
                      {isDryRunning ? (
                        <IconPlayerStop size={20} stroke={2} aria-hidden="true" />
                      ) : (
                        <IconFlask size={20} stroke={2} aria-hidden="true" />
                      )}
                    </button>
                    <button
                      className={`p-2 border-2 border-[var(--border-main)] transition-all ${
                        syncing === task.id
                          ? 'bg-[var(--color-accent-error)] animate-pulse text-white'
                          : 'bg-[var(--accent-main)] text-white hover:shadow-[2px_2px_0_0_black]'
                      }`}
                      type="button"
                      onClick={() => onSync(task)}
                      disabled={syncing !== null && syncing !== task.id}
                      aria-label={
                        syncing === task.id
                          ? t('syncTasks.cancelSync', { defaultValue: 'Cancel Sync' })
                          : t('syncTasks.startSync')
                      }
                      title={
                        syncing === task.id
                          ? t('common.cancel', { defaultValue: '취소' })
                          : t('syncTasks.startSync')
                      }
                    >
                      {syncing === task.id ? (
                        <IconPlayerStop size={20} stroke={2} aria-hidden="true" />
                      ) : (
                        <IconPlayerPlay size={20} stroke={2} aria-hidden="true" />
                      )}
                    </button>
                    <button
                      className={`p-2 border-2 border-[var(--border-main)] transition-all ${
                        watchTogglePendingIds.has(task.id)
                          ? 'opacity-60 cursor-not-allowed'
                          : watchingTaskIds.has(task.id)
                            ? 'bg-[var(--accent-success)] text-black'
                            : 'hover:bg-[var(--bg-tertiary)]'
                      }`}
                      type="button"
                      onClick={() => onToggleWatchMode(task)}
                      disabled={watchTogglePendingIds.has(task.id)}
                      aria-pressed={watchingTaskIds.has(task.id)}
                      aria-label={
                        (task.watchMode ?? false)
                          ? t('syncTasks.watchToggleOff')
                          : t('syncTasks.watchToggleOn')
                      }
                      title={
                        (task.watchMode ?? false)
                          ? t('syncTasks.watchToggleOff')
                          : t('syncTasks.watchToggleOn')
                      }
                    >
                      <IconEye size={20} stroke={2} aria-hidden="true" />
                    </button>
                    {queuedTaskIds.has(task.id) ? (
                      <span role="status" className="px-2 py-1 text-[10px] font-bold border-2 border-[var(--border-main)] bg-[var(--color-accent-warning)] text-black">
                        QUEUED
                      </span>
                    ) : null}
                    <div className="w-[2px] h-auto bg-[var(--border-main)] mx-1"></div>
                    <button
                      className="px-3 py-1 font-bold font-mono text-xs border-2 border-[var(--border-main)] hover:bg-[var(--bg-tertiary)]"
                      type="button"
                      aria-label={`${t('syncTasks.editTask', { defaultValue: 'Edit Task' })}: ${task.name}`}
                      onClick={() => onEditTask(task)}
                    >
                      EDIT
                    </button>
                    <button
                      className="px-3 py-1 font-bold font-mono text-xs border-2 border-[var(--border-main)] hover:bg-[var(--color-accent-error)] hover:text-white transition-colors"
                      type="button"
                      aria-label={`${t('syncTasks.deleteTask', { defaultValue: 'Delete Task' })}: ${task.name}`}
                      onClick={() => onDeleteTask(task)}
                    >
                      DEL
                    </button>
                    <button
                      className="p-2 border-2 border-[var(--border-main)] hover:bg-[var(--bg-tertiary)] transition-colors"
                      onClick={() =>
                        onShowOrphans(
                          task,
                          getPatternsForSets(task.exclusionSets || []),
                        )
                      }
                      type="button"
                      aria-label={t('orphan.title', {
                        defaultValue: 'Orphan Files',
                      })}
                      title={t('orphan.title', {
                        defaultValue: 'Orphan Files',
                      })}
                    >
                      <IconGhost size={20} stroke={2} aria-hidden="true" />
                    </button>
                    <div className="w-[2px] h-auto bg-[var(--border-main)] mx-1"></div>
                    <button
                      className="p-2 border-2 border-[var(--border-main)] hover:bg-[var(--bg-tertiary)] transition-colors"
                      type="button"
                      onClick={() => onShowLogs(task)}
                      aria-label={t('recurringSchedules.viewLogs', { defaultValue: 'View Logs' })}
                      title={t('recurringSchedules.viewLogs', { defaultValue: 'View Logs' })}
                    >
                      <IconList size={20} stroke={2} aria-hidden="true" />
                    </button>
                  </div>
                  <div className="font-mono text-xs bg-[var(--bg-secondary)] p-2 border-2 border-[var(--border-main)] mb-1 break-all">
                    <span className="font-bold text-[var(--accent-main-text)]">
                      SRC:
                    </span>{' '}
                    {task.source}
                  </div>
                  {(task.extraSources ?? []).map((extra, index) => (
                    <div
                      key={`${extra.source}-${index}`}
                      className="font-mono text-xs bg-[var(--bg-secondary)] p-2 border-2 border-[var(--border-main)] mb-1 break-all"
                    >
                      <span className="font-bold text-[var(--accent-main-text)]">
                        SRC {String.fromCharCode('B'.charCodeAt(0) + index)}:
                      </span>{' '}
                      {extra.source}
                    </div>
                  ))}
                  <div className="font-mono text-xs bg-[var(--bg-secondary)] p-2 border-2 border-[var(--border-main)] break-all">
                    <span className="font-bold text-[var(--accent-success-text)]">
                      DST:
                    </span>{' '}
                    {task.target}
                  </div>
                  <div className="mt-2 h-8 px-2 border-2 border-dashed border-[var(--border-main)] bg-[var(--bg-tertiary)] font-mono text-xs flex items-center min-w-0 w-full overflow-hidden">
                    {renderLastLog(taskStatus, dataUnitSystem, t)}
                  </div>
                </div>
              </div>
            </div>
          </CardAnimation>
        );
      })}
    </div>
  );
}

export default SyncTaskList;

import { useMemo } from 'react';
import {
  IconAlertTriangle,
  IconArrowLeft,
  IconPlayerStop,
} from '@tabler/icons-react';
import { useTranslation } from 'react-i18next';
import { useSettings } from '../../hooks/useSettings';
import { useDryRunSession } from '../../hooks/useSyncTaskStatus';
import type { ResultTreeEntry } from './ResultTreeTable';
import ResultTreeTable from './ResultTreeTable';
import { formatBytes } from '../../utils/formatBytes';
import { resultTreePath, type DryRunSessionState } from '../../types/syncEngine';

interface DryRunResultViewProps {
  taskId: string;
  taskName: string;
  onBack: () => void;
  onRequestCancel?: () => void;
  onRequestRerun?: () => void;
  onRequestSyncNow?: () => void;
}

function getStatusLabel(
  status: DryRunSessionState['status'],
  t: (key: string, options?: Record<string, unknown>) => string,
): string {
  switch (status) {
    case 'running':
      return t('dryRun.statusRunning', { defaultValue: 'Running' });
    case 'completed':
      return t('dryRun.statusCompleted', { defaultValue: 'Completed' });
    case 'cancelled':
      return t('dryRun.statusCancelled', { defaultValue: 'Cancelled' });
    case 'failed':
      return t('dryRun.statusFailed', { defaultValue: 'Failed' });
    default:
      return status;
  }
}

function getPhaseLabel(
  phase: string | undefined,
  t: (key: string, options?: Record<string, unknown>) => string,
): string {
  switch (phase) {
    case 'scanningSource':
      return t('dryRun.phaseScanningSource', { defaultValue: 'Scanning source' });
    case 'scanningTarget':
      return t('dryRun.phaseScanningTarget', { defaultValue: 'Scanning target' });
    case 'comparing':
      return t('dryRun.phaseComparing', { defaultValue: 'Comparing' });
    default:
      return phase || t('dryRun.phasePending', { defaultValue: 'Preparing' });
  }
}

export default function DryRunResultView({
  taskId,
  taskName,
  onBack,
  onRequestCancel,
  onRequestRerun,
  onRequestSyncNow,
}: DryRunResultViewProps) {
  const { t } = useTranslation();
  const { settings } = useSettings();
  const session = useDryRunSession(taskId);
  const result = session?.result ?? {
    diffs: [],
    total_files: 0,
    files_to_copy: 0,
    files_modified: 0,
    bytes_to_copy: 0,
    targetPreflight: null,
  };
  const status = session?.status ?? 'running';
  const progress = session?.progress;
  const showTargetPreviewWarning =
    result.targetPreflight?.kind === 'willCreateDirectory';
  const isRunning = status === 'running';
  const isFinished =
    status === 'completed' || status === 'cancelled' || status === 'failed';
  const canSyncNow = status === 'completed';
  const showEmptyState = result.diffs.length === 0 && !isRunning;
  const skippedPreviouslyCopied = result.skipped_previously_copied ?? 0;
  const previouslyCopiedPaths = result.previously_copied_paths ?? [];
  const entries = useMemo<ResultTreeEntry[]>(
    () =>
      result.diffs.map((diff) => ({
        path: resultTreePath(diff.path, diff.source_root),
        targetPath: diff.target_path ?? null,
        typeLabel:
          diff.kind === 'New'
            ? t('dryRun.newFile')
            : t('dryRun.modifiedFile'),
        sourceSize: diff.source_size,
        targetSize: diff.target_size,
        icon: diff.kind === 'New' ? 'new' : 'modified',
      })),
    [result.diffs, t],
  );

  const overallPercent =
    progress?.totalBytes && progress.totalBytes > 0
      ? Math.min(
          100,
          Math.round(((progress.processedBytes || 0) / progress.totalBytes) * 100),
        )
      : progress?.total && progress.total > 0
        ? Math.min(100, Math.round(((progress.current || 0) / progress.total) * 100))
        : null;

  return (
    <div className="neo-box p-5 bg-[var(--bg-primary)] border-3 border-[var(--border-main)] shadow-[6px_6px_0_0_var(--shadow-color)] space-y-4">
      <div className="flex items-start justify-between gap-3">
        <div className="space-y-2 min-w-0">
          <div className="flex items-center gap-2 flex-wrap">
            <h2 className="text-xl font-heading font-bold uppercase">
              {t('syncTasks.dryRun')} · {taskName}
            </h2>
            <span
              role="status"
              className={`px-2 py-1 border-2 text-[10px] font-mono uppercase ${
                status === 'running'
                  ? 'bg-[var(--color-accent-warning)] text-black border-[var(--border-main)]'
                  : status === 'completed'
                    ? 'bg-[var(--accent-success)] text-black border-[var(--border-main)]'
                    : status === 'cancelled'
                      ? 'bg-[var(--bg-tertiary)] border-[var(--border-main)]'
                      : 'bg-[var(--color-accent-error)] text-white border-[var(--border-main)]'
              }`}
            >
              {getStatusLabel(status, t)}
            </span>
          </div>
          <p className="text-xs font-mono text-[var(--text-secondary)]">
            {result.diffs.length} {result.diffs.length === 1 ? 'DIFF' : 'DIFFS'}
          </p>
          {isRunning && progress ? (
            <p className="text-xs font-mono text-[var(--text-secondary)]">
              {getPhaseLabel(progress.phase, t)}
              {progress.message ? ` · ${progress.message}` : ''}
              {overallPercent !== null ? ` · ${overallPercent}%` : ''}
            </p>
          ) : null}
        </div>
        <div className="flex items-center gap-2">
          {isRunning && onRequestCancel ? (
            <button
              type="button"
              onClick={onRequestCancel}
              className="px-3 py-2 border-2 border-[var(--border-main)] font-mono text-xs bg-[var(--color-accent-warning)] text-black hover:opacity-90 inline-flex items-center gap-1"
            >
              <IconPlayerStop size={14} />
              {t('common.cancel', { defaultValue: 'Cancel' })}
            </button>
          ) : null}
          {canSyncNow && onRequestSyncNow ? (
            <button
              type="button"
              onClick={onRequestSyncNow}
              className="px-3 py-2 border-2 border-[var(--border-main)] font-mono text-xs bg-[var(--accent-success)] text-black hover:opacity-90 inline-flex items-center gap-1"
            >
              {t('syncTasks.syncNowFromDryRun', {
                defaultValue: 'Sync Now',
              })}
            </button>
          ) : null}
          {isFinished && onRequestRerun ? (
            <button
              type="button"
              onClick={onRequestRerun}
              className="px-3 py-2 border-2 border-[var(--border-main)] font-mono text-xs bg-[var(--accent-main)] text-white hover:opacity-90 inline-flex items-center gap-1"
            >
              {t('common.retry', { defaultValue: 'Run Again' })}
            </button>
          ) : null}
          <button
            type="button"
            onClick={onBack}
            className="px-3 py-2 border-2 border-[var(--border-main)] font-mono text-xs hover:bg-[var(--bg-tertiary)] inline-flex items-center gap-1"
          >
            <IconArrowLeft size={14} />
            {t('common.back', { defaultValue: 'Back' })}
          </button>
        </div>
      </div>

      {showTargetPreviewWarning ? (
        <div className="flex items-start gap-2 border-2 border-[var(--border-main)] bg-[var(--color-accent-warning)]/20 px-3 py-3 text-sm">
          <IconAlertTriangle size={18} className="mt-0.5 shrink-0" />
          <p>
            {t('dryRun.targetWillBeCreatedBanner', {
              path: result.targetPreflight?.path ?? '',
              defaultValue:
                "Target directory doesn't exist yet. Dry Run is previewing it as empty, so items can appear as New and Target Size stays blank until sync creates {{path}}.",
            })}
          </p>
        </div>
      ) : null}

      {session?.error && isFinished ? (
        <div className="flex items-start gap-2 border-2 border-[var(--border-main)] bg-[var(--color-accent-error)]/15 px-3 py-3 text-sm">
          <IconAlertTriangle size={18} className="mt-0.5 shrink-0" />
          <p>{session.error}</p>
        </div>
      ) : null}

      <div className="grid grid-cols-2 md:grid-cols-4 gap-2">
        <div className="p-2 border-2 border-[var(--border-main)] bg-[var(--bg-secondary)]">
          <p className="text-[10px] font-mono text-[var(--text-secondary)] uppercase">
            {t('dryRun.totalFiles')}
          </p>
          <p className="font-bold text-lg">{result.total_files}</p>
        </div>
        <div className="p-2 border-2 border-[var(--border-main)] bg-[var(--bg-secondary)]">
          <p className="text-[10px] font-mono text-[var(--text-secondary)] uppercase">
            {t('dryRun.filesToCopy')}
          </p>
          <p className="font-bold text-lg">{result.files_to_copy}</p>
        </div>
        <div className="p-2 border-2 border-[var(--border-main)] bg-[var(--bg-secondary)]">
          <p className="text-[10px] font-mono text-[var(--text-secondary)] uppercase">
            {t('dryRun.filesModified')}
          </p>
          <p className="font-bold text-lg">{result.files_modified}</p>
        </div>
        <div className="p-2 border-2 border-[var(--border-main)] bg-[var(--bg-secondary)]">
          <p className="text-[10px] font-mono text-[var(--text-secondary)] uppercase">
            {t('dryRun.bytesToCopy')}
          </p>
          <p className="font-bold text-lg">
            {formatBytes(result.bytes_to_copy, settings.dataUnitSystem)}
          </p>
        </div>
      </div>

      {isRunning && progress ? (
        <div className="space-y-2 border-2 border-[var(--border-main)] bg-[var(--bg-secondary)] p-3">
          <div className="flex items-center justify-between gap-3 text-xs font-mono text-[var(--text-secondary)]">
            <span>{getPhaseLabel(progress.phase, t)}</span>
            <span>
              {overallPercent !== null
                ? `${overallPercent}%`
                : t('dryRun.statusRunning', { defaultValue: 'Running' })}
            </span>
          </div>
          <div
            role="progressbar"
            aria-label={t('dryRun.progressLabel', { defaultValue: 'Dry run progress' })}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={overallPercent ?? undefined}
            aria-valuetext={
              overallPercent !== null
                ? `${getPhaseLabel(progress.phase, t)} ${overallPercent}%`
                : getPhaseLabel(progress.phase, t)
            }
            className="h-2 border border-[var(--border-main)] bg-[var(--bg-primary)] overflow-hidden"
          >
            <div
              className="h-full bg-[var(--accent-main)] transition-[width] duration-300"
              style={{ width: `${overallPercent ?? 12}%` }}
            />
          </div>
          {progress.message ? (
            <div className="text-xs font-mono text-[var(--text-secondary)] break-all">
              {progress.message}
            </div>
          ) : null}
        </div>
      ) : null}

      {skippedPreviouslyCopied > 0 ? (
        <details className="border-2 border-[var(--border-main)] bg-[var(--bg-secondary)] text-sm">
          <summary className="cursor-pointer px-3 py-2 font-bold">
            {t('dryRun.previouslyCopied', {
              count: skippedPreviouslyCopied,
              defaultValue: 'Skipped {{count}} files already copied by this task',
            })}
          </summary>
          <ul className="max-h-60 overflow-auto border-t-2 border-[var(--border-main)] px-3 py-2 font-mono text-xs space-y-0.5">
            {previouslyCopiedPaths.map((path, index) => (
              // 여러 소스가 같은 상대 경로를 가질 수 있어 순서로 구분한다.
              <li key={`${index}:${path}`} className="break-all">
                {path}
              </li>
            ))}
          </ul>
          {previouslyCopiedPaths.length < skippedPreviouslyCopied ? (
            <p className="border-t-2 border-[var(--border-main)] px-3 py-2 text-xs font-mono text-[var(--text-secondary)]">
              {t('dryRun.previouslyCopiedTruncated', {
                shown: previouslyCopiedPaths.length,
                defaultValue: 'Showing the first {{shown}} files.',
              })}
            </p>
          ) : null}
        </details>
      ) : null}

      <div className="border-2 border-[var(--border-main)] bg-[var(--bg-secondary)]">
        {showEmptyState ? (
          <div className="p-4 text-sm font-mono text-[var(--text-secondary)]">
            {t('dryRun.noChanges')}
          </div>
        ) : result.diffs.length === 0 ? (
          <div className="p-4 text-sm font-mono text-[var(--text-secondary)]">
            {isRunning
              ? t('dryRun.scanning', { defaultValue: 'Scanning...' })
              : t('dryRun.noChanges')}
          </div>
        ) : (
          <ResultTreeTable
            entries={entries}
            unitSystem={settings.dataUnitSystem}
            t={t}
          />
        )}
      </div>
    </div>
  );
}

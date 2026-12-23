import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { ReactNode } from 'react';
import SyncTaskList from './SyncTaskList';
import type { SyncTask } from '../../hooks/useSyncTasks';
import type { TaskStatus } from '../../hooks/useSyncTaskStatus';

vi.mock('../../components/ui/Animations', () => ({
  CardAnimation: ({ children }: { children: ReactNode }) => <>{children}</>,
}));

vi.mock('../../components/features/ConflictSessionListPanel', () => ({
  default: () => null,
}));

const TASK: SyncTask = {
  id: 'task-1',
  name: 'Card import',
  source: '/tmp/source',
  target: '/tmp/target',
  checksumMode: true,
  watchMode: false,
  autoUnmount: false,
  verifyAfterCopy: true,
  exclusionSets: [],
};

function renderList(
  progress: TaskStatus['progress'],
  options: { syncing?: string | null; queued?: boolean; task?: Partial<SyncTask> } = {},
) {
  const status: TaskStatus = {
    taskId: 'task-1',
    status: 'syncing',
    lastLog: { message: 'Copying DSC0001.ARW', timestamp: '10:00:00', level: 'info' },
    progress,
  };

  render(
    <SyncTaskList
      tasks={[{ ...TASK, ...options.task }]}
      statuses={new Map([['task-1', status]])}
      dryRunSessions={new Map()}
      watchingTaskIds={new Set()}
      queuedTaskIds={new Set(options.queued ? ['task-1'] : [])}
      watchTogglePendingIds={new Set()}
      syncing={options.syncing ?? null}
      conflictSessions={[]}
      conflictSessionsLoading={false}
      dataUnitSystem="binary"
      getPatternsForSets={() => []}
      t={(key, options) => (typeof options?.defaultValue === 'string' ? options.defaultValue : key)}
      onRefreshConflictSessions={vi.fn()}
      onOpenConflictSession={vi.fn()}
      onDryRun={vi.fn()}
      onSync={vi.fn()}
      onToggleWatchMode={vi.fn()}
      onEditTask={vi.fn()}
      onDeleteTask={vi.fn()}
      onShowOrphans={vi.fn()}
      onShowLogs={vi.fn()}
    />,
  );
}

describe('SyncTaskList progress suffix', () => {
  it('prefers byte progress over file counts', () => {
    renderList({ current: 1, total: 10, processedBytes: 250, totalBytes: 1000 });

    expect(screen.getByText(/Copying DSC0001\.ARW \| 25%/)).toBeInTheDocument();
  });

  it('falls back to file counts when no byte total is known', () => {
    renderList({ current: 3, total: 4 });

    expect(screen.getByText(/Copying DSC0001\.ARW \| 75%/)).toBeInTheDocument();
  });

  it('shows current file size and both percentages while a large file copies', () => {
    renderList({
      current: 1,
      total: 2,
      processedBytes: 512,
      totalBytes: 2048,
      currentFileBytesCopied: 512,
      currentFileTotalBytes: 1024,
    });

    expect(screen.getByText(/\| 1 KiB • 50% • 25%/)).toBeInTheDocument();
  });

  it('never reports more than 100% when counters overshoot', () => {
    renderList({
      current: 12,
      total: 10,
      processedBytes: 5000,
      totalBytes: 1000,
      currentFileBytesCopied: 4096,
      currentFileTotalBytes: 1024,
    });

    expect(screen.getByText(/\| 1 KiB • 100% • 100%/)).toBeInTheDocument();
  });

  it('omits the suffix when nothing is known yet', () => {
    renderList({ current: 0, total: 0 });

    expect(screen.getByText('Copying DSC0001.ARW')).toBeInTheDocument();
    expect(screen.queryByText(/%/)).not.toBeInTheDocument();
  });
});

describe('SyncTaskList accessible names', () => {
  it('names every icon-only action and includes the task name where it disambiguates', () => {
    renderList(undefined);

    for (const name of [
      'syncTasks.dryRun',
      'syncTasks.startSync',
      'syncTasks.watchToggleOn',
      'Orphan Files',
      'View Logs',
      'Edit Task: Card import',
      'Delete Task: Card import',
    ]) {
      expect(screen.getByRole('button', { name })).toBeInTheDocument();
    }
  });

  it('switches the sync button name to cancel while that task is syncing', () => {
    renderList(undefined, { syncing: 'task-1' });

    expect(screen.getByRole('button', { name: 'Cancel Sync' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'syncTasks.startSync' })).not.toBeInTheDocument();
  });

  it('exposes option badges as text, not colour alone', () => {
    renderList(undefined, { task: { watchMode: true, autoUnmount: true } });

    expect(screen.getByRole('img', { name: 'Checksum Mode: On' })).toBeInTheDocument();
    expect(screen.getByRole('img', { name: 'Watch Mode: On' })).toBeInTheDocument();
    expect(screen.getByRole('img', { name: 'Auto Unmount: On' })).toBeInTheDocument();
  });

  it('reports disabled options as off', () => {
    renderList(undefined, { task: { checksumMode: false } });

    expect(screen.getByRole('img', { name: 'Checksum Mode: Off' })).toBeInTheDocument();
    expect(screen.getByRole('img', { name: 'Watch Mode: Off' })).toBeInTheDocument();
  });

  it('announces the queued badge as a status', () => {
    renderList(undefined, { queued: true });

    expect(screen.getByRole('status')).toHaveTextContent('QUEUED');
  });
});

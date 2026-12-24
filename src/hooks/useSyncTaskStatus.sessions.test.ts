import { renderHook, act } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import {
  useDryRunSession,
  useSyncSession,
  useSyncTaskStatus,
  useSyncTaskStatusStore,
} from './useSyncTaskStatus';
import type { SyncFileEntry } from '../types/syncEngine';

function resetStore() {
  useSyncTaskStatusStore.setState({
    statuses: new Map(),
    watchingTaskIds: new Set(),
    queuedTaskIds: new Set(),
    syncingTaskIds: new Set(),
    dryRunningTaskIds: new Set(),
    dryRunSessions: new Map(),
    syncSessions: new Map(),
  });
}

function entry(overrides: Partial<SyncFileEntry>): SyncFileEntry {
  return {
    path: 'a.txt',
    kind: 'New',
    status: 'copied',
    source_size: 10,
    target_size: null,
    ...overrides,
  };
}

const store = () => useSyncTaskStatusStore.getState();

describe('useSyncTaskStatusStore dry-run membership', () => {
  beforeEach(resetStore);

  it('marks a task as dryRunning and restores idle when it ends', () => {
    store().setDryRunning('task-1', true);
    expect(store().statuses.get('task-1')?.status).toBe('dryRunning');
    expect(store().dryRunningTaskIds.has('task-1')).toBe(true);

    store().setDryRunning('task-1', false);
    expect(store().statuses.get('task-1')?.status).toBe('idle');
    expect(store().dryRunningTaskIds.has('task-1')).toBe(false);
  });

  it('restores watching instead of idle for a watched task', () => {
    store().setWatching('task-1', true);
    store().setDryRunning('task-1', true);
    store().setDryRunning('task-1', false);

    expect(store().statuses.get('task-1')?.status).toBe('watching');
  });

  it('does not override syncing or queued with dryRunning', () => {
    store().setStatus('task-1', 'syncing');
    store().setQueued('task-2', true);

    store().setDryRunning('task-1', true);
    store().setDryRunning('task-2', true);

    expect(store().statuses.get('task-1')?.status).toBe('syncing');
    expect(store().statuses.get('task-2')?.status).toBe('queued');
  });

  it('keeps dryRunning status while the task is still queued or syncing in the runtime', () => {
    store().setDryRunning('task-1', true);
    store().setSyncing('task-1', true);
    store().setDryRunning('task-1', false);

    expect(store().statuses.get('task-1')?.status).toBe('dryRunning');
  });

  it('applies a dry-run snapshot and demotes tasks that left it', () => {
    store().setWatching('task-2', true);
    store().setDryRunningTasks(['task-1', 'task-2']);
    expect(store().statuses.get('task-1')?.status).toBe('dryRunning');
    expect(store().statuses.get('task-2')?.status).toBe('dryRunning');

    store().setDryRunningTasks(['task-3']);

    expect(store().statuses.get('task-1')?.status).toBe('idle');
    expect(store().statuses.get('task-2')?.status).toBe('watching');
    expect(store().statuses.get('task-3')?.status).toBe('dryRunning');
    expect([...store().dryRunningTaskIds]).toEqual(['task-3']);
  });

  it('does not promote a queued task when it appears in a dry-run snapshot', () => {
    store().setQueued('task-1', true);
    store().setDryRunningTasks(['task-1']);

    expect(store().statuses.get('task-1')?.status).toBe('queued');
  });

  it('does not let queueing override a syncing task', () => {
    store().setStatus('task-1', 'syncing');
    store().setQueued('task-1', true);

    expect(store().statuses.get('task-1')?.status).toBe('syncing');
    expect(store().queuedTaskIds.has('task-1')).toBe(true);

    store().setQueued('task-1', false);
    expect(store().queuedTaskIds.has('task-1')).toBe(false);
  });

  it('replaces the watching snapshot', () => {
    store().setWatching('task-1', true);
    store().setWatchingTasks(['task-2']);
    expect([...store().watchingTaskIds]).toEqual(['task-2']);

    store().setWatching('task-2', false);
    expect(store().watchingTaskIds.size).toBe(0);
  });
});

describe('useSyncTaskStatusStore sync session aggregation', () => {
  beforeEach(resetStore);

  it('counts copied files and bytes and collects failures from file batches', () => {
    store().beginSyncSession('task-1', 'Task 1');
    store().appendSyncFileBatch('task-1', {
      entries: [
        entry({ path: 'a.txt', source_size: 10 }),
        entry({ path: 'b.txt', source_size: null }),
        entry({ path: 'c.txt', status: 'failed', error: 'Permission denied (os error 13)' }),
        entry({ path: 'd.txt', status: 'failed' }),
      ],
    });

    const session = store().getSyncSession('task-1');
    expect(session?.status).toBe('running');
    expect(session?.result.files_copied).toBe(2);
    expect(session?.result.bytes_copied).toBe(10);
    expect(session?.result.errors).toEqual([
      { path: 'c.txt', message: 'Permission denied (os error 13)', kind: 'CopyFailed' },
    ]);
  });

  it('replaces an entry reported twice so a retry does not double count', () => {
    store().beginSyncSession('task-1', 'Task 1');
    store().appendSyncFileBatch('task-1', {
      entries: [entry({ path: 'a.txt', status: 'failed', error: 'No space left on device' })],
    });
    store().appendSyncFileBatch('task-1', {
      entries: [entry({ path: 'a.txt', status: 'copied', source_size: 42 })],
    });

    const result = store().getSyncSession('task-1')?.result;
    expect(result?.entries).toHaveLength(1);
    expect(result?.files_copied).toBe(1);
    expect(result?.bytes_copied).toBe(42);
    expect(result?.errors).toEqual([]);
  });

  it('keeps same-named files from different camera slots apart', () => {
    store().beginSyncSession('task-1', 'Task 1');
    store().appendSyncFileBatch('task-1', {
      entries: [
        entry({ path: 'DCIM/100MSDCF/DSC0001.ARW', source_size: 100 }),
        entry({
          path: 'DCIM/100MSDCF/DSC0001.ARW',
          source_size: 200,
          source_root: '/Volumes/SLOT2/',
        }),
      ],
    });

    const result = store().getSyncSession('task-1')?.result;
    expect(result?.entries).toHaveLength(2);
    expect(result?.files_copied).toBe(2);
    expect(result?.bytes_copied).toBe(300);
  });

  it('ignores an empty batch without dropping existing entries', () => {
    store().beginSyncSession('task-1', 'Task 1');
    store().appendSyncFileBatch('task-1', { entries: [entry({})] });
    store().appendSyncFileBatch('task-1', { entries: [] });

    expect(store().getSyncSession('task-1')?.result.entries).toHaveLength(1);
  });

  it('creates a session on demand when progress arrives before the begin event', () => {
    store().setSyncProgress('task-9', { phase: 'copying', current: 1, total: 4 });

    const session = store().getSyncSession('task-9');
    expect(session?.taskName).toBe('task-9');
    expect(session?.status).toBe('running');
    expect(session?.progress).toEqual({ phase: 'copying', current: 1, total: 4 });
  });

  it('clears progress and records the reason when the session finishes', () => {
    store().beginSyncSession('task-1', 'Task 1');
    store().setSyncProgress('task-1', { phase: 'copying', current: 1, total: 2 });
    store().completeSyncSession('task-1', {
      taskId: 'task-1',
      origin: 'manual',
      status: 'failed',
      files_copied: 1,
      bytes_copied: 5,
      errors: [{ path: 'b.txt', message: 'Source volume disconnected', kind: 'Other' }],
      conflictCount: 2,
      hasPendingConflicts: true,
      targetPreflight: { kind: 'createdDirectory', path: '/tmp/target' },
      reason: 'Source volume disconnected',
    });

    const session = store().getSyncSession('task-1');
    expect(session?.status).toBe('failed');
    expect(session?.progress).toBeUndefined();
    expect(session?.error).toBe('Source volume disconnected');
    expect(session?.result.conflictCount).toBe(2);
    expect(session?.result.hasPendingConflicts).toBe(true);
    expect(session?.result.targetPreflight).toEqual({
      kind: 'createdDirectory',
      path: '/tmp/target',
    });
  });

  it('keeps the earlier target preflight when the terminal summary has none', () => {
    store().beginSyncSession('task-1', 'Task 1');
    useSyncTaskStatusStore.setState((state) => {
      const sessions = new Map(state.syncSessions);
      const current = sessions.get('task-1');
      if (current) {
        sessions.set('task-1', {
          ...current,
          result: {
            ...current.result,
            targetPreflight: { kind: 'willCreateDirectory', path: '/tmp/target' },
          },
        });
      }
      return { syncSessions: sessions };
    });

    store().completeSyncSession('task-1', {
      taskId: 'task-1',
      origin: 'watch',
      status: 'completed',
      files_copied: 0,
      bytes_copied: 0,
      errors: [],
      conflictCount: 0,
      hasPendingConflicts: false,
      targetPreflight: null,
    });

    expect(store().getSyncSession('task-1')?.result.targetPreflight).toEqual({
      kind: 'willCreateDirectory',
      path: '/tmp/target',
    });
  });

  it('classifies a cancellation message as cancelled and others as failed', () => {
    store().failSyncSession('task-1', 'Sync cancelled by user');
    store().failSyncSession('task-2', 'No space left on device (os error 28)');

    expect(store().getSyncSession('task-1')?.status).toBe('cancelled');
    expect(store().getSyncSession('task-2')?.status).toBe('failed');
    expect(store().getSyncSession('task-2')?.error).toBe(
      'No space left on device (os error 28)',
    );
  });

  // Known gap: cancellation is detected by a substring match on the error text,
  // so a real failure whose path contains "cancel" is shown as cancelled.
  it.fails('does not report a failure as cancelled just because a path contains "cancel"', () => {
    store().failSyncSession(
      'task-1',
      'Failed to copy /Volumes/Archive/Cancelled Orders/a.pdf: Permission denied (os error 13)',
    );

    expect(store().getSyncSession('task-1')?.status).toBe('failed');
  });

  it('removes a sync session explicitly', () => {
    store().beginSyncSession('task-1', 'Task 1');
    store().clearSyncSession('task-1');

    expect(store().getSyncSession('task-1')).toBeUndefined();
  });
});

describe('useSyncTaskStatusStore dry-run session results', () => {
  beforeEach(resetStore);

  it('accumulates diffs and merges partial summaries across batches', () => {
    store().beginDryRunSession('task-1', 'Task 1');
    store().appendDryRunDiffBatch('task-1', {
      diffs: [
        {
          path: 'a.txt',
          kind: 'New',
          source_size: 1,
          target_size: null,
          checksum_source: null,
          checksum_target: null,
        },
      ],
      summary: { total_files: 10, files_to_copy: 1 },
      targetPreflight: { kind: 'willCreateDirectory', path: '/tmp/target' },
    });
    store().appendDryRunDiffBatch('task-1', {
      diffs: [
        {
          path: 'b.txt',
          kind: 'Modified',
          source_size: 2,
          target_size: 1,
          checksum_source: null,
          checksum_target: null,
        },
      ],
      summary: { files_to_copy: 2, files_modified: 1, bytes_to_copy: 3 },
    });

    const result = store().getDryRunSession('task-1')?.result;
    expect(result?.diffs.map((diff) => diff.path)).toEqual(['a.txt', 'b.txt']);
    expect(result).toMatchObject({
      total_files: 10,
      files_to_copy: 2,
      files_modified: 1,
      bytes_to_copy: 3,
      targetPreflight: { kind: 'willCreateDirectory', path: '/tmp/target' },
    });
  });

  it('classifies dry-run cancellation separately from failure and keeps partial diffs', () => {
    store().beginDryRunSession('task-1', 'Task 1');
    store().appendDryRunDiffBatch('task-1', {
      diffs: [
        {
          path: 'a.txt',
          kind: 'New',
          source_size: 1,
          target_size: null,
          checksum_source: null,
          checksum_target: null,
        },
      ],
    });
    store().failDryRunSession('task-1', 'Dry run CANCELLED');
    store().failDryRunSession('task-2', 'Permission denied (os error 13)');

    expect(store().getDryRunSession('task-1')?.status).toBe('cancelled');
    expect(store().getDryRunSession('task-1')?.result.diffs).toHaveLength(1);
    expect(store().getDryRunSession('task-2')?.status).toBe('failed');
    expect(store().getDryRunSession('task-2')?.error).toBe('Permission denied (os error 13)');
  });

  it('clears an earlier error when a dry run completes', () => {
    store().failDryRunSession('task-1', 'boom');
    store().completeDryRunSession('task-1', {
      diffs: [],
      total_files: 3,
      files_to_copy: 0,
      files_modified: 0,
      bytes_to_copy: 0,
      targetPreflight: null,
    });

    const session = store().getDryRunSession('task-1');
    expect(session?.status).toBe('completed');
    expect(session?.error).toBeUndefined();
    expect(session?.result.total_files).toBe(3);
  });
});

describe('useSyncTaskStatus hooks', () => {
  beforeEach(resetStore);

  it('defaults to idle and exposes per-task setters', () => {
    const { result } = renderHook(() => useSyncTaskStatus('task-1'));
    expect(result.current.status).toBe('idle');
    expect(result.current.progress).toBeUndefined();

    act(() => {
      result.current.setStatus('syncing');
      result.current.setProgress({ current: 1, total: 4, processedBytes: 5, totalBytes: 20 });
      result.current.setLastLog({ message: 'copying', timestamp: '10:00', level: 'info' });
    });

    expect(result.current.status).toBe('syncing');
    expect(result.current.progress).toEqual({
      current: 1,
      total: 4,
      processedBytes: 5,
      totalBytes: 20,
    });
    expect(result.current.lastLog?.message).toBe('copying');
    expect(store().getStatus('task-1')?.taskId).toBe('task-1');

    act(() => {
      result.current.clearStatus();
    });

    expect(result.current.status).toBe('idle');
    expect(store().getStatus('task-1')).toBeUndefined();
  });

  it('subscribes to a single task session', () => {
    const dryRun = renderHook(() => useDryRunSession('task-1'));
    const sync = renderHook(() => useSyncSession('task-1'));
    expect(dryRun.result.current).toBeUndefined();
    expect(sync.result.current).toBeUndefined();

    act(() => {
      store().beginDryRunSession('task-1', 'Task 1');
      store().beginSyncSession('task-1', 'Task 1');
      store().beginSyncSession('task-2', 'Task 2');
    });

    expect(dryRun.result.current?.taskName).toBe('Task 1');
    expect(sync.result.current?.taskName).toBe('Task 1');
  });
});

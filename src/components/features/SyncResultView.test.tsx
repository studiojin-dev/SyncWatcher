import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ReactNode } from 'react';
import SyncResultView from './SyncResultView';

const sessionState = vi.hoisted(() => ({
  current: undefined as
    | {
        taskId: string;
        taskName: string;
        status: 'running' | 'completed' | 'cancelled' | 'failed';
        result: {
          entries: Array<{
            path: string;
            kind: 'New' | 'Modified';
            status: 'copied' | 'failed';
            source_size: number | null;
            target_size: number | null;
            error?: string;
          }>;
          files_copied: number;
          bytes_copied: number;
          errors: Array<{ path: string; message: string; kind: string }>;
          conflictCount: number;
          hasPendingConflicts: boolean;
          targetPreflight: null;
        };
        progress?: {
          phase?: string;
          message?: string;
          current?: number;
          total?: number;
          processedBytes?: number;
          totalBytes?: number;
        };
        error?: string;
      }
    | undefined,
}));

vi.mock('../../hooks/useSettings', () => ({
  useSettings: () => ({ settings: { dataUnitSystem: 'binary' } }),
}));

vi.mock('../../hooks/useSyncTaskStatus', () => ({
  useSyncSession: () => sessionState.current,
}));

vi.mock('react-virtuoso', () => ({
  Virtuoso: ({ data, itemContent }: { data: unknown[]; itemContent: (index: number, item: unknown) => ReactNode }) => (
    <div>
      {data.map((item, index) => (
        <div key={index}>{itemContent(index, item)}</div>
      ))}
    </div>
  ),
}));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key,
  }),
}));

describe('SyncResultView', () => {
  beforeEach(() => {
    sessionState.current = undefined;
  });

  it('renders running progress and copied entries', () => {
    sessionState.current = {
      taskId: 'task-1',
      taskName: 'Task 1',
      status: 'running',
      result: {
        entries: [
          {
            path: 'dir/a.txt',
            kind: 'New',
            status: 'copied',
            source_size: 1024,
            target_size: 0,
          },
          {
            path: 'dir/sub/b.txt',
            kind: 'Modified',
            status: 'failed',
            source_size: 2048,
            target_size: 1024,
            error: 'copy failed',
          },
        ],
        files_copied: 1,
        bytes_copied: 1024,
        errors: [{ path: 'dir/sub/b.txt', message: 'copy failed', kind: 'CopyFailed' }],
        conflictCount: 0,
        hasPendingConflicts: false,
        targetPreflight: null,
      },
      progress: {
        phase: 'copying',
        message: 'dir/sub/b.txt',
        current: 1,
        total: 2,
        processedBytes: 1024,
        totalBytes: 4096,
      },
    };

    render(
      <SyncResultView taskId="task-1" taskName="Task 1" onBack={vi.fn()} />,
    );

    expect(screen.getByText('syncTasks.startSync · Task 1')).toBeInTheDocument();
    expect(screen.getByText('sync.statusRunning')).toBeInTheDocument();
    expect(screen.getAllByText('sync.phaseCopying').length).toBeGreaterThan(0);
    expect(screen.getAllByText(/25%/).length).toBeGreaterThan(0);
    expect(screen.getByTestId('result-tree-row-dir')).toHaveTextContent('3 KiB');
    expect(screen.getByTestId('result-tree-row-dir/sub/b.txt')).toHaveTextContent(
      'sync.fileFailed',
    );
  });

  it('renders scan and validation phases before copying starts', () => {
    sessionState.current = {
      taskId: 'task-1',
      taskName: 'Task 1',
      status: 'running',
      result: {
        entries: [],
        files_copied: 0,
        bytes_copied: 0,
        errors: [],
        conflictCount: 0,
        hasPendingConflicts: false,
        targetPreflight: null,
      },
      progress: {
        phase: 'validatingDryRun',
        message: 'Validating cached Dry Run...',
        current: 0,
        total: 2,
      },
    };

    const { rerender } = render(
      <SyncResultView taskId="task-1" taskName="Task 1" onBack={vi.fn()} />,
    );

    expect(screen.getAllByText('sync.phaseValidatingDryRun').length).toBeGreaterThan(0);
    expect(screen.getByText('Validating cached Dry Run...')).toBeInTheDocument();

    sessionState.current = {
      ...sessionState.current,
      progress: {
        phase: 'scanningSource',
        message: 'DCIM/100MEDIA',
        current: 3,
        total: 10,
      },
    };

    rerender(<SyncResultView taskId="task-1" taskName="Task 1" onBack={vi.fn()} />);
    expect(screen.getAllByText('sync.phaseScanningSource').length).toBeGreaterThan(0);
    expect(screen.getByText('DCIM/100MEDIA')).toBeInTheDocument();
  });

  it('shows rerun action for terminal sessions', () => {
    const onRequestRerun = vi.fn();
    sessionState.current = {
      taskId: 'task-1',
      taskName: 'Task 1',
      status: 'completed',
      result: {
        entries: [],
        files_copied: 0,
        bytes_copied: 0,
        errors: [],
        conflictCount: 0,
        hasPendingConflicts: false,
        targetPreflight: null,
      },
    };

    render(
      <SyncResultView
        taskId="task-1"
        taskName="Task 1"
        onBack={vi.fn()}
        onRequestRerun={onRequestRerun}
      />,
    );

    fireEvent.click(screen.getByText('common.retry'));
    expect(onRequestRerun).toHaveBeenCalledTimes(1);
  });
  it('exposes running progress to assistive technology', () => {
    sessionState.current = {
      taskId: 'task-1',
      taskName: 'Task 1',
      status: 'running',
      result: {
        entries: [],
        files_copied: 0,
        bytes_copied: 0,
        errors: [],
        conflictCount: 0,
        hasPendingConflicts: false,
        targetPreflight: null,
      },
      progress: { phase: 'copying', current: 1, total: 4 },
    };

    render(<SyncResultView taskId="task-1" taskName="Task 1" onBack={vi.fn()} />);

    const bar = screen.getByRole('progressbar', { name: 'sync.progressLabel' });
    expect(bar).toHaveAttribute('aria-valuenow', '25');
    expect(bar).toHaveAttribute('aria-valuetext', 'sync.phaseCopying 25%');
    expect(screen.getByRole('status')).toHaveTextContent('sync.statusRunning');
  });

  it('leaves the progress value indeterminate while totals are unknown', () => {
    sessionState.current = {
      taskId: 'task-1',
      taskName: 'Task 1',
      status: 'running',
      result: {
        entries: [],
        files_copied: 0,
        bytes_copied: 0,
        errors: [],
        conflictCount: 0,
        hasPendingConflicts: false,
        targetPreflight: null,
      },
      progress: { phase: 'scanningSource' },
    };

    render(<SyncResultView taskId="task-1" taskName="Task 1" onBack={vi.fn()} />);

    const bar = screen.getByRole('progressbar');
    expect(bar).not.toHaveAttribute('aria-valuenow');
    expect(bar).toHaveAttribute('aria-valuetext', 'sync.phaseScanningSource');
  });

  it('announces a terminal failure reason as an alert', () => {
    sessionState.current = {
      taskId: 'task-1',
      taskName: 'Task 1',
      status: 'failed',
      result: {
        entries: [],
        files_copied: 0,
        bytes_copied: 0,
        errors: [],
        conflictCount: 0,
        hasPendingConflicts: false,
        targetPreflight: null,
      },
      error: 'No space left on device (os error 28)',
    };

    render(<SyncResultView taskId="task-1" taskName="Task 1" onBack={vi.fn()} />);

    expect(screen.getByRole('alert')).toHaveTextContent('No space left on device (os error 28)');
    expect(screen.queryByRole('progressbar')).not.toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveTextContent('sync.statusFailed');
  });
});

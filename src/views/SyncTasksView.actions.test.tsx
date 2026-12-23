import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MantineProvider } from '@mantine/core';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type { SyncTask } from '../hooks/useSyncTasks';
import type {
  DryRunSessionState,
  SyncSessionFinishedEvent,
  SyncSessionState,
} from '../types/syncEngine';
import type { TaskStatus } from '../hooks/useSyncTaskStatus';
import SyncTasksView from './SyncTasksView';

const {
  MockChannel,
  addTaskMock,
  deleteTaskMock,
  showToastMock,
  statusState,
  syncTasksState,
  updateTaskMock,
  useSyncTaskStatusStoreMock,
} = vi.hoisted(() => {
  class MockChannel<T = unknown> {
    id = Math.floor(Math.random() * 1000);
    onmessage: (response: T) => void;

    constructor(onmessage?: (response: T) => void) {
      this.onmessage = onmessage ?? (() => undefined);
    }
  }

  const addTaskMock = vi.fn();
  const deleteTaskMock = vi.fn();
  const updateTaskMock = vi.fn();
  const showToastMock = vi.fn();
  const syncTasksState = {
    tasks: [] as SyncTask[],
  };
  const statusState = {
    statuses: new Map<string, TaskStatus>(),
    watchingTaskIds: new Set<string>(),
    queuedTaskIds: new Set<string>(),
    syncingTaskIds: new Set<string>(),
    dryRunningTaskIds: new Set<string>(),
    dryRunSessions: new Map<string, DryRunSessionState>(),
    syncSessions: new Map<string, SyncSessionState>(),
    setLastLog: vi.fn(),
    setDryRunning: vi.fn(),
    setDryRunningTasks: vi.fn(),
    beginDryRunSession: vi.fn(),
    setDryRunProgress: vi.fn(),
    appendDryRunDiffBatch: vi.fn(),
    completeDryRunSession: vi.fn(),
    failDryRunSession: vi.fn(),
    getDryRunSession: vi.fn(),
    clearDryRunSession: vi.fn(),
    beginSyncSession: vi.fn(),
    setSyncProgress: vi.fn(),
    appendSyncFileBatch: vi.fn(),
    completeSyncSession: vi.fn(),
    failSyncSession: vi.fn(),
    getSyncSession: vi.fn(),
    clearSyncSession: vi.fn(),
  };
  const useSyncTaskStatusStoreMock = Object.assign(() => statusState, {
    getState: () => statusState,
  });

  return {
    MockChannel,
    addTaskMock,
    deleteTaskMock,
    showToastMock,
    statusState,
    syncTasksState,
    updateTaskMock,
    useSyncTaskStatusStoreMock,
  };
});

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key,
  }),
}));

vi.mock('@tauri-apps/api/core', () => ({
  Channel: MockChannel,
  invoke: vi.fn(),
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(),
}));

vi.mock('../context/SyncTasksContext', () => ({
  useSyncTasksContext: () => ({
    tasks: syncTasksState.tasks,
    addTask: addTaskMock,
    updateTask: updateTaskMock,
    deleteTask: deleteTaskMock,
    error: null,
    reload: vi.fn(),
  }),
}));

vi.mock('../context/ExclusionSetsContext', () => ({
  useExclusionSetsContext: () => ({
    sets: [],
    getPatternsForSets: vi.fn(() => []),
  }),
}));

vi.mock('../context/SaveRuleTemplatesContext', () => ({
  useSaveRuleTemplatesContext: () => ({
    templates: [],
    loaded: true,
    error: null,
    addTemplate: vi.fn(),
    updateTemplate: vi.fn(),
    deleteTemplate: vi.fn(),
    resetTemplates: vi.fn(),
    previewTemplate: vi.fn(async () => []),
    getTemplateById: () => null,
    reload: vi.fn(),
  }),
}));


vi.mock('../hooks/useSettings', () => ({
  useSettings: () => ({
    settings: {
      dataUnitSystem: 'binary',
    },
  }),
}));

vi.mock('../hooks/useSyncTaskStatus', () => ({
  useSyncTaskStatusStore: useSyncTaskStatusStoreMock,
  useDryRunSession: (taskId: string) => statusState.dryRunSessions.get(taskId),
  useSyncSession: (taskId: string) => statusState.syncSessions.get(taskId),
}));

vi.mock('../components/ui/Toast', () => ({
  useToast: () => ({
    showToast: showToastMock,
  }),
}));

const invokeMock = invoke as unknown as ReturnType<typeof vi.fn>;
const listenMock = listen as unknown as ReturnType<typeof vi.fn>;

function getInvokeArgs(command: string) {
  const call = invokeMock.mock.calls.find(([name]) => name === command);
  expect(call).toBeDefined();
  return call?.[1] as Record<string, unknown>;
}

function createDefaultTask(): SyncTask {
  return {
    id: 'task-1',
    name: 'Task 1',
    source: '[DISK_UUID:disk-1]/DCIM',
    target: '/tmp/target',
    checksumMode: false,
    verifyAfterCopy: true,
    watchMode: true,
    autoUnmount: true,
    sourceType: 'uuid',
  };
}

function renderWithMantine(ui: React.ReactElement) {
  return render(<MantineProvider>{ui}</MantineProvider>);
}

function installDefaultInvokeMock() {
  invokeMock.mockImplementation(async (command: string) => {
    if (command === 'list_conflict_review_sessions') {
      return [];
    }
    if (command === 'get_distribution_info') {
      return {
        channel: 'github',
        purchaseProvider: 'lemon_squeezy',
        canSelfUpdate: true,
        appStoreAppId: null,
        appStoreCountry: 'us',
        appStoreUrl: null,
        legacyImportAvailable: false,
      };
    }
    if (command === 'get_removable_volumes') {
      return [];
    }
    if (command === 'runtime_validate_tasks') {
      return {
        ok: true,
        issue: null,
      };
    }
    if (command === 'runtime_validate_orphan_scan') {
      return {
        ok: true,
        issue: null,
      };
    }
    if (command === 'start_sync') {
      return {
        syncResult: {
          files_copied: 0,
          bytes_copied: 0,
          errors: [],
        },
        conflictSessionId: null,
        conflictCount: 0,
        hasPendingConflicts: false,
        targetPreflight: null,
      };
    }
    if (command === 'sync_dry_run') {
      return {
        diffs: [],
        total_files: 0,
        files_to_copy: 0,
        files_modified: 0,
        bytes_to_copy: 0,
        targetPreflight: null,
      };
    }
    return undefined;
  });
}

describe('SyncTasksView sync and watch confirmations', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    syncTasksState.tasks = [createDefaultTask()];
    statusState.statuses = new Map();
    statusState.watchingTaskIds = new Set(['task-1']);
    statusState.queuedTaskIds = new Set();
    statusState.syncingTaskIds = new Set();
    statusState.dryRunningTaskIds = new Set();
    statusState.dryRunSessions = new Map();
    statusState.syncSessions = new Map();
    statusState.setLastLog.mockReset();
    statusState.clearDryRunSession.mockReset();
    statusState.clearSyncSession.mockReset();
    statusState.getSyncSession.mockImplementation((taskId: string) =>
      statusState.syncSessions.get(taskId),
    );
    statusState.beginSyncSession.mockImplementation((taskId: string, taskName: string) => {
      statusState.syncSessions.set(taskId, {
        taskId,
        taskName,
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
        updatedAtUnixMs: Date.now(),
      });
    });
    statusState.completeSyncSession.mockImplementation((
      taskId: string,
      result: SyncSessionFinishedEvent,
    ) => {
      const current = statusState.syncSessions.get(taskId);
      if (!current) return;
      statusState.syncSessions.set(taskId, {
        ...current,
        status: result.status,
        result: {
          ...current.result,
          files_copied: result.files_copied,
          bytes_copied: result.bytes_copied,
          errors: result.errors,
          conflictCount: result.conflictCount,
          hasPendingConflicts: result.hasPendingConflicts,
          targetPreflight: result.targetPreflight,
        },
        error: result.reason,
      });
    });
    statusState.failSyncSession.mockImplementation((taskId: string, error: string) => {
      const current = statusState.syncSessions.get(taskId);
      if (!current) return;
      statusState.syncSessions.set(taskId, {
        ...current,
        status: error.toLowerCase().includes('cancel') ? 'cancelled' : 'failed',
        error,
      });
    });
    listenMock.mockResolvedValue(() => {});
    installDefaultInvokeMock();
  });

  it('requests source review when sync fails because the UUID source is unresolved', async () => {
    const onRequestSourceRecommendationReview = vi.fn();
    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'list_conflict_review_sessions') {
        return [];
      }
      if (command === 'start_sync') {
        throw new Error('Volume with DISK_UUID old-disk not found (not mounted?)');
      }
      return undefined;
    });

    renderWithMantine(
      <SyncTasksView
        onRequestSourceRecommendationReview={onRequestSourceRecommendationReview}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTitle('syncTasks.startSync')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByTitle('syncTasks.startSync'));
    fireEvent.click(screen.getByRole('button', { name: 'common.confirm' }));

    await waitFor(() => {
      expect(onRequestSourceRecommendationReview).toHaveBeenCalledWith('task-1');
    });
  });

  it('opens the sync result view after in-app confirmation', async () => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'list_conflict_review_sessions') {
        return [];
      }
      if (command === 'start_sync') {
        return {
          syncResult: {
            files_copied: 1,
            bytes_copied: 1024,
            errors: [],
          },
          conflictSessionId: null,
          conflictCount: 0,
          hasPendingConflicts: false,
          targetPreflight: null,
        };
      }
      return undefined;
    });

    renderWithMantine(<SyncTasksView />);

    await waitFor(() => {
      expect(screen.getByTitle('syncTasks.startSync')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByTitle('syncTasks.startSync'));
    fireEvent.click(screen.getByRole('button', { name: 'common.confirm' }));

    await waitFor(() => {
      expect(screen.getByText('syncTasks.startSync · Task 1')).toBeInTheDocument();
    });

    expect(getInvokeArgs('start_sync')).toEqual(
      expect.objectContaining({
        taskId: 'task-1',
        fileBatchChannel: expect.any(MockChannel),
      }),
    );
    expect(statusState.beginSyncSession).toHaveBeenCalledWith('task-1', 'Task 1');
    expect(statusState.completeSyncSession).not.toHaveBeenCalled();
  });

  it('applies sync file batches through the invoke-scoped channel', async () => {
    renderWithMantine(<SyncTasksView />);

    await waitFor(() => {
      expect(screen.getByTitle('syncTasks.startSync')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByTitle('syncTasks.startSync'));
    fireEvent.click(screen.getByRole('button', { name: 'common.confirm' }));

    await waitFor(() => {
      expect(invokeMock.mock.calls.some((call) => call[0] === 'start_sync')).toBe(true);
    });

    const { fileBatchChannel } = getInvokeArgs('start_sync');
    (fileBatchChannel as InstanceType<typeof MockChannel>).onmessage([
      {
        path: 'copying.mov',
        kind: 'New',
        status: 'copied',
        source_size: 10,
        target_size: 0,
      },
    ]);

    expect(statusState.appendSyncFileBatch).toHaveBeenCalledWith(
      'task-1',
      expect.objectContaining({
        taskId: 'task-1',
        origin: 'manual',
        entries: expect.arrayContaining([
          expect.objectContaining({
            path: 'copying.mov',
            status: 'copied',
          }),
        ]),
      }),
    );
  });

  it('does not execute sync before in-app confirmation and when cancelled', async () => {
    renderWithMantine(<SyncTasksView />);

    await waitFor(() => {
      expect(screen.getByTitle('syncTasks.startSync')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByTitle('syncTasks.startSync'));

    expect(screen.getByText('syncTasks.confirmStartSync')).toBeInTheDocument();
    expect(invokeMock.mock.calls.some((call) => call[0] === 'start_sync')).toBe(
      false,
    );

    fireEvent.click(screen.getByRole('button', { name: 'common.cancel' }));

    expect(invokeMock.mock.calls.some((call) => call[0] === 'start_sync')).toBe(
      false,
    );
  });

  it('passes through verifyAfterCopy=false for manual sync', async () => {
    syncTasksState.tasks = [{ ...createDefaultTask(), verifyAfterCopy: false }];
    renderWithMantine(<SyncTasksView />);

    await waitFor(() => {
      expect(screen.getByTitle('syncTasks.startSync')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByTitle('syncTasks.startSync'));
    fireEvent.click(screen.getByRole('button', { name: 'common.confirm' }));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith(
        'start_sync',
        expect.objectContaining({
          taskId: 'task-1',
          verifyAfterCopy: false,
        }),
      );
    });
  });

  it('falls back to verifyAfterCopy=true for legacy tasks', async () => {
    syncTasksState.tasks = [{ ...createDefaultTask(), verifyAfterCopy: undefined }];
    renderWithMantine(<SyncTasksView />);

    await waitFor(() => {
      expect(screen.getByTitle('syncTasks.startSync')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByTitle('syncTasks.startSync'));
    fireEvent.click(screen.getByRole('button', { name: 'common.confirm' }));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith(
        'start_sync',
        expect.objectContaining({
          taskId: 'task-1',
          verifyAfterCopy: true,
        }),
      );
    });
  });

  it('does not toggle watch off when confirmation is rejected', async () => {
    renderWithMantine(<SyncTasksView />);

    await waitFor(() => {
      expect(screen.getByTitle('syncTasks.watchToggleOff')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByTitle('syncTasks.watchToggleOff'));

    expect(await screen.findByText('syncTasks.confirmWatchDisable')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'common.cancel' }));

    expect(updateTaskMock).not.toHaveBeenCalled();
  });

  it('skips manual auto-unmount when session suppression is enabled', async () => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'list_conflict_review_sessions') {
        return [];
      }
      if (command === 'start_sync') {
        return {
          syncResult: {
            files_copied: 0,
            bytes_copied: 0,
            errors: [],
          },
          conflictSessionId: null,
          conflictCount: 0,
          hasPendingConflicts: false,
          targetPreflight: null,
        };
      }
      if (command === 'is_auto_unmount_session_disabled') {
        return true;
      }
      return undefined;
    });

    renderWithMantine(<SyncTasksView />);

    await waitFor(() => {
      expect(screen.getByTitle('syncTasks.startSync')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByTitle('syncTasks.startSync'));
    fireEvent.click(screen.getByRole('button', { name: 'common.confirm' }));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith(
        'is_auto_unmount_session_disabled',
        {
          taskId: 'task-1',
        },
      );
    });

    expect(
      invokeMock.mock.calls.some((call) => call[0] === 'unmount_volume'),
    ).toBe(false);
    expect(statusState.setLastLog).toHaveBeenCalledWith(
      'task-1',
      expect.objectContaining({
        message: 'syncTasks.autoUnmountSuppressedStatus',
        level: 'warning',
      }),
    );
  });

  it('omits empty bookmarks when creating a task in the github channel', async () => {
    syncTasksState.tasks = [];

    renderWithMantine(<SyncTasksView />);

    fireEvent.click(screen.getByText('syncTasks.addTask'));
    fireEvent.click(screen.getAllByRole('radio')[0]);
    fireEvent.change(screen.getByPlaceholderText('MY_BACKUP_TASK'), {
      target: { value: 'New Task' },
    });
    fireEvent.change(screen.getByPlaceholderText('/path/to/source'), {
      target: { value: '/tmp/new-source' },
    });
    fireEvent.change(screen.getByPlaceholderText('/path/to/target'), {
      target: { value: '/tmp/new-target' },
    });
    fireEvent.click(screen.getByText('syncTasks.save'));

    await waitFor(() => {
      expect(addTaskMock).toHaveBeenCalledWith(
        expect.objectContaining({
          name: 'New Task',
          source: '/tmp/new-source',
          target: '/tmp/new-target',
        }),
      );
    });

    const createdTask = addTaskMock.mock.calls[0]?.[0] as Record<string, unknown>;
    expect(createdTask).not.toHaveProperty('sourceBookmark');
    expect(createdTask).not.toHaveProperty('targetBookmark');
  });

  it('resolves App Store distribution authoritatively before capturing task bookmarks', async () => {
    syncTasksState.tasks = [];

    invokeMock.mockImplementation(async (command: string, payload?: Record<string, unknown>) => {
      if (command === 'list_conflict_review_sessions') {
        return [];
      }
      if (command === 'get_distribution_info') {
        return {
          channel: 'app_store',
          purchaseProvider: 'app_store',
          canSelfUpdate: false,
          appStoreAppId: '123456789',
          appStoreCountry: 'us',
          appStoreUrl: 'https://apps.apple.com/us/app/id123456789',
          legacyImportAvailable: false,
        };
      }
      if (command === 'get_removable_volumes') {
        return [];
      }
      if (command === 'capture_path_access') {
        const path = payload?.path as string;
        return {
          path,
          bookmark: `bookmark:${path}`,
        };
      }
      if (command === 'runtime_validate_tasks') {
        return {
          ok: true,
          issue: null,
        };
      }
      return undefined;
    });

    renderWithMantine(<SyncTasksView />);

    fireEvent.click(screen.getByText('syncTasks.addTask'));
    fireEvent.click(screen.getAllByRole('radio')[0]);
    fireEvent.change(screen.getByPlaceholderText('MY_BACKUP_TASK'), {
      target: { value: 'Sandbox Task' },
    });
    fireEvent.change(screen.getByPlaceholderText('/path/to/source'), {
      target: { value: '/Volumes/source' },
    });
    fireEvent.change(screen.getByPlaceholderText('/path/to/target'), {
      target: { value: '/Volumes/target' },
    });
    fireEvent.click(screen.getByText('syncTasks.save'));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith('capture_path_access', {
        path: '/Volumes/source',
      });
    });
    await waitFor(() => {
      expect(addTaskMock).toHaveBeenCalledWith(
        expect.objectContaining({
          sourceBookmark: 'bookmark:/Volumes/source',
          targetBookmark: 'bookmark:/Volumes/target',
        }),
      );
    });
  });
  it('asks the user to re-select the folder when App Store folder access cannot be captured', async () => {
    syncTasksState.tasks = [];

    invokeMock.mockImplementation(async (command: string, payload?: Record<string, unknown>) => {
      if (command === 'list_conflict_review_sessions') {
        return [];
      }
      if (command === 'get_distribution_info') {
        return {
          channel: 'app_store',
          purchaseProvider: 'app_store',
          canSelfUpdate: false,
          appStoreAppId: '123456789',
          appStoreCountry: 'us',
          appStoreUrl: 'https://apps.apple.com/us/app/id123456789',
          legacyImportAvailable: false,
        };
      }
      if (command === 'get_removable_volumes') {
        return [];
      }
      if (command === 'capture_path_access') {
        // The sandbox returned no security-scoped bookmark for this path.
        return { path: payload?.path as string, bookmark: '' };
      }
      if (command === 'runtime_validate_tasks') {
        return { ok: true, issue: null };
      }
      return undefined;
    });

    renderWithMantine(<SyncTasksView />);

    fireEvent.click(screen.getByText('syncTasks.addTask'));
    fireEvent.click(screen.getAllByRole('radio')[0]);
    fireEvent.change(screen.getByPlaceholderText('MY_BACKUP_TASK'), {
      target: { value: 'Sandbox Task' },
    });
    fireEvent.change(screen.getByPlaceholderText('/path/to/source'), {
      target: { value: '/Volumes/source' },
    });
    fireEvent.change(screen.getByPlaceholderText('/path/to/target'), {
      target: { value: '/Volumes/target' },
    });
    fireEvent.click(screen.getByText('syncTasks.save'));

    await waitFor(() => {
      expect(showToastMock).toHaveBeenCalledWith(
        expect.stringContaining('syncTasks.errors.folderAccessRequired'),
        'warning',
      );
    });
    // Regression: this used to show the unrelated "Select Volume" label.
    expect(showToastMock).not.toHaveBeenCalledWith(
      expect.stringContaining('syncTasks.selectVolume'),
      'warning',
    );
    expect(addTaskMock).not.toHaveBeenCalled();
  });
});

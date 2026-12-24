import { act, renderHook, waitFor } from '@testing-library/react';
import { invoke } from '@tauri-apps/api/core';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ExclusionSet, useExclusionSets } from './useExclusionSets';

const mockInvoke = vi.mocked(invoke);

const CUSTOM: ExclusionSet = { id: 'custom', name: 'Custom', patterns: ['*.tmp'] };
const OTHER: ExclusionSet = { id: 'other', name: 'Other', patterns: ['dist'] };

type Handler = (args?: Record<string, unknown>) => unknown;

function mockBackend(handlers: Record<string, Handler>) {
  mockInvoke.mockImplementation(async (command: string, args?: unknown) => {
    const handler = handlers[command];
    if (!handler) {
      return undefined;
    }
    return handler(args as Record<string, unknown> | undefined);
  });
}

async function renderLoaded() {
  const hook = renderHook(() => useExclusionSets());
  await waitFor(() => expect(hook.result.current.loaded).toBe(true));
  return hook;
}

describe('useExclusionSets mutations', () => {
  let consoleError: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    mockInvoke.mockReset();
    consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
    return () => consoleError.mockRestore();
  });

  it('rolls back an optimistic create when the backend rejects it', async () => {
    mockBackend({
      list_exclusion_sets: () => ({ exclusionSets: [CUSTOM] }),
      create_exclusion_set: () => {
        throw new Error('Permission denied');
      },
    });
    const { result } = await renderLoaded();

    act(() => {
      result.current.addSet('Temp', ['*.log']);
    });

    await waitFor(() => expect(consoleError).toHaveBeenCalled());
    await waitFor(() => expect(result.current.sets).toEqual([CUSTOM]));
  });

  it('adopts the persisted set returned by the backend after a create', async () => {
    mockBackend({
      list_exclusion_sets: () => ({ exclusionSets: [CUSTOM] }),
      create_exclusion_set: (args) => {
        const set = args?.set as ExclusionSet;
        return { set: { ...set, patterns: ['*.log', '.DS_Store'] } };
      },
    });
    const { result } = await renderLoaded();

    act(() => {
      result.current.addSet('Temp', ['*.log']);
    });

    await waitFor(() =>
      expect(result.current.sets.find((set) => set.name === 'Temp')?.patterns).toEqual([
        '*.log',
        '.DS_Store',
      ]),
    );
    expect(result.current.sets).toHaveLength(2);
  });

  it('updates a set optimistically and sends only the changed fields', async () => {
    mockBackend({
      list_exclusion_sets: () => ({ exclusionSets: [CUSTOM, OTHER] }),
    });
    const { result } = await renderLoaded();

    act(() => {
      result.current.updateSet('custom', { patterns: ['*.bak'] });
    });

    expect(result.current.sets).toEqual([{ ...CUSTOM, patterns: ['*.bak'] }, OTHER]);
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith('update_exclusion_set', {
        id: 'custom',
        updates: { patterns: ['*.bak'] },
      }),
    );
  });

  it('restores the previous sets when an update fails', async () => {
    mockBackend({
      list_exclusion_sets: () => ({ exclusionSets: [CUSTOM, OTHER] }),
      update_exclusion_set: () => {
        throw new Error('disk full');
      },
    });
    const { result } = await renderLoaded();

    act(() => {
      result.current.updateSet('custom', { name: 'Renamed' });
    });

    await waitFor(() => expect(consoleError).toHaveBeenCalled());
    await waitFor(() => expect(result.current.sets).toEqual([CUSTOM, OTHER]));
  });

  it('deletes a set optimistically', async () => {
    mockBackend({
      list_exclusion_sets: () => ({ exclusionSets: [CUSTOM, OTHER] }),
    });
    const { result } = await renderLoaded();

    act(() => {
      result.current.deleteSet('custom');
    });

    expect(result.current.sets).toEqual([OTHER]);
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith('delete_exclusion_set', { id: 'custom' }),
    );
  });

  it('restores a deleted set when the backend delete fails', async () => {
    mockBackend({
      list_exclusion_sets: () => ({ exclusionSets: [CUSTOM, OTHER] }),
      delete_exclusion_set: () => {
        throw new Error('locked');
      },
    });
    const { result } = await renderLoaded();

    act(() => {
      result.current.deleteSet('custom');
    });

    await waitFor(() => expect(consoleError).toHaveBeenCalled());
    await waitFor(() => expect(result.current.sets).toEqual([CUSTOM, OTHER]));
  });

  it('reloads from the backend when a reset fails', async () => {
    let listCalls = 0;
    mockBackend({
      list_exclusion_sets: () => {
        listCalls += 1;
        return { exclusionSets: [CUSTOM] };
      },
      reset_exclusion_sets: () => {
        throw new Error('nope');
      },
    });
    const { result } = await renderLoaded();
    const callsBeforeReset = listCalls;

    act(() => {
      result.current.resetSets();
    });

    await waitFor(() => expect(listCalls).toBeGreaterThan(callsBeforeReset));
    await waitFor(() => expect(result.current.sets).toEqual([CUSTOM]));
  });

  it('keeps defaults and exposes the parse error when the stored file is corrupt', async () => {
    mockBackend({
      list_exclusion_sets: () => ({
        error: { type: 'PARSE_ERROR', message: 'bad yaml', line: 3, column: 1 },
      }),
    });
    const { result } = await renderLoaded();

    expect(result.current.error).toMatchObject({ type: 'PARSE_ERROR', line: 3 });
    expect(result.current.sets.map((set) => set.id)).toEqual(['system-defaults', 'git', 'program']);
  });

  it('falls back to defaults without an error for a non-parse load failure', async () => {
    mockBackend({
      list_exclusion_sets: () => {
        throw new Error('backend unavailable');
      },
    });
    const { result } = await renderLoaded();

    expect(result.current.error).toBeNull();
    expect(result.current.sets.map((set) => set.id)).toEqual(['system-defaults', 'git', 'program']);
  });

  it('collects patterns for the selected sets only', async () => {
    mockBackend({
      list_exclusion_sets: () => ({ exclusionSets: [CUSTOM, OTHER] }),
    });
    const { result } = await renderLoaded();

    expect(result.current.getPatternsForSets(['other', 'missing'])).toEqual(['dist']);
    expect(result.current.getPatternsForSets([])).toEqual([]);
  });
});

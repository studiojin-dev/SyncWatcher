import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  getErrorMessage,
  getValidationRuleDescription,
  getValidationSummary,
  isDryRunArtifactReuseError,
  waitForWatchState,
  type TranslateFn,
} from './helpers';
import { useSyncTaskStatusStore } from '../../hooks/useSyncTaskStatus';
import type { RuntimeTaskValidationIssue } from '../../types/runtime';

const keyOnly: TranslateFn = (key) => key;

function issue(code: string): RuntimeTaskValidationIssue {
  return { code } as RuntimeTaskValidationIssue;
}

describe('sync task validation messages', () => {
  it.each([
    ['sourceTargetOverlap', 'syncTasks.errors.sourceEqualsTarget'],
    ['sourceSourceOverlap', 'syncTasks.errors.sourceSourceOverlap'],
    ['duplicateTarget', 'syncTasks.errors.duplicateTarget'],
    ['targetSubdirConflict', 'syncTasks.errors.targetSubdirConflict'],
    ['watchCycle', 'syncTasks.errors.watchCycle'],
    ['invalidInput', 'syncTasks.errors.invalidInput'],
    ['somethingNew', 'syncTasks.errors.invalidInput'],
  ])('maps %s to its summary key', (code, key) => {
    expect(getValidationSummary(issue(code), keyOnly)).toBe(key);
  });

  it.each([
    ['sourceTargetOverlap'],
    ['sourceSourceOverlap'],
    ['duplicateTarget'],
    ['targetSubdirConflict'],
    ['watchCycle'],
    ['invalidInput'],
  ])('maps %s to its rule description key', (code) => {
    expect(getValidationRuleDescription(issue(code), keyOnly)).toBe(
      `syncTasks.validationModal.ruleDescriptions.${code}`,
    );
  });

  it('falls back to the invalid input description for an unknown code', () => {
    expect(getValidationRuleDescription(issue('somethingNew'), keyOnly)).toBe(
      'syncTasks.validationModal.ruleDescriptions.invalidInput',
    );
  });

  it('provides an English default for every summary', () => {
    const defaults: TranslateFn = (_key, options) => String(options?.defaultValue ?? '');
    for (const code of [
      'sourceTargetOverlap',
      'sourceSourceOverlap',
      'duplicateTarget',
      'targetSubdirConflict',
      'watchCycle',
      'invalidInput',
    ]) {
      expect(getValidationSummary(issue(code), defaults)).not.toBe('');
      expect(getValidationRuleDescription(issue(code), defaults)).not.toBe('');
    }
  });
});

describe('error helpers', () => {
  it('reads the message of an Error and stringifies anything else', () => {
    expect(getErrorMessage(new Error('Permission denied'))).toBe('Permission denied');
    expect(getErrorMessage('Volume not mounted')).toBe('Volume not mounted');
    expect(getErrorMessage(28)).toBe('28');
    expect(getErrorMessage(null)).toBe('null');
  });

  it('recognises stale and missing dry-run artifact errors only', () => {
    expect(isDryRunArtifactReuseError('Dry Run result is stale. Source changed.')).toBe(true);
    expect(
      isDryRunArtifactReuseError('Error: No reusable Dry Run result is available. Run again.'),
    ).toBe(true);
    expect(isDryRunArtifactReuseError('No space left on device')).toBe(false);
    expect(isDryRunArtifactReuseError('')).toBe(false);
  });
});

describe('waitForWatchState', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    useSyncTaskStatusStore.setState({ watchingTaskIds: new Set() });
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('resolves immediately when the watch state already matches', async () => {
    useSyncTaskStatusStore.getState().setWatching('task-1', true);

    await expect(waitForWatchState('task-1', true)).resolves.toBe(true);
  });

  it('resolves once the runtime reports the requested state', async () => {
    const pending = waitForWatchState('task-1', true, 1000);

    await vi.advanceTimersByTimeAsync(240);
    useSyncTaskStatusStore.getState().setWatching('task-1', true);
    await vi.advanceTimersByTimeAsync(120);

    await expect(pending).resolves.toBe(true);
  });

  it('reports false when the state never changes before the timeout', async () => {
    const pending = waitForWatchState('task-1', true, 300);

    await vi.advanceTimersByTimeAsync(600);

    await expect(pending).resolves.toBe(false);
  });

  it('can wait for watching to stop', async () => {
    useSyncTaskStatusStore.getState().setWatching('task-1', true);
    const pending = waitForWatchState('task-1', false, 1000);

    await vi.advanceTimersByTimeAsync(120);
    useSyncTaskStatusStore.getState().setWatching('task-1', false);
    await vi.advanceTimersByTimeAsync(120);

    await expect(pending).resolves.toBe(true);
  });
});

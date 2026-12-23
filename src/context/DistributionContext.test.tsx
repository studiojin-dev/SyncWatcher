import { act, renderHook, waitFor } from '@testing-library/react';
import { invoke } from '@tauri-apps/api/core';
import type { ReactNode } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_DISTRIBUTION_INFO,
  DistributionProvider,
  normalizeDistributionInfo,
  useDistribution,
} from './DistributionContext';
import {
  assertSupporterProviderMatchesPolicy,
  getDistributionPolicy,
} from '../utils/distributionPolicy';
import { captureNetworkMount, capturePathAccess } from '../utils/pathAccess';

const mockInvoke = vi.mocked(invoke);

const wrapper = ({ children }: { children: ReactNode }) => (
  <DistributionProvider>{children}</DistributionProvider>
);

const APP_STORE_INFO = {
  channel: 'app_store' as const,
  purchaseProvider: 'app_store' as const,
  canSelfUpdate: false,
  appStoreAppId: '123',
  appStoreCountry: 'kr',
  appStoreUrl: 'https://apps.apple.com/kr/app/id123',
  legacyImportAvailable: true,
};

describe('DistributionProvider', () => {
  beforeEach(() => {
    mockInvoke.mockReset();
  });

  it('fills missing fields with the GitHub defaults', () => {
    expect(normalizeDistributionInfo({ channel: 'app_store' })).toEqual({
      ...DEFAULT_DISTRIBUTION_INFO,
      channel: 'app_store',
    });
  });

  it('loads distribution info from the backend', async () => {
    mockInvoke.mockResolvedValue(APP_STORE_INFO);

    const { result } = renderHook(() => useDistribution(), { wrapper });
    expect(result.current.loaded).toBe(false);
    expect(result.current.info).toEqual(DEFAULT_DISTRIBUTION_INFO);

    await waitFor(() => expect(result.current.loaded).toBe(true));
    expect(mockInvoke).toHaveBeenCalledWith('get_distribution_info');
    expect(result.current.info).toEqual(APP_STORE_INFO);
  });

  it('falls back to defaults and still finishes loading when the backend fails', async () => {
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
    mockInvoke.mockRejectedValue(new Error('command not found'));

    const { result } = renderHook(() => useDistribution(), { wrapper });

    await waitFor(() => expect(result.current.loaded).toBe(true));
    expect(result.current.info).toEqual(DEFAULT_DISTRIBUTION_INFO);
    expect(consoleError).toHaveBeenCalled();
    consoleError.mockRestore();
  });

  it('resolve() reuses loaded info and reload() fetches again', async () => {
    mockInvoke.mockResolvedValue(APP_STORE_INFO);
    const { result } = renderHook(() => useDistribution(), { wrapper });
    await waitFor(() => expect(result.current.loaded).toBe(true));
    const callsAfterLoad = mockInvoke.mock.calls.length;

    await expect(result.current.resolve()).resolves.toEqual(APP_STORE_INFO);
    expect(mockInvoke.mock.calls.length).toBe(callsAfterLoad);

    mockInvoke.mockResolvedValue({ ...APP_STORE_INFO, appStoreCountry: 'us' });
    await act(async () => {
      await result.current.reload();
    });

    expect(mockInvoke.mock.calls.length).toBe(callsAfterLoad + 1);
    expect(result.current.info.appStoreCountry).toBe('us');
  });

  it('throws outside of a provider', () => {
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
    expect(() => renderHook(() => useDistribution())).toThrow(
      'useDistribution must be used within a DistributionProvider',
    );
    consoleError.mockRestore();
  });
});

describe('distribution policy', () => {
  it('enables license keys and self update on the GitHub channel', () => {
    expect(getDistributionPolicy(DEFAULT_DISTRIBUTION_INFO)).toEqual({
      channel: 'github',
      purchaseProvider: 'lemon_squeezy',
      supportsLicenseKeys: true,
      supportsExternalCheckout: true,
      supportsStoreKitPurchase: false,
      supportsStoreKitRestore: false,
      supportsSelfUpdate: true,
      requiresSecurityScopedBookmarks: false,
    });
  });

  it('switches to StoreKit and sandbox bookmarks on the App Store channel', () => {
    expect(getDistributionPolicy(APP_STORE_INFO)).toEqual({
      channel: 'app_store',
      purchaseProvider: 'app_store',
      supportsLicenseKeys: false,
      supportsExternalCheckout: false,
      supportsStoreKitPurchase: true,
      supportsStoreKitRestore: true,
      supportsSelfUpdate: false,
      requiresSecurityScopedBookmarks: true,
    });
  });

  it('rejects a supporter provider that does not belong to the channel', () => {
    const policy = getDistributionPolicy(APP_STORE_INFO);

    expect(() => assertSupporterProviderMatchesPolicy(policy, 'app_store')).not.toThrow();
    expect(() => assertSupporterProviderMatchesPolicy(policy, 'lemon_squeezy')).toThrow(
      'Supporter provider mismatch: expected app_store, received lemon_squeezy.',
    );
  });
});

describe('path access capture', () => {
  beforeEach(() => {
    mockInvoke.mockReset();
  });

  it('asks the backend to capture a security-scoped bookmark for a path', async () => {
    mockInvoke.mockResolvedValue({ path: '/tmp/source', bookmark: 'bm' });

    await expect(capturePathAccess('/tmp/source')).resolves.toEqual({
      path: '/tmp/source',
      bookmark: 'bm',
    });
    expect(mockInvoke).toHaveBeenCalledWith('capture_path_access', { path: '/tmp/source' });
  });

  it('returns null when the path is not on a network mount', async () => {
    mockInvoke.mockResolvedValue(null);

    await expect(captureNetworkMount('/tmp/source')).resolves.toBeNull();
    expect(mockInvoke).toHaveBeenCalledWith('capture_network_mount', { path: '/tmp/source' });
  });
});

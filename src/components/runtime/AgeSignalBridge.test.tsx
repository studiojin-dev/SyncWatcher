import { act, fireEvent, render } from '@testing-library/react';
import { invoke } from '@tauri-apps/api/core';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import AgeSignalBridge from './AgeSignalBridge';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

const invokeMock = vi.mocked(invoke);

const focusWindow = async () => {
  await act(async () => {
    fireEvent.focus(window);
  });
};

const renderBridge = async (enabled: boolean) => {
  let view!: ReturnType<typeof render>;
  await act(async () => {
    view = render(<AgeSignalBridge enabled={enabled} />);
  });
  return view;
};

describe('AgeSignalBridge', () => {
  beforeEach(() => {
    invokeMock.mockReset();
    invokeMock.mockResolvedValue('finished');
  });

  it('waits until it is enabled', async () => {
    const view = await renderBridge(false);
    await focusWindow();
    expect(invokeMock).not.toHaveBeenCalled();

    await act(async () => {
      view.rerender(<AgeSignalBridge enabled />);
    });
    expect(invokeMock).toHaveBeenCalledExactlyOnceWith('request_age_signal');
  });

  it('does not ask again once finished', async () => {
    const view = await renderBridge(true);
    await focusWindow();
    await act(async () => {
      view.rerender(<AgeSignalBridge enabled={false} />);
    });
    await act(async () => {
      view.rerender(<AgeSignalBridge enabled />);
    });
    expect(invokeMock).toHaveBeenCalledTimes(1);
  });

  it('retries on focus while the window is not ready', async () => {
    invokeMock.mockResolvedValueOnce('retryLater');
    await renderBridge(true);
    await focusWindow();
    await focusWindow();
    expect(invokeMock).toHaveBeenCalledTimes(2);
  });

  it('does not send overlapping requests', async () => {
    let answer!: (value: string) => void;
    invokeMock.mockReturnValueOnce(new Promise((resolve) => {
      answer = resolve;
    }));
    await renderBridge(true);
    await focusWindow();
    expect(invokeMock).toHaveBeenCalledTimes(1);
    await act(async () => {
      answer('finished');
    });
  });

  it('swallows failures and stops for this launch', async () => {
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
    invokeMock.mockRejectedValueOnce(new Error('unavailable'));
    await renderBridge(true);
    await focusWindow();
    expect(invokeMock).toHaveBeenCalledTimes(1);
    consoleError.mockRestore();
  });
});

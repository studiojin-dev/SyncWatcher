import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ToastProvider, useToast } from './Toast';

vi.mock('framer-motion', () => ({
  AnimatePresence: ({ children }: { children: ReactNode }) => <>{children}</>,
  motion: {
    div: ({
      children,
      initial: _initial,
      animate: _animate,
      exit: _exit,
      transition: _transition,
      ...rest
    }: Record<string, unknown> & { children?: ReactNode }) => <div {...rest}>{children}</div>,
  },
}));

function Trigger() {
  const { showToast } = useToast();
  return (
    <>
      <button type="button" onClick={() => showToast('Saved', 'success')}>
        success
      </button>
      <button type="button" onClick={() => showToast('Disk full', 'error')}>
        error
      </button>
      <button type="button" onClick={() => showToast('Target will be created', 'warning')}>
        warning
      </button>
      <button type="button" onClick={() => showToast('Heads up')}>
        info
      </button>
    </>
  );
}

function renderToasts() {
  render(
    <ToastProvider>
      <Trigger />
    </ToastProvider>,
  );
}

describe('ToastProvider', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('keeps a labelled notification region mounted before any toast appears', () => {
    renderToasts();

    expect(screen.getByRole('region', { name: 'Notifications' })).toBeInTheDocument();
  });

  it('announces success and info toasts politely', () => {
    renderToasts();
    fireEvent.click(screen.getByRole('button', { name: 'success' }));
    fireEvent.click(screen.getByRole('button', { name: 'info' }));

    const statuses = screen.getAllByRole('status');
    expect(statuses.map((node) => node.textContent)).toEqual(['Saved', 'Heads up']);
    expect(statuses[0]).toHaveAttribute('aria-live', 'polite');
    expect(statuses[1]).toHaveAttribute('data-toast-type', 'info');
  });

  it('announces error and warning toasts assertively', () => {
    renderToasts();
    fireEvent.click(screen.getByRole('button', { name: 'error' }));
    fireEvent.click(screen.getByRole('button', { name: 'warning' }));

    const alerts = screen.getAllByRole('alert');
    expect(alerts.map((node) => node.textContent)).toEqual([
      'Disk full',
      'Target will be created',
    ]);
    expect(alerts[0]).toHaveAttribute('aria-live', 'assertive');
  });

  it('gives the dismiss button an accessible name and removes the toast', async () => {
    renderToasts();
    fireEvent.click(screen.getByRole('button', { name: 'error' }));

    fireEvent.click(screen.getByRole('button', { name: 'Dismiss notification' }));

    await waitFor(() => expect(screen.queryByRole('alert')).not.toBeInTheDocument());
  });

  it('dismisses a toast automatically after four seconds', () => {
    vi.useFakeTimers();
    renderToasts();
    fireEvent.click(screen.getByRole('button', { name: 'success' }));
    expect(screen.getByRole('status')).toBeInTheDocument();

    act(() => {
      vi.advanceTimersByTime(3999);
    });
    expect(screen.getByRole('status')).toBeInTheDocument();

    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
  });

  it('throws when used outside the provider', () => {
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});

    expect(() => render(<Trigger />)).toThrow('useToast must be used within a ToastProvider');

    consoleError.mockRestore();
  });
});

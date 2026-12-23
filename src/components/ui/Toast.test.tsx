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

  it('keeps both live regions mounted and empty before any toast appears', () => {
    renderToasts();

    const polite = screen.getByRole('status');
    const assertive = screen.getByRole('alert');
    // Only the newly added message should be read when toasts stack up.
    expect(polite).toHaveAttribute('aria-atomic', 'false');
    expect(assertive).toHaveAttribute('aria-atomic', 'false');
    expect(polite).toBeEmptyDOMElement();
    expect(assertive).toBeEmptyDOMElement();
    expect(screen.getByRole('region', { name: 'Notifications' })).toBeEmptyDOMElement();
  });

  it('announces success and info toasts politely, without interrupting', () => {
    renderToasts();
    fireEvent.click(screen.getByRole('button', { name: 'success' }));
    fireEvent.click(screen.getByRole('button', { name: 'info' }));

    const polite = screen.getByRole('status');
    expect(Array.from(polite.children).map((node) => node.textContent)).toEqual([
      'Saved',
      'Heads up',
    ]);
    expect(screen.getByRole('alert')).toBeEmptyDOMElement();

    const region = screen.getByRole('region', { name: 'Notifications' });
    expect(region.querySelector('[data-toast-type="info"]')).toHaveTextContent('Heads up');
  });

  it('announces error and warning toasts assertively, message only', () => {
    renderToasts();
    fireEvent.click(screen.getByRole('button', { name: 'error' }));
    fireEvent.click(screen.getByRole('button', { name: 'warning' }));

    const assertive = screen.getByRole('alert');
    expect(Array.from(assertive.children).map((node) => node.textContent)).toEqual([
      'Disk full',
      'Target will be created',
    ]);
    // The dismiss button's name must not be part of the announcement.
    expect(assertive.querySelector('button')).toBeNull();
    expect(screen.getByRole('status')).toBeEmptyDOMElement();
  });

  it('keeps the remaining announcement node untouched when an earlier toast is dismissed', async () => {
    renderToasts();
    fireEvent.click(screen.getByRole('button', { name: 'error' }));
    fireEvent.click(screen.getByRole('button', { name: 'warning' }));
    const assertive = screen.getByRole('alert');
    const second = assertive.children[1];
    expect(second).toHaveTextContent('Target will be created');

    fireEvent.click(screen.getAllByRole('button', { name: 'Dismiss notification' })[0]);

    // A rewritten node would be read again; the surviving one must be the same element.
    await waitFor(() => expect(assertive.children).toHaveLength(1));
    expect(assertive.children[0]).toBe(second);
    expect(second).toHaveTextContent('Target will be created');
  });

  it('does not put a second live region on the visible toasts', () => {
    renderToasts();
    fireEvent.click(screen.getByRole('button', { name: 'error' }));

    const region = screen.getByRole('region', { name: 'Notifications' });
    expect(region).not.toHaveAttribute('aria-live');
    expect(region.querySelector('[role="alert"], [role="status"], [aria-live]')).toBeNull();
  });

  it('gives the dismiss button an accessible name and removes the toast', async () => {
    renderToasts();
    fireEvent.click(screen.getByRole('button', { name: 'error' }));

    fireEvent.click(screen.getByRole('button', { name: 'Dismiss notification' }));

    await waitFor(() => expect(screen.getByRole('alert')).toBeEmptyDOMElement());
    expect(screen.getByRole('region', { name: 'Notifications' })).toBeEmptyDOMElement();
  });

  it('dismisses a toast automatically after four seconds', () => {
    vi.useFakeTimers();
    renderToasts();
    fireEvent.click(screen.getByRole('button', { name: 'success' }));
    const region = screen.getByRole('region', { name: 'Notifications' });
    expect(region).toHaveTextContent('Saved');

    act(() => {
      vi.advanceTimersByTime(3999);
    });
    expect(region).toHaveTextContent('Saved');

    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(region).toBeEmptyDOMElement();
  });

  it('throws when used outside the provider', () => {
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});

    expect(() => render(<Trigger />)).toThrow('useToast must be used within a ToastProvider');

    consoleError.mockRestore();
  });
});

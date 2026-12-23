import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import DialogSurface from './DialogSurface';

function Harness({ onEscape }: { onEscape?: () => void }) {
  const [open, setOpen] = useState(false);
  return (
    <div>
      <button type="button" onClick={() => setOpen(true)}>
        open
      </button>
      {open ? (
        <DialogSurface
          labelledBy="dialog-title"
          describedBy="dialog-body"
          onEscape={
            onEscape
              ? () => {
                  onEscape();
                  setOpen(false);
                }
              : undefined
          }
        >
          <h2 id="dialog-title">Delete task</h2>
          <p id="dialog-body">This cannot be undone.</p>
          <button type="button" onClick={() => setOpen(false)}>
            Cancel
          </button>
          <button type="button">Delete</button>
        </DialogSurface>
      ) : null}
    </div>
  );
}

describe('DialogSurface', () => {
  it('exposes a named, described modal dialog', () => {
    render(<Harness />);
    fireEvent.click(screen.getByRole('button', { name: 'open' }));

    const dialog = screen.getByRole('dialog', { name: 'Delete task' });
    expect(dialog).toHaveAttribute('aria-modal', 'true');
    expect(dialog).toHaveAccessibleDescription('This cannot be undone.');
  });

  it('supports the alertdialog role and busy state', () => {
    render(
      <DialogSurface role="alertdialog" labelledBy="t" busy>
        <h2 id="t">Confirm</h2>
        <button type="button">OK</button>
      </DialogSurface>,
    );

    expect(screen.getByRole('alertdialog', { name: 'Confirm' })).toHaveAttribute(
      'aria-busy',
      'true',
    );
  });

  it('moves focus into the dialog when it opens', async () => {
    render(<Harness />);
    const opener = screen.getByRole('button', { name: 'open' });
    opener.focus();
    fireEvent.click(opener);

    const dialog = screen.getByRole('dialog');
    await waitFor(() => expect(dialog.contains(document.activeElement)).toBe(true));
    // No action is pre-selected, so a stray Enter cannot confirm anything.
    expect(document.activeElement?.tagName).not.toBe('BUTTON');
  });

  it('returns focus to the opener when it closes', async () => {
    render(<Harness />);
    const opener = screen.getByRole('button', { name: 'open' });
    opener.focus();
    fireEvent.click(opener);
    const dialog = screen.getByRole('dialog');
    await waitFor(() => expect(dialog.contains(document.activeElement)).toBe(true));

    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(opener).toHaveFocus();
  });

  it('calls onEscape for the Escape key only', () => {
    const onEscape = vi.fn();
    render(<Harness onEscape={onEscape} />);
    fireEvent.click(screen.getByRole('button', { name: 'open' }));
    const dialog = screen.getByRole('dialog');

    fireEvent.keyDown(dialog, { key: 'Enter' });
    expect(onEscape).not.toHaveBeenCalled();

    fireEvent.keyDown(dialog, { key: 'Escape' });
    expect(onEscape).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('ignores Escape when the dialog must be answered explicitly', () => {
    render(<Harness />);
    fireEvent.click(screen.getByRole('button', { name: 'open' }));

    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });

    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });
});

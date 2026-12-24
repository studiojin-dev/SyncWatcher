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

  it('keeps Shift+Tab inside the dialog right after it opens', async () => {
    render(<Harness />);
    fireEvent.click(screen.getByRole('button', { name: 'open' }));
    const dialog = screen.getByRole('dialog');
    const start = dialog.querySelector<HTMLElement>('[data-dialog-initial-focus]');
    await waitFor(() => expect(document.activeElement).toBe(start));

    // The start point is not tabbable, so the focus trap alone would let this escape.
    const notCancelled = fireEvent.keyDown(start as HTMLElement, { key: 'Tab', shiftKey: true });

    expect(notCancelled).toBe(false);
    expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Delete' }));
  });

  it('pulls focus back when it lands on the page behind the dialog', async () => {
    render(<Harness />);
    const opener = screen.getByRole('button', { name: 'open' });
    fireEvent.click(opener);
    const dialog = screen.getByRole('dialog');
    await waitFor(() => expect(dialog.contains(document.activeElement)).toBe(true));

    // e.g. the user clicked the backdrop and then pressed Shift+Tab.
    opener.focus();

    expect(dialog.contains(document.activeElement)).toBe(true);
  });

  it('hands focus to a dialog that is still open when another one closes', async () => {
    function Stacked() {
      const [upperOpen, setUpperOpen] = useState(true);
      return (
        <>
          <DialogSurface labelledBy="lower-title">
            <h2 id="lower-title">Lower</h2>
            <button type="button">Stay</button>
          </DialogSurface>
          {upperOpen ? (
            <DialogSurface labelledBy="upper-title" onEscape={() => setUpperOpen(false)}>
              <h2 id="upper-title">Upper</h2>
              <button type="button">Close</button>
            </DialogSurface>
          ) : null}
        </>
      );
    }
    render(<Stacked />);
    const upper = screen.getByRole('dialog', { name: 'Upper' });
    await waitFor(() => expect(upper.contains(document.activeElement)).toBe(true));

    fireEvent.keyDown(upper, { key: 'Escape' });

    const lower = screen.getByRole('dialog', { name: 'Lower' });
    await waitFor(() => expect(lower.contains(document.activeElement)).toBe(true));
  });

  it('leaves focus in the visually topmost dialog when a dialog opens underneath it', async () => {
    // First-run introduction (higher z-index) is open when a lower dialog opens by itself.
    function Overlapped() {
      const [lowerOpen, setLowerOpen] = useState(false);
      const [upperOpen, setUpperOpen] = useState(true);
      return (
        <>
          <button type="button" onClick={() => setLowerOpen(true)}>
            load
          </button>
          {lowerOpen ? (
            <div style={{ position: 'fixed', zIndex: 50 }}>
              <DialogSurface labelledBy="under-title">
                <h2 id="under-title">Under</h2>
                <button type="button">Hidden action</button>
              </DialogSurface>
            </div>
          ) : null}
          {upperOpen ? (
            <div style={{ position: 'fixed', zIndex: 120 }}>
              <DialogSurface labelledBy="over-title" onEscape={() => setUpperOpen(false)}>
                <h2 id="over-title">Over</h2>
                <button type="button">Got it</button>
              </DialogSurface>
            </div>
          ) : null}
        </>
      );
    }
    render(<Overlapped />);
    const over = screen.getByRole('dialog', { name: 'Over' });
    await waitFor(() => expect(over.contains(document.activeElement)).toBe(true));

    // The lower dialog mounts later and earlier in the document than the visible one.
    fireEvent.click(screen.getByRole('button', { name: 'load' }));
    const under = screen.getByRole('dialog', { name: 'Under' });
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(over.contains(document.activeElement)).toBe(true);

    // Focus that reaches the covered dialog is sent back to the visible one.
    screen.getByRole('button', { name: 'Hidden action' }).focus();
    await waitFor(() => expect(over.contains(document.activeElement)).toBe(true));

    // Once the visible dialog closes, the remaining one takes focus.
    fireEvent.keyDown(over, { key: 'Escape' });
    await waitFor(() => expect(under.contains(document.activeElement)).toBe(true));
  });

  it('treats the later dialog as topmost when stacking order is equal', async () => {
    function SameLayer() {
      const [secondOpen, setSecondOpen] = useState(false);
      return (
        <>
          <DialogSurface labelledBy="first-title">
            <h2 id="first-title">First</h2>
            <button type="button" onClick={() => setSecondOpen(true)}>
              next
            </button>
          </DialogSurface>
          {secondOpen ? (
            <DialogSurface labelledBy="second-title">
              <h2 id="second-title">Second</h2>
              <button type="button">Done</button>
            </DialogSurface>
          ) : null}
        </>
      );
    }
    render(<SameLayer />);
    fireEvent.click(screen.getByRole('button', { name: 'next' }));

    const second = screen.getByRole('dialog', { name: 'Second' });
    await waitFor(() => expect(second.contains(document.activeElement)).toBe(true));
  });

  it('gives a text field its focus and text back when a dialog opened over it closes', async () => {
    // A dialog that opens by itself (update notice, unmount prompt) while the user is typing.
    function AutoOpened() {
      const [open, setOpen] = useState(false);
      return (
        <>
          <input aria-label="Task name" defaultValue="" />
          <button type="button" onClick={() => setOpen(true)}>
            trigger
          </button>
          {open ? (
            <DialogSurface labelledBy="auto-title" onEscape={() => setOpen(false)}>
              <h2 id="auto-title">Update available</h2>
              <button type="button">Later</button>
            </DialogSurface>
          ) : null}
        </>
      );
    }
    render(<AutoOpened />);
    const field = screen.getByRole<HTMLInputElement>('textbox', { name: 'Task name' });
    field.focus();
    fireEvent.change(field, { target: { value: 'half-typed' } });

    // Open without moving focus off the field first, as a background event would.
    fireEvent.click(screen.getByRole('button', { name: 'trigger' }));
    const dialog = screen.getByRole('dialog');
    await waitFor(() => expect(dialog.contains(document.activeElement)).toBe(true));
    // Nothing is pre-selected, so keys typed at this moment cannot confirm anything.
    expect(document.activeElement?.tagName).not.toBe('BUTTON');

    fireEvent.keyDown(dialog, { key: 'Escape' });

    await waitFor(() => expect(document.activeElement).toBe(field));
    expect(field.value).toBe('half-typed');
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

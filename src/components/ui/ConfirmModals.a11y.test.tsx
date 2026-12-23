import { fireEvent, render, screen } from '@testing-library/react';
import type { ReactNode } from 'react';
import { describe, expect, it, vi } from 'vitest';
import AutoUnmountConfirmModal from './AutoUnmountConfirmModal';
import CancelConfirmModal from './CancelConfirmModal';
import FirstRunIntroModal from './FirstRunIntroModal';
import InlineDialogModal from './InlineDialogModal';
import StartupProgressOverlay from './StartupProgressOverlay';

vi.mock('./Animations', () => ({
  CardAnimation: ({ children }: { children: ReactNode }) => <>{children}</>,
}));

vi.mock('../../hooks/useSettings', () => ({
  useSettings: () => ({ settings: { dataUnitSystem: 'binary' } }),
}));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, options?: Record<string, unknown>) => {
      const template = typeof options?.defaultValue === 'string' ? options.defaultValue : key;
      return template.replace(/\{\{(\w+)\}\}/g, (match, name: string) =>
        options && name in options ? String(options[name]) : match,
      );
    },
  }),
}));

describe('confirmation dialogs', () => {
  it('InlineDialogModal is an alert dialog named by its title and described by its message', () => {
    const onAction = vi.fn();
    render(
      <InlineDialogModal
        opened
        title="Quit SyncWatcher?"
        message="A sync is still running."
        actions={[
          { key: 'cancel', label: 'Cancel' },
          { key: 'quit', label: 'Quit', tone: 'danger' },
        ]}
        onAction={onAction}
      />,
    );

    const dialog = screen.getByRole('alertdialog', { name: 'Quit SyncWatcher?' });
    expect(dialog).toHaveAttribute('aria-modal', 'true');
    expect(dialog).toHaveAccessibleDescription('A sync is still running.');

    // The choice is mandatory, so Escape must not silently pick one.
    fireEvent.keyDown(dialog, { key: 'Escape' });
    expect(onAction).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole('button', { name: 'Quit' }));
    expect(onAction).toHaveBeenCalledWith('quit');
  });

  it('InlineDialogModal renders nothing while closed', () => {
    render(
      <InlineDialogModal opened={false} title="t" message="m" actions={[]} onAction={vi.fn()} />,
    );

    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('CancelConfirmModal treats Escape as "no"', () => {
    const onCancel = vi.fn();
    const onConfirm = vi.fn();
    render(
      <CancelConfirmModal
        opened
        title="Cancel sync"
        message="Stop the running sync?"
        confirmLabel="Stop"
        cancelLabel="Keep going"
        onCancel={onCancel}
        onConfirm={onConfirm}
      />,
    );

    const dialog = screen.getByRole('alertdialog', { name: /Cancel sync/ });
    expect(dialog).toHaveAccessibleDescription('Stop the running sync?');

    fireEvent.keyDown(dialog, { key: 'Escape' });
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onConfirm).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole('button', { name: 'Stop' }));
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });

  it('AutoUnmountConfirmModal keeps the volume mounted on Escape', () => {
    const onCancel = vi.fn();
    const onConfirm = vi.fn();
    render(
      <AutoUnmountConfirmModal
        opened
        taskName="Card import"
        source="/Volumes/CARD"
        filesCopied={0}
        bytesCopied={0}
        onCancel={onCancel}
        onConfirm={onConfirm}
      />,
    );

    const dialog = screen.getByRole('alertdialog');
    expect(dialog).toHaveAccessibleName();
    expect(dialog).toHaveAccessibleDescription();

    fireEvent.keyDown(dialog, { key: 'Escape' });
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onConfirm).not.toHaveBeenCalled();
  });

  it('FirstRunIntroModal is a named dialog and ignores Escape while busy', () => {
    const onDismiss = vi.fn();
    const { rerender } = render(
      <FirstRunIntroModal opened busy onDismiss={onDismiss} onEnable={vi.fn()} />,
    );

    const dialog = screen.getByRole('dialog', { name: 'app.firstRunIntroTitle' });
    expect(dialog).toHaveAttribute('aria-busy', 'true');
    fireEvent.keyDown(dialog, { key: 'Escape' });
    expect(onDismiss).not.toHaveBeenCalled();

    rerender(<FirstRunIntroModal opened onDismiss={onDismiss} onEnable={vi.fn()} />);
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });
});

describe('StartupProgressOverlay', () => {
  it('reports startup progress as a progress bar inside a status region', () => {
    const { rerender } = render(
      <StartupProgressOverlay
        visible
        settingsLoaded
        tasksLoaded={false}
        exclusionSetsLoaded={false}
        initialRuntimeSync="pending"
      />,
    );

    expect(screen.getByRole('status', { name: 'startup.title' })).toHaveAttribute(
      'aria-busy',
      'true',
    );
    const bar = screen.getByRole('progressbar', { name: 'startup.title' });
    expect(bar).toHaveAttribute('aria-valuenow', '25');
    expect(screen.getByText('LOADING')).toBeInTheDocument();
    expect(screen.getAllByText('PENDING')).toHaveLength(2);

    rerender(
      <StartupProgressOverlay
        visible
        settingsLoaded
        tasksLoaded
        exclusionSetsLoaded
        initialRuntimeSync="error"
      />,
    );

    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow', '100');
    expect(screen.getByRole('status')).toHaveAttribute('aria-busy', 'false');
    expect(screen.getAllByText('DONE')).toHaveLength(4);
  });

  it('renders nothing when hidden', () => {
    render(
      <StartupProgressOverlay
        visible={false}
        settingsLoaded
        tasksLoaded
        exclusionSetsLoaded
        initialRuntimeSync="success"
      />,
    );

    expect(screen.queryByRole('progressbar')).not.toBeInTheDocument();
  });
});

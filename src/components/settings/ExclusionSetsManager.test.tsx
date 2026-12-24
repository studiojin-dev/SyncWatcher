import { fireEvent, render, screen, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ExclusionSetsManager } from './ExclusionSetsManager';

const context = vi.hoisted(() => ({
  sets: [
    { id: 'system', name: 'System', patterns: ['.DS_Store', 'Thumbs.db'] },
    { id: 'custom', name: 'Custom', patterns: ['*.tmp'] },
  ],
  addSet: vi.fn(),
  updateSet: vi.fn(),
  deleteSet: vi.fn(),
}));

vi.mock('../../context/ExclusionSetsContext', () => ({
  useExclusionSetsContext: () => context,
}));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, options?: { defaultValue?: string }) => options?.defaultValue ?? key,
  }),
}));

describe('ExclusionSetsManager', () => {
  beforeEach(() => {
    context.addSet.mockReset();
    context.updateSet.mockReset();
    context.deleteSet.mockReset();
  });

  it('lists each set with its patterns and named edit/delete buttons', () => {
    render(<ExclusionSetsManager />);

    expect(screen.getByRole('heading', { name: 'Exclusion Sets' })).toBeInTheDocument();
    expect(screen.getByText('.DS_Store')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Edit: Custom' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Delete: System' })).toBeInTheDocument();
  });

  it('creates a set from trimmed, non-empty pattern lines', () => {
    render(<ExclusionSetsManager />);
    fireEvent.click(screen.getByRole('button', { name: 'Add Exclusion Set' }));

    const name = screen.getByRole('textbox', { name: 'Set name' });
    const patterns = screen.getByRole('textbox', { name: 'Patterns, one per line' });
    expect(patterns).toHaveAccessibleDescription(/One pattern per line/);

    fireEvent.change(name, { target: { value: 'Temp files' } });
    fireEvent.change(patterns, { target: { value: '  *.tmp  \n\n node_modules/** \n' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));

    expect(context.addSet).toHaveBeenCalledWith('Temp files', ['*.tmp', 'node_modules/**']);
    expect(screen.queryByRole('textbox', { name: 'Set name' })).not.toBeInTheDocument();
  });

  it('cancelling a new set does not save anything', () => {
    render(<ExclusionSetsManager />);
    fireEvent.click(screen.getByRole('button', { name: 'Add Exclusion Set' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Set name' }), {
      target: { value: 'Draft' },
    });

    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));

    expect(context.addSet).not.toHaveBeenCalled();
    expect(screen.getByRole('button', { name: 'Add Exclusion Set' })).toBeInTheDocument();
  });

  it('edits an existing set in place', () => {
    render(<ExclusionSetsManager />);
    fireEvent.click(screen.getByRole('button', { name: 'Edit: Custom' }));

    const name = screen.getByRole('textbox', { name: 'Set name' });
    expect(name).toHaveValue('Custom');
    expect(screen.getByRole('textbox', { name: 'Patterns, one per line' })).toHaveValue('*.tmp');

    fireEvent.change(name, { target: { value: 'Scratch' } });
    fireEvent.change(screen.getByRole('textbox', { name: 'Patterns, one per line' }), {
      target: { value: '*.tmp\n*.bak' },
    });
    // The edit form uses icon-only buttons, so they must be reachable by name.
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));

    expect(context.updateSet).toHaveBeenCalledWith('custom', {
      name: 'Scratch',
      patterns: ['*.tmp', '*.bak'],
    });
  });

  it('deletes the chosen set only', () => {
    render(<ExclusionSetsManager />);

    fireEvent.click(screen.getByRole('button', { name: 'Delete: Custom' }));

    expect(context.deleteSet).toHaveBeenCalledTimes(1);
    expect(context.deleteSet).toHaveBeenCalledWith('custom');
  });

  it('switching from editing to creating clears the form', () => {
    render(<ExclusionSetsManager />);
    fireEvent.click(screen.getByRole('button', { name: 'Edit: Custom' }));
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    fireEvent.click(screen.getByRole('button', { name: 'Add Exclusion Set' }));

    const form = screen.getByRole('textbox', { name: 'Set name' }).closest('div');
    expect(form).not.toBeNull();
    expect(within(form as HTMLElement).getByRole('textbox', { name: 'Set name' })).toHaveValue('');
  });
});

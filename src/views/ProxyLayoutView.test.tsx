import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import ProxyLayoutView from './ProxyLayoutView';

const showToast = vi.hoisted(() => vi.fn());

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
vi.mock('../components/ui/Toast', () => ({ useToast: () => ({ showToast }) }));
vi.mock('react-i18next', () => ({
    useTranslation: () => ({ t: (key: string) => key }),
}));

const moves = [{ from: 'd/Proxy/C1S03.MP4', to: 'd/Video/Proxy/C1.MP4' }];
const plan = {
    moves,
    alreadyOrganized: 0,
    skipped: [{ path: 'd/Proxy/C2S03.MP4', reason: 'noOriginal' }],
};

function mockCommands(apply: () => Promise<unknown>) {
    vi.mocked(invoke).mockImplementation((command) =>
        command === 'apply_proxy_layout' ? apply() : Promise.resolve(plan),
    );
}

async function chooseFolder() {
    render(<ProxyLayoutView />);
    fireEvent.click(screen.getByRole('button', { name: 'proxyLayout.chooseFolder' }));
    await screen.findByText('d/Video/Proxy/C1.MP4');
}

describe('ProxyLayoutView', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        vi.mocked(open).mockResolvedValue('/Volumes/X/cam');
    });

    it('previews first and moves nothing until the user confirms', async () => {
        mockCommands(() => Promise.resolve({ moved: 1, changedSincePreview: 0, failures: [] }));
        await chooseFolder();
        expect(screen.getByText('proxyLayout.reason.noOriginal')).toBeTruthy();

        fireEvent.click(screen.getByRole('button', { name: 'proxyLayout.apply' }));
        expect(invoke).not.toHaveBeenCalledWith('apply_proxy_layout', expect.anything());
        fireEvent.click(screen.getByRole('button', { name: 'common.cancel' }));
        expect(invoke).not.toHaveBeenCalledWith('apply_proxy_layout', expect.anything());

        fireEvent.click(screen.getByRole('button', { name: 'proxyLayout.apply' }));
        fireEvent.click(screen.getByRole('button', { name: 'proxyLayout.confirmApply' }));
        await waitFor(() =>
            expect(invoke).toHaveBeenCalledWith('apply_proxy_layout', {
                root: '/Volumes/X/cam',
                naming: 'sameName',
                moves,
            }),
        );
        await waitFor(() => expect(showToast).toHaveBeenCalledWith('proxyLayout.done', 'success'));
    });

    it('scans again when the naming style changes', async () => {
        mockCommands(() => Promise.resolve(null));
        await chooseFolder();
        fireEvent.click(screen.getByRole('radio', { name: /proxyLayout.naming.proxySuffix/ }));
        await waitFor(() =>
            expect(invoke).toHaveBeenLastCalledWith('preview_proxy_layout', {
                root: '/Volumes/X/cam',
                naming: 'proxySuffix',
            }),
        );
    });

    it('keeps the naming choice usable while scanning', async () => {
        mockCommands(() => Promise.resolve(null));
        await chooseFolder();
        vi.mocked(invoke).mockReturnValue(new Promise(() => {}));
        const option = screen.getByRole('radio', { name: /proxyLayout.naming.proxySuffix/ });
        fireEvent.click(option);
        expect(screen.getByText('proxyLayout.scanning')).toBeTruthy();
        expect(option.matches(':disabled')).toBe(false);
    });

    it('clears old failures when scanning again', async () => {
        mockCommands(() =>
            Promise.resolve({
                moved: 0,
                changedSincePreview: 0,
                failures: [{ path: 'd/Proxy/C1S03.MP4', error: 'denied' }],
            }),
        );
        await chooseFolder();
        fireEvent.click(screen.getByRole('button', { name: 'proxyLayout.apply' }));
        fireEvent.click(screen.getByRole('button', { name: 'proxyLayout.confirmApply' }));
        await screen.findByText('d/Proxy/C1S03.MP4: denied');
        const rescan = screen.getByRole<HTMLButtonElement>('button', { name: 'proxyLayout.rescan' });
        await waitFor(() => expect(rescan.disabled).toBe(false));
        fireEvent.click(rescan);
        await waitFor(() => expect(screen.queryByText('d/Proxy/C1S03.MP4: denied')).toBeNull());
    });

    it('explains that a running sync blocks the move and keeps the preview', async () => {
        mockCommands(() => Promise.reject('PROXY_LAYOUT_SYNC_ACTIVE'));
        await chooseFolder();
        fireEvent.click(screen.getByRole('button', { name: 'proxyLayout.apply' }));
        fireEvent.click(screen.getByRole('button', { name: 'proxyLayout.confirmApply' }));
        await waitFor(() =>
            expect(showToast).toHaveBeenCalledWith('proxyLayout.syncActive', 'error'),
        );
        expect(await screen.findByText('d/Video/Proxy/C1.MP4')).toBeTruthy();
    });
});

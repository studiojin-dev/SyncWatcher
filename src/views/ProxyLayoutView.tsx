import { useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import { IconArrowRight, IconFolderOpen, IconRefresh } from '@tabler/icons-react';
import CancelConfirmModal from '../components/ui/CancelConfirmModal';
import { useToast } from '../components/ui/Toast';
import { getErrorMessage } from './sync-tasks/helpers';

type ProxyNaming = 'sameName' | 'proxySuffix';

type ProxySkipReason =
    | 'noOriginal'
    | 'ambiguousOriginal'
    | 'captureTimeMismatch'
    | 'targetExists'
    | 'cameraCard'
    | 'unreadable';

interface ProxyMove {
    from: string;
    to: string;
}

interface ProxyLayoutPlan {
    moves: ProxyMove[];
    alreadyOrganized: number;
    skipped: { path: string; reason: ProxySkipReason }[];
}

interface ProxyLayoutResult {
    moved: number;
    changedSincePreview: number;
    failures: { path: string; error: string }[];
}

const NAMING_OPTIONS: ProxyNaming[] = ['sameName', 'proxySuffix'];
const MAX_VISIBLE_ROWS = 300;

const buttonClass =
    'px-4 py-2 font-bold uppercase border-2 border-[var(--border-main)] flex items-center gap-2 transition-all shadow-[2px_2px_0_0_var(--shadow-color)] active:translate-y-[2px] active:shadow-none disabled:opacity-50';

function ProxyLayoutView() {
    const { t } = useTranslation();
    const { showToast } = useToast();
    const [root, setRoot] = useState<string | null>(null);
    const [naming, setNaming] = useState<ProxyNaming>('sameName');
    const [plan, setPlan] = useState<ProxyLayoutPlan | null>(null);
    const [failures, setFailures] = useState<ProxyLayoutResult['failures']>([]);
    const [busy, setBusy] = useState<'scanning' | 'applying' | null>(null);
    const [confirming, setConfirming] = useState(false);
    const latestScan = useRef(0);

    const describeError = (error: unknown) => {
        const message = getErrorMessage(error);
        return message.includes('PROXY_LAYOUT_SYNC_ACTIVE') ? t('proxyLayout.syncActive') : message;
    };

    const scan = async (folder: string, nextNaming: ProxyNaming) => {
        const scanId = ++latestScan.current;
        setPlan(null);
        setBusy('scanning');
        try {
            const next = await invoke<ProxyLayoutPlan>('preview_proxy_layout', {
                root: folder,
                naming: nextNaming,
            });
            if (scanId === latestScan.current) {
                setPlan(next);
            }
        } catch (error) {
            if (scanId === latestScan.current) {
                showToast(describeError(error), 'error');
            }
        } finally {
            if (scanId === latestScan.current) {
                setBusy(null);
            }
        }
    };

    const chooseFolder = async () => {
        try {
            const selected = await open({ directory: true });
            if (typeof selected === 'string') {
                setRoot(selected);
                setFailures([]);
                await scan(selected, naming);
            }
        } catch (error) {
            showToast(describeError(error), 'error');
        }
    };

    const changeNaming = (next: ProxyNaming) => {
        setNaming(next);
        setFailures([]);
        if (root) {
            void scan(root, next);
        }
    };

    const applyPlan = async () => {
        setConfirming(false);
        if (!root || !plan) {
            return;
        }
        setBusy('applying');
        try {
            const result = await invoke<ProxyLayoutResult>('apply_proxy_layout', {
                root,
                naming,
                moves: plan.moves,
            });
            setFailures(result.failures);
            const notMoved = result.failures.length + result.changedSincePreview;
            showToast(
                notMoved > 0
                    ? t('proxyLayout.donePartial', { moved: result.moved, notMoved })
                    : t('proxyLayout.done', { moved: result.moved }),
                notMoved > 0 ? 'warning' : 'success',
            );
            await scan(root, naming);
        } catch (error) {
            showToast(describeError(error), 'error');
            setBusy(null);
        }
    };

    return (
        <div>
            <header className="mb-8 p-6 bg-[var(--bg-secondary)] border-3 border-[var(--border-main)] shadow-[4px_4px_0_0_var(--shadow-color)]">
                <h1 className="text-3xl font-heading font-black uppercase mb-2">{t('proxyLayout.title')}</h1>
                <p className="text-sm">{t('proxyLayout.description')}</p>
            </header>

            <section className="neo-box p-5 mb-6 bg-[var(--bg-primary)] space-y-5">
                <fieldset disabled={busy === 'applying'} className="space-y-2">
                    <legend className="font-bold mb-2">{t('proxyLayout.namingLabel')}</legend>
                    {NAMING_OPTIONS.map((option) => (
                        <label key={option} className="flex items-start gap-3 cursor-pointer">
                            <input
                                type="radio"
                                name="proxy-naming"
                                className="mt-1"
                                checked={naming === option}
                                onChange={() => changeNaming(option)}
                            />
                            <span>
                                <span className="font-bold">{t(`proxyLayout.naming.${option}`)}</span>
                                <code className="block text-xs text-[var(--text-secondary)]">
                                    {option === 'sameName'
                                        ? 'Video/Proxy/C0001.MP4'
                                        : 'Video/Proxy/C0001_Proxy.MP4'}
                                </code>
                            </span>
                        </label>
                    ))}
                </fieldset>

                <div className="flex flex-wrap items-center gap-3">
                    <button
                        type="button"
                        onClick={() => void chooseFolder()}
                        disabled={busy !== null}
                        className={`${buttonClass} bg-[var(--bg-primary)] hover:bg-[var(--bg-tertiary)]`}
                    >
                        <IconFolderOpen size={18} aria-hidden="true" />
                        {t('proxyLayout.chooseFolder')}
                    </button>
                    {root && (
                        <button
                            type="button"
                            onClick={() => {
                                setFailures([]);
                                void scan(root, naming);
                            }}
                            disabled={busy !== null}
                            className={`${buttonClass} bg-[var(--bg-primary)] hover:bg-[var(--bg-tertiary)]`}
                        >
                            <IconRefresh size={18} aria-hidden="true" />
                            {t('proxyLayout.rescan')}
                        </button>
                    )}
                    {root && <code className="text-xs break-all">{root}</code>}
                </div>
                <p className="text-xs text-[var(--text-secondary)]">{t('proxyLayout.scopeNote')}</p>
            </section>

            <div role="status" className="font-bold">
                {busy && t(`proxyLayout.${busy}`)}
            </div>

            {failures.length > 0 && (
                <section className="neo-box p-5 mb-6 bg-[var(--bg-primary)]">
                    <h2 className="font-bold mb-2 text-[var(--status-error-text)]">
                        {t('proxyLayout.failuresTitle', { count: failures.length })}
                    </h2>
                    <ul className="max-h-60 overflow-y-auto font-mono text-xs space-y-1">
                        {failures.slice(0, MAX_VISIBLE_ROWS).map((item) => (
                            <li key={item.path} className="break-all">
                                {item.path}: {item.error}
                            </li>
                        ))}
                    </ul>
                </section>
            )}

            {plan && !busy && (
                <>
                    <section className="neo-box p-5 mb-6 bg-[var(--bg-primary)]">
                        <div className="flex flex-wrap justify-between items-center gap-3 mb-3">
                            <h2 className="font-bold">
                                {plan.moves.length > 0
                                    ? t('proxyLayout.movesTitle', { count: plan.moves.length })
                                    : t('proxyLayout.nothingToMove')}
                            </h2>
                            {plan.moves.length > 0 && (
                                <button
                                    type="button"
                                    onClick={() => setConfirming(true)}
                                    className={`${buttonClass} bg-[var(--accent-warning)] text-black`}
                                >
                                    {t('proxyLayout.apply', { count: plan.moves.length })}
                                </button>
                            )}
                        </div>
                        <p className="text-xs text-[var(--text-secondary)] mb-3">
                            {t('proxyLayout.alreadyOrganized', { count: plan.alreadyOrganized })}
                        </p>
                        <ul className="max-h-96 overflow-y-auto font-mono text-xs">
                            {plan.moves.slice(0, MAX_VISIBLE_ROWS).map((item) => (
                                <li
                                    key={item.from}
                                    className="py-2 border-b border-[var(--border-main)] last:border-0 break-all"
                                >
                                    <div className="text-[var(--text-secondary)]">{item.from}</div>
                                    <div className="flex gap-1">
                                        <IconArrowRight size={14} className="shrink-0" aria-hidden="true" />
                                        {item.to}
                                    </div>
                                </li>
                            ))}
                        </ul>
                        {plan.moves.length > MAX_VISIBLE_ROWS && (
                            <p className="mt-2 text-xs">
                                {t('proxyLayout.moreRows', { count: plan.moves.length - MAX_VISIBLE_ROWS })}
                            </p>
                        )}
                    </section>

                    {plan.skipped.length > 0 && (
                        <section className="neo-box p-5 bg-[var(--bg-primary)]">
                            <h2 className="font-bold mb-3">
                                {t('proxyLayout.skippedTitle', { count: plan.skipped.length })}
                            </h2>
                            <ul className="max-h-72 overflow-y-auto text-xs">
                                {plan.skipped.slice(0, MAX_VISIBLE_ROWS).map((item) => (
                                    <li
                                        key={`${item.reason}:${item.path}`}
                                        className="py-2 border-b border-[var(--border-main)] last:border-0"
                                    >
                                        <div className="font-mono break-all">{item.path}</div>
                                        <div className="text-[var(--text-secondary)]">
                                            {t(`proxyLayout.reason.${item.reason}`)}
                                        </div>
                                    </li>
                                ))}
                            </ul>
                            {plan.skipped.length > MAX_VISIBLE_ROWS && (
                                <p className="mt-2 text-xs">
                                    {t('proxyLayout.moreRows', {
                                        count: plan.skipped.length - MAX_VISIBLE_ROWS,
                                    })}
                                </p>
                            )}
                        </section>
                    )}
                </>
            )}

            <CancelConfirmModal
                opened={confirming}
                title={t('proxyLayout.confirmTitle')}
                message={t('proxyLayout.confirmMessage', { count: plan?.moves.length ?? 0 })}
                confirmLabel={t('proxyLayout.confirmApply')}
                cancelLabel={t('common.cancel')}
                onConfirm={() => void applyPlan()}
                onCancel={() => setConfirming(false)}
            />
        </div>
    );
}

export default ProxyLayoutView;

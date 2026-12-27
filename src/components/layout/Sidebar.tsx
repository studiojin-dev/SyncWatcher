import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useSettings } from '../../hooks/useSettings';
import { useDistribution } from '../../hooks/useDistribution';
import { useAppVersion } from '../../hooks/useAppVersion';
import { lemonSqueezyCheckoutUrl } from '../../config/appLinks';
import { getDistributionPolicy } from '../../utils/distributionPolicy';
import LicenseActivation from '../features/LicenseActivation';
import {
    IconDashboard,
    IconRefresh,
    IconHistory,
    IconCalendarRepeat,
    IconMovie,
    IconSettings,
    IconHelp,
    IconInfoCircle,
} from '@tabler/icons-react';

interface SidebarProps {
    activeTab: string;
    onTabChange: (tab: string) => void;
}

interface NavItem {
    id: string;
    labelKey: string;
    icon: typeof IconDashboard;
}

const navItems: NavItem[] = [
    { id: 'sync-tasks', labelKey: 'nav.syncTasks', icon: IconRefresh },
    { id: 'recurring-schedules', labelKey: 'nav.recurringSchedules', icon: IconCalendarRepeat },
    { id: 'proxy-layout', labelKey: 'nav.proxyLayout', icon: IconMovie },
    { id: 'dashboard', labelKey: 'nav.dashboard', icon: IconDashboard },
    { id: 'activity-log', labelKey: 'nav.activityLog', icon: IconHistory },
    { id: 'settings', labelKey: 'nav.settings', icon: IconSettings },
    { id: 'help', labelKey: 'nav.help', icon: IconHelp },
    { id: 'about', labelKey: 'nav.about', icon: IconInfoCircle },
];

/**
 * Sidebar navigation component
 * "Hard" Neo-Brutalism Redesign
 * - Thick borders
 * - High contrast (Yellow/Black)
 * - Deep shadows
 */
function Sidebar({ activeTab, onTabChange }: SidebarProps) {
    const { t } = useTranslation();
    const { info: distribution, loaded: distributionLoaded } = useDistribution();
    const { settings } = useSettings();
    const appVersion = useAppVersion();
    const isRegistered = settings.isRegistered;
    const [showLicenseModal, setShowLicenseModal] = useState(false);
    const policy = getDistributionPolicy(distribution);
    const canShowExternalCheckout =
        distributionLoaded && policy.supportsExternalCheckout && !!lemonSqueezyCheckoutUrl;

    return (
        <aside className="flex flex-col h-full bg-[var(--bg-primary)] border-r-4 border-[var(--border-main)] overflow-hidden">
            {/* Header Area */}
            <header className="relative min-h-[92px] p-6 pr-12 pb-7 border-b-4 border-[var(--border-main)] bg-[var(--bg-tertiary)] overflow-hidden">
                <div className="relative z-20 flex items-center gap-3 min-w-0">
                    <div className="w-10 h-10 bg-[var(--accent-error)] border-3 border-[var(--border-main)] flex items-center justify-center shadow-[4px_4px_0_0_var(--shadow-color)]">
                        <span className="font-heading font-black text-xl text-white">S</span>
                    </div>
                    <h1 className="text-2xl font-black font-heading tracking-tighter uppercase italic transform -rotate-2">
                        {t('appName')}
                    </h1>
                </div>
                <div className="absolute right-4 bottom-3 z-10 shrink-0 text-black font-black font-heading text-[8px] leading-none tracking-tight">
                    v{appVersion}
                </div>
            </header>

            {/* Nav Items */}
            <nav className="flex-1 p-5 space-y-4 overflow-y-auto">
                {navItems.map((item) => {
                    const Icon = item.icon;
                    const isActive = activeTab === item.id;

                    return (
                        <button
                            key={item.id}
                            className={`
                                group w-full flex items-center gap-4 px-5 py-4
                                font-bold font-heading uppercase text-sm tracking-wider
                                border-3 transition-all duration-100 ease-in-out relative
                                ${isActive
                                    ? 'bg-[var(--accent-warning)] text-black border-[var(--border-main)] shadow-[6px_6px_0_0_var(--shadow-color)] translate-x-[-2px] translate-y-[-2px]'
                                    : 'bg-[var(--bg-primary)] text-[var(--text-secondary)] border-[var(--text-secondary)] hover:border-[var(--border-main)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-secondary)] hover:shadow-[4px_4px_0_0_var(--shadow-color)] hover:translate-x-[-2px] hover:translate-y-[-2px]'
                                }
                            `}
                            onClick={() => onTabChange(item.id)}
                            aria-current={isActive ? 'page' : undefined}
                        >
                            {/* Icon Box */}
                            <div className={`
                                p-1 border-2 transition-colors
                                ${isActive
                                    ? 'bg-black text-[var(--accent-warning)] border-black'
                                    : 'bg-[var(--bg-tertiary)] text-[var(--text-primary)] border-[var(--border-main)] group-hover:bg-[var(--bg-primary)]'
                                }
                            `}>
                                <Icon size={22} stroke={2.5} />
                            </div>

                            <span>{t(item.labelKey)}</span>

                            {/* Active Indicator Arrow */}
                            {isActive && (
                                <div className="absolute right-4 font-black text-xl animate-pulse">
                                    &lt;
                                </div>
                            )}
                        </button>
                    );
                })}
            </nav>

            {/* Footer */}
            <div className="p-4 border-t-4 border-[var(--border-main)] bg-[var(--bg-secondary)] space-y-4">
                {/* Registration Status */}
                <div className="flex flex-col gap-3">
                    {!distributionLoaded ? (
                        <div className="flex flex-col gap-2 p-3 bg-[var(--bg-primary)] border-2 border-[var(--border-main)] shadow-[4px_4px_0_0_var(--shadow-color)]">
                            <div className="flex items-center justify-between">
                                <span className="text-[10px] font-black uppercase tracking-wider text-[var(--text-secondary)]">
                                    {t('common.loading')}
                                </span>
                                <div className="w-2 h-2 rounded-full bg-[var(--text-secondary)] animate-pulse" />
                            </div>
                            <button
                                type="button"
                                disabled
                                className="w-full text-center text-[10px] font-black uppercase tracking-widest bg-[var(--bg-secondary)] text-[var(--text-secondary)] py-2 border-t border-[var(--border-main)] opacity-60"
                            >
                                {t('common.loading')}
                            </button>
                        </div>
                    ) : !isRegistered ? (
                        <div className="flex flex-col gap-2 p-3 bg-[var(--bg-primary)] border-2 border-[var(--border-main)] shadow-[4px_4px_0_0_var(--shadow-color)]">
                            <div className="flex items-center justify-between">
                                <span className="text-[10px] font-black uppercase tracking-wider text-[var(--accent-error-text)]">
                                    {t('about.unregistered')}
                                </span>
                                <div className="w-2 h-2 rounded-full bg-[var(--accent-error)] animate-pulse" />
                            </div>
                            {canShowExternalCheckout ? (
                                <a
                                    href={lemonSqueezyCheckoutUrl}
                                    target="_blank"
                                    rel="noopener noreferrer"
                                    className="w-full text-center text-[10px] font-black uppercase tracking-widest bg-black text-[var(--accent-warning)] py-2 hover:bg-[var(--accent-warning)] hover:text-black transition-all transform hover:-translate-y-1 hover:shadow-[0_4px_0_0_black] active:translate-y-0 active:shadow-none"
                                >
                                    {t('about.purchaseLicense')}
                                </a>
                            ) : (
                                <button
                                    onClick={() => setShowLicenseModal(true)}
                                    className="w-full text-center text-[10px] font-black uppercase tracking-widest bg-black text-[var(--accent-warning)] py-2 hover:bg-[var(--accent-warning)] hover:text-black transition-all transform hover:-translate-y-1 hover:shadow-[0_4px_0_0_black] active:translate-y-0 active:shadow-none"
                                >
                                    {policy.supportsStoreKitPurchase
                                        ? t('license.appStorePurchase')
                                        : t('license.enterLicense')}
                                </button>
                            )}
                            <button
                                onClick={() => setShowLicenseModal(true)}
                                className="w-full text-center text-[10px] font-black uppercase tracking-widest bg-[var(--bg-secondary)] text-[var(--text-primary)] py-2 border-t border-[var(--border-main)] hover:bg-[var(--bg-tertiary)] transition-colors"
                            >
                                {policy.supportsStoreKitRestore
                                    ? t('license.restore')
                                    : t('license.enterLicense')}
                            </button>
                        </div>
                    ) : (
                        <div className="flex flex-col gap-2.5 p-3 bg-[var(--bg-tertiary)] border-2 border-[var(--border-main)] shadow-[4px_4px_0_0_var(--shadow-color)] overflow-hidden">
                            <div className="flex items-center justify-between">
                                <span className="text-[10px] font-black uppercase tracking-wider text-[var(--accent-success-text)]">
                                    {t('about.registered')}
                                </span>
                                <div className="w-2 h-2 rounded-full bg-[var(--accent-success)]" />
                            </div>
                            {policy.supportsStoreKitPurchase ? (
                                <div className="w-full text-center text-[10px] font-black uppercase tracking-widest bg-black text-[var(--accent-warning)] py-2">
                                    {t('license.appStoreSupporterActive')}
                                </div>
                            ) : null}
                            <button
                                onClick={() => setShowLicenseModal(true)}
                                className="w-full text-center text-[10px] font-black uppercase tracking-widest bg-[var(--bg-secondary)] text-[var(--text-primary)] py-2 border-t border-[var(--border-main)] hover:bg-[var(--bg-primary)] transition-colors"
                            >
                                {policy.supportsStoreKitRestore
                                    ? t('license.appStoreSupporterActive')
                                    : t('license.manage')}
                            </button>
                        </div>
                    )}
                </div>

            </div>
            <LicenseActivation
                open={showLicenseModal}
                onClose={() => setShowLicenseModal(false)}
            />
        </aside>
    );
}

export default Sidebar;

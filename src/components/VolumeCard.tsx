import { useTranslation } from 'react-i18next';
import { IconDeviceDesktop, IconUsb } from '@tabler/icons-react';
import { useSettings } from '../hooks/useSettings';
import { formatBytes } from '../utils/formatBytes';

interface VolumeInfo {
    name: string;
    mount_point: string;
    total_bytes: number | null;
    available_bytes: number | null;
    is_network: boolean;
    is_removable: boolean;
    volume_uuid?: string;
    disk_uuid?: string;
}

interface VolumeCardProps {
    volume: VolumeInfo;
}

/**
 * Volume Card component - Ghost glass aesthetic
 * Shows volume name, mount point, used/free/total space
 */
function VolumeCard({ volume }: VolumeCardProps) {
    const { t } = useTranslation();
    const { settings } = useSettings();
    const hasCapacity = typeof volume.total_bytes === 'number'
        && typeof volume.available_bytes === 'number';
    const totalBytes = volume.total_bytes ?? 0;
    const availableBytes = volume.available_bytes ?? 0;
    const usedBytes = totalBytes - availableBytes;
    const usagePercent = hasCapacity && totalBytes > 0
        ? Math.round((usedBytes / totalBytes) * 100)
        : 0;
    const unavailableLabel = volume.is_network
        ? t('dashboard.networkCapacityUnavailable', 'N/A - 네트워크 연결')
        : t('dashboard.capacityUnavailable', 'N/A');

    const usageLabel = t('dashboard.usageLabel', { name: volume.name || volume.mount_point, defaultValue: '{{name}} storage used' });

    return (
        <div className="neo-box p-5 hover:translate-x-[-2px] hover:translate-y-[-2px] hover:shadow-[6px_6px_0_0_var(--shadow-color)] transition-all">
            <div className="flex items-center gap-4 mb-4 pb-4 border-b-2 border-dashed border-[var(--border-main)]">
                {volume.is_removable ? (
                    <div className="p-2 bg-[var(--color-bg-tertiary)] border-2 border-[var(--border-main)]">
                        <IconUsb size={24} stroke={2} className="text-[var(--text-primary)]" aria-hidden="true" />
                    </div>
                ) : (
                    <div className="p-2 bg-[var(--bg-secondary)] border-2 border-[var(--border-main)]">
                        <IconDeviceDesktop size={24} stroke={2} className="text-[var(--text-primary)]" aria-hidden="true" />
                    </div>
                )}
                <div>
                    <h3 className="text-lg font-bold font-heading uppercase tracking-tight">
                        {volume.name || 'Unknown'}
                    </h3>
                    <p className="text-[var(--text-secondary)] text-xs font-mono">
                        {volume.mount_point}
                    </p>
                </div>
            </div>

            {/* Progress Bar (Neo) */}
            <div
                // meter 는 aria-valuenow 가 필수라, 용량을 모를 때는 설명만 있는 이미지로 노출한다.
                role={hasCapacity ? 'meter' : 'img'}
                aria-label={hasCapacity ? usageLabel : `${usageLabel}: ${unavailableLabel}`}
                aria-valuemin={hasCapacity ? 0 : undefined}
                aria-valuemax={hasCapacity ? 100 : undefined}
                aria-valuenow={hasCapacity ? usagePercent : undefined}
                aria-valuetext={hasCapacity ? `${usagePercent}%` : undefined}
                className={`relative h-6 w-full bg-[var(--bg-secondary)] border-2 border-[var(--border-main)] mb-3 ${hasCapacity ? '' : 'opacity-40'}`}
            >
                <div
                    className="h-full bg-[var(--accent-main)] border-r-2 border-[var(--border-main)] relative overflow-hidden"
                    style={{ width: `${usagePercent}%` }}
                >
                    {/* Striped pattern overlay */}
                    <div className="absolute inset-0 opacity-20 bg-[linear-gradient(45deg,#000_25%,transparent_25%,transparent_50%,#000_50%,#000_75%,transparent_75%,transparent)] bg-[length:10px_10px]" />
                </div>
            </div>

            {hasCapacity ? (
                <div className="flex flex-wrap items-center gap-2 font-mono text-xs font-bold">
                    <span className="bg-[var(--accent-main)] text-white px-2 py-1 border-2 border-[var(--border-main)] shadow-[2px_2px_0_0_#000]">
                        {formatBytes(usedBytes, settings.dataUnitSystem)} USED
                    </span>
                    <span className="bg-[var(--accent-success)] text-black px-2 py-1 border-2 border-[var(--border-main)] shadow-[2px_2px_0_0_#000]">
                        {formatBytes(availableBytes, settings.dataUnitSystem)} FREE
                    </span>
                    <span className="text-[var(--text-secondary)]">
                        / {formatBytes(totalBytes, settings.dataUnitSystem)}
                    </span>
                </div>
            ) : (
                <div className="font-mono text-xs font-bold">
                    <span className="bg-[var(--bg-secondary)] text-[var(--text-secondary)] px-2 py-1 border-2 border-[var(--border-main)] inline-block">
                        {unavailableLabel}
                    </span>
                </div>
            )}
        </div>
    );
}

export default VolumeCard;

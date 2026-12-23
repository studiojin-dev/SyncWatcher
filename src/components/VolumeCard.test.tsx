import { describe, expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import VolumeCard from './VolumeCard';

vi.mock('react-i18next', () => ({
  useTranslation: vi.fn(() => ({
    t: vi.fn((key: string, fallback?: string) => {
      const translations: Record<string, string> = {
        'dashboard.networkCapacityUnavailable': 'N/A - 네트워크 연결',
      };
      return translations[key] ?? fallback ?? key;
    }),
  })),
}));

vi.mock('../hooks/useSettings', () => ({
  useSettings: () => ({
    settings: {
      dataUnitSystem: 'binary',
    },
  }),
}));

describe('VolumeCard', () => {
  it('renders used, free and total capacity for local volume', () => {
    render(
      <VolumeCard
        volume={{
          name: 'USB',
          mount_point: '/Volumes/USB',
          total_bytes: 100 * 1024 * 1024,
          available_bytes: 40 * 1024 * 1024,
          is_network: false,
          is_removable: true,
        }}
      />
    );

    expect(screen.getByText('/Volumes/USB')).toBeInTheDocument();
    expect(screen.getByText(/60 MiB USED/)).toBeInTheDocument();
    expect(screen.getByText(/FREE/)).toBeInTheDocument();
    expect(screen.getByText(/\/ 100 MiB/)).toBeInTheDocument();
  });

  it('renders network N/A label when capacity is unavailable', () => {
    render(
      <VolumeCard
        volume={{
          name: 'NAS',
          mount_point: '/Volumes/NAS',
          total_bytes: null,
          available_bytes: null,
          is_network: true,
          is_removable: false,
        }}
      />
    );

    expect(screen.getByText('/Volumes/NAS')).toBeInTheDocument();
    expect(screen.getByText('N/A - 네트워크 연결')).toBeInTheDocument();
  });
  it('exposes disk usage as a meter with a percentage', () => {
    render(
      <VolumeCard
        volume={{
          name: 'USB',
          mount_point: '/Volumes/USB',
          total_bytes: 200,
          available_bytes: 50,
          is_network: false,
          is_removable: true,
        }}
      />
    );

    const meter = screen.getByRole('meter');
    expect(meter).toHaveAttribute('aria-valuenow', '75');
    expect(meter).toHaveAttribute('aria-valuetext', '75%');
  });

  it('describes an unknown capacity in words instead of an empty meter', () => {
    render(
      <VolumeCard
        volume={{
          name: 'NAS',
          mount_point: '/Volumes/NAS',
          total_bytes: null,
          available_bytes: null,
          is_network: true,
          is_removable: false,
        }}
      />
    );

    expect(screen.queryByRole('meter')).not.toBeInTheDocument();
    const usage = screen.getByRole('img', { name: /N\/A - 네트워크 연결$/ });
    expect(usage).not.toHaveAttribute('aria-valuenow');
    expect(usage).not.toHaveAttribute('aria-valuemax');
  });
});

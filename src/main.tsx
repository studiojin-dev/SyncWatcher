import { StrictMode, Suspense, lazy } from 'react';
import ReactDOM from 'react-dom/client';
import { MantineProvider, createTheme } from '@mantine/core';
import '@mantine/core/styles.css';
import './styles/design-system.css';
import './index.css';
import './i18n';
import { MotionConfig } from 'framer-motion';
import InitialBootOverlay from './components/ui/InitialBootOverlay';

const App = lazy(() => import('./App'));

const comboboxContrastStyles = {
  dropdown: {
    backgroundColor: 'var(--bg-primary)',
    color: 'var(--text-primary)',
  },
  options: {
    backgroundColor: 'var(--bg-primary)',
    color: 'var(--text-primary)',
  },
  option: {
    color: 'var(--text-primary)',
    backgroundColor: 'var(--bg-primary)',
    '&:hover:not([data-combobox-selected], [data-combobox-disabled])': {
      backgroundColor: 'var(--bg-tertiary)',
    },
    '&[data-combobox-selected]': {
      backgroundColor: 'var(--accent-main)',
      color: '#ffffff',
    },
    '&[data-combobox-disabled]': {
      color: 'var(--text-secondary)',
      backgroundColor: 'var(--bg-primary)',
      opacity: 0.6,
    },
  },
  empty: {
    color: 'var(--text-secondary)',
  },
};

// Mantine theme customization to match design system
const theme = createTheme({
  fontFamily: 'Pretendard Variable, Pretendard, Inter, -apple-system, BlinkMacSystemFont, Segoe UI, Roboto, sans-serif',
  fontFamilyMonospace: 'JetBrains Mono, SF Mono, Cascadia Code, Consolas, monospace',
  primaryColor: 'gray',
  defaultRadius: 'sm',
  components: {
    Select: {
      styles: {
        input: {
          fontSize: '11px',
        },
        ...comboboxContrastStyles,
      },
    },
    MultiSelect: {
      styles: {
        ...comboboxContrastStyles,
      },
    },
    Switch: {
      styles: {
        track: {
          cursor: 'pointer',
        },
      },
    },
  },
});

ReactDOM.createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <MantineProvider theme={theme}>
      {/* reducedMotion="user": 시스템의 '동작 줄이기' 설정 시 이동/크기 애니메이션을 끈다. */}
      <MotionConfig reducedMotion="user">
        <Suspense fallback={<InitialBootOverlay />}>
          <App />
        </Suspense>
      </MotionConfig>
    </MantineProvider>
  </StrictMode>,
);

import { FocusTrap } from '@mantine/core';
import { useEffect, type KeyboardEvent, type ReactNode } from 'react';

interface DialogSurfaceProps {
  children: ReactNode;
  /** id of the element that titles the dialog */
  labelledBy: string;
  /** id of the element that describes the dialog */
  describedBy?: string;
  /** Use "alertdialog" for confirmations that interrupt the user. */
  role?: 'dialog' | 'alertdialog';
  className?: string;
  busy?: boolean;
  /** Called on Escape. Omit when the dialog must be answered explicitly. */
  onEscape?: () => void;
}

const TABBABLE_SELECTOR = [
  'a[href]',
  'button:not([disabled])',
  'input:not([disabled]):not([type="hidden"])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  '[tabindex]:not([tabindex="-1"])',
].join(',');

/**
 * 모달 패널의 공통 접근성 처리.
 * - role/aria-modal/aria-labelledby 로 보조기술에 대화상자임을 알린다.
 * - 열려 있는 동안 Tab 포커스를 패널 안에 가둔다.
 * - 처음 포커스는 보이지 않는 시작 지점에 둔다. 첫 버튼(위험한 동작일 수 있음)이나
 *   포커스만으로 열리는 툴팁에 자동으로 포커스가 가지 않게 하기 위해서다.
 * - 닫히면 열기 전에 포커스가 있던 요소로 되돌린다.
 */
export default function DialogSurface({
  children,
  labelledBy,
  describedBy,
  role = 'dialog',
  className,
  busy,
  onEscape,
}: DialogSurfaceProps) {
  useEffect(() => {
    const previouslyFocused = document.activeElement;
    return () => {
      if (previouslyFocused instanceof HTMLElement && previouslyFocused.isConnected) {
        previouslyFocused.focus();
      }
    };
  }, []);

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    // 시작 지점은 Tab 순서에 없어서 FocusTrap 이 Shift+Tab 을 잡지 못한다.
    // 여기서 직접 마지막 컨트롤로 보내 포커스가 대화상자 밖으로 나가지 않게 한다.
    if (
      event.key === 'Tab' &&
      event.shiftKey &&
      event.target instanceof HTMLElement &&
      event.target.hasAttribute('data-dialog-initial-focus')
    ) {
      const tabbable = event.currentTarget.querySelectorAll<HTMLElement>(TABBABLE_SELECTOR);
      event.preventDefault();
      tabbable[tabbable.length - 1]?.focus();
      return;
    }

    if (event.key === 'Escape' && onEscape && !event.defaultPrevented) {
      event.stopPropagation();
      onEscape();
    }
  };

  return (
    <FocusTrap active>
      <div
        role={role}
        aria-modal="true"
        aria-labelledby={labelledBy}
        aria-describedby={describedBy}
        aria-busy={busy || undefined}
        tabIndex={-1}
        onKeyDown={handleKeyDown}
        className={className}
      >
        {/* FocusTrap 은 data-autofocus 요소에 먼저 포커스를 준다. */}
        <span
          tabIndex={-1}
          data-autofocus
          data-dialog-initial-focus
          style={{
            position: 'absolute',
            width: 1,
            height: 1,
            overflow: 'hidden',
            clipPath: 'inset(50%)',
            whiteSpace: 'nowrap',
            outline: 'none',
          }}
        />
        {children}
      </div>
    </FocusTrap>
  );
}

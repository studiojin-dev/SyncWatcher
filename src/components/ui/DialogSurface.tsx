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

/**
 * 모달 패널의 공통 접근성 처리.
 * - role/aria-modal/aria-labelledby 로 보조기술에 대화상자임을 알린다.
 * - 열려 있는 동안 Tab 포커스를 패널 안에 가둔다.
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
        {children}
      </div>
    </FocusTrap>
  );
}

import { FocusTrap } from '@mantine/core';
import { useEffect, useRef, type KeyboardEvent, type ReactNode } from 'react';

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

const INITIAL_FOCUS_SELECTOR = '[data-dialog-initial-focus]';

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
  // FocusTrap 이 자식의 ref 를 자기 것으로 바꾸므로, 패널은 시작 지점의 부모로 찾는다.
  const initialFocusRef = useRef<HTMLSpanElement>(null);

  useEffect(() => {
    const previouslyFocused = document.activeElement;
    return () => {
      if (
        previouslyFocused instanceof HTMLElement &&
        previouslyFocused.isConnected &&
        previouslyFocused !== document.body
      ) {
        previouslyFocused.focus();
        return;
      }
      // 돌아갈 곳이 없는데 다른 대화상자가 아직 열려 있으면 그쪽으로 포커스를 넘긴다.
      const remaining = document.querySelectorAll<HTMLElement>(INITIAL_FOCUS_SELECTOR);
      remaining[remaining.length - 1]?.focus();
    };
  }, []);

  // FocusTrap 은 포커스가 대화상자 안에 있을 때의 Tab 만 막는다. 배경을 클릭해 포커스가
  // body 로 빠진 뒤의 Tab/Shift+Tab 은 뒤 화면으로 나가므로, 밖에 닿은 포커스를 되돌린다.
  useEffect(() => {
    const handleFocusIn = (event: FocusEvent) => {
      const surface = initialFocusRef.current?.parentElement;
      const target = event.target;
      if (!surface || !(target instanceof Element) || surface.contains(target)) {
        return;
      }
      // 겹쳐 열린 다른 대화상자나 포털(드롭다운 등)의 포커스는 건드리지 않는다.
      if (target.closest('[role="dialog"], [role="alertdialog"], [data-portal]')) {
        return;
      }
      initialFocusRef.current?.focus();
    };
    document.addEventListener('focusin', handleFocusIn);
    return () => document.removeEventListener('focusin', handleFocusIn);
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
          ref={initialFocusRef}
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

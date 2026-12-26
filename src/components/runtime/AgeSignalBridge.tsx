import { invoke } from '@tauri-apps/api/core';
import { useEffect, useRef } from 'react';

type AgeSignalOutcome = 'finished' | 'retryLater';

interface AgeSignalBridgeProps {
  /** 시작이 끝나고 다른 안내 창이 없을 때만 true */
  enabled: boolean;
}

/**
 * 법이 요구하는 사용자에게 연령대를 요청하도록 백엔드에 알린다 (ADR-20261226-0043-AGE).
 * 판단과 "설치당 한 번"은 백엔드가 맡고, 연령대는 여기로 넘어오지 않는다.
 * 창이 숨겨진 채 시작했으면 창이 앞으로 나올 때 다시 시도한다.
 */
export default function AgeSignalBridge({ enabled }: AgeSignalBridgeProps) {
  const finishedRef = useRef(false);
  const inFlightRef = useRef(false);

  useEffect(() => {
    if (!enabled) {
      return;
    }

    const request = async () => {
      if (finishedRef.current || inFlightRef.current) {
        return;
      }

      inFlightRef.current = true;
      try {
        const outcome = await invoke<AgeSignalOutcome>('request_age_signal');
        finishedRef.current = outcome !== 'retryLater';
      } catch (error) {
        // 실패해도 앱은 그대로 동작한다. 다음 실행 때 다시 요청한다.
        finishedRef.current = true;
        console.error('Failed to request the age signal:', error);
      } finally {
        inFlightRef.current = false;
      }
    };

    const handleFocus = () => {
      void request();
    };

    void request();
    window.addEventListener('focus', handleFocus);
    return () => window.removeEventListener('focus', handleFocus);
  }, [enabled]);

  return null;
}

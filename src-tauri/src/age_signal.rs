//! 연령 신호 요청 (캘리포니아 AB 1043·AB 1856). 배경과 판단은 ADR-20261226-0043-AGE.
//!
//! 광고·추적·분석이 없고 모든 기능이 전체 이용가라 나이에 따라 달라지는 것이 없다.
//! 그래서 받은 연령대는 네이티브 브리지에서 버리고, 요청을 마쳤다는 빈 파일만 남긴다.
//! 앱의 다른 부분은 이 결과를 기다리지 않는다.

use std::path::Path;
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::apple_bridge::{self, AgeSignalFacts, AgeSignalRequestStatus};
use crate::config_store;
use crate::distribution::{detect_distribution_channel, DistributionChannel};

const MARKER_FILE_NAME: &str = "age-signal-requested";
/// 캘리포니아 법의 요청 의무가 시작되는 때 (2027-01-01T00:00:00-08:00)
const CALIFORNIA_START_UNIX: i64 = 1_798_790_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AgeSignalOutcome {
    /// 이번 실행에서 더 할 일이 없다.
    Finished,
    /// 창이 아직 준비되지 않았다. 창이 앞으로 나오면 다시 부른다.
    RetryLater,
}

/// 앱 실행 한 번 동안의 상태. 값이 true면 이번 실행에서는 더 묻지 않는다.
#[derive(Debug, Default)]
pub struct AgeSignalSession {
    done: Mutex<bool>,
}

/// macOS에서는 `isEligibleForAgeFeatures`가 늘 false라 시스템 답만으로는 대상을 알 수 없다.
/// 주(州)를 알 방법이 없으므로 미국 App Store와 태평양 시간대로 어림한다. 위치 권한은 쓰지 않는다.
fn is_required(facts: &AgeSignalFacts, now: DateTime<Utc>) -> bool {
    if !facts.supported {
        return false;
    }
    facts.system_requires
        || (now.timestamp() >= CALIFORNIA_START_UNIX
            && facts.storefront.as_deref() == Some("USA")
            && facts.time_zone == "America/Los_Angeles")
}

fn ask_if_needed(
    session: &AgeSignalSession,
    marker: &Path,
    now: DateTime<Utc>,
    read_facts: impl FnOnce() -> Result<AgeSignalFacts, String>,
    request: impl FnOnce() -> Result<AgeSignalRequestStatus, String>,
) -> AgeSignalOutcome {
    // 요청 창이 떠 있는 동안 겹쳐 들어온 호출은 기다리지 않고 돌려보낸다.
    let Ok(mut done) = session.done.try_lock() else {
        return AgeSignalOutcome::RetryLater;
    };
    if *done {
        return AgeSignalOutcome::Finished;
    }

    let should_request = !marker.exists()
        && match read_facts() {
            Ok(facts) => is_required(&facts, now),
            Err(error) => {
                eprintln!("[AgeSignal] Failed to read age signal facts: {error}");
                false
            }
        };

    if should_request {
        match request() {
            Ok(AgeSignalRequestStatus::NotReady) => return AgeSignalOutcome::RetryLater,
            Ok(AgeSignalRequestStatus::Answered) => {
                if let Err(error) = write_marker(marker) {
                    eprintln!("[AgeSignal] Failed to record the request: {error}");
                }
            }
            // 답을 받지 못했으면 다음 실행 때 다시 요청한다.
            Ok(AgeSignalRequestStatus::Failed) => {
                eprintln!("[AgeSignal] The age range request did not complete");
            }
            Err(error) => eprintln!("[AgeSignal] The age range request failed: {error}"),
        }
    }

    *done = true;
    AgeSignalOutcome::Finished
}

fn write_marker(marker: &Path) -> std::io::Result<()> {
    if let Some(parent) = marker.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(marker, [])
}

pub async fn request_for_app(app: tauri::AppHandle) -> Result<AgeSignalOutcome, String> {
    // GitHub 빌드에는 Declared Age Range 권한이 없어 시스템이 요청을 받아 주지 않는다 (ADR 0043).
    if detect_distribution_channel(Some(&app)) != DistributionChannel::AppStore {
        return Ok(AgeSignalOutcome::Finished);
    }

    let marker = config_store::app_support_dir_for_app(&app)
        .map_err(crate::config_store_error_to_string)?
        .join(MARKER_FILE_NAME);

    // 사용자가 답할 때까지 기다리므로 비동기 워커를 막지 않는다.
    tauri::async_runtime::spawn_blocking(move || {
        use tauri::Manager as _;
        ask_if_needed(
            &app.state::<AgeSignalSession>(),
            &marker,
            Utc::now(),
            apple_bridge::read_age_signal_facts,
            apple_bridge::request_age_range,
        )
    })
    .await
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn at(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .expect("valid date")
            .with_timezone(&Utc)
    }

    fn start() -> DateTime<Utc> {
        at("2027-01-01T00:00:00-08:00")
    }

    fn california() -> AgeSignalFacts {
        AgeSignalFacts {
            supported: true,
            system_requires: false,
            storefront: Some("USA".to_string()),
            time_zone: "America/Los_Angeles".to_string(),
        }
    }

    #[test]
    fn california_estimate_needs_date_storefront_and_time_zone() {
        assert!(is_required(&california(), start()));
        assert!(!is_required(&california(), at("2026-12-31T23:59:59-08:00")));

        let mut other_store = california();
        other_store.storefront = Some("KOR".to_string());
        assert!(!is_required(&other_store, start()));

        let mut unknown_store = california();
        unknown_store.storefront = None;
        assert!(!is_required(&unknown_store, start()));

        let mut other_zone = california();
        other_zone.time_zone = "America/New_York".to_string();
        assert!(!is_required(&other_zone, start()));
    }

    #[test]
    fn system_requirement_wins_but_old_macos_never_requests() {
        let mut facts = AgeSignalFacts {
            supported: true,
            system_requires: true,
            storefront: Some("KOR".to_string()),
            time_zone: "Asia/Seoul".to_string(),
        };
        assert!(is_required(&facts, at("2026-06-01T00:00:00Z")));

        facts.supported = false;
        assert!(!is_required(&facts, start()));

        let mut old_mac = california();
        old_mac.supported = false;
        assert!(!is_required(&old_mac, start()));
    }

    struct Harness {
        dir: tempfile::TempDir,
        requests: Cell<u32>,
    }

    impl Harness {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().expect("temp dir"),
                requests: Cell::new(0),
            }
        }

        fn marker(&self) -> std::path::PathBuf {
            self.dir.path().join("support").join(MARKER_FILE_NAME)
        }

        fn ask(
            &self,
            session: &AgeSignalSession,
            facts: Result<AgeSignalFacts, String>,
            answer: Result<AgeSignalRequestStatus, String>,
        ) -> AgeSignalOutcome {
            ask_if_needed(
                session,
                &self.marker(),
                start(),
                || facts,
                || {
                    self.requests.set(self.requests.get() + 1);
                    answer
                },
            )
        }
    }

    #[test]
    fn answered_request_happens_once_per_install_and_stores_no_value() {
        let harness = Harness::new();
        let session = AgeSignalSession::default();
        for _ in 0..2 {
            assert_eq!(
                harness.ask(
                    &session,
                    Ok(california()),
                    Ok(AgeSignalRequestStatus::Answered)
                ),
                AgeSignalOutcome::Finished
            );
        }
        // 다음 실행
        harness.ask(
            &AgeSignalSession::default(),
            Ok(california()),
            Ok(AgeSignalRequestStatus::Answered),
        );
        assert_eq!(harness.requests.get(), 1);
        assert!(std::fs::read(harness.marker()).expect("marker").is_empty());
    }

    #[test]
    fn failed_request_retries_on_next_launch_only() {
        for failure in [
            Ok(AgeSignalRequestStatus::Failed),
            Err("bridge".to_string()),
        ] {
            let harness = Harness::new();
            let session = AgeSignalSession::default();
            harness.ask(&session, Ok(california()), failure.clone());
            harness.ask(&session, Ok(california()), failure);
            assert_eq!(harness.requests.get(), 1);
            assert!(!harness.marker().exists());

            harness.ask(
                &AgeSignalSession::default(),
                Ok(california()),
                Ok(AgeSignalRequestStatus::Answered),
            );
            assert_eq!(harness.requests.get(), 2);
            assert!(harness.marker().exists());
        }
    }

    #[test]
    fn window_not_ready_retries_in_the_same_launch() {
        let harness = Harness::new();
        let session = AgeSignalSession::default();
        assert_eq!(
            harness.ask(
                &session,
                Ok(california()),
                Ok(AgeSignalRequestStatus::NotReady)
            ),
            AgeSignalOutcome::RetryLater
        );
        assert!(!harness.marker().exists());
        assert_eq!(
            harness.ask(
                &session,
                Ok(california()),
                Ok(AgeSignalRequestStatus::Answered)
            ),
            AgeSignalOutcome::Finished
        );
        assert!(harness.marker().exists());
    }

    #[test]
    fn not_required_or_unknown_never_requests() {
        let mut korea = california();
        korea.storefront = Some("KOR".to_string());
        for facts in [Ok(korea), Err("unavailable".to_string())] {
            let harness = Harness::new();
            assert_eq!(
                harness.ask(
                    &AgeSignalSession::default(),
                    facts,
                    Ok(AgeSignalRequestStatus::Answered)
                ),
                AgeSignalOutcome::Finished
            );
            assert_eq!(harness.requests.get(), 0);
            assert!(!harness.marker().exists());
        }
    }

    #[test]
    fn overlapping_call_does_not_request_again() {
        let harness = Harness::new();
        let session = AgeSignalSession::default();
        let _asking = session.done.lock().expect("lock");
        assert_eq!(
            harness.ask(
                &session,
                Ok(california()),
                Ok(AgeSignalRequestStatus::Answered)
            ),
            AgeSignalOutcome::RetryLater
        );
        assert_eq!(harness.requests.get(), 0);
    }
}

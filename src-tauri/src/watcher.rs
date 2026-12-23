//! 파일 시스템 감시 관리 모듈
//!
//! 여러 Sync Task의 watcher를 관리하고, 변경 감지 시 자동 동기화를 트리거합니다.

use anyhow::Result;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// 단일 Task의 Watcher 정보
pub struct TaskWatcher {
    pub task_id: String,
    pub source_path: PathBuf,
    /// 함께 감시하는 추가 소스 경로들 (ADR-0039).
    pub extra_paths: Vec<PathBuf>,
    _watcher: RecommendedWatcher,
    cancellation_token: CancellationToken,
    _debounce_thread_handle: Option<thread::JoinHandle<()>>,
}

/// 여러 Task의 Watcher를 관리하는 매니저
pub struct WatcherManager {
    watchers: HashMap<String, TaskWatcher>,
}

impl Default for WatcherManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WatcherManager {
    pub fn new() -> Self {
        Self {
            watchers: HashMap::new(),
        }
    }

    /// 특정 Task에 대한 파일 시스템 감시를 시작합니다.
    pub fn start_watching<F>(
        &mut self,
        task_id: String,
        source_path: PathBuf,
        on_change: F,
    ) -> Result<()>
    where
        F: Fn(Event) + Send + 'static,
    {
        self.start_watching_paths(task_id, source_path, Vec::new(), on_change)
    }

    /// 기본 소스와 추가 소스들을 한 Task의 감시로 묶는다. 이벤트는 하나의 디바운스로 합쳐진다.
    pub fn start_watching_paths<F>(
        &mut self,
        task_id: String,
        source_path: PathBuf,
        extra_paths: Vec<PathBuf>,
        on_change: F,
    ) -> Result<()>
    where
        F: Fn(Event) + Send + 'static,
    {
        // 이미 감시 중이면 중지 후 재시작
        if self.watchers.contains_key(&task_id) {
            self.stop_watching(&task_id)?;
        }

        let cancellation_token = CancellationToken::new();
        let token_clone = cancellation_token.clone();

        // Use bounded channel (100 message buffer) to prevent memory exhaustion
        let (tx, rx) = std::sync::mpsc::sync_channel(100);
        let tx = std::sync::Arc::new(std::sync::Mutex::new(tx));

        let mut watcher =
            notify::recommended_watcher(move |res: std::result::Result<Event, notify::Error>| {
                if let Ok(event) = res {
                    // 실제 파일 변경 이벤트만 처리
                    match event.kind {
                        EventKind::Any
                        | EventKind::Create(_)
                        | EventKind::Modify(_)
                        | EventKind::Remove(_) => {
                            // Use try_send for backpressure handling
                            if let Ok(tx) = tx.lock() {
                                if tx.try_send(event).is_err() {
                                    // Channel full - log and skip (backpressure)
                                    // In production, you might want to log this
                                }
                            }
                        }
                        _ => {}
                    }
                }
            })?;

        watcher.watch(&source_path, RecursiveMode::Recursive)?;
        for extra_path in &extra_paths {
            watcher.watch(extra_path, RecursiveMode::Recursive)?;
        }

        // 디바운싱 처리를 위한 스레드 생성 (with cancellation support & panic handling)
        let thread_handle = std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_debounce_loop(rx, Duration::from_millis(500), token_clone, on_change);
            }));

            if let Err(e) = result {
                // Log panic details to stderr as we can't easily access LogManager here
                let msg = if let Some(s) = e.downcast_ref::<&str>() {
                    format!("Watcher thread panicked: {}", s)
                } else if let Some(s) = e.downcast_ref::<String>() {
                    format!("Watcher thread panicked: {}", s)
                } else {
                    "Watcher thread panicked with unknown error".to_string()
                };
                eprintln!("[Critical] {}", msg);
            }
        });

        self.watchers.insert(
            task_id.clone(),
            TaskWatcher {
                task_id,
                source_path,
                extra_paths,
                _watcher: watcher,
                cancellation_token,
                _debounce_thread_handle: Some(thread_handle),
            },
        );

        Ok(())
    }

    /// 특정 Task의 파일 시스템 감시를 중지합니다.
    pub fn stop_watching(&mut self, task_id: &str) -> Result<()> {
        if let Some(mut watcher) = self.watchers.remove(task_id) {
            // Cancel the debouncing thread
            watcher.cancellation_token.cancel();

            // Wait for thread to finish (non-blocking, thread will exit on its own)
            // The cancellation token ensures the thread will exit quickly
            let _ = watcher._debounce_thread_handle.take();
        }
        Ok(())
    }

    /// 감시 중인 Task 목록을 반환합니다.
    pub fn get_watching_tasks(&self) -> Vec<String> {
        self.watchers.keys().cloned().collect()
    }

    /// 감시 중인 Task별 source path 스냅샷을 반환합니다.
    pub fn get_watching_task_sources(&self) -> HashMap<String, String> {
        self.watchers
            .iter()
            .map(|(task_id, watcher)| {
                (
                    task_id.clone(),
                    watcher.source_path.to_string_lossy().to_string(),
                )
            })
            .collect()
    }

    /// 감시 중인 Task별 추가 소스 경로 스냅샷을 반환합니다.
    pub fn get_watching_task_extra_paths(&self) -> HashMap<String, Vec<String>> {
        self.watchers
            .iter()
            .map(|(task_id, watcher)| {
                (
                    task_id.clone(),
                    watcher
                        .extra_paths
                        .iter()
                        .map(|path| path.to_string_lossy().to_string())
                        .collect(),
                )
            })
            .collect()
    }

    /// 특정 Task가 감시 중인지 확인합니다.
    pub fn is_watching(&self, task_id: &str) -> bool {
        self.watchers.contains_key(task_id)
    }

    /// 모든 감시를 중지합니다.
    pub fn stop_all(&mut self) {
        self.watchers.clear();
    }
}

impl Drop for TaskWatcher {
    fn drop(&mut self) {
        // Cancel the debouncing thread when watcher is dropped
        self.cancellation_token.cancel();
        // Don't wait in Drop (can deadlock), just cancel
        // Thread will exit on its own
    }
}

impl Drop for WatcherManager {
    fn drop(&mut self) {
        // Stop all watchers when manager is dropped
        self.stop_all();
    }
}

fn run_debounce_loop<F>(
    rx: std::sync::mpsc::Receiver<Event>,
    debounce_time: Duration,
    cancellation_token: CancellationToken,
    on_change: F,
) where
    F: Fn(Event),
{
    let mut paths = std::collections::HashSet::new();

    loop {
        // Check for cancellation
        if cancellation_token.is_cancelled() {
            break;
        }

        // 첫 이벤트 대기
        let first_event = match rx.recv_timeout(debounce_time) {
            Ok(e) => e,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue, // No events, check cancellation again
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break, // 채널 닫힘
        };

        // 첫 이벤트 처리
        for path in first_event.paths {
            paths.insert(path);
        }
        let mut kind = first_event.kind;

        // 디바운싱 루프: 추가 이벤트 수집
        loop {
            // Check for cancellation between events
            if cancellation_token.is_cancelled() {
                return;
            }

            match rx.recv_timeout(debounce_time) {
                Ok(event) => {
                    for path in event.paths {
                        paths.insert(path);
                    }
                    // 이벤트 종류 업데이트 (단순화: 마지막 이벤트 기준)
                    // 실제로는 Create/Remove 등이 섞일 수 있으나,
                    // 동기화 트리거 목적상 '변경됨' 사실이 중요함.
                    kind = event.kind;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    // 타임아웃: 수집된 이벤트 처리 및 루프 종료
                    // 대기 중에 감시가 멈췄으면 모아 둔 이벤트를 전달하지 않는다.
                    if cancellation_token.is_cancelled() {
                        return;
                    }
                    if !paths.is_empty() {
                        let collected_paths: Vec<PathBuf> = paths.drain().collect();
                        let synthetic_event = Event {
                            kind, // 마지막 이벤트 종류 사용
                            paths: collected_paths,
                            attrs: Default::default(),
                        };
                        on_change(synthetic_event);
                    }
                    break; // 안쪽 루프 탈출, 다시 첫 이벤트 대기
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return, // 스레드 종료
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn test_watcher_debouncing() {
        let (input_tx, input_rx) = mpsc::channel();
        let (output_tx, output_rx) = mpsc::channel();
        let cancellation_token = CancellationToken::new();
        let token_clone = cancellation_token.clone();

        let handle = std::thread::spawn(move || {
            run_debounce_loop(
                input_rx,
                Duration::from_millis(100),
                token_clone,
                move |event| {
                    output_tx.send(event).unwrap();
                },
            );
        });

        for i in 0..5 {
            let event = Event {
                kind: EventKind::Modify(notify::event::ModifyKind::Any),
                paths: vec![PathBuf::from(format!("/tmp/debounce_{i}.txt"))],
                attrs: Default::default(),
            };
            input_tx.send(event).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }

        let event = output_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("Should receive debounced event");

        assert_eq!(event.paths.len(), 5);
        assert!(
            output_rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "Should not receive more events"
        );

        cancellation_token.cancel();
        drop(input_tx);
        handle.join().unwrap();
    }

    #[test]
    fn test_watcher_manager_creation() {
        let manager = WatcherManager::new();
        assert!(manager.get_watching_tasks().is_empty());
    }

    #[test]
    fn test_start_stop_watching() {
        let mut manager = WatcherManager::new();
        let temp = tempfile::tempdir().unwrap();

        let result =
            manager.start_watching("test-task".to_string(), temp.path().to_path_buf(), |_| {});

        assert!(result.is_ok());
        assert!(manager.is_watching("test-task"));

        let result = manager.stop_watching("test-task");
        assert!(result.is_ok());
        assert!(!manager.is_watching("test-task"));
    }

    #[test]
    fn test_get_watching_task_sources_returns_registered_paths() {
        let mut manager = WatcherManager::new();
        let temp = tempfile::tempdir().unwrap();
        let source_path = temp.path().to_path_buf();

        manager
            .start_watching("test-task".to_string(), source_path.clone(), |_| {})
            .unwrap();

        let sources = manager.get_watching_task_sources();
        assert_eq!(
            sources.get("test-task"),
            Some(&source_path.to_string_lossy().to_string())
        );
    }

    // --- 누락 테스트 감사에서 더한 테스트 ---

    struct DebounceHarness {
        input: Option<mpsc::Sender<Event>>,
        output: mpsc::Receiver<Event>,
        token: CancellationToken,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl DebounceHarness {
        fn start(debounce: Duration) -> Self {
            let (input_tx, input_rx) = mpsc::channel();
            let (output_tx, output_rx) = mpsc::channel();
            let token = CancellationToken::new();
            let token_clone = token.clone();
            let handle = std::thread::spawn(move || {
                run_debounce_loop(input_rx, debounce, token_clone, move |event| {
                    let _ = output_tx.send(event);
                });
            });
            Self {
                input: Some(input_tx),
                output: output_rx,
                token,
                handle: Some(handle),
            }
        }

        fn send(&self, kind: EventKind, paths: &[&str]) {
            self.input
                .as_ref()
                .unwrap()
                .send(Event {
                    kind,
                    paths: paths.iter().map(PathBuf::from).collect(),
                    attrs: Default::default(),
                })
                .unwrap();
        }

        fn finish(mut self) {
            self.token.cancel();
            self.input.take();
            self.handle.take().unwrap().join().unwrap();
        }
    }

    fn create_kind() -> EventKind {
        EventKind::Create(notify::event::CreateKind::File)
    }

    fn modify_kind() -> EventKind {
        EventKind::Modify(notify::event::ModifyKind::Any)
    }

    fn remove_kind() -> EventKind {
        EventKind::Remove(notify::event::RemoveKind::File)
    }

    #[test]
    fn separate_bursts_produce_separate_callbacks() {
        let harness = DebounceHarness::start(Duration::from_millis(60));

        harness.send(create_kind(), &["/tmp/watch/first.txt"]);
        let first = harness
            .output
            .recv_timeout(Duration::from_secs(2))
            .expect("first burst should be delivered");
        assert_eq!(first.paths, vec![PathBuf::from("/tmp/watch/first.txt")]);

        harness.send(remove_kind(), &["/tmp/watch/second.txt"]);
        let second = harness
            .output
            .recv_timeout(Duration::from_secs(2))
            .expect("second burst should be delivered");
        // 앞 묶음의 경로가 다음 묶음에 다시 섞이지 않는다.
        assert_eq!(second.paths, vec![PathBuf::from("/tmp/watch/second.txt")]);
        assert!(matches!(second.kind, EventKind::Remove(_)));

        harness.finish();
    }

    #[test]
    fn burst_dedupes_paths_and_reports_last_event_kind() {
        let harness = DebounceHarness::start(Duration::from_millis(150));

        harness.send(create_kind(), &["/tmp/watch/a.txt"]);
        harness.send(modify_kind(), &["/tmp/watch/a.txt", "/tmp/watch/b.txt"]);
        harness.send(remove_kind(), &["/tmp/watch/b.txt"]);

        let event = harness
            .output
            .recv_timeout(Duration::from_secs(2))
            .expect("burst should be delivered once");
        let mut paths = event.paths.clone();
        paths.sort();
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/tmp/watch/a.txt"),
                PathBuf::from("/tmp/watch/b.txt")
            ]
        );
        assert!(matches!(event.kind, EventKind::Remove(_)));
        assert!(harness
            .output
            .recv_timeout(Duration::from_millis(300))
            .is_err());

        harness.finish();
    }

    #[test]
    fn event_without_paths_does_not_trigger_callback() {
        let harness = DebounceHarness::start(Duration::from_millis(50));
        harness.send(modify_kind(), &[]);
        assert!(harness
            .output
            .recv_timeout(Duration::from_millis(300))
            .is_err());
        harness.finish();
    }

    #[test]
    fn loop_exits_when_sender_disconnects() {
        let mut harness = DebounceHarness::start(Duration::from_millis(50));
        // 감시자가 내려가면(송신자 drop) 취소 없이도 스레드가 끝나야 한다.
        harness.input.take();
        harness.handle.take().unwrap().join().unwrap();
        assert!(harness.output.try_recv().is_err());
    }

    #[test]
    fn cancelled_before_events_never_calls_back() {
        let harness = DebounceHarness::start(Duration::from_millis(50));
        harness.token.cancel();
        // 취소 확인은 대기 주기마다 일어나므로 한 주기 넘게 기다린 뒤 이벤트를 보낸다.
        std::thread::sleep(Duration::from_millis(120));
        let _ = harness.input.as_ref().unwrap().send(Event {
            kind: modify_kind(),
            paths: vec![PathBuf::from("/tmp/watch/late.txt")],
            attrs: Default::default(),
        });
        assert!(harness
            .output
            .recv_timeout(Duration::from_millis(300))
            .is_err());
        harness.finish();
    }

    #[test]
    fn cancel_during_debounce_window_drops_pending_events() {
        let harness = DebounceHarness::start(Duration::from_millis(300));
        harness.send(modify_kind(), &["/tmp/watch/pending.txt"]);
        // 루프가 이벤트를 받고 디바운스 대기에 들어간 뒤 감시를 멈춘다.
        std::thread::sleep(Duration::from_millis(60));
        harness.token.cancel();
        assert!(
            harness
                .output
                .recv_timeout(Duration::from_millis(900))
                .is_err(),
            "a stopped watcher must not fire a change callback"
        );
        harness.finish();
    }

    #[test]
    fn watch_event_maps_notify_kinds_and_paths() {
        let cases = [
            (create_kind(), "create"),
            (modify_kind(), "modify"),
            (remove_kind(), "remove"),
            (EventKind::Any, "other"),
            (
                EventKind::Access(notify::event::AccessKind::Any),
                "other",
            ),
        ];
        for (kind, expected) in cases {
            let event = Event {
                kind,
                paths: vec![
                    PathBuf::from("/Volumes/CARD/DCIM/DSC1.JPG"),
                    PathBuf::from("/Volumes/CARD/.DS_Store"),
                ],
                attrs: Default::default(),
            };
            let watch_event = WatchEvent::from_notify_event("task-1".to_string(), &event);
            assert_eq!(watch_event.task_id, "task-1");
            assert_eq!(watch_event.event_type, expected);
            assert_eq!(
                watch_event.paths,
                vec![
                    "/Volumes/CARD/DCIM/DSC1.JPG".to_string(),
                    "/Volumes/CARD/.DS_Store".to_string()
                ]
            );
        }
    }

    #[test]
    fn start_watching_missing_path_fails_and_registers_nothing() {
        let mut manager = WatcherManager::new();
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("unplugged-card");

        let result = manager.start_watching("task".to_string(), missing, |_| {});

        assert!(result.is_err());
        assert!(!manager.is_watching("task"));
        assert!(manager.get_watching_tasks().is_empty());
    }

    #[test]
    fn restart_replaces_paths_and_stop_all_clears_everything() {
        let mut manager = WatcherManager::new();
        let primary = tempfile::tempdir().unwrap();
        let slot_b = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();

        manager
            .start_watching_paths(
                "multi".to_string(),
                primary.path().to_path_buf(),
                vec![slot_b.path().to_path_buf()],
                |_| {},
            )
            .unwrap();
        assert_eq!(
            manager.get_watching_task_extra_paths().get("multi"),
            Some(&vec![slot_b.path().to_string_lossy().to_string()])
        );

        // 같은 작업을 다시 시작하면 이전 감시(추가 소스 포함)가 새 것으로 바뀐다.
        manager
            .start_watching("multi".to_string(), other.path().to_path_buf(), |_| {})
            .unwrap();
        assert_eq!(manager.get_watching_tasks(), vec!["multi".to_string()]);
        assert_eq!(
            manager.get_watching_task_sources().get("multi"),
            Some(&other.path().to_string_lossy().to_string())
        );
        assert_eq!(
            manager.get_watching_task_extra_paths().get("multi"),
            Some(&Vec::new())
        );

        manager
            .start_watching("second".to_string(), primary.path().to_path_buf(), |_| {})
            .unwrap();
        manager.stop_all();
        assert!(manager.get_watching_tasks().is_empty());
        assert!(manager.stop_watching("multi").is_ok());
    }

    #[test]
    fn failed_restart_with_missing_extra_source_leaves_task_unwatched() {
        let mut manager = WatcherManager::new();
        let primary = tempfile::tempdir().unwrap();
        manager
            .start_watching("multi".to_string(), primary.path().to_path_buf(), |_| {})
            .unwrap();

        let result = manager.start_watching_paths(
            "multi".to_string(),
            primary.path().to_path_buf(),
            vec![primary.path().join("unplugged-slot")],
            |_| {},
        );

        // 실패한 재시작은 반쯤 등록된 감시를 남기지 않는다. 이전 감시도 이미 멈췄으므로
        // 호출자는 오류를 보고 다시 시작해야 한다.
        assert!(result.is_err());
        assert!(!manager.is_watching("multi"));
        assert!(manager.get_watching_task_sources().is_empty());
    }
}

/// 감시 이벤트 정보 (프론트엔드 전송용)
#[derive(Debug, Clone, serde::Serialize)]
pub struct WatchEvent {
    pub task_id: String,
    pub event_type: String,
    pub paths: Vec<String>,
}

impl WatchEvent {
    pub fn from_notify_event(task_id: String, event: &Event) -> Self {
        let event_type = match event.kind {
            EventKind::Create(_) => "create",
            EventKind::Modify(_) => "modify",
            EventKind::Remove(_) => "remove",
            _ => "other",
        };

        Self {
            task_id,
            event_type: event_type.to_string(),
            paths: event
                .paths
                .iter()
                .filter_map(|p| p.to_str().map(|s| s.to_string()))
                .collect(),
        }
    }
}

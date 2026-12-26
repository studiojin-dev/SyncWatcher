# SyncWatcher 품질 점검 보고서 (2026-12-23)

빠진 테스트, 접근성, 번역 세 영역을 점검하고 명확한 누락을 고친 기록이다.

- 기준 커밋: `61a4f9c65b120268a3359fa6225d89b8d0e850b8` (`origin/main`, 점검 시작 시 worktree 브랜치와 동일해 리셋 불필요)
- 작업 브랜치: `refs/heads/worktree-quality-tests-a11y-l10n-7809f2` (이 보고서를 포함해 push하고 `main` 대상 PR로 올린다. merge는 하지 않음)
- 의존성 추가 없음. 서명·인증서·스토어 메타데이터·`Cargo.toml`·설정 JSON 변경 없음.

## 1. 요약

**가장 먼저 볼 것 (R1, 수정함):** 동기화 대상 폴더 안에 대상 루트를 가리키는 심볼릭 링크가 하나 있고, 사용자가 "삭제 후보 파일"에서 그 링크를 지우면 백업 폴더 전체가 영구 삭제되던 결함이다. 링크가 대상 안의 다른 폴더나 파일을 가리키면 그 폴더·파일이 지워졌다. 사용자가 "링크만 삭제" 방식을 골라 고쳤다. 이제 삭제는 링크를 따라가지 않고 링크 자체만 지운다(ADR-20261223-0042). 근거는 임시 디렉터리 테스트 10개이고, 고친 뒤의 동작을 실제 앱 화면에서 다시 확인하지는 못했다(2절 R1, 7절 5회차).

| 영역 | 점검 전 | 점검 후 |
| --- | --- | --- |
| 프런트엔드 테스트 | 52개 파일, 343개 통과 | 62개 파일, 486개 통과 + 예상 실패 1개 |
| 프런트엔드 커버리지 (구문 / 분기 / 함수 / 줄) | 72.21% / 64.50% / 71.73% / 72.47% | 76.90% / 69.01% / 78.02% / 76.96% |
| Rust 테스트 (`cargo test`) | 412개 통과 | 482개 통과 + `#[ignore]` 3개(결함 재현) |
| `role="dialog"`를 가진 사용자 정의 대화상자 | 11개 중 1개 | 11개 중 11개 (소유자 디버그 창 제외) |
| 라이브 리전(토스트·진행률·상태) | 2곳(YAML 편집기) | 토스트, 시작·동기화·dry-run·업데이트 진행률, 상태 배지 |
| 프로그램적 레이블이 없는 폼 입력 | 30여 곳 | 0곳 (AST 스캔 기준) |
| 로캘 키 수 (6개 로캘 동일) | 649 | 694 |
| 영어 그대로인 문자열 (es / ja / zh / zh-TW) | 48 / 40 / 40 / 15 | 11 / 3 / 3 / 3 (모두 허용 목록. 세는 기준은 3.1) |

프런트엔드 커버리지 수치는 테스트가 불러온 파일만 집계한다(`vitest.config.ts`에 `coverage.include`/`all` 없음). 아래 4.1의 제안 참고.

## 2. 심각도순 발견 목록

조치의 "수정함"은 이 브랜치에 커밋된 것, "제안"은 손대지 않고 남긴 것이다.

심각도 기준: 독립 검증(7절 4회차)을 받아들여, 사용자 데이터가 사라질 수 있는 것만 High로 둔다. 기능은 쓸 수 있지만 일부 사용자가 막히거나 수동 조치가 필요한 것은 Medium, 안내 문구나 표시의 문제는 Low다. 이 기준으로 R2, H1, H2, H3을 Medium으로, M1, M2, M3, M5, M8, M11을 Low로 옮겼다. 항목 번호는 커밋과 PR에서 참조하므로 처음 붙인 그대로 둔다(번호의 H·M은 현재 심각도가 아니다).

### High

R로 시작하는 항목은 Rust 백엔드 결함이다. 재현 테스트 이름과 영역별 테스트 내역은 4.2에 있다.

| # | 영역 | 경로:줄 | 사용자 영향 | 조치 |
| --- | --- | --- | --- | --- |
| R1 | 버그(데이터 손실) | `src-tauri/src/sync_engine/engine.rs:1886-2024` `delete_orphan_paths` (경로 조립 1899-1937), `find_orphan_files_with_cancel`의 폴더 판정 1839 | 고치기 전: Orphan 정리에서 대상 안의 심볼릭 링크를 지우면 링크가 아니라 링크가 가리키는 실제 파일이 삭제됐다. 폴더 링크면 실제 폴더가 통째로 지워졌고, 대상 루트를 가리키는 링크 하나로 백업 전체가 삭제됐다. 삭제는 휴지통이 아니라 영구 삭제다. 빈 경로나 `.`를 넘겨도 대상 루트가 지워졌다(화면의 목록은 이런 경로를 만들지 않으므로 명령을 직접 호출할 때만 해당). 목록에서는 모든 심볼릭 링크가 폴더로 표시됐고, 끊어진 링크는 지울 수 없었다. 엔진은 대상에 링크를 만들지 않으므로 사용자나 다른 도구가 만든 링크가 있을 때만 생겼다. | 수정함(사용자 결정: 링크만 삭제, ADR-20261223-0042). 경로를 `canonicalize`하지 않고 대상 루트에서 한 단계씩 조립한다. 마지막 단계가 링크면 링크만 지우고 파일 1개로 센다. 중간 단계가 링크인 경로, 빈 경로와 `.`는 건너뛴다. 끊어진 링크도 지울 수 있다. 목록은 실제 폴더만 폴더로 표시한다. 테스트: 재현 6개의 ignore를 풀었고(`deleting_orphan_symlink_removes_link_not_its_target`, `deleting_orphan_directory_symlink_keeps_the_real_directory`, `deleting_orphan_symlink_to_target_root_keeps_the_target`, `orphan_directory_symlink_is_not_listed_as_a_directory`, `orphan_file_symlink_is_not_listed_as_a_directory`, `dangling_orphan_symlink_can_be_deleted`), 4개를 새로 썼다(`deleting_orphan_symlink_counts_one_file_and_keeps_outside_target`, `delete_orphan_paths_does_not_reach_through_a_symlinked_folder`, `deleting_orphan_symlink_with_trailing_slash_keeps_the_real_directory`, `delete_orphan_paths_never_deletes_the_target_root_itself`). 10개 모두 수정 전에는 실패했다. 남는 것: 삭제는 여전히 영구 삭제이고, 고친 뒤 실제 앱 화면으로는 확인하지 못했다 |

### Medium

| # | 영역 | 경로:줄 | 사용자 영향 | 조치 |
| --- | --- | --- | --- | --- |
| R2 | 버그(재개 실패) | `engine.rs:2026-2087` `copy_file_chunked` (대상을 `truncate(true)`로 여는 곳 2044-2048) | 복사가 중간에 취소되거나 실패하면 잘린 대상 파일이 "지금" 시각으로 남는다. 다음 실행은 이를 "대상이 더 새로운 충돌"로 분류해 자동으로 다시 복사하지 않는다. 취소한 뒤 재실행해도 그 파일은 사용자가 충돌 검토에서 직접 처리해야 완성된다. 기존 대상을 덮어쓰는 복사는 새 내용이 다 쓰이기 전에 옛 파일을 자른다. 앱에서는 조용한 손실이 아니다. 충돌 검토에 올라오고 강제 복사로 완성된다. 손실로 이어지는 경우는 사용자가 "대상이 더 새로움" 표시를 믿고 건너뛴 뒤 소스(카드 등)를 지울 때다. 예외로, 소스의 수정 시각이 중단 시각과 같은 초이거나 미래이면 충돌이 아니라 변경으로 분류돼 자동으로 다시 복사된다. 명령줄 도구 `sync-cli`는 충돌 후보를 표시하지 않고 복사할 것이 없으면 "Nothing to synchronize!"를 출력하므로(`src-tauri/src/bin/sync-cli.rs:163-167`, `engine.rs:1702-1712`) 잘린 파일이 아무 표시 없이 남는다. `sync-cli`의 이 동작은 실제 실행으로 확인했다(8.4): 대상 디스크가 가득 차 40 MiB 중 약 22 MiB에서 끊긴 뒤, 다시 실행하면 체크섬 모드인데도 "Nothing to synchronize!"로 끝난다. `sync-cli`는 앱 번들에 들어 있고 README가 사용법을 안내하므로, 명령줄로 쓰는 사용자에게는 조용한 미완성 백업이다. 이 경로만 보면 High에 해당한다. 같은 초 예외는 코드로만 판단했다. | **2026-12-26 수정함**(ADR-0044, 임시 파일에 쓴 뒤 교체. 아래 재현 테스트는 일반 테스트로 통과). 당시 제안: 같은 디렉터리의 임시 이름으로 쓰고 완료 후 rename, 또는 취소·오류 시 진행 중이던 대상 삭제. 복사·충돌 규칙이 바뀌므로 ADR이 필요하다(5절). 재현(`#[ignore]`): `interrupted_copy_is_recopied_on_next_run`(실제 복사를 파일 중간에서 끊은 뒤 재실행해 파일이 완성되는지 본다. 현재는 4 MiB 중 1 MiB에서 멈춘 채 남는다). 잘린 파일이 "동기화됨"으로 처리되지는 않는다는 점은 `truncated_target_from_interrupted_copy_is_never_treated_as_in_sync`로 고정. 임시 파일 방식으로 고칠 때는 rename 전의 심볼릭 링크 대상 보호를 유지하고, 중단 시 남는 임시 파일이 Orphan 목록에 나오는 문제를 같이 다뤄야 한다 |
| H1 | 접근성 | `src/components/ui/InlineDialogModal.tsx:48`, `CancelConfirmModal.tsx:32`, `AutoUnmountConfirmModal.tsx:35`, `FirstRunIntroModal.tsx:24`, `features/SyncTaskValidationErrorModal.tsx:59`, `features/SyncTaskSourceRecommendationModal.tsx:90`, `features/LicenseActivation.tsx:269`, `features/UpdateChecker.tsx:328`, `features/ConflictReviewWindow.tsx:749`, `views/RecurringSchedulesView.tsx:1156` (기준 커밋의 줄) | 대화상자가 `div`뿐이라 스크린 리더가 대화상자가 열린 것을 알리지 않고, 키보드 포커스가 뒤쪽 화면에 남아 Tab으로 가려진 컨트롤을 조작할 수 있었다. 강제 복사·unmount·종료 같은 확인 창이 여기에 포함된다. | 수정함. `src/components/ui/DialogSurface.tsx`를 추가해 `role`(확인 창은 `alertdialog`), `aria-modal`, `aria-labelledby`/`aria-describedby`, 포커스 트랩, 닫을 때 포커스 복귀, Esc(안전한 취소가 있는 창만)를 적용. 열릴 때 포커스는 첫 버튼이 아니라 패널 맨 앞의 보이지 않는 중립 지점에 두어, Enter·Space가 강제 복사 같은 버튼을 바로 누르지 않게 했다. 배경을 클릭해 포커스가 빠진 뒤의 Tab·Shift+Tab도 대화상자 안으로 되돌린다(8절 로컬 확인에서 수정). 동작 변화: 전에는 작업 편집 창만 Esc로 닫혔는데, 이제 9개가 더 Esc로 닫힌다(취소 확인, 자동 unmount 확인, 첫 실행 안내, 검증 오류, 소스 추천, 라이선스, 업데이트(안내·오류 상태), 충돌 확인, 예약 편집). 모두 기존 취소·닫기 버튼과 같은 처리이고 처리 중에는 무시한다. 예약 편집 창은 입력을 바꾼 뒤에는 Esc를 무시해, 저장하지 않은 입력이 키 한 번으로 사라지지 않는다. 순방향 Tab 가두기는 테스트 환경(happy-dom)이 Tab 이동을 하지 않아 Chromium에서 직접 확인했다(8.3). 열릴 때 포커스를 가져오는 동작에 대한 판단은 7절 4회차에 있다. 테스트: `DialogSurface.test.tsx`, `ConfirmModals.a11y.test.tsx` |
| H2 | 접근성 | `src/components/ui/Toast.tsx:65-175` | 동기화 실패·디스크 오류·저장 성공을 알리는 토스트가 라이브 리전이 아니어서 스크린 리더 사용자는 결과를 전혀 듣지 못했다. 닫기 버튼도 이름이 없었다. | 수정함. 항상 렌더링되는 숨은 라이브 리전 두 개(성공·정보는 `role="status"`, 오류·경고는 `role="alert"`)에 문구만 넣어 알린다. 보이는 토스트에는 라이브 속성을 두지 않아 두 번 읽히거나 닫기 버튼 이름이 함께 읽히지 않는다. 닫기 버튼에 이름 부여. 테스트: `Toast.test.tsx` |
| H3 | 번역 | `src/locales/{es,ja,zh}/translation.json`의 `conflict.*` 25개, `syncTasks.autoUnmount*` 9개, `syncTasks.dryRunSyncRequiresRerun`, `app.autoUnmountConfirmNotification` | 스페인어·일본어·중국어(간체) 사용자에게 충돌 검토 창 전체와 자동 unmount 확인 창이 영어로 나왔다. "Force copy cannot be undone" 같은 되돌릴 수 없는 동작의 확인 문구가 포함된다. zh-TW는 12개가 영어와 같았다(자동 unmount 9개, `dryRunSyncRequiresRerun`, 자동 unmount 알림, 도움말 제목 1개). | 수정함. es/ja/zh 각 38개(위 36개와 도움말 2개), zh-TW 13개 번역(위 12개와, 영어와 일부만 같던 도움말 문장 1개). 재발 방지 테스트: `src/locales/locales.parity.test.ts` |
| M4 | 접근성 | `src/views/SettingsView.tsx:104-368`, `src/views/sync-tasks/SyncTaskFormModal.tsx:239-665`, `src/components/settings/ExclusionSetsManager.tsx:59-133`, `features/LicenseActivation.tsx:348`, `features/OrphanFilesModal.tsx:404`, `features/ConflictReviewWindow.tsx:700` | 보이는 레이블이 `label` 요소이긴 하지만 입력과 연결돼 있지 않아 스크린 리더가 입력란을 "편집 가능한 텍스트"로만 읽었다. 스위치 3개(MCP, 로그인 시 실행, 알림)는 이름이 없었다. | 수정함. `aria-label`을 기존 번역 키로 부여. 라이선스 키 입력은 오류 메시지와 `aria-describedby`/`aria-invalid`로 연결 |
| M6 | 접근성 | `src/index.css:128`, `features/LicenseActivation.tsx:354`, `features/OrphanFilesModal.tsx:408` | `outline: none`에 대체 표시가 배경색 변화(1.23:1)뿐이라 키보드 사용자가 어느 입력란에 있는지 보기 어려웠다. | 수정함. `:focus-visible`에 3px 외곽선(`--accent-main-text`, 흰 배경 대비 6.77:1, 어두운 배경 8.25:1) |
| M7 | 접근성 | `src/views/sync-tasks/SyncTaskList.tsx:100`, `src/views/ActivityLogView.tsx:101` | "Watching for changes..." 같은 작업 상태 문구가 `opacity-50`이라 대비 2.61:1(밝은 테마), 2.91:1(어두운 테마)로 AA 4.5:1에 못 미쳤다. | 수정함. 불투명도 제거(10.37:1 / 8.13:1). 색 값은 바꾸지 않음 |
| M9 | 접근성 | `src/components/settings/ExclusionSetsManager.tsx:81,84`, `src/components/ui/Toast.tsx:164` | 이름 없는 아이콘 버튼(저장·취소·닫기). 스크린 리더가 "버튼"으로만 읽는다. | 수정함 |
| M10 | 접근성 | `src/views/sync-tasks/SyncTaskList.tsx:186-215` | 체크섬·감시·자동 unmount 배지가 색과 점선 테두리로만 켜짐/꺼짐을 구분하고 영어 `title`만 있었다. | 수정함. `role="img"`와 "감시 모드: 켜짐" 형태의 이름 부여(`common.on`/`common.off`) |
| M12 | 버그 | `src/hooks/useSyncTaskStatus.ts:482,590` | 취소 여부를 오류 문자열에 `cancel`이 들어 있는지로 판별한다. `/Volumes/Archive/Cancelled Orders/a.pdf: Permission denied`처럼 경로에 cancel이 들어간 실제 실패가 "취소됨"으로 표시된다. | 제안. 백엔드가 종료 사유를 구조화해 보내도록(`SyncSessionFinishedEvent.status`는 이미 있음) 바꾸는 것이 맞아 프런트만 고치지 않았다. 재현: `useSyncTaskStatus.sessions.test.ts`의 `it.fails('does not report a failure as cancelled ...')` |
| M13 | 오류 경로 | `src/hooks/useExclusionSets.ts:296-339`, `src/locales/*/translation.json`의 `errors.diskFull`, `errors.permissionDenied`, `errors.smbDisconnected`, `errors.fileNotFound`, `errors.networkError` | 제외 세트 생성·수정·삭제가 실패하면 화면만 조용히 되돌아가고 알림이 없다. 또 디스크 가득·권한 없음·SMB 끊김용 번역 키가 있지만 어디서도 쓰지 않아, 이런 오류는 OS 원문(`No space left on device (os error 28)`)이 그대로 표시된다. | 제안. 실패 시 토스트 표시, 백엔드 오류 종류를 번역 키로 매핑. 롤백 동작 자체는 `useExclusionSets.mutations.test.ts`로 고정 |
| M14 | 번역(날짜) | `src/components/features/ConflictReviewWindow.tsx:71`, `ConflictSessionListPanel.tsx:13`, `TaskLogsModal.tsx:210`, `src/views/RecurringSchedulesView.tsx:67,80`, `BackendRuntimeBridge.tsx:195` 외 | 날짜·시각이 `toLocaleString()`/`Intl.DateTimeFormat(undefined)`로 시스템 로캘을 따른다. 앱 언어를 일본어로 두고 시스템이 영어면 일본어 문장 안에 `12/23/2026, 3:04 PM`이 섞인다. | 제안. `i18n.language`를 로캘로 넘기는 공용 포매터. 의도(시스템 설정 우선)일 수 있어 결정이 필요 |
| M15 | 버그 | `src/components/runtime/BackendRuntimeBridge.tsx:280-295`, `src-tauri/src/lib.rs:709-723` | 수동 동기화가 끝나면 결과 화면의 "복사한 파일"이 비고 "복사한 용량"이 `NaN undefined`로 나온다. 백엔드 완료 이벤트는 `filesCopied`/`bytesCopied`(camelCase)로 보내는데 프런트는 `files_copied`/`bytes_copied`로 읽었다. 실제 앱 실행에서 확인(8.5). | 수정함. 프런트가 두 이름을 모두 받는다. 테스트: `BackendRuntimeBridge.test.tsx` "reads the copied counts the backend sends in camelCase" |
| R3 | 버그 | `src-tauri/src/sync_engine/engine.rs:2044-2068` `copy_file_chunked` (`set_permissions` 2064-2068) | 읽기 전용(0o444) 소스 파일은 권한까지 복사되므로, 이후 그 파일이 바뀌면 대상 열기에서 `Permission denied (os error 13)`로 매번 실패한다. | **2026-12-26 수정함**(R2와 함께, ADR-0044). 당시 제안: 열기 전에 대상에 소유자 쓰기 권한을 주거나 R2의 임시 파일 방식으로 해결. 재현(`#[ignore]`): `read_only_source_file_can_be_updated_on_later_sync` |
| R4 | 동작 | `src-tauri/src/lib.rs:6764-6791` 감시 콜백 | 감시 콜백이 이벤트 경로를 보지 않고 항상 동기화를 대기열에 넣는다. `.DS_Store`나 제외 패턴에 해당하는 변경만 있어도 동기화가 한 번 돈다. 복사 대상에서는 제외되므로 데이터 문제는 아니고 불필요한 실행이다. 코드 읽기로 확인했고 실제 FSEvents로 재현하지는 않았다. | 제안. 콜백에서 시스템 메타데이터·제외 패턴만으로 이뤄진 버스트를 걸러낸다 |
| R5 | 오류 경로 | `src-tauri/src/sync_engine/types.rs:93` `SyncErrorKind` (`CopyFailed`, `VerificationFailed`, `Other`) | 디스크 가득·권한 없음·볼륨 분리가 모두 `CopyFailed`와 OS 원문으로만 보고된다. 디스크 가득을 구분하지 않으므로 실행을 멈추는 분기도 없다. 프런트의 `errors.diskFull` 등 번역 키가 쓰이지 않는 원인이다(M13). | 제안. `io::ErrorKind::StorageFull`/`PermissionDenied`/`NotFound`를 오류 종류로 분류하고 디스크 가득이면 실행 중단 |

### Low

| # | 영역 | 경로:줄 | 사용자 영향 | 조치 |
| --- | --- | --- | --- | --- |
| M1 | 버그(번역 키 오용) | `src/views/sync-tasks/useSyncTaskActions.ts:400` | App Store 빌드에서 폴더 접근 권한(보안 범위 북마크)을 얻지 못하면 "찾아보기로 폴더를 다시 선택하세요" 대신 `syncTasks.selectVolume`의 "볼륨 선택"이 토스트로 나와 무엇을 해야 할지 알 수 없었다. 키가 존재해 `defaultValue`가 쓰이지 않았다. | 수정함. 전용 키 `syncTasks.errors.folderAccessRequired` 추가(6개 로캘). 재현 테스트: `src/views/SyncTasksView.actions.test.tsx:652` "asks the user to re-select the folder when App Store folder access cannot be captured" |
| M2 | 번역(하드코딩) | `src/components/runtime/SyncTaskSourceRecommendationBridge.tsx:84,138,148`, `src/views/sync-tasks/SyncTaskFormModal.tsx:384` | 한국어 문장("현재 제안할 수 있는 UUID 업데이트가 없습니다." 등)과 "로딩 중..."이 코드에 박혀 있어 모든 언어 사용자에게 한국어로 나왔다. | 수정함. `sourceRecommendation.noneAvailable/taskNotFound/updated`, `common.loading` 사용 |
| M3 | 번역(하드코딩) | `src/components/settings/ExclusionSetsManager.tsx` 전체, `features/TaskLogsModal.tsx:162-198`, `ui/ErrorBoundary.tsx:69-96`, `ui/StartupProgressOverlay.tsx:79`, `runtime/BackendRuntimeBridge.tsx:485`, `views/sync-tasks/useSyncTaskFormController.ts:461,514,620,672`, `useSyncTaskActions.ts:392`, `features/ConflictReviewWindow.tsx:431,439,632,718-731`, `features/ConflictSessionListPanel.tsx:77`, `views/sync-tasks/SyncTaskFormModal.tsx:608,663` | 제외 세트 관리 화면 전체, 로그 화면 문구, 오류 화면, 여러 오류 토스트가 영어 고정이었다. 충돌 검토 창에는 "Source 열기"처럼 영어와 한국어가 섞인 버튼이 있었다. | 수정함. 새 키를 6개 로캘에 추가(M1·M2·M5·M10의 키를 합쳐 브랜치 전체 45개, 목록은 3.2) |
| M5 | 접근성 | `src/components/ui/StartupProgressOverlay.tsx:62`, `features/SyncResultView.tsx:244`, `features/DryRunResultView.tsx:248`, `features/UpdateChecker.tsx:375`, `src/components/VolumeCard.tsx:62` | 진행 막대가 색칠한 `div`라 보조기술에 진행률이 전달되지 않았다. 동기화 완료·실패 상태 배지와 실패 사유도 알림이 없었다. | 수정함. `role="progressbar"`(+`aria-valuenow`/`aria-valuetext`), 볼륨 사용량은 `role="meter"`(용량을 모르는 네트워크 볼륨은 값 없는 `role="img"`), 상태 배지 `role="status"`, 실패 사유 `role="alert"` |
| M8 | 접근성 | `src/index.css`, `src/components/ui/Animations.tsx`, `Toast.tsx` | "동작 줄이기"를 켠 사용자에게도 페이지 전환·카드 등장·토스트 슬라이드와 `animate-pulse`가 그대로 재생됐다. 기존 대응은 피자 애니메이션 한 곳뿐. | 수정함. 전역 `@media (prefers-reduced-motion: reduce)` 규칙과 `MotionConfig reducedMotion="user"`(`src/App.tsx:1083` 주 창, `:1064` 충돌 검토 창). 진행 중임을 알리는 회전 표시(`animate-spin`)는 멈추면 정지 화면으로 보이므로 예외로 두어 느린 속도로 계속 돈다. 깜빡임(`animate-pulse`)은 멈추되 옆의 문구("실행 중", 진행률)는 그대로 보인다. framer-motion은 이동만 끄고 투명도 전환은 유지한다. 동작 줄이기를 켠 실제 화면은 확인하지 못함(5절) |
| M11 | 접근성 | `src/context/SettingsContext.tsx:234`, `index.html:2` | 앱 언어를 바꿔도 `<html lang="en">`이 그대로라 스크린 리더가 한국어·일본어 문장을 영어 발음 규칙으로 읽고, CJK 글꼴 선택도 영어 기준이었다. | 수정함. 언어 변경 시 `lang` 갱신. 테스트: `useSettings.test.tsx` |
| L1 | 접근성 | `src/components/features/ConflictReviewWindow.tsx:694` | 충돌 항목을 미리보기로 고르는 동작이 `div` 클릭뿐이라 키보드로 할 수 없었다. | 수정함. 경로 줄을 `button`(`aria-current`)으로, 체크박스에 "{{path}} 선택" 이름 부여 |
| L2 | 접근성 | `src/views/sync-tasks/SyncTaskList.tsx:231-330`, `SyncTaskFormModal.tsx:120-508`, `TaskLogsModal.tsx:166,173` | 아이콘 버튼의 이름이 `title`에만 의존했고 일부는 영어 고정("View Logs", "Browse...", "Auto Scroll"). "EDIT"/"DEL" 버튼은 작업 이름이 없어 목록에서 구분되지 않았다. | 수정함. 번역된 `aria-label`, 자동 스크롤 토글에 `aria-pressed` |
| L3 | 접근성 | `src/components/ui/Tooltip.tsx:84-96` | 툴팁이 Esc로 닫히지 않고(WCAG 1.4.13), 클릭 토글이 `aria-expanded` 없이 동작한다. | 제안 |
| L4 | 접근성 | `src/components/features/TaskLogsModal.tsx`, `OrphanFilesModal.tsx`, `DryRunResultView.tsx`, `SyncResultView.tsx` | 이름은 Modal이지만 페이지 안 패널이다. 열릴 때 포커스가 패널 제목으로 옮겨지지 않아 스크린 리더 사용자는 화면이 바뀐 것을 알기 어렵다. | 제안. 패널 제목에 `tabIndex={-1}` 후 포커스 이동 |
| L5 | 접근성 | `src/index.css` (`--text-tertiary` on `--bg-tertiary`, 어두운 테마) | 4.05:1로 AA 미달. 현재 이 조합을 쓰는 곳은 로그 타임스탬프 hover 상태 정도다. | 제안. 색 조정은 디자인 판단이라 목록만 남김 |
| L6 | 접근성 | `src/components/ui/InitialBootOverlay.tsx:81-97` | 부팅 화면이 i18n 로드 전이라 영어 고정이고, 밝은 테마 진행 막대 `#0ea5e9`는 트랙 대비 2.61:1. | 일부 수정(`role="status"`, `aria-busy`). 문구·색은 제안 |
| L7 | 접근성 | 전체 (`text-[10px]`, `w-[440px]`, `w-[420px]`, `maxWidth: 320px`) | 10px 고정 글자가 많고 일부 대화상자가 고정 폭이라 확대·좁은 창에서 잘릴 수 있었다. | 일부 수정(라이선스·업데이트 창에 `max-w-full`). 10px 글자 크기는 디자인 시스템 결정이라 제안 |
| L8 | 번역 | `src/locales/*/translation.json` 79개 키 | 코드에서 참조하지 않는 키(`activityLog.*` 11개, `help.syncEngine.*`·`help.watchMode.*`·`help.backgroundMode.*`·`help.security.*`·`help.preview.*` 21개, `errors.*` 7개, `sync.phase.*` 4개, `about.support*` 6개 등). 번역 비용만 늘린다. | 제안. 동적 조합 키일 가능성이 있어 삭제하지 않음. 전체 목록은 3.3 |
| L9 | 번역 | `src/components/features/DryRunResultView.tsx:137`, `SyncResultView.tsx:157`, 로캘의 `(s)` 표기 | `DIFF`/`DIFFS`, `ENTRY`/`ENTRIES`를 코드에서 영어 규칙으로 고르고, `{{count}} session(s)`처럼 복수형을 괄호로 처리한다. i18next 복수형 키(`_one`/`_other`)는 하나도 없다. | 제안 |
| L10 | 테스트 | `src/utils/formatBytes.ts:17` | 0과 1 사이 값이나 음수가 들어오면 단위 인덱스가 음수가 돼 `"0.5 undefined"`가 나온다. 현재 호출부는 정수 바이트만 넘긴다. | 제안 |
| L11 | 코드 | `src/App.css`, `src/components/ui/ErrorModal.tsx` | 어디서도 import하지 않는 파일(검색으로 확인). `App.css`에는 `outline: none` 규칙이 있어 접근성 점검에서 잡히지만 실제로는 적용되지 않는다. | 제안(삭제) |
| L12 | 문서 | `README.md`/`README.ko.md` 요구 사항 | `Node.js ^20.19.0 \|\| >=22.12.0`, `pnpm 10+`로 적혀 있으나 `package.json`은 `node >=22.13.0`, `pnpm@11.20.0`. | 제안. 3.4 참고 |
| L13 | 문구 | `src/components/features/OrphanFilesModal.tsx:431` | 삭제 후보 파일을 지울 때 뜨는 확인 창의 제목이 "작업 삭제"(`syncTasks.deleteTask`)였다. 파일을 지우는 중인데 작업이 지워지는 것처럼 읽힌다. 실제 앱 실행에서 확인(8.5). | 수정함. 제목을 `orphan.title`로 바꿈 |
| R6 | 버그(진행률) | `src-tauri/src/sync_engine/engine.rs:993-1003` (다중 소스 `total_files`/`total_bytes` 합계) | 다중 소스에서 내용이 같은 중복 파일을 뺀 뒤에도 합계에 남아, 비교 단계 진행률이 3개 중 2개에서 끝난다(재현 테스트 출력 `left: 2, right: 3`). | 제안. 재현(`#[ignore]`): `multi_source_duplicate_compare_progress_reaches_total` |
| R7 | 방어적 수정 | `src-tauri/src/watcher.rs:262-265` `run_debounce_loop` 타임아웃 분기 | 감시를 끄는 짧은 정리 구간(취소 신호와 감시자 해제 사이)에 디바운스 대기 중이던 이벤트가 한 번 더 전달될 수 있었다. 감시자가 해제되면 루프는 원래도 전달 없이 끝나므로 실제 창은 좁다. | 수정함(전달 전에 취소 여부 확인). 켜져 있는 감시자의 이벤트는 영향이 없다. 테스트: `cancel_during_debounce_window_drops_pending_events` (수정 전 실패, 지금 통과). 별개로, 동기화 도중 감시가 재시작되면 그 사이 변경이 다시 걸리지 않을 수 있다(`src-tauri/src/lib.rs:5117-5126`이 실행 중·대기 중인 작업의 초기 동기화를 건너뜀). 이번 변경 이전부터 있던 틈이라 제안으로만 남긴다. |
| R8 | 동작 | `src-tauri/src/watcher.rs:66-103` `start_watching_paths` (기존 감시 중지 66-69, 새 경로 `watch` 100-103) | 감시 재시작 때 새 경로 검증 전에 기존 감시를 멈춘다. 새 경로 중 하나라도 없으면 그 작업은 감시되지 않는 상태로 남는다. | 제안. 새 감시자를 먼저 만들고 교체. 현재 동작은 `failed_restart_with_missing_extra_source_leaves_task_unwatched`로 고정 |

## 3. 번역

### 3.1 로캘 대조 결과

기준 언어는 `en`. 대조 스크립트는 일회용으로 돌리고 커밋하지 않았다. 같은 검사를 `src/locales/locales.parity.test.ts`가 상시 수행한다. 이 테스트는 "영어와 같은 값"도 실패로 처리하는 새 관문이다. 번역하지 않는 것이 맞는 문자열(이름, 단위, 동형어)을 추가할 때는 테스트 파일의 `SAME_AS_ENGLISH_ALLOWED`에 키를 넣는다(`'*'`는 전 로캘, 로캘 이름은 그 로캘만). 사용법은 테스트 파일의 주석과 실패 메시지에도 적었다. 이 검사는 값 전체가 영어와 같고 영문자가 4자 이상 이어질 때만 잡으므로, 일부만 영어인 문자열은 통과한다.

| 로캘 | 키 수 (전 → 후) | 누락 키 | 남는 키 | 보간 변수 불일치 | 빈 값 | 중복 키 | 영어와 동일 (전 → 후) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| en | 649 → 694 | 기준 | 기준 | 기준 | 0 | 0 | 기준 |
| ko | 649 → 694 | 0 | 0 | 0 | 0 | 0 | 3 → 3 |
| es | 649 → 694 | 0 | 0 | 0 | 0 | 0 | 48 → 11 |
| ja | 649 → 694 | 0 | 0 | 0 | 0 | 0 | 40 → 3 |
| zh | 649 → 694 | 0 | 0 | 0 | 0 | 0 | 40 → 3 |
| zh-TW | 649 → 694 | 0 | 0 | 0 | 0 | 0 | 15 → 3 |

- 코드에서 쓰는데 `en`에 없는 키: 0개.
- 복수형 키(`_one`/`_other`): 0개(L9).
- 표의 "영어와 동일"은 위 검사 기준(영문자 4자 이상)으로 센 값이다. 기준 없이 값이 같은 키를 모두 세면 전 5 / 51 / 43 / 42 / 17, 후 5 / 14 / 6 / 5 / 5(ko / es / ja / zh / zh-TW)다. 차이는 `dashboard.capacityUnavailable`, `saveRules.category.raw`, es의 `common.no`, ja의 `common.ok`처럼 짧아서 검사에 걸리지 않는 값이다.
- 검사 기준으로 남은 "영어와 동일" 항목은 테스트의 허용 목록에 있다: 전 로캘 `appName`, `about.licenseType`(Apache-2.0), `license.appStoreTitle`(Lifetime Supporter); 스페인어 동형어 `dashboard.bytesPerSecond`, `settings.unitDecimal`, `settings.sectionLegal`, `settings.updateChannelBeta`, `sync.error`, `common.error`, `saveRules.tokensTitle`, `saveRules.category.proxy`.

### 3.2 채운 것

- 미번역 채움: es/ja/zh 각 38개, zh-TW 13개(키 목록은 H3). 3.1의 "영어와 동일" 감소 폭(37, 12)보다 하나 많은 것은 `help.sections.conflictOrphan.targetNewerActions`가 영어와 완전히 같지는 않았기 때문이다. 용어는 각 로캘의 기존 표현을 따랐다(es "Simulacro"/"desmontar", ja "ドライラン"/"アンマウント"/"転送元·転送先", zh "模拟运行"/"卸载"/"审查", zh-TW "模擬執行"/"卸載"/"審核").
- `help.sections.conflictOrphan.targetNewerActions`(es/ja/zh/zh-TW): 버튼 이름을 영어로 인용하던 도움말을 번역된 버튼 이름과 맞췄다.
- 새 키 45개 × 6개 로캘: `exclusionSets.*`(11), `conflict.openSource/openTarget/selectionSummary/sessionPending/selectItem/fieldSize/fieldModified/fieldCreated/fieldNote`(9), `errorBoundary.*`(4), `common.on/off/notifications/dismissNotification`(4), `logs.lineCount/autoScroll/empty`(3), `startup.status.*`(3), `syncTasks.errors.directoryPickerFailed/pathRequired/folderAccessRequired`(3), `sourceRecommendation.noneAvailable/taskNotFound/updated`(3), `sync.progressLabel`, `dryRun.progressLabel`, `dashboard.usageLabel`, `errors.runtimeStateReadFailed`, `syncTasks.watchModeOptions`.

새로 쓴 es/ja/zh/zh-TW 문장은 원어민 검수를 거치지 않았다.

### 3.3 사람 판단이 필요해 고치지 않은 것

| 항목 | 위치 | 내용 |
| --- | --- | --- |
| 브랜드·상품명 | `license.appStoreTitle` (전 로캘 "Lifetime Supporter"), `appName` | 번역 여부는 브랜드 결정 |
| 한국어 안의 영어 "unmount" | `ko`의 `syncTasks.autoUnmount*`, `conflict.autoUnmountSkipped` 등 ("지금 unmount", "Unmount 확인 대기") | "마운트 해제"/"추출"로 바꿀지 어감 판단 |
| 한국어 "Watch"/"watch 동기화" | `ko` `syncTasks.autoUnmountConfirmMessage` | 다른 곳은 "감시 모드"를 쓴다 |
| 도움말 속 영어 용어 | es/ja/zh/zh-TW `help.*`의 "sync", "dry-run", "orphan", "auto unmount", "Conflict Review" | 문서 전반의 용어 정책 필요 |
| 스페인어 대문자 표기 | `es` "Auto Desmontar", "Modo Vigilancia", "Conjuntos de Exclusión" | 영어식 제목 대문자. 새 키는 문장형으로 넣어 두 방식이 섞여 있음 |
| 스페인어 혼용 | `es` `syncTasks.autoUnmountConfirmTitle` "Confirmación de Auto Unmount" | 새 문구는 "desmontar"로 통일해 제목만 다름 |
| 터미널풍 고정 레이블 | `// SYSTEM_IDLE`, `// NO_TASKS_DEFINED`, `// USER_MANUAL_DB`, `// SYSTEM_CONFIGURATION`, `ANALYZING_VOLUMES...`, `- NO LOG DATA AVAILABLE -`, `SRC:`/`DST:`/`TASK:`/`ERROR:`, `CHK`, `QUEUED`, `EDIT`/`DEL`, `USED`/`FREE`, `FIRST RUN`, `CURRENT:`/`PROPOSED:`, `Version`, `Studio Jin` | 디자인 정체성으로 보여 유지. 보조기술용 이름은 번역된 값으로 따로 부여함 |
| 플레이스홀더 예시 | `/path/to/source`, `MY_BACKUP_TASK`, `arw, jpg, mp4` | 예시 값 |
| 번역 키의 한국어 `defaultValue` | `t('...', { defaultValue: '볼륨 선택' })` 형태 다수 | 키가 모두 존재해 실제로는 쓰이지 않지만, M1처럼 키를 잘못 쓰면 가려진다. 영어로 통일 권장 |
| 쓰이지 않는 키 79개 | `app.backgroundIntroMessage`; `dashboard.currentSpeed/freeSpace/deviceStatus/disconnected/bytesPerSecond`; `syncTasks.enabled/noTasks/sourceType/extraSources/uuidCopied`, `syncTasks.errors.targetIsSubdirOfSource`, `syncTasks.warnings.targetInWatchedSource`; `recurringSchedules.history.title/description/empty`; `orphan.deleteFailed`; `activityLog.*`(11); `settings.systemTheme/deleteConfirmation/verifyAfterCopy/saveSettings`; `sync.phase.*`(4), `sync.file/progress/completed/cancelled/error/filesDeleted`; `help.syncEngine.*`(5), `help.watchMode.*`(4), `help.backgroundMode.*`(5), `help.security.*`(3), `help.preview.*`(4); `about.supportTitle/supportButton/supportModal*`; `common.add/error`; `errors.*`(7); `update.checkForUpdates` | 삭제는 제안만 |

### 3.4 문서 쌍 불일치 (목록만, 수정하지 않음)

| 문서 | 불일치 |
| --- | --- |
| `README.md` ↔ `README.ko.md` | 한국어판에만 "개발" 절(환경 변수, `pnpm` 명령, 릴리스 스크립트; `README.ko.md:75-90`)이 있다. 영어판 133줄, 한국어판 150줄이고 이 절이 차이의 전부다. |
| `README.md:71-72`, `README.ko.md:71-72` | Node `^20.19.0 \|\| >=22.12.0`, pnpm 10+ ↔ `package.json`의 `>=22.13.0`, `pnpm@11.20.0` |
| `README.md:64` | 지원 언어를 "English, Korean, Spanish, Chinese, and Japanese"로 적었으나 앱은 중국어 간체·번체 두 로캘을 제공한다. |
| `README.md`/`README.ko.md` | 충돌 검토, Orphan 정리, SMB 자동 마운트, 추가 소스(카메라 다중 슬롯) 언급이 양쪽 모두 없다. |
| `docs/synctask.md` ↔ `docs/synctask.ko.md` | 영어판은 "Deleted-item finder"/orphan을 2회 언급, 한국어판은 "orphan" 용어 없이 풀어 씀(내용은 대응). 한국어판 제목이 영어 "SyncTask Guide", "Watch Mode" 절 제목도 영어. 이미지 대체 텍스트가 한국어판에서도 영어. |
| `docs/synctask*.md` ↔ 앱 | 예약 실행, 충돌 검토, 추가 소스, SMB 대상, UUID 소스 추천 절이 없다. "Task Card Controls" 7개 항목에 편집·삭제·로그 버튼이 빠져 있다. |
| `manual/*.png`, `manual/synctask-setup.gif` | PNG 4장 중 2장을 열어 봤다. 영어 UI이고, 작업 추가 폼이 접히는 구역 없는 옛 평면 배치라 추가 소스·저장 규칙·복사 기록 건너뛰기·복사 후 검증 항목이 없다. 창 제목도 "Sync Watcher"다. 나머지 2장과 GIF는 열어 보지 않았다. |
| `PRIVACY.md` ↔ `PRIVACY.ko.md`, `TERMS.md` ↔ `TERMS.ko.md`, `TRADEMARKS`, `BRAND_ASSETS`, `docs/mcp` | 절 구조·줄 수·최종 업데이트 날짜(PRIVACY 2026-10-12, TERMS 2026-08-12)가 일치. 쌍마다 URL·이메일·숫자·날짜·코드 표기를 뽑아 비교했고 실질 차이는 없었다(차이는 한국어 "제3자"의 숫자, `docs/mcp.ko.md`의 번역된 UI 레이블뿐). 문장 단위 법률 검토는 하지 않았다. |

## 4. 테스트

### 4.1 프런트엔드 커버리지 (vitest + v8)

명령: `npx vitest --coverage --run` (저장소의 `test:coverage`와 동일. 이 환경에서는 `pnpm tauri`류가 중단되는 문제가 있어 `npx`로 실행)

| 모듈 | 전 (구문 / 분기) | 후 (구문 / 분기) | 추가한 테스트 |
| --- | --- | --- | --- |
| 전체 | 72.2 / 64.5 | 76.9 / 69.0 | 새 파일 10개와 기존 파일 6개에 142개(예상 실패 1개 포함) |
| `src/hooks/useSyncTaskStatus.ts` (진행률·세션 집계) | 58.2 / 41.8 | 99.0 / 89.1 | `useSyncTaskStatus.sessions.test.ts` (23) |
| `src/hooks/useExclusionSets.ts` | 57.6 / 41.4 | 94.9 / 75.9 | `useExclusionSets.mutations.test.ts` (10) |
| `src/context/DistributionContext.tsx` | 17.2 / 0.0 | 96.5 / 75.0 | `DistributionContext.test.tsx` (10, `distributionPolicy`·`pathAccess` 포함) |
| `src/views/sync-tasks/SyncTaskList.tsx` (진행률 표시) | 58.6 / 53.5 | 89.7 / 85.3 | `SyncTaskList.progress.test.tsx` (10) |
| `src/views/sync-tasks/helpers.ts` | 57.1 / 51.9 | 100 / 100 | `helpers.validation.test.ts` (21) |
| `src/components/settings/ExclusionSetsManager.tsx` | 측정 안 됨(테스트 없음) | 100 / 87.5 | `ExclusionSetsManager.test.tsx` (6) |
| `src/components/ui/*` | 70.2 / 61.4 | 79.2 / 72.1 | `DialogSurface.test.tsx` (9), `Toast.test.tsx` (8), `ConfirmModals.a11y.test.tsx` (7) |
| `src/locales/*` | 검사 없음 | 키·변수·미번역 상시 검사 | `locales.parity.test.ts` (26) |
| 기존 파일에 추가 | | | `SyncResultView.test.tsx` (+3), `VolumeCard.test.tsx` (+2), `useSettings.test.tsx` (+1), `SyncTasksView.actions.test.tsx` (+1), `BackendRuntimeBridge.test.tsx` (+1), `RecurringSchedulesView.test.tsx` (+3), `DialogSurface.test.tsx` (+1) |

전체 수치는 마지막 커밋 기준으로 다시 잰 값이다. 모듈별 수치는 검토 후 수정(토스트·대화상자·M1 테스트) 직전에 잰 값이라 소수점 단위로 다를 수 있다.

아직 덮이지 않은 위험 모듈(제안, 위험 큰 순):

| 모듈 | 구문 / 분기 | 덮이지 않은 것 |
| --- | --- | --- |
| `src/views/sync-tasks/useSyncTaskFormController.ts` | 48.7 / 36.0 | UUID 소스 선택, 추가 소스(다중 슬롯) 편집, SMB 마운트 캡처, 폴더 선택 실패 경로 |
| `src/views/sync-tasks/useSyncTaskActions.ts` | 66.2 / 67.3 | dry-run 재사용 실패 후 재실행, 삭제·강제 복사 확인 흐름의 일부 분기 |
| `src/components/features/LicenseActivation.tsx` | 45.4 / 59.5 | StoreKit 구매·복원, 키 제거 |
| `src/views/SettingsView.tsx` | 51.4 / 46.5 | 대부분의 변경 핸들러 |
| `src/views/sync-tasks/SyncTaskFormModal.tsx` | 56 / 65 | 추가 소스 편집 UI, SMB 입력 |
| `src/components/runtime/BackendRuntimeBridge.tsx` | 76.5 / 57.3 | 주의(attention)·자동 unmount 이벤트 일부 분기 |
| `src/components/ui/YamlEditorModal.tsx` | 60.0 / 43.5 | 오류 위치로 이동, 외부 편집기 열기 |
| `src/hooks/useRemovableVolumes.ts`, `src/i18n.ts`, `src/components/ui/Tooltip.tsx` 일부 | 측정 안 됨 / 낮음 | 테스트가 불러오지 않는 파일은 표에 나오지 않는다 |

제안: `vitest.config.ts`의 `coverage.include: ['src/**/*.{ts,tsx}']`를 지정해 테스트가 없는 파일도 0%로 드러나게 한다. 설정 변경이라 이번에는 하지 않았다.

### 4.2 Rust (`cargo test`)

Rust 커버리지 도구(`cargo-llvm-cov`, `tarpaulin`)가 설치돼 있지 않아 수치는 없다. 모듈별로 코드와 기존 테스트를 읽어 빈틈을 정리하고 테스트를 추가했다. 모든 테스트는 `tempfile` 임시 디렉터리만 쓴다.

| 테스트 수 | 전 | 후 |
| --- | --- | --- |
| 통과 | 412 | 482 |
| `#[ignore]` (결함 재현, 이유 문자열 포함) | 0 | 3 |

| 영역 | 파일 | 기존에 덮던 것 | 추가한 테스트 | 남은 빈틈(제안) |
| --- | --- | --- | --- | --- |
| 동기화 엔진: 복사·충돌·삭제 전파·재개·진행률 | `src-tauri/src/sync_engine/engine.rs` | 61개: 기본 복사, 대상이 더 새로운 충돌, 제외 패턴, 스캔 취소, orphan 찾기·삭제 기본, 저장 규칙, 다중 소스 | 25개(3개 ignore): 두 번째 실행은 아무것도 복사하지 않음, 체크섬 모드가 같은 크기·같은 mtime의 내용 변경을 감지, 부분 실행 후 나머지만 복사, 복사 중 취소 후 재실행, 잘린 대상을 동기화된 것으로 보지 않음, 복사 진행률 합계와 완료, 복사 후 검증 성공 경로, 소스에 없는 대상 파일을 지우지 않음, orphan 삭제가 절대 경로·탈출 경로를 건너뜀, 소스 심볼릭 링크를 따라가지 않음, Orphan 정리가 링크 자체만 지움(파일 링크, 폴더 링크, 대상 루트 링크, 대상 밖 링크, 끊어진 링크, 끝에 `/`가 붙은 링크), 링크를 거치는 경로와 대상 루트 자체는 건너뜀, 링크를 폴더로 표시하지 않음, 대상이 없을 때 dry-run이 대상을 만들지 않음 | `VerificationFailed` 분기는 결함 주입 지점이 없어 테스트 불가. 오류 종류를 문자열("Verification failed")로 고른다. |
| 파일 감시 이벤트 | `src-tauri/src/watcher.rs` | 4개: 디바운스 한 번, 시작·중지, 소스 스냅샷 | 10개: 분리된 버스트는 콜백도 분리, 경로 중복 제거와 마지막 이벤트 종류, 경로 없는 이벤트 무시, 송신자 끊김 시 종료, 취소 후 콜백 없음, 디바운스 대기 중 취소, notify 종류 매핑, 없는 경로 감시 실패, 재시작 시 경로 교체 | 감시 이벤트에 시스템 메타데이터·제외 패턴 필터가 없다(R4). 실제 FSEvents 테스트 없음. |
| 카메라 다중 슬롯·카메라 식별 | `src-tauri/src/camera_identity.rs` (+ 엔진의 다중 소스) | 9개: EXIF 일련번호, 손상 데이터, 폴더 서명 | 7개: 최신 5장만 읽음, 가장 큰 번호의 DCIM 폴더 우선, 숨김·비이미지 건너뜀, 짧은·소문자·비ASCII 폴더명 정규화, 같은 카메라의 카드 두 장이 같은 식별 근거를 가짐(슬롯 구분 불가를 고정) | 폴더 32개·항목 4096개 상한 미검증. 다중 소스 감시 시작 경로는 `AppHandle`이 필요. |
| 날짜 형식 규칙 | `src-tauri/src/save_rules/template.rs`, `metadata.rs`, `mod.rs` | 21개: 토큰 렌더링, EXIF·MP4·사이드카 파싱 | 13개: `{MM}`(월)과 `{mm}`(분) 구분과 0 채움, 토큰 대소문자, 연말·윤년 경계, 불가능한 EXIF 날짜 거부, RFC 3339 오프셋, 잘못된 사이드카, 수정일 기준 모드, 자정을 넘는 촬영 시각, 내장 프리셋이 언어와 무관하게 ISO 순서 | Rust에는 로캘별 날짜 코드가 없다(형식 고정, `saveRules.tokensDateHelp`의 설명과 일치). UTC 영상 시각과 mtime 유래 날짜는 프로세스 시간대에 의존. EXIF 오프셋·서브초는 읽지 않음. |
| 주의(attention) 이벤트 | `src-tauri/src/lib.rs` `request_dialog_attention`, 프런트 `useDialogAttention` | 백엔드 2개(검토 창 자동 열기·재사용), 프런트 3개 | 없음(추가 가치 낮음) | 이미 포커스된 경우의 분기, Dock 바운스는 MockRuntime에서 관찰 불가 |
| 설정 마이그레이션 | `src-tauri/src/config_store.rs` | 24개: 정규화, 레거시 세트, 자격 증명 제거, 토큰 채움 | 11개: 손상 파일은 파싱 오류를 내고 원본을 건드리지 않음, 읽을 수 없는 파일을 기본값으로 덮어쓰지 않음, 읽기 전용 디렉터리에서 패닉 없음, 빈 파일은 기본값 생성, 옛 설정 파일의 값 유지와 새 필드 채움, 변경 없는 로드는 파일을 다시 쓰지 않음, 최소 레거시 작업 레코드 왕복, 원자적 저장이 임시 파일을 남기지 않음 | 스키마 버전이 없다(serde 기본값 + 정규화 후 재기록). `security_scoped.rs`의 레거시 채널 가져오기는 테스트 0개. 옛 파일의 모르는 필드는 재기록 때 사라진다(현재 동작으로 고정). |
| 오류 경로 | `engine.rs`, `lib_tests.rs` | 2개 | 7개: 읽을 수 없는 소스 파일만 실패하고 나머지는 복사, 읽기 전용 대상 디렉터리, 없는 루트는 복사 전에 실패, 계획 후 소스 파일·소스 루트가 사라짐(볼륨 분리), 대상 사전 점검의 권한 오류 | 디스크 가득(ENOSPC) 분류가 없다(R5). |

(2026-12-26 갱신: R2·R3도 고쳐 두 재현 테스트의 ignore를 풀었다. 남은 `#[ignore]`는 R6 1개다. 아래는 점검 당시의 기록이다.) Rust에서 드러난 결함 R1~R8은 2절의 심각도 표에 있다(High: R1(수정함) / Medium: R2~R5 / Low: R6~R8). `#[ignore]` 3개는 R2, R3, R6의 재현 테스트이고, `cargo test --lib -- --ignored`로 돌리면 결함을 가리키는 단언에서 실패한다("interrupted file must be completed by the next run", `Permission denied (os error 13)`, `left: 2, right: 3`). R1의 재현 테스트 6개는 수정과 함께 ignore를 풀어 일반 테스트로 통과한다.

### 4.3 접근성 화면별 점검표

점검 방법: TypeScript 컴파일러 API로 JSX를 파싱해 이름 없는 버튼·레이블 없는 입력·클릭 가능한 비대화형 요소를 찾고, 각 화면 코드를 읽어 확인했다. 색 대비는 `src/index.css` 토큰으로 계산했다. 실행 중인 앱에서 VoiceOver로 듣는 확인은 하지 못했다.

범례: ✅ 문제없음 / 🔧 이번에 수정 / ⚠️ 제안으로 남김

| 화면·구성요소 | 시맨틱·ARIA | 키보드·포커스 | 라이브 리전 | 대비·색 의존 | 동작 줄이기 | 폼 레이블·오류 |
| --- | --- | --- | --- | --- | --- | --- |
| 사이드바 (`layout/Sidebar.tsx`) | ✅ `nav`, `button`, `aria-current` | ✅ | 해당 없음 | ✅ 활성 항목은 색+그림자+`<` 표시 | 🔧 `animate-pulse` 전역 규칙으로 정지 | 해당 없음 |
| 대시보드 (`DashboardView`, `VolumeCard`) | 🔧 사용량 `role="meter"`(용량 미상은 `img`) | ✅ | ✅ 로딩 `aria-label` 기존 | ✅ | 🔧 | 해당 없음 |
| 동기화 작업 목록 (`SyncTaskList`) | 🔧 아이콘 버튼·배지 이름 | ✅ 모두 `button` | 🔧 QUEUED `role="status"` | 🔧 상태 문구 대비, 배지 텍스트화 | 🔧 | 해당 없음 |
| 작업 편집 (`SyncTaskFormModal`) | ✅ 기존 `role="dialog"` + FocusTrap | ✅ Esc, 포커스 트랩 | ⚠️ 저장 실패는 토스트에 의존 | ✅ | 🔧 | 🔧 입력 12곳 이름 부여. ⚠️ `required` 오류는 브라우저 기본 말풍선 |
| 동기화 결과 / Dry Run 결과 | 🔧 `progressbar`, 상태 `status` | ✅ 트리 펼침 버튼 이름 기존. ⚠️ L4 | 🔧 완료·실패 알림 | ✅ | 🔧 | 해당 없음 |
| 작업 로그 (`TaskLogsModal`) | 🔧 버튼 이름, `aria-pressed` | ⚠️ L4 | 🔧 로딩 `status`. ⚠️ 새 로그 줄은 알리지 않음(의도적으로 조용히) | ✅ 로그 수준은 `[ERROR]` 텍스트 병기 | 🔧 | 해당 없음 |
| Orphan 파일 (`OrphanFilesModal`) | ✅ | ✅ | ⚠️ 검색 결과 수 변화 알림 없음 | ✅ | 🔧 | 🔧 검색 입력 이름·포커스 표시 |
| 충돌 검토 창 (`ConflictReviewWindow`) | 🔧 확인 창 `alertdialog` | 🔧 항목 선택을 버튼으로 | ⚠️ 처리 결과는 토스트에 의존(이제 알림됨) | ✅ | 🔧 | 🔧 체크박스 이름 |
| 예약 실행 (`RecurringSchedulesView`) | 🔧 편집 창 `dialog` | 🔧 포커스 트랩·Esc | 🔧 검증 오류 `role="alert"` | ✅ | 🔧 | ✅ 기존 `aria-label` 13곳 |
| 활동 로그 (`ActivityLogView`) | ✅ | ✅ | ⚠️ 새 항목 알림 없음 | 🔧 빈 상태 문구 대비 | 🔧 | 해당 없음 |
| 설정 (`SettingsView`, 제외 세트, 저장 규칙) | 🔧 | ✅ | ⚠️ 설정 저장 결과 알림 없음(즉시 반영 방식) | ✅ | 🔧 | 🔧 Select 4, Switch 3, 입력 2, 제외 세트 입력 4 |
| 도움말 / 정보 (`HelpView`, `AboutView`) | ✅ 제목 구조 | ✅ | 해당 없음 | ✅ | 🔧 | 해당 없음 |
| 라이선스 (`LicenseActivation`) | 🔧 `dialog`, 닫기 버튼 이름 | 🔧 | 🔧 오류 `role="alert"` | ✅ | 🔧 | 🔧 키 입력 이름, 오류 연결, 포커스 표시 |
| 업데이트 (`UpdateChecker`) | 🔧 `dialog`, `progressbar` | 🔧 | 🔧 설치 중 `status`, 오류 `alert` | ✅ | 🔧 | 해당 없음 |
| 확인 창 4종 (`InlineDialog`, `CancelConfirm`, `AutoUnmountConfirm`, `FirstRunIntro`) | 🔧 | 🔧 | `alertdialog`로 즉시 알림 | ✅ | 🔧 | 해당 없음 |
| 검증 오류 / 소스 추천 창 | 🔧 | 🔧 | 🔧 | ✅ | 🔧 | 해당 없음 |
| YAML 편집기 (`YamlEditorModal`) | ✅ Mantine `Modal` | ✅ | ✅ 기존 `alert`/`status` | ✅ | ✅ Mantine | ✅ 기존 `aria-label` |
| 토스트 | 🔧 | 🔧 닫기 버튼 이름 | 🔧 숨은 `status`/`alert` 리전 | ✅ 아이콘+색+문구 | 🔧 | 해당 없음 |
| 시작 진행 / 부팅 화면 | 🔧 | 해당 없음 | 🔧 | ⚠️ L6 | 🔧 | 해당 없음 |
| 툴팁 | ✅ `role="tooltip"`, `aria-describedby` | ⚠️ L3 | 해당 없음 | ✅ | ✅ | 해당 없음 |

색 대비 계산값 (`src/index.css` 토큰, WCAG AA 본문 4.5:1):

| 조합 | 밝은 테마 | 어두운 테마 |
| --- | --- | --- |
| `--text-secondary` on bg-primary / secondary / tertiary | 10.37 / 9.10 / 8.42 | 8.13 / 7.49 / 6.01 |
| `--text-tertiary` on bg-primary / secondary / tertiary | 5.74 / 5.04 / 4.66 | 5.47 / 5.04 / **4.05** |
| `--accent-*-text` (main / success / warning / error) on bg-primary | 6.77 / 6.31 / 6.50 / 6.69 | 8.25 / 10.75 / 13.25 / 8.15 |
| 흰 글자 on `--accent-main` / `--accent-error` / `--accent-info` | 4.98 / 4.51 / 6.57 | 같음 |
| 검은 글자 on `--accent-warning` / `--accent-success` | 14.73 / 11.96 | 같음 |
| `--border-main` on bg-primary (비텍스트 3:1) | 21.0 | 3.65 |

## 5. 검증 기록

| 검사 | 명령 | 결과 |
| --- | --- | --- |
| 타입 검사 | `npx tsc --noEmit` | 오류 0 |
| Lint | `npx eslint . --ext .ts,.tsx` (`lint:check`) | 오류 0, 경고 0 |
| 프런트엔드 테스트 | `npx vitest --run` | `Test Files  62 passed (62)`, `Tests  486 passed \| 1 expected fail (487)` |
| 프런트엔드 커버리지 | `npx vitest --coverage --run` | 구문 76.90% (3477/4521), 분기 69.01% (2165/3137), 함수 78.02% (845/1083), 줄 76.96% (3375/4385) |
| Rust 테스트 | `cd src-tauri && cargo test` | `test result: ok. 482 passed; 0 failed; 3 ignored` (lib), bin·doc 테스트 0개. `cargo test --lib -- --ignored`는 3개 모두 기대대로 실패. `cargo clippy --all-targets` 경고 0 |
| 로캘 대조 | 일회용 스크립트 + `locales.parity.test.ts` | 누락 0, 변수 불일치 0, 중복 0 |

하지 못한 검증:

- VoiceOver 낭독, 그리고 실제 앱 창에서의 Tab 순서. 창을 백그라운드로 조작해 Tab 입력의 결과를 화면으로 확인하지 못했다(8.5).
- R1 수정 뒤의 동작을 실제 앱 화면에서 보는 것. 임시 디렉터리 테스트 10개가 근거다. 링크가 목록에 파일 아이콘으로 나오는지, 삭제 뒤 결과 문구가 "파일 1개"로 나오는지는 화면으로 보지 못했다.
- R2를 앱 화면에서 재현하는 것. 앱에서 두 번 시도했지만 내장 SSD에서 복사가 취소보다 먼저 끝났다. 같은 엔진을 쓰는 `sync-cli`로는 재현했다(8.4). 앱이 잘린 파일을 충돌 검토에 올리는지는 화면으로 보지 못했고 엔진 테스트와 코드로만 판단했다.
- `verify.sh`. `/tmp/sync-test`를 `rm -rf`하므로 실행하지 않았다.
- Rust 커버리지 수치. `cargo-llvm-cov`/`tarpaulin`이 설치돼 있지 않고 도구 추가는 범위 밖이라, Rust 쪽은 코드와 기존 테스트를 읽어 빈틈을 정리했다.
- 새 es/ja/zh/zh-TW 번역의 원어민 검수.
- 동작 줄이기를 켠 화면(회전 표시 예외 포함).
- 자동으로 뜨는 창(업데이트, 자동 unmount 확인, 소스 추천)이 입력 도중 열릴 때의 동작. 실제 앱에서 이 창들을 띄울 조건을 만들지 못했다(7절 4회차).
- M4의 "레이블 없는 입력 0곳"은 커밋하지 않은 일회용 스캔의 결과라 다시 돌려 볼 수 없다. Mantine `Select`·`Switch`에 준 `aria-label`이 실제 입력 요소에 전달되는지는 따로 확인하지 않았다.

App Store 심사 관문과 ADR 판단:

- `docs/app-store-launch-checklist.md`와 ADR-0021을 읽은 뒤 `LicenseActivation.tsx`, `UpdateChecker.tsx`, 시작 화면을 고쳤다. 바꾼 것은 ARIA 속성, 포커스 처리, Esc 닫기뿐이고 배포 채널 분기, 업데이트, 구매·라이선스, 샌드박스 로직은 건드리지 않았다.
- 이번에 한 변경(`DialogSurface`, 동작 줄이기 CSS와 `MotionConfig`, R7의 취소 확인)은 구조 결정이 아니어서 ADR을 쓰지 않았다.
- R1은 사용자가 "링크만 삭제"를 골라 고쳤고, 결정을 `docs/adr/ADR-20261223-0042-OLK-orphan-cleanup-deletes-the-link-not-its-target.md`에 적었다(ADR-0003의 정리 절차와 ADR-0030의 링크 규칙을 잇는다). `docs/adr/index.json`은 `adr-index` 스킬이 이 환경에 없어 기존 형식에 맞춰 손으로 추가했다.
- R2를 고치는 일은 복사의 의미를 바꾼다(ADR-0005, ADR-0006, ADR-0030과 맞물림). 2026-12-26에 `docs/adr/ADR-20261226-0044-ATC-write-copies-to-a-temporary-file-then-replace.md`로 결정하고 고쳤다.

## 6. 후속 제안 (우선순위순)

1. (2026-12-26 완료) R2와 R3은 ADR-0044로 고쳤다. R5(오류 종류 구분)는 남아 있다. Orphan 삭제를 영구 삭제 대신 휴지통으로 보내는 것은 별도 결정이다.
2. M12: 취소/실패를 문자열이 아닌 구조화된 종료 상태로 판별.
3. M13: 디스크 가득·권한 없음·볼륨 분리 오류를 `errors.*` 키로 매핑해 사용자 언어로 안내하고, 제외 세트 저장 실패를 토스트로 알림.
4. `useSyncTaskFormController`/`useSyncTaskActions` 테스트(다중 슬롯 추가 소스, SMB 마운트 캡처).
5. `cargo-llvm-cov` 도입과 `vitest` `coverage.include` 지정으로 커버리지 수치를 CI에서 추적.
6. M14: 날짜·시각 포맷을 앱 언어에 맞출지 결정.
7. 문서: README 요구 사항 버전, 영어 README의 개발 절, SyncTask 가이드의 누락 기능, 스크린샷 갱신.
8. 쓰이지 않는 번역 키 79개 정리, 복수형 키 도입.

## 7. 자체 코드 리뷰 기록

PR을 열기 전에 기준 커밋 대비 diff를 독립 리뷰어(리뷰 전용 하위 에이전트)에게 맡기고, 발견을 고친 뒤 다시 리뷰하는 과정을 반복했다.

### 1회차

프런트엔드·번역 diff와 Rust diff·보고서를 리뷰어 둘이 나눠 봤다. High는 없었다.

| 심각도 | 발견 | 조치 |
| --- | --- | --- |
| Medium | `DialogSurface`의 시작 지점에 포커스가 있을 때 Shift+Tab이 포커스 트랩에 잡히지 않아 대화상자 밖으로 나갈 수 있었다. | 수정. 시작 지점에서의 Shift+Tab을 마지막 컨트롤로 보낸다. 테스트 추가 |
| Medium | `SyncTaskSourceRecommendationBridge`에서 `t`를 콜백 의존성에 넣어, 언어·테마를 바꾸면 추천을 다시 불러와 닫아 둔 소스 검토 창이 다시 열렸다. | 수정. `t`를 ref로 읽는다. `BackendRuntimeBridge`의 같은 형태도 ref로 바꿈 |
| Medium | R2 재현 테스트가 손으로 만든 잘린 파일을 써서, 제안한 수정(임시 파일 후 rename)을 해도 통과할 수 없었다. | 수정. 실제 복사를 중간에 끊는 방식으로 다시 씀 |
| Medium | 보고서 R7이 결함 범위와 "이벤트 유실 없음" 근거를 과장했다. | 수정. 문구를 좁히고 기존에 있던 재시작 틈을 따로 적음 |
| Low | 감시 토글의 `aria-pressed`와 뒤집히는 레이블이 서로 모순됐다. | 수정. `aria-pressed` 제거 |
| Low | 용량을 모르는 볼륨이 `aria-valuenow` 없는 `role="meter"`였고 테스트가 그 상태를 고정했다. | 수정. `role="img"`로 노출, 테스트 갱신 |
| Low | 오류·경고 토스트가 `aria-live` 컨테이너 안의 `role="alert"`라 두 번 읽힐 수 있었다(추정). | 수정. 숨은 라이브 리전 두 개로 분리 |
| Low | `t`를 쓰는데 의존성에 없는 콜백 2곳(`useSyncTaskFormController`). | 수정 |
| Low | 충돌 검토 창에 `MotionConfig`가 적용되지 않았다. | 수정 |
| Low | Orphan 검색 입력을 `type="search"`로 바꿔 WebKit 기본 모양이 달라질 수 있었다(추정). | 수정. `type="text"` + `role="searchbox"` |
| Low | 디렉터리 심볼릭 링크 재현 테스트가 서로 다른 결함 둘을 한 테스트로 묶었다. | 수정. 둘로 분리 |
| Low | 권한 테스트가 패닉 시 지울 수 없는 임시 폴더를 남길 수 있었다. | 수정. drop 가드로 권한 복구 |
| Low | 보고서 수치 불일치(쓰이지 않는 `help.*` 키 19→21, M3의 키 수 표현, R2 줄 범위, R4의 위치). R1에 영향 범위가 대상 폴더 안으로 한정된다는 설명이 없었다. | 수정 |
| Low | zh-TW·ja 새 문구의 용어가 기존과 일부 다르다(開啟/打開, 転送元/ソース). | 수정 안 함. 해당 로캘 파일이 원래 두 표현을 섞어 쓰고 있어 3.3의 사람 판단 항목으로 둠 |
| Low | 권한 기반 테스트는 root로 돌리면 결과가 뒤집힌다. 감시자 테스트 일부는 시간 여유(60~240 ms)에 의존한다. 번역 대조 테스트는 문자열 전체가 같을 때만 잡는다. 컴포넌트 테스트는 `t`를 모킹해 잘못된 키를 잡지 못한다. | 수정 안 함. 알려진 한계로 기록 |

### 2회차

1회차 수정 커밋과 전체 diff, 보고서를 새 리뷰어가 다시 봤다. High·Medium은 없었다.

| 심각도 | 발견 | 조치 |
| --- | --- | --- |
| Low | 토스트의 숨은 `status`/`alert` 리전은 기본이 `aria-atomic="true"`라, 토스트가 쌓이면 앞선 문구까지 다시 읽힐 수 있었다(추정). | 수정. `aria-atomic="false"`로 두고 역할과 중복되는 `aria-live`를 뺌 |
| Low | 보고서 4.2 표의 `#[ignore]` 수(5)와 `MotionConfig` 줄 번호가 1회차 수정 뒤의 코드와 맞지 않았다. | 수정 |
| Low | QUEUED 배지, 로그 로딩, 업데이트 설치 중 표시는 내용과 함께 삽입되는 `role="status"`라 스크린 리더가 읽지 않을 수 있다(추정). | 수정 안 함. 실제 VoiceOver 확인이 필요해 제안으로 남김 |
| Low | 대화상자 배경을 클릭해 포커스가 `body`로 간 뒤의 Shift+Tab은 따로 처리하지 않는다(추정, 기존 `SyncTaskFormModal`도 같음). | 수정 안 함. 실행 중인 앱에서 확인 후 판단 |
| Low | 제외 세트 화면의 패턴 문법 도움말이 번역 키로 바뀌면서 `*`, `**` 등의 `<code>` 서식이 사라졌다. | 수정 안 함. 문구는 그대로이고 모양만 달라짐. `<Trans>`로 되살릴 수 있음 |

### 3회차

2회차 수정분(토스트, 보고서)만 새 리뷰어가 봤다. 코드 결함은 없었고 테스트 보강 한 건이 나왔다.

| 심각도 | 발견 | 조치 |
| --- | --- | --- |
| Low | 토스트 테스트가 `aria-atomic` 속성만 확인해, 앞선 토스트를 닫을 때 남은 알림 노드가 다시 쓰이는(다시 읽히는) 회귀를 잡지 못했다. | 수정. 닫은 뒤에도 남은 노드가 같은 요소인지 확인하는 테스트 추가 |

3회차에서 제품 코드에 대한 발견이 없어 여기서 반복을 멈췄다(최대 5회 중 3회).

### 4회차 (독립 검증)

다른 세션의 독립 검증자가 `b6ee224` 기준으로 PR을 다시 봤다. 지적을 하나씩 확인해 맞는 것만 반영했다.

| 지적 | 확인 | 조치 |
| --- | --- | --- |
| R1의 범위가 좁게 적혔다(대상 루트·상위 폴더 링크, 모든 링크가 폴더로 표시, 끊어진 링크는 삭제 불가) | 임시 디렉터리 테스트 3개를 새로 써서 모두 재현됨 | 보고서 R1 수정, `#[ignore]` 재현 테스트 3개 추가. 결함 자체는 고치지 않음(이후 5회차에서 수정) |
| R2는 앱에서 충돌로 드러나고 수동으로 복구되므로 Medium | 동의 | Medium으로 옮김. `sync-cli`의 무표시(이후 실제 실행으로 확인, 8.4)와 같은 초 예외(코드로만 판단)를 추가. `sync-cli` 경로는 조용한 미완성 백업이라 그 경로만은 High에 해당한다고 R2에 적음 |
| 접근성·번역 항목은 데이터 영향이 없어 한 단계 낮다 | 동의. 심각도 기준을 2절 머리에 적음 | H1~H3은 Medium, M1·M2·M3·M5·M8·M11은 Low로 옮김 |
| 전역 동작 줄이기 규칙이 로딩 회전 표시와 깜빡임도 멈춘다 | 맞음(`src/index.css`) | 회전 표시는 예외로 두어 계속 돈다. 깜빡임은 문구가 함께 보여 그대로 멈춤 |
| 예약 편집 창이 Esc 한 번에 입력을 잃는다 | 맞음 | 입력이 바뀐 뒤에는 Esc를 무시. 테스트 3개 |
| Esc로 닫히는 창이 9개 늘었는데 하나만 적혔다 | 맞음 | H1에 9개를 모두 적음 |
| H1이 배경 클릭 뒤 Tab이 새는 틈을 숨긴다 | 검증 시점에는 맞았고 이후 `55865bd`에서 고쳐짐 | H1 문구를 현재 상태로 고침 |
| 번역 대조 테스트가 새 관문인데 사용법이 부족하다 | 맞음 | 테스트 주석과 실패 메시지, 3.1에 허용 목록 사용법 추가 |
| zh-TW 수치(13이 아니라 12), "영어와 동일" 수치의 기준 | 다시 세어 확인 | H3과 3.1 수정 |
| 저장소 루트의 점검용 파일이 커밋에 섞일 수 있다 | 해당 파일은 지웠고 커밋에 없음 | 조치 없음 |

동의하지 않은 것 하나: 자동으로 뜨는 창(업데이트, 자동 unmount 확인, 소스 추천)이 열릴 때 포커스를 가져오는 동작은 그대로 둔다.

- 이 창들은 화면 전체를 덮는 모달이다. 포커스를 뒤에 두면 보이지 않는 입력란에 계속 타이핑하게 되고, 스크린 리더 사용자는 창이 뜬 것을 알 수 없다. 모달이 포커스를 가져오는 것이 WAI-ARIA 대화상자 패턴이다.
- 포커스는 버튼이 아니라 패널 맨 앞의 중립 지점에 놓이므로, 타이핑하던 글자나 Enter·Space가 "업데이트"나 "unmount"를 누르지 않는다. 이 세 창 안에 다른 자동 포커스 지정은 없다.
- 창을 닫으면 포커스가 타이핑하던 입력란으로 돌아가고 입력한 내용은 남는다(`DialogSurface.test.tsx` "gives a text field its focus and text back when a dialog opened over it closes").
- 남는 불편: 창이 떠 있는 동안 친 글자는 버려지고, 그때 Esc를 누르면 창이 닫힌다. 이를 없애려면 입력 중에는 창 띄우기를 미루는 방식이 필요한데, 알림 시점을 바꾸는 일이라 제안으로 남긴다.
- 실제 앱에서는 확인하지 못했다. 세 창 모두 띄울 조건(업데이트 서버 응답, 볼륨 unmount 요청, UUID 추천)을 임시 환경에서 만들지 못했다.

이번 회차의 수정분은 다른 리뷰어의 재검토를 받지 않았다. 작성자가 diff를 한 번 다시 읽고 전체 검사(5절)를 다시 돌린 것이 전부다.

### 5회차 (R1 수정, 사용자 결정)

사용자가 R1의 수정 방식으로 "링크만 삭제"를 골랐다. 재현 테스트 6개의 ignore를 풀고 새 테스트 4개를 더해 10개가 실패하는 것을 먼저 확인한 뒤 고쳤다.

| 심각도 | 발견 | 조치 |
| --- | --- | --- |
| High | 테스트를 쓰다 드러남: 빈 경로나 `.`를 넘기면 링크가 없어도 대상 루트 전체가 지워졌다. 명령 쪽 검사는 절대 경로와 `..`만 걸렀다. | 수정. 이름 구성 요소가 없는 경로는 건너뜀 |
| Medium | 처음 계획(부모만 `canonicalize`)은 `링크/파일` 형태의 경로로 링크 너머의 파일을 여전히 지울 수 있었다. | 수정. `canonicalize`를 쓰지 않고, 중간 단계가 실제 폴더가 아니면 건너뜀 |
| Low | 링크 삭제를 파일로 셀지 폴더로 셀지 정해져 있지 않았다. | 파일 1개로 셈. ADR에 적음 |

푸시한 뒤 결론을 알려 주지 않은 독립 리뷰어에게 커밋 diff와 ADR만 주고 다시 보게 했다. 대상 밖, 대상 루트, 링크가 가리키는 곳이 지워지는 입력은 찾지 못했다(High·Medium 없음). 실제 폴더와 그 폴더를 가리키는 링크를 함께 고른 경우, 폴더와 하위 항목을 함께 고른 경우, 폴더 안에 대상 밖을 가리키는 링크가 있는 경우를 임시 디렉터리 테스트로 돌려 삭제와 집계가 맞는 것을 확인했다. 남긴 지적은 모두 Low이고 고치지 않았다(제안).

| 심각도 | 독립 리뷰의 지적 | 조치 |
| --- | --- | --- |
| Low | 같은 항목이 `a`와 `./a`로, 또는 대소문자만 다르게 두 번 들어오면 건너뜀 수가 1 늘어난다(`engine.rs:1939-1955`). 화면은 이런 경로를 보내지 않고, 이번 수정 이전부터 있던 동작이다. 잘못 지워지는 것은 없다. | 제안 |
| Low | 중간 폴더를 읽을 수 없으면(권한 없음) 실패가 아니라 건너뜀으로만 집계된다(`engine.rs:1926-1932`). 마지막 단계의 오류는 실패로 보고하므로 두 단계가 다르다. | 제안. ADR 결정 2에 현재 동작을 적음 |
| Low | 목록의 폴더 판정이 파일이 아닌 항목마다 한 번씩 더 조회하고, 그동안 취소가 듣지 않는다(`engine.rs:1837-1849`). 코드로만 판단. | 제안 |

이번 수정 밖의 관찰 하나: 실제 폴더를 지우면 제외 패턴 때문에 목록에 나오지 않은 그 안의 항목도 함께 지워진다. 이전부터의 동작이고 확인하지 않았다. 확인과 삭제 사이에 다른 프로세스가 폴더를 링크로 바꿔치기하는 경우는 막지 못한다(ADR-0042의 trade-off, ADR-0030과 같은 한계).

### 6회차 (PR 자동 리뷰 지적)

PR의 자동 리뷰가 P2 한 건을 남겼다. 맞는 지적이라 고쳤다.

| 심각도 | 지적 | 조치 |
| --- | --- | --- |
| Medium | 첫 실행 안내(`z-[120]`)가 떠 있는 동안 소스 추천 창(`z-50`)이 뒤에서 열리면, 가려진 추천 창이 포커스를 가져가 Tab이 보이지 않는 컨트롤 사이를 돈다. `DialogSurface`마다 포커스 가둠이 무조건 켜져 있었다. | 수정(`src/components/ui/DialogSurface.tsx`). 열린 대화상자 중 쌓임 순서(z-index, 같으면 문서 순서)가 맨 위인 하나만 처음 포커스를 받고 가둔다. 아래 창으로 간 포커스는 맨 위 창으로 되돌리고, 맨 위 창이 닫히면 남은 창이 포커스를 받는다. 테스트 2개 추가(수정 전 코드에서는 첫 번째가 실패) |
| Low | 위 수정 뒤 `SyncTaskSourceRecommendationBridge.test.tsx`의 기존 테스트 하나가 실패했다. 백엔드 호출 수를 전부 세는 테스트였고, 창이 열릴 때 보내는 주의 요청이 세기 전에 끼어든 것이다(호출 내용은 전과 같음). | 테스트가 추천 조회 호출만 세도록 고침 |

근거는 happy-dom 테스트이고, 겹친 두 창을 실제 앱이나 브라우저에서 다시 띄워 보지는 못했다. z-index는 계산된 스타일로 읽으므로, 실제 화면의 쌓임 맥락이 중첩된 경우(조상 여러 단계에 z-index)는 가장 가까운 조상 값만 본다.

## 8. 로컬 실기 확인

이 저장소에는 CI가 없어 PR 브랜치를 로컬에서 직접 돌려 확인했다.

### 8.1 빌드와 실행

| 항목 | 명령 | 결과 |
| --- | --- | --- |
| 프런트엔드 빌드 | `CI=true pnpm build` (`tsc && vite build`) | 성공 |
| 앱 번들 빌드 | `npx tauri build --no-sign --bundles app` (식별자·제품명을 점검용 값으로 덮어쓰고 업데이터 산출물 생성을 끔) | 성공. 서명·공증·배포는 하지 않음(ad-hoc 서명 상태) |
| 번들 실행 | `SYNCWATCHER_APP_SUPPORT_DIR`를 임시 폴더로 지정해 실행 | 프로세스가 뜨고 임시 폴더에 `settings.yaml`, `tasks.yaml`, `exclusion_sets.yaml`, `save_rule_templates.yaml`을 만듦. 설치된 앱의 설정은 건드리지 않음 |

점검용 식별자를 쓴 이유는 설치돼 실행 중인 Sync Watcher와 창·설정이 섞이지 않게 하기 위해서다.

### 8.2 확인 방법의 한계

앱 창을 조작하는 권한이 처음에는 없어, 먼저 같은 프런트엔드 코드를 Vite 개발 서버로 띄우고, 백엔드 호출(`invoke`)만 `@tauri-apps/api/mocks`로 대체해 Chromium에서 실제 키보드 입력으로 확인했다(8.3). 점검용 진입 파일은 커밋하지 않았다. 이후 권한을 받아 실제 앱 창에서도 확인했다(8.5). 8.3의 결과만으로는 다음이 보장되지 않는다.

- WKWebView 고유 동작(Tab이 버튼에 멈추는지는 macOS의 키보드 탐색 설정에 따라 다르다)
- VoiceOver가 실제로 읽는 내용
- 백엔드와 연결된 동작(실제 동기화, 파일 선택 창, 알림)

### 8.3 화면별 결과 (브라우저, 백엔드 모킹)

대화상자 10개 중 6개를 열어 확인했다. 나머지 4개는 백엔드 이벤트나 상태가 있어야 열려 모킹 환경에서 띄우지 못했다.

| 화면 | 역할·이름 | 연 직후 포커스 | Tab·Shift+Tab | 연 직후 Shift+Tab | 배경 클릭 뒤 Shift+Tab | Esc와 포커스 복귀 | 결과 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 첫 실행 안내 (`FirstRunIntroModal`) | `dialog`, 이름·설명 있음 | 중립 지점 | 안에서 순환 | 마지막 버튼으로 | 수정 전: 뒤 화면의 버튼으로 나감 → 수정 후 확인 | Esc로 닫힘 | 문제 발견 후 수정 |
| 소스 검토 (`SyncTaskSourceRecommendationModal`) | `dialog`, 이름·설명 있음 | 중립 지점 | 안에서 순환 | 마지막 버튼으로 | 같은 수정 적용 | Esc로 닫힘 | 확인함 |
| 삭제 확인 (`InlineDialogModal`) | `alertdialog`, 이름·설명 있음 | 중립 지점 | 취소 ↔ 확인 순환 | 확인 버튼으로 | 안에 머묾 | Esc는 무시(의도). 취소 뒤 연 버튼으로 복귀 | 확인함 |
| 동기화 시작 확인 (`InlineDialogModal`, 위험 표시) | `alertdialog`. 이름에 경고 이모지가 포함됨 | 중립 지점 | 순환 | 확인 버튼으로 | (삭제 확인과 같은 구성요소) | 확인 뒤 화면이 바뀌어 포커스가 `body`로 감 | 확인함. 포커스가 결과 화면으로 옮겨지지 않는 것은 L4 |
| 라이선스 (`LicenseActivation`) | `dialog`, 이름 있음, 설명 없음 | 중립 지점 | 순환 | 취소 버튼으로 | 안으로 되돌아옴 | Esc로 닫히고 연 버튼으로 복귀 | 확인함 |
| 예약 편집 (`RecurringScheduleModal`) | `dialog`, 이름 있음, 이름 없는 입력 0개 | 중립 지점 | 순환 | 저장 버튼으로 | (같은 구성요소) | Esc로 닫히고 연 버튼으로 복귀 | 확인함. 도움말 툴팁이 포커스로 열릴 때 창 위쪽으로 잘림(기존 동작, L3) |
| 강제 복사 확인 (충돌 검토 창) | `alertdialog`, 이름·설명 있음 | 중립 지점 | 순환 | "예" 버튼으로 | (같은 구성요소) | Esc로 취소되고 해결 호출 0회, 연 버튼으로 복귀 | 확인함 |
| 취소 확인, 자동 unmount 확인, 검증 오류, 업데이트 | | | | | | | 확인 못 함. 실행 중인 동기화·백엔드 이벤트·업데이트 응답이 필요 |
| 토스트 | 숨은 `status`·`alert` 리전이 접근성 트리에 항상 있음 | | | | | | 확인함. 정보 토스트는 `status`에, 오류 토스트는 `alert`에 문구만 들어감. 리전 크기 1×1로 레이아웃 영향 없음 |
| 동기화 결과 화면 | 상태 배지 `status`, 실패 사유 `alert` | | | | | | 확인함. 실패 사유가 토스트와 결과 화면 두 곳에서 알림됨(중복 가능) |
| 설정 | 언어·테마·단위·상태 위치·로그 줄 수·업데이트 채널 입력에 이름 있음 | | | | | | 확인함 |

언어·테마와 번역:

| 항목 | 결과 |
| --- | --- |
| 창 재열림 회귀 | 확인함. 소스 검토 창을 닫고 설정에서 언어를 일본어로 바꿔도 창이 다시 열리지 않았고, 추천 조회와 런타임 상태 조회가 다시 호출되지 않았다(각 1회 유지) |
| `<html lang>` | 확인함. 언어를 바꾸면 `ja`, `es`, `zh`, `zh-TW`, `ko`로 바뀜 |
| 테마 전환 | 확인 못 함. 선택 목록 조작이 모킹 환경에서 반영되지 않았다 |
| es/ja/zh/zh-TW 레이아웃 | 확인함. 작업 목록과 소스 검토 창에서 잘리거나 창 밖으로 나간 텍스트 0건(1024×768). es는 설정·제외 세트 편집 폼·충돌 검토 창·강제 복사 확인까지 확인 |
| 제외 세트 도움말의 `<code>` 서식 | 확인함. 고정폭 글꼴 본문 안에서 `*`, `**`, `*.txt`, `node_modules/**`가 그대로 읽힌다. 배경 강조만 없어졌다 |
| 충돌 검토 창 | 머리말의 "pending 2/2"가 영어로 남아 있어 수정. 항목 상태 배지(`PENDING`), `SOURCE`/`TARGET` 레이블은 영어 그대로(3.3의 고정 레이블과 같은 성격). 날짜는 시스템 로캘을 따라 스페인어 화면에 한국어 오전/오후가 섞여 보인다(M14) |

실기 확인에서 나온 문제와 조치:

| 심각도 | 문제 | 조치 |
| --- | --- | --- |
| Medium | 대화상자 배경을 클릭한 뒤 Shift+Tab을 누르면 포커스가 뒤 화면의 버튼으로 나갔다(2회차 리뷰의 추정이 실제로 재현됨). | 수정. 대화상자 밖에 닿은 포커스를 대화상자로 되돌린다. 테스트 추가 |
| Low | 대화상자 두 개가 겹쳐 열린 상태(첫 실행 안내 + 소스 검토)에서 하나를 닫으면 포커스가 `body`로 가고 남은 대화상자로 가지 않았다. | 수정. 돌아갈 곳이 없으면 남아 있는 대화상자로 포커스를 넘긴다. 테스트 추가 |
| Low | 위와 같은 겹침 상태에서 키보드 포커스는 나중에 열린 대화상자에 있는데, 화면에는 다른 대화상자가 위에 보인다. | 당시에는 수정 안 함. 이후 PR 리뷰 지적을 받아 고침(7절 6회차): 화면에서 맨 위인 대화상자만 포커스를 가져가고 가둔다 |
| Low | 충돌 검토 창 머리말의 대기 건수가 영어 고정이었다. | 수정. 기존 키 `conflict.sessionPending` 사용 |
| Low | 예약 실행 화면에서 작업마다 "전체 주기 활성화" 이름의 버튼이 두 개 나온다(켜기·끄기 구분이 이름에 없음). | 수정 안 함. 기존 동작, 제안 |

### 8.4 R1·R2 재현 (실제 앱)

임시 디렉터리로 만든 소스·대상 두 쌍을 작업으로 등록하고 점검용 앱에서 직접 조작했다.

R1 (Orphan 정리가 링크 대상을 삭제): 수정 전 빌드에서 재현됨. 아래는 고치기 전의 기록이고, 고친 뒤에는 앱 화면으로 다시 확인하지 못했다(같은 상황의 엔진 테스트 `deleting_orphan_directory_symlink_keeps_the_real_directory`는 통과한다).

1. 임시 소스와 대상에 같은 `album/a.jpg`와 `keep.txt`를 두고, 대상에 `shortcut` → 대상의 `album` 심볼릭 링크를 만들었다.
2. 작업의 "삭제 후보 파일"을 열었다. 목록에 `shortcut` 한 건이 폴더 아이콘으로 나왔다.
3. `shortcut`만 선택해 삭제하고 확인했다.
4. 결과: 대상의 실제 `album` 폴더와 그 안의 `a.jpg`가 사라졌다. 링크 `shortcut`은 그대로 남아(끊어진 링크) 목록에도 계속 표시됐다. 소스의 `album/a.jpg`와 대상의 `keep.txt`는 그대로였다.
5. 사용자가 겪는 결과: 지우려던 링크는 남고, 정상적으로 동기화돼 있던 백업 폴더가 사라진다. 다음 동기화가 다시 복사하므로 소스가 남아 있으면 복구되지만, 소스(예: 이미 포맷한 카드)가 없으면 복구할 수 없다.

R2 (중단된 복사가 잘린 파일을 남김): 앱 화면에서는 재현하지 못했고, 번들에 든 `sync-cli`로 재현함.

1. 임시 소스에 6 GB 파일을 두고 동기화를 시작했다. 약 10초 만에 복사가 끝나 취소 버튼을 누르기 전에 100%가 됐다.
2. 40 GB 파일로 다시 시도했다. 복사는 약 1분 걸렸지만, 창이 다른 Space에 있는 동안 취소 확인 창이 캡처에 그려지지 않아 버튼을 제때 누르지 못했고 복사가 끝까지 진행됐다.
3. 느린 대상(외장 디스크나 네트워크 볼륨)에서는 쉽게 재현될 것으로 보이지만 확인하지 않았다. 엔진 테스트 `interrupted_copy_is_recopied_on_next_run`은 실제 복사를 중간에 끊어 이 결과를 보인다(4 MiB 중 1 MiB에서 멈춘 채 남음).
4. `sync-cli` 재현: 임시 폴더에 24 MB 디스크 이미지를 만들어 대상으로 마운트하고(Finder에 보이지 않게), 임시 소스에 40 MiB 파일 하나를 두었다. `sync-cli --source <소스> --target <이미지>`를 실행하면 `[Copy Failed] "big.bin": No space left on device (os error 28)`로 끝나고 대상에 23,199,744바이트짜리 `big.bin`이 남는다(소스는 41,943,040바이트).
5. 같은 명령을 다시 실행하면 `Checksum mode: true`인데도 `✅ Nothing to synchronize!`가 출력된다. 잘린 파일은 그대로다. 이미지는 확인 뒤 분리하고 지웠다.

### 8.5 실제 앱 창에서 확인한 것

점검용 번들을 임시 설정 폴더로 실행하고 창을 백그라운드로 조작했다(사용자의 화면을 가져오지 않는 방식). 이 방식의 한계로, Tab·Shift+Tab 입력은 화면에 변화가 보이지 않아 실제 창에서의 Tab 순서는 확인하지 못했다. 창이 다른 Space에 있을 때는 화면 갱신이 멈춰 일부 대화상자가 캡처에 그려지지 않았다.

| 항목 | 결과 |
| --- | --- |
| 첫 실행 안내 창 | 확인함. 열려 있는 동안 macOS 접근성 트리에 대화상자 내용(제목, 본문, 버튼 2개)만 노출되고 뒤 화면의 버튼은 노출되지 않는다. Esc로 닫힘 |
| 삭제 후보 삭제 확인, 작업 삭제 확인 | 확인함. 접근성 트리에 취소·확인 버튼만 노출 |
| 라이선스 창 | 확인함. 접근성 트리에 닫기 버튼(이름 "Close"), 이름 있는 키 입력란, 취소·활성화 버튼만 노출. Esc로 닫힘 |
| 동기화 시작 확인, 취소 확인 | 일부 확인. 클릭과 Esc에는 반응했지만 창이 다른 Space에 있어 패널이 캡처에 그려지지 않았다. 같은 구성요소가 브라우저에서는 정상 표시됐다(8.3) |
| 삭제 후보 검색 입력 | 확인함. 접근성 트리에 검색 필드로, 이름("Search path...")과 함께 노출 |
| 토스트 닫기 버튼 | 확인함. 접근성 트리에 "Dismiss notification" 이름으로 노출 |
| 진행 화면 | 확인함. 복사 중 진행률과 현재 파일이 갱신됨 |
| 결과 화면의 수치 | 문제. "복사한 파일"이 비고 "복사한 용량"이 `NaN undefined` → 수정(M15) |
| 삭제 후보 삭제 확인 창의 제목 | 문제. "작업 삭제"로 표시 → 수정(L13) |

실제 앱에서 본 것 중 고치지 않은 것:

- 복사가 100%가 된 뒤에도 한동안 "복사 중"으로 표시된다(40 GB에서 수십 초). 그 사이 무엇을 하는지 화면에 나오지 않는다.
- 파일 하나가 실패한 실행의 상태 배지가 "완료"(초록)로 나온다. 오류 수는 1로 따로 표시된다.
- 업데이트 창, 자동 unmount 확인 창, 검증 오류 창은 띄울 조건을 만들지 못해 실제 앱에서도 확인하지 못했다.

두 번째 시도(독립 검증 반영 뒤, `e5ff494`로 다시 빌드): 창이 다른 창에 가려져 있어 WKWebView가 애니메이션을 진행하지 않았다. 본문이 투명한 채로 남고 웹 내용의 접근성 트리도 노출되지 않아, Tab 순서, 자동으로 뜨는 창, M15·L13 수정의 화면 재확인은 하지 못했다. 창을 앞으로 가져오면 사용자의 화면을 차지하므로 하지 않았다.


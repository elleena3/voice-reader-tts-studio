# VoxForge-RS 명세 v1.0 → v1.1 변경 이력

원본은 `SPEC_v1.0_original.md`(수정 없음, diff 가능), 개정본은 [`SPEC_v1.1.md`](SPEC_v1.1.md). 아래는 **구현·컴파일·테스트 중 실제로 확인된** 결함과 수정입니다.
"확인" 열은 어떻게 확인했는지(테스트 이름/재현)를 뜻합니다.

## A. 원안 결함 → 수정

| # | 영역 | 원안 문제 | v1.1 수정 | 확인 |
|---|---|---|---|---|
| 1 | ab-core/db | `chunks.speaker_id` FK + `foreign_keys=ON` 인데 narrator/모호/단역 행이 없어 해당 청크 삽입이 FK 오류 | 마이그레이션 시 `narrator`, `__ambiguous__`, `extra_01..08` 예약 화자 시딩. 미등록 화자는 여전히 FK로 거부 | `db_concurrency::unknown_speaker_still_rejected_by_fk` |
| 2 | ab-core/db | `tokio::Mutex`를 잡은 채 블로킹 rusqlite 호출(본문은 spawn_blocking이라 했으나 코드는 아님), "액터"라는 주석과도 불일치 | `std::sync::Mutex` + `DbHandle`의 모든 비동기 API를 `spawn_blocking`으로(파이프라인/CLI의 읽기 쿼리도 `DbHandle::list_chunks/list_characters`로 이동 — 원시 커넥션을 비동기 스레드에서 열지 않음). 시그니처는 소유값 인자 | `concurrent_updates_lose_nothing`(400태스크/8스레드, 유실 0) |
| 3 | ab-core/db | `status`를 `serde_json::to_string`으로 저장 → `"Passed"`(따옴표 포함) | 평문 `as_str()/parse()` | 쿼리 `status='Passed'` 동작 |
| 4 | ab-core/db | `upsert_character`가 `role_type/gender/...` 갱신 안 함 | 전 필드 갱신 | 코드 |
| 5 | ab-core/db | 재실행 시 텍스트가 바뀐 청크도 이전 상태 유지 가능 | `content_hash` 동일할 때만 진행 상태 보존, 다르면 Pending 초기화 | `resume_keeps_progress_only_if_hash_same` |
| 6 | process_guard | `PR_SET_PDEATHSIG`는 **부모 스레드** 종료 시 발사 → tokio 워커/블로킹 스레드에서 spawn하면 사이드카가 조기 사망 | 프로세스 수명 전용 스포너 스레드에서만 spawn, `prctl` 직후 `getppid()` 재확인(레이스 차단) | `guarded_sidecar_survives_spawning_thread_exit_and_dies_with_parent`(스폰 스레드를 join으로 확실히 종료한 뒤에도 사이드카 생존, 부모 SIGKILL 후 잔존 0) + 대조군 `naive_pdeathsig_dies_when_spawning_thread_exits`(순진한 prctl은 스레드 종료 시 실제로 사망 → 테스트가 결함을 구분해 냄) |
| 7 | workspace | §12.2가 요구하는 `tokio_util::CancellationToken`의 `tokio-util` 의존성 누락 | 워크스페이스 의존성 추가 | 빌드 |
| 8 | profiler | Split Pipeline을 TierB(≥10GB)에서 허용 → 가용 RAM 10~12GB에서 불변 규칙 3(12GB 미만은 Strict) 위반 | Split은 경량 스택 + 가용 RAM ≥ 12GB일 때만 | `split_pipeline_only_with_light_stack_and_12gb` |
| 9 | profiler | 티어 판정이 `inspect_and_benchmark` 안에 묻혀 모의 RAM으로 테스트 불가 | `HardwareSnapshot` 주입형 순수 함수(`classify_tier`/`recommend_stack`), LLM 선택은 매니페스트의 RAM/NVMe/디스크 조건으로 자동 강등 | `tier_branching_16_20_and_low`, `llm_auto_downgrade_follows_manifest` |
| 10 | profiler | Direct I/O 측정이 상수 반환(스텁) | Linux `O_DIRECT` 4KB 정렬 512회 랜덤 읽기 구현, 실패 시 디스크 종류 기반 폴백 | `real_probe_runs` |
| 11 | ab-math | `fix_korean_postposition`이 후행 단어의 첫 글자만 보고 교체 → `$k$이다`→`케이가다`, `$n$은행` 훼손 | "조사 + 허용 접미(도/만/에서…)"일 때만 교정, `으로/로`(ㄹ받침 예외) 추가 | `postposition_does_not_mangle_non_particles` |
| 12 | ab-math | `10000`→`일만`, 10^16 이상은 단위 누락 | `만` 단독 읽기, `경` 단위 추가 | `numbers` |
| 13 | G2P | `ㄱ+ㄹ→ㅇ+ㄴ`(ㄹ 비음화) 없음 → **M2 합격 ③(`독립과 학교`↔`동닙과 학꾜` CER 0) 원안으로는 통과 불가**. 겹받침 ㄽ/ㄾ/ㄿ/ㅀ/ㄲ/ㅋ 대표음, 겹받침 연음(읽어→일거, 값이→갑씨), 격음화 누락 | G2P 재작성(규칙 순서 명시) | `m2_acceptance_orthography_equals_pronunciation`, `classic_rules` |
| 14 | ab-audio/resample | 마지막 청크를 0으로 채워 `process`, 필터 지연/꼬리 flush 없음 → 출력 지연·꼬리 절단 | `FftFixedIn` + `process_partial` flush + `output_delay` 보상 | `resample_length_error_under_one_percent`, `resample_preserves_tail_and_level` |
| 15 | ab-audio/loudnorm | `loudnorm`이 내부적으로 192kHz로 업샘플 → `-ar` 없이는 AAC 인코더가 EINVAL(exit 234)로 실패하거나 96kHz AAC 생성 | `-ar 24000 -ac 1` 명시, 비유한 통계(`-inf`)는 명시적 오류, 실패 시 ffmpeg stderr 포함 | `two_pass_loudnorm_hits_target`(−18±1 LUFS), `chapters_remux_with_copy_and_metadata` |
| 16 | ab-bench 리포트 | 후보 순서 고정(A=첫 모델), 모델명이 DOM/오디오 경로에 노출, HTML 비이스케이프, 절대경로 | seed 셔플, 모델명은 "공개" 클릭 시 JS로만 렌더, `blind_audio/cand_X.wav` 중립 복사 + 상대경로, `<` 이스케이프 | `blind_report_hides_names_until_reveal_and_escapes` |
| 18 | 페이드 | 10ms 코사인 페이드를 합성 직후와 내보내기에서 두 번 적용하면 곡선이 제곱됨 | 합성 직후 한 번만 | 코드 |
| 19 | 이식성 | `cfg(unix)`에서 Linux 전용 `prctl` 호출 → macOS 컴파일 실패 | Linux 전용 구현 + 그 외 Unix kill-on-Drop 폴백 | `aarch64-apple-darwin`/`x86_64-pc-windows-gnu`/Linux 격리 크레이트 `cargo check` |
| 20 | 레지스트리 | `character_updates`를 소비하는 코드가 없고(별칭 병합·화자 해석), 환각 `speaker_id`는 FK 위반으로 빌드 중단 | `apply_character_updates`/`resolve_speaker`/`registry_prompt_json`/`split_into_windows`, 해석 불가 ID는 `__ambiguous__` 격리 | `registry.rs` 4개 테스트 |
| 17 | 파이프라인 | (원안 미정의) 중단/이어하기/에스컬레이션이 DB·이벤트와 어떻게 맞물리는지 불명 | `ab-app::pipeline`: 모든 핵심 함수가 `Sender<PipelineEvent>` + `CancellationToken` 수신, 재시도는 최대 3회 후 `NeedsManualFix` 격리, 내보내기는 미완료/격리 청크가 있으면 거부 | `pipeline_mock::cancel_resume_retry_cache_and_m4b` |

## B. 마일스톤별 상태 (정직한 구분)

범례: ✅ 실제 검증됨 / 🟡 MOCK으로 배선·판정 로직만 검증 / ⛔ 이 환경에서 불가(미구현 또는 컴파일 미검증)

| 마일스톤 | 항목 | 상태 | 비고 |
|---|---|---|---|
| M1 | ① 부모 SIGKILL 시 사이드카 잔존 0 | ✅ Linux | Windows Job Object 코드는 `x86_64-pc-windows-gnu`로, macOS 폴백은 `aarch64-apple-darwin`으로 **컴파일만** 확인(격리 크레이트). 실행 미검증 |
| M1 | ② 티어 분기(16/20GB 등) | ✅ | 주입형 스냅샷 |
| M1 | ③ DbHandle 동시 갱신 | ✅ | |
| M2 | ① 조사 교정 ② 분수 어순 ③ G2P CER 0 ④ EPUB 이미지 분류 | ✅ | `.epub` 실제 파싱(ZIP/XML)은 미구현 — 분류 함수만 |
| M3 | ① 리샘플 오차 <1% ② −18±1 LUFS | ✅ | ffmpeg 6.1 |
| M3 | ③ 합성→중단→이어하기→`-c copy` M4B | 🟡 | **MOCK 사인파 엔진.** 파이프라인 배선 검증이며 합성 품질은 미검증 |
| M3 | **실제 TTS: Supertonic-3 ONNX** (`ab-tts --features onnx`) | ✅ | 한국어 합성 실동작(CPU 4스레드, 5스텝, RTF≈0.16, 44.1kHz). 듀레이션 예측이 공식 Python SDK와 일치(4.87s vs 4.869s). 한글은 조합형 자모(NFKD)로 분해해 인덱싱. **음성 내용의 정확성은 ASR 연결 전까지 미검증**(청취/ASR 검증 필요). 클로닝 불가(프리셋 보이스 F1–F5/M1–M5) → 명세의 "화자 앵커 클로닝" 경로는 Qwen3-TTS 몫 |
| M4 | **실제 화자 임베더: WeSpeaker ResNet34 ONNX** (`ab-verifier --features onnx`) | ✅ | 직접 구현한 Kaldi식 80-bin Fbank + `ort`(load-dynamic, PyPI 휠의 libonnxruntime 1.32). Supertonic F1/M1로 측정: 같은 화자 평균 cos 0.667(최소 0.566), 다른 화자 평균 0.147(최대 0.256). **명세 임계값 0.62는 같은 화자 합성음의 일부(0.566)를 오탈락시킴 → 임계값 재보정 필요** |
| M3/M4 | **실제 ASR: Cohere Transcribe 2 Nano Q4_K_M** (`transcribe.cpp` 소스 빌드, `TranscribeCliAsr` 서브프로세스) | ✅ | 호출당 ≈0.3 s(4.9 s 오디오). 숫자 출력(`10시`)은 참조와 같은 규칙으로 한글화 후 비교. **실제 TTS→실제 ASR→CascadeVerifier:** 정상 합성 3문장 CER 0.0 → Pass, 다른 문장 참조 → Fail(CER 87.5%) (`tests/live_cascade.rs`, 수동 `--ignored`) |
| M3 | **엔드투엔드 실제 빌드** `voxforge init → build --real → export` | ✅ | 3청크 한국어 → 3.7 s에 합성·검증 통과 → 실제 M4B(AAC)+SRT+LRC. 단 **다화자 보이스 매핑 미구현**(모든 화자가 `--voice` 하나), 화자 임베딩 검증은 CLI 미배선 |
| M3/M4 | **다화자 보이스 배정 + 앵커 검증** (`assign_preset_voices`, `tests/voices.rs`) | ✅ (canned 대본) | 성별 풀에서 결정론적 배정(나레이터 보이스 독점, 주요 인물 우선·엑스트라 후순). canned JSON 대본(4발화, 2인물) → 실제 Supertonic 3보이스 → 실제 ASR+WeSpeaker 앵커: 4/4 통과, CER 0.0. **발견:** 서로 다른 화자가 같은 프리셋을 공유하면(엑스트라 풀 등) 앵커 간 유사도가 같아져 Voice Drift 판정(`본인−타화자 마진<0.05`)이 오탈락함 → 앵커 검증은 보이스가 고유한 화자에만 적용해야 함(실측: 정렬 전 배정에서 철수가 엑스트라와 M2를 공유해 실패) |
| M3/M4 | **`anchors` / `import-script` / `bench` 명령, `build --real`의 앵커 배선** | ✅ | canned 대본→앵커 3개(고유 보이스만)→실제 빌드 4/4 통과(WeSpeaker 앵커 검증 포함)→M4B. `bench`: Supertonic-3 effective RTF 0.25, 평균 CER 8.2%(골든 5문장, 첫 시도 통과 80%), 피크 RAM 523MB. **후보가 1개라 모델 비교(M5)는 미수행** |
| M2 | **`.epub` 수집** (`ab-parser::epub`, `init_from_epub`) | 🟡 | ZIP→container.xml→OPF spine(`linear="no"` 제외, 퍼센트 인코딩 경로)→XHTML→문단/제목. 이미지 alt에 LaTeX가 있으면 `$…$`, 그 외 이미지는 제외하고 개수 보고(수식 OCR 미구현). **실제 도서 EPUB(사용자 제공, 2챕터·이미지 14개·폰트 포함 22MB)으로 검증**: 제목은 `<title>`이 책 제목으로 통일돼 있어 NCX 목차/빈 `<h2 title>` 속성에서 추출. 본문 이미지(그림·수식)는 alt가 비어 제외(수식 OCR 필요). 86청크 실제 빌드(Supertonic+Cohere ASR): 통과 83, 경고 3, 격리 0, 약 2분 |
| M2/M3 | **한국어 일반 숫자 읽기** (`normalize_plain_numbers_ko`) | ✅ | 실제 EPUB 첫 빌드에서 발견: 본문의 `5스푼`·`2×3 행렬`이 변환 없이 TTS로 들어가 6청크 격리. 고유어 단위(개·명·시·스푼…)=고유어 수사(`다섯 스푼`), 그 외=한자어, `2×3`=`이 바이 삼`, ASR 가설에도 같은 규칙 적용. 수정 후 격리 0. 따옴표만 남은 조각은 앞 조각에 병합 |
| M2 | **EPUB 그림(수식·행렬) → 낭독 문장: 로컬 VLM**(Qwen3.5-4B + mmproj, `LlamaVlDescriber`) | 🟡 | 실제 EPUB 14개 이미지 중 6개 채택·8개 기각(아이콘 2, 불일치 5…). 4B VLM은 행렬 크기를 틀리거나 오탈자(`출력력`)를 내므로 2회 추론(숫자열 일치 + 글자 바이그램 유사도≥0.7)을 통과한 것만 채택하고 모두 `image_notes.json`에 기록. 표지/제목 이미지는 제외. **채택 문장의 정확성은 사람 검수 필요**(자동 보증 불가). 정확한 수식 낭독이 필요하면 더 큰 VLM/수작업 `import-script` 권장 |
| M3 | **Qwen3-TTS 0.6B base 클로닝** (`ab-tts::qwen`, `qwentts.cpp` 소스 빌드, `qwen-tts` CLI 서브프로세스) | ✅ 동작 / ⚠ 느림 | 참조=Supertonic F1 음성으로 새 문장 클로닝: ASR CER 0.0 통과, WeSpeaker 유사도 클론~참조 0.726 vs 클론~타화자 0.099. **RTF≈6(4코어 CPU, 2.8초 음성에 약 18초) + 호출마다 모델 로드(≈45초 오버헤드)** → 장편 도서 전체 합성에는 비현실적, 화자 앵커/주요 인물 대사용. 상주 서버(`tts-server`) 연동이 필요. 클로닝 기능 자체는 Supertonic에 없는 것을 보완 |
| M4 | **실제 LLM(Qwen3.5-4B Q4_K_M, llama.cpp, CPU 2스레드) 연결** | ✅ 연결 / ⛔ 품질 | `voxforge analyze`가 사이드카(가드 프로세스)·HTTP·JSON 파싱·레지스트리 반영까지 실동작. **측정 결과:** 73자 입력 1건에 ≈80 s(≈4 tok/s). 4B 모델은 `display_text`에 공백을 삽입하고 한 문장(`영희가 소리쳤다`)을 **누락**했으며 화자를 오귀속, 숫자 한글화 미수행 → 신규 `validate_against_source`(커버리지 86% < 90%)가 이를 잡아 **나레이터 폴백**으로 안전하게 처리. 즉 4B 단독으로는 다화자 분석 품질 부족(더 큰 모델 또는 문장 단위 분할 프롬프트 필요, 별도 eval 과제) |
| M4 | ① 별칭 병합(`김철수`/`철수`/`김 대리` → 단일 `canonical_id`) | 🟡 | **canned JSON 3개 챕터**로 결정론 검증(레지스트리·별칭·환각 ID 격리). 실제 LLM이 이런 JSON을 *생성*하는 정확도는 ⛔(llama-server+모델 필요, 별도 eval) |
| M4 | ② 타 화자 WAV → VoiceDrift Fail | 🟡 | MOCK 임베더(판정 로직만). 실제 WeSpeaker 임계값(0.62/0.52/마진 0.05) 보정은 ⛔ |
| M4 | ③ 말꼬리 절단 → DSP/`tail_jamo_cer` Fail + 2분할 재시도 | 🟡 | DSP는 합성 신호, ASR은 MOCK |
| M5 | ① 2종 비교·Effective RTF·`benchmark_history` | 🟡 | MOCK 엔진 2종 |
| M5 | ② `blind_report.html` 재생 경로 유효성 | ✅ | |
| M5 | Tauri v2 검수 UI | ⛔ | 선택 항목, 미착수 |

## C. 알려진 한계 / 후속 과제

* `recommend_stack`의 모델 ID 우선순위 목록(`qwen4_35b_iq3 → … → qwen35_4b_q4`)이 코드에 남아 있음 → 매니페스트의 `priority` 필드로 이관 필요(모델명은 데이터로만 둔다는 원칙 미완).
* G2P는 형태소 정보가 필요한 용언 어간 뒤 경음화(`앉다→안따`) 등은 근사하지 않음(참조/가설 양쪽에 동일 적용되므로 CER 비교에는 영향 작음).
* 실제 어댑터: LLM(Phase 1), Supertonic-3, WeSpeaker. 미연결: Qwen3-TTS(클로닝·VoiceDesign),  `.epub` 수집, 2B 심판.
* `ort`는 rc.15 + `load-dynamic`. 빌드 시 CDN 다운로드가 없고, 실행 시 `ORT_DYLIB_PATH`(또는 `init_runtime(Some(path))`)로 libonnxruntime.so를 지정한다. 추가 시 빌드가 ONNX Runtime 바이너리를 내려받으므로 **비기본 `onnx` feature**로 분리할 것(이 환경에서는 해당 CDN 접근을 검증하지 못함).
* DSP의 `tail_energy_drop_abrupt`는 "끝이 큰 에너지로 끝나면 절단"으로 판정하므로, TTS 엔진이 말꼬리를 감쇠 없이 끝내면 오탐 가능 → 실제 엔진 연결 후 임계값 보정 필요.
* 호흡 간격 1100ms(문단/장면 전환)는 챕터 끝에만 적용(발화 JSON에 장면 전환 플래그가 없음).
* 윈도우 크기는 `n_ctx`에서 역산(`window_chars_for_ctx`: 4096→≈1,000자). 명세의 3,500자 윈도우는 n_ctx 4096~8192에 맞지 않았음(정정 사항).
* `Cmd::Bench/Anchors`는 모델이 없어 명시적 오류로 종료(가짜 성공 없음).

## D. 하이브리드 화자 분석 / Qwen 실측 (초기 완성본 이후)

* **Qwen 저온도 폭주:** temperature ≤ 0.5에서 2048 프레임 무한 생성(무음/잡음)이 재현됨 → `--max-new`(글자수×5+40), 타임아웃(90s+3s/자), 온도 하한 0.7(`effective_temp`)로 방어. 합성 오류는 해당 시도의 Fail로 처리되어 재시도 경로를 탄다.
* **하이브리드 모드:** `voxforge set-voice-ref <project> <캐릭터> <wav> <전사>`로 주요 인물에 클론 참조를 지정하면 `preset_fallback="clone:<id>"`가 되고, `build --real --qwen-bin ... --qwen-libs ...` 시 `RoutingEngine`이 해당 인물만 Qwen3-TTS로, 나머지는 Supertonic으로 합성. 실측: 4청크 4/4 Pass, 재시도 0, M4B 출력. Qwen RTF≈4–7(+모델 로드≈45s/호출)이므로 주요 인물에만 쓰는 것이 현실적.
* **화자 분석 재설계(세그먼트 라벨링):** 기존 "LLM이 텍스트를 재작성·분할" 방식은 4B/9B 모두 짧은 지문을 누락(커버리지 86%/76% → narrator 폴백). 원문을 따옴표/문장 단위 번호 세그먼트로 먼저 쪼개고 LLM은 라벨만 반환 → 누락이 구조적으로 불가능.
* **4B vs 9B 실측 (4세그먼트, 4코어):**

| 모델 | 시간 | 결과 |
|---|---|---|
| Qwen3.5-4B Q4 | 62s | 전 세그먼트 narrator(대사 화자 분리 실패, 사용 불가) |
| Qwen3.5-9B Q4 | 69s | 지문 narrator, 대사는 `char_kim`/`char_younghui`로 분리, 성별(여성 영희) 정확. 단 "철수야"를 부르는 상대가 `char_kim`(실제 화자 김 대리)이라는 점은 맞고, 별도 인물 `char_ilsu`(철수)는 등장인물 목록에만 생성 |

  → 화자 분석은 **9B 이상 권장**. 표본이 매우 작아 일반화는 불가하며 사람의 검수가 필요.

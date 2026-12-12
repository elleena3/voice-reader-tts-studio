# VoxForge-RS: AI 구현용 마스터 설계 명세서 (v1.1)

> **v1.1 안내:** 이 문서는 v1.0(`SPEC_v1.0_original.md`, 수정 없이 보존)의 *구현·테스트로 확인된 결함*을 반영한 개정본이다. 결함이 있던 코드 블록은 **교정된 규약 + 실제 구현 파일 경로**로 대체했다(코드를 두 번 싣지 않는다). 변경 근거와 검증 상태는 [`SPEC_v1.1_CHANGES.md`](SPEC_v1.1_CHANGES.md) 참조. **원본 코드 블록을 그대로 복사하지 말 것.**

> **AI 코딩 에이전트(Claude / Gemini / Codex / Cursor 등) 작업 지시서**
> 이 문서는 **CPU 전용 + 시스템 RAM 24GB 이하** 환경에서 한국어·다국어 도서를 고품질 다화자 오디오북(`M4B`/`MP3` + `SRT`/`LRC`)으로 변환하는 순수 Rust 프로젝트(`VoxForge-RS`)의 **단일 진실 공급원(Single Source of Truth)**이다.
> 모든 설계 결정, 불변 규칙(Invariants), 데이터베이스 스키마, 패치가 완료된 기준 코드, LLM 프롬프트 계약, 마일스톤별 자동 검증 테스트를 포함한다. 구현 시 **Section 1의 불변 규칙을 절대 위반하지 말고**, **Section 13의 마일스톤 순서(M1 $\rightarrow$ M5)**대로 구현 및 `cargo test`를 통과시켜라.

---

## 1. 시스템 목표 및 절대 불변 규칙 (Non-Negotiable Invariants)

1. **언어 및 런타임 제약:**
   * 100% Rust Cargo Workspace로 구현한다. **Python 런타임 의존성을 완전히 배제**한다.
   * CLI 코어(`ab-app`)를 우선 완성하되, 모든 파이프라인 상태 변화는 비동기 이벤트(`PipelineEvent`)로 발행해 추후 Tauri v2 데스크톱 GUI를 코어 수정 없이 부착할 수 있게 설계한다.
2. **하드웨어 예산 상한 (CPU-Only, RAM 24GB 이하):**
   * 총 RAM이 아니라 **실행 시점의 즉시 가용 RAM(Available RAM)**을 기준으로 판단한다.
   * `Qwen4-35B-A3B` (`UD-IQ3_XXS`, PLE SSD 오프로딩)는 가용 RAM 19GB 이상, NVMe 디스크(Direct I/O 확인), 여유 디스크 35GB 이상일 때만 활성화한다. 미달 시 `UD-IQ2_XXS`(14.5GB+) 또는 `Qwen3.5-9B`(8GB+)로 자동 강등한다.
   * `n_ctx`는 4,096~8,192 토큰으로 상한을 두고 KV 캐시 양자화(`-ctk q8_0 -ctv q8_0`)를 기본 강제한다.
   * 추론 스레드 기본 상한은 $\max(2,\ \text{물리 코어 수} - 2)$로 제한해 OS 프리징과 서멀 스로틀링을 방어한다.
3. **상호 배타적 메모리 운영 (Stage-Exclusive Leasing):**
   * `Qwen4-35B-A3B` 사용 또는 가용 RAM 12GB 미만일 때는 **Strict Exclusive 모드**를 강제한다(Phase 1 LLM 프로세스 완전 종료 및 메모리 회수 확인 후 Phase 2 TTS 로드).
   * 경량 스택(`Qwen3-TTS 0.6B`/`Supertonic` + `Transcribe 2 Nano`) 및 가용 RAM 12GB 이상일 때만 **Split Pipeline 모드**(물리 코어 TTS 60% / ASR 40% 분할, `tokio::mpsc` 채널 연동)를 허용한다.
4. **OS 커널 수준 사이드카 프로세스 회수:**
   * 외부 사이드카(`llama-server`, `qwen3-tts.cpp`)는 부모 프로세스 비정상 종료 시 좀비로 남지 않도록 Windows는 `CREATE_SUSPENDED` 생성 $\rightarrow$ `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 바인딩 $\rightarrow$ `ResumeThread`, Linux는 `PR_SET_PDEATHSIG(SIGKILL)`을 강제한다.
5. **3중 텍스트 불변 구조 (`TripleText`):**
   * 모든 청크는 `display_text`(원문), `tts_input_text`(한자 병기 제거, 수식 한국어 구어체 변환, 조사 교정, 숫자 발음화), `verify_ref_text`(역검증 동의어 통합 기준 텍스트) 3개 필드를 독립 보존한다.
6. **샘플레이트 계약:**
   * 내부 합성 및 마스터링 표준은 **24kHz float32 모노**(`rubato` 통일)로 고정한다.
   * `ab-verifier`와 `ab-bench`에 전달하는 모든 오디오는 **반드시 16kHz float32 모노로 리샘플링**한 뒤 ASR 및 화자 임베딩 모델에 입력한다.
7. **다화자 목소리 고정 3중 방어:**
   * **텍스트 고정:** SQLite 누적 `characters` 레지스트리를 매 챕터 LLM 프롬프트에 주입해 별칭(`김철수`/`철수`/`김 대리`)을 단일 `canonical_id`로 통합한다. 화자 신뢰도 `0.75` 미만은 `AmbiguousSpeaker`로 격리하고, 책 전체 대사 5문장 미만 단역은 공용 단역 풀(6~8개)에 배정한다.
   * **음색 고정:** `Qwen3-TTS 1.7B VoiceDesign`으로 캐릭터당 5~10초 기준 음성(Anchor WAV)을 **딱 1회 창조**하고, VAD 트리밍 $\rightarrow$ `-18 LUFS` 정규화 $\rightarrow$ `Transcribe 2` 자체 검증 통과 후 영구 저장한다. 본편 전체는 이 앵커를 참조하는 `Qwen3-TTS Base`로만 클로닝한다(주연은 `neutral`/`intense`/`soft` 다중 앵커 선택, 프리셋 전용 엔진은 결정론적 `VoiceSlotMapper` 적용).
   * **음색 감시:** `WeSpeaker ResNet34 / CAM++` ONNX(약 30~50MB)로 3음절 이상 대사의 화자 임베딩을 추출해 **상대 마진 코사인 유사도**(타 화자 앵커보다 본인 앵커에 명확히 가까운지 판정)로 `VoiceDrift`를 자동 차단한다.
8. **2단계 계층형 역검증 (`Cohere Transcribe 2` 계약):**
   * **1차 전수 검사:** `Cohere Transcribe 2 Nano (450M)` ONNX (`ort`).
   * **2차 정밀 심판:** Nano에서 `Warning`/`Fail`이 나온 5~10% 구간만 `Cohere Transcribe 2 (2B)` (`ort` 또는 `CrispASR` GGUF)로 재판정하고 10ms 단어 타임스탬프를 확보한다.
   * 두 모델 모두 **반드시 `verbatim` 모드 고정** 및 **명시적 언어 코드(`ko`/`en`/`ja`) 강제 주입**한다(`clean` 모드 금지, 3초 미만 단문 `auto` 언어 감지 금지).
   * CER 비교 직전 양쪽 텍스트에 **수식 동의어 통합 $\rightarrow$ 한국어 G2P(구개음화, 유음화, 비음화, 겹받침 대표음, 경음화, 연음) $\rightarrow$ 자모 NFD 레벤슈타인 CER + 말꼬리 4음절 가중 검사**를 수행한다.
   * 에스컬레이션 재시도: 1차 시드 변경+온도 하향 $\rightarrow$ 2차 쉼표/절 단위 2분할 $\rightarrow$ 3차 보조 엔진 폴백 또는 `NeedsManualFix` 격리(무한 루프 금지).
9. **수식·기호 변환 및 이미지 제외 정책:**
   * 일반 삽화·사진은 제외(설정에 따라 완전 생략 또는 `"그림 생략"` 안내).
   * `.epub`의 `<img>` 태그는 `alt` LaTeX 우선 추출, 없으면 높이 110px 이하 및 단색 비율 88% 이상인 인라인 수식 이미지만 선택적 ONNX 수식 OCR(`RapidLaTeXOCR`)로 분기한다.
   * `ab-math`는 분수 어순 반전($\frac{b}{a} \rightarrow$ `"에이 분의, 비"`), 다자리 한자어 수·소수점·계수 결합(`2x`), 한국어 종성 기반 조사 교정, 3단계 상세도(`Precision`/`Natural`/`Summary`)를 지원한다.
10. **오디오 마스터링 및 자체 비교 피드백 루프:**
    * 청크 경계 10ms 코사인 페이드, 호흡 구간 `-68 dBFS` 컴포트 노이즈(Room Tone), 감정별 상대 게인(`Soft` $-3\text{dB}$, `Intense` $+2\text{dB}$), **챕터 단위 진정한 2-Pass 선형 `loudnorm`(-18 LUFS, -1.5 dBTP)**을 적용한다.
    * 챕터 콘텐츠 해시 캐시(`ch_XXX.m4a`)로 수정된 챕터만 재인코딩하고 최종 `M4B`는 FFmpeg `-c copy`로 리먹싱한다.
    * `ab-bench`는 1회 워밍업 + 3회 중앙값 + Major Page Fault(스왑 감지) + `Transcribe 2 (2B)` 고정 심판으로 실질 속도를 산출하고 실측치를 SQLite `benchmark_history`에 저장해 이후 추천 및 소요 시간 추정에 반영한다.
    $$\text{Effective RTF} = \text{Raw RTF} \times \left(1 + \text{avg\_retries}\right)$$

---

## 2. 디렉터리 구조 및 Workspace `Cargo.toml`

### 2.1 전체 디렉터리 트리

> v1.1 현황: 트리 중 `ab-parser/epub.rs`, `ab-tts/{qwen3_ggml,supertonic_ort}.rs`, `ab-verifier/{cohere_ort,wespeaker_ort}.rs`는 **아직 존재하지 않는다**(모델/사이드카 필요). 대신 `ab-audio/src/wav.rs`, `ab-app/src/lib.rs`(파이프라인 라이브러리)가 추가되었다.

```text
voxforge-rs/
├── Cargo.toml
├── README.md
├── config/
│   └── models.toml                 # 모델 매니페스트 (RAM, NVMe, 양자화, 사이드카 인자)
└── crates/
    ├── ab-core/                    # 도메인 모델, DB 액터(WAL), OS Job Object 프로세스 가드
    │   └── src/
    │       ├── lib.rs
    │       ├── models.rs
    │       ├── db.rs
    │       ├── events.rs
    │       └── process_guard.rs
    ├── ab-profiler/                # CPU/SIMD/가용RAM/대역폭/Direct I/O NVMe 측정 및 추천
    │   └── src/lib.rs
    ├── ab-math/                    # LaTeX/유니코드 → 한국어 구어체, 숫자/소수점, 조사 보정
    │   └── src/
    │       ├── lib.rs
    │       └── number_ko.rs
    ├── ab-parser/                  # 인코딩 복구, .txt Reflow, .epub 필터, LLM 대본 분석기
    │   └── src/
    │       ├── lib.rs
    │       ├── epub.rs
    │       └── llm_analyzer.rs
    ├── ab-tts/                     # TTSEngine Trait, 앵커 매니저, 슬롯 매퍼, 백엔드 어댑터
    │   └── src/
    │       ├── lib.rs
    │       ├── qwen3_ggml.rs
    │       └── supertonic_ort.rs
    ├── ab-verifier/                # DSP 필터, G2P 자모 CER, Transcribe 2 ONNX, WeSpeaker ONNX
    │   └── src/
    │       ├── lib.rs
    │       ├── dsp.rs
    │       ├── g2p_cer.rs
    │       ├── cohere_ort.rs
    │       └── wespeaker_ort.rs
    ├── ab-audio/                   # rubato 리샘플링, 페이드, 컴포트 노이즈, 2-Pass M4B/SRT
    │   └── src/
    │       ├── lib.rs
    │       ├── resample.rs
    │       └── subtitle.rs
    ├── ab-bench/                   # 골든 테스트팩, Effective RTF 실측, 블라인드 HTML 리포트
    │   └── src/lib.rs
    └── ab-app/                     # CLI 엔트리포인트, 단계 배타적 파이프라인 서비스 레이어
        └── src/
            ├── main.rs
            └── pipeline.rs
```

### 2.2 루트 `Cargo.toml`

```toml
[workspace]
resolver = "2"
members = [
    "crates/ab-core",
    "crates/ab-profiler",
    "crates/ab-math",
    "crates/ab-parser",
    "crates/ab-tts",
    "crates/ab-verifier",
    "crates/ab-audio",
    "crates/ab-bench",
    "crates/ab-app",
]

[workspace.package]
version = "1.0.0"
edition = "2021"
license = "Apache-2.0"

# 보류(deferred): reqwest(llama-server 어댑터), ort+ndarray(ONNX 백엔드), zip+quick-xml(.epub 파서).
# `ort`는 빌드 시 ONNX Runtime 바이너리를 내려받으므로 비기본 `onnx` feature로 분리할 것.
[workspace.dependencies]
anyhow = "1.0"
thiserror = "2.0"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
toml = "0.8"
tokio = { version = "1.42", features = ["full"] }
tokio-util = "0.7"   # CancellationToken (§12.2) — v1.0에서 누락
async-trait = "0.1"
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter"] }
rusqlite = { version = "0.32", features = ["bundled"] }
sha2 = "0.10"
hex = "0.4"
regex = "1.11"
once_cell = "1.20"
sysinfo = "0.33"
hound = "3.5"
rubato = "0.16"
chardetng = "0.1"
encoding_rs = "0.8"
clap = { version = "4.5", features = ["derive"] }
chrono = { version = "0.4", features = ["serde"] }
libc = "0.2"
windows-sys = { version = "0.59", features = [
    "Win32_Foundation",
    "Win32_System_JobObjects",
    "Win32_System_Threading",
    "Win32_Storage_FileSystem",
] }
```

---

## 3. 외부 모델 매니페스트 (`config/models.toml`)

```toml
[policy]
max_system_ram_budget_gb = 24.0
safe_memory_ceiling_gb = 19.0
internal_sample_rate = 24000
verifier_sample_rate = 16000
target_lufs = -18.0
target_true_peak_dbtp = -1.5

# ==========================================
# Phase 1: 대본·화자·기호 문맥 분석 (LLM)
# ==========================================
[llm.qwen4_35b_iq3]
display_name = "Qwen4-35B-A3B (UD-IQ3_XXS + NVMe PLE)"
license = "Apache-2.0"
backend = "llama_server"
min_available_ram_gb = 19.0
requires_nvme = true
min_free_disk_gb = 35.0
default_ctx = 6144
kv_cache_type = "q8_0"
extra_args = ["--mmap", "-ctk", "q8_0", "-ctv", "q8_0", "--no-mlock"]
estimated_tg_s = 6.5

[llm.qwen4_35b_iq2]
display_name = "Qwen4-35B-A3B (UD-IQ2_XXS + NVMe PLE)"
license = "Apache-2.0"
backend = "llama_server"
min_available_ram_gb = 14.5
requires_nvme = true
min_free_disk_gb = 30.0
default_ctx = 4096
kv_cache_type = "q8_0"
extra_args = ["--mmap", "-ctk", "q8_0", "-ctv", "q8_0", "--no-mlock"]
estimated_tg_s = 8.0

[llm.qwen35_9b_q4]
display_name = "Qwen3.5-9B (Q4_K_M)"
license = "Apache-2.0"
backend = "llama_server"
min_available_ram_gb = 8.0
requires_nvme = false
min_free_disk_gb = 10.0
default_ctx = 8192
kv_cache_type = "q8_0"
extra_args = ["-ctk", "q8_0", "-ctv", "q8_0"]
estimated_tg_s = 12.0

[llm.qwen35_4b_q4]
display_name = "Qwen3.5-4B (Q4_K_M)"
license = "Apache-2.0"
backend = "llama_server"
min_available_ram_gb = 4.5
requires_nvme = false
min_free_disk_gb = 5.0
default_ctx = 8192
kv_cache_type = "q8_0"
extra_args = []
estimated_tg_s = 22.0

# ==========================================
# Phase 2: 선택형 음성 합성 (TTS)
# ==========================================
[tts.qwen3_17b_anchor]
display_name = "Qwen3-TTS 1.7B (GGML Q8_0 - Anchor & High)"
license = "Apache-2.0"
backend = "qwen3_ggml"
supports_voice_design = true
supports_cloning = true
min_available_ram_gb = 5.0
estimated_raw_rtf = 4.2
sample_rate = 24000

[tts.qwen3_06b_base]
display_name = "Qwen3-TTS 0.6B (GGML Q8_0 - Cloning Main)"
license = "Apache-2.0"
backend = "qwen3_ggml"
supports_voice_design = false
supports_cloning = true
min_available_ram_gb = 2.5
estimated_raw_rtf = 2.1
sample_rate = 24000

[tts.supertonic_onnx]
display_name = "Supertonic ONNX (CPU Fast Preset)"
license = "Open-Weights"
backend = "supertonic_ort"
supports_voice_design = false
supports_cloning = false
min_available_ram_gb = 1.2
estimated_raw_rtf = 0.25
sample_rate = 44100

[tts.kokoro_82m_en]
display_name = "Kokoro-82M ONNX (English Only)"
license = "Apache-2.0"
backend = "kokoro_ort"
supports_voice_design = false
supports_cloning = false
min_available_ram_gb = 0.8
estimated_raw_rtf = 0.18
sample_rate = 24000

# ==========================================
# Phase 3: 2축 역검증 (ASR + 화자 임베딩)
# ==========================================
[asr.cohere_transcribe2_nano]
display_name = "Cohere Transcribe 2 Nano (450M ONNX INT4/8)"
license = "Apache-2.0"
backend = "cohere_ort"
role = "tier1_filter"
min_available_ram_gb = 0.8
forced_mode = "verbatim"
sample_rate = 16000

[asr.cohere_transcribe2_2b]
display_name = "Cohere Transcribe 2 (2B ONNX INT8 / CrispASR GGUF)"
license = "Apache-2.0"
backend = "cohere_ort"
role = "tier2_judge"
min_available_ram_gb = 3.2
forced_mode = "verbatim"
sample_rate = 16000

[speaker.wespeaker_resnet34]
display_name = "WeSpeaker ResNet34 ONNX"
license = "Apache-2.0"
backend = "wespeaker_ort"
embedding_dim = 256
min_available_ram_gb = 0.2
sample_rate = 16000
```

---

## 4. `ab-core`: 도메인 모델, 비동기 안전 SQLite 저장소, OS 프로세스 가드

### 4.1 도메인 모델 (`crates/ab-core/src/models.rs`)

```rust
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BookMode {
    SingleNarrator,
    MultiSpeakerDrama,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MathVerbosity {
    Precision, // 모든 항·괄호 낭독
    Natural,   // 교양서 기본(쉼표 호흡)
    Summary,   // 대형 블록 수식 요약 생략
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EmotionTag {
    Neutral,
    Soft,    // 속삭임, 슬픔, 독백 (-3dB)
    Intense, // 분노, 흥분, 외침 (+2dB)
    Joyful,
    Tense,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RoleType {
    Narrator,
    Main,
    Supporting,
    ExtraPool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TripleText {
    pub display_text: String,    // 원문 (UI/자막)
    pub tts_input_text: String,  // 정규화 + 수식 한국어 구어체 (TTS 입력)
    pub verify_ref_text: String, // 역검증 동의어 통합 기준 텍스트
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CharacterProfile {
    pub canonical_id: String,
    pub display_name: String,
    pub aliases: Vec<String>,
    pub role_type: RoleType,
    pub gender: String,
    pub age_band: String,
    pub voice_prompt: String,
    pub anchor_wav_path: String,
    pub anchor_transcript: String,
    pub anchor_embedding: Option<Vec<f32>>,
    pub intense_anchor_path: Option<String>,
    pub soft_anchor_path: Option<String>,
    pub preset_fallback: Option<String>,
    pub fixed_seed: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChunkStatus {
    Pending,
    AmbiguousSpeaker,
    Synthesized,
    Passed,
    Warning,
    RetryScheduled,
    NeedsManualFix,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptChunk {
    pub chunk_id: String,
    pub chapter_idx: u32,
    pub seq_idx: u32,
    pub lang: String, // "ko", "en", "ja" (Transcribe 2 필수 명시)
    pub speaker_id: String,
    pub speaker_confidence: f32,
    pub emotion: EmotionTag,
    pub is_monologue: bool,
    pub continuation: bool,
    pub pause_after_ms: u32,
    pub text: TripleText,
    pub content_hash: String,
    pub status: ChunkStatus,
    pub retry_count: u8,
    pub last_cer: Option<f32>,
    pub last_speaker_sim: Option<f32>,
    pub wav_path: Option<String>,
    pub word_timestamps_json: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WordTimestamp {
    pub word: String,
    pub start_ms: u32,
    pub end_ms: u32,
}
```

### 4.2 GUI 확장을 위한 파이프라인 이벤트 (`crates/ab-core/src/events.rs`)

```rust
use crate::models::ChunkStatus;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PipelineEvent {
    StageSwitched { stage: String, model_id: String },
    MemoryWarning { available_ram_gb: f64, action: String },
    ChunkProgress { completed: usize, total: usize, current_chunk_id: String },
    ChunkVerified {
        chunk_id: String,
        status: ChunkStatus,
        cer: Option<f32>,
        speaker_sim: Option<f32>,
        reason: Option<String>,
    },
    ChapterCached { chapter_idx: u32, m4a_path: String },
    Finished { output_path: String },
}
```

### 4.3 멀티스레드 안전 SQLite 저장소 (`crates/ab-core/src/db.rs`)

* **설계 패치 반영:** `rusqlite::Connection`은 `!Sync`이므로 `DbHandle(Arc<tokio::sync::Mutex<ProjectDb>>)`로 감싸 `SplitPipeline` 워커에서 안전하게 공유한다. 모든 쓰기 작업은 `spawn_blocking` 또는 짧은 락 구간에서 WAL 모드로 처리한다.

**v1.1 규약 (구현: `crates/ab-core/src/db.rs`)** — 원안 코드는 아래 결함으로 폐기했다.

* `DbHandle`은 `Arc<std::sync::Mutex<ProjectDb>>`이며 **모든 비동기 API는 `spawn_blocking` 안에서만** 락을 잡는다(`tokio::Mutex`를 잡은 채 블로킹 rusqlite 호출 금지). 인자는 소유값(`String`/`Vec`)으로 받는다.
* 읽기 쿼리도 `DbHandle`(`list_chunks`, `list_characters`, `chunk_status`, …)로만 노출한다. 비동기 스레드에서 원시 `rusqlite::Connection`을 따로 열지 않는다.
* PRAGMA: `journal_mode=WAL`, `synchronous=NORMAL`, `busy_timeout=5000`, `foreign_keys=ON`. 스키마는 원안과 동일(§4.3 원본 참조).
* **예약 화자 시딩(필수):** `characters`에 `narrator`, `__ambiguous__`, `extra_01..extra_08`을 마이그레이션 시 `INSERT OR IGNORE`한다. 그렇지 않으면 `foreign_keys=ON`에서 narrator/모호/단역 청크 삽입이 전부 FK 오류가 난다. 미등록 화자는 여전히 거부되어야 한다.
* `status`는 평문(`ChunkStatus::as_str()/parse()`)으로 저장한다(원안은 JSON 따옴표 포함 문자열).
* `upsert_character`는 모든 가변 필드를 갱신한다.
* `upsert_chunk`: `content_hash`가 같으면 진행 상태(`status/retry_count/wav_path`)를 보존하고, 다르면 `Pending`으로 초기화한다(이어하기 안전).
* LLM이 예약 ID(`narrator`, `__ambiguous__`)를 덮어쓰지 못하게 `apply_character_updates`가 차단한다(§7.2).

### 4.4 OS 커널 프로세스 가드 (`crates/ab-core/src/process_guard.rs`)

* **구현 규약 (구현: `crates/ab-core/src/process_guard.rs`, 테스트: `crates/ab-core/tests/process_guard.rs`):**
  * **Linux:** `PR_SET_PDEATHSIG(SIGKILL)`는 부모 **프로세스가 아니라 부모 스레드**가 종료될 때 발사된다. tokio 워커/블로킹 스레드에서 직접 spawn하면 그 스레드가 풀에서 정리될 때 사이드카가 조기 사망한다. 따라서 **프로세스 수명과 같은 전용 스포너 스레드**에서만 spawn하고, `pre_exec` 안에서 `prctl` 직후 `getppid()`를 재확인(부모가 이미 죽었으면 `_exit`)해 레이스를 닫는다.
  * **Windows:** `CreateProcessW(CREATE_SUSPENDED)` → `CreateJobObjectW` → `SetInformationJobObject(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)` → `AssignProcessToJobObject` → `ResumeThread`. `windows-sys`는 `[target.'cfg(windows)'.dependencies]`로만 선언. (현재 **컴파일만** 검증, 실행 미검증)
  * **그 외 Unix(macOS 등):** 커널 수준 보장 없음. kill-on-Drop 폴백(부모가 SIGKILL이면 사이드카 잔존 가능 — 문서화된 한계).
  * `Drop`에서 `terminate_and_wait()`(kill + wait)로 회수해 Phase 전환 시 메모리가 즉시 OS에 반환되도록 한다.

---

## 5. `ab-profiler`: 하드웨어 분석 및 최적 모델 자동 선택

* **설계 패치 반영:** OS 페이지 캐시 오염을 막기 위해 디스크 4KB 랜덤 읽기 벤치마크는 Windows `FILE_FLAG_NO_BUFFERING`(4KB 정렬 버퍼) / Linux `O_DIRECT`를 우선 시도한다. 권한 또는 파일시스템 제약으로 Direct I/O가 실패하면 `sysinfo::DiskKind::SSD`와 OS 스토리지 버스 정보(NVMe 여부)를 1차 판별 기준으로 폴백한다.

**v1.1 규약 (구현: `crates/ab-profiler/src/lib.rs`)**

* 판정은 주입 가능한 `HardwareSnapshot`(측정값 또는 테스트용 모의값) 위의 **순수 함수** `classify_tier` / `recommend_stack`이다. 측정(`inspect_and_benchmark`)과 분리한다.
* 티어: `TierA` = 가용 RAM ≥ 19GB ∧ NVMe급(`is_ssd_or_nvme` ∧ 4K 랜덤 ≥ 15,000 IOPS) ∧ 여유 디스크 ≥ 35GB ∧ AVX2. `TierB` = 가용 RAM ≥ 10GB. 그 외 `TierC`. 임계값은 `models.toml`에서 읽는다.
* LLM은 매니페스트의 `min_available_ram_gb / min_free_disk_gb / requires_nvme`를 모두 만족하는 가장 큰 모델부터 자동 강등(§1 불변 규칙 2).
* **토폴로지(원안 결함 수정):** `Qwen4`(PLE 오프로딩) 사용 **또는** 가용 RAM < **12GB** → `StrictExclusive`. `SplitPipeline`은 경량 스택 + 가용 RAM ≥ 12GB일 때만(TTS 60% / ASR 40%). 원안은 TierB(≥10GB)에서 Split을 허용해 불변 규칙 3을 위반했다.
* `safe_inference_threads = max(2, 물리코어 − 2)`.
* Direct I/O 측정: Linux `O_DIRECT` + 4KB 정렬 버퍼 512회 랜덤 읽기(구현됨). 실패 시 `DiskKind` 기반 보수적 추정. Windows `FILE_FLAG_NO_BUFFERING`은 미구현(폴백 사용).
* 지문(`fingerprint`)은 `cpu_brand:물리코어:총RAM`의 SHA-256 앞 16자.

---

## 6. `ab-math`: 수식·기호 한국어 구어체 변환, 숫자/소수점, 조사 보정

* **설계 패치 반영:** 다자리 한자어 수(`1234` $\rightarrow$ `"천이백삼십사"`), 소수점(`3.14` $\rightarrow$ `"삼 점 일 사"`), 계수 결합(`2x` $\rightarrow$ `"이 엑스"`), 초월함수(`sin`, `cos`, `log`), 분수 어순 반전, 한국어 받침 기반 조사 자동 보정까지 통합한다.

### 6.1 숫자·소수점·결합 토큰 변환 (`crates/ab-math/src/number_ko.rs`)

**v1.1 규약 (구현: `crates/ab-math/src/number_ko.rs`)**

* `korean_sino_number`: 만/억/조/**경** 단위(원안은 `경` 누락으로 10^16 이상에서 단위 소실). 만 단위 덩어리가 정확히 1이면 `만`(원안은 `일만`). `1234 → "천이백삼십사"`, `10000 → "만"`, `12345 → "만 이천삼백사십오"`.
* `expand_math_compound_token`: 초월함수(sin/cos/tan/log/ln), 소수점(`3.14 → "삼 점 일 사"`), 계수 결합(`2x → "이 x"`)은 원안과 동일.

### 6.2 LaTeX 변환·조사 보정·역검증 동의어 정규화 (`crates/ab-math/src/lib.rs`)

**v1.1 규약 (구현: `crates/ab-math/src/lib.rs`)**

* `latex_to_korean`: 원안 규칙 유지(분수 어순 반전 `\frac{b}{a} → "a 분의, b"`, 적분/극한/루트/거듭제곱, 그리스 문자, 연산자, 3단계 상세도).
* **조사 교정(원안 결함 수정):** `fix_korean_postposition`은 후행 단어의 첫 글자만 보고 교체하면 안 된다(`$k$이다 → 케이가다`, `$n$은행` 훼손). **"조사 + 허용 접미(도/만/서/의/까지/부터/에/에서) 또는 단독"인 경우에만** 교정한다. `으로/로`를 지원하고 ㄹ받침은 `로`를 쓴다.
* `normalize_math_for_verification`: 역검증 동의어 통합(플러스→더하기, 마이너스→빼기, …). 
* 필수 테스트: `$x^2$은 → "엑스 제곱은"`, `$\pi$가 → "파이가"`, `$\frac{2x+1}{3.14}$ → "삼 점 일 사 분의, 이 엑스 더하기 일"`, `이다`/`은행`이 훼손되지 않을 것.

---

## 7. `ab-parser`: 문서 파싱, 이미지 제외/수식 분리 및 Phase 1 LLM 프로토콜

### 7.1 인코딩 복구, Reflow, EPUB 이미지 분류, 동적 묶음 (`crates/ab-parser/src/lib.rs`)

**v1.1 규약 (구현: `crates/ab-parser/src/lib.rs`)** — 함수 시그니처·동작은 원안과 동일(`decode_text_auto`, `reflow_korean_txt`, `detect_book_mode`, `classify_epub_image`, `build_triple_text`, `group_for_prosody`, `compute_chunk_hash`).

* `classify_epub_image`: alt에 LaTeX 신호(`\`, `^`, `=`, `∑`)가 있으면 `UseAltLatex`; 높이 ≤ 110px ∧ 가로세로비 ≥ 0.8 ∧ 단색비 ≥ 0.88이면 `RouteToMathOcr`; 그 외 `ExcludeIllustration`.
* `build_triple_text`: `display_text`는 원문 그대로, `tts_input_text`는 한자 병기 제거 + 수식 구어체 + 조사 교정, `verify_ref_text`는 동의어 통합. 세 필드는 독립 보존.
* `.epub` 실제 파싱(ZIP/XML)은 **미구현**(분류 함수만 존재). `.txt`만 `init` 가능.

### 7.2 Phase 1 LLM 대본·화자 분석 프롬프트 및 JSON 계약 (`llm_analyzer.rs`)

`llama-server`의 OpenAI 호환 엔드포인트(`/v1/chat/completions`)에 `response_format: { "type": "json_object" }` 또는 GBNF JSON 스키마를 강제하여 호출한다.

* **누적 캐릭터 레지스트리 주입 규칙:**
  * 챕터 $N$ 요청 시 SQLite `characters` 테이블에서 현재까지 확정된 모든 인물(`canonical_id`, `display_name`, `aliases`, `gender`, `age_band`)을 JSON 배열로 시스템 프롬프트에 포함한다.
  * 챕터가 4,000자를 초과하면 문단 경계로 2,500~3,500자 슬라이딩 윈도우(직전 5문장의 화자 이력 컨텍스트 포함)로 분할 호출한다.

* **LLM 출력 JSON 계약:**
```json
{
  "character_updates": [
    {
      "action": "new_character | add_alias",
      "canonical_id": "char_chulsoo",
      "display_name": "김철수",
      "new_aliases": ["김 대리"],
      "gender": "male",
      "age_band": "30s",
      "voice_prompt": "차분하고 약간 허스키한 30대 남성, 또렷한 발음과 중간 속도"
    }
  ],
  "utterances": [
    {
      "speaker_id": "char_chulsoo",
      "speaker_confidence": 0.94,
      "lang": "ko",
      "emotion": "Neutral | Soft | Intense | Joyful | Tense",
      "is_monologue": false,
      "continuation": false,
      "display_text": "10시 10분까지 3명 모두 모여야 해. $x^2$은 양수야.",
      "context_normalized_text": "열 시 십 분까지 세 명 모두 모여야 해. $x^2$은 양수야."
    }
  ]
}
```

* **후처리 규칙 (구현: `crates/ab-parser/src/llm_analyzer.rs`):**
  * `character_updates`는 **청크 삽입보다 먼저** 레지스트리에 반영한다(`apply_character_updates`): `new_character`는 신규 등록(+한글 3음절 이름이면 `김철수 → 철수` 자동 별칭), `add_alias`는 별칭 병합(대상이 없으면 신규 취급). 같은 별칭이 다른 인물과 충돌하면 **먼저 등록된 인물이 유지**된다. `narrator`/`__ambiguous__` 같은 예약 ID는 LLM이 덮어쓸 수 없다.
  * 발화의 `speaker_id`는 `resolve_speaker`로 정식 ID/표시명/별칭(공백 무시) → `canonical_id`로 해석한다. **해석 불가(환각·미등록 ID)는 신뢰도와 무관하게 `__ambiguous__` + `AmbiguousSpeaker`로 격리**한다(그렇지 않으면 FK 위반으로 빌드가 중단된다).
  * `speaker_confidence < 0.75` → `AmbiguousSpeaker`.
  * 챕터가 4,000자를 넘으면 `split_into_windows`로 문단 경계 분할(윈도우 ≤ 3,500자), 직전 5발화 이력은 `speaker_history_hint`, 누적 레지스트리는 `registry_prompt_json`으로 프롬프트에 주입.
  * 책 전체 분석 후 대사 5문장 미만 인물은 `assign_extra_pool`로 성별·연령대별 `extra_01..08`에 결정론적으로 매핑.
  * 호흡 간격(`assign_pauses`): 다음 청크가 분할 대화(`continuation`) 120ms / 동일 화자 300ms / 화자 전환 550ms / 챕터 끝 1100ms.
  * 실제 `llama-server` 호출 어댑터는 사이드카가 필요해 **미구현**(JSON 계약 파싱·후처리만 구현·테스트).

---

## 8. `ab-tts`: 선택형 TTS 어댑터, 보이스 앵커 및 에스컬레이션 재시도

```rust
// crates/ab-tts/src/lib.rs
use ab_core::models::{CharacterProfile, EmotionTag};
use anyhow::Result;
use async_trait::async_trait;

#[derive(Debug, Clone)]
pub struct SynthRequest {
    pub text: String,
    pub lang: String,
    pub anchor_wav_path: Option<String>,
    pub anchor_transcript: Option<String>,
    pub preset_voice: Option<String>,
    pub emotion: EmotionTag,
    pub seed: u64,
    pub temperature: f32,
}

#[derive(Debug, Clone)]
pub struct AudioBuffer {
    pub samples: Vec<f32>, // 모노 [-1.0, 1.0]
    pub sample_rate: u32,
}

#[async_trait]
pub trait TtsEngine: Send + Sync {
    fn model_id(&self) -> &str;
    fn supports_cloning(&self) -> bool;
    async fn synthesize(&self, req: &SynthRequest) -> Result<AudioBuffer>;
}

/// 3단계 에스컬레이션 재시도 전략 (무한 루프 차단)
pub fn escalate_text_for_retry(original: &str, attempt: u8) -> (Vec<String>, f32) {
    match attempt {
        0 => (vec![original.to_string()], 0.7),
        1 => (vec![original.to_string()], 0.45),
        _ => {
            let chars: Vec<char> = original.chars().collect();
            let mid = chars.len() / 2;
            let split_idx = chars
                .iter()
                .enumerate()
                .filter(|(_, &c)| c == ',' || c == ' ')
                .min_by_key(|(i, _)| (*i as isize - mid as isize).abs())
                .map(|(i, _)| i)
                .unwrap_or(mid);
            let left: String = chars[..split_idx].iter().collect();
            let right: String = chars[split_idx..].iter().collect();
            let parts: Vec<String> = [left.trim(), right.trim()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            if parts.is_empty() { (vec![original.to_string()], 0.4) } else { (parts, 0.4) }
        }
    }
}

/// 프리셋 전용 경량 엔진(Supertonic / Kokoro)용 결정론적 화자 슬롯 매퍼
pub struct VoiceSlotMapper {
    pub male_presets: Vec<String>,
    pub female_presets: Vec<String>,
}

impl VoiceSlotMapper {
    pub fn assign_presets(&self, characters: &mut [CharacterProfile]) {
        let mut m_idx = 0usize;
        let mut f_idx = 0usize;
        for ch in characters.iter_mut() {
            if ch.preset_fallback.is_some() { continue; }
            let is_female = ch.gender.to_lowercase().contains('f') || ch.gender.contains("여");
            let pool = if is_female { &self.female_presets } else { &self.male_presets };
            if pool.is_empty() { continue; }
            let idx = if is_female { &mut f_idx } else { &mut m_idx };
            ch.preset_fallback = Some(pool[*idx % pool.len()].clone());
            *idx += 1;
        }
    }
}
```

* **보이스 앵커 사전 검증 프로토콜:**
  1. `Qwen3-TTS 1.7B VoiceDesign`으로 캐릭터당 5~10초 분량의 기준 문장(정확한 `anchor_transcript` 포함)을 생성한다.
  2. 앞뒤 무음 VAD 트리밍 $\rightarrow$ `-18 LUFS` 음량 정규화 $\rightarrow$ `Cohere Transcribe 2` 역검증(자모 CER 3% 이하) 통과 시에만 `voices/{canonical_id}/neutral.wav`로 확정한다.
  3. 확정 직후 16kHz로 리샘플링하여 `WeSpeaker` 화자 임베딩(256차원 `Vec<f32>`)을 1회 추출해 SQLite `characters.anchor_embedding`에 저장한다.

---

## 9. `ab-verifier`: 2축 계층형 역검증 (DSP + G2P CER + Transcribe 2 + WeSpeaker)

### 9.1 VAD 트리밍 선행 DSP 물리 필터 (`crates/ab-verifier/src/dsp.rs`)

* **설계 패치 반영:** 내부 무음을 측정하기 전 양 끝단의 저에너지(`rms < 0.015`) 여백을 먼저 잘라내어 꼬리 숨소리에 의한 오탐을 제거한다.

```rust
#[derive(Debug, Clone)]
pub struct DspReport {
    pub duration_sec: f32,
    pub rms_db: f32,
    pub clipping_ratio: f32,
    pub max_internal_silence_sec: f32,
    pub tail_energy_drop_abrupt: bool,
    pub spectral_flatness_anomaly: bool,
    pub reject_reason: Option<String>,
}

pub fn analyze_dsp(samples_16k: &[f32], syllable_count: usize) -> DspReport {
    let sample_rate = 16_000u32;
    let duration_sec = samples_16k.len() as f32 / sample_rate as f32;
    let sum_sq: f32 = samples_16k.iter().map(|s| s * s).sum();
    let rms = (sum_sq / samples_16k.len().max(1) as f32).sqrt();
    let rms_db = 20.0 * rms.max(1e-9).log10();

    let clipped = samples_16k.iter().filter(|&&s| s.abs() >= 0.995).count();
    let clipping_ratio = clipped as f32 / samples_16k.len().max(1) as f32;

    let win = 320usize; // 20ms @ 16kHz
    let frame_rms: Vec<f32> = samples_16k
        .chunks(win)
        .map(|f| (f.iter().map(|s| s * s).sum::<f32>() / f.len() as f32).sqrt())
        .collect();

    // 앞뒤 무음 여백 트리밍 후 유효 발화 구간 내부 무음만 검사
    let first_active = frame_rms.iter().position(|&r| r >= 0.015).unwrap_or(0);
    let last_active = frame_rms.iter().rposition(|&r| r >= 0.015).unwrap_or(0);
    let mut cur_sil = 0usize;
    let mut max_sil = 0usize;
    if last_active > first_active {
        for &r in &frame_rms[first_active..=last_active] {
            if r < 0.01 {
                cur_sil += 1;
                max_sil = max_sil.max(cur_sil);
            } else {
                cur_sil = 0;
            }
        }
    }
    let max_internal_silence_sec = max_sil as f32 * 0.02;

    let tail_energy_drop_abrupt = frame_rms
        .last()
        .map(|&last| last > 0.08 && last > rms * 0.65)
        .unwrap_or(false);

    let zc = samples_16k.windows(2).filter(|w| (w[0] >= 0.0) != (w[1] >= 0.0)).count();
    let zcr = zc as f32 / samples_16k.len().max(1) as f32;
    let spectral_flatness_anomaly = zcr > 0.42;

    let expected_min = if syllable_count < 3 { 0.15 } else { syllable_count as f32 / 8.5 };
    let expected_max = if syllable_count < 3 { 1.8 } else { (syllable_count as f32 / 1.8).max(2.5) };

    let mut reject_reason = None;
    if rms_db < -48.0 {
        reject_reason = Some("무음 또는 극저음량 청크".into());
    } else if clipping_ratio > 0.02 {
        reject_reason = Some(format!("파형 클리핑 과다 ({:.1}%)", clipping_ratio * 100.0));
    } else if duration_sec < expected_min || duration_sec > expected_max {
        reject_reason = Some(format!("음절 대비 길이 이상 ({:.2}s, 허용 {:.2}~{:.2}s)", duration_sec, expected_min, expected_max));
    } else if max_internal_silence_sec > 1.25 {
        reject_reason = Some(format!("내부 비정상 무음 ({:.2}s)", max_internal_silence_sec));
    } else if tail_energy_drop_abrupt {
        reject_reason = Some("말꼬리 에너지 급단절 감지".into());
    } else if spectral_flatness_anomaly {
        reject_reason = Some("고주파 금속성 보코더 잡음 감지".into());
    }

    DspReport {
        duration_sec,
        rms_db,
        clipping_ratio,
        max_internal_silence_sec,
        tail_energy_drop_abrupt,
        spectral_flatness_anomaly,
        reject_reason,
    }
}
```

### 9.2 한국어 G2P 발음열 및 자모 CER (`crates/ab-verifier/src/g2p_cer.rs`)

* **설계 패치 반영:** 구개음화, 유음화, 비음화, **겹받침 대표음 단순화**, **경음화**, 단순 연음 6단 규칙을 모두 적용한 뒤 자모(Jamo) 레벤슈타인 거리와 마지막 4음절 말꼬리 CER을 산출한다.

**v1.1 규약 (구현: `crates/ab-verifier/src/g2p_cer.rs`)** — 원안 코드는 **M2 합격 ③을 통과할 수 없는 결함**이 있어 재작성했다.

규칙 적용 순서(인접 음절 쌍마다, 앞 음절 받침 `a`, 뒤 음절 초성 `b`):

1. **모음(초성 ㅇ) 앞:** ㄷ/ㅌ + `이` → 구개음화(지/치); 겹받침 연음 분해(`값이→갑씨`, `읽어→일거`, ㄳ/ㄽ/ㅄ의 뒤 ㅅ은 ㅆ); ㅎ 탈락; 홑받침 연음.
2. **격음화:** ㅎ받침 + ㄱ/ㄷ/ㅈ, 폐쇄음받침 + ㅎ초성.
3. **대표음화:** 겹받침(ㄳㄵㄶㄺㄻㄼㄽㄾㄿㅀㅄ)·ㄲ·ㅋ·ㅅㅆㅈㅊㅌㅍ → 7종성.
4. **ㄹ 비음화:** {ㅁ,ㅇ,ㄱ,ㅂ} + ㄹ → ㄹ을 ㄴ으로 (`독립→동닙`, `심리→심니`).
5. **유음화:** ㄴ+ㄹ, ㄹ+ㄴ → ㄹㄹ.
6. **비음화:** {ㄱ,ㄷ,ㅂ} + {ㄴ,ㅁ} → {ㅇ,ㄴ,ㅁ}.
7. **경음화:** {ㄱ,ㄷ,ㅂ}받침 + 평음 초성(ㄱㄷㅂㅅㅈ) → 경음.

* CER: 양쪽에 `normalize_math_for_verification` → G2P → 자모(NFD) 레벤슈타인. `tail_jamo_cer`는 양쪽 말꼬리 4음절 비교.
* 필수 테스트: `compute_g2p_jamo_cer("독립과 학교", "동닙과 학꾜").full_jamo_cer == 0.0`.
* 한계: 용언 어간 뒤 경음화(`앉다→안따`)는 형태소 정보가 필요해 근사하지 않는다.

### 9.3 계층형 검증기 & Cohere Transcribe 2 / WeSpeaker 연동 계약 (`crates/ab-verifier/src/lib.rs`)

```rust
pub mod dsp;
pub mod g2p_cer;

use ab_core::models::{EmotionTag, WordTimestamp};
use anyhow::Result;
use async_trait::async_trait;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct AsrOutput {
    pub text: String,
    pub timestamps: Vec<WordTimestamp>,
}

#[async_trait]
pub trait AsrEngine: Send + Sync {
    /// 계약:
    /// 1. 입력 pcm_16k는 반드시 16kHz float32 모노여야 한다.
    /// 2. Cohere Transcribe 2 (FastConformer + GQA) ONNX/CrispASR 구현체는
    ///    반드시 verbatim 모드 토큰과 명시적 lang 코드("ko", "en", "ja")를 6토큰 프롬프트에 주입한다.
    /// 3. with_timestamps == false일 때는 타임스탬프 헤드를 생략해 속도/메모리를 절약한다.
    async fn transcribe_verbatim(&self, pcm_16k: &[f32], lang: &str, with_timestamps: bool) -> Result<AsrOutput>;
}

#[async_trait]
pub trait SpeakerEmbedder: Send + Sync {
    /// WeSpeaker ResNet34 / CAM++ ONNX (80-bin Fbank @ 16kHz → 256-dim L2-normalized embedding)
    async fn extract_embedding(&self, pcm_16k: &[f32]) -> Result<Vec<f32>>;
}

#[derive(Debug, Clone)]
pub enum VerificationVerdict {
    Pass { cer: f32, speaker_sim: Option<f32>, timestamps: Vec<WordTimestamp> },
    Warning { cer: f32, speaker_sim: Option<f32>, reason: String },
    Fail { cer: Option<f32>, speaker_sim: Option<f32>, reason: String },
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() { return 0.0; }
    let (mut dot, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
    for (&x, &y) in a.iter().zip(b.iter()) { dot += x * y; na += x * x; nb += y * y; }
    let d = na.sqrt() * nb.sqrt();
    if d <= 1e-8 { 0.0 } else { dot / d }
}

pub struct CascadeVerifier {
    pub tier1_nano: Box<dyn AsrEngine>,
    pub tier2_judge: Option<Box<dyn AsrEngine>>,
    pub speaker_embedder: Option<Box<dyn SpeakerEmbedder>>,
}

impl CascadeVerifier {
    pub async fn verify_chunk_16k(
        &self,
        pcm_16k: &[f32],
        ref_text: &str,
        lang: &str,
        speaker_id: &str,
        emotion: EmotionTag,
        anchor_embeddings: &HashMap<String, Vec<f32>>,
    ) -> Result<VerificationVerdict> {
        let syllables = ref_text.chars().filter(|c| c.is_alphanumeric()).count();

        // 0축: Zero-cost DSP
        let dsp_res = dsp::analyze_dsp(pcm_16k, syllables);
        if let Some(reason) = dsp_res.reject_reason {
            return Ok(VerificationVerdict::Fail { cer: None, speaker_sim: None, reason: format!("DSP: {}", reason) });
        }

        // 2축: 음색 일관성 (3음절 미만 초단문 면제)
        let mut speaker_sim_opt = None;
        if syllables >= 3 {
            if let (Some(emb_engine), Some(target_emb)) = (&self.speaker_embedder, anchor_embeddings.get(speaker_id)) {
                let cur_emb = emb_engine.extract_embedding(pcm_16k).await?;
                let target_sim = cosine_similarity(&cur_emb, target_emb);
                speaker_sim_opt = Some(target_sim);

                let abs_thresh = if matches!(emotion, EmotionTag::Neutral) { 0.62 } else { 0.52 };
                let best_other = anchor_embeddings
                    .iter()
                    .filter(|(k, _)| k.as_str() != speaker_id)
                    .map(|(_, v)| cosine_similarity(&cur_emb, v))
                    .fold(-1.0f32, f32::max);

                if target_sim < abs_thresh && (target_sim - best_other) < 0.05 {
                    return Ok(VerificationVerdict::Fail {
                        cer: None,
                        speaker_sim: Some(target_sim),
                        reason: format!("음색 이탈(Voice Drift): 본인 {:.2} vs 타 화자 {:.2}", target_sim, best_other),
                    });
                }
            }
        }

        // 1축-A: Cohere Transcribe 2 Nano 전수 검사
        let nano_out = self.tier1_nano.transcribe_verbatim(pcm_16k, lang, false).await?;
        let nano_cer = g2p_cer::compute_g2p_jamo_cer(ref_text, &nano_out.text);
        if nano_cer.full_jamo_cer <= 0.05 && nano_cer.tail_jamo_cer <= 0.25 {
            return Ok(VerificationVerdict::Pass {
                cer: nano_cer.full_jamo_cer,
                speaker_sim: speaker_sim_opt,
                timestamps: nano_out.timestamps,
            });
        }

        // 1축-B: 의심 구간만 Cohere Transcribe 2 (2B) 정밀 심판
        let (final_out, final_cer) = if let Some(judge) = &self.tier2_judge {
            let out = judge.transcribe_verbatim(pcm_16k, lang, true).await?;
            let cer = g2p_cer::compute_g2p_jamo_cer(ref_text, &out.text);
            (out, cer)
        } else {
            (nano_out, nano_cer)
        };

        if final_cer.full_jamo_cer <= 0.05 && final_cer.tail_jamo_cer <= 0.25 {
            Ok(VerificationVerdict::Pass {
                cer: final_cer.full_jamo_cer,
                speaker_sim: speaker_sim_opt,
                timestamps: final_out.timestamps,
            })
        } else if final_cer.full_jamo_cer <= 0.15 && final_cer.tail_jamo_cer <= 0.35 {
            Ok(VerificationVerdict::Warning {
                cer: final_cer.full_jamo_cer,
                speaker_sim: speaker_sim_opt,
                reason: format!("고유명사/경미 오차 의심 (CER {:.1}%)", final_cer.full_jamo_cer * 100.0),
            })
        } else {
            Ok(VerificationVerdict::Fail {
                cer: Some(final_cer.full_jamo_cer),
                speaker_sim: speaker_sim_opt,
                reason: format!("내용 불일치 (전체 {:.1}%, 말꼬리 {:.1}%)", final_cer.full_jamo_cer * 100.0, final_cer.tail_jamo_cer * 100.0),
            })
        }
    }
}
```

---

## 10. `ab-audio`: 리샘플링, 컴포트 노이즈, 2-Pass `loudnorm` 및 증분 M4B

### 10.1 모노 리샘플러 (`crates/ab-audio/src/resample.rs`)

**v1.1 규약 (구현: `crates/ab-audio/src/resample.rs`)** — 원안은 마지막 청크를 0으로 채워 `process`하고 필터 지연/꼬리를 flush하지 않아 출력이 지연·절단되었다.

* `FftFixedIn(1024, sub_chunks=2)`로 `input_frames_next()` 단위 처리 → 마지막 조각은 `process_partial` → 무입력 flush 반복 → `output_delay()`만큼 앞을 버리고 `expected = len × dst/src`로 맞춘다.
* 필수 테스트: 24k/44.1k → 16k 길이 오차 < 1%, 마지막 0.1초에 에너지가 남아 있을 것.

### 10.2 페이드, 컴포트 노이즈, 진정한 2-Pass `loudnorm` 및 M4B 리먹싱 (`crates/ab-audio/src/lib.rs`)

* **설계 패치 반영:** 1-Pass에서 FFmpeg `loudnorm=print_format=json` 출력을 파싱하여 2-Pass에 `linear=true` 선형 보정값을 주입함으로써 오디오북 음량 펌핑을 완전히 제거한다.

**v1.1 규약 (구현: `crates/ab-audio/src/lib.rs`)**

* `apply_cosine_fade`, `apply_emotion_gain`, `generate_comfort_noise`(−68 dBFS, 결정론 시드)는 원안과 동일. **10ms 경계 페이드는 합성 직후 한 번만** 적용한다(내보내기에서 다시 적용하면 페이드 곡선이 제곱됨).
* `encode_chapter_m4a_2pass`: 1-Pass `print_format=json` 통계 → 2-Pass `linear=true`. **`-ar 24000 -ac 1`을 반드시 명시한다** — `loudnorm`은 출력을 192kHz로 업샘플하므로, 명시하지 않으면 AAC 인코더가 EINVAL(exit 234)로 실패하거나 96kHz AAC가 생성된다. 1-Pass 통계가 비유한값(`-inf`)이면 무음/너무 짧은 챕터로 보고 명시적 오류. 실패 시 ffmpeg stderr 꼬리를 오류에 포함.
* `remux_m4b_with_chapters`: concat demuxer + ffmetadata 챕터 + `-c copy`.
* `subtitle.rs`: `Cue{start_ms,end_ms,text}` → SRT/LRC(텍스트는 `display_text`).
* 필수 테스트: 합성 신호는 **10초 이상**(짧은 신호는 integrated LUFS가 불안정), 출력 −18 ± 1 LUFS.

---

## 11. `ab-bench`: 모델별 자체 비교 분석 및 블라인드 청취 리포트

* **설계 패치 반영:** TTS 모델이 24kHz 또는 44.1kHz로 출력한 오디오를 `ab_audio::resample::resample_mono(..., VERIFIER_SR)`로 **16kHz 변환한 뒤** `CascadeVerifier::verify_chunk_16k`에 전달한다.

**v1.1 규약 (구현: `crates/ab-bench/src/lib.rs`)**

* 측정: 워밍업 1회 + 샘플당 3회 중앙값 RTF. `Effective RTF = Raw RTF × (1 + avg_retries)`. 재시도 추정: Pass 0, Warning +1, Fail +2(근사치).
* 채점은 항상 16kHz 리샘플 후 고정 심판으로. Linux `/proc/self/{status,stat}`에서 피크 RSS(`VmHWM`)와 major page fault 델타를 기록(그 외 OS는 0 — 스왑 감지 불가를 호출 측이 인지).
* `to_db_record` → `benchmark_history` 저장 후 `latest_benchmark`로 조회.
* **블라인드 리포트(원안 결함 수정):** 후보 순서를 `seed`로 결정론적 셔플; 모델명·지표는 DOM이 아니라 JS 데이터에 두고 "공개" 클릭 시에만 렌더; 오디오는 `blind_audio/cand_X.wav`로 중립 이름 복사 + 상대경로; JSON의 `<`는 `\u003c`로 이스케이프. 라벨↔모델 매핑은 함수 반환값으로만 제공.

---

## 12. `ab-app`: CLI 인터페이스 및 Tauri v2 GUI 확장 경계

### 12.1 CLI 명령 체계 (`clap`)

```text
voxforge profile                          # CPU/SIMD/가용RAM/Direct I/O NVMe 측정 및 최적 스택 추천
voxforge bench --stage tts --models ...   # 선택 모델 골든팩 비교, Effective RTF 표 + blind_report.html 생성
voxforge init <book.txt|epub>             # 인코딩 복구·Reflow·수식 변환·모드(단일/다화자) 판별
voxforge analyze <project_dir>            # Phase 1: Qwen4/Qwen3.5 대본·화자 분석 후 사이드카 완전 종료
voxforge anchors <project_dir>            # 캐릭터 보이스 앵커 창조·사전 검증·화자 임베딩 추출
voxforge build <project_dir>              # Phase 2~3: TTS 합성 + 2축 역검증 + 에스컬레이션 재시도 (중단 이어하기)
voxforge review <project_dir>             # AmbiguousSpeaker / Warning / NeedsManualFix 구간 검수·수정
voxforge export <project_dir> --format m4b --subtitles lrc   # 2-Pass loudnorm 챕터 캐시 + -c copy M4B/자막 출력
```

### 12.2 Tauri v2 GUI 부착 규칙
* `ab-app::pipeline`의 모든 핵심 함수는 `tokio::sync::mpsc::Sender<PipelineEvent>`와 `tokio_util::sync::CancellationToken`을 인자로 받는다.
* CLI는 `PipelineEvent`를 터미널 진행률 바로 출력하고, 추후 Tauri v2는 동일 함수를 `#[tauri::command]`로 감싸 `app.emit("pipeline-event", event)`로 프론트엔드에 중계한다.

---

## 13. 구현 마일스톤 및 자동 검증 기준 (Acceptance Tests)

AI 코딩 에이전트는 아래 마일스톤 순서대로 구현하고, 각 단계의 `cargo test` 단언(Assertion)을 모두 통과한 뒤 다음 마일스톤으로 진행한다.

| 마일스톤 | 구현 범위 | 필수 자동 테스트 및 합격 기준 (v1.1) |
| :--- | :--- | :--- |
| **M1. 코어·프로파일러** | `ab-core`(DbHandle WAL, OS 프로세스 가드), `ab-profiler`, `models.toml` | ① 헬퍼 프로세스를 SIGKILL했을 때 사이드카 잔존 0건 **그리고** 사이드카를 짧게 사는 스레드에서 spawn한 뒤 그 스레드가 종료돼도 사이드카가 생존(+순진한 prctl 방식은 조기 사망함을 보이는 대조 테스트).<br>② 모의 `HardwareSnapshot`으로 **세 입력**(예: 가용 20GB·NVMe·디스크 100GB → `TierA`, 16GB → `TierB`, 8GB → `TierC`) 정확 분기 + LLM 자동 강등 + 12GB 미만 `StrictExclusive`.<br>③ `DbHandle` 다중 태스크 동시 갱신 유실 0건 + 예약 화자 FK 통과/미등록 화자 거부. |
| **M2. 파서·수식·G2P** | `ab-parser`, `ab-math`, `ab-verifier::g2p_cer` | ① `$x^2$은 → "엑스 제곱은"`, `$\pi$가 → "파이가"`, 비조사(`이다`/`은행`) 불변.<br>② `$\frac{2x+1}{3.14}$ → "삼 점 일 사 분의, 이 엑스 더하기 일"`.<br>③ `compute_g2p_jamo_cer("독립과 학교", "동닙과 학꾜").full_jamo_cer == 0.0`.<br>④ `classify_epub_image`: 800x600 사진 → `ExcludeIllustration`, 180x48 단색 → `RouteToMathOcr`. |
| **M3. 단일 낭독 MVP** | TTS 엔진(`Supertonic`/`Qwen3-TTS 0.6B`), `Transcribe 2 Nano`, `ab-audio` | ① 24kHz/44.1kHz → 16kHz 리샘플 길이 오차 1% 미만(꼬리 flush 포함).<br>② `encode_chapter_m4a_2pass` 출력이 FFmpeg `ebur128`로 **−18 ± 1 LUFS**(입력 **≥ 10초**).<br>③ 단편 1권 합성 → 중단 → 이어하기 → `-c copy` M4B. **MOCK 엔진 통과는 "파이프라인 배선 검증"이며 M3 합격이 아니다. 실제 엔진으로 재검증 필요.** |
| **M4. 다화자·2축 QA** | LLM 대본 분석, 보이스 앵커, `Transcribe 2 (2B)`, `WeSpeaker` | ① **결정론 테스트:** canned JSON 3개 챕터(1장 신규 인물, 2장 `add_alias`, 3장 별칭 발화)에서 `김철수`/`철수`/`김 대리`가 하나의 `canonical_id`로 해석되고, 미등록·환각 ID는 `AmbiguousSpeaker`로 격리되며 FK 중단이 없을 것. **별도 LLM 평가(eval):** 실제 모델이 그런 JSON을 생성하는 정확도(비결정적이므로 합격 기준이 아닌 측정치).<br>② 타 화자 음성 주입 시 `CascadeVerifier`가 `VoiceDrift` `Fail`(모의 임베더로 로직 검증 + 실제 WeSpeaker로 임계값 보정).<br>③ 말꼬리 0.5초 절단 시 DSP 또는 `tail_jamo_cer`가 `Fail`하고 에스컬레이션 2분할 재시도가 동작(상한 3회, 이후 `NeedsManualFix`). |
| **M5. 벤치마크·GUI** | `ab-bench`, `ab-app` CLI, (선택) Tauri v2 | ① 2종 이상 모델 비교 후 `Effective RTF` 계산 및 `benchmark_history` 기록·조회 확인.<br>② `blind_report.html` 생성, 오디오 재생 경로 유효성, 모델명이 공개 전 DOM에 없을 것. |

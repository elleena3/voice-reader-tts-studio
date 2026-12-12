# VoxForge-RS: AI 구현용 마스터 설계 명세서 (v1.0)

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

[workspace.dependencies]
anyhow = "1.0"
thiserror = "2.0"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
toml = "0.8"
tokio = { version = "1.42", features = ["full"] }
async-trait = "0.1"
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter"] }
rusqlite = { version = "0.32", features = ["bundled"] }
sha2 = "0.10"
hex = "0.4"
regex = "1.11"
once_cell = "1.20"
sysinfo = "0.33"
reqwest = { version = "0.12", features = ["json"] }
ort = { version = "2.0.0-rc.9", features = ["ndarray"] }
ndarray = "0.16"
hound = "3.5"
rubato = "0.16"
chardetng = "0.1"
encoding_rs = "0.8"
quick-xml = "0.37"
zip = "2.2"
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

```rust
use crate::models::*;
use anyhow::Result;
use rusqlite::{params, Connection};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct DbHandle {
    inner: Arc<Mutex<ProjectDb>>,
}

impl DbHandle {
    pub fn open(path: &Path) -> Result<Self> {
        let db = ProjectDb::open(path)?;
        Ok(Self { inner: Arc::new(Mutex::new(db)) })
    }

    pub async fn upsert_character(&self, c: &CharacterProfile) -> Result<()> {
        let guard = self.inner.lock().await;
        guard.upsert_character(c)
    }

    pub async fn update_chunk_verification(
        &self,
        chunk_id: &str,
        status: ChunkStatus,
        retry_count: u8,
        cer: Option<f32>,
        sim: Option<f32>,
        wav_path: Option<&str>,
        timestamps_json: Option<&str>,
    ) -> Result<()> {
        let guard = self.inner.lock().await;
        guard.update_chunk_verification(chunk_id, status, retry_count, cer, sim, wav_path, timestamps_json)
    }
}

pub struct ProjectDb {
    conn: Connection,
}

impl ProjectDb {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;",
        )?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS project_meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS characters (
                canonical_id TEXT PRIMARY KEY,
                display_name TEXT NOT NULL,
                aliases_json TEXT NOT NULL,
                role_type TEXT NOT NULL,
                gender TEXT NOT NULL,
                age_band TEXT NOT NULL,
                voice_prompt TEXT NOT NULL,
                anchor_wav_path TEXT NOT NULL,
                anchor_transcript TEXT NOT NULL,
                anchor_embedding BLOB,
                intense_anchor_path TEXT,
                soft_anchor_path TEXT,
                preset_fallback TEXT,
                fixed_seed INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS chunks (
                chunk_id TEXT PRIMARY KEY,
                chapter_idx INTEGER NOT NULL,
                seq_idx INTEGER NOT NULL,
                lang TEXT NOT NULL,
                speaker_id TEXT NOT NULL,
                speaker_confidence REAL NOT NULL,
                emotion TEXT NOT NULL,
                is_monologue INTEGER NOT NULL,
                continuation INTEGER NOT NULL,
                pause_after_ms INTEGER NOT NULL,
                display_text TEXT NOT NULL,
                tts_input_text TEXT NOT NULL,
                verify_ref_text TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                status TEXT NOT NULL,
                retry_count INTEGER NOT NULL DEFAULT 0,
                last_cer REAL,
                last_speaker_sim REAL,
                wav_path TEXT,
                word_timestamps_json TEXT,
                FOREIGN KEY(speaker_id) REFERENCES characters(canonical_id)
            );
            CREATE INDEX IF NOT EXISTS idx_chunks_chapter_seq ON chunks(chapter_idx, seq_idx);
            CREATE INDEX IF NOT EXISTS idx_chunks_status ON chunks(status);
            CREATE TABLE IF NOT EXISTS chapter_cache (
                chapter_idx INTEGER PRIMARY KEY,
                chapter_title TEXT NOT NULL,
                aggregate_hash TEXT NOT NULL,
                m4a_path TEXT NOT NULL,
                duration_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS benchmark_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                hardware_fingerprint TEXT NOT NULL,
                stage TEXT NOT NULL,
                model_id TEXT NOT NULL,
                raw_rtf REAL,
                effective_rtf REAL,
                avg_retries REAL,
                peak_ram_mb REAL NOT NULL,
                major_page_faults INTEGER NOT NULL,
                cer_score REAL,
                speaker_sim_score REAL,
                user_blind_votes INTEGER NOT NULL DEFAULT 0,
                measured_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS glossary_whitelist (
                term TEXT PRIMARY KEY,
                accepted_variants_json TEXT NOT NULL
            );",
        )?;
        Ok(())
    }

    pub fn upsert_character(&self, c: &CharacterProfile) -> Result<()> {
        let emb_bytes: Option<Vec<u8>> = c.anchor_embedding.as_ref().map(|v| {
            let mut buf = Vec::with_capacity(v.len() * 4);
            for f in v {
                buf.extend_from_slice(&f.to_le_bytes());
            }
            buf
        });
        self.conn.execute(
            "INSERT INTO characters (
                canonical_id, display_name, aliases_json, role_type, gender, age_band,
                voice_prompt, anchor_wav_path, anchor_transcript, anchor_embedding,
                intense_anchor_path, soft_anchor_path, preset_fallback, fixed_seed
            ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)
            ON CONFLICT(canonical_id) DO UPDATE SET
                aliases_json=excluded.aliases_json,
                anchor_wav_path=excluded.anchor_wav_path,
                anchor_transcript=excluded.anchor_transcript,
                anchor_embedding=excluded.anchor_embedding,
                intense_anchor_path=excluded.intense_anchor_path,
                soft_anchor_path=excluded.soft_anchor_path,
                preset_fallback=excluded.preset_fallback",
            params![
                c.canonical_id,
                c.display_name,
                serde_json::to_string(&c.aliases)?,
                serde_json::to_string(&c.role_type)?,
                c.gender,
                c.age_band,
                c.voice_prompt,
                c.anchor_wav_path,
                c.anchor_transcript,
                emb_bytes,
                c.intense_anchor_path,
                c.soft_anchor_path,
                c.preset_fallback,
                c.fixed_seed as i64
            ],
        )?;
        Ok(())
    }

    pub fn update_chunk_verification(
        &self,
        chunk_id: &str,
        status: ChunkStatus,
        retry_count: u8,
        cer: Option<f32>,
        sim: Option<f32>,
        wav_path: Option<&str>,
        timestamps_json: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE chunks SET status=?2, retry_count=?3, last_cer=?4, last_speaker_sim=?5,
             wav_path=COALESCE(?6, wav_path), word_timestamps_json=COALESCE(?7, word_timestamps_json)
             WHERE chunk_id=?1",
            params![
                chunk_id,
                serde_json::to_string(&status)?,
                retry_count as i64,
                cer,
                sim,
                wav_path,
                timestamps_json
            ],
        )?;
        Ok(())
    }
}
```

### 4.4 OS 커널 프로세스 가드 (`crates/ab-core/src/process_guard.rs`)

* **구현 규약:**
  * **Linux:** `CommandExt::pre_exec` 내부에서 `libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL)` 호출.
  * **Windows:** 레이스 윈도우를 제거하기 위해 `CreateProcessW`에 `CREATE_SUSPENDED` 플래그를 전달하여 정지 상태로 자식을 띄운 뒤, `CreateJobObjectW` $\rightarrow$ `SetInformationJobObject(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)` $\rightarrow$ `AssignProcessToJobObject`를 완료하고 `ResumeThread`로 실행을 개시한다.
  * `Drop` 구현체에서 `terminate_and_wait()` 후 OS 핸들을 닫아 Phase 전환 시 메모리(최대 18GB)가 즉시 OS에 반환되도록 보장한다.

---

## 5. `ab-profiler`: 하드웨어 분석 및 최적 모델 자동 선택

* **설계 패치 반영:** OS 페이지 캐시 오염을 막기 위해 디스크 4KB 랜덤 읽기 벤치마크는 Windows `FILE_FLAG_NO_BUFFERING`(4KB 정렬 버퍼) / Linux `O_DIRECT`를 우선 시도한다. 권한 또는 파일시스템 제약으로 Direct I/O가 실패하면 `sysinfo::DiskKind::SSD`와 OS 스토리지 버스 정보(NVMe 여부)를 1차 판별 기준으로 폴백한다.

```rust
// crates/ab-profiler/src/lib.rs
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::Instant;
use sysinfo::{DiskKind, Disks, System};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HardwareTier {
    TierA, // 가용 RAM >= 19GB & NVMe & 여유 35GB+ & AVX2+ → Qwen4-35B-A3B (3-bit)
    TierB, // 가용 RAM 10~18.9GB → Qwen4 2-bit(NVMe 시) 또는 Qwen3.5-9B
    TierC, // 가용 RAM < 10GB → Qwen3.5-4B + Supertonic ONNX + Nano
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExecutionTopology {
    StrictExclusive,
    SplitPipeline { tts_threads: usize, asr_threads: usize },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemProfile {
    pub fingerprint: String,
    pub cpu_brand: String,
    pub physical_cores: usize,
    pub safe_inference_threads: usize,
    pub has_avx2: bool,
    pub has_avx512: bool,
    pub total_ram_gb: f64,
    pub available_ram_gb: f64,
    pub free_disk_gb: f64,
    pub is_ssd_or_nvme: bool,
    pub direct_4k_rand_iops: f64,
    pub ram_bandwidth_gbps: f64,
    pub tier: HardwareTier,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelRecommendation {
    pub llm_id: String,
    pub anchor_tts_id: String,
    pub main_tts_id: String,
    pub asr_tier1_id: String,
    pub asr_tier2_id: Option<String>,
    pub topology: ExecutionTopology,
    pub warnings: Vec<String>,
}

pub fn inspect_and_benchmark(work_dir: &Path) -> Result<SystemProfile> {
    let mut sys = System::new_all();
    sys.refresh_all();

    let physical_cores = sys.physical_core_count().unwrap_or(4);
    let safe_inference_threads = physical_cores.saturating_sub(2).max(2);
    let cpu_brand = sys.cpus().first().map(|c| c.brand().to_string()).unwrap_or_else(|| "Unknown".into());
    let total_ram_gb = sys.total_memory() as f64 / 1_073_741_824.0;
    let available_ram_gb = sys.available_memory() as f64 / 1_073_741_824.0;

    let disks = Disks::new_with_refreshed_list();
    let target_disk = disks
        .iter()
        .filter(|d| work_dir.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len());

    let free_disk_gb = target_disk.map(|d| d.available_space() as f64 / 1_073_741_824.0).unwrap_or(0.0);
    let is_ssd_or_nvme = target_disk.map(|d| matches!(d.kind(), DiskKind::SSD)).unwrap_or(false);

    let (has_avx2, has_avx512) = detect_simd();
    let ram_bandwidth_gbps = measure_ram_bandwidth_gbps();
    // 구현 지침: Direct I/O(FILE_FLAG_NO_BUFFERING / O_DIRECT)로 4KB 정렬 버퍼 512회 랜덤 읽기 측정
    let direct_4k_rand_iops = measure_direct_4k_iops(work_dir, is_ssd_or_nvme);

    let is_nvme_grade = is_ssd_or_nvme && direct_4k_rand_iops >= 15_000.0;
    let tier = if available_ram_gb >= 19.0 && is_nvme_grade && free_disk_gb >= 35.0 && has_avx2 {
        HardwareTier::TierA
    } else if available_ram_gb >= 10.0 {
        HardwareTier::TierB
    } else {
        HardwareTier::TierC
    };

    let mut hasher = Sha256::new();
    hasher.update(format!("{}:{}:{:.0}", cpu_brand, physical_cores, total_ram_gb));
    let fingerprint = hex::encode(hasher.finalize())[..16].to_string();

    Ok(SystemProfile {
        fingerprint,
        cpu_brand,
        physical_cores,
        safe_inference_threads,
        has_avx2,
        has_avx512,
        total_ram_gb,
        available_ram_gb,
        free_disk_gb,
        is_ssd_or_nvme,
        direct_4k_rand_iops,
        ram_bandwidth_gbps,
        tier,
    })
}

pub fn recommend_stack(profile: &SystemProfile, is_multi_speaker: bool, is_long_book: bool) -> ModelRecommendation {
    let mut warnings = Vec::new();
    if profile.total_ram_gb > 24.5 {
        warnings.push("24GB 이하 CPU 예산 정책에 맞춰 메모리 사용 상한을 19GB로 고정합니다.".into());
    }

    match profile.tier {
        HardwareTier::TierA => ModelRecommendation {
            llm_id: "qwen4_35b_iq3".into(),
            anchor_tts_id: "qwen3_17b_anchor".into(),
            main_tts_id: if !is_multi_speaker && is_long_book { "supertonic_onnx".into() } else { "qwen3_06b_base".into() },
            asr_tier1_id: "cohere_transcribe2_nano".into(),
            asr_tier2_id: Some("cohere_transcribe2_2b".into()),
            topology: ExecutionTopology::StrictExclusive,
            warnings,
        },
        HardwareTier::TierB => {
            let tts_t = ((profile.safe_inference_threads as f32) * 0.6).round().max(1.0) as usize;
            let asr_t = profile.safe_inference_threads.saturating_sub(tts_t).max(1);
            let use_qwen4_iq2 = profile.available_ram_gb >= 14.5
                && profile.is_ssd_or_nvme
                && profile.direct_4k_rand_iops >= 15_000.0
                && profile.free_disk_gb >= 30.0;
            ModelRecommendation {
                llm_id: if use_qwen4_iq2 { "qwen4_35b_iq2".into() } else { "qwen35_9b_q4".into() },
                anchor_tts_id: "qwen3_17b_anchor".into(),
                main_tts_id: if is_multi_speaker { "qwen3_06b_base".into() } else { "supertonic_onnx".into() },
                asr_tier1_id: "cohere_transcribe2_nano".into(),
                asr_tier2_id: Some("cohere_transcribe2_2b".into()),
                topology: if use_qwen4_iq2 {
                    ExecutionTopology::StrictExclusive
                } else {
                    ExecutionTopology::SplitPipeline { tts_threads: tts_t, asr_threads: asr_t }
                },
                warnings,
            }
        }
        HardwareTier::TierC => {
            warnings.push("가용 RAM 제약으로 경량 스택 및 순차 실행을 강제합니다.".into());
            ModelRecommendation {
                llm_id: "qwen35_4b_q4".into(),
                anchor_tts_id: "supertonic_onnx".into(),
                main_tts_id: "supertonic_onnx".into(),
                asr_tier1_id: "cohere_transcribe2_nano".into(),
                asr_tier2_id: None,
                topology: ExecutionTopology::StrictExclusive,
                warnings,
            }
        }
    }
}

fn detect_simd() -> (bool, bool) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    { (std::is_x86_feature_detected!("avx2"), std::is_x86_feature_detected!("avx512f")) }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    { (true, false) }
}

fn measure_ram_bandwidth_gbps() -> f64 {
    let bytes = 64 * 1024 * 1024;
    let src = vec![0x5Au8; bytes];
    let mut dst = vec![0u8; bytes];
    let start = Instant::now();
    for _ in 0..8 {
        dst.copy_from_slice(&src);
        std::hint::black_box(&dst);
    }
    let elapsed = start.elapsed().as_secs_f64().max(1e-6);
    (bytes as f64 * 8.0 * 2.0) / 1e9 / elapsed
}

fn measure_direct_4k_iops(_work_dir: &Path, is_ssd: bool) -> f64 {
    // AI 구현 지침:
    // Windows: OpenOptionsExt::custom_flags(FILE_FLAG_NO_BUFFERING) + 4KB 정렬 버퍼(Layout::from_size_align(4096, 4096))
    // Linux:   OpenOptionsExt::custom_flags(libc::O_DIRECT) + 4KB 정렬 버퍼
    // Direct I/O 오픈 실패 시 is_ssd 여부 기반 보수적 추정치 반환 (HDD 오탐 방지)
    if is_ssd { 20_000.0 } else { 300.0 }
}
```

---

## 6. `ab-math`: 수식·기호 한국어 구어체 변환, 숫자/소수점, 조사 보정

* **설계 패치 반영:** 다자리 한자어 수(`1234` $\rightarrow$ `"천이백삼십사"`), 소수점(`3.14` $\rightarrow$ `"삼 점 일 사"`), 계수 결합(`2x` $\rightarrow$ `"이 엑스"`), 초월함수(`sin`, `cos`, `log`), 분수 어순 반전, 한국어 받침 기반 조사 자동 보정까지 통합한다.

### 6.1 숫자·소수점·결합 토큰 변환 (`crates/ab-math/src/number_ko.rs`)

```rust
pub fn korean_sino_number(n: u64) -> String {
    if n == 0 { return "영".into(); }
    let digits = ["", "일", "이", "삼", "사", "오", "육", "칠", "팔", "구"];
    let units = ["", "십", "백", "천"];
    let big_units = ["", "만", "억", "조"];
    let mut num = n;
    let mut parts = Vec::new();
    let mut big_idx = 0usize;

    while num > 0 {
        let chunk = (num % 10_000) as usize;
        if chunk > 0 {
            let mut s = String::new();
            let d = [chunk / 1000, (chunk % 1000) / 100, (chunk % 100) / 10, chunk % 10];
            for i in 0..4 {
                if d[i] == 0 { continue; }
                let u_idx = 3 - i;
                if d[i] == 1 && u_idx > 0 {
                    s.push_str(units[u_idx]);
                } else {
                    s.push_str(digits[d[i]]);
                    s.push_str(units[u_idx]);
                }
            }
            if big_idx < big_units.len() {
                s.push_str(big_units[big_idx]);
            }
            parts.push(s);
        }
        num /= 10_000;
        big_idx += 1;
    }
    parts.reverse();
    parts.join(" ")
}

pub fn expand_math_compound_token(tok: &str) -> String {
    match tok {
        "sin" | r"\sin" => return "사인".into(),
        "cos" | r"\cos" => return "코사인".into(),
        "tan" | r"\tan" => return "탄젠트".into(),
        "log" | r"\log" => return "로그".into(),
        "ln"  | r"\ln"  => return "자연로그".into(),
        _ => {}
    }
    if let Some((int_p, frac_p)) = tok.split_once('.') {
        if let Ok(iv) = int_p.parse::<u64>() {
            if !frac_p.is_empty() && frac_p.chars().all(|c| c.is_ascii_digit()) {
                let frac_kor: Vec<&str> = frac_p.chars().map(|c| match c {
                    '0' => "영", '1' => "일", '2' => "이", '3' => "삼", '4' => "사",
                    '5' => "오", '6' => "육", '7' => "칠", '8' => "팔", '9' => "구",
                    _ => "",
                }).collect();
                return format!("{} 점 {}", korean_sino_number(iv), frac_kor.join(" "));
            }
        }
    }
    if let Ok(iv) = tok.parse::<u64>() {
        return korean_sino_number(iv);
    }
    // "2x", "15y" 계수 분리
    let split_pos = tok.find(|c: char| !c.is_ascii_digit()).unwrap_or(0);
    if split_pos > 0 && split_pos < tok.len() {
        if let Ok(iv) = tok[..split_pos].parse::<u64>() {
            let var_part = &tok[split_pos..];
            return format!("{} {}", korean_sino_number(iv), var_part);
        }
    }
    tok.to_string()
}
```

### 6.2 LaTeX 변환·조사 보정·역검증 동의어 정규화 (`crates/ab-math/src/lib.rs`)

```rust
pub mod number_ko;

use ab_core::models::MathVerbosity;
use once_cell::sync::Lazy;
use regex::Regex;

pub fn has_batchim(s: &str) -> bool {
    let last_hangul = s.chars().rev().find(|&c| ('\u{AC00}'..='\u{D7A3}').contains(&c));
    match last_hangul {
        Some(ch) => ((ch as u32) - 0xAC00) % 28 != 0,
        None => false,
    }
}

pub fn fix_korean_postposition(spoken_math: &str, trailing_word: &str) -> String {
    let batchim = has_batchim(spoken_math);
    for (with_b, without_b) in [("은", "는"), ("이", "가"), ("을", "를"), ("과", "와")] {
        if let Some(rest) = trailing_word.strip_prefix(with_b) {
            return format!("{}{}", if batchim { with_b } else { without_b }, rest);
        }
        if let Some(rest) = trailing_word.strip_prefix(without_b) {
            return format!("{}{}", if batchim { with_b } else { without_b }, rest);
        }
    }
    trailing_word.to_string()
}

pub fn latex_to_korean(latex: &str, verbosity: MathVerbosity) -> String {
    let clean = latex.trim();
    if matches!(verbosity, MathVerbosity::Summary) && estimate_complexity(clean) >= 12 {
        return "복잡한 수식이 이어집니다.".to_string();
    }
    let mut out = replace_fractions_recursive(clean);

    static RE_INT: Lazy<Regex> = Lazy::new(|| Regex::new(r"\\int_\{([^}]+)\}\^\{([^}]+)\}").unwrap());
    out = RE_INT.replace_all(&out, "인테그랄 $1 에서 $2 까지 ").to_string();

    static RE_LIM: Lazy<Regex> = Lazy::new(|| Regex::new(r"\\lim_\{([^}]+)\\to\s*([^}]+)\}").unwrap());
    out = RE_LIM.replace_all(&out, "리미트 $1 이 $2 로 갈 때 ").to_string();

    static RE_SQRT: Lazy<Regex> = Lazy::new(|| Regex::new(r"\\sqrt\{([^}]+)\}").unwrap());
    out = RE_SQRT.replace_all(&out, "루트 $1 ").to_string();

    static RE_POW_BRACE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\^\{([^}]+)\}").unwrap());
    out = RE_POW_BRACE.replace_all(&out, |caps: &regex::Captures| match caps[1].trim() {
        "2" => " 제곱".into(),
        "3" => " 세제곱".into(),
        other => format!(" 의 {} 제곱", other),
    }).to_string();

    static RE_POW_SIMPLE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\^([0-9a-zA-Z])").unwrap());
    out = RE_POW_SIMPLE.replace_all(&out, |caps: &regex::Captures| match &caps[1] {
        "2" => " 제곱".into(),
        "3" => " 세제곱".into(),
        other => format!(" 의 {} 제곱", other),
    }).to_string();

    for (k, v) in [
        (r"\pi", " 파이 "), ("π", " 파이 "), (r"\alpha", " 알파 "), ("α", " 알파 "),
        (r"\beta", " 베타 "), ("β", " 베타 "), (r"\theta", " 세타 "), ("θ", " 세타 "),
        (r"\Delta", " 델타 "), ("Δ", " 델타 "), (r"\infty", " 무한대 "), ("∞", " 무한대 "),
        (r"\leq", " 작거나 같다 "), ("≤", " 작거나 같다 "),
        (r"\geq", " 크거나 같다 "), ("≥", " 크거나 같다 "),
        (r"\neq", " 같지 않다 "), ("≠", " 같지 않다 "),
        (r"\times", " 곱하기 "), ("×", " 곱하기 "), (r"\cdot", " 곱하기 "), ("·", " 곱하기 "),
        (r"\div", " 나누기 "), ("÷", " 나누기 "), (r"\pm", " 플러스 마이너스 "), ("±", " 플러스 마이너스 "),
        ("+", " 더하기 "), ("-", " 마이너스 "), ("=", " 은 "),
    ] {
        out = out.replace(k, v);
    }

    out = match verbosity {
        MathVerbosity::Precision => out.replace('(', " 괄호 열고 ").replace(')', " 괄호 닫고 "),
        _ => out.replace('(', ", ").replace(')', ", "),
    };

    out = hangulize_math_tokens(&out);
    normalize_spaces(&out)
}

pub fn normalize_math_for_verification(text: &str) -> String {
    let mut s = hangulize_math_tokens(text);
    for (from, to) in [
        ("플러스", "더하기"), ("마이너스", "빼기"), ("이퀄", "는"),
        ("곱셈", "곱하기"), ("나눗셈", "나누기"), ("제곱근", "루트"),
        ("+", "더하기"), ("-", "빼기"), ("=", "는"),
        ("×", "곱하기"), ("÷", "나누기"), ("π", "파이"),
    ] {
        s = s.replace(from, to);
    }
    normalize_spaces(&s)
}

fn hangulize_math_tokens(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for raw_tok in s.split_whitespace() {
        let expanded = number_ko::expand_math_compound_token(raw_tok);
        for sub in expanded.split_whitespace() {
            let mapped = match sub.to_ascii_lowercase().as_str() {
                "a" => "에이", "b" => "비", "c" => "씨", "d" => "디", "e" => "이",
                "f" => "에프", "g" => "지", "h" => "에이치", "i" => "아이", "j" => "제이",
                "k" => "케이", "l" => "엘", "m" => "엠", "n" => "엔", "o" => "오",
                "p" => "피", "q" => "큐", "r" => "알", "s" => "에스", "t" => "티",
                "u" => "유", "v" => "브이", "w" => "더블유", "x" => "엑스", "y" => "와이", "z" => "제트",
                _ => sub,
            };
            out.push_str(mapped);
            out.push(' ');
        }
    }
    out
}

fn replace_fractions_recursive(input: &str) -> String {
    let mut s = input.to_string();
    while let Some(pos) = s.find(r"\frac{") {
        let rest = &s[pos + 6..];
        if let Some((num, after_num)) = extract_braced(rest) {
            if let Some(after_open) = after_num.strip_prefix('{') {
                if let Some((den, tail)) = extract_braced(after_open) {
                    s = format!("{} {} 분의, {} {}", &s[..pos], den.trim(), num.trim(), tail);
                    continue;
                }
            }
        }
        break;
    }
    s
}

fn extract_braced(s: &str) -> Option<(&str, &str)> {
    let mut depth = 1usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 { return Some((&s[..i], &s[i + 1..])); }
            }
            _ => {}
        }
    }
    None
}

fn estimate_complexity(latex: &str) -> usize {
    latex.matches('\\').count() + latex.matches('{').count()
}

fn normalize_spaces(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
```

---

## 7. `ab-parser`: 문서 파싱, 이미지 제외/수식 분리 및 Phase 1 LLM 프로토콜

### 7.1 인코딩 복구, Reflow, EPUB 이미지 분류, 동적 묶음 (`crates/ab-parser/src/lib.rs`)

```rust
use ab_core::models::{BookMode, EmotionTag, MathVerbosity, ScriptChunk, TripleText};
use ab_math::{fix_korean_postposition, latex_to_korean};
use once_cell::sync::Lazy;
use regex::Regex;
use sha2::{Digest, Sha256};

pub fn decode_text_auto(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.trim_start_matches('\u{FEFF}').to_string();
    }
    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(bytes, true);
    let encoding = detector.guess(None, true);
    let (cow, _, _) = encoding.decode(bytes);
    cow.into_owned()
}

pub fn reflow_korean_txt(raw: &str) -> Vec<String> {
    let mut paragraphs = Vec::new();
    let mut current = String::new();
    let sentence_enders = ['.', '!', '?', '…', '"', '”', '’', '」', '』', ')'];

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !current.is_empty() { paragraphs.push(std::mem::take(&mut current)); }
            continue;
        }
        let starts_quote = trimmed.starts_with('"') || trimmed.starts_with('“') || trimmed.starts_with('「');
        if starts_quote && !current.is_empty() {
            paragraphs.push(std::mem::take(&mut current));
        }
        if current.is_empty() {
            current.push_str(trimmed);
        } else if current.chars().last().map_or(false, |c| sentence_enders.contains(&c)) {
            paragraphs.push(std::mem::take(&mut current));
            current.push_str(trimmed);
        } else {
            current.push(' ');
            current.push_str(trimmed);
        }
    }
    if !current.is_empty() { paragraphs.push(current); }
    paragraphs
}

pub fn detect_book_mode(paragraphs: &[String]) -> BookMode {
    if paragraphs.is_empty() { return BookMode::SingleNarrator; }
    let quote_paras = paragraphs.iter().filter(|p| p.contains('"') || p.contains('“') || p.contains('「')).count();
    if (quote_paras as f32 / paragraphs.len() as f32) >= 0.12 {
        BookMode::MultiSpeakerDrama
    } else {
        BookMode::SingleNarrator
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageDisposition {
    ExcludeIllustration,
    UseAltLatex(String),
    RouteToMathOcr,
}

pub fn classify_epub_image(alt_text: Option<&str>, width_px: u32, height_px: u32, monochrome_ratio: f32) -> ImageDisposition {
    if let Some(alt) = alt_text {
        let t = alt.trim();
        if t.contains('\\') || t.contains('^') || t.contains('=') || t.contains('∑') {
            return ImageDisposition::UseAltLatex(t.to_string());
        }
    }
    let aspect = width_px as f32 / height_px.max(1) as f32;
    if height_px <= 110 && aspect >= 0.8 && monochrome_ratio >= 0.88 {
        ImageDisposition::RouteToMathOcr
    } else {
        ImageDisposition::ExcludeIllustration
    }
}

pub fn build_triple_text(raw: &str, verbosity: MathVerbosity) -> TripleText {
    static RE_HANJA_PAREN: Lazy<Regex> = Lazy::new(|| Regex::new(r"\([\p{Han}\s]+\)").unwrap());
    static RE_INLINE_MATH: Lazy<Regex> = Lazy::new(|| Regex::new(r"\$([^$]+)\$([가-힣]*)").unwrap());

    let no_hanja = RE_HANJA_PAREN.replace_all(raw, "").to_string();
    let spoken = RE_INLINE_MATH.replace_all(&no_hanja, |caps: &regex::Captures| {
        let math_kor = latex_to_korean(&caps[1], verbosity);
        let trail = &caps[2];
        if trail.is_empty() { math_kor } else { format!("{}{}", math_kor, fix_korean_postposition(&math_kor, trail)) }
    }).to_string();

    TripleText {
        display_text: raw.to_string(),
        tts_input_text: spoken.clone(),
        verify_ref_text: ab_math::normalize_math_for_verification(&spoken),
    }
}

pub fn group_for_prosody(raw_chunks: Vec<ScriptChunk>, max_chars: usize) -> Vec<ScriptChunk> {
    let mut grouped: Vec<ScriptChunk> = Vec::new();
    for chunk in raw_chunks {
        let can_merge = grouped.last().map_or(false, |prev| {
            prev.chapter_idx == chunk.chapter_idx
                && prev.speaker_id == chunk.speaker_id
                && prev.emotion == chunk.emotion
                && prev.is_monologue == chunk.is_monologue
                && !prev.continuation
                && (prev.text.tts_input_text.chars().count() + chunk.text.tts_input_text.chars().count()) <= max_chars
        });
        if can_merge {
            let prev = grouped.last_mut().unwrap();
            prev.text.display_text.push(' ');
            prev.text.display_text.push_str(&chunk.text.display_text);
            prev.text.tts_input_text.push(' ');
            prev.text.tts_input_text.push_str(&chunk.text.tts_input_text);
            prev.text.verify_ref_text.push(' ');
            prev.text.verify_ref_text.push_str(&chunk.text.verify_ref_text);
            prev.pause_after_ms = chunk.pause_after_ms;
            prev.content_hash = compute_chunk_hash(&prev.speaker_id, prev.emotion, &prev.text.tts_input_text);
        } else {
            grouped.push(chunk);
        }
    }
    grouped
}

pub fn compute_chunk_hash(speaker_id: &str, emotion: EmotionTag, tts_text: &str) -> String {
    let mut h = Sha256::new();
    h.update(format!("{}|{:?}|{}", speaker_id, emotion, tts_text));
    hex::encode(h.finalize())[..16].to_string()
}
```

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

* **후처리 규칙:**
  * `speaker_confidence < 0.75`인 발화는 DB에 `ChunkStatus::AmbiguousSpeaker`로 저장한다.
  * 책 전체 분석 완료 후 대사 총합이 5문장 미만인 인물은 `RoleType::ExtraPool`로 분류해 성별·연령대별 공용 단역 보이스 6~8개(`extra_male_young`, `extra_female_mid` 등)로 매핑한다.
  * 호흡 간격 기본값(`pause_after_ms`): 분할 대화(`continuation == true`) `120ms`, 동일 화자 연속 `300ms`, 화자 전환 `550ms`, 문단/장면 전환 `1100ms`.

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

```rust
#[derive(Debug, Clone, Copy)]
struct HangulParts { cho: usize, jung: usize, jong: usize }

fn decompose(c: char) -> Option<HangulParts> {
    let code = c as u32;
    if !(0xAC00..=0xD7A3).contains(&code) { return None; }
    let idx = (code - 0xAC00) as usize;
    Some(HangulParts { cho: idx / 588, jung: (idx % 588) / 28, jong: idx % 28 })
}

fn compose(p: HangulParts) -> char {
    char::from_u32(0xAC00 + (p.cho * 588 + p.jung * 28 + p.jong) as u32).unwrap_or(' ')
}

pub fn korean_g2p_approx(text: &str) -> String {
    let mut chars: Vec<char> = text.chars().filter(|c| c.is_alphanumeric()).collect();
    for i in 0..chars.len().saturating_sub(1) {
        let (Some(mut a), Some(mut b)) = (decompose(chars[i]), decompose(chars[i + 1])) else { continue; };
        if a.jong == 0 { continue; }

        // 1. 구개음화: ㄷ(7)/ㅌ(25) + 이(ㅇ11 + ㅣ20) → 지(12)/치(14)
        if b.cho == 11 && b.jung == 20 && (a.jong == 7 || a.jong == 25) {
            b.cho = if a.jong == 7 { 12 } else { 14 };
            a.jong = 0;
        }
        // 2. 유음화: ㄴ(4)+ㄹ(5) 또는 ㄹ(8)+ㄴ(2) → ㄹ+ㄹ
        else if a.jong == 4 && b.cho == 5 {
            a.jong = 8;
        } else if a.jong == 8 && b.cho == 2 {
            b.cho = 5;
        }
        // 3. 겹받침 대표음 단순화 (연음 대상 아닌 경우)
        else if b.cho != 11 {
            a.jong = match a.jong {
                3 => 1, 5 | 6 => 4, 9 => 1, 10 => 16, 11 => 8, 18 => 17, other => other,
            };
            // 4. 비음화
            if b.cho == 2 || b.cho == 6 {
                match a.jong {
                    1 | 24 => a.jong = 21,
                    7 | 19 | 20 | 22 | 23 | 25 => a.jong = 4,
                    17 | 26 => a.jong = 16,
                    _ => {}
                }
            }
            // 5. 경음화 (장애음 받침 + 평음 초성)
            let is_obstruent = matches!(a.jong, 1 | 7 | 17 | 19 | 20 | 22 | 23 | 24 | 25 | 26);
            if is_obstruent {
                b.cho = match b.cho {
                    0 => 1, 3 => 4, 7 => 8, 9 => 10, 12 => 13, other => other,
                };
            }
        }
        // 6. 단순 연음: 받침 + 초성 ㅇ(11) (종성 ㅇ21 제외)
        else if b.cho == 11 && a.jong != 21 {
            let mapped = match a.jong {
                1 => Some(0), 4 => Some(2), 7 => Some(3), 8 => Some(5),
                16 => Some(6), 17 => Some(7), 19 => Some(9), 20 => Some(10),
                22 => Some(12), 23 => Some(14), 24 => Some(15), 25 => Some(16), 26 => Some(17),
                _ => None,
            };
            if let Some(new_cho) = mapped {
                b.cho = new_cho;
                a.jong = 0;
            }
        }
        chars[i] = compose(a);
        chars[i + 1] = compose(b);
    }
    chars.into_iter().collect()
}

fn to_jamo_vec(s: &str) -> Vec<u32> {
    let mut out = Vec::with_capacity(s.len() * 3);
    for c in s.chars() {
        if let Some(p) = decompose(c) {
            out.push(0x1100 + p.cho as u32);
            out.push(0x1161 + p.jung as u32);
            if p.jong != 0 { out.push(0x11A7 + p.jong as u32); }
        } else {
            out.push(c.to_ascii_lowercase() as u32);
        }
    }
    out
}

fn levenshtein_u32(a: &[u32], b: &[u32]) -> usize {
    if a.is_empty() { return b.len(); }
    if b.is_empty() { return a.len(); }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + usize::from(ca != cb));
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

pub struct CerMetrics {
    pub full_jamo_cer: f32,
    pub tail_jamo_cer: f32,
}

pub fn compute_g2p_jamo_cer(reference: &str, hypothesis: &str) -> CerMetrics {
    let ref_norm = korean_g2p_approx(&ab_math::normalize_math_for_verification(reference));
    let hyp_norm = korean_g2p_approx(&ab_math::normalize_math_for_verification(hypothesis));

    let rj = to_jamo_vec(&ref_norm);
    let hj = to_jamo_vec(&hyp_norm);
    let full_jamo_cer = levenshtein_u32(&rj, &hj) as f32 / rj.len().max(1) as f32;

    let tr: String = ref_norm.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    let th: String = hyp_norm.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    let trj = to_jamo_vec(&tr);
    let thj = to_jamo_vec(&th);
    let tail_jamo_cer = levenshtein_u32(&trj, &thj) as f32 / trj.len().max(1) as f32;

    CerMetrics { full_jamo_cer, tail_jamo_cer }
}
```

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

```rust
use anyhow::Result;
use rubato::{FftFixedInOut, Resampler};

pub fn resample_mono(input: &[f32], src_sr: u32, dst_sr: u32) -> Result<Vec<f32>> {
    if src_sr == dst_sr || input.is_empty() {
        return Ok(input.to_vec());
    }
    let chunk_size = 1024usize;
    let mut resampler = FftFixedInOut::<f32>::new(src_sr as usize, dst_sr as usize, chunk_size, 1)?;
    let mut out = Vec::with_capacity((input.len() as f64 * dst_sr as f64 / src_sr as f64) as usize + 1024);
    let mut pos = 0usize;
    while pos < input.len() {
        let end = (pos + chunk_size).min(input.len());
        let mut frame = input[pos..end].to_vec();
        if frame.len() < chunk_size { frame.resize(chunk_size, 0.0); }
        let waves = resampler.process(&[frame], None)?;
        out.extend_from_slice(&waves[0]);
        pos += chunk_size;
    }
    let expected = ((input.len() as u64 * dst_sr as u64) / src_sr as u64) as usize;
    out.truncate(expected);
    Ok(out)
}
```

### 10.2 페이드, 컴포트 노이즈, 진정한 2-Pass `loudnorm` 및 M4B 리먹싱 (`crates/ab-audio/src/lib.rs`)

* **설계 패치 반영:** 1-Pass에서 FFmpeg `loudnorm=print_format=json` 출력을 파싱하여 2-Pass에 `linear=true` 선형 보정값을 주입함으로써 오디오북 음량 펌핑을 완전히 제거한다.

```rust
pub mod resample;

use ab_core::models::EmotionTag;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::f32::consts::PI;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::process::Command;

pub const INTERNAL_SR: u32 = 24_000;
pub const VERIFIER_SR: u32 = 16_000;

pub fn apply_cosine_fade(samples: &mut [f32], sample_rate: u32, fade_ms: u32) {
    let n = ((sample_rate as usize * fade_ms as usize) / 1000).min(samples.len() / 2);
    for i in 0..n {
        let gain = 0.5 * (1.0 - (PI * i as f32 / n as f32).cos());
        samples[i] *= gain;
        let tail = samples.len() - 1 - i;
        samples[tail] *= gain;
    }
}

pub fn apply_emotion_gain(samples: &mut [f32], emotion: EmotionTag) {
    let db = match emotion {
        EmotionTag::Soft => -3.0f32,
        EmotionTag::Intense => 2.0f32,
        _ => 0.0f32,
    };
    let linear = 10.0f32.powf(db / 20.0);
    for s in samples.iter_mut() {
        let v = *s * linear;
        *s = if v.abs() > 0.95 { v.tanh() * 0.98 } else { v };
    }
}

pub fn generate_comfort_noise(duration_ms: u32, sample_rate: u32, seed: u64) -> Vec<f32> {
    let len = (sample_rate as u64 * duration_ms as u64 / 1000) as usize;
    let amp = 10.0f32.powf(-68.0 / 20.0);
    let mut state = seed.max(1);
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let u = ((state >> 33) as f32 / (u32::MAX as f32)) * 2.0 - 1.0;
        out.push(u * amp);
    }
    out
}

#[derive(Deserialize)]
struct LoudnormStats {
    input_i: String,
    input_tp: String,
    input_lra: String,
    input_thresh: String,
    target_offset: String,
}

/// 챕터 WAV → 진정한 2-Pass 선형 loudnorm(-18 LUFS, -1.5 dBTP) M4A 인코딩
pub fn encode_chapter_m4a_2pass(wav_path: &Path, m4a_out: &Path) -> Result<()> {
    // Pass 1: 음량 통계 측정
    let p1 = Command::new("ffmpeg")
        .args([
            "-y", "-i", &wav_path.to_string_lossy(),
            "-af", "loudnorm=I=-18:TP=-1.5:LRA=11:print_format=json",
            "-f", "null", "-",
        ])
        .output()
        .context("FFmpeg loudnorm 1-Pass 실패")?;
    let stderr = String::from_utf8_lossy(&p1.stderr);
    let json_start = stderr.rfind('{').context("loudnorm JSON 시작 미발견")?;
    let json_end = stderr.rfind('}').context("loudnorm JSON 끝 미발견")?;
    let stats: LoudnormStats = serde_json::from_str(&stderr[json_start..=json_end])?;

    // Pass 2: 선형(linear=true) 마스터링 및 AAC 인코딩
    let filter = format!(
        "loudnorm=I=-18:TP=-1.5:LRA=11:measured_I={}:measured_TP={}:measured_LRA={}:measured_thresh={}:offset={}:linear=true",
        stats.input_i, stats.input_tp, stats.input_lra, stats.input_thresh, stats.target_offset
    );
    let status = Command::new("ffmpeg")
        .args([
            "-y", "-i", &wav_path.to_string_lossy(),
            "-af", &filter,
            "-c:a", "aac", "-b:a", "96k",
            &m4a_out.to_string_lossy(),
        ])
        .status()
        .context("FFmpeg loudnorm 2-Pass 실패")?;
    if !status.success() {
        anyhow::bail!("FFmpeg 2-Pass 인코딩 오류: {:?}", status.code());
    }
    Ok(())
}

/// 수정된 챕터만 재인코딩 후 전체 M4B를 -c copy로 수 초 만에 리먹싱
pub fn remux_m4b_with_chapters(
    chapters: &[(String, &Path, u64)],
    output_m4b: &Path,
    work_dir: &Path,
) -> Result<()> {
    let concat_list = work_dir.join("concat_list.txt");
    let meta_file = work_dir.join("ffmetadata.txt");
    let mut list_f = File::create(&concat_list)?;
    let mut meta_f = File::create(&meta_file)?;
    writeln!(meta_f, ";FFMETADATA1")?;

    let mut cursor_ms = 0u64;
    for (title, path, dur_ms) in chapters {
        let escaped = path.to_string_lossy().replace('\\', "/").replace('\'', "'\\''");
        writeln!(list_f, "file '{}'", escaped)?;
        writeln!(
            meta_f,
            "[CHAPTER]\nTIMEBASE=1/1000\nSTART={}\nEND={}\ntitle={}",
            cursor_ms,
            cursor_ms + dur_ms,
            title.replace('\n', " ")
        )?;
        cursor_ms += dur_ms;
    }

    let status = Command::new("ffmpeg")
        .args([
            "-y", "-f", "concat", "-safe", "0", "-i", &concat_list.to_string_lossy(),
            "-i", &meta_file.to_string_lossy(),
            "-map_metadata", "1", "-c", "copy",
            &output_m4b.to_string_lossy(),
        ])
        .status()
        .context("FFmpeg M4B 리먹싱 실패")?;
    if !status.success() {
        anyhow::bail!("FFmpeg M4B 리먹싱 오류");
    }
    Ok(())
}
```

---

## 11. `ab-bench`: 모델별 자체 비교 분석 및 블라인드 청취 리포트

* **설계 패치 반영:** TTS 모델이 24kHz 또는 44.1kHz로 출력한 오디오를 `ab_audio::resample::resample_mono(..., VERIFIER_SR)`로 **16kHz 변환한 뒤** `CascadeVerifier::verify_chunk_16k`에 전달한다.

```rust
// crates/ab-bench/src/lib.rs
use ab_audio::{resample::resample_mono, VERIFIER_SR};
use ab_core::models::EmotionTag;
use ab_tts::{SynthRequest, TtsEngine};
use ab_verifier::{CascadeVerifier, VerificationVerdict};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TtsBenchResult {
    pub model_id: String,
    pub raw_rtf: f64,
    pub avg_retries: f64,
    pub effective_rtf: f64,
    pub avg_cer: f32,
    pub first_pass_rate: f32,
    pub estimated_10h_book_hours: f64,
    pub sample_wav_paths: Vec<String>,
}

pub const GOLDEN_TTS_SAMPLES: &[(&str, EmotionTag)] = &[
    ("그날 저녁, 낡은 항구 위로 짙은 안개가 천천히 내려앉았다. 멀리 등대 불빛만이 파도 사이로 깜빡였다.", EmotionTag::Neutral),
    ("지금 당장 멈춰! 거기서 한 발짝만 더 내디디면 정말 끝장이야!", EmotionTag::Intense),
    ("괜찮아, 아무도 듣지 못하게 아주 작은 목소리로 말할게.", EmotionTag::Soft),
    ("방정식 엑스 제곱 더하기 와이 제곱은 알 제곱으로 나타낸다.", EmotionTag::Neutral),
    ("응? 진짜?", EmotionTag::Neutral),
];

pub async fn benchmark_tts_model(
    engine: &dyn TtsEngine,
    judge: &CascadeVerifier,
    anchor_embeddings: &HashMap<String, Vec<f32>>,
    out_dir: &Path,
) -> Result<TtsBenchResult> {
    std::fs::create_dir_all(out_dir)?;

    // 1회 워밍업 (측정 제외)
    let _ = engine.synthesize(&SynthRequest {
        text: "워밍업 테스트 문장입니다.".into(),
        lang: "ko".into(),
        anchor_wav_path: None,
        anchor_transcript: None,
        preset_voice: None,
        emotion: EmotionTag::Neutral,
        seed: 42,
        temperature: 0.7,
    }).await?;

    let mut rtf_samples = Vec::new();
    let mut total_retries = 0u32;
    let mut first_pass_hits = 0u32;
    let mut cer_sum = 0.0f32;
    let mut saved_paths = Vec::new();

    for (idx, (text, emo)) in GOLDEN_TTS_SAMPLES.iter().enumerate() {
        let mut run_rtfs = Vec::with_capacity(3);
        let mut last_audio = None;

        for r in 0..3 {
            let t0 = Instant::now();
            let audio = engine.synthesize(&SynthRequest {
                text: (*text).to_string(),
                lang: "ko".into(),
                anchor_wav_path: None,
                anchor_transcript: None,
                preset_voice: None,
                emotion: *emo,
                seed: 100 + r as u64,
                temperature: 0.7,
            }).await?;
            let wall = t0.elapsed().as_secs_f64();
            let audio_sec = (audio.samples.len() as f64 / audio.sample_rate as f64).max(0.05);
            run_rtfs.push(wall / audio_sec);
            last_audio = Some(audio);
        }
        run_rtfs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        rtf_samples.push(run_rtfs[1]); // 3회 중앙값(Median)

        let audio = last_audio.unwrap();
        let wav_out = out_dir.join(format!("{}_sample_{}.wav", engine.model_id(), idx));
        write_wav_f32(&wav_out, &audio.samples, audio.sample_rate)?;
        saved_paths.push(wav_out.to_string_lossy().to_string());

        // [필수 계약] 16kHz 리샘플링 후 고정 심판(Transcribe 2 2B) 채점
        let pcm_16k = resample_mono(&audio.samples, audio.sample_rate, VERIFIER_SR)?;
        match judge.verify_chunk_16k(&pcm_16k, text, "ko", "bench_speaker", *emo, anchor_embeddings).await? {
            VerificationVerdict::Pass { cer, .. } => { first_pass_hits += 1; cer_sum += cer; }
            VerificationVerdict::Warning { cer, .. } => { cer_sum += cer; total_retries += 1; }
            VerificationVerdict::Fail { cer, .. } => { cer_sum += cer.unwrap_or(0.35); total_retries += 2; }
        }
    }

    let raw_rtf = rtf_samples.iter().sum::<f64>() / rtf_samples.len() as f64;
    let avg_retries = total_retries as f64 / GOLDEN_TTS_SAMPLES.len() as f64;
    let effective_rtf = raw_rtf * (1.0 + avg_retries);

    Ok(TtsBenchResult {
        model_id: engine.model_id().to_string(),
        raw_rtf,
        avg_retries,
        effective_rtf,
        avg_cer: cer_sum / GOLDEN_TTS_SAMPLES.len() as f32,
        first_pass_rate: first_pass_hits as f32 / GOLDEN_TTS_SAMPLES.len() as f32,
        estimated_10h_book_hours: 10.0 * effective_rtf,
        sample_wav_paths: saved_paths,
    })
}

fn write_wav_f32(path: &Path, samples: &[f32], sample_rate: u32) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec)?;
    for &s in samples { w.write_sample(s)?; }
    w.finalize()?;
    Ok(())
}

pub fn render_blind_html_report(results: &[TtsBenchResult], out_html: &Path) -> Result<()> {
    let mut cards = String::new();
    for (idx, r) in results.iter().enumerate() {
        let alias = (b'A' + idx as u8) as char;
        let audio_src = r.sample_wav_paths.first().cloned().unwrap_or_default();
        cards.push_str(&format!(
            "<div class='card'><h3>후보 {alias}</h3>\
             <audio controls src='{audio_src}'></audio>\
             <p class='meta hidden'>모델: {} | Effective RTF: {:.2} | CER: {:.1}% | 10시간 도서 예상: {:.1}시간</p>\
             <button onclick=\"vote('{alias}')\">이 목소리 선호</button></div>",
            r.model_id, r.effective_rtf, r.avg_cer * 100.0, r.estimated_10h_book_hours
        ));
    }
    let html = format!(
        "<!DOCTYPE html><html lang='ko'><head><meta charset='utf-8'><title>VoxForge 블라인드 비교</title>\
         <style>body{{font-family:sans-serif;background:#111;color:#eee;padding:24px}}\
         .card{{border:1px solid #333;padding:16px;margin:12px 0;border-radius:8px}}\
         .hidden{{display:none}}</style></head><body>\
         <h1>블라인드 음색 비교 리포트</h1>{cards}\
         <button onclick=\"document.querySelectorAll('.hidden').forEach(e=>e.classList.remove('hidden'))\">모델명 및 실측 지표 공개</button>\
         <script>function vote(a){{alert('후보 '+a+' 투표가 기록되었습니다. 공개 버튼을 눌러 결과를 확인하세요.');}}</script>\
         </body></html>"
    );
    std::fs::write(out_html, html)?;
    Ok(())
}
```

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

| 마일스톤 | 구현 범위 | 필수 자동 테스트 및 합격 기준 |
| :--- | :--- | :--- |
| **M1. 코어·프로파일러** | `ab-core`(DbHandle WAL, OS Job Object), `ab-profiler`, `models.toml` | ① 부모 프로세스 강제 종료 시 사이드카 잔존 0건.<br>② 모의 가용 RAM 16GB/20GB 입력 시 `TierA`/`TierB`/`TierC` 정확 분기.<br>③ `DbHandle` 멀티 태스크 동시 업데이트 데이터 손실 0건. |
| **M2. 파서·수식·G2P** | `ab-parser`(인코딩/Reflow/EPUB 필터), `ab-math`, `ab-verifier::g2p_cer` | ① `$x^2$은` $\rightarrow$ `"엑스 제곱은"`, `$\pi$가` $\rightarrow$ `"파이가"` 조사 교정 통과.<br>② `$\frac{2x+1}{3.14}$` $\rightarrow$ `"삼 점 일 사 분의, 이 엑스 더하기 일"` 통과.<br>③ `compute_g2p_jamo_cer("독립과 학교", "동닙과 학꾜")`의 `full_jamo_cer == 0.0` 통과.<br>④ `classify_epub_image`가 800x600 사진은 `ExcludeIllustration`, 180x48 흑백 수식은 `RouteToMathOcr`로 분류. |
| **M3. 단일 낭독 MVP** | `Supertonic`/`Qwen3-TTS 0.6B`, `Transcribe 2 Nano` ONNX, `ab-audio` | ① 24kHz/44.1kHz $\rightarrow$ 16kHz 리샘플링 길이 오차 1% 미만.<br>② `encode_chapter_m4a_2pass` 실행 후 FFmpeg `ebur128` 측정치가 $-18 \pm 1\text{ LUFS}$ 범위.<br>③ 단편 에세이 1권 합성 $\rightarrow$ 중단 $\rightarrow$ 이어하기 $\rightarrow$ `-c copy` M4B 생성 성공. |
| **M4. 다화자·2축 QA** | `Qwen4/Qwen3.5` 대본 분석, 보이스 앵커, `Transcribe 2 (2B)`, `WeSpeaker` | ① 5인 대화체 소설에서 `김철수`/`철수`/`김 대리` 단일 `canonical_id` 병합.<br>② 의도적으로 타 화자 WAV를 주입했을 때 `CascadeVerifier`가 `VoiceDrift` `Fail` 반환.<br>③ 의도적으로 말꼬리 0.5초를 잘랐을 때 DSP 또는 `tail_jamo_cer`가 `Fail` 반환 및 에스컬레이션 2분할 재시도 동작. |
| **M5. 벤치마크·GUI** | `ab-bench`, `ab-app` CLI 완결, (선택) Tauri v2 검수 UI | ① 2종 이상 TTS 모델 비교 후 `Effective RTF` 계산 및 `benchmark_history` DB 기록 확인.<br>② `blind_report.html` 생성 및 오디오 재생 경로 유효성 검증. |
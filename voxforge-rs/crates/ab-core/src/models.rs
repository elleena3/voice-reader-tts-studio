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

impl RoleType {
    pub fn parse(s: &str) -> Self {
        match s {
            "Narrator" => RoleType::Narrator,
            "Main" => RoleType::Main,
            "ExtraPool" => RoleType::ExtraPool,
            _ => RoleType::Supporting,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            RoleType::Narrator => "Narrator",
            RoleType::Main => "Main",
            RoleType::Supporting => "Supporting",
            RoleType::ExtraPool => "ExtraPool",
        }
    }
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

impl ChunkStatus {
    pub const ALL: [ChunkStatus; 7] = [ChunkStatus::Pending, ChunkStatus::AmbiguousSpeaker, ChunkStatus::Synthesized, ChunkStatus::Passed, ChunkStatus::Warning, ChunkStatus::RetryScheduled, ChunkStatus::NeedsManualFix];
    /// DB 저장용 평문 표기(v1.1: JSON 따옴표 포함 문자열 저장 폐기).
    pub fn as_str(&self) -> &'static str {
        match self {
            ChunkStatus::Pending => "Pending",
            ChunkStatus::AmbiguousSpeaker => "AmbiguousSpeaker",
            ChunkStatus::Synthesized => "Synthesized",
            ChunkStatus::Passed => "Passed",
            ChunkStatus::Warning => "Warning",
            ChunkStatus::RetryScheduled => "RetryScheduled",
            ChunkStatus::NeedsManualFix => "NeedsManualFix",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "Pending" => ChunkStatus::Pending,
            "AmbiguousSpeaker" => ChunkStatus::AmbiguousSpeaker,
            "Synthesized" => ChunkStatus::Synthesized,
            "Passed" => ChunkStatus::Passed,
            "Warning" => ChunkStatus::Warning,
            "RetryScheduled" => ChunkStatus::RetryScheduled,
            "NeedsManualFix" => ChunkStatus::NeedsManualFix,
            _ => return None,
        })
    }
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

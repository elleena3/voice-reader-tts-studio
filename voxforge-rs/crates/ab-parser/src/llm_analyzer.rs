//! Phase 1 LLM 출력 JSON 계약의 파싱·후처리(모델 비의존). 실제 llama-server 호출 어댑터는 사이드카 필요.
use crate::{build_triple_text, compute_chunk_hash};
use ab_core::db::{extra_pool_id, AMBIGUOUS_ID, EXTRA_POOL_SIZE};
use ab_core::models::{ChunkStatus, EmotionTag, MathVerbosity, ScriptChunk};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::HashMap;

pub const AMBIGUOUS_THRESHOLD: f32 = 0.75;
pub const EXTRA_MAX_LINES: usize = 5;

#[derive(Debug, Clone, Deserialize)]
pub struct CharacterUpdate {
    pub action: String, // new_character | add_alias
    pub canonical_id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub new_aliases: Vec<String>,
    #[serde(default)]
    pub gender: String,
    #[serde(default)]
    pub age_band: String,
    #[serde(default)]
    pub voice_prompt: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Utterance {
    pub speaker_id: String,
    pub speaker_confidence: f32,
    pub lang: String,
    pub emotion: String,
    #[serde(default)]
    pub is_monologue: bool,
    #[serde(default)]
    pub continuation: bool,
    pub display_text: String,
    #[serde(default)]
    pub context_normalized_text: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LlmResponse {
    #[serde(default)]
    pub character_updates: Vec<CharacterUpdate>,
    pub utterances: Vec<Utterance>,
}

/// 모델이 ```json 펜스나 앞뒤 설명을 붙여도 첫 `{`~마지막 `}`를 잘라 파싱한다.
pub fn parse_llm_json(raw: &str) -> Result<LlmResponse> {
    let start = raw.find('{').context("JSON 시작 '{' 없음")?;
    let end = raw.rfind('}').context("JSON 끝 '}' 없음")?;
    serde_json::from_str(&raw[start..=end]).context("Phase 1 JSON 계약 위반")
}

pub fn parse_emotion(s: &str) -> EmotionTag {
    // "Neutral | Soft | ..." 처럼 템플릿을 그대로 베낀 경우도 Neutral로 안전 폴백.
    match s.trim() {
        "Soft" => EmotionTag::Soft,
        "Intense" => EmotionTag::Intense,
        "Joyful" => EmotionTag::Joyful,
        "Tense" => EmotionTag::Tense,
        _ => EmotionTag::Neutral,
    }
}

/// 발화 → `ScriptChunk`. 신뢰도 < 0.75는 `AmbiguousSpeaker`로 격리하고 화자를 예약 슬롯으로 돌린다.
pub fn utterances_to_chunks(chapter_idx: u32, first_seq: u32, resp: &LlmResponse, v: MathVerbosity) -> Vec<ScriptChunk> {
    let mut out: Vec<ScriptChunk> = resp
        .utterances
        .iter()
        .enumerate()
        .map(|(i, u)| {
            let ambiguous = u.speaker_confidence < AMBIGUOUS_THRESHOLD;
            let speaker = if ambiguous { AMBIGUOUS_ID.to_string() } else { u.speaker_id.clone() };
            let emotion = parse_emotion(&u.emotion);
            // 숫자 구어화는 LLM이 준 context_normalized_text를 우선(문맥 의존: 열 시/십 분), 수식은 ab-math가 처리.
            let source = u.context_normalized_text.as_deref().unwrap_or(&u.display_text);
            let mut text = build_triple_text(source, v);
            text.display_text = u.display_text.clone();
            let seq = first_seq + i as u32;
            ScriptChunk {
                chunk_id: format!("ch{:03}_{:05}", chapter_idx, seq),
                chapter_idx,
                seq_idx: seq,
                lang: u.lang.clone(),
                speaker_confidence: u.speaker_confidence,
                emotion,
                is_monologue: u.is_monologue,
                continuation: u.continuation,
                pause_after_ms: 300,
                content_hash: compute_chunk_hash(&speaker, emotion, &text.tts_input_text),
                status: if ambiguous { ChunkStatus::AmbiguousSpeaker } else { ChunkStatus::Pending },
                speaker_id: speaker,
                text,
                retry_count: 0,
                last_cer: None,
                last_speaker_sim: None,
                wav_path: None,
                word_timestamps_json: None,
            }
        })
        .collect();
    assign_pauses(&mut out);
    out
}

/// 호흡 간격: 다음 청크가 분할 대화 120ms / 동일 화자 300ms / 화자 전환 550ms / 챕터(문단·장면) 끝 1100ms.
pub fn assign_pauses(chunks: &mut [ScriptChunk]) {
    for i in 0..chunks.len() {
        chunks[i].pause_after_ms = match chunks.get(i + 1) {
            None => 1100,
            Some(n) if n.continuation => 120,
            Some(n) if n.speaker_id == chunks[i].speaker_id => 300,
            Some(_) => 550,
        };
    }
}

/// 책 전체 분석 후: 대사 5문장 미만 인물 → 공용 단역 풀(extra_01..08)로 결정론적 매핑.
/// 풀 배정: 남(01~04)/여(05~08) × 연령대(젊음/중간/장년/기타). 반환: canonical_id → extra_xx.
pub fn assign_extra_pool(line_counts: &HashMap<String, usize>, profiles: &HashMap<String, (String, String)>) -> HashMap<String, String> {
    let mut ids: Vec<&String> = line_counts.iter().filter(|(_, &n)| n < EXTRA_MAX_LINES).map(|(k, _)| k).collect();
    ids.sort();
    ids.into_iter()
        .map(|id| {
            let (gender, age) = profiles.get(id).cloned().unwrap_or_default();
            let female = gender.to_lowercase().starts_with('f') || gender.contains('여');
            let age_slot = match age.as_str() {
                a if a.starts_with('1') || a.starts_with('2') => 0,
                a if a.starts_with('3') || a.starts_with('4') => 1,
                a if a.starts_with('5') || a.starts_with('6') || a.starts_with('7') => 2,
                _ => 3,
            };
            let n = (if female { 4 } else { 0 } + age_slot + 1).clamp(1, EXTRA_POOL_SIZE);
            (id.clone(), extra_pool_id(n))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"```json
    {"character_updates":[{"action":"new_character","canonical_id":"char_chulsoo","display_name":"김철수","new_aliases":["김 대리"],"gender":"male","age_band":"30s","voice_prompt":"차분한 30대 남성"}],
     "utterances":[
      {"speaker_id":"char_chulsoo","speaker_confidence":0.94,"lang":"ko","emotion":"Neutral | Soft","display_text":"10시 10분까지 3명 모두 모여야 해. $x^2$은 양수야.","context_normalized_text":"열 시 십 분까지 세 명 모두 모여야 해. $x^2$은 양수야."},
      {"speaker_id":"char_x","speaker_confidence":0.5,"lang":"ko","emotion":"Soft","display_text":"누구지?","continuation":false},
      {"speaker_id":"char_x","speaker_confidence":0.9,"lang":"ko","emotion":"Intense","display_text":"멈춰!","continuation":true}
     ]}
    ```"#;

    #[test]
    fn parses_fenced_json_and_builds_chunks() {
        let r = parse_llm_json(SAMPLE).unwrap();
        assert_eq!(r.character_updates[0].new_aliases, vec!["김 대리"]);
        let c = utterances_to_chunks(2, 10, &r, MathVerbosity::Natural);
        assert_eq!(c.len(), 3);
        assert_eq!(c[0].chunk_id, "ch002_00010");
        assert_eq!(c[0].emotion, EmotionTag::Neutral); // 템플릿 복붙 → 안전 폴백
        assert!(c[0].text.tts_input_text.starts_with("열 시 십 분까지"));
        assert!(c[0].text.tts_input_text.contains("엑스 제곱은 양수야"));
        assert!(c[0].text.display_text.contains("10시 10분"));
        assert_eq!(c[1].status, ChunkStatus::AmbiguousSpeaker);
        assert_eq!(c[1].speaker_id, AMBIGUOUS_ID);
    }

    #[test]
    fn pause_rules() {
        let r = parse_llm_json(SAMPLE).unwrap();
        let c = utterances_to_chunks(0, 0, &r, MathVerbosity::Natural);
        assert_eq!(c[0].pause_after_ms, 550); // 다음은 화자 전환
        assert_eq!(c[1].pause_after_ms, 120); // 다음이 continuation
        assert_eq!(c[2].pause_after_ms, 1100); // 끝
    }

    #[test]
    fn bad_json_is_an_error_not_a_panic() {
        assert!(parse_llm_json("no json here").is_err());
        assert!(parse_llm_json("{\"utterances\": 3}").is_err());
    }

    #[test]
    fn extra_pool_is_deterministic_and_threshold_based() {
        let counts: HashMap<String, usize> = [("a".into(), 2), ("b".into(), 5), ("c".into(), 1)].into();
        let prof: HashMap<String, (String, String)> =
            [("a".into(), ("male".into(), "20s".into())), ("c".into(), ("female".into(), "60s".into()))].into();
        let m = assign_extra_pool(&counts, &prof);
        assert_eq!(m.get("a").unwrap(), "extra_01");
        assert_eq!(m.get("c").unwrap(), "extra_07");
        assert!(!m.contains_key("b")); // 5문장 이상은 개별 보이스
    }
}

//! Phase 1 LLM 출력 JSON 계약의 파싱·후처리(모델 비의존). 실제 llama-server 호출 어댑터는 사이드카 필요.
use crate::{build_triple_text, compute_chunk_hash};
use ab_core::db::{extra_pool_id, DbHandle, AMBIGUOUS_ID, EXTRA_POOL_SIZE, NARRATOR_ID};
use ab_core::models::{CharacterProfile, ChunkStatus, EmotionTag, MathVerbosity, RoleType, ScriptChunk};
use sha2::Digest;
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
///
/// `resolve`는 발화의 `speaker_id`(정식 ID 또는 별칭)를 `canonical_id`로 바꾼다. `None`(미등록·환각 ID)은 신뢰도와 무관하게
/// `AmbiguousSpeaker`로 격리한다 — 그렇지 않으면 FK 위반으로 빌드가 중간에 중단된다.
pub fn utterances_to_chunks(
    chapter_idx: u32,
    first_seq: u32,
    resp: &LlmResponse,
    v: MathVerbosity,
    resolve: &dyn Fn(&str) -> Option<String>,
) -> Vec<ScriptChunk> {
    let mut out: Vec<ScriptChunk> = resp
        .utterances
        .iter()
        .enumerate()
        .map(|(i, u)| {
            let resolved = resolve(&u.speaker_id);
            let ambiguous = u.speaker_confidence < AMBIGUOUS_THRESHOLD || resolved.is_none();
            let speaker = if ambiguous { AMBIGUOUS_ID.to_string() } else { resolved.unwrap_or_default() };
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

// ------------------------------------------------------------------ 캐릭터 레지스트리 ----

/// 한글 3음절 이름이면 이름(성 제외) 2음절을 자동 별칭으로 추가(김철수 → 철수).
pub fn derived_aliases(display_name: &str) -> Vec<String> {
    let chars: Vec<char> = display_name.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.len() == 3 && chars.iter().all(|c| ('\u{AC00}'..='\u{D7A3}').contains(c)) {
        vec![chars[1..].iter().collect()]
    } else {
        vec![]
    }
}

fn norm(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn seed_for(id: &str) -> u64 {
    let h = sha2::Sha256::digest(id.as_bytes());
    u64::from_le_bytes(h[..8].try_into().unwrap())
}

/// Phase 1 결과의 `character_updates`를 SQLite 레지스트리에 반영한다(청크 삽입보다 **먼저** 호출해야 FK가 통과한다).
/// * `new_character`: 신규 등록(+자동 별칭). 이미 있으면 별칭만 병합.
/// * `add_alias`: 기존 인물에 별칭 병합. 대상이 없으면 신규 등록으로 취급.
///
/// 같은 별칭이 서로 다른 인물에 중복 등록되면 먼저 등록된 인물을 유지한다(첫 승리).
pub async fn apply_character_updates(db: &DbHandle, updates: &[CharacterUpdate]) -> Result<()> {
    for u in updates {
        if u.canonical_id.trim().is_empty() || u.canonical_id == AMBIGUOUS_ID || u.canonical_id == NARRATOR_ID {
            continue; // 예약 ID는 LLM이 덮어쓸 수 없다
        }
        let existing = db.list_characters().await?;
        let mut taken: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        for c in &existing {
            taken.insert(norm(&c.display_name), c.canonical_id.clone());
            for a in &c.aliases {
                taken.insert(norm(a), c.canonical_id.clone());
            }
        }
        let mut incoming: Vec<String> = u.new_aliases.clone();
        if u.action == "new_character" || existing.iter().all(|c| c.canonical_id != u.canonical_id) {
            incoming.extend(derived_aliases(&u.display_name));
        }
        let mut profile = match existing.into_iter().find(|c| c.canonical_id == u.canonical_id) {
            Some(c) => c,
            None => CharacterProfile {
                canonical_id: u.canonical_id.clone(),
                display_name: if u.display_name.is_empty() { u.canonical_id.clone() } else { u.display_name.clone() },
                aliases: vec![],
                role_type: RoleType::Supporting,
                gender: u.gender.clone(),
                age_band: u.age_band.clone(),
                voice_prompt: u.voice_prompt.clone(),
                anchor_wav_path: String::new(),
                anchor_transcript: String::new(),
                anchor_embedding: None,
                intense_anchor_path: None,
                soft_anchor_path: None,
                preset_fallback: None,
                fixed_seed: seed_for(&u.canonical_id),
            },
        };
        for a in incoming {
            let key = norm(&a);
            if key.is_empty() || key == norm(&profile.display_name) {
                continue;
            }
            if taken.get(&key).is_some_and(|owner| owner != &profile.canonical_id) {
                continue; // 다른 인물이 이미 점유한 별칭
            }
            if !profile.aliases.iter().any(|x| norm(x) == key) {
                profile.aliases.push(a);
            }
        }
        db.upsert_character(profile).await?;
    }
    Ok(())
}

/// `speaker_id`(정식 ID/표시명/별칭, 공백 무시) → `canonical_id`. 모르면 `None`.
pub fn resolve_speaker(registry: &[CharacterProfile], speaker: &str) -> Option<String> {
    if speaker == NARRATOR_ID {
        return Some(NARRATOR_ID.to_string());
    }
    let key = norm(speaker);
    registry
        .iter()
        .find(|c| c.canonical_id == speaker)
        .or_else(|| registry.iter().find(|c| norm(&c.display_name) == key || c.aliases.iter().any(|a| norm(a) == key)))
        .filter(|c| c.canonical_id != AMBIGUOUS_ID)
        .map(|c| c.canonical_id.clone())
}

/// 다음 요청의 시스템 프롬프트에 주입할 누적 레지스트리(예약 화자 제외).
pub fn registry_prompt_json(registry: &[CharacterProfile]) -> String {
    let v: Vec<_> = registry
        .iter()
        .filter(|c| c.role_type != RoleType::ExtraPool && c.canonical_id != AMBIGUOUS_ID && c.canonical_id != NARRATOR_ID)
        .map(|c| serde_json::json!({
            "canonical_id": c.canonical_id, "display_name": c.display_name, "aliases": c.aliases,
            "gender": c.gender, "age_band": c.age_band
        }))
        .collect();
    serde_json::to_string(&v).unwrap_or_else(|_| "[]".into())
}

/// 응답 한 건을 DB에 반영: 캐릭터 갱신 → 화자 해석 → 청크 생성/저장. 반환: 생성된 청크.
pub async fn ingest_llm_response(db: &DbHandle, chapter_idx: u32, first_seq: u32, resp: &LlmResponse, v: MathVerbosity) -> Result<Vec<ScriptChunk>> {
    apply_character_updates(db, &resp.character_updates).await?;
    let registry = db.list_characters().await?;
    let chunks = utterances_to_chunks(chapter_idx, first_seq, resp, v, &|s| resolve_speaker(&registry, s));
    for c in &chunks {
        db.upsert_chunk(c.clone()).await?;
    }
    Ok(chunks)
}

pub const WINDOW_TRIGGER_CHARS: usize = 4_000;
pub const WINDOW_MAX_CHARS: usize = 3_500;

/// 4,000자를 넘는 챕터를 문단 경계로 2,500~3,500자 윈도우로 분할(마지막 윈도우는 더 짧을 수 있음).
/// 챕터가 4,000자 이하이면 통째로 한 윈도우. 반환: 윈도우별 문단 목록.
pub fn split_into_windows(paragraphs: &[String]) -> Vec<Vec<String>> {
    split_into_windows_with(paragraphs, WINDOW_TRIGGER_CHARS, WINDOW_MAX_CHARS)
}

/// v1.1: 윈도우 상한은 `n_ctx`에서 역산해야 한다. 한국어는 ≈1토큰/자이고 JSON 출력이 입력의 ≈1.5배라
/// 명세의 3,500자 윈도우는 n_ctx 4,096~8,192에 들어가지 않는다. `window_chars_for_ctx` 참조.
pub fn window_chars_for_ctx(n_ctx: u32) -> usize {
    ((n_ctx as usize).saturating_sub(800) / 3).clamp(300, WINDOW_MAX_CHARS)
}

pub fn split_into_windows_with(paragraphs: &[String], trigger: usize, max: usize) -> Vec<Vec<String>> {
    let total: usize = paragraphs.iter().map(|p| p.chars().count()).sum();
    if total <= trigger {
        return vec![paragraphs.to_vec()];
    }
    let mut out: Vec<Vec<String>> = Vec::new();
    let (mut cur, mut len) = (Vec::new(), 0usize);
    for p in paragraphs {
        let n = p.chars().count();
        if !cur.is_empty() && len + n > max {
            out.push(std::mem::take(&mut cur));
            len = 0;
        }
        cur.push(p.clone());
        len += n;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// 직전 윈도우의 마지막 `n`개 (화자, 발화) 이력을 프롬프트용 문자열로.
pub fn speaker_history_hint(prev: &[ScriptChunk], n: usize) -> String {
    prev.iter().rev().take(n).rev().map(|c| format!("{}: {}", c.speaker_id, c.text.display_text)).collect::<Vec<_>>().join("\n")
}

// ------------------------------------------------------------ 세그먼트 라벨링 방식 ----
// 실측(Qwen3.5 4B/9B): 모델에게 원문을 "다시 써서 나누게" 하면 짧은 지문("영희가 소리쳤다.")을 통째로 누락한다.
// 원문 분할은 코드가 결정론적으로 하고, LLM은 번호 붙은 조각에 화자/감정 라벨만 붙이게 한다 → 원문 커버리지가 구조적으로 100%.

#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub text: String,
    pub is_quote: bool,
}

/// 따옴표(" “ ”) 안/밖으로 분리하고, 따옴표 밖은 문장 단위로 쪼갠다. 원문 글자는 하나도 버리지 않는다(공백 정리 제외).
pub fn segment_text(src: &str) -> Vec<Segment> {
    let mut out = Vec::new();
    let (mut cur, mut in_q) = (String::new(), false);
    let flush_narr = |cur: &mut String, out: &mut Vec<Segment>| {
        let mut sent = String::new();
        for ch in cur.chars() {
            sent.push(ch);
            if matches!(ch, '.' | '!' | '?' | '…') && sent.chars().count() >= 6 {
                out.push(Segment { text: std::mem::take(&mut sent).trim().to_string(), is_quote: false });
            }
        }
        if sent.chars().any(|c| c.is_alphanumeric()) {
            out.push(Segment { text: sent.trim().to_string(), is_quote: false });
        }
        cur.clear();
    };
    for ch in src.chars() {
        match ch {
            '"' | '“' | '”' => {
                if !in_q {
                    flush_narr(&mut cur, &mut out);
                    cur.push(ch);
                    in_q = true;
                } else {
                    cur.push(ch);
                    if cur.chars().any(|c| c.is_alphanumeric()) {
                        out.push(Segment { text: cur.trim().to_string(), is_quote: true });
                    }
                    cur.clear();
                    in_q = false;
                }
            }
            _ => cur.push(ch),
        }
    }
    if in_q {
        out.push(Segment { text: cur.trim().to_string(), is_quote: true });
    } else {
        flush_narr(&mut cur, &mut out);
    }
    out.retain(|s| s.text.chars().any(|c| c.is_alphanumeric()));
    out
}

#[derive(Debug, Clone, Deserialize)]
pub struct SegmentLabel {
    pub i: usize,
    pub speaker_id: String,
    #[serde(default)]
    pub confidence: Option<f32>,
    #[serde(default)]
    pub emotion: Option<String>,
    #[serde(default)]
    pub monologue: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LabelResponse {
    #[serde(default)]
    pub character_updates: Vec<CharacterUpdate>,
    #[serde(default)]
    pub labels: Vec<SegmentLabel>,
}

pub fn parse_label_json(raw: &str) -> Result<LabelResponse> {
    let start = raw.find('{').context("JSON 시작 '{' 없음")?;
    let end = raw.rfind('}').context("JSON 끝 '}' 없음")?;
    serde_json::from_str(&raw[start..=end]).context("라벨 JSON 파싱 실패")
}

pub fn build_label_prompt(registry_json: &str) -> String {
    format!(
        "당신은 소설 대사 화자 분석기다. 사용자가 번호가 붙은 조각 목록을 준다. 각 조각에 화자와 감정만 붙여 JSON 객체 하나로 출력한다. 원문은 절대 다시 쓰지 않는다.\n\
스키마: {{\"character_updates\":[{{\"action\":\"new_character|add_alias\",\"canonical_id\":\"char_xxx\",\"display_name\":\"\",\"new_aliases\":[],\"gender\":\"male|female\",\"age_band\":\"30s\",\"voice_prompt\":\"\"}}],\
\"labels\":[{{\"i\":0,\"speaker_id\":\"narrator 또는 canonical_id\",\"confidence\":0.0,\"emotion\":\"Neutral|Soft|Intense|Joyful|Tense\",\"monologue\":false}}]}}\n\
규칙: 모든 조각 번호에 대해 label을 하나씩 낸다. 따옴표가 없는 조각(지문)은 speaker_id를 narrator로 한다. 따옴표 조각(대사)은 말한 인물의 canonical_id로 하고, 새 인물이면 character_updates에 new_character로 등록한다(성별 추정 포함). \
인물의 호칭·별칭은 새 인물을 만들지 말고 add_alias를 쓴다. 누가 말했는지 확실하지 않으면 confidence를 0.5 이하로 낮춘다.\n기존 인물 레지스트리: {registry_json}"
    )
}

/// 세그먼트 + 라벨 → `LlmResponse`. 라벨이 없는 조각은 지문=나레이터(1.0), 대사=확신 0(모호 화자)로 처리한다.
pub fn assemble_response(segments: &[Segment], resp: &LabelResponse) -> LlmResponse {
    let by_i: HashMap<usize, &SegmentLabel> = resp.labels.iter().map(|l| (l.i, l)).collect();
    let utterances = segments
        .iter()
        .enumerate()
        .map(|(i, seg)| {
            let l = by_i.get(&i);
            let (speaker, conf) = match (l, seg.is_quote) {
                (Some(l), _) => (l.speaker_id.clone(), l.confidence.unwrap_or(0.8)),
                (None, false) => (NARRATOR_ID.to_string(), 1.0),
                (None, true) => (AMBIGUOUS_ID.to_string(), 0.0),
            };
            // 지문인데 모델이 인물로 라벨링했다면 나레이터로 교정(지문은 항상 나레이터)
            let (speaker, conf) = if !seg.is_quote && speaker != NARRATOR_ID { (NARRATOR_ID.to_string(), 1.0) } else { (speaker, conf) };
            Utterance {
                speaker_id: speaker, speaker_confidence: conf, lang: "ko".into(),
                emotion: l.and_then(|l| l.emotion.clone()).unwrap_or_else(|| "Neutral".into()),
                is_monologue: l.is_some_and(|l| l.monologue), continuation: false,
                display_text: seg.text.clone(), context_normalized_text: None,
            }
        })
        .collect();
    LlmResponse { character_updates: resp.character_updates.clone(), utterances }
}

// ------------------------------------------------------------ 환각/변조 검증 ----

fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// 실제 소형 LLM은 `display_text`를 임의로 바꾼다(`10시`→`10 시`, 문장 누락). 원문 보존 불변식을 코드로 강제한다.
/// 공백·구두점을 무시하고 비교해 원문의 부분 문자열이 아니면 그 발화의 신뢰도를 0으로 내려 `AmbiguousSpeaker`로 격리하고
/// 경고를 반환한다. 반환: (경고 목록, 원문 커버리지 0~1).
pub fn validate_against_source(source: &str, resp: &mut LlmResponse) -> (Vec<String>, f32) {
    let src = squash(source);
    let mut warnings = Vec::new();
    let mut covered = 0usize;
    for (i, u) in resp.utterances.iter_mut().enumerate() {
        let d = squash(&u.display_text);
        if d.is_empty() {
            continue;
        }
        if src.contains(&d) {
            covered += d.chars().count();
        } else {
            warnings.push(format!("발화 {i}: display_text가 원문의 부분 문자열이 아님 → 격리"));
            u.speaker_confidence = 0.0;
        }
    }
    (warnings, covered as f32 / src.chars().count().max(1) as f32)
}

/// LLM 분석이 실패/불량일 때의 안전 폴백: 원문을 문장 단위로 나레이터 발화로 만든다.
pub fn narrator_fallback(source: &str) -> LlmResponse {
    let mut utterances = Vec::new();
    let mut cur = String::new();
    for ch in source.chars() {
        cur.push(ch);
        if matches!(ch, '.' | '!' | '?' | '…') && cur.chars().count() >= 8 {
            utterances.push(narrator_utt(std::mem::take(&mut cur)));
        }
    }
    if !cur.trim().is_empty() {
        utterances.push(narrator_utt(cur));
    }
    LlmResponse { character_updates: vec![], utterances }
}

fn narrator_utt(text: String) -> Utterance {
    Utterance {
        speaker_id: NARRATOR_ID.into(), speaker_confidence: 1.0, lang: "ko".into(), emotion: "Neutral".into(),
        is_monologue: false, continuation: false, display_text: text.trim().to_string(), context_normalized_text: None,
    }
}

/// Phase 1 시스템 프롬프트(JSON 계약 + 누적 레지스트리 주입).
pub fn build_phase1_prompt(registry_json: &str) -> String {
    format!(
        "당신은 소설 대본 분석기다. 반드시 JSON 객체 하나만 출력한다.\n\
스키마: {{\"character_updates\":[{{\"action\":\"new_character|add_alias\",\"canonical_id\":\"char_xxx\",\"display_name\":\"\",\"new_aliases\":[],\"gender\":\"male|female\",\"age_band\":\"30s\",\"voice_prompt\":\"\"}}],\
\"utterances\":[{{\"speaker_id\":\"narrator 또는 canonical_id\",\"speaker_confidence\":0.0,\"lang\":\"ko\",\"emotion\":\"Neutral|Soft|Intense|Joyful|Tense\",\"is_monologue\":false,\"continuation\":false,\"display_text\":\"\",\"context_normalized_text\":\"\"}}]}}\n\
규칙: display_text는 입력 원문을 **한 글자도 바꾸지 말고** 그대로 잘라 쓴다(공백·숫자 포함). 입력 전체를 빠짐없이 순서대로 나눈다. \
지문은 speaker_id를 narrator로, 대사는 말한 인물의 canonical_id로 한다. 같은 인물의 호칭/별칭은 새 인물을 만들지 말고 add_alias를 쓴다. \
확실하지 않으면 speaker_confidence를 0.5 이하로 낮춘다.\n기존 인물 레지스트리: {registry_json}"
    )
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
        let c = utterances_to_chunks(2, 10, &r, MathVerbosity::Natural, &|s| Some(s.to_string()));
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
        let c = utterances_to_chunks(0, 0, &r, MathVerbosity::Natural, &|s| Some(s.to_string()));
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

    #[test]
    fn validator_quarantines_mutated_text_and_reports_coverage() {
        let src = "김 대리는 10시 10분까지 3명이 모여야 한다고 말했다. \"철수야, 서둘러!\" 영희가 소리쳤다.";
        let mut r = parse_llm_json(r#"{"utterances":[
          {"speaker_id":"narrator","speaker_confidence":1.0,"lang":"ko","emotion":"Neutral","display_text":"김 대리는 10시 10분까지 3명이 모여야 한다고 말했다."},
          {"speaker_id":"char_a","speaker_confidence":1.0,"lang":"ko","emotion":"Neutral","display_text":"철수야, 서둘러!"},
          {"speaker_id":"char_a","speaker_confidence":1.0,"lang":"ko","emotion":"Neutral","display_text":"영희가 크게 소리쳤다."}]}"#).unwrap();
        let (w, cov) = validate_against_source(src, &mut r);
        assert_eq!(w.len(), 1);
        assert_eq!(r.utterances[2].speaker_confidence, 0.0);
        assert!(cov > 0.7 && cov < 1.0, "{cov}");
        // 공백만 바뀐 경우(10 시)는 원문 보존으로 인정
        let mut r2 = parse_llm_json(r#"{"utterances":[{"speaker_id":"narrator","speaker_confidence":1.0,"lang":"ko","emotion":"Neutral","display_text":"김 대리는 10 시 10 분까지"}]}"#).unwrap();
        assert!(validate_against_source(src, &mut r2).0.is_empty());
    }

    #[test]
    fn fallback_covers_everything_and_window_scales_with_ctx() {
        let src = "첫 번째 문장입니다. 두 번째 문장입니다! 마지막";
        let f = narrator_fallback(src);
        assert_eq!(f.utterances.iter().map(|u| squash(&u.display_text)).collect::<String>(), squash(src));
        assert!(window_chars_for_ctx(4096) < 1200 && window_chars_for_ctx(8192) > window_chars_for_ctx(4096));
        assert!(build_phase1_prompt("[]").contains("한 글자도 바꾸지"));
    }

    #[test]
    fn segmenting_never_drops_text_and_assembly_defaults_are_safe() {
        let src = "김 대리는 서둘러 말했다. \"철수야, 어서 와!\" 영희가 소리쳤다. \"나는 먼저 갈게.\"";
        let segs = segment_text(src);
        assert_eq!(segs.iter().map(|s| s.is_quote).collect::<Vec<_>>(), [false, true, false, true], "{segs:?}");
        let joined: String = segs.iter().map(|s| s.text.chars().filter(|c| c.is_alphanumeric()).collect::<String>()).collect();
        assert_eq!(joined, src.chars().filter(|c| c.is_alphanumeric()).collect::<String>());
        // 모델이 일부 라벨을 빠뜨리거나 지문을 인물로 잘못 라벨링해도 안전하게 보정
        let lr = parse_label_json(r#"{"labels":[{"i":2,"speaker_id":"char_x","confidence":0.9},{"i":3,"speaker_id":"char_y","confidence":0.9}]}"#).unwrap();
        let r = assemble_response(&segs, &lr);
        assert_eq!(r.utterances[0].speaker_id, "narrator");
        assert_eq!(r.utterances[1].speaker_id, AMBIGUOUS_ID); // 누락된 대사 → 모호 화자
        assert_eq!(r.utterances[2].speaker_id, "narrator"); // 지문은 항상 나레이터
        assert_eq!(r.utterances[3].speaker_id, "char_y");
        let (w, cov) = validate_against_source(src, &mut r.clone());
        assert!(w.is_empty() && cov > 0.99, "{w:?} {cov}");
    }
}

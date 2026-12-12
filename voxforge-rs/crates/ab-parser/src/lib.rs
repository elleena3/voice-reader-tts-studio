pub mod llm_analyzer;

pub mod epub;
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
        } else if current.chars().last().is_some_and(|c| sentence_enders.contains(&c)) {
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

    let spoken = ab_math::normalize_plain_numbers_ko(&spoken);
    TripleText {
        display_text: raw.to_string(),
        tts_input_text: spoken.clone(),
        verify_ref_text: ab_math::normalize_math_for_verification(&spoken),
    }
}

pub fn group_for_prosody(raw_chunks: Vec<ScriptChunk>, max_chars: usize) -> Vec<ScriptChunk> {
    let mut grouped: Vec<ScriptChunk> = Vec::new();
    for chunk in raw_chunks {
        let can_merge = grouped.last().is_some_and(|prev| {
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


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_handles_utf8_bom_and_cp949() {
        assert_eq!(decode_text_auto("\u{FEFF}안녕하세요".as_bytes()), "안녕하세요");
        let (bytes, _, _) = encoding_rs::EUC_KR.encode("그날 저녁, 낡은 항구 위로 짙은 안개가 천천히 내려앉았다.");
        assert_eq!(decode_text_auto(&bytes), "그날 저녁, 낡은 항구 위로 짙은 안개가 천천히 내려앉았다.");
    }

    #[test]
    fn reflow_joins_hard_wrapped_lines_and_splits_dialogue() {
        let raw = "그날 저녁 낡은 항구 위로\n짙은 안개가 내려앉았다.\n\n\"어디 가?\"\n\"집에.\"\n그는 대답했다.";
        let p = reflow_korean_txt(raw);
        assert_eq!(p[0], "그날 저녁 낡은 항구 위로 짙은 안개가 내려앉았다.");
        assert_eq!(p[1], "\"어디 가?\"");
        assert_eq!(p[2], "\"집에.\"");
        assert_eq!(p[3], "그는 대답했다."); // 대사 뒤 지문은 새 문단
        assert_eq!(p.len(), 4);
    }

    #[test]
    fn book_mode_by_quote_ratio() {
        let narr: Vec<String> = (0..20).map(|i| format!("지문 {i}.")).collect();
        assert_eq!(detect_book_mode(&narr), BookMode::SingleNarrator);
        let drama: Vec<String> = (0..10).map(|i| if i % 2 == 0 { format!("\"대사 {i}\"") } else { "지문.".into() }).collect();
        assert_eq!(detect_book_mode(&drama), BookMode::MultiSpeakerDrama);
        assert_eq!(detect_book_mode(&[]), BookMode::SingleNarrator);
    }

    #[test]
    fn m2_acceptance_epub_images() {
        assert_eq!(classify_epub_image(None, 800, 600, 0.35), ImageDisposition::ExcludeIllustration);
        assert_eq!(classify_epub_image(None, 180, 48, 0.95), ImageDisposition::RouteToMathOcr);
        assert_eq!(
            classify_epub_image(Some("x^2 + y^2 = r^2"), 400, 300, 0.2),
            ImageDisposition::UseAltLatex("x^2 + y^2 = r^2".into())
        );
        // 키가 작아도 단색이 아니면(로고·아이콘 컬러) 제외
        assert_eq!(classify_epub_image(None, 100, 40, 0.5), ImageDisposition::ExcludeIllustration);
    }

    #[test]
    fn triple_text_keeps_three_independent_fields() {
        let t = build_triple_text("그래서 $x^2$은 양수다. (漢字) 끝.", MathVerbosity::Natural);
        assert_eq!(t.display_text, "그래서 $x^2$은 양수다. (漢字) 끝.");
        assert!(t.tts_input_text.contains("엑스 제곱은 양수다"));
        assert!(!t.tts_input_text.contains("漢"));
        assert!(!t.tts_input_text.contains('$'));
        assert_ne!(t.tts_input_text, t.display_text);
    }

    fn mk(id: &str, sp: &str, text: &str, cont: bool) -> ScriptChunk {
        let t = build_triple_text(text, MathVerbosity::Natural);
        ScriptChunk {
            chunk_id: id.into(), chapter_idx: 0, seq_idx: 0, lang: "ko".into(), speaker_id: sp.into(),
            speaker_confidence: 0.9, emotion: EmotionTag::Neutral, is_monologue: false, continuation: cont,
            pause_after_ms: 300, content_hash: compute_chunk_hash(sp, EmotionTag::Neutral, &t.tts_input_text),
            text: t, status: ab_core::models::ChunkStatus::Pending, retry_count: 0,
            last_cer: None, last_speaker_sim: None, wav_path: None, word_timestamps_json: None,
        }
    }

    #[test]
    fn grouping_respects_speaker_and_limit() {
        let g = group_for_prosody(vec![mk("1", "a", "가나다.", false), mk("2", "a", "라마바.", false), mk("3", "b", "사아자.", false)], 100);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].text.display_text, "가나다. 라마바.");
        let g = group_for_prosody(vec![mk("1", "a", "가나다.", false), mk("2", "a", "라마바.", false)], 5);
        assert_eq!(g.len(), 2);
    }

    #[test]
    fn hash_changes_with_text_speaker_emotion() {
        let a = compute_chunk_hash("a", EmotionTag::Neutral, "안녕");
        assert_eq!(a, compute_chunk_hash("a", EmotionTag::Neutral, "안녕"));
        assert_ne!(a, compute_chunk_hash("b", EmotionTag::Neutral, "안녕"));
        assert_ne!(a, compute_chunk_hash("a", EmotionTag::Soft, "안녕"));
        assert_ne!(a, compute_chunk_hash("a", EmotionTag::Neutral, "안녕!"));
    }
}

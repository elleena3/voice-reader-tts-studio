//! M4 ① (모델 비의존 부분): 3개 챕터 canned JSON으로 별칭 병합을 검증한다.
//! 실제 LLM이 이런 JSON을 *생성*하는 정확도는 별도 평가(LLM eval)이며 여기서 검증하지 않는다.
use ab_core::db::{DbHandle, AMBIGUOUS_ID};
use ab_core::models::{ChunkStatus, MathVerbosity};
use ab_parser::llm_analyzer::*;

fn utt(speaker: &str, conf: f32, text: &str) -> String {
    format!(r#"{{"speaker_id":"{speaker}","speaker_confidence":{conf},"lang":"ko","emotion":"Neutral","display_text":"{text}"}}"#)
}

fn resp(updates: &str, utts: &[String]) -> LlmResponse {
    parse_llm_json(&format!(r#"```json {{"character_updates":[{updates}],"utterances":[{}]}} ```"#, utts.join(","))).unwrap()
}

#[tokio::test]
async fn aliases_merge_across_chapters_into_one_canonical_id() {
    let dir = std::env::temp_dir().join(format!("vf-reg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = DbHandle::open(&dir.join("p.sqlite")).unwrap();
    let v = MathVerbosity::Natural;

    // 1장: 김철수 등장 (표시명으로 발화)
    let c1 = ingest_llm_response(&db, 0, 0,
        &resp(r#"{"action":"new_character","canonical_id":"char_chulsoo","display_name":"김철수","gender":"male","age_band":"30s"}"#,
              &[utt("김철수", 0.95, "안녕.")]), v).await.unwrap();
    assert_eq!(c1[0].speaker_id, "char_chulsoo");

    // 2장: 별칭 '김 대리' 추가 + 박영희 등장
    let c2 = ingest_llm_response(&db, 1, 0,
        &resp(r#"{"action":"add_alias","canonical_id":"char_chulsoo","new_aliases":["김 대리"]},
                 {"action":"new_character","canonical_id":"char_younghee","display_name":"박영희","gender":"female","age_band":"20s"}"#,
              &[utt("김 대리", 0.9, "보고드립니다."), utt("박영희", 0.9, "네.")]), v).await.unwrap();
    assert_eq!(c2[0].speaker_id, "char_chulsoo");
    assert_eq!(c2[1].speaker_id, "char_younghee");

    // 3장: 철수 / 김 대리 / 김대리(공백 차이) / 환각 ID / 낮은 신뢰도 / 다른 인물이 '철수'를 가로채려는 시도
    let c3 = ingest_llm_response(&db, 2, 0,
        &resp(r#"{"action":"new_character","canonical_id":"char_other","display_name":"이철수","gender":"male","age_band":"40s"}"#,
              &[utt("철수", 0.9, "응."), utt("김 대리", 0.9, "네."), utt("김대리", 0.9, "아니요."),
                utt("char_ghost", 0.99, "나는 누구?"), utt("char_chulsoo", 0.4, "…"), utt("이철수", 0.9, "저는 다릅니다.")]), v).await.unwrap();
    let ids: Vec<&str> = c3.iter().map(|c| c.speaker_id.as_str()).collect();
    assert_eq!(ids, ["char_chulsoo", "char_chulsoo", "char_chulsoo", AMBIGUOUS_ID, AMBIGUOUS_ID, "char_other"]);
    assert_eq!(c3[3].status, ChunkStatus::AmbiguousSpeaker, "환각 화자 ID는 격리(FK 중단 없이)");
    assert_eq!(c3[4].status, ChunkStatus::AmbiguousSpeaker, "신뢰도 0.75 미만 격리");
    assert_eq!(c3[0].status, ChunkStatus::Pending);

    // 레지스트리: 김철수는 한 명, 별칭 병합, '철수' 별칭은 먼저 등록된 김철수가 유지
    let reg = db.list_characters().await.unwrap();
    let chul = reg.iter().find(|c| c.canonical_id == "char_chulsoo").unwrap();
    assert!(chul.aliases.contains(&"철수".to_string()) && chul.aliases.contains(&"김 대리".to_string()), "{:?}", chul.aliases);
    let other = reg.iter().find(|c| c.canonical_id == "char_other").unwrap();
    assert!(!other.aliases.contains(&"철수".to_string()), "별칭 가로채기 허용됨");
    assert_eq!(reg.iter().filter(|c| c.display_name.contains("철수") && c.canonical_id.starts_with("char_")).count(), 2);

    // 다음 챕터 프롬프트용 레지스트리 JSON
    let json: serde_json::Value = serde_json::from_str(&registry_prompt_json(&reg)).unwrap();
    let arr = json.as_array().unwrap();
    assert_eq!(arr.len(), 3);
    assert!(arr.iter().all(|c| c["canonical_id"].as_str().unwrap().starts_with("char_")));
    assert_eq!(db.count_chunks().await.unwrap(), 9);
}

#[tokio::test]
async fn reserved_ids_cannot_be_overwritten_by_llm() {
    let dir = std::env::temp_dir().join(format!("vf-reg2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = DbHandle::open(&dir.join("p.sqlite")).unwrap();
    let r = resp(r#"{"action":"new_character","canonical_id":"__ambiguous__","display_name":"해커"},{"action":"new_character","canonical_id":"narrator","display_name":"해커2"}"#, &[]);
    apply_character_updates(&db, &r.character_updates).await.unwrap();
    let reg = db.list_characters().await.unwrap();
    assert!(reg.iter().all(|c| c.display_name != "해커" && c.display_name != "해커2"));
}

#[test]
fn long_chapters_split_on_paragraph_boundaries() {
    let para = |n: usize| "가".repeat(n);
    let small: Vec<String> = (0..5).map(|_| para(700)).collect(); // 3500자 ≤ 4000
    assert_eq!(split_into_windows(&small).len(), 1);

    let big: Vec<String> = (0..15).map(|_| para(600)).collect(); // 9000자
    let w = split_into_windows(&big);
    assert!(w.len() >= 3);
    for (i, win) in w.iter().enumerate() {
        let len: usize = win.iter().map(|p| p.chars().count()).sum();
        assert!(len <= 3_500, "윈도우 {i}: {len}자");
        if i + 1 < w.len() {
            assert!(len >= 2_500, "윈도우 {i}가 너무 짧음: {len}자");
        }
    }
    assert_eq!(w.concat(), big, "문단 유실/중복 없음");
}

#[test]
fn derived_alias_only_for_three_syllable_korean_names() {
    assert_eq!(derived_aliases("김철수"), vec!["철수"]);
    assert!(derived_aliases("남궁민수").is_empty());
    assert!(derived_aliases("Bob").is_empty());
}

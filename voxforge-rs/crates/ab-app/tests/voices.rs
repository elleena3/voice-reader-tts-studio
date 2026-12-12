//! 화자→프리셋 보이스 배정. 대본(LLM 응답)은 **손으로 작성한 canned JSON**이다(실제 LLM 출력이 아님).
use ab_app::pipeline::*;
use ab_core::db::DbHandle;
use ab_core::models::MathVerbosity;
use ab_parser::llm_analyzer::{ingest_llm_response, parse_llm_json};
use std::path::PathBuf;

const BOOK: &str = "제1장\n\n김 대리는 서둘러 말했다. \"철수야, 어서 와!\" 영희가 소리쳤다. \"나는 먼저 갈게.\"\n";
const CANNED: &str = r#"{"character_updates":[
 {"action":"new_character","canonical_id":"char_chulsoo","display_name":"철수","new_aliases":["철수"],"gender":"male","age_band":"30s"},
 {"action":"new_character","canonical_id":"char_younghee","display_name":"영희","new_aliases":["영희"],"gender":"female","age_band":"20s"}],
"utterances":[
 {"speaker_id":"narrator","speaker_confidence":1.0,"lang":"ko","emotion":"Neutral","display_text":"김 대리는 서둘러 말했다."},
 {"speaker_id":"char_chulsoo","speaker_confidence":0.95,"lang":"ko","emotion":"Intense","display_text":"철수야, 어서 와!"},
 {"speaker_id":"narrator","speaker_confidence":1.0,"lang":"ko","emotion":"Neutral","display_text":"영희가 소리쳤다."},
 {"speaker_id":"char_younghee","speaker_confidence":0.95,"lang":"ko","emotion":"Neutral","display_text":"나는 먼저 갈게."}]}"#;

fn all() -> Vec<String> {
    ["F1", "F2", "F3", "F4", "F5", "M1", "M2", "M3", "M4", "M5"].iter().map(|s| s.to_string()).collect()
}

async fn prepared(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("vf-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    init_from_txt(&p, BOOK.as_bytes(), MathVerbosity::Natural).await.unwrap();
    let db = DbHandle::open(&db_path(&p)).unwrap();
    db.delete_chapter_chunks(0).await.unwrap();
    ingest_llm_response(&db, 0, 0, &parse_llm_json(CANNED).unwrap(), MathVerbosity::Natural).await.unwrap();
    p
}

#[tokio::test]
async fn voices_follow_gender_and_keep_narrator_exclusive() {
    let p = prepared("voices").await;
    let m = assign_preset_voices(&p, &all(), "F1").await.unwrap();
    assert_eq!(m["narrator"], "F1");
    assert!(m["char_chulsoo"].starts_with('M'));
    assert!(m["char_younghee"].starts_with('F') && m["char_younghee"] != "F1", "{m:?}");
    // 멱등: 재실행해도 동일
    assert_eq!(assign_preset_voices(&p, &all(), "F1").await.unwrap(), m);
}

/// 수동(`--ignored`): canned 대본 → 실제 Supertonic 다화자 합성 → 실제 ASR + WeSpeaker 앵커 검증.
/// VOXFORGE_ORT_LIB, VOXFORGE_MODELS, VOXFORGE_ASR_BIN 필요.
#[cfg(feature = "onnx")]
#[tokio::test]
#[ignore]
async fn live_multi_voice_build_with_speaker_anchors() {
    use ab_core::models::{ChunkStatus, EmotionTag};
    use ab_tts::{supertonic::*, SynthRequest, TtsEngine};
    use ab_verifier::{transcribe_cli::TranscribeCliAsr, wespeaker::WeSpeakerEmbedder, CascadeVerifier, SpeakerEmbedder};
    use std::collections::HashMap;
    let models = PathBuf::from(std::env::var("VOXFORGE_MODELS").unwrap());
    init_runtime(Some(&PathBuf::from(std::env::var("VOXFORGE_ORT_LIB").unwrap()))).unwrap();
    let engine = SupertonicEngine::load(&models.join("st3"), 4, 5).unwrap();
    let embedder = WeSpeakerEmbedder::load(&models.join("wespeaker.onnx"), 2).unwrap();
    let p = prepared("live").await;
    let voices = assign_preset_voices(&p, &engine.voices(), "F1").await.unwrap();
    // 앵커: 화자별로 고정 문장을 합성해 임베딩(분리된 문장이므로 본문과 겹치지 않음)
    let mut anchors: HashMap<String, Vec<f32>> = HashMap::new();
    for (spk, v) in &voices {
        let r = engine.synthesize(&SynthRequest { text: "이것은 목소리 기준을 만들기 위한 문장입니다.".into(), lang: "ko".into(), anchor_wav_path: None, anchor_transcript: None, preset_voice: Some(v.clone()), emotion: EmotionTag::Neutral, seed: 99, temperature: 0.7 }).await.unwrap();
        let pcm = ab_audio::resample::resample_mono(&r.samples, r.sample_rate, 16000).unwrap();
        anchors.insert(spk.clone(), embedder.extract_embedding(&pcm).await.unwrap());
    }
    let verifier = CascadeVerifier {
        tier1_nano: Box::new(TranscribeCliAsr { bin: std::env::var("VOXFORGE_ASR_BIN").unwrap().into(), model: models.join("cohere-nano-q4.gguf"), threads: 4 }),
        tier2_judge: None,
        speaker_embedder: Some(Box::new(embedder)),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(256);
    let drain = tokio::spawn(async move { while let Some(ev) = rx.recv().await { if let ab_core::events::PipelineEvent::ChunkVerified { chunk_id, status, reason: Some(r), .. } = ev { println!("EVENT {chunk_id} {status:?} {r}"); } } });
    let st = run_build(&p, &engine, &verifier, &anchors, tx, tokio_util::sync::CancellationToken::new()).await.unwrap();
    let _ = drain.await;
    println!("{st:?} voices={voices:?}");
    let db = DbHandle::open(&db_path(&p)).unwrap();
    for r in db.list_chunks(vec![ChunkStatus::Passed, ChunkStatus::Warning, ChunkStatus::NeedsManualFix]).await.unwrap() {
        println!("{} {} {:?} cer={:?} {}", r.chunk_id, r.speaker_id, r.status, r.last_cer, r.display_text);
    }
    assert_eq!(st.synthesized, 4);
    assert_eq!(st.needs_manual_fix, 0, "{st:?}");
}

/// MOCK 엔진/임베더: 앵커는 보이스가 고유한 화자에게만 생성되고 DB에서 다시 읽힌다.
#[tokio::test]
async fn anchors_only_for_unique_voices_and_roundtrip() {
    use ab_app::anchors::*;
    let p = prepared("anch").await;
    assign_preset_voices(&p, &all(), "F1").await.unwrap();
    let n = create_preset_anchors(&p, &ab_tts::MockSineEngine::new(24_000), &ab_verifier::MockEmbedder).await.unwrap();
    let a = load_anchors(&p).await.unwrap();
    assert_eq!(a.len(), n);
    assert!(a.contains_key("narrator") && a.contains_key("char_chulsoo") && a.contains_key("char_younghee"));
    // 엑스트라 8명은 M1..M5/F2.. 를 서로·주요 인물과 공유 → 앵커 없음(공유 보이스 제외 규칙)
    assert!(!a.keys().any(|k| k.starts_with("extra_")), "{:?}", a.keys().collect::<Vec<_>>());
}

/// MOCK 임베더: 클론 지정 시 라우팅 표시·참조 파일·앵커가 저장되고, 이후 보이스 배정/앵커 생성이 이를 건드리지 않는다.
#[tokio::test]
async fn voice_ref_marks_clone_and_survives_reassignment() {
    use ab_app::anchors::*;
    let p = prepared("ref").await;
    let wav = p.join("my_ref.wav");
    ab_audio::wav::write_wav_f32(&wav, &(0..24_000 * 4).map(|i| (i as f32 * 0.05).sin() * 0.3).collect::<Vec<f32>>(), 24_000).unwrap();
    set_voice_ref(&p, "char_chulsoo", &wav, "참조 대본입니다", &ab_verifier::MockEmbedder).await.unwrap();
    let m = assign_preset_voices(&p, &all(), "F1").await.unwrap();
    assert_eq!(m["char_chulsoo"], "clone:char_chulsoo");
    assert!(m["char_younghee"].starts_with('F'));
    create_preset_anchors(&p, &ab_tts::MockSineEngine::new(24_000), &ab_verifier::MockEmbedder).await.unwrap();
    let refs = load_clone_refs(&p).await.unwrap();
    assert_eq!(refs["char_chulsoo"].1, "참조 대본입니다");
    assert!(std::path::Path::new(&refs["char_chulsoo"].0).exists());
    assert!(load_anchors(&p).await.unwrap().contains_key("char_chulsoo"));
    // 너무 짧은 참조는 거부
    ab_audio::wav::write_wav_f32(&wav, &vec![0.1; 24_000], 24_000).unwrap();
    assert!(set_voice_ref(&p, "char_younghee", &wav, "x", &ab_verifier::MockEmbedder).await.is_err());
}

//! 실제 TTS → 실제 ASR → CER 판정(수동). 정상 음성은 Pass, 다른 문장을 읽은 음성은 Fail이어야 한다.
//! VOXFORGE_ORT_LIB=… VOXFORGE_MODELS=… VOXFORGE_ASR_BIN=…/transcribe-cli cargo test -p ab-verifier --features onnx --test live_cascade -- --ignored --nocapture
#![cfg(feature = "onnx")]
use ab_core::models::EmotionTag;
use ab_tts::{supertonic::*, SynthRequest, TtsEngine};
use ab_verifier::{transcribe_cli::TranscribeCliAsr, CascadeVerifier, VerificationVerdict};
use std::{collections::HashMap, path::PathBuf};

#[tokio::test]
#[ignore]
async fn real_tts_through_real_asr_cascade() {
    let models = PathBuf::from(std::env::var("VOXFORGE_MODELS").unwrap());
    init_runtime(Some(&PathBuf::from(std::env::var("VOXFORGE_ORT_LIB").unwrap()))).unwrap();
    let tts = SupertonicEngine::load(&models.join("st3"), 4, 5).unwrap();
    let v = CascadeVerifier {
        tier1_nano: Box::new(TranscribeCliAsr { bin: std::env::var("VOXFORGE_ASR_BIN").unwrap().into(), model: models.join("cohere-nano-q4.gguf"), threads: 4 }),
        tier2_judge: None,
        speaker_embedder: None,
    };
    let say = |t: &str| {
        let t = t.to_string();
        let tts = &tts;
        async move {
            let r = tts.synthesize(&SynthRequest { text: t, lang: "ko".into(), anchor_wav_path: None, anchor_transcript: None, preset_voice: Some("F1".into()), emotion: EmotionTag::Neutral, seed: 3, temperature: 0.7 }).await.unwrap();
            ab_audio::resample::resample_mono(&r.samples, r.sample_rate, 16000).unwrap()
        }
    };
    let anchors = HashMap::new();
    let refs = ["안녕하세요, 오늘 날씨가 정말 좋네요.", "저는 내일 아침 일찍 학교에 갈 예정입니다.", "도서관에서 책을 빌려 집으로 돌아왔습니다."];
    let mut ok = 0;
    for r in refs {
        let pcm = say(r).await;
        let verdict = v.verify_chunk_16k(&pcm, r, "ko", "narrator", EmotionTag::Neutral, &anchors).await.unwrap();
        println!("{r} => {verdict:?}");
        if matches!(verdict, VerificationVerdict::Pass { .. }) { ok += 1; }
    }
    assert!(ok >= 2, "정상 합성음 3개 중 {ok}개만 통과");
    // 음성은 첫 문장인데 참조는 다른 문장 → 반드시 Fail
    let pcm = say(refs[0]).await;
    let bad = v.verify_chunk_16k(&pcm, refs[2], "ko", "narrator", EmotionTag::Neutral, &anchors).await.unwrap();
    println!("mismatch => {bad:?}");
    assert!(matches!(bad, VerificationVerdict::Fail { .. }));
}

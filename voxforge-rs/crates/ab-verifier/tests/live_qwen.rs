//! 실제 Qwen3-TTS 클로닝(수동): 참조=Supertonic F1 음성 → Qwen3-TTS(base)로 새 문장 합성 → ASR 통과 + WeSpeaker로 참조 화자(F1)가 다른 화자(M1)보다 더 닮았는지.
//! VOXFORGE_ORT_LIB, VOXFORGE_MODELS, VOXFORGE_ASR_BIN, VOXFORGE_QWEN_BIN(qwen-tts), VOXFORGE_QWEN_LIBS(콜론 구분)
#![cfg(feature = "onnx")]
use ab_core::models::EmotionTag;
use ab_tts::{qwen::QwenCliEngine, supertonic::*, SynthRequest, TtsEngine};
use ab_verifier::{cosine_similarity, transcribe_cli::TranscribeCliAsr, wespeaker::WeSpeakerEmbedder, CascadeVerifier, SpeakerEmbedder, VerificationVerdict};
use std::{collections::HashMap, path::PathBuf};

#[tokio::test]
#[ignore]
async fn qwen_clone_passes_asr_and_resembles_reference() {
    let models = PathBuf::from(std::env::var("VOXFORGE_MODELS").unwrap());
    init_runtime(Some(&PathBuf::from(std::env::var("VOXFORGE_ORT_LIB").unwrap()))).unwrap();
    let st = SupertonicEngine::load(&models.join("st3"), 4, 5).unwrap();
    let emb = WeSpeakerEmbedder::load(&models.join("wespeaker.onnx"), 2).unwrap();
    let mk = |t: &str, v: &str| SynthRequest { text: t.into(), lang: "ko".into(), anchor_wav_path: None, anchor_transcript: None, preset_voice: Some(v.into()), emotion: EmotionTag::Neutral, seed: 5, temperature: 0.7 };
    let ref_text = "안녕하세요. 오늘은 날씨가 정말 좋아서 산책을 나왔습니다.";
    let r = st.synthesize(&mk(ref_text, "F1")).await.unwrap();
    let dir = std::env::temp_dir().join(format!("vf-qwen-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ref_wav = dir.join("ref.wav");
    ab_audio::wav::write_wav_f32(&ref_wav, &ab_audio::resample::resample_mono(&r.samples, r.sample_rate, 24000).unwrap(), 24000).unwrap();
    let qwen = QwenCliEngine {
        bin: std::env::var("VOXFORGE_QWEN_BIN").unwrap().into(),
        talker: models.join("qwen3tts/qwen-talker-0.6b-base-Q8_0.gguf"),
        codec: models.join("qwen3tts/qwen-tokenizer-12hz-Q8_0.gguf"),
        instruct: None,
        id: "qwen3tts".into(),
        lib_dirs: std::env::var("VOXFORGE_QWEN_LIBS").unwrap().split(':').map(PathBuf::from).collect(),
    };
    assert!(qwen.supports_cloning());
    let text = "저는 내일 아침 일찍 학교에 갈 예정입니다.";
    let c = qwen.synthesize(&SynthRequest { text: text.into(), lang: "ko".into(), anchor_wav_path: Some(ref_wav.to_string_lossy().into()), anchor_transcript: Some(ref_text.into()), preset_voice: None, emotion: EmotionTag::Neutral, seed: 7, temperature: 0.7 }).await.unwrap();
    let pcm = ab_audio::resample::resample_mono(&c.samples, c.sample_rate, 16000).unwrap();
    let v = CascadeVerifier { tier1_nano: Box::new(TranscribeCliAsr { bin: std::env::var("VOXFORGE_ASR_BIN").unwrap().into(), model: models.join("cohere-nano-q4.gguf"), threads: 4 }), tier2_judge: None, speaker_embedder: None };
    let verdict = v.verify_chunk_16k(&pcm, text, "ko", "x", EmotionTag::Neutral, &HashMap::new()).await.unwrap();
    println!("clone verdict: {verdict:?}");
    assert!(matches!(verdict, VerificationVerdict::Pass { .. }));
    let e_clone = emb.extract_embedding(&pcm).await.unwrap();
    let e_ref = emb.extract_embedding(&ab_audio::resample::resample_mono(&r.samples, r.sample_rate, 16000).unwrap()).await.unwrap();
    let other = st.synthesize(&mk(ref_text, "M1")).await.unwrap();
    let e_other = emb.extract_embedding(&ab_audio::resample::resample_mono(&other.samples, other.sample_rate, 16000).unwrap()).await.unwrap();
    let (s_ref, s_other) = (cosine_similarity(&e_clone, &e_ref), cosine_similarity(&e_clone, &e_other));
    println!("clone~ref(F1) = {s_ref:.3}, clone~other(M1) = {s_other:.3}");
    assert!(s_ref > s_other, "클론이 참조 화자를 더 닮아야 함");
}

//! 실제 모델 라이브 검증(수동): Supertonic 두 보이스로 합성 → WeSpeaker 임베딩 → 같은 화자가 다른 화자보다 유사해야 한다.
//! VOXFORGE_ORT_LIB=… VOXFORGE_MODELS=…/models cargo test -p ab-verifier --features onnx --test live_speaker -- --ignored --nocapture
#![cfg(feature = "onnx")]
use ab_core::models::EmotionTag;
use ab_tts::{supertonic::*, SynthRequest, TtsEngine};
use ab_verifier::{cosine_similarity, wespeaker::WeSpeakerEmbedder, SpeakerEmbedder};
use std::path::PathBuf;

#[tokio::test]
#[ignore]
async fn same_speaker_scores_higher_than_different_speaker() {
    let lib = PathBuf::from(std::env::var("VOXFORGE_ORT_LIB").unwrap());
    let models = PathBuf::from(std::env::var("VOXFORGE_MODELS").unwrap());
    init_runtime(Some(&lib)).unwrap();
    let tts = SupertonicEngine::load(&models.join("st3"), 4, 5).unwrap();
    let emb = WeSpeakerEmbedder::load(&models.join("wespeaker.onnx"), 2).unwrap();
    let texts = ["안녕하세요, 오늘 날씨가 정말 좋네요.", "저는 내일 아침 일찍 학교에 갈 예정입니다.", "도서관에서 책을 빌려 집으로 돌아왔습니다."];
    let mut e: Vec<(String, Vec<f32>)> = Vec::new();
    for v in ["F1", "M1"] {
        for (i, t) in texts.iter().enumerate() {
            let r = tts.synthesize(&SynthRequest { text: t.to_string(), lang: "ko".into(), anchor_wav_path: None, anchor_transcript: None, preset_voice: Some(v.into()), emotion: EmotionTag::Neutral, seed: i as u64 + 1, temperature: 0.7 }).await.unwrap();
            let pcm = ab_audio::resample::resample_mono(&r.samples, r.sample_rate, 16000).unwrap();
            e.push((v.to_string(), emb.extract_embedding(&pcm).await.unwrap()));
        }
    }
    let (mut same, mut diff) = (vec![], vec![]);
    for i in 0..e.len() {
        for j in i + 1..e.len() {
            let c = cosine_similarity(&e[i].1, &e[j].1);
            if e[i].0 == e[j].0 { same.push(c) } else { diff.push(c) }
        }
    }
    let (ms, md) = (same.iter().sum::<f32>() / same.len() as f32, diff.iter().sum::<f32>() / diff.len() as f32);
    println!("same-speaker mean cos = {ms:.3} (min {:.3}), different = {md:.3} (max {:.3}), dim={}", same.iter().cloned().fold(1.0, f32::min), diff.iter().cloned().fold(-1.0, f32::max), e[0].1.len());
    assert!(ms > md + 0.1, "분리도 부족");
}

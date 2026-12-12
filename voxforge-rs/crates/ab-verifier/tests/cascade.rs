//! M4 판정 로직 검증 (MOCK ASR / MOCK 임베더). 실제 Transcribe 2·WeSpeaker 모델 성능은 검증하지 않는다.
use ab_core::models::EmotionTag;
use ab_verifier::dsp::analyze_dsp;
use ab_verifier::*;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const TEXT: &str = "그날 저녁 낡은 항구 위로 짙은 안개가 천천히 내려앉았다";

/// 발화처럼 보이는 합성 신호(감쇠 꼬리 포함). zcr은 주파수로 조절 → MockEmbedder의 "음색".
fn voice(hz: f32, secs: f32, fade: bool) -> Vec<f32> {
    let sr = 16_000f32;
    let n = (secs * sr) as usize;
    let mut v: Vec<f32> = (0..n)
        .map(|i| {
            let t = i as f32 / sr;
            let env = 0.6 + 0.4 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
            0.3 * env * (2.0 * std::f32::consts::PI * hz * t).sin()
        })
        .collect();
    if fade {
        let f = 1600.min(n / 2);
        for i in 0..f {
            v[n - 1 - i] *= i as f32 / f as f32;
        }
    }
    v
}

fn verifier(text: &str, trunc: Option<usize>, with_embedder: bool, judge: Option<Arc<MockEchoAsr>>) -> (CascadeVerifier, Arc<MockEchoAsr>) {
    let cell = Arc::new(Mutex::new(text.to_string()));
    let mut nano = MockEchoAsr::new(cell.clone());
    nano.truncate_tail_chars = trunc;
    let nano = Arc::new(nano);
    struct Shared(Arc<MockEchoAsr>);
    #[async_trait::async_trait]
    impl AsrEngine for Shared {
        async fn transcribe_verbatim(&self, p: &[f32], l: &str, t: bool) -> anyhow::Result<AsrOutput> {
            self.0.transcribe_verbatim(p, l, t).await
        }
    }
    let v = CascadeVerifier {
        tier1_nano: Box::new(Shared(nano.clone())),
        tier2_judge: judge.map(|j| Box::new(Shared(j)) as Box<dyn AsrEngine>),
        speaker_embedder: if with_embedder { Some(Box::new(MockEmbedder)) } else { None },
    };
    (v, nano)
}

#[tokio::test]
async fn clean_audio_passes_without_calling_tier2() {
    let judge = Arc::new(MockEchoAsr::new(Arc::new(Mutex::new(TEXT.into()))));
    let (v, nano) = verifier(TEXT, None, false, Some(judge.clone()));
    let r = v.verify_chunk_16k(&voice(220.0, 5.0, true), TEXT, "ko", "a", EmotionTag::Neutral, &HashMap::new()).await.unwrap();
    assert!(matches!(r, VerificationVerdict::Pass { .. }), "{r:?}");
    assert_eq!(nano.calls.load(Ordering::SeqCst), 1);
    assert_eq!(judge.calls.load(Ordering::SeqCst), 0, "2차 심판은 Nano 불합격 구간에만 호출");
}

#[tokio::test]
async fn wrong_speaker_voice_is_voice_drift_fail() {
    // 화자 a 앵커 = 220Hz 음색, 화자 b 앵커 = 3200Hz 음색. a의 청크에 b의 음성을 주입한다.
    let emb = MockEmbedder;
    let anchors: HashMap<String, Vec<f32>> = [
        ("a".to_string(), emb.extract_embedding(&voice(220.0, 3.0, true)).await.unwrap()),
        ("b".to_string(), emb.extract_embedding(&voice(3200.0, 3.0, true)).await.unwrap()),
    ]
    .into();
    let (v, _) = verifier(TEXT, None, true, None);
    let ok = v.verify_chunk_16k(&voice(220.0, 5.0, true), TEXT, "ko", "a", EmotionTag::Neutral, &anchors).await.unwrap();
    assert!(matches!(ok, VerificationVerdict::Pass { speaker_sim: Some(s), .. } if s > 0.9), "{ok:?}");
    let bad = v.verify_chunk_16k(&voice(3200.0, 5.0, true), TEXT, "ko", "a", EmotionTag::Neutral, &anchors).await.unwrap();
    match bad {
        VerificationVerdict::Fail { reason, .. } => assert!(reason.contains("Voice Drift"), "{reason}"),
        other => panic!("VoiceDrift Fail이어야 함: {other:?}"),
    }
}

#[tokio::test]
async fn truncated_tail_text_fails_by_tail_cer() {
    // ASR이 말꼬리 6글자를 못 들은 경우(= 오디오가 0.5초 잘린 상황의 텍스트 증상)
    let (v, _) = verifier(TEXT, Some(6), false, None);
    let r = v.verify_chunk_16k(&voice(220.0, 5.0, true), TEXT, "ko", "a", EmotionTag::Neutral, &HashMap::new()).await.unwrap();
    match r {
        VerificationVerdict::Fail { reason, .. } => assert!(reason.contains("내용 불일치"), "{reason}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn tier2_judge_rescues_nano_false_alarm() {
    // Nano가 말꼬리를 놓쳤지만(오탐) 2B 심판은 정확히 들은 경우 → Pass
    let judge = Arc::new(MockEchoAsr::new(Arc::new(Mutex::new(TEXT.into()))));
    let (v, nano) = verifier(TEXT, Some(6), false, Some(judge.clone()));
    let r = v.verify_chunk_16k(&voice(220.0, 5.0, true), TEXT, "ko", "a", EmotionTag::Neutral, &HashMap::new()).await.unwrap();
    assert!(matches!(r, VerificationVerdict::Pass { .. }), "{r:?}");
    assert_eq!((nano.calls.load(Ordering::SeqCst), judge.calls.load(Ordering::SeqCst)), (1, 1));
}

#[test]
fn dsp_catches_silence_clipping_cut_tail_and_bad_length() {
    let syl = TEXT.chars().filter(|c| c.is_alphanumeric()).count();
    assert!(analyze_dsp(&vec![0.0; 16_000 * 5], syl).reject_reason.unwrap().contains("무음"));
    let clipped: Vec<f32> = voice(220.0, 5.0, true).iter().map(|s| (s * 8.0).clamp(-1.0, 1.0)).collect();
    assert!(analyze_dsp(&clipped, syl).reject_reason.unwrap().contains("클리핑"));
    // 감쇠 없이 0.5초 잘린 꼬리(여전히 큰 에너지로 끝남)
    let cut = voice(220.0, 5.0, false);
    assert!(analyze_dsp(&cut, syl).reject_reason.unwrap().contains("말꼬리"));
    assert!(analyze_dsp(&voice(220.0, 5.0, true), syl).reject_reason.is_none());
    // 음절 수 대비 너무 짧음
    assert!(analyze_dsp(&voice(220.0, 0.8, true), syl).reject_reason.unwrap().contains("길이"));
}

#[test]
fn cosine_similarity_edge_cases() {
    assert_eq!(cosine_similarity(&[], &[]), 0.0);
    assert_eq!(cosine_similarity(&[1.0, 0.0], &[1.0]), 0.0);
    assert!((cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
    assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
}

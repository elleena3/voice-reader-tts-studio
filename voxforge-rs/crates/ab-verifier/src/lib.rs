pub mod dsp;
pub mod g2p_cer;

use ab_core::models::{EmotionTag, WordTimestamp};
use anyhow::Result;
use async_trait::async_trait;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct AsrOutput {
    pub text: String,
    pub timestamps: Vec<WordTimestamp>,
}

#[async_trait]
pub trait AsrEngine: Send + Sync {
    /// 계약:
    /// 1. 입력 pcm_16k는 반드시 16kHz float32 모노여야 한다.
    /// 2. Cohere Transcribe 2 (FastConformer + GQA) ONNX/CrispASR 구현체는
    ///    반드시 verbatim 모드 토큰과 명시적 lang 코드("ko", "en", "ja")를 6토큰 프롬프트에 주입한다.
    /// 3. with_timestamps == false일 때는 타임스탬프 헤드를 생략해 속도/메모리를 절약한다.
    async fn transcribe_verbatim(&self, pcm_16k: &[f32], lang: &str, with_timestamps: bool) -> Result<AsrOutput>;
}

#[async_trait]
pub trait SpeakerEmbedder: Send + Sync {
    /// WeSpeaker ResNet34 / CAM++ ONNX (80-bin Fbank @ 16kHz → 256-dim L2-normalized embedding)
    async fn extract_embedding(&self, pcm_16k: &[f32]) -> Result<Vec<f32>>;
}

#[derive(Debug, Clone)]
pub enum VerificationVerdict {
    Pass { cer: f32, speaker_sim: Option<f32>, timestamps: Vec<WordTimestamp> },
    Warning { cer: f32, speaker_sim: Option<f32>, reason: String },
    Fail { cer: Option<f32>, speaker_sim: Option<f32>, reason: String },
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() { return 0.0; }
    let (mut dot, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
    for (&x, &y) in a.iter().zip(b.iter()) { dot += x * y; na += x * x; nb += y * y; }
    let d = na.sqrt() * nb.sqrt();
    if d <= 1e-8 { 0.0 } else { dot / d }
}

pub struct CascadeVerifier {
    pub tier1_nano: Box<dyn AsrEngine>,
    pub tier2_judge: Option<Box<dyn AsrEngine>>,
    pub speaker_embedder: Option<Box<dyn SpeakerEmbedder>>,
}

impl CascadeVerifier {
    pub async fn verify_chunk_16k(
        &self,
        pcm_16k: &[f32],
        ref_text: &str,
        lang: &str,
        speaker_id: &str,
        emotion: EmotionTag,
        anchor_embeddings: &HashMap<String, Vec<f32>>,
    ) -> Result<VerificationVerdict> {
        let syllables = ref_text.chars().filter(|c| c.is_alphanumeric()).count();

        // 0축: Zero-cost DSP
        let dsp_res = dsp::analyze_dsp(pcm_16k, syllables);
        if let Some(reason) = dsp_res.reject_reason {
            return Ok(VerificationVerdict::Fail { cer: None, speaker_sim: None, reason: format!("DSP: {}", reason) });
        }

        // 2축: 음색 일관성 (3음절 미만 초단문 면제)
        let mut speaker_sim_opt = None;
        if syllables >= 3 {
            if let (Some(emb_engine), Some(target_emb)) = (&self.speaker_embedder, anchor_embeddings.get(speaker_id)) {
                let cur_emb = emb_engine.extract_embedding(pcm_16k).await?;
                let target_sim = cosine_similarity(&cur_emb, target_emb);
                speaker_sim_opt = Some(target_sim);

                let abs_thresh = if matches!(emotion, EmotionTag::Neutral) { 0.62 } else { 0.52 };
                let best_other = anchor_embeddings
                    .iter()
                    .filter(|(k, _)| k.as_str() != speaker_id)
                    .map(|(_, v)| cosine_similarity(&cur_emb, v))
                    .fold(-1.0f32, f32::max);

                if target_sim < abs_thresh && (target_sim - best_other) < 0.05 {
                    return Ok(VerificationVerdict::Fail {
                        cer: None,
                        speaker_sim: Some(target_sim),
                        reason: format!("음색 이탈(Voice Drift): 본인 {:.2} vs 타 화자 {:.2}", target_sim, best_other),
                    });
                }
            }
        }

        // 1축-A: Cohere Transcribe 2 Nano 전수 검사
        let nano_out = self.tier1_nano.transcribe_verbatim(pcm_16k, lang, false).await?;
        let nano_cer = g2p_cer::compute_g2p_jamo_cer(ref_text, &nano_out.text);
        if nano_cer.full_jamo_cer <= 0.05 && nano_cer.tail_jamo_cer <= 0.25 {
            return Ok(VerificationVerdict::Pass {
                cer: nano_cer.full_jamo_cer,
                speaker_sim: speaker_sim_opt,
                timestamps: nano_out.timestamps,
            });
        }

        // 1축-B: 의심 구간만 Cohere Transcribe 2 (2B) 정밀 심판
        let (final_out, final_cer) = if let Some(judge) = &self.tier2_judge {
            let out = judge.transcribe_verbatim(pcm_16k, lang, true).await?;
            let cer = g2p_cer::compute_g2p_jamo_cer(ref_text, &out.text);
            (out, cer)
        } else {
            (nano_out, nano_cer)
        };

        if final_cer.full_jamo_cer <= 0.05 && final_cer.tail_jamo_cer <= 0.25 {
            Ok(VerificationVerdict::Pass {
                cer: final_cer.full_jamo_cer,
                speaker_sim: speaker_sim_opt,
                timestamps: final_out.timestamps,
            })
        } else if final_cer.full_jamo_cer <= 0.15 && final_cer.tail_jamo_cer <= 0.35 {
            Ok(VerificationVerdict::Warning {
                cer: final_cer.full_jamo_cer,
                speaker_sim: speaker_sim_opt,
                reason: format!("고유명사/경미 오차 의심 (CER {:.1}%)", final_cer.full_jamo_cer * 100.0),
            })
        } else {
            Ok(VerificationVerdict::Fail {
                cer: Some(final_cer.full_jamo_cer),
                speaker_sim: speaker_sim_opt,
                reason: format!("내용 불일치 (전체 {:.1}%, 말꼬리 {:.1}%)", final_cer.full_jamo_cer * 100.0, final_cer.tail_jamo_cer * 100.0),
            })
        }
    }
}


/// 모델 불필요 목(Mock) ASR: 공유 셀에 기록된 "마지막 합성 텍스트"를 그대로(또는 훼손해서) 되돌려준다.
/// **실제 음성 인식이 아니다.** 파이프라인 배선 검증과 판정 로직 단위 테스트 전용.
pub struct MockEchoAsr {
    pub last_text: std::sync::Arc<std::sync::Mutex<String>>,
    /// Some(n): 말꼬리 n글자를 잘라 반환(말꼬리 절단 시뮬레이션). None: 그대로.
    pub truncate_tail_chars: Option<usize>,
    pub calls: std::sync::atomic::AtomicUsize,
}

impl MockEchoAsr {
    pub fn new(last_text: std::sync::Arc<std::sync::Mutex<String>>) -> Self {
        Self { last_text, truncate_tail_chars: None, calls: Default::default() }
    }
}

#[async_trait]
impl AsrEngine for MockEchoAsr {
    async fn transcribe_verbatim(&self, _pcm_16k: &[f32], _lang: &str, _ts: bool) -> Result<AsrOutput> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let t = self.last_text.lock().unwrap().clone();
        let text = match self.truncate_tail_chars {
            Some(n) => {
                let c: Vec<char> = t.chars().collect();
                c[..c.len().saturating_sub(n)].iter().collect()
            }
            None => t,
        };
        Ok(AsrOutput { text, timestamps: vec![] })
    }
}

/// 모의 화자 임베딩: 영교차율(≈주파수)을 각도로 매핑한 2차원 단위 벡터. 음색이 다르면 코사인이 크게 벌어진다. 테스트 전용.
pub struct MockEmbedder;

#[async_trait]
impl SpeakerEmbedder for MockEmbedder {
    async fn extract_embedding(&self, pcm: &[f32]) -> Result<Vec<f32>> {
        let zc = pcm.windows(2).filter(|w| (w[0] >= 0.0) != (w[1] >= 0.0)).count() as f32 / pcm.len().max(1) as f32;
        let theta = (zc.min(0.5) / 0.5) * std::f32::consts::FRAC_PI_2;
        Ok(vec![theta.cos(), theta.sin()])
    }
}

pub mod fbank;

#[cfg(feature = "onnx")]
pub mod wespeaker {
    //! 실제 WeSpeaker ResNet34 ONNX 임베더(입력 `input_features[B,T,80]` → `[B,256]`, L2 정규화).
    use super::*;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    pub struct WeSpeakerEmbedder {
        session: Arc<Mutex<ort::session::Session>>,
    }

    impl WeSpeakerEmbedder {
        /// `ab_tts::supertonic::init_runtime`가 먼저 호출되어 있어야 한다.
        pub fn load(path: &Path, threads: usize) -> Result<Self> {
            Ok(Self { session: Arc::new(Mutex::new(ab_tts::supertonic::session(path, threads)?)) })
        }
    }

    #[async_trait]
    impl SpeakerEmbedder for WeSpeakerEmbedder {
        async fn extract_embedding(&self, pcm_16k: &[f32]) -> Result<Vec<f32>> {
            let (n, feats) = crate::fbank::fbank_cmn(pcm_16k).ok_or_else(|| anyhow::anyhow!("임베딩에는 최소 25ms 오디오가 필요"))?;
            let sess = self.session.clone();
            tokio::task::spawn_blocking(move || -> Result<Vec<f32>> {
                let t = ort::value::Tensor::from_array(([1usize, n, crate::fbank::N_MELS], feats)).map_err(|e| anyhow::anyhow!("{e}"))?;
                let mut s = sess.lock().unwrap();
                let out = s.run(ort::inputs! {"input_features" => t}).map_err(|e| anyhow::anyhow!("{e}"))?;
                let (_, d) = out[0].try_extract_tensor::<f32>().map_err(|e| anyhow::anyhow!("{e}"))?;
                let norm = d.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
                Ok(d.iter().map(|x| x / norm).collect())
            })
            .await?
        }
    }
}

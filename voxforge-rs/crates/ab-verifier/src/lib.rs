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

pub mod transcribe_cli {
    //! 실제 ASR: `transcribe.cpp`의 `transcribe-cli`(ggml)를 서브프로세스로 호출한다(Cohere Transcribe 2 Nano GGUF).
    //! 호출당 ≈0.3s(4.9s 오디오 기준 실측, 모델은 mmap). 각 호출은 `ProcessGuard`가 필요 없을 만큼 짧게 끝나며 타임아웃을 둔다.
    //! 가설 문장은 참조와 같은 규칙(`normalize_math_for_verification`)으로 숫자를 한글화한 뒤 비교한다.
    use super::*;
    use std::path::PathBuf;

    pub struct TranscribeCliAsr {
        pub bin: PathBuf,
        pub model: PathBuf,
        pub threads: usize,
    }

    pub fn write_wav16(path: &std::path::Path, pcm: &[f32]) -> std::io::Result<()> {
        let n = (pcm.len() * 2) as u32;
        let mut w = Vec::with_capacity(44 + n as usize);
        w.extend(b"RIFF");
        w.extend((36 + n).to_le_bytes());
        w.extend(b"WAVEfmt ");
        w.extend(16u32.to_le_bytes());
        w.extend(1u16.to_le_bytes());
        w.extend(1u16.to_le_bytes());
        w.extend(16000u32.to_le_bytes());
        w.extend(32000u32.to_le_bytes());
        w.extend(2u16.to_le_bytes());
        w.extend(16u16.to_le_bytes());
        w.extend(b"data");
        w.extend(n.to_le_bytes());
        for s in pcm {
            w.extend(((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
        }
        std::fs::write(path, w)
    }

    /// stdout 파싱: `text: …` 한 줄과 `[ s -> e] word` 단어 줄들.
    pub fn parse_output(stdout: &str) -> AsrOutput {
        let mut text = String::new();
        let mut words = Vec::new();
        let mut in_words = false;
        for line in stdout.lines() {
            if let Some(t) = line.strip_prefix("text:") {
                text = t.trim().to_string();
            } else if line.starts_with("words:") {
                in_words = true;
            } else if in_words {
                let l = line.trim();
                if let Some(rest) = l.strip_prefix('[') {
                    if let Some((range, w)) = rest.split_once(']') {
                        if let Some((a, b)) = range.split_once("->") {
                            if let (Ok(a), Ok(b)) = (a.trim().parse::<f32>(), b.trim().parse::<f32>()) {
                                words.push(WordTimestamp { word: w.trim().to_string(), start_ms: (a * 1000.0) as u32, end_ms: (b * 1000.0) as u32 });
                            }
                        }
                    }
                }
            }
        }
        AsrOutput { text, timestamps: words }
    }

    #[async_trait]
    impl AsrEngine for TranscribeCliAsr {
        async fn transcribe_verbatim(&self, pcm_16k: &[f32], lang: &str, with_timestamps: bool) -> Result<AsrOutput> {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let wav = std::env::temp_dir().join(format!("voxforge_asr_{}_{id}.wav", std::process::id()));
            write_wav16(&wav, pcm_16k)?;
            let (bin, model, threads, lang) = (self.bin.clone(), self.model.clone(), self.threads, lang.to_string());
            let wav2 = wav.clone();
            let res = tokio::task::spawn_blocking(move || {
                let mut cmd = { use ab_core::proc::Quiet; std::process::Command::new(bin).quiet() };
                cmd.args(["-q", "-l", &lang, "--style", "verbatim", "--timestamps", if with_timestamps { "word" } else { "none" }, "--threads", &threads.to_string(), "-m"]).arg(model).arg(&wav2);
                cmd.output()
            })
            .await?;
            let _ = std::fs::remove_file(&wav);
            let out = res?;
            if !out.status.success() {
                anyhow::bail!("transcribe-cli 실패: {}", String::from_utf8_lossy(&out.stderr).chars().take(300).collect::<String>());
            }
            let mut o = parse_output(&String::from_utf8_lossy(&out.stdout));
            o.text = ab_math::normalize_math_for_verification(&o.text);
            Ok(o)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn parses_text_and_words() {
            let s = "run: ok\ntext: 안녕하세요. 10시에\nsegments: 1\n  [   0.00 ->    4.86] 안녕하세요. 10시에\nwords: 2\n  [   0.56 ->    1.36] 안녕하세요.\n  [   1.60 ->    2.00] 10시에\n  realtime: 19x\n";
            let o = parse_output(s);
            assert_eq!(o.text, "안녕하세요. 10시에");
            assert_eq!(o.timestamps.len(), 2);
            assert_eq!((o.timestamps[1].start_ms, o.timestamps[1].end_ms), (1600, 2000));
        }
    }
}

use ab_core::models::{CharacterProfile, EmotionTag};
use anyhow::Result;
use async_trait::async_trait;

#[derive(Debug, Clone)]
pub struct SynthRequest {
    pub text: String,
    pub lang: String,
    pub anchor_wav_path: Option<String>,
    pub anchor_transcript: Option<String>,
    pub preset_voice: Option<String>,
    pub emotion: EmotionTag,
    pub seed: u64,
    pub temperature: f32,
}

#[derive(Debug, Clone)]
pub struct AudioBuffer {
    pub samples: Vec<f32>, // 모노 [-1.0, 1.0]
    pub sample_rate: u32,
}

#[cfg(feature = "onnx")]
pub mod supertonic;
pub mod qwen;

#[async_trait]
pub trait TtsEngine: Send + Sync {
    fn model_id(&self) -> &str;
    fn supports_cloning(&self) -> bool;
    async fn synthesize(&self, req: &SynthRequest) -> Result<AudioBuffer>;
}

/// 3단계 에스컬레이션 재시도 전략 (무한 루프 차단)
pub fn escalate_text_for_retry(original: &str, attempt: u8) -> (Vec<String>, f32) {
    match attempt {
        0 => (vec![original.to_string()], 0.7),
        1 => (vec![original.to_string()], 0.45),
        _ => {
            let chars: Vec<char> = original.chars().collect();
            let mid = chars.len() / 2;
            let split_idx = chars
                .iter()
                .enumerate()
                .filter(|(_, &c)| c == ',' || c == ' ')
                .min_by_key(|(i, _)| (*i as isize - mid as isize).abs())
                .map(|(i, _)| i)
                .unwrap_or(mid);
            let left: String = chars[..split_idx].iter().collect();
            let right: String = chars[split_idx..].iter().collect();
            let parts: Vec<String> = [left.trim(), right.trim()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            if parts.is_empty() { (vec![original.to_string()], 0.4) } else { (parts, 0.4) }
        }
    }
}

/// 프리셋 전용 경량 엔진(Supertonic / Kokoro)용 결정론적 화자 슬롯 매퍼
pub struct VoiceSlotMapper {
    pub male_presets: Vec<String>,
    pub female_presets: Vec<String>,
}

impl VoiceSlotMapper {
    pub fn assign_presets(&self, characters: &mut [CharacterProfile]) {
        let mut m_idx = 0usize;
        let mut f_idx = 0usize;
        for ch in characters.iter_mut() {
            if ch.preset_fallback.is_some() { continue; }
            let is_female = ch.gender.to_lowercase().contains('f') || ch.gender.contains("여");
            let pool = if is_female { &self.female_presets } else { &self.male_presets };
            if pool.is_empty() { continue; }
            let idx = if is_female { &mut f_idx } else { &mut m_idx };
            ch.preset_fallback = Some(pool[*idx % pool.len()].clone());
            *idx += 1;
        }
    }
}


/// 모델 불필요 목(Mock) 엔진: 텍스트 길이에 비례한 길이의 사인파를 낸다. **실제 음성 합성이 아니다.**
/// 파이프라인 배선(중단/이어하기/M4B 조립) 검증 전용. `fail_first_n`은 에스컬레이션 재시도 테스트용.
pub struct MockSineEngine {
    pub id: String,
    pub sample_rate: u32,
    pub fail_texts: std::sync::Mutex<std::collections::HashMap<String, u32>>,
    /// 이 문자열의 부분 문자열인 요청은 영구 실패(분할 재시도 조각 포함) — 격리 경로 테스트용.
    pub fail_forever: std::sync::Mutex<Vec<String>>,
    /// 마지막으로 합성 요청된 텍스트(MockEchoAsr와 공유).
    pub last_text: std::sync::Arc<std::sync::Mutex<String>>,
}

impl MockSineEngine {
    pub fn new(sample_rate: u32) -> Self {
        Self { id: "mock_sine".into(), sample_rate, fail_texts: Default::default(), fail_forever: Default::default(), last_text: Default::default() }
    }
    pub fn with_id(mut self, id: &str) -> Self {
        self.id = id.into();
        self
    }
    pub fn fail_forever(&self, text: &str) {
        self.fail_forever.lock().unwrap().push(text.to_string());
    }
    /// 해당 텍스트는 처음 `n`번 호출에서 빈 오디오(무음)를 반환해 검증 실패를 유도한다.
    pub fn fail_text_n_times(&self, text: &str, n: u32) {
        self.fail_texts.lock().unwrap().insert(text.to_string(), n);
    }
}

#[async_trait]
impl TtsEngine for MockSineEngine {
    fn model_id(&self) -> &str {
        &self.id
    }
    fn supports_cloning(&self) -> bool {
        false
    }
    async fn synthesize(&self, req: &SynthRequest) -> Result<AudioBuffer> {
        *self.last_text.lock().unwrap() = req.text.clone();
        let forever = self.fail_forever.lock().unwrap().iter().any(|k| k.contains(&req.text));
        if forever {
            return Ok(AudioBuffer { samples: vec![0.0; self.sample_rate as usize], sample_rate: self.sample_rate });
        }
        {
            let mut m = self.fail_texts.lock().unwrap();
            if let Some(n) = m.get_mut(&req.text) {
                if *n > 0 {
                    *n -= 1;
                    return Ok(AudioBuffer { samples: vec![0.0; self.sample_rate as usize], sample_rate: self.sample_rate });
                }
            }
        }
        let syl = req.text.chars().filter(|c| c.is_alphanumeric()).count().max(1);
        let secs = (syl as f32 / 5.0).clamp(0.4, 30.0);
        let hz = 180.0 + (req.seed % 7) as f32 * 20.0;
        let n = (secs * self.sample_rate as f32) as usize;
        let mut samples: Vec<f32> = (0..n)
            .map(|i| {
                let t = i as f32 / self.sample_rate as f32;
                let env = 0.55 + 0.45 * (2.0 * std::f32::consts::PI * 3.5 * t).sin();
                0.3 * env * (2.0 * std::f32::consts::PI * hz * t).sin()
            })
            .collect();
        // 말꼬리 자연 감쇠(실제 발화처럼 끝이 급단절되지 않게)
        let fade = (self.sample_rate as usize / 10).min(n / 2);
        for i in 0..fade {
            let g = i as f32 / fade as f32;
            let k = n - 1 - i;
            samples[k] *= g;
        }
        Ok(AudioBuffer { samples, sample_rate: self.sample_rate })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escalation_is_bounded_and_splits_on_third_attempt() {
        let t = "첫 번째 절을 읽고, 두 번째 절을 읽는다";
        assert_eq!(escalate_text_for_retry(t, 0), (vec![t.to_string()], 0.7));
        assert_eq!(escalate_text_for_retry(t, 1), (vec![t.to_string()], 0.45));
        let (parts, temp) = escalate_text_for_retry(t, 2);
        assert_eq!(parts.len(), 2);
        assert!(temp < 0.45);
        assert_eq!(parts.join(" ").replace(",", "").replace(" ", ""), t.replace(",", "").replace(" ", ""));
        // 어떤 시도 횟수에서도 패닉 없이 분할(무한 루프 없음)
        for a in 3..10 {
            assert!(!escalate_text_for_retry(t, a).0.is_empty());
        }
        assert_eq!(escalate_text_for_retry("", 5).0, vec![String::new()]);
    }

    fn ch(id: &str, gender: &str) -> CharacterProfile {
        CharacterProfile {
            canonical_id: id.into(), display_name: id.into(), aliases: vec![], role_type: ab_core::models::RoleType::Main,
            gender: gender.into(), age_band: "30s".into(), voice_prompt: String::new(), anchor_wav_path: String::new(),
            anchor_transcript: String::new(), anchor_embedding: None, intense_anchor_path: None, soft_anchor_path: None,
            preset_fallback: None, fixed_seed: 1,
        }
    }

    #[test]
    fn slot_mapper_is_deterministic_and_wraps() {
        let m = VoiceSlotMapper { male_presets: vec!["M1".into(), "M2".into()], female_presets: vec!["F1".into()] };
        let mut cs = vec![ch("a", "male"), ch("b", "female"), ch("c", "male"), ch("d", "male"), ch("e", "여성")];
        m.assign_presets(&mut cs);
        let got: Vec<_> = cs.iter().map(|c| c.preset_fallback.clone().unwrap()).collect();
        assert_eq!(got, ["M1", "F1", "M2", "M1", "F1"]);
        let mut again = vec![ch("a", "male"), ch("b", "female"), ch("c", "male"), ch("d", "male"), ch("e", "여성")];
        m.assign_presets(&mut again);
        assert_eq!(again.iter().map(|c| c.preset_fallback.clone().unwrap()).collect::<Vec<_>>(), got);
    }

    #[tokio::test]
    async fn mock_engine_is_loud_enough_and_scales_with_text() {
        let e = MockSineEngine::new(24_000);
        let short = e.synthesize(&req("안녕")).await.unwrap();
        let long = e.synthesize(&req("안녕하세요 오늘은 날씨가 아주 좋은 날입니다")).await.unwrap();
        assert!(long.samples.len() > short.samples.len());
        assert!(short.samples.iter().any(|s| s.abs() > 0.05));
    }

    fn req(t: &str) -> SynthRequest {
        SynthRequest { text: t.into(), lang: "ko".into(), anchor_wav_path: None, anchor_transcript: None, preset_voice: None, emotion: EmotionTag::Neutral, seed: 1, temperature: 0.7 }
    }
}

/// 혼합 엔진: `preset_voice`가 `clone:<id>`이면 클로닝 엔진(참조 음성 사용), 그 외는 기본 프리셋 엔진으로 보낸다.
/// 파이프라인은 화자별 `preset_fallback` 문자열만 요청에 실어 보내므로 `SynthRequest`를 바꾸지 않고 라우팅한다.
pub struct RoutingEngine {
    pub default: Box<dyn TtsEngine>,
    pub cloner: Box<dyn TtsEngine>,
    /// 캐릭터 ID → (참조 wav 경로, 참조 대본)
    pub refs: std::collections::HashMap<String, (String, String)>,
}

#[async_trait]
impl TtsEngine for RoutingEngine {
    fn model_id(&self) -> &str {
        "hybrid"
    }
    fn supports_cloning(&self) -> bool {
        true
    }
    async fn synthesize(&self, req: &SynthRequest) -> Result<AudioBuffer> {
        if let Some(id) = req.preset_voice.as_deref().and_then(|v| v.strip_prefix("clone:")) {
            let (wav, txt) = self.refs.get(id).ok_or_else(|| anyhow::anyhow!("클론 참조 음성 없음: {id}"))?;
            let mut r = req.clone();
            r.preset_voice = None;
            r.anchor_wav_path = Some(wav.clone());
            r.anchor_transcript = Some(txt.clone());
            return self.cloner.synthesize(&r).await;
        }
        self.default.synthesize(req).await
    }
}

#[cfg(test)]
mod routing_tests {
    use super::*;
    #[tokio::test]
    async fn clone_prefix_routes_to_cloner_with_reference() {
        let (a, b) = (MockSineEngine::new(24_000).with_id("preset"), MockSineEngine::new(24_000).with_id("cloner"));
        let (la, lb) = (a.last_text.clone(), b.last_text.clone());
        let mut refs = std::collections::HashMap::new();
        refs.insert("char_x".to_string(), ("r.wav".to_string(), "대본".to_string()));
        let e = RoutingEngine { default: Box::new(a), cloner: Box::new(b), refs };
        let mk = |v: Option<&str>| SynthRequest { text: "문장입니다".into(), lang: "ko".into(), anchor_wav_path: None, anchor_transcript: None, preset_voice: v.map(Into::into), emotion: ab_core::models::EmotionTag::Neutral, seed: 1, temperature: 0.7 };
        e.synthesize(&mk(Some("F1"))).await.unwrap();
        assert_eq!((la.lock().unwrap().clone(), lb.lock().unwrap().clone()), ("문장입니다".into(), String::new()));
        e.synthesize(&mk(Some("clone:char_x"))).await.unwrap();
        assert_eq!(lb.lock().unwrap().clone(), "문장입니다");
        assert!(e.synthesize(&mk(Some("clone:nobody"))).await.is_err());
    }
}

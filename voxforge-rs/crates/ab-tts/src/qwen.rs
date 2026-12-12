//! Qwen3-TTS 12Hz(GGUF) 엔진: `qwentts.cpp`의 `qwen-tts` CLI를 서브프로세스로 호출한다.
//! * `base` 모델 + `anchor_wav_path`/`anchor_transcript` → 제로샷 **음성 클로닝**
//! * `customvoice` 모델 + `preset_voice`(예: `sohee`) → 이름 있는 화자
//! * `voicedesign` 모델 + `instruct` → 속성 설명 기반 보이스 생성(1.7B 전용)
//!
//! 출력은 24kHz 모노 WAV. 호출마다 모델을 다시 로드하므로 느리다(상주 서버 `tts-server`는 후속 과제).

use crate::{AudioBuffer, SynthRequest, TtsEngine};
use anyhow::{bail, Result};
use async_trait::async_trait;
use std::path::PathBuf;

pub struct QwenCliEngine {
    pub bin: PathBuf,
    pub talker: PathBuf,
    pub codec: PathBuf,
    /// voicedesign 모델용 속성 지시문(예: "female, young adult, soft voice")
    pub instruct: Option<String>,
    pub id: String,
    /// 공유 라이브러리 검색 경로(LD_LIBRARY_PATH에 추가). 소스 빌드 산출물(`build/`, `build/ggml/src`)용
    pub lib_dirs: Vec<PathBuf>,
}

pub fn lang_name(code: &str) -> &'static str {
    match code {
        "ko" => "Korean",
        "en" => "English",
        "ja" => "Japanese",
        "zh" => "Chinese",
        _ => "Korean",
    }
}

impl QwenCliEngine {
    /// 낮은 온도(≤0.5)에서 Qwen3-TTS가 종료 토큰 없이 반복 생성하는 현상이 실측되었다(2048프레임까지 폭주, 무음/잡음 출력).
    /// 파이프라인의 "온도 낮춰 재시도" 에스컬레이션은 이 엔진에는 역효과이므로 하한 0.7로 고정한다.
    pub fn effective_temp(t: f32) -> f32 {
        t.max(0.7)
    }

    /// 12Hz 코드 프레임 상한: 한국어 낭독은 글자당 ≈2.4프레임. 폭주 생성(무한 반복) 방지용으로 2배+여유.
    pub fn max_frames(text: &str) -> usize {
        text.chars().count() * 5 + 40
    }

    /// 호출 제한 시간: 모델 로드 ≈90s + 글자당 3s(RTF≈6 기준 여유).
    pub fn timeout_for(text: &str) -> std::time::Duration {
        std::time::Duration::from_secs(90 + 3 * text.chars().count() as u64)
    }

    /// 테스트 가능하도록 분리된 인자 조립. `ref_txt`는 클로닝 시 참조 대본이 담긴 파일 경로.
    pub fn build_args(&self, req: &SynthRequest, out: &std::path::Path, ref_txt: Option<&std::path::Path>) -> Vec<String> {
        let mut a: Vec<String> = vec!["--model".into(), self.talker.to_string_lossy().into(), "--codec".into(), self.codec.to_string_lossy().into(), "--lang".into(), lang_name(&req.lang).into(), "--seed".into(), req.seed.to_string(), "--temp".into(), format!("{:.2}", Self::effective_temp(req.temperature)), "--max-new".into(), Self::max_frames(&req.text).to_string(), "-o".into(), out.to_string_lossy().into()];
        if let (Some(wav), Some(txt)) = (&req.anchor_wav_path, ref_txt) {
            a.extend(["--ref-wav".into(), wav.clone(), "--ref-text".into(), txt.to_string_lossy().into()]);
        } else if let Some(v) = &req.preset_voice {
            a.extend(["--speaker".into(), v.clone()]);
        } else if let Some(i) = &self.instruct {
            a.extend(["--instruct".into(), i.clone()]);
        }
        a
    }
}

#[async_trait]
impl TtsEngine for QwenCliEngine {
    fn model_id(&self) -> &str {
        &self.id
    }
    fn supports_cloning(&self) -> bool {
        self.talker.to_string_lossy().contains("-base-")
    }
    async fn synthesize(&self, req: &SynthRequest) -> Result<AudioBuffer> {
        use std::io::Write;
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("voxforge_qwen_{}_{id}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let out = dir.join("out.wav");
        let ref_txt = match (&req.anchor_wav_path, &req.anchor_transcript) {
            (Some(_), Some(t)) => {
                let p = dir.join("ref.txt");
                std::fs::write(&p, t)?;
                Some(p)
            }
            _ => None,
        };
        let args = self.build_args(req, &out, ref_txt.as_deref());
        let (bin, text) = (self.bin.clone(), req.text.clone());
        let ld = std::env::join_paths(self.lib_dirs.iter().cloned().chain(std::env::var_os("LD_LIBRARY_PATH").into_iter().flat_map(|v| std::env::split_paths(&v).collect::<Vec<_>>())))?;
        let res = tokio::task::spawn_blocking(move || -> Result<std::process::Output> {
            let limit = QwenCliEngine::timeout_for(&text);
            let mut child = { use ab_core::proc::Quiet; std::process::Command::new(bin).quiet() }.args(args).env("LD_LIBRARY_PATH", ld).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).spawn()?;
            child.stdin.take().unwrap().write_all(text.as_bytes())?;
            let t0 = std::time::Instant::now();
            loop {
                if child.try_wait()?.is_some() {
                    return Ok(child.wait_with_output()?);
                }
                if t0.elapsed() > limit {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!("qwen-tts 시간 초과({limit:?}) — 프로세스 종료");
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        })
        .await??;
        if !res.status.success() {
            let _ = std::fs::remove_dir_all(&dir);
            bail!("qwen-tts 실패: {}", String::from_utf8_lossy(&res.stderr).chars().rev().take(300).collect::<Vec<_>>().into_iter().rev().collect::<String>());
        }
        let mut rd = hound::WavReader::open(&out)?;
        let spec = rd.spec();
        let samples: Vec<f32> = match spec.sample_format {
            hound::SampleFormat::Float => rd.samples::<f32>().collect::<std::result::Result<_, _>>()?,
            hound::SampleFormat::Int => {
                let max = (1i64 << (spec.bits_per_sample - 1)) as f32;
                rd.samples::<i32>().map(|s| s.map(|v| v as f32 / max)).collect::<std::result::Result<_, _>>()?
            }
        };
        let mono: Vec<f32> = if spec.channels > 1 { samples.chunks(spec.channels as usize).map(|c| c[0]).collect() } else { samples };
        let _ = std::fs::remove_dir_all(&dir);
        if mono.is_empty() {
            bail!("qwen-tts가 빈 오디오를 반환");
        }
        Ok(AudioBuffer { samples: mono, sample_rate: spec.sample_rate })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ab_core::models::EmotionTag;
    use std::path::Path;

    fn eng(talker: &str) -> QwenCliEngine {
        QwenCliEngine { bin: "qwen-tts".into(), talker: talker.into(), codec: "c.gguf".into(), instruct: None, id: "qwen3tts".into(), lib_dirs: vec![] }
    }
    fn req() -> SynthRequest {
        SynthRequest { text: "안녕".into(), lang: "ko".into(), anchor_wav_path: None, anchor_transcript: None, preset_voice: None, emotion: EmotionTag::Neutral, seed: 7, temperature: 0.7 }
    }

    #[test]
    fn args_select_clone_speaker_or_instruct() {
        let e = eng("m-base-Q8_0.gguf");
        assert!(e.supports_cloning());
        let mut r = req();
        r.anchor_wav_path = Some("a.wav".into());
        let a = e.build_args(&r, Path::new("o.wav"), Some(Path::new("r.txt")));
        assert!(a.windows(2).any(|w| w == ["--ref-wav", "a.wav"]) && a.windows(2).any(|w| w == ["--lang", "Korean"]));
        let mut r = req();
        r.preset_voice = Some("sohee".into());
        assert!(e.build_args(&r, Path::new("o.wav"), None).windows(2).any(|w| w == ["--speaker", "sohee"]));
        let mut d = eng("m-voicedesign-Q8_0.gguf");
        d.instruct = Some("female, young".into());
        assert!(!d.supports_cloning());
        assert_eq!(QwenCliEngine::effective_temp(0.45), 0.7);
        assert_eq!(QwenCliEngine::effective_temp(0.9), 0.9);
        assert!(d.build_args(&req(), Path::new("o.wav"), None).windows(2).any(|w| w == ["--instruct", "female, young"]));
    }
}

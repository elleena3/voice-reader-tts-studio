//! Supertonic-3 ONNX 백엔드(실제 합성). 파이프라인: 유니코드 인덱싱 → duration_predictor → text_encoder →
//! vector_estimator(flow-matching, N스텝) → vocoder. 공식 SDK(`supertonic` 1.3.x, core.py)의 추론 절차를 포팅했다.
//! Supertonic-3는 한국어(`ko`)를 포함한 31개 언어를 지원한다(모델 카드 확인).
//! 클로닝은 지원하지 않는다: 프리셋 보이스 스타일(`F1..F5`, `M1..M5` JSON)만 사용한다.

use crate::{AudioBuffer, SynthRequest, TtsEngine};
use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use ort::session::Session;
use ort::value::Tensor;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

pub struct Style {
    ttl: (Vec<i64>, Vec<f32>),
    dp: (Vec<i64>, Vec<f32>),
}

struct Inner {
    dp: Mutex<Session>,
    enc: Mutex<Session>,
    est: Mutex<Session>,
    voc: Mutex<Session>,
    indexer: Vec<i64>,
    sample_rate: u32,
    base_chunk: usize,
    compress: usize,
    ldim: usize,
    styles: HashMap<String, Arc<Style>>,
    steps: usize,
}

pub struct SupertonicEngine {
    inner: Arc<Inner>,
    id: String,
    default_voice: String,
}

impl SupertonicEngine {
    /// `preset_voice`가 없는 요청에 쓸 보이스(기본 F1).
    pub fn with_default_voice(mut self, v: &str) -> Result<Self> {
        if !self.inner.styles.contains_key(v) {
            bail!("알 수 없는 보이스 '{v}' (사용 가능: {:?})", self.voices());
        }
        self.default_voice = v.into();
        Ok(self)
    }
}

static ENV: std::sync::OnceLock<ort::environment::Environment> = std::sync::OnceLock::new();

/// ONNX Runtime 공유 라이브러리 로드(프로세스당 1회). `path`가 없으면 `ORT_DYLIB_PATH`를 사용한다.
pub fn init_runtime(path: Option<&Path>) -> Result<()> {
    if ENV.get().is_some() {
        return Ok(());
    }
    let builder = match path {
        Some(p) => ort::init_from(p).map_err(|e| anyhow!("ONNX Runtime 로드 실패({}): {e}", p.display()))?,
        None => ort::init(),
    };
    let env = builder.with_name("voxforge").build().map_err(|e| anyhow!("ONNX Runtime 초기화 실패: {e}"))?;
    let _ = ENV.set(env);
    Ok(())
}

pub fn env() -> Result<&'static ort::environment::Environment> {
    ENV.get().ok_or_else(|| anyhow!("init_runtime()을 먼저 호출해야 합니다"))
}

pub fn session(path: &Path, threads: usize) -> Result<Session> {
    Session::builder(env()?)
        .map_err(|e| anyhow!("{e}"))?
        .with_intra_threads(threads)
        .map_err(|e| anyhow!("{e}"))?
        .commit_from_file(path)
        .map_err(|e| anyhow!("{} 로드 실패: {e}", path.display()))
}

pub fn load_style(path: &Path) -> Result<Style> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let part = |k: &str| -> Result<(Vec<i64>, Vec<f32>)> {
        let dims: Vec<i64> = v[k]["dims"].as_array().ok_or_else(|| anyhow!("{k}.dims 없음"))?.iter().filter_map(|x| x.as_i64()).collect();
        let mut data = Vec::new();
        fn flat(x: &serde_json::Value, out: &mut Vec<f32>) {
            match x {
                serde_json::Value::Array(a) => a.iter().for_each(|y| flat(y, out)),
                serde_json::Value::Number(n) => out.push(n.as_f64().unwrap_or(0.0) as f32),
                _ => {}
            }
        }
        flat(&v[k]["data"], &mut data);
        if data.len() as i64 != dims.iter().product::<i64>() {
            bail!("{k}: dims와 데이터 길이 불일치");
        }
        Ok((dims, data))
    };
    Ok(Style { ttl: part("style_ttl")?, dp: part("style_dp")? })
}

impl SupertonicEngine {
    /// `dir`: `onnx/{duration_predictor,text_encoder,vector_estimator,vocoder}.onnx`, `onnx/{tts,unicode_indexer}.json`, `voice_styles/*.json`
    pub fn load(dir: &Path, threads: usize, steps: usize) -> Result<Self> {
        let cfg: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("onnx/tts.json"))?)?;
        let indexer: Vec<i64> = serde_json::from_str::<Vec<i64>>(&std::fs::read_to_string(dir.join("onnx/unicode_indexer.json"))?)?;
        let mut styles = HashMap::new();
        for e in std::fs::read_dir(dir.join("voice_styles"))? {
            let p = e?.path();
            if p.extension().and_then(|x| x.to_str()) == Some("json") {
                let name = p.file_stem().unwrap().to_string_lossy().to_string();
                styles.insert(name, Arc::new(load_style(&p)?));
            }
        }
        if styles.is_empty() {
            bail!("voice_styles/*.json 없음");
        }
        let inner = Inner {
            dp: Mutex::new(session(&dir.join("onnx/duration_predictor.onnx"), threads)?),
            enc: Mutex::new(session(&dir.join("onnx/text_encoder.onnx"), threads)?),
            est: Mutex::new(session(&dir.join("onnx/vector_estimator.onnx"), threads)?),
            voc: Mutex::new(session(&dir.join("onnx/vocoder.onnx"), threads)?),
            indexer,
            sample_rate: cfg["ae"]["sample_rate"].as_u64().context("ae.sample_rate")? as u32,
            base_chunk: cfg["ae"]["base_chunk_size"].as_u64().context("ae.base_chunk_size")? as usize,
            compress: cfg["ttl"]["chunk_compress_factor"].as_u64().context("ttl.chunk_compress_factor")? as usize,
            ldim: cfg["ttl"]["latent_dim"].as_u64().context("ttl.latent_dim")? as usize,
            styles,
            steps,
        };
        Ok(Self { inner: Arc::new(inner), id: "supertonic3".into(), default_voice: "F1".into() })
    }

    pub fn voices(&self) -> Vec<String> {
        let mut v: Vec<_> = self.inner.styles.keys().cloned().collect();
        v.sort();
        v
    }
}

fn e<T: std::fmt::Display>(x: T) -> anyhow::Error {
    anyhow!("{x}")
}

/// 공식 SDK `_preprocess_text`의 핵심만 이식(NFKD는 한국어 자모 분해를 일으키므로 인덱서 테이블이 처리하는 범위만 사용):
/// 기호 정규화, 공백 정리, 종결부호 보정, `<lang>…</lang>` 토큰.
/// 한글 음절 → 조합형 자모(NFKD의 한글 부분, 알고리즘 분해). 인덱서는 이 자모 코드포인트 기준이다.
pub fn decompose_hangul(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        let u = c as u32;
        if (0xAC00..=0xD7A3).contains(&u) {
            let i = u - 0xAC00;
            out.push(char::from_u32(0x1100 + i / 588).unwrap());
            out.push(char::from_u32(0x1161 + (i % 588) / 28).unwrap());
            if !i.is_multiple_of(28) {
                out.push(char::from_u32(0x11A7 + i % 28).unwrap());
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn preprocess(text: &str, lang: &str) -> String {
    let mut t = decompose_hangul(text);
    for (a, b) in [("\u{2013}", "-"), ("\u{2014}", "-"), ("\u{201c}", "\""), ("\u{201d}", "\""), ("\u{2018}", "'"), ("\u{2019}", "'"), ("_", " "), ("[", " "), ("]", " "), ("|", " "), ("/", " ")] {
        t = t.replace(a, b);
    }
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let t = t.replace(" ,", ",").replace(" .", ".").replace(" !", "!").replace(" ?", "?");
    let ends = t.chars().last().is_some_and(|c| ".!?;:,'\")]}…。」』】〉》›»".contains(c));
    let t = if ends { t } else { format!("{t}.") };
    format!("<{lang}>{t}</{lang}>")
}

struct Rng(u64);
impl Rng {
    fn next_f32(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32 + 1.0) / 16_777_217.0
    }
    fn normal(&mut self) -> f32 {
        let (u1, u2) = (self.next_f32(), self.next_f32());
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f32::consts::PI * u2).cos()
    }
}

impl Inner {
    fn synth(&self, text: &str, lang: &str, voice: &str, speed: f32, seed: u64) -> Result<AudioBuffer> {
        let style = self.styles.get(voice).ok_or_else(|| anyhow!("알 수 없는 보이스 '{voice}'"))?;
        let pre = preprocess(text, lang);
        let ids: Vec<i64> = pre.chars().map(|c| self.indexer.get(c as usize).copied().unwrap_or(-1)).collect();
        if let Some(bad) = pre.chars().zip(&ids).find(|(_, &i)| i < 0).map(|(c, _)| c) {
            bail!("모델이 지원하지 않는 문자 '{bad}'");
        }
        let n = ids.len();
        let mask = vec![1f32; n];
        let ids_t = || Tensor::from_array(([1usize, n], ids.clone())).map_err(e);
        let mask_t = || Tensor::from_array(([1usize, 1, n], mask.clone())).map_err(e);
        let sty = |s: &(Vec<i64>, Vec<f32>)| Tensor::from_array((s.0.iter().map(|&d| d as usize).collect::<Vec<_>>(), s.1.clone())).map_err(e);

        let dur: f32 = {
            let mut dp = self.dp.lock().unwrap();
            let out = dp.run(ort::inputs! {"text_ids" => ids_t()?, "style_dp" => sty(&style.dp)?, "text_mask" => mask_t()?}).map_err(e)?;
            let (_, d) = out[0].try_extract_tensor::<f32>().map_err(e)?;
            d[0] / speed
        };
        let (emb_shape, emb): (Vec<usize>, Vec<f32>) = {
            let mut enc = self.enc.lock().unwrap();
            let out = enc.run(ort::inputs! {"text_ids" => ids_t()?, "style_ttl" => sty(&style.ttl)?, "text_mask" => mask_t()?}).map_err(e)?;
            let (sh, d) = out[0].try_extract_tensor::<f32>().map_err(e)?;
            (sh.iter().map(|&x| x as usize).collect(), d.to_vec())
        };
        let chunk = self.base_chunk * self.compress;
        let wav_len = (dur * self.sample_rate as f32) as usize;
        let lat_len = wav_len.div_ceil(chunk).max(1);
        let lat_dim = self.ldim * self.compress;
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let lat_valid = wav_len.div_ceil(chunk).max(1);
        let lmask: Vec<f32> = (0..lat_len).map(|i| if i < lat_valid { 1.0 } else { 0.0 }).collect();
        let mut xt: Vec<f32> = (0..lat_dim * lat_len).map(|i| rng.normal() * lmask[i % lat_len]).collect();
        let total = vec![self.steps as f32];
        for step in 0..self.steps {
            let mut est = self.est.lock().unwrap();
            let out = est
                .run(ort::inputs! {
                    "noisy_latent" => Tensor::from_array(([1usize, lat_dim, lat_len], xt.clone())).map_err(e)?,
                    "text_emb" => Tensor::from_array((emb_shape.clone(), emb.clone())).map_err(e)?,
                    "style_ttl" => sty(&style.ttl)?,
                    "text_mask" => mask_t()?,
                    "latent_mask" => Tensor::from_array(([1usize, 1, lat_len], lmask.clone())).map_err(e)?,
                    "current_step" => Tensor::from_array(([1usize], vec![step as f32])).map_err(e)?,
                    "total_step" => Tensor::from_array(([1usize], total.clone())).map_err(e)?,
                })
                .map_err(e)?;
            let (_, d) = out[0].try_extract_tensor::<f32>().map_err(e)?;
            xt = d.to_vec();
        }
        let mut voc = self.voc.lock().unwrap();
        let out = voc.run(ort::inputs! {"latent" => Tensor::from_array(([1usize, lat_dim, lat_len], xt)).map_err(e)?}).map_err(e)?;
        let (_, w) = out[0].try_extract_tensor::<f32>().map_err(e)?;
        let keep = wav_len.min(w.len());
        Ok(AudioBuffer { samples: w[..keep].to_vec(), sample_rate: self.sample_rate })
    }
}

#[async_trait]
impl TtsEngine for SupertonicEngine {
    fn model_id(&self) -> &str {
        &self.id
    }
    fn supports_cloning(&self) -> bool {
        false
    }
    async fn synthesize(&self, req: &SynthRequest) -> Result<AudioBuffer> {
        let inner = self.inner.clone();
        let (text, lang, seed) = (req.text.clone(), req.lang.clone(), req.seed);
        let voice = req.preset_voice.clone().unwrap_or_else(|| self.default_voice.clone());
        // temperature 필드는 이 모델에 의미가 없다: 속도로 재해석하지 않고 기본 1.05 사용.
        tokio::task::spawn_blocking(move || inner.synth(&text, &lang, &voice, 1.05, seed)).await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preprocess_adds_lang_tokens_and_period() {
        assert_eq!(preprocess("끝났다!", "ko"), "<ko>\u{1101}\u{1173}\u{11c0}\u{1102}\u{1161}\u{11bb}\u{1103}\u{1161}!</ko>");
        assert_eq!(decompose_hangul("한"), "\u{1112}\u{1161}\u{11ab}");
        assert!(preprocess("가  나", "ko").contains(" "));
    }
}

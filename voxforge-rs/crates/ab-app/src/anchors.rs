//! 프리셋 엔진용 보이스 앵커: 화자마다 고정 문장을 합성해 임베딩을 DB에 저장하고, 빌드 시 음색 이탈 검증에 사용한다.
//! 같은 프리셋을 공유하는 화자(엑스트라 풀 등)는 앵커 간 유사도가 같아 Voice Drift가 오탈락하므로
//! **보이스가 고유한 화자에게만** 앵커를 만든다.

use crate::pipeline::db_path;
use ab_audio::resample::resample_mono;
use ab_audio::wav::write_wav_f32;
use ab_audio::VERIFIER_SR;
use ab_core::db::DbHandle;
use ab_core::models::EmotionTag;
use ab_tts::{SynthRequest, TtsEngine};
use ab_verifier::SpeakerEmbedder;
use anyhow::Result;
use std::collections::HashMap;
use std::path::Path;

pub const ANCHOR_TEXT: &str = "이것은 목소리 기준을 만들기 위한 문장입니다.";

/// 반환: 앵커를 만든 화자 수.
pub async fn create_preset_anchors(project: &Path, engine: &dyn TtsEngine, embedder: &dyn SpeakerEmbedder) -> Result<usize> {
    let db = DbHandle::open(&db_path(project))?;
    let chars = db.list_characters().await?;
    let mut by_voice: HashMap<String, usize> = HashMap::new();
    for c in &chars {
        if let Some(v) = &c.preset_fallback {
            *by_voice.entry(v.clone()).or_default() += 1;
        }
    }
    std::fs::create_dir_all(project.join("anchors"))?;
    let mut n = 0;
    for mut c in chars {
        let Some(v) = c.preset_fallback.clone() else { continue };
        if v.starts_with("clone:") || by_voice[&v] != 1 {
            continue;
        }
        let r = engine
            .synthesize(&SynthRequest { text: ANCHOR_TEXT.into(), lang: "ko".into(), anchor_wav_path: None, anchor_transcript: None, preset_voice: Some(v), emotion: EmotionTag::Neutral, seed: c.fixed_seed.max(1), temperature: 0.7 })
            .await?;
        let wav = project.join("anchors").join(format!("{}.wav", c.canonical_id));
        write_wav_f32(&wav, &r.samples, r.sample_rate)?;
        let pcm = resample_mono(&r.samples, r.sample_rate, VERIFIER_SR)?;
        c.anchor_embedding = Some(embedder.extract_embedding(&pcm).await?);
        c.anchor_wav_path = wav.to_string_lossy().into();
        c.anchor_transcript = ANCHOR_TEXT.into();
        db.upsert_character(c).await?;
        n += 1;
    }
    Ok(n)
}

pub async fn load_anchors(project: &Path) -> Result<HashMap<String, Vec<f32>>> {
    let db = DbHandle::open(&db_path(project))?;
    Ok(db.list_characters().await?.into_iter().filter_map(|c| c.anchor_embedding.map(|e| (c.canonical_id, e))).collect())
}

/// 사용자가 제공한 참조 음성으로 캐릭터를 **클로닝 화자**로 지정: 24kHz 모노로 `refs/`에 복사, 임베딩을 앵커로 저장,
/// `preset_fallback = "clone:<id>"`로 라우팅 표시. 참조 대본은 참조 음성의 실제 발화 내용이어야 한다.
pub async fn set_voice_ref(project: &Path, character: &str, wav: &Path, transcript: &str, embedder: &dyn SpeakerEmbedder) -> Result<()> {
    use ab_audio::wav::read_wav_mono_f32;
    let db = DbHandle::open(&db_path(project))?;
    let mut c = db.list_characters().await?.into_iter().find(|c| c.canonical_id == character).ok_or_else(|| anyhow::anyhow!("알 수 없는 캐릭터: {character}"))?;
    let (pcm, sr) = read_wav_mono_f32(wav)?;
    if (pcm.len() as f32 / sr as f32) < 3.0 {
        anyhow::bail!("참조 음성이 너무 짧습니다(3초 이상 권장, 현재 {:.1}s)", pcm.len() as f32 / sr as f32);
    }
    let p24 = resample_mono(&pcm, sr, 24_000)?;
    std::fs::create_dir_all(project.join("refs"))?;
    let out = project.join("refs").join(format!("{character}.wav"));
    write_wav_f32(&out, &p24, 24_000)?;
    c.anchor_embedding = Some(embedder.extract_embedding(&resample_mono(&pcm, sr, VERIFIER_SR)?).await?);
    c.anchor_wav_path = out.to_string_lossy().into();
    c.anchor_transcript = transcript.into();
    c.preset_fallback = Some(format!("clone:{character}"));
    db.upsert_character(c).await?;
    Ok(())
}

/// 클로닝 화자 → (참조 wav, 대본) 맵(RoutingEngine용).
pub async fn load_clone_refs(project: &Path) -> Result<HashMap<String, (String, String)>> {
    let db = DbHandle::open(&db_path(project))?;
    Ok(db.list_characters().await?.into_iter().filter(|c| c.preset_fallback.as_deref().is_some_and(|v| v.starts_with("clone:"))).map(|c| (c.canonical_id, (c.anchor_wav_path, c.anchor_transcript))).collect())
}

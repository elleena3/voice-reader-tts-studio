//! 스튜디오 기능: 챕터 합본(파형/타임라인), 문장 단위 편집·재합성, 받아쓰기 비교, MP3 내보내기.
use crate::pipeline::{db_path, synth_and_verify};
use ab_audio::resample::resample_mono;
use ab_audio::wav::{read_wav_mono_f32, write_wav_f32};
use ab_audio::{apply_emotion_gain, generate_comfort_noise, INTERNAL_SR, VERIFIER_SR};
use ab_core::db::{ChunkEdit, ChunkRow, DbHandle};
use ab_core::models::{ChunkStatus, MathVerbosity};
use ab_parser::{build_triple_text, compute_chunk_hash};
use ab_tts::TtsEngine;
use ab_verifier::{AsrEngine, CascadeVerifier, VerificationVerdict};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;

// ------------------------------------------------------------------ 타임라인 / 파형
#[derive(Debug, Clone, Serialize)]
pub struct TlItem {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    pub speaker: String,
    pub status: String,
    pub cer: Option<f64>,
    pub pause_ms: u32,
    pub has_audio: bool,
}

/// 한 챕터의 합본 PCM(내보내기와 같은 방식: 문장 + 문장 뒤 쉼)과 문장별 위치.
pub fn build_chapter(rows: &[&ChunkRow], chapter_idx: u32) -> Result<(Vec<f32>, Vec<TlItem>)> {
    let mut pcm: Vec<f32> = Vec::new();
    let mut items = Vec::new();
    for r in rows {
        let start = pcm.len() as u64 * 1000 / INTERNAL_SR as u64;
        let mut has_audio = false;
        if let Some(p) = r.wav_path.as_deref().filter(|p| Path::new(p).exists()) {
            let (s, sr) = read_wav_mono_f32(Path::new(p))?;
            anyhow::ensure!(sr == INTERNAL_SR, "내부 샘플레이트 불일치: {sr}");
            pcm.extend(&s);
            has_audio = true;
        }
        let end = pcm.len() as u64 * 1000 / INTERNAL_SR as u64;
        if has_audio {
            pcm.extend(generate_comfort_noise(r.pause_after_ms, INTERNAL_SR, 0xAB + chapter_idx as u64));
        }
        items.push(TlItem {
            id: r.chunk_id.clone(), start_ms: start, end_ms: end, text: r.display_text.clone(), speaker: r.speaker_id.clone(),
            status: format!("{:?}", r.status), cer: r.last_cer, pause_ms: r.pause_after_ms, has_audio,
        });
    }
    Ok((pcm, items))
}

/// 파형 그리기용 구간별 최대 진폭(0..1).
pub fn peaks(pcm: &[f32], n: usize) -> Vec<f32> {
    if pcm.is_empty() || n == 0 { return vec![]; }
    let step = pcm.len().div_ceil(n);
    pcm.chunks(step).map(|c| c.iter().fold(0.0f32, |m, v| m.max(v.abs())).min(1.0)).collect()
}

pub fn wav16_bytes(pcm: &[f32], sr: u32) -> Result<Vec<u8>> {
    let mut cur = std::io::Cursor::new(Vec::new());
    let spec = hound::WavSpec { channels: 1, sample_rate: sr, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::new(&mut cur, spec)?;
    for s in pcm { w.write_sample((s.clamp(-1.0, 1.0) * 32767.0) as i16)?; }
    w.finalize()?;
    Ok(cur.into_inner())
}

pub fn group_by_chapter(rows: &[ChunkRow]) -> BTreeMap<u32, Vec<&ChunkRow>> {
    let mut m: BTreeMap<u32, Vec<&ChunkRow>> = BTreeMap::new();
    for r in rows { m.entry(r.chapter_idx).or_default().push(r); }
    for v in m.values_mut() { v.sort_by_key(|r| r.seq_idx); }
    m
}

// ------------------------------------------------------------------ 글자 비교(기대 문장 vs 받아쓴 문장)
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DiffOp { pub op: &'static str, pub text: String } // eq | del(기대에만 있음=빠짐) | ins(들린 것에만 있음=다르게 읽음)

fn keep_char(c: char) -> bool { c.is_alphanumeric() }

/// 공백/문장부호를 무시하고 글자 단위로 정렬(LCS)한다. 화면에 "여기가 달라요"를 칠하는 용도.
pub fn char_diff(expected: &str, heard: &str) -> Vec<DiffOp> {
    let a: Vec<char> = expected.chars().filter(|c| keep_char(*c)).collect();
    let b: Vec<char> = heard.chars().filter(|c| keep_char(*c)).collect();
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] { dp[i + 1][j + 1] + 1 } else { dp[i + 1][j].max(dp[i][j + 1]) };
        }
    }
    let mut ops: Vec<DiffOp> = Vec::new();
    let push = |ops: &mut Vec<DiffOp>, op: &'static str, c: char| match ops.last_mut() {
        Some(l) if l.op == op => l.text.push(c),
        _ => ops.push(DiffOp { op, text: c.to_string() }),
    };
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] { push(&mut ops, "eq", a[i]); i += 1; j += 1; }
        else if dp[i + 1][j] >= dp[i][j + 1] { push(&mut ops, "del", a[i]); i += 1; }
        else { push(&mut ops, "ins", b[j]); j += 1; }
    }
    while i < n { push(&mut ops, "del", a[i]); i += 1; }
    while j < m { push(&mut ops, "ins", b[j]); j += 1; }
    ops
}

/// 이 문장의 소리를 받아쓰기 엔진으로 다시 들어 본다.
pub async fn listen_chunk(asr: &dyn AsrEngine, row: &ChunkRow) -> Result<(String, Vec<DiffOp>)> {
    let p = row.wav_path.as_deref().context("아직 소리가 없습니다")?;
    let (pcm, sr) = read_wav_mono_f32(Path::new(p))?;
    let s16 = resample_mono(&pcm, sr, VERIFIER_SR)?;
    let out = asr.transcribe_verbatim(&s16, &row.lang, false).await?;
    let heard = ab_math::normalize_math_for_verification(&out.text);
    let ops = char_diff(&row.verify_ref_text, &heard);
    Ok((heard, ops))
}

// ------------------------------------------------------------------ 소리 다듬기
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Polish {
    #[serde(default)] pub gain_db: f32,
    #[serde(default = "one")] pub speed: f32,
    #[serde(default)] pub trim: bool,
}
fn one() -> f32 { 1.0 }
impl Default for Polish { fn default() -> Self { Self { gain_db: 0.0, speed: 1.0, trim: false } } }

pub fn trim_silence(pcm: &[f32], sr: u32, threshold_db: f32, keep_ms: u32) -> Vec<f32> {
    let th = 10f32.powf(threshold_db / 20.0);
    let Some(first) = pcm.iter().position(|v| v.abs() > th) else { return pcm.to_vec() };
    let last = pcm.iter().rposition(|v| v.abs() > th).unwrap_or(first);
    let keep = (sr as u64 * keep_ms as u64 / 1000) as usize;
    pcm[first.saturating_sub(keep)..(last + keep).min(pcm.len() - 1) + 1].to_vec()
}

fn atempo(pcm: &[f32], sr: u32, speed: f32) -> Result<Vec<f32>> {
    let tmp = std::env::temp_dir().join(format!("vf-tempo-{}-{}", std::process::id(), pcm.len()));
    std::fs::create_dir_all(&tmp)?;
    let (i, o) = (tmp.join("in.wav"), tmp.join("out.wav"));
    write_wav_f32(&i, pcm, sr)?;
    let st = { use ab_core::proc::Quiet; Command::new("ffmpeg").quiet() }.args(["-y", "-v", "error", "-i"]).arg(&i).args(["-filter:a", &format!("atempo={speed:.3}")]).arg(&o).status().context("ffmpeg 실행 실패")?;
    anyhow::ensure!(st.success(), "속도 변경 실패(ffmpeg)");
    let (out, osr) = read_wav_mono_f32(&o)?;
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(if osr == sr { out } else { resample_mono(&out, osr, sr)? })
}

pub fn polish_pcm(orig: &[f32], p: Polish) -> Result<Vec<f32>> {
    let mut v = orig.to_vec();
    if p.trim { v = trim_silence(&v, INTERNAL_SR, -45.0, 40); }
    if (p.speed - 1.0).abs() > 0.01 { v = atempo(&v, INTERNAL_SR, p.speed.clamp(0.5, 2.0))?; }
    let g = 10f32.powf(p.gain_db.clamp(-24.0, 24.0) / 20.0);
    for s in v.iter_mut() { *s = (*s * g).clamp(-1.0, 1.0); }
    Ok(v)
}

// ------------------------------------------------------------------ 편집(다시 만들기)
#[derive(Debug, Clone, Deserialize, Default)]
pub struct EditSpec {
    pub ids: Vec<String>,
    pub text: Option<String>,        // 한 문장만 선택했을 때
    pub voice: Option<String>,       // 이 문장만 다른 목소리
    pub speaker: Option<String>,     // 말하는 사람 바꾸기
    pub seed: Option<u64>,
    pub pause_ms: Option<u32>,
    #[serde(default)] pub gain_db: f32,
    #[serde(default = "one")] pub speed: f32,
    #[serde(default)] pub trim: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct EditResult { pub id: String, pub status: String, pub cer: Option<f32>, pub note: String }

pub fn orig_path(project: &Path, id: &str) -> PathBuf { project.join("audio").join(format!("{id}.orig.wav")) }

fn polish_store(project: &Path) -> HashMap<String, Polish> {
    std::fs::read_to_string(project.join("polish.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub async fn apply_edit(
    project: &Path, engine: &dyn TtsEngine, verifier: &CascadeVerifier, voices_default: &HashMap<String, String>,
    spec: &EditSpec, mut progress: impl FnMut(usize, usize),
) -> Result<Vec<EditResult>> {
    anyhow::ensure!(!spec.ids.is_empty(), "고른 문장이 없습니다");
    anyhow::ensure!(spec.text.is_none() || spec.ids.len() == 1, "글 바꾸기는 문장 하나씩만 할 수 있습니다");
    let db = DbHandle::open(&db_path(project))?;
    let all = db.list_chunks(vec![]).await?;
    let mut store = polish_store(project);
    let mut out = Vec::new();
    let polish = Polish { gain_db: spec.gain_db, speed: spec.speed, trim: spec.trim };
    for (n, id) in spec.ids.iter().enumerate() {
        progress(n, spec.ids.len());
        let mut row = all.iter().find(|r| &r.chunk_id == id).cloned().with_context(|| format!("없는 문장: {id}"))?;
        let mut edit = ChunkEdit::default();
        let text_changed = spec.text.as_ref().is_some_and(|t| t.trim() != row.display_text);
        if let Some(sp) = spec.speaker.as_ref().filter(|s| **s != row.speaker_id) {
            edit.speaker_id = Some(sp.clone());
            row.speaker_id = sp.clone();
        }
        if text_changed {
            let t = build_triple_text(spec.text.as_ref().unwrap().trim(), MathVerbosity::Natural);
            row.display_text = t.display_text.clone();
            row.tts_input_text = t.tts_input_text.clone();
            row.verify_ref_text = t.verify_ref_text.clone();
            edit.display_text = Some(t.display_text);
            edit.tts_input_text = Some(t.tts_input_text);
            edit.verify_ref_text = Some(t.verify_ref_text);
        }
        if let Some(p) = spec.pause_ms { edit.pause_after_ms = Some(p.min(5000)); }
        // 소리가 아직 없는 문장은 글/화자만 바꾸고 합성은 "소리 만들기"에 맡긴다.
        let has_audio = row.wav_path.as_deref().is_some_and(|p| Path::new(p).exists());
        let resynth = text_changed || spec.voice.is_some() || spec.seed.is_some() || (spec.speaker.is_some() && has_audio);
        if text_changed && !has_audio { /* 글만 바뀜: 아래 합성 경로에서 새 소리를 만든다 */ }
        let (mut status, mut cer, mut note) = (None, None, String::new());
        if resynth {
            let mut voices = voices_default.clone();
            if let Some(v) = &spec.voice { voices.insert(row.speaker_id.clone(), v.clone()); }
            let mut retries = 0usize;
            let (mut pcm, verdict, _) = synth_and_verify(&row, engine, verifier, &HashMap::new(), &voices, &mut retries, spec.seed.unwrap_or(1000)).await?;
            apply_emotion_gain(&mut pcm, ab_parser::llm_analyzer::parse_emotion(&row.emotion));
            write_wav_f32(&orig_path(project, id), &pcm, INTERNAL_SR)?;
            match verdict {
                VerificationVerdict::Pass { cer: c, .. } => { status = Some(ChunkStatus::Passed); cer = Some(c); }
                VerificationVerdict::Warning { cer: c, reason, .. } => { status = Some(ChunkStatus::Warning); cer = Some(c); note = reason; }
                VerificationVerdict::Fail { cer: c, reason, .. } => { status = Some(ChunkStatus::NeedsManualFix); cer = c; note = reason; }
            }
        } else if !orig_path(project, id).exists() {
            if let Some(p) = &row.wav_path { std::fs::copy(p, orig_path(project, id))?; }
        }
        // 다듬기(음량/속도/앞뒤 무음)는 항상 원본에서 다시 계산한다 → 여러 번 눌러도 쌓이지 않는다.
        let o = orig_path(project, id);
        if o.exists() {
            let (orig, _) = read_wav_mono_f32(&o)?;
            let pol = if resynth && spec.gain_db == 0.0 && spec.speed == 1.0 && !spec.trim { store.get(id).copied().unwrap_or_default() } else { polish };
            let fin = polish_pcm(&orig, pol)?;
            let wav = project.join("audio").join(format!("{id}.wav"));
            write_wav_f32(&wav, &fin, INTERNAL_SR)?;
            store.insert(id.clone(), pol);
            edit.content_hash = Some(compute_chunk_hash(&row.speaker_id, ab_parser::llm_analyzer::parse_emotion(&row.emotion), &format!("{}|{}|{:?}|{}", row.tts_input_text, spec.voice.clone().unwrap_or_default(), pol.gain_db.to_bits(), pol.speed)));
            db.update_chunk_verification(id.clone(), status.unwrap_or(row.status), row.retry_count, cer.or(row.last_cer.map(|c| c as f32)), None, Some(wav.to_string_lossy().into()), None).await?;
        }
        db.edit_chunk(id.clone(), edit).await?;
        out.push(EditResult { id: id.clone(), status: format!("{:?}", status.unwrap_or(row.status)), cer, note });
    }
    std::fs::write(project.join("polish.json"), serde_json::to_string_pretty(&store)?)?;
    progress(spec.ids.len(), spec.ids.len());
    Ok(out)
}

/// 사람이 들어 보고 "이대로 좋아요"로 확정(경고/실패 → 통과). 내보내기 막힘을 푸는 정식 경로.
pub async fn accept_chunks(project: &Path, ids: &[String]) -> Result<usize> {
    let db = DbHandle::open(&db_path(project))?;
    let mut n = 0;
    for id in ids {
        let Some((st, rc)) = db.chunk_status(id.clone()).await? else { continue };
        if matches!(st, ChunkStatus::Warning | ChunkStatus::NeedsManualFix | ChunkStatus::AmbiguousSpeaker) {
            db.update_chunk_verification(id.clone(), ChunkStatus::Passed, rc, None, None, None, None).await?;
            n += 1;
        }
    }
    Ok(n)
}

/// "누가 말하는지 모름" 상태의 문장을 만들기 대기로 돌린다(사람이 정했거나, 모르는 채로 그냥 읽기로 했을 때).
pub async fn release_ambiguous(project: &Path, only: Option<&[String]>) -> Result<usize> {
    let db = DbHandle::open(&db_path(project))?;
    let mut n = 0;
    for id in db.chunk_ids_by_status(ChunkStatus::AmbiguousSpeaker).await? {
        if only.is_some_and(|o| !o.contains(&id)) { continue; }
        db.update_chunk_verification(id, ChunkStatus::Pending, 0, None, None, None, None).await?;
        n += 1;
    }
    Ok(n)
}

/// 실패(수동 확인 필요) 문장을 "대기"로 되돌려 다시 변환할 수 있게 한다.
pub async fn requeue_failed(project: &Path) -> Result<usize> {
    let db = DbHandle::open(&db_path(project))?;
    let ids = db.chunk_ids_by_status(ChunkStatus::NeedsManualFix).await?;
    for id in &ids { db.update_chunk_verification(id.clone(), ChunkStatus::Pending, 0, None, None, None, None).await?; }
    Ok(ids.len())
}

// ------------------------------------------------------------------ MP3
#[derive(Debug, Clone, Deserialize)]
pub struct Mp3Opts {
    #[serde(default = "d_br")] pub bitrate_kbps: u32,
    #[serde(default = "d_lufs")] pub lufs: f32,
    #[serde(default)] pub per_chapter: bool,
}
fn d_br() -> u32 { 128 }
fn d_lufs() -> f32 { -18.0 }
impl Default for Mp3Opts { fn default() -> Self { Self { bitrate_kbps: 128, lufs: -18.0, per_chapter: false } } }

fn encode_mp3(pcm: &[f32], out: &Path, title: &str, o: &Mp3Opts) -> Result<()> {
    let tmp = out.with_extension("tmp.wav");
    write_wav_f32(&tmp, pcm, INTERNAL_SR)?;
    let st = { use ab_core::proc::Quiet; Command::new("ffmpeg").quiet() }.args(["-y", "-v", "error", "-i"]).arg(&tmp)
        .args(["-af", &format!("loudnorm=I={}:TP=-1.5:LRA=11", o.lufs.clamp(-30.0, -10.0)), "-ar", "44100", "-ac", "1", "-codec:a", "libmp3lame", "-b:a", &format!("{}k", o.bitrate_kbps.clamp(48, 320)), "-metadata", &format!("title={title}")])
        .arg(out).status().context("ffmpeg 실행 실패")?;
    let _ = std::fs::remove_file(&tmp);
    anyhow::ensure!(st.success(), "MP3 만들기 실패(ffmpeg)");
    Ok(())
}

/// 모든 문장이 통과/경고일 때만 만든다(실패·대기 문장이 있으면 어느 문장인지 알려 주고 중단).
pub async fn export_mp3(project: &Path, title: &str, o: &Mp3Opts) -> Result<Vec<PathBuf>> {
    let db = DbHandle::open(&db_path(project))?;
    let rows = db.list_chunks(vec![]).await?;
    anyhow::ensure!(!rows.is_empty(), "문장이 없습니다");
    let blocked: Vec<&ChunkRow> = rows.iter().filter(|r| !matches!(r.status, ChunkStatus::Passed | ChunkStatus::Warning)).collect();
    if let Some(b) = blocked.first() {
        bail!("아직 끝나지 않은 문장이 {}개 있습니다. 예: “{}” — 4단계에서 확인하거나 [이대로 좋아요]를 누르세요", blocked.len(), b.display_text.chars().take(24).collect::<String>());
    }
    let chapters = group_by_chapter(&rows);
    let mut all: Vec<f32> = Vec::new();
    let mut outs = Vec::new();
    let dir = project.join("mp3");
    if o.per_chapter { std::fs::create_dir_all(&dir)?; }
    for (idx, crows) in &chapters {
        let (pcm, _) = build_chapter(crows, *idx)?;
        if o.per_chapter {
            let p = dir.join(format!("ch_{:03}.mp3", idx + 1));
            encode_mp3(&pcm, &p, &format!("{title} {}", idx + 1), o)?;
            outs.push(p);
        }
        all.extend(pcm);
    }
    let book = project.join("book.mp3");
    encode_mp3(&all, &book, title, o)?;
    outs.insert(0, book);
    Ok(outs)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diff_marks_missing_and_wrong_characters() {
        let d = char_diff("오늘은 날씨가 맑습니다", "오늘은 날씨가 밝습니다");
        let del: String = d.iter().filter(|o| o.op == "del").map(|o| o.text.as_str()).collect();
        let ins: String = d.iter().filter(|o| o.op == "ins").map(|o| o.text.as_str()).collect();
        assert_eq!((del.as_str(), ins.as_str()), ("맑", "밝"));
        assert!(char_diff("같은 문장", "같은  문장!").iter().all(|o| o.op == "eq"));
    }
    #[test]
    fn peaks_and_trim_and_gain() {
        let mut v = vec![0.0f32; 2400];
        v.extend(vec![0.5f32; 2400]);
        v.extend(vec![0.0f32; 2400]);
        assert_eq!(peaks(&v, 3), vec![0.0, 0.5, 0.0]);
        let t = trim_silence(&v, 24_000, -45.0, 40);
        assert!(t.len() < v.len() && t.len() >= 2400);
        let g = polish_pcm(&[0.5, -0.5], Polish { gain_db: 6.0, speed: 1.0, trim: false }).unwrap();
        assert!((g[0] - 0.9976).abs() < 0.01 && g[1] < 0.0);
        let clipped = polish_pcm(&[0.9], Polish { gain_db: 24.0, speed: 1.0, trim: false }).unwrap();
        assert_eq!(clipped[0], 1.0);
    }
}

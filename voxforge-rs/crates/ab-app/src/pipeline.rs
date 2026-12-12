//! 파이프라인 서비스 레이어. 핵심 함수는 모두 `Sender<PipelineEvent>` + `CancellationToken`을 받는다(Tauri 부착 규칙).
use ab_audio::resample::resample_mono;
use ab_audio::subtitle::{to_lrc, to_srt, Cue};
use ab_audio::wav::{read_wav_mono_f32, write_wav_f32};
use ab_audio::{apply_cosine_fade, apply_emotion_gain, encode_chapter_m4a_2pass, generate_comfort_noise, remux_m4b_with_chapters, INTERNAL_SR, VERIFIER_SR};
use ab_core::db::{DbHandle, NARRATOR_ID};
use ab_core::events::PipelineEvent;
use ab_core::models::*;
use ab_parser::{build_triple_text, compute_chunk_hash, decode_text_auto, reflow_korean_txt};
use ab_tts::{escalate_text_for_retry, SynthRequest, TtsEngine};
use ab_verifier::{CascadeVerifier, VerificationVerdict};
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc::Sender;
use tokio_util::sync::CancellationToken;

pub const MAX_RETRY_ATTEMPTS: u8 = 3;
pub const MAX_CHUNK_CHARS: usize = 180;

pub fn db_path(project: &Path) -> PathBuf {
    project.join("project.sqlite")
}

async fn emit(tx: &Sender<PipelineEvent>, ev: PipelineEvent) {
    let _ = tx.send(ev).await;
}

/// `.txt` 수집: 인코딩 복구 → Reflow → 챕터 분할 → 문장 단위 청크(단일 낭독자) → DB 저장. 반환: 청크 수.
pub async fn init_from_txt(project: &Path, bytes: &[u8], verbosity: MathVerbosity) -> Result<usize> {
    std::fs::create_dir_all(project.join("audio"))?;
    let db = DbHandle::open(&db_path(project))?;
    let text = decode_text_auto(bytes);
    let paras = reflow_korean_txt(&text);
    let chapter_re = regex::Regex::new(r"^(제\s*\d+\s*[장화부]|chapter\s+\d+|\d+\s*장)").unwrap();
    let (mut chapter, mut seq, mut total) = (0u32, 0u32, 0usize);
    let mut titles: Vec<String> = vec!["본문".into()];
    for p in paras {
        if chapter_re.is_match(&p.to_lowercase()) && p.chars().count() < 40 {
            if seq > 0 {
                chapter += 1;
                seq = 0;
                titles.push(p.clone());
            } else {
                titles[chapter as usize] = p.clone();
            }
            continue;
        }
        let mut parts = Vec::new();
        for s in split_sentences(&p, MAX_CHUNK_CHARS) {
            parts.push(s);
        }
        let n = parts.len();
        for (i, sentence) in parts.into_iter().enumerate() {
            let t = build_triple_text(&sentence, verbosity);
            let emotion = EmotionTag::Neutral;
            let c = ScriptChunk {
                chunk_id: format!("ch{:03}_{:05}", chapter, seq),
                chapter_idx: chapter,
                seq_idx: seq,
                lang: "ko".into(),
                speaker_id: NARRATOR_ID.into(),
                speaker_confidence: 1.0,
                emotion,
                is_monologue: false,
                continuation: i > 0,
                pause_after_ms: if i + 1 == n { 700 } else { 250 },
                content_hash: compute_chunk_hash(NARRATOR_ID, emotion, &t.tts_input_text),
                text: t,
                status: ChunkStatus::Pending,
                retry_count: 0,
                last_cer: None,
                last_speaker_sim: None,
                wav_path: None,
                word_timestamps_json: None,
            };
            db.upsert_chunk(c).await?;
            seq += 1;
            total += 1;
        }
    }
    std::fs::write(project.join("chapters.json"), serde_json::to_string_pretty(&titles)?)?;
    Ok(total)
}

fn split_sentences(p: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in p.chars() {
        cur.push(ch);
        let sentence_end = matches!(ch, '.' | '!' | '?' | '…') && cur.chars().count() >= 8;
        let too_long = cur.chars().count() >= max && ch == ' ';
        if sentence_end || too_long {
            out.push(std::mem::take(&mut cur).trim().to_string());
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BuildStats {
    pub synthesized: usize,
    pub passed: usize,
    pub warned: usize,
    pub needs_manual_fix: usize,
    pub retries: usize,
    pub cancelled: bool,
}

struct ChunkRow {
    chunk_id: String,
    chapter_idx: u32,
    seq_idx: u32,
    lang: String,
    speaker_id: String,
    emotion: EmotionTag,
    tts: String,
    verify_ref: String,
    retry_count: u8,
}

fn load_pending(project: &Path) -> Result<Vec<ChunkRow>> {
    let conn = rusqlite::Connection::open(db_path(project))?;
    let mut stmt = conn.prepare(
        "SELECT chunk_id, chapter_idx, seq_idx, lang, speaker_id, emotion, tts_input_text, verify_ref_text, retry_count
         FROM chunks WHERE status IN ('Pending','RetryScheduled','Synthesized') ORDER BY chapter_idx, seq_idx",
    )?;
    let rows = stmt.query_map([], |r| {
        let emo: String = r.get(5)?;
        Ok(ChunkRow {
            chunk_id: r.get(0)?, chapter_idx: r.get(1)?, seq_idx: r.get(2)?, lang: r.get(3)?, speaker_id: r.get(4)?,
            emotion: ab_parser::llm_analyzer::parse_emotion(&emo), tts: r.get(6)?, verify_ref: r.get(7)?, retry_count: r.get::<_, i64>(8)? as u8,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// 합성 + 역검증 + 에스컬레이션 재시도(최대 3회, 이후 NeedsManualFix 격리 — 무한 루프 없음).
/// 반환: (wav 샘플 24k, 최종 판정)
async fn synth_and_verify(
    row: &ChunkRow,
    engine: &dyn TtsEngine,
    verifier: &CascadeVerifier,
    anchors: &HashMap<String, Vec<f32>>,
    retries: &mut usize,
) -> Result<(Vec<f32>, VerificationVerdict, u8)> {
    let mut last: (Vec<f32>, VerificationVerdict) = (vec![], VerificationVerdict::Fail { cer: None, speaker_sim: None, reason: "시도 없음".into() });
    for attempt in 0..MAX_RETRY_ATTEMPTS {
        let (parts, temp) = escalate_text_for_retry(&row.tts, attempt);
        let mut pcm24: Vec<f32> = Vec::new();
        let mut verdicts = Vec::new();
        for (pi, part) in parts.iter().enumerate() {
            let req = SynthRequest {
                text: part.clone(), lang: row.lang.clone(), anchor_wav_path: None, anchor_transcript: None, preset_voice: None,
                emotion: row.emotion, seed: 1000 + attempt as u64 * 17 + pi as u64, temperature: temp,
            };
            let audio = engine.synthesize(&req).await?;
            let mut s24 = if audio.sample_rate == INTERNAL_SR { audio.samples } else { resample_mono(&audio.samples, audio.sample_rate, INTERNAL_SR)? };
            apply_cosine_fade(&mut s24, INTERNAL_SR, 10);
            let s16 = resample_mono(&s24, INTERNAL_SR, VERIFIER_SR)?;
            let ref_text = if parts.len() == 1 { row.verify_ref.clone() } else { ab_math::normalize_math_for_verification(part) };
            verdicts.push(verifier.verify_chunk_16k(&s16, &ref_text, &row.lang, &row.speaker_id, row.emotion, anchors).await?);
            if pi > 0 {
                pcm24.extend(generate_comfort_noise(120, INTERNAL_SR, 7));
            }
            pcm24.extend(s24);
        }
        // 분할 시: 하나라도 Fail이면 Fail, 아니면 Warning 포함 여부로 판정
        let verdict = verdicts
            .iter()
            .find(|v| matches!(v, VerificationVerdict::Fail { .. }))
            .or_else(|| verdicts.iter().find(|v| matches!(v, VerificationVerdict::Warning { .. })))
            .or(verdicts.first())
            .cloned()
            .context("판정 없음")?;
        let ok = !matches!(verdict, VerificationVerdict::Fail { .. });
        last = (pcm24, verdict);
        if ok {
            return Ok((last.0, last.1, attempt));
        }
        *retries += 1;
    }
    Ok((last.0, last.1, MAX_RETRY_ATTEMPTS))
}

pub async fn run_build(
    project: &Path,
    engine: &dyn TtsEngine,
    verifier: &CascadeVerifier,
    anchors: &HashMap<String, Vec<f32>>,
    tx: Sender<PipelineEvent>,
    cancel: CancellationToken,
) -> Result<BuildStats> {
    let db = DbHandle::open(&db_path(project))?;
    let rows = load_pending(project)?;
    let total_all = db.count_chunks().await?;
    let already = total_all - rows.len();
    let mut st = BuildStats::default();
    emit(&tx, PipelineEvent::StageSwitched { stage: "tts+verify".into(), model_id: engine.model_id().into() }).await;

    for (i, row) in rows.iter().enumerate() {
        if cancel.is_cancelled() {
            st.cancelled = true;
            break;
        }
        let (mut pcm, verdict, attempts) = synth_and_verify(row, engine, verifier, anchors, &mut st.retries).await?;
        apply_emotion_gain(&mut pcm, row.emotion);
        let wav_path = project.join("audio").join(format!("{}.wav", row.chunk_id));
        write_wav_f32(&wav_path, &pcm, INTERNAL_SR)?;
        st.synthesized += 1;
        let (status, cer, sim, reason) = match &verdict {
            VerificationVerdict::Pass { cer, speaker_sim, .. } => { st.passed += 1; (ChunkStatus::Passed, Some(*cer), *speaker_sim, None) }
            VerificationVerdict::Warning { cer, speaker_sim, reason } => { st.warned += 1; (ChunkStatus::Warning, Some(*cer), *speaker_sim, Some(reason.clone())) }
            VerificationVerdict::Fail { cer, speaker_sim, reason } => { st.needs_manual_fix += 1; (ChunkStatus::NeedsManualFix, *cer, *speaker_sim, Some(reason.clone())) }
        };
        db.update_chunk_verification(row.chunk_id.clone(), status, row.retry_count.max(attempts), cer, sim, Some(wav_path.to_string_lossy().into()), None).await?;
        emit(&tx, PipelineEvent::ChunkVerified { chunk_id: row.chunk_id.clone(), status, cer, speaker_sim: sim, reason }).await;
        emit(&tx, PipelineEvent::ChunkProgress { completed: already + i + 1, total: total_all, current_chunk_id: row.chunk_id.clone() }).await;
        let _ = (row.chapter_idx, row.seq_idx);
    }
    Ok(st)
}

struct ExportRow {
    chunk_id: String,
    chapter_idx: u32,
    content_hash: String,
    display: String,
    pause_ms: u32,
    emotion: EmotionTag,
    wav: Option<String>,
    status: String,
}

fn load_export_rows(project: &Path) -> Result<Vec<ExportRow>> {
    let conn = rusqlite::Connection::open(db_path(project))?;
    let mut stmt = conn.prepare(
        "SELECT chunk_id, chapter_idx, content_hash, display_text, pause_after_ms, emotion, wav_path, status
         FROM chunks ORDER BY chapter_idx, seq_idx",
    )?;
    let rows = stmt.query_map([], |r| {
        let emo: String = r.get(5)?;
        Ok(ExportRow {
            chunk_id: r.get(0)?, chapter_idx: r.get(1)?, content_hash: r.get(2)?, display: r.get(3)?,
            pause_ms: r.get(4)?, emotion: ab_parser::llm_analyzer::parse_emotion(&emo), wav: r.get(6)?, status: r.get(7)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

#[derive(Debug, Clone)]
pub struct ExportResult {
    pub m4b: PathBuf,
    pub srt: PathBuf,
    pub lrc: PathBuf,
    pub chapters_encoded: usize,
    pub chapters_reused: usize,
}

/// 챕터 해시 캐시 + 2-Pass loudnorm + `-c copy` M4B + SRT/LRC. 미완료/격리 청크가 있으면 거부한다.
pub async fn run_export(project: &Path, tx: Sender<PipelineEvent>, cancel: CancellationToken) -> Result<ExportResult> {
    let rows = load_export_rows(project)?;
    anyhow::ensure!(!rows.is_empty(), "청크가 없습니다");
    let blocked: Vec<&str> = rows.iter().filter(|r| !matches!(r.status.as_str(), "Passed" | "Warning")).map(|r| r.chunk_id.as_str()).collect();
    anyhow::ensure!(blocked.is_empty(), "미완료/격리 청크 {}개 (예: {}). `build`/`review` 후 다시 내보내세요", blocked.len(), blocked[0]);

    let db = DbHandle::open(&db_path(project))?;
    let titles: Vec<String> = std::fs::read_to_string(project.join("chapters.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let cache_dir = project.join("chapters");
    std::fs::create_dir_all(&cache_dir)?;

    let mut by_ch: std::collections::BTreeMap<u32, Vec<&ExportRow>> = Default::default();
    for r in &rows {
        by_ch.entry(r.chapter_idx).or_default().push(r);
    }

    let (mut encoded, mut reused) = (0usize, 0usize);
    let mut chapters_meta: Vec<(String, PathBuf, u64)> = Vec::new();
    let mut cues: Vec<Cue> = Vec::new();
    let mut book_offset_ms = 0u64;

    for (idx, crows) in &by_ch {
        if cancel.is_cancelled() {
            anyhow::bail!("취소됨");
        }
        let mut h = Sha256::new();
        for r in crows {
            h.update(format!("{}|{}|{}|{:?};", r.chunk_id, r.content_hash, r.pause_ms, r.emotion));
        }
        let agg = hex::encode(h.finalize());
        let m4a = cache_dir.join(format!("ch_{:03}.m4a", idx));

        // 자막 큐는 항상 재계산(청크 WAV 길이 기준). 오디오 인코딩만 캐시한다.
        let mut pcm: Vec<f32> = Vec::new();
        let mut local_cues = Vec::new();
        for r in crows {
            let (mut s, sr) = read_wav_mono_f32(Path::new(r.wav.as_deref().context("wav 경로 없음")?))?;
            anyhow::ensure!(sr == INTERNAL_SR, "내부 샘플레이트 불일치: {sr}");
            apply_cosine_fade(&mut s, sr, 10);
            let start = pcm.len() as u64 * 1000 / sr as u64;
            pcm.extend(&s);
            local_cues.push(Cue { start_ms: start, end_ms: pcm.len() as u64 * 1000 / sr as u64, text: r.display.clone() });
            pcm.extend(generate_comfort_noise(r.pause_ms, sr, 0xAB + *idx as u64));
        }
        let dur_ms = pcm.len() as u64 * 1000 / INTERNAL_SR as u64;

        let cached = db.chapter_cache(*idx).await?;
        if matches!(&cached, Some((hash, path, _)) if *hash == agg && Path::new(path).exists()) {
            reused += 1;
        } else {
            let wav = cache_dir.join(format!("ch_{:03}.wav", idx));
            write_wav_f32(&wav, &pcm, INTERNAL_SR)?;
            encode_chapter_m4a_2pass(&wav, &m4a)?;
            let _ = std::fs::remove_file(&wav);
            let title = titles.get(*idx as usize).cloned().unwrap_or_else(|| format!("제{}장", idx + 1));
            db.upsert_chapter_cache(*idx, title, agg, m4a.to_string_lossy().into(), dur_ms).await?;
            encoded += 1;
            emit(&tx, PipelineEvent::ChapterCached { chapter_idx: *idx, m4a_path: m4a.to_string_lossy().into() }).await;
        }
        for mut c in local_cues {
            c.start_ms += book_offset_ms;
            c.end_ms += book_offset_ms;
            cues.push(c);
        }
        chapters_meta.push((titles.get(*idx as usize).cloned().unwrap_or_else(|| format!("제{}장", idx + 1)), m4a, dur_ms));
        book_offset_ms += dur_ms;
    }

    let refs: Vec<(String, &Path, u64)> = chapters_meta.iter().map(|(t, p, d)| (t.clone(), p.as_path(), *d)).collect();
    let m4b = project.join("book.m4b");
    remux_m4b_with_chapters(&refs, &m4b, project)?;
    let (srt, lrc) = (project.join("book.srt"), project.join("book.lrc"));
    std::fs::write(&srt, to_srt(&cues))?;
    std::fs::write(&lrc, to_lrc(&cues))?;
    emit(&tx, PipelineEvent::Finished { output_path: m4b.to_string_lossy().into() }).await;
    Ok(ExportResult { m4b, srt, lrc, chapters_encoded: encoded, chapters_reused: reused })
}

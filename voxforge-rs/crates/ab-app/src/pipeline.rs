//! 파이프라인 서비스 레이어. 핵심 함수는 모두 `Sender<PipelineEvent>` + `CancellationToken`을 받는다(Tauri 부착 규칙).
use ab_audio::resample::resample_mono;
use ab_audio::subtitle::{to_lrc, to_srt, Cue};
use ab_audio::wav::{read_wav_mono_f32, write_wav_f32};
use ab_audio::{apply_cosine_fade, apply_emotion_gain, encode_chapter_m4a_2pass, generate_comfort_noise, remux_m4b_with_chapters, INTERNAL_SR, VERIFIER_SR};
use ab_core::db::{ChunkRow, DbHandle, NARRATOR_ID};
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

/// `.txt` 수집: 인코딩 복구 → Reflow → 챕터 분할(제목 정규식) → `init_from_chapters`.
pub async fn init_from_txt(project: &Path, bytes: &[u8], verbosity: MathVerbosity) -> Result<usize> {
    let text = decode_text_auto(bytes);
    let paras = reflow_korean_txt(&text);
    let chapter_re = regex::Regex::new(r"^(제\s*\d+\s*[장화부]|chapter\s+\d+|\d+\s*장)").unwrap();
    let mut chapters: Vec<(String, Vec<String>)> = vec![("본문".into(), vec![])];
    for p in paras {
        if chapter_re.is_match(&p.to_lowercase()) && p.chars().count() < 40 {
            if chapters.last().is_some_and(|c| !c.1.is_empty()) {
                chapters.push((p, vec![]));
            } else {
                chapters.last_mut().unwrap().0 = p;
            }
            continue;
        }
        chapters.last_mut().unwrap().1.push(p);
    }
    init_from_chapters(project, chapters, verbosity).await
}

#[derive(Debug, Default)]
pub struct EpubInitReport {
    pub chunks: usize,
    /// VLM 설명이 채택되어 낭독에 포함된 이미지 수
    pub described: usize,
    /// 제외된 이미지 수(VLM 없음/아이콘/내용 없음/신뢰 불가)
    pub dropped: usize,
}

/// `.epub` 수집: 스파인 순서의 챕터를 그대로 사용. 이미지는 `describer`가 있으면 읽을 문장으로 치환(채택/기각은 `image_notes.json`에 기록), 없으면 제외.
pub async fn init_from_epub(project: &Path, bytes: &[u8], verbosity: MathVerbosity, describer: Option<&dyn crate::images::ImageDescriber>) -> Result<EpubInitReport> {
    use ab_parser::epub::image_placeholder_path;
    let book = ab_parser::epub::parse_epub(bytes)?;
    let mut rep = EpubInitReport::default();
    let mut notes = Vec::new();
    let mut chapters = Vec::new();
    for (ci, ch) in book.chapters.into_iter().enumerate() {
        let mut paras = Vec::new();
        let has_real_text = ch.paragraphs.iter().any(|p| image_placeholder_path(p).is_none());
        for p in ch.paragraphs {
            let Some(path) = image_placeholder_path(&p) else {
                paras.push(p);
                continue;
            };
            let mut verdict = "dropped:no_describer";
            let mut text = None;
            if let Some(d) = describer {
                let img = ab_parser::epub::read_epub_file(bytes, path)?;
                if !crate::images::worth_describing(&img) {
                    verdict = "dropped:too_small";
                } else {
                    match d.describe(&img, crate::images::mime_of(path)).await {
                        Ok(Some(t)) => {
                            verdict = "accepted";
                            text = Some(t);
                        }
                        Ok(None) => verdict = "dropped:empty_or_inconsistent",
                        Err(e) => {
                            tracing::warn!("이미지 설명 실패 {path}: {e}");
                            verdict = "dropped:error";
                        }
                    }
                }
            }
            notes.push(serde_json::json!({"chapter": ci, "image": path, "verdict": verdict, "text": text}));
            // 챕터 제목을 그림으로 다시 적은 경우(제목 이미지)는 중복 낭독을 피해 제외
            let text = text.filter(|t| {
                let norm = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
                let (nt, nc) = (norm(t), norm(&ch.title));
                !(nt == nc || nc.contains(&nt) || nt.contains(&nc) && nc.chars().count() >= 4)
            });
            match text {
                Some(t) => {
                    rep.described += 1;
                    paras.push(t);
                }
                None => rep.dropped += 1,
            }
        }
        // 본문 문단 없이 이미지 설명만 있는 챕터(표지 등)는 만들지 않는다.
        if !paras.is_empty() && !has_real_text {
            rep.described -= paras.len().min(rep.described);
            continue;
        }
        chapters.push((ch.title, paras));
    }
    rep.chunks = init_from_chapters(project, chapters, verbosity).await?;
    std::fs::write(project.join("image_notes.json"), serde_json::to_string_pretty(&notes)?)?;
    Ok(rep)
}

/// (제목, 문단들) 목록 → 문장 단위 청크(단일 낭독자) → DB. 반환: 청크 수.
pub async fn init_from_chapters(project: &Path, chapters: Vec<(String, Vec<String>)>, verbosity: MathVerbosity) -> Result<usize> {
    std::fs::create_dir_all(project.join("audio"))?;
    let db = DbHandle::open(&db_path(project))?;
    let mut total = 0usize;
    let mut titles: Vec<String> = Vec::new();
    let mut chapter = 0u32;
    for (title, paras) in chapters {
        if paras.is_empty() {
            continue;
        }
        titles.push(title);
        let mut seq = 0u32;
        for p in paras {
            // 따옴표·괄호만 남은 조각은 합성할 소리가 없으므로 앞 조각에 붙인다.
            let mut parts: Vec<String> = Vec::new();
            for part in split_sentences(&p, MAX_CHUNK_CHARS) {
                if !part.chars().any(|c| c.is_alphanumeric()) && !parts.is_empty() {
                    parts.last_mut().unwrap().push_str(&part);
                } else {
                    parts.push(part);
                }
            }
            if parts.iter().all(|x| !x.chars().any(|c| c.is_alphanumeric())) {
                continue;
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
        chapter += 1;
    }
    if titles.is_empty() {
        anyhow::bail!("본문이 비어 있습니다");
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

/// 합성 + 역검증 + 에스컬레이션 재시도(최대 3회, 이후 NeedsManualFix 격리 — 무한 루프 없음).
/// 반환: (wav 샘플 24k, 최종 판정)
pub(crate) async fn synth_and_verify(
    row: &ChunkRow,
    engine: &dyn TtsEngine,
    verifier: &CascadeVerifier,
    anchors: &HashMap<String, Vec<f32>>,
    voices: &HashMap<String, String>,
    retries: &mut usize,
    seed_base: u64,
) -> Result<(Vec<f32>, VerificationVerdict, u8)> {
    let mut last: (Vec<f32>, VerificationVerdict) = (vec![], VerificationVerdict::Fail { cer: None, speaker_sim: None, reason: "시도 없음".into() });
    for attempt in 0..MAX_RETRY_ATTEMPTS {
        let emo = ab_parser::llm_analyzer::parse_emotion(&row.emotion);
        let (parts, temp) = escalate_text_for_retry(&row.tts_input_text, attempt);
        let mut pcm24: Vec<f32> = Vec::new();
        let mut verdicts = Vec::new();
        for (pi, part) in parts.iter().enumerate() {
            let req = SynthRequest {
                text: part.clone(), lang: row.lang.clone(), anchor_wav_path: None, anchor_transcript: None, preset_voice: voices.get(&row.speaker_id).cloned(),
                emotion: emo, seed: seed_base + attempt as u64 * 17 + pi as u64, temperature: temp,
            };
            // 엔진 오류(타임아웃/프로세스 실패)는 빌드를 중단하지 않고 해당 시도의 실패로 취급 → 재시도/격리 경로로
            let audio = match engine.synthesize(&req).await {
                Ok(a) => a,
                Err(e) => {
                    verdicts.push(VerificationVerdict::Fail { cer: None, speaker_sim: None, reason: format!("합성 오류: {e}") });
                    continue;
                }
            };
            let mut s24 = if audio.sample_rate == INTERNAL_SR { audio.samples } else { resample_mono(&audio.samples, audio.sample_rate, INTERNAL_SR)? };
            apply_cosine_fade(&mut s24, INTERNAL_SR, 10);
            let s16 = resample_mono(&s24, INTERNAL_SR, VERIFIER_SR)?;
            let ref_text = if parts.len() == 1 { row.verify_ref_text.clone() } else { ab_math::normalize_math_for_verification(part) };
            verdicts.push(verifier.verify_chunk_16k(&s16, &ref_text, &row.lang, &row.speaker_id, emo, anchors).await?);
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
        if let VerificationVerdict::Fail { reason, .. } = &last.1 {
            tracing::warn!(chunk = %row.chunk_id, attempt, "검증 실패: {reason}");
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
    let rows = db.list_chunks(vec![ChunkStatus::Pending, ChunkStatus::RetryScheduled, ChunkStatus::Synthesized]).await?;
    let total_all = db.count_chunks().await?;
    let already = total_all - rows.len();
    let voices: HashMap<String, String> = db.list_characters().await?.into_iter().filter_map(|c| c.preset_fallback.map(|v| (c.canonical_id, v))).collect();
    let mut st = BuildStats::default();
    emit(&tx, PipelineEvent::StageSwitched { stage: "tts+verify".into(), model_id: engine.model_id().into() }).await;

    for (i, row) in rows.iter().enumerate() {
        if cancel.is_cancelled() {
            st.cancelled = true;
            break;
        }
        let (mut pcm, verdict, attempts) = synth_and_verify(row, engine, verifier, anchors, &voices, &mut st.retries, 1000).await?;
        apply_emotion_gain(&mut pcm, ab_parser::llm_analyzer::parse_emotion(&row.emotion));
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
    }
    Ok(st)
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
    let db = DbHandle::open(&db_path(project))?;
    let rows = db.list_chunks(vec![]).await?;
    anyhow::ensure!(!rows.is_empty(), "청크가 없습니다");
    let blocked: Vec<&str> = rows.iter().filter(|r| !matches!(r.status, ChunkStatus::Passed | ChunkStatus::Warning)).map(|r| r.chunk_id.as_str()).collect();
    anyhow::ensure!(blocked.is_empty(), "미완료/격리 청크 {}개 (예: {}). `build`/`review` 후 다시 내보내세요", blocked.len(), blocked[0]);

    let titles: Vec<String> = std::fs::read_to_string(project.join("chapters.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let cache_dir = project.join("chapters");
    std::fs::create_dir_all(&cache_dir)?;

    let mut by_ch: std::collections::BTreeMap<u32, Vec<&ChunkRow>> = Default::default();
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
            h.update(format!("{}|{}|{}|{:?};", r.chunk_id, r.content_hash, r.pause_after_ms, r.emotion));
        }
        let agg = hex::encode(h.finalize());
        let m4a = cache_dir.join(format!("ch_{:03}.m4a", idx));

        // 자막 큐는 항상 재계산(청크 WAV 길이 기준). 오디오 인코딩만 캐시한다.
        let mut pcm: Vec<f32> = Vec::new();
        let mut local_cues = Vec::new();
        for r in crows {
            // 10ms 경계 페이드는 합성 직후(synth_and_verify)에 이미 적용돼 저장됨 → 여기서 다시 적용하지 않는다(이중 적용 시 곡선이 제곱됨).
            let (s, sr) = read_wav_mono_f32(Path::new(r.wav_path.as_deref().context("wav 경로 없음")?))?;
            anyhow::ensure!(sr == INTERNAL_SR, "내부 샘플레이트 불일치: {sr}");
            let start = pcm.len() as u64 * 1000 / sr as u64;
            pcm.extend(&s);
            local_cues.push(Cue { start_ms: start, end_ms: pcm.len() as u64 * 1000 / sr as u64, text: r.display_text.clone() });
            pcm.extend(generate_comfort_noise(r.pause_after_ms, sr, 0xAB + *idx as u64));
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

/// 프리셋 엔진용 보이스 배정: 나레이터는 `narrator_voice` 고정, 나머지 캐릭터는 성별 풀(나레이터 보이스 제외)에서
/// 결정론적으로 순환 배정한 뒤 DB에 저장한다. 이미 배정된 캐릭터는 유지.
pub async fn assign_preset_voices(project: &Path, available: &[String], narrator_voice: &str) -> Result<HashMap<String, String>> {
    let db = DbHandle::open(&db_path(project))?;
    let mut chars = db.list_characters().await?;
    let (mut f, mut m): (Vec<String>, Vec<String>) = (vec![], vec![]);
    for v in available.iter().filter(|v| v.as_str() != narrator_voice) {
        if v.starts_with('F') { f.push(v.clone()) } else { m.push(v.clone()) }
    }
    for c in chars.iter_mut() {
        if c.canonical_id == NARRATOR_ID {
            c.preset_fallback = Some(narrator_voice.to_string());
        }
    }
    let (others, narr): (Vec<_>, Vec<_>) = chars.into_iter().partition(|c| c.canonical_id != NARRATOR_ID);
    let is_minor = |c: &CharacterProfile| c.canonical_id.starts_with("extra_") || c.canonical_id == ab_core::db::AMBIGUOUS_ID;
    let (mut named, mut minor): (Vec<_>, Vec<_>) = others.into_iter().partition(|c| !is_minor(c));
    named.sort_by(|a, b| a.canonical_id.cmp(&b.canonical_id));
    minor.sort_by(|a, b| a.canonical_id.cmp(&b.canonical_id));
    ab_tts::VoiceSlotMapper { male_presets: m.clone(), female_presets: f.clone() }.assign_presets(&mut named);
    // 엑스트라/모호 화자는 주요 인물이 쓰지 않는 보이스를 우선 사용(고유 보이스 유지). 남는 게 없으면 전체 풀을 순환.
    let used: std::collections::HashSet<String> = named.iter().filter_map(|c| c.preset_fallback.clone()).collect();
    let free = |pool: &Vec<String>| {
        let v: Vec<String> = pool.iter().filter(|x| !used.contains(*x)).cloned().collect();
        if v.is_empty() { pool.clone() } else { v }
    };
    ab_tts::VoiceSlotMapper { male_presets: free(&m), female_presets: free(&f) }.assign_presets(&mut minor);
    let others: Vec<CharacterProfile> = named.into_iter().chain(minor).collect();
    let mut out = HashMap::new();
    for c in narr.into_iter().chain(others) {
        if let Some(v) = &c.preset_fallback {
            out.insert(c.canonical_id.clone(), v.clone());
        }
        db.upsert_character(c).await?;
    }
    Ok(out)
}

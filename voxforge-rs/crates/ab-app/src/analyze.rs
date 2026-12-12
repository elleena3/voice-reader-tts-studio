//! `voxforge analyze`: 챕터 단위로 원문을 모아 LLM(Phase 1)에 보내고 화자·감정이 부여된 청크로 교체한다.
//! LLM 출력은 신뢰하지 않는다: 원문 부분 문자열 검증 → 실패/저커버리지 챕터는 나레이터 폴백.

use crate::llm_client::LlmServer;
use crate::pipeline::db_path;
use ab_core::db::DbHandle;
use ab_core::models::*;
use ab_parser::llm_analyzer::*;
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Default)]
pub struct AnalyzeStats {
    pub chapters: usize,
    pub windows: usize,
    pub fallback_windows: usize,
    pub chunks: usize,
    pub quarantined_utterances: usize,
}

/// 최소 커버리지: LLM이 원문을 이만큼도 못 담으면(누락/요약) 그 윈도우는 폴백한다.
pub const MIN_COVERAGE: f32 = 0.9;

pub async fn run_analyze(project: &Path, llm: &LlmServer, verbosity: MathVerbosity, mut progress: impl FnMut(&str)) -> Result<AnalyzeStats> {
    let db = DbHandle::open(&db_path(project))?;
    let rows = db.list_chunks(vec![ChunkStatus::Pending, ChunkStatus::AmbiguousSpeaker, ChunkStatus::Warning, ChunkStatus::NeedsManualFix, ChunkStatus::Synthesized, ChunkStatus::Passed, ChunkStatus::RetryScheduled]).await?;
    let mut by_ch: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    for r in rows {
        by_ch.entry(r.chapter_idx).or_default().push(r.display_text);
    }
    let win_chars = window_chars_for_ctx(llm.n_ctx);
    let mut st = AnalyzeStats::default();
    for (ch, paras) in by_ch {
        st.chapters += 1;
        db.delete_chapter_chunks(ch).await?;
        let mut seq = 0u32;
        let mut prev: Vec<ScriptChunk> = Vec::new();
        for w in split_into_windows_with(&paras, win_chars, win_chars) {
            st.windows += 1;
            let source = w.join("\n");
            let registry = db.list_characters().await?;
            let hint = speaker_history_hint(&prev, 3);
            progress(&format!("챕터 {ch} 윈도우 {} ({}자)", st.windows, source.chars().count()));
            let mut resp = match llm.analyze_window(&registry_prompt_json(&registry), &source, &hint) {
                Ok(mut r) => {
                    let (warn, cov) = validate_against_source(&source, &mut r);
                    st.quarantined_utterances += warn.len();
                    if cov < MIN_COVERAGE {
                        progress(&format!("  커버리지 {:.0}% < {:.0}% → 나레이터 폴백", cov * 100.0, MIN_COVERAGE * 100.0));
                        for u in &r.utterances {
                            progress(&format!("    [{}] {}", u.speaker_id, u.display_text));
                        }
                        None
                    } else {
                        Some(r)
                    }
                }
                Err(e) => {
                    progress(&format!("  LLM 실패({e}) → 나레이터 폴백"));
                    None
                }
            };
            if resp.is_none() {
                st.fallback_windows += 1;
            }
            let r = resp.get_or_insert_with(|| narrator_fallback(&source));
            let chunks = ingest_llm_response(&db, ch, seq, r, verbosity).await?;
            seq += chunks.len() as u32;
            st.chunks += chunks.len();
            prev = chunks;
        }
    }
    Ok(st)
}

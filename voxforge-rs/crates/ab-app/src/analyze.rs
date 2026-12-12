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

/// `llm`이 None이면 AI 없이 안전 분할만 한다: 지문=나레이터, 따옴표 대사="모호 화자"(나중에 사람이 인물 지정).
pub async fn run_analyze(project: &Path, llm: Option<&LlmServer>, verbosity: MathVerbosity, mut progress: impl FnMut(&str)) -> Result<AnalyzeStats> {
    let db = DbHandle::open(&db_path(project))?;
    let rows = db.list_chunks(vec![ChunkStatus::Pending, ChunkStatus::AmbiguousSpeaker, ChunkStatus::Warning, ChunkStatus::NeedsManualFix, ChunkStatus::Synthesized, ChunkStatus::Passed, ChunkStatus::RetryScheduled]).await?;
    let mut by_ch: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    for r in rows {
        by_ch.entry(r.chapter_idx).or_default().push(r.display_text);
    }
    let win_chars = window_chars_for_ctx(llm.map_or(4096, |l| l.n_ctx));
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
            // 원문 분할은 코드가 한다(누락 불가). LLM 실패 시: 지문=나레이터, 대사=모호 화자로 안전 폴백.
            let segments = segment_text(&source);
            let labels = match llm.map(|l| l.label_segments(&registry_prompt_json(&registry), &segments, &hint)).unwrap_or_else(|| Ok(LabelResponse { character_updates: vec![], labels: vec![] })) {
                Ok(r) => r,
                Err(e) => {
                    progress(&format!("  LLM 실패({e}) → 라벨 없이 폴백(대사는 모호 화자)"));
                    st.fallback_windows += 1;
                    LabelResponse { character_updates: vec![], labels: vec![] }
                }
            };
            let mut resp = assemble_response(&segments, &labels);
            let (warn, _) = validate_against_source(&source, &mut resp);
            st.quarantined_utterances += warn.len();
            let r = &resp;
            let chunks = ingest_llm_response(&db, ch, seq, r, verbosity).await?;
            seq += chunks.len() as u32;
            st.chunks += chunks.len();
            prev = chunks;
        }
    }
    Ok(st)
}

use crate::models::ChunkStatus;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PipelineEvent {
    StageSwitched { stage: String, model_id: String },
    MemoryWarning { available_ram_gb: f64, action: String },
    ChunkProgress { completed: usize, total: usize, current_chunk_id: String },
    ChunkVerified {
        chunk_id: String,
        status: ChunkStatus,
        cer: Option<f32>,
        speaker_sim: Option<f32>,
        reason: Option<String>,
    },
    ChapterCached { chapter_idx: u32, m4a_path: String },
    Finished { output_path: String },
}

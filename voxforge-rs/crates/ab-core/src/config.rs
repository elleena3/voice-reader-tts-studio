//! `config/models.toml` 매니페스트 로더. 모델명/임계값은 코드에 하드코딩하지 않고 데이터로만 둔다.
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Deserialize)]
pub struct Policy {
    pub max_system_ram_budget_gb: f64,
    pub safe_memory_ceiling_gb: f64,
    pub internal_sample_rate: u32,
    pub verifier_sample_rate: u32,
    pub target_lufs: f64,
    pub target_true_peak_dbtp: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LlmSpec {
    pub display_name: String,
    pub license: String,
    pub backend: String,
    pub min_available_ram_gb: f64,
    pub requires_nvme: bool,
    pub min_free_disk_gb: f64,
    pub default_ctx: u32,
    pub kv_cache_type: String,
    pub extra_args: Vec<String>,
    pub estimated_tg_s: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TtsSpec {
    pub display_name: String,
    pub license: String,
    pub backend: String,
    pub supports_voice_design: bool,
    pub supports_cloning: bool,
    pub min_available_ram_gb: f64,
    pub estimated_raw_rtf: f64,
    pub sample_rate: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AsrSpec {
    pub display_name: String,
    pub license: String,
    pub backend: String,
    pub role: String,
    pub min_available_ram_gb: f64,
    pub forced_mode: String,
    pub sample_rate: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpeakerSpec {
    pub display_name: String,
    pub license: String,
    pub backend: String,
    pub embedding_dim: usize,
    pub min_available_ram_gb: f64,
    pub sample_rate: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModelManifest {
    pub policy: Policy,
    pub llm: BTreeMap<String, LlmSpec>,
    pub tts: BTreeMap<String, TtsSpec>,
    pub asr: BTreeMap<String, AsrSpec>,
    pub speaker: BTreeMap<String, SpeakerSpec>,
}

impl ModelManifest {
    pub fn from_toml(s: &str) -> Result<Self> {
        let m: Self = toml::from_str(s).context("models.toml 파싱 실패")?;
        for (id, a) in &m.asr {
            anyhow::ensure!(a.forced_mode == "verbatim", "ASR {id}: forced_mode는 verbatim이어야 합니다");
        }
        Ok(m)
    }

    pub fn load(path: &Path) -> Result<Self> {
        Self::from_toml(&std::fs::read_to_string(path).with_context(|| format!("{} 읽기 실패", path.display()))?)
    }
}

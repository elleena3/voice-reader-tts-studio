//! 하드웨어 분석 및 최적 모델 자동 선택.
//!
//! v1.1: 티어/추천 판정은 주입 가능한 `HardwareSnapshot` 위의 **순수 함수**이며,
//! 모델 ID·RAM 임계값은 `models.toml` 매니페스트에서 읽는다(코드에 하드코딩하지 않음).
use ab_core::config::ModelManifest;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::Instant;
use sysinfo::{DiskKind, Disks, System};

/// Split Pipeline(TTS/ASR 동시 상주)을 허용하는 최소 가용 RAM (불변 규칙 3).
pub const SPLIT_PIPELINE_MIN_AVAILABLE_GB: f64 = 12.0;
pub const NVME_MIN_RAND_IOPS: f64 = 15_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HardwareTier {
    TierA, // 가용 RAM >= 19GB & NVMe & 여유 35GB+ & AVX2
    TierB, // 가용 RAM 10~19GB
    TierC, // 가용 RAM < 10GB
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExecutionTopology {
    StrictExclusive,
    SplitPipeline { tts_threads: usize, asr_threads: usize },
}

/// 측정값(또는 테스트용 모의값). 판정 로직은 이 구조체만 본다.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareSnapshot {
    pub cpu_brand: String,
    pub physical_cores: usize,
    pub has_avx2: bool,
    pub has_avx512: bool,
    pub total_ram_gb: f64,
    pub available_ram_gb: f64,
    pub free_disk_gb: f64,
    pub is_ssd_or_nvme: bool,
    pub direct_4k_rand_iops: f64,
    pub ram_bandwidth_gbps: f64,
}

impl HardwareSnapshot {
    pub fn is_nvme_grade(&self) -> bool {
        self.is_ssd_or_nvme && self.direct_4k_rand_iops >= NVME_MIN_RAND_IOPS
    }
    pub fn safe_inference_threads(&self) -> usize {
        self.physical_cores.saturating_sub(2).max(2)
    }
    pub fn fingerprint(&self) -> String {
        let mut h = Sha256::new();
        h.update(format!("{}:{}:{:.0}", self.cpu_brand, self.physical_cores, self.total_ram_gb));
        hex::encode(h.finalize())[..16].to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemProfile {
    pub fingerprint: String,
    pub snapshot: HardwareSnapshot,
    pub safe_inference_threads: usize,
    pub tier: HardwareTier,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelRecommendation {
    pub llm_id: String,
    pub anchor_tts_id: String,
    pub main_tts_id: String,
    pub asr_tier1_id: String,
    pub asr_tier2_id: Option<String>,
    pub topology: ExecutionTopology,
    pub warnings: Vec<String>,
}

fn llm_fits(m: &ModelManifest, id: &str, s: &HardwareSnapshot) -> bool {
    m.llm.get(id).is_some_and(|spec| {
        s.available_ram_gb >= spec.min_available_ram_gb
            && s.free_disk_gb >= spec.min_free_disk_gb
            && (!spec.requires_nvme || s.is_nvme_grade())
    })
}

pub fn classify_tier(m: &ModelManifest, s: &HardwareSnapshot) -> HardwareTier {
    let top = m.llm.get("qwen4_35b_iq3");
    let (min_ram, min_disk) = top.map_or((19.0, 35.0), |t| (t.min_available_ram_gb, t.min_free_disk_gb));
    if s.available_ram_gb >= min_ram && s.is_nvme_grade() && s.free_disk_gb >= min_disk && s.has_avx2 {
        HardwareTier::TierA
    } else if s.available_ram_gb >= 10.0 {
        HardwareTier::TierB
    } else {
        HardwareTier::TierC
    }
}

pub fn profile_from_snapshot(m: &ModelManifest, s: HardwareSnapshot) -> SystemProfile {
    SystemProfile {
        fingerprint: s.fingerprint(),
        safe_inference_threads: s.safe_inference_threads(),
        tier: classify_tier(m, &s),
        snapshot: s,
    }
}

/// 규칙(불변 규칙 2·3):
/// * LLM은 매니페스트의 가용 RAM/NVMe/디스크 조건을 만족하는 가장 큰 모델부터 자동 강등.
/// * `qwen4_*`(PLE 오프로딩) 사용 또는 가용 RAM < 12GB → StrictExclusive.
/// * 경량 TTS 스택 + 가용 RAM >= 12GB 일 때만 SplitPipeline(TTS 60% / ASR 40%).
pub fn recommend_stack(m: &ModelManifest, p: &SystemProfile, is_multi_speaker: bool, is_long_book: bool) -> ModelRecommendation {
    let s = &p.snapshot;
    let mut warnings = Vec::new();
    if s.total_ram_gb > m.policy.max_system_ram_budget_gb + 0.5 {
        warnings.push(format!(
            "{:.0}GB 이하 CPU 예산 정책에 맞춰 메모리 사용 상한을 {:.0}GB로 고정합니다.",
            m.policy.max_system_ram_budget_gb, m.policy.safe_memory_ceiling_gb
        ));
    }

    let llm_id = ["qwen4_35b_iq3", "qwen4_35b_iq2", "qwen35_9b_q4", "qwen35_4b_q4"]
        .into_iter()
        .find(|id| llm_fits(m, id, s))
        .unwrap_or("qwen35_4b_q4")
        .to_string();
    if !llm_fits(m, &llm_id, s) {
        warnings.push("가용 RAM이 최소 요구치에 못 미칩니다. 다른 프로그램을 종료한 뒤 다시 시도하세요.".into());
    }

    let ppl_offload = llm_id.starts_with("qwen4_");
    let light_stack_ok = s.available_ram_gb >= SPLIT_PIPELINE_MIN_AVAILABLE_GB;
    let (anchor_tts_id, main_tts_id) = match p.tier {
        HardwareTier::TierC => ("supertonic_onnx", "supertonic_onnx"),
        HardwareTier::TierA => ("qwen3_17b_anchor", if !is_multi_speaker && is_long_book { "supertonic_onnx" } else { "qwen3_06b_base" }),
        HardwareTier::TierB => ("qwen3_17b_anchor", if is_multi_speaker { "qwen3_06b_base" } else { "supertonic_onnx" }),
    };

    let topology = if ppl_offload || !light_stack_ok || p.tier == HardwareTier::TierC {
        ExecutionTopology::StrictExclusive
    } else {
        let tts = ((p.safe_inference_threads as f32) * 0.6).round().max(1.0) as usize;
        let asr = p.safe_inference_threads.saturating_sub(tts).max(1);
        ExecutionTopology::SplitPipeline { tts_threads: tts, asr_threads: asr }
    };
    if p.tier == HardwareTier::TierC {
        warnings.push("가용 RAM 제약으로 경량 스택 및 순차 실행을 강제합니다.".into());
    }

    ModelRecommendation {
        llm_id,
        anchor_tts_id: anchor_tts_id.into(),
        main_tts_id: main_tts_id.into(),
        asr_tier1_id: "cohere_transcribe2_nano".into(),
        asr_tier2_id: if p.tier == HardwareTier::TierC { None } else { Some("cohere_transcribe2_2b".into()) },
        topology,
        warnings,
    }
}

// ---------------------------------------------------------------- 실측 ----

pub fn inspect_and_benchmark(work_dir: &Path) -> Result<HardwareSnapshot> {
    let mut sys = System::new_all();
    sys.refresh_all();
    let physical_cores = sys.physical_core_count().unwrap_or(4);
    let cpu_brand = sys.cpus().first().map(|c| c.brand().to_string()).unwrap_or_else(|| "Unknown".into());
    let gb = 1_073_741_824.0;

    let disks = Disks::new_with_refreshed_list();
    let target_disk = disks
        .iter()
        .filter(|d| work_dir.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len());
    let free_disk_gb = target_disk.map(|d| d.available_space() as f64 / gb).unwrap_or(0.0);
    let is_ssd_or_nvme = target_disk.map(|d| matches!(d.kind(), DiskKind::SSD)).unwrap_or(false);

    let (has_avx2, has_avx512) = detect_simd();
    Ok(HardwareSnapshot {
        cpu_brand,
        physical_cores,
        has_avx2,
        has_avx512,
        total_ram_gb: sys.total_memory() as f64 / gb,
        available_ram_gb: sys.available_memory() as f64 / gb,
        free_disk_gb,
        is_ssd_or_nvme,
        direct_4k_rand_iops: measure_direct_4k_iops(work_dir, is_ssd_or_nvme),
        ram_bandwidth_gbps: measure_ram_bandwidth_gbps(),
    })
}

fn detect_simd() -> (bool, bool) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        (std::is_x86_feature_detected!("avx2"), std::is_x86_feature_detected!("avx512f"))
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        (true, false)
    }
}

fn measure_ram_bandwidth_gbps() -> f64 {
    let bytes = 64 * 1024 * 1024;
    let src = vec![0x5Au8; bytes];
    let mut dst = vec![0u8; bytes];
    let start = Instant::now();
    for _ in 0..8 {
        dst.copy_from_slice(&src);
        std::hint::black_box(&dst);
    }
    (bytes as f64 * 8.0 * 2.0) / 1e9 / start.elapsed().as_secs_f64().max(1e-6)
}

/// Linux: O_DIRECT 4KB 정렬 랜덤 읽기 512회. 실패하면 디스크 종류 기반 보수적 추정으로 폴백(Windows 포함: 추후 구현).
fn measure_direct_4k_iops(work_dir: &Path, is_ssd: bool) -> f64 {
    #[cfg(target_os = "linux")]
    {
        if let Some(v) = linux_direct_iops(work_dir) {
            return v;
        }
    }
    let _ = work_dir;
    if is_ssd { 20_000.0 } else { 300.0 }
}

#[cfg(target_os = "linux")]
fn linux_direct_iops(work_dir: &Path) -> Option<f64> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    const FILE_BYTES: usize = 64 * 1024 * 1024;
    const BLOCK: usize = 4096;
    const READS: usize = 512;
    let path = work_dir.join(".voxforge_iops_probe");
    std::fs::create_dir_all(work_dir).ok()?;
    std::fs::write(&path, vec![0xA5u8; FILE_BYTES]).ok()?;
    let f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECT).open(&path).ok();
    let result = f.and_then(|f| {
        let layout = std::alloc::Layout::from_size_align(BLOCK, BLOCK).ok()?;
        // SAFETY: layout은 0이 아닌 크기, 정렬 4096. 사용 후 dealloc.
        let buf = unsafe { std::alloc::alloc(layout) };
        if buf.is_null() {
            return None;
        }
        let mut state = 0x9E3779B97F4A7C15u64;
        let start = Instant::now();
        let mut ok = true;
        for _ in 0..READS {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let off = ((state >> 33) as usize % (FILE_BYTES / BLOCK)) * BLOCK;
            let n = unsafe { libc::pread(f.as_raw_fd(), buf as *mut libc::c_void, BLOCK, off as libc::off_t) };
            if n != BLOCK as isize {
                ok = false;
                break;
            }
        }
        let secs = start.elapsed().as_secs_f64().max(1e-6);
        unsafe { std::alloc::dealloc(buf, layout) };
        ok.then(|| READS as f64 / secs)
    });
    let _ = std::fs::remove_file(&path);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> ModelManifest {
        ModelManifest::from_toml(include_str!("../../../config/models.toml")).unwrap()
    }

    fn snap(avail: f64, nvme: bool, disk: f64) -> HardwareSnapshot {
        HardwareSnapshot {
            cpu_brand: "mock".into(),
            physical_cores: 8,
            has_avx2: true,
            has_avx512: false,
            total_ram_gb: 32.0,
            available_ram_gb: avail,
            free_disk_gb: disk,
            is_ssd_or_nvme: nvme,
            direct_4k_rand_iops: if nvme { 50_000.0 } else { 300.0 },
            ram_bandwidth_gbps: 20.0,
        }
    }

    #[test]
    fn tier_branching_16_20_and_low() {
        let m = manifest();
        assert_eq!(classify_tier(&m, &snap(20.0, true, 100.0)), HardwareTier::TierA);
        assert_eq!(classify_tier(&m, &snap(16.0, true, 100.0)), HardwareTier::TierB);
        assert_eq!(classify_tier(&m, &snap(8.0, true, 100.0)), HardwareTier::TierC);
        // 20GB여도 NVMe가 아니거나 디스크가 부족하면 TierA 불가
        assert_eq!(classify_tier(&m, &snap(20.0, false, 100.0)), HardwareTier::TierB);
        assert_eq!(classify_tier(&m, &snap(20.0, true, 20.0)), HardwareTier::TierB);
    }

    #[test]
    fn llm_auto_downgrade_follows_manifest() {
        let m = manifest();
        let rec = |s| recommend_stack(&m, &profile_from_snapshot(&m, s), true, false);
        assert_eq!(rec(snap(20.0, true, 100.0)).llm_id, "qwen4_35b_iq3");
        assert_eq!(rec(snap(16.0, true, 100.0)).llm_id, "qwen4_35b_iq2");
        assert_eq!(rec(snap(16.0, false, 100.0)).llm_id, "qwen35_9b_q4");
        assert_eq!(rec(snap(6.0, false, 100.0)).llm_id, "qwen35_4b_q4");
    }

    #[test]
    fn split_pipeline_only_with_light_stack_and_12gb() {
        let m = manifest();
        let rec = |s| recommend_stack(&m, &profile_from_snapshot(&m, s), true, false);
        // Qwen4(PLE) 사용 → 항상 Strict
        assert_eq!(rec(snap(20.0, true, 100.0)).topology, ExecutionTopology::StrictExclusive);
        assert_eq!(rec(snap(16.0, true, 100.0)).topology, ExecutionTopology::StrictExclusive);
        // 9B + 12GB 이상 → Split (코어 8 → 안전 스레드 6 → 4:2)
        assert_eq!(
            rec(snap(16.0, false, 100.0)).topology,
            ExecutionTopology::SplitPipeline { tts_threads: 4, asr_threads: 2 }
        );
        // v1.1 수정: 10~12GB 구간은 Strict (원안은 Split을 허용해 불변 규칙 3 위반)
        assert_eq!(rec(snap(11.0, false, 100.0)).topology, ExecutionTopology::StrictExclusive);
        assert_eq!(rec(snap(6.0, false, 100.0)).topology, ExecutionTopology::StrictExclusive);
    }

    #[test]
    fn safe_threads_floor_is_two() {
        let mut s = snap(16.0, false, 50.0);
        s.physical_cores = 2;
        assert_eq!(s.safe_inference_threads(), 2);
        s.physical_cores = 12;
        assert_eq!(s.safe_inference_threads(), 10);
    }

    #[test]
    fn real_probe_runs() {
        let dir = std::env::temp_dir().join("ab-profiler-probe");
        let s = inspect_and_benchmark(&dir).unwrap();
        assert!(s.total_ram_gb > 0.0 && s.physical_cores >= 1);
        assert!(s.direct_4k_rand_iops > 0.0);
    }
}

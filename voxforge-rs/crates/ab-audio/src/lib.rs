pub mod resample;
pub mod subtitle;
pub mod wav;

use ab_core::models::EmotionTag;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::f32::consts::PI;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::process::Command;

pub const INTERNAL_SR: u32 = 24_000;
pub const VERIFIER_SR: u32 = 16_000;

pub fn apply_cosine_fade(samples: &mut [f32], sample_rate: u32, fade_ms: u32) {
    let n = ((sample_rate as usize * fade_ms as usize) / 1000).min(samples.len() / 2);
    for i in 0..n {
        let gain = 0.5 * (1.0 - (PI * i as f32 / n as f32).cos());
        samples[i] *= gain;
        let tail = samples.len() - 1 - i;
        samples[tail] *= gain;
    }
}

pub fn apply_emotion_gain(samples: &mut [f32], emotion: EmotionTag) {
    let db = match emotion {
        EmotionTag::Soft => -3.0f32,
        EmotionTag::Intense => 2.0f32,
        _ => 0.0f32,
    };
    let linear = 10.0f32.powf(db / 20.0);
    for s in samples.iter_mut() {
        let v = *s * linear;
        *s = if v.abs() > 0.95 { v.tanh() * 0.98 } else { v };
    }
}

pub fn generate_comfort_noise(duration_ms: u32, sample_rate: u32, seed: u64) -> Vec<f32> {
    let len = (sample_rate as u64 * duration_ms as u64 / 1000) as usize;
    let amp = 10.0f32.powf(-68.0 / 20.0);
    let mut state = seed.max(1);
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let u = ((state >> 33) as f32 / (u32::MAX as f32)) * 2.0 - 1.0;
        out.push(u * amp);
    }
    out
}

#[derive(Deserialize)]
struct LoudnormStats {
    input_i: String,
    input_tp: String,
    input_lra: String,
    input_thresh: String,
    target_offset: String,
}

/// 챕터 WAV → 진정한 2-Pass 선형 loudnorm(-18 LUFS, -1.5 dBTP) M4A 인코딩.
///
/// v1.1 수정: (1) loudnorm은 출력을 192kHz로 업샘플하므로 `-ar 24000 -ac 1`을 명시하지 않으면 96kHz AAC가 만들어진다.
/// (2) 1-Pass 통계가 `-inf` 등 비유한값이면(무음 챕터) 2-Pass가 실패하므로 명시적 오류로 처리한다.
/// (3) 실패 시 ffmpeg stderr 꼬리를 오류에 포함한다.
pub fn encode_chapter_m4a_2pass(wav_path: &Path, m4a_out: &Path) -> Result<()> {
    let p1 = { use ab_core::proc::Quiet; Command::new("ffmpeg").quiet() }
        .args(["-hide_banner", "-nostats", "-y", "-i"])
        .arg(wav_path)
        .args(["-af", "loudnorm=I=-18:TP=-1.5:LRA=11:print_format=json", "-f", "null", "-"])
        .output()
        .context("FFmpeg 실행 실패 (ffmpeg가 PATH에 있어야 합니다)")?;
    let stderr = String::from_utf8_lossy(&p1.stderr);
    let json_start = stderr.rfind('{').context("loudnorm JSON 시작 미발견")?;
    let json_end = stderr.rfind('}').context("loudnorm JSON 끝 미발견")?;
    let stats: LoudnormStats = serde_json::from_str(&stderr[json_start..=json_end])?;
    for v in [&stats.input_i, &stats.input_tp, &stats.input_lra, &stats.input_thresh, &stats.target_offset] {
        anyhow::ensure!(v.parse::<f64>().is_ok_and(f64::is_finite), "loudnorm 1-Pass 통계가 비유한값({v}): 무음 챕터이거나 입력이 너무 짧습니다");
    }

    let filter = format!(
        "loudnorm=I=-18:TP=-1.5:LRA=11:measured_I={}:measured_TP={}:measured_LRA={}:measured_thresh={}:offset={}:linear=true",
        stats.input_i, stats.input_tp, stats.input_lra, stats.input_thresh, stats.target_offset
    );
    let out = { use ab_core::proc::Quiet; Command::new("ffmpeg").quiet() }
        .args(["-hide_banner", "-nostats", "-y", "-i"])
        .arg(wav_path)
        .args(["-af", &filter, "-ar", &INTERNAL_SR.to_string(), "-ac", "1", "-c:a", "aac", "-b:a", "96k"])
        .arg(m4a_out)
        .output()
        .context("FFmpeg 2-Pass 실행 실패")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let tail: String = err.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
        anyhow::bail!("FFmpeg 2-Pass 인코딩 오류 ({:?}):\n{}", out.status.code(), tail);
    }
    Ok(())
}

/// 수정된 챕터만 재인코딩 후 전체 M4B를 -c copy로 수 초 만에 리먹싱
pub fn remux_m4b_with_chapters(
    chapters: &[(String, &Path, u64)],
    output_m4b: &Path,
    work_dir: &Path,
) -> Result<()> {
    let concat_list = work_dir.join("concat_list.txt");
    let meta_file = work_dir.join("ffmetadata.txt");
    let mut list_f = File::create(&concat_list)?;
    let mut meta_f = File::create(&meta_file)?;
    writeln!(meta_f, ";FFMETADATA1")?;

    let mut cursor_ms = 0u64;
    for (title, path, dur_ms) in chapters {
        let escaped = path.to_string_lossy().replace('\\', "/").replace('\'', "'\\''");
        writeln!(list_f, "file '{}'", escaped)?;
        writeln!(
            meta_f,
            "[CHAPTER]\nTIMEBASE=1/1000\nSTART={}\nEND={}\ntitle={}",
            cursor_ms,
            cursor_ms + dur_ms,
            title.replace('\n', " ")
        )?;
        cursor_ms += dur_ms;
    }

    let status = { use ab_core::proc::Quiet; Command::new("ffmpeg").quiet() }
        .args([
            "-hide_banner", "-loglevel", "error", "-y", "-f", "concat", "-safe", "0", "-i", &concat_list.to_string_lossy(),
            "-i", &meta_file.to_string_lossy(),
            "-map_metadata", "1", "-c", "copy",
            &output_m4b.to_string_lossy(),
        ])
        .status()
        .context("FFmpeg M4B 리먹싱 실패")?;
    if !status.success() {
        anyhow::bail!("FFmpeg M4B 리먹싱 오류");
    }
    Ok(())
}

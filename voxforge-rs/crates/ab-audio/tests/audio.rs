//! M3 합격 ①②: 리샘플 길이 오차 < 1%, 2-Pass loudnorm 후 -18 ± 1 LUFS. (ffmpeg/ffprobe 필요)
use ab_audio::resample::resample_mono;
use ab_audio::wav::{read_wav_mono_f32, write_wav_f32};
use ab_audio::*;
use std::path::PathBuf;
use std::process::Command;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ab-audio-test-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

fn sine(sr: u32, secs: f32, hz: f32, amp: f32) -> Vec<f32> {
    (0..(sr as f32 * secs) as usize).map(|i| amp * (2.0 * std::f32::consts::PI * hz * i as f32 / sr as f32).sin()).collect()
}

/// 말소리 비슷한 신호: 음절 단위로 진폭이 오르내리는 톤 + 사이 무음.
fn speechlike(sr: u32, secs: f32, amp: f32) -> Vec<f32> {
    let n = (sr as f32 * secs) as usize;
    (0..n)
        .map(|i| {
            let t = i as f32 / sr as f32;
            let env = (0.5 + 0.5 * (2.0 * std::f32::consts::PI * 3.0 * t).sin()).powi(2);
            let carrier = (2.0 * std::f32::consts::PI * 180.0 * t).sin() + 0.5 * (2.0 * std::f32::consts::PI * 540.0 * t).sin();
            amp * env * carrier
        })
        .collect()
}

#[test]
fn resample_length_error_under_one_percent() {
    for (src, n_secs) in [(24_000u32, 5.0f32), (44_100, 5.0), (24_000, 0.37), (44_100, 12.34), (16_000, 1.0)] {
        let x = sine(src, n_secs, 440.0, 0.5);
        let y = resample_mono(&x, src, VERIFIER_SR).unwrap();
        let expected = x.len() as f64 * VERIFIER_SR as f64 / src as f64;
        let err = (y.len() as f64 - expected).abs() / expected;
        assert!(err < 0.01, "{src}→16k {n_secs}s: 길이 오차 {:.4}% (len {} vs {:.0})", err * 100.0, y.len(), expected);
    }
}

#[test]
fn resample_preserves_tail_and_level() {
    // 꼬리 보존: 마지막 0.1초에도 에너지가 있어야 한다(원안은 flush 누락으로 꼬리가 잘림).
    let x = sine(24_000, 2.0, 300.0, 0.5);
    let y = resample_mono(&x, 24_000, 16_000).unwrap();
    let tail = &y[y.len() - 1600..];
    let rms = (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt();
    assert!(rms > 0.3, "꼬리 RMS {rms}");
    let mid = &y[8000..24000];
    let mrms = (mid.iter().map(|s| s * s).sum::<f32>() / mid.len() as f32).sqrt();
    assert!((mrms - 0.5 / 2f32.sqrt()).abs() < 0.02, "레벨 변형 {mrms}");
}

fn measure_lufs(path: &std::path::Path) -> f64 {
    let out = Command::new("ffmpeg").args(["-nostats", "-i"]).arg(path).args(["-af", "ebur128=peak=true", "-f", "null", "-"]).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    let summary = &err[err.rfind("Integrated loudness").expect("ebur128 요약 없음")..];
    let line = summary.lines().find(|l| l.trim_start().starts_with("I:")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[test]
fn two_pass_loudnorm_hits_target() {
    // 10초 이상 신호 필수(짧으면 integrated LUFS가 불안정). 일부러 작은 음량으로 시작.
    for amp in [0.05f32, 0.4] {
        let wav = tmp(&format!("in_{amp}.wav"));
        let m4a = tmp(&format!("out_{amp}.m4a"));
        write_wav_f32(&wav, &speechlike(INTERNAL_SR, 20.0, amp), INTERNAL_SR).unwrap();
        encode_chapter_m4a_2pass(&wav, &m4a).unwrap();
        let lufs = measure_lufs(&m4a);
        assert!((lufs - -18.0).abs() <= 1.0, "amp {amp}: {lufs} LUFS");
    }
}

#[test]
fn chapters_remux_with_copy_and_metadata() {
    let work = tmp("m4b_work");
    std::fs::create_dir_all(&work).unwrap();
    let mut chapters = Vec::new();
    let mut paths = Vec::new();
    for i in 0..3 {
        let wav = work.join(format!("c{i}.wav"));
        let m4a = work.join(format!("ch_{i:03}.m4a"));
        write_wav_f32(&wav, &speechlike(INTERNAL_SR, 11.0, 0.3), INTERNAL_SR).unwrap();
        encode_chapter_m4a_2pass(&wav, &m4a).unwrap();
        paths.push(m4a);
    }
    for (i, p) in paths.iter().enumerate() {
        chapters.push((format!("제{}장", i + 1), p.as_path(), 11_000u64));
    }
    let out = work.join("book.m4b");
    remux_m4b_with_chapters(&chapters, &out, &work).unwrap();
    let probe = Command::new("ffprobe").args(["-v", "error", "-show_chapters", "-show_entries", "chapter=start_time:chapter_tags=title", "-of", "json"]).arg(&out).output().unwrap();
    let json: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    let ch = json["chapters"].as_array().unwrap();
    assert_eq!(ch.len(), 3);
    assert_eq!(ch[1]["tags"]["title"], "제2장");
    let (samples, sr) = read_back_duration(&out);
    assert!((samples as f64 / sr as f64 - 33.0).abs() < 1.0, "총 길이 {}", samples as f64 / sr as f64);
}

fn read_back_duration(m4b: &std::path::Path) -> (usize, u32) {
    let wav = m4b.with_extension("check.wav");
    assert!(Command::new("ffmpeg").args(["-y", "-i"]).arg(m4b).args(["-ac", "1"]).arg(&wav).status().unwrap().success());
    let (s, sr) = read_wav_mono_f32(&wav).unwrap();
    (s.len(), sr)
}

#[test]
fn fade_gain_noise_basics() {
    let mut x = vec![1.0f32; 2400];
    apply_cosine_fade(&mut x, 24_000, 10);
    assert!(x[0].abs() < 1e-6 && x[x.len() - 1].abs() < 1e-6 && (x[1200] - 1.0).abs() < 1e-6);
    let mut soft = vec![0.5f32; 100];
    apply_emotion_gain(&mut soft, ab_core::models::EmotionTag::Soft);
    assert!((soft[0] - 0.5 * 10f32.powf(-3.0 / 20.0)).abs() < 1e-5);
    let n1 = generate_comfort_noise(500, 24_000, 7);
    assert_eq!(n1, generate_comfort_noise(500, 24_000, 7)); // 결정론
    assert_eq!(n1.len(), 12_000);
    let peak = n1.iter().fold(0f32, |a, &b| a.max(b.abs()));
    assert!(peak <= 10f32.powf(-68.0 / 20.0) * 1.001 && peak > 0.0);
}

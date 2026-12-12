#[derive(Debug, Clone)]
pub struct DspReport {
    pub duration_sec: f32,
    pub rms_db: f32,
    pub clipping_ratio: f32,
    pub max_internal_silence_sec: f32,
    pub tail_energy_drop_abrupt: bool,
    pub spectral_flatness_anomaly: bool,
    pub reject_reason: Option<String>,
}

pub fn analyze_dsp(samples_16k: &[f32], syllable_count: usize) -> DspReport {
    let sample_rate = 16_000u32;
    let duration_sec = samples_16k.len() as f32 / sample_rate as f32;
    let sum_sq: f32 = samples_16k.iter().map(|s| s * s).sum();
    let rms = (sum_sq / samples_16k.len().max(1) as f32).sqrt();
    let rms_db = 20.0 * rms.max(1e-9).log10();

    let clipped = samples_16k.iter().filter(|&&s| s.abs() >= 0.995).count();
    let clipping_ratio = clipped as f32 / samples_16k.len().max(1) as f32;

    let win = 320usize; // 20ms @ 16kHz
    let frame_rms: Vec<f32> = samples_16k
        .chunks(win)
        .map(|f| (f.iter().map(|s| s * s).sum::<f32>() / f.len() as f32).sqrt())
        .collect();

    // 앞뒤 무음 여백 트리밍 후 유효 발화 구간 내부 무음만 검사
    let first_active = frame_rms.iter().position(|&r| r >= 0.015).unwrap_or(0);
    let last_active = frame_rms.iter().rposition(|&r| r >= 0.015).unwrap_or(0);
    let mut cur_sil = 0usize;
    let mut max_sil = 0usize;
    if last_active > first_active {
        for &r in &frame_rms[first_active..=last_active] {
            if r < 0.01 {
                cur_sil += 1;
                max_sil = max_sil.max(cur_sil);
            } else {
                cur_sil = 0;
            }
        }
    }
    let max_internal_silence_sec = max_sil as f32 * 0.02;

    let tail_energy_drop_abrupt = frame_rms
        .last()
        .map(|&last| last > 0.08 && last > rms * 0.65)
        .unwrap_or(false);

    let zc = samples_16k.windows(2).filter(|w| (w[0] >= 0.0) != (w[1] >= 0.0)).count();
    let zcr = zc as f32 / samples_16k.len().max(1) as f32;
    let spectral_flatness_anomaly = zcr > 0.42;

    let expected_min = if syllable_count < 3 { 0.15 } else { syllable_count as f32 / 8.5 };
    let expected_max = if syllable_count < 3 { 1.8 } else { (syllable_count as f32 / 1.8).max(2.5) };

    let mut reject_reason = None;
    if rms_db < -48.0 {
        reject_reason = Some("무음 또는 극저음량 청크".into());
    } else if clipping_ratio > 0.02 {
        reject_reason = Some(format!("파형 클리핑 과다 ({:.1}%)", clipping_ratio * 100.0));
    } else if duration_sec < expected_min || duration_sec > expected_max {
        reject_reason = Some(format!("음절 대비 길이 이상 ({:.2}s, 허용 {:.2}~{:.2}s)", duration_sec, expected_min, expected_max));
    } else if max_internal_silence_sec > 1.25 {
        reject_reason = Some(format!("내부 비정상 무음 ({:.2}s)", max_internal_silence_sec));
    } else if tail_energy_drop_abrupt {
        reject_reason = Some("말꼬리 에너지 급단절 감지".into());
    } else if spectral_flatness_anomaly {
        reject_reason = Some("고주파 금속성 보코더 잡음 감지".into());
    }

    DspReport {
        duration_sec,
        rms_db,
        clipping_ratio,
        max_internal_silence_sec,
        tail_energy_drop_abrupt,
        spectral_flatness_anomaly,
        reject_reason,
    }
}

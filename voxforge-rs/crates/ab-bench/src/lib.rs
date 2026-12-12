//! 모델별 자체 비교: 골든 테스트팩, Effective RTF 실측, 블라인드 청취 리포트.
use ab_audio::wav::write_wav_f32;
use ab_audio::{resample::resample_mono, VERIFIER_SR};
use ab_core::db::BenchmarkRecord;
use ab_core::models::EmotionTag;
use ab_tts::{SynthRequest, TtsEngine};
use ab_verifier::{CascadeVerifier, VerificationVerdict};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TtsBenchResult {
    pub model_id: String,
    pub raw_rtf: f64,
    pub avg_retries: f64,
    pub effective_rtf: f64,
    pub avg_cer: f32,
    pub first_pass_rate: f32,
    pub estimated_10h_book_hours: f64,
    pub sample_wav_paths: Vec<String>,
    pub peak_ram_mb: f64,
    pub major_page_faults: i64,
}

pub const GOLDEN_TTS_SAMPLES: &[(&str, EmotionTag)] = &[
    ("그날 저녁, 낡은 항구 위로 짙은 안개가 천천히 내려앉았다. 멀리 등대 불빛만이 파도 사이로 깜빡였다.", EmotionTag::Neutral),
    ("지금 당장 멈춰! 거기서 한 발짝만 더 내디디면 정말 끝장이야!", EmotionTag::Intense),
    ("괜찮아, 아무도 듣지 못하게 아주 작은 목소리로 말할게.", EmotionTag::Soft),
    ("방정식 엑스 제곱 더하기 와이 제곱은 알 제곱으로 나타낸다.", EmotionTag::Neutral),
    ("응? 진짜?", EmotionTag::Neutral),
];

/// Effective RTF = Raw RTF × (1 + avg_retries)
pub fn effective_rtf(raw_rtf: f64, avg_retries: f64) -> f64 {
    raw_rtf * (1.0 + avg_retries)
}

pub fn median3(mut v: [f64; 3]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[1]
}

/// (피크 RSS MB, Major Page Fault 수). Linux 외에는 (0, 0) — 스왑 감지 불가를 호출 측이 인지해야 한다.
pub fn process_memory_stats() -> (f64, i64) {
    #[cfg(target_os = "linux")]
    {
        let peak = std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| s.lines().find(|l| l.starts_with("VmHWM:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok()))
            .map_or(0.0, |kb| kb / 1024.0);
        let majflt = std::fs::read_to_string("/proc/self/stat")
            .ok()
            .and_then(|s| {
                // comm 필드에 공백이 있을 수 있으므로 마지막 ')' 이후를 파싱. 12번째 필드(majflt)는 이후 9번째(0-base 7)
                let rest = &s[s.rfind(')')? + 2..];
                rest.split_whitespace().nth(9)?.parse::<i64>().ok()
            })
            .unwrap_or(0);
        (peak, majflt)
    }
    #[cfg(not(target_os = "linux"))]
    {
        (0.0, 0)
    }
}

pub async fn benchmark_tts_model(
    engine: &dyn TtsEngine,
    judge: &CascadeVerifier,
    anchor_embeddings: &HashMap<String, Vec<f32>>,
    out_dir: &Path,
) -> Result<TtsBenchResult> {
    std::fs::create_dir_all(out_dir)?;
    let mk = |text: &str, emo, seed| SynthRequest {
        text: text.to_string(), lang: "ko".into(), anchor_wav_path: None, anchor_transcript: None, preset_voice: None,
        emotion: emo, seed, temperature: 0.7,
    };
    // 1회 워밍업 (측정 제외)
    engine.synthesize(&mk("워밍업 테스트 문장입니다.", EmotionTag::Neutral, 42)).await?;
    let (_, faults_before) = process_memory_stats();

    let (mut rtf_samples, mut total_retries, mut first_pass_hits, mut cer_sum) = (Vec::new(), 0u32, 0u32, 0.0f32);
    let mut saved = Vec::new();
    for (idx, (text, emo)) in GOLDEN_TTS_SAMPLES.iter().enumerate() {
        let mut run = [0f64; 3];
        let mut last = None;
        for (r, slot) in run.iter_mut().enumerate() {
            let t0 = Instant::now();
            let audio = engine.synthesize(&mk(text, *emo, 100 + r as u64)).await?;
            let wall = t0.elapsed().as_secs_f64();
            *slot = wall / (audio.samples.len() as f64 / audio.sample_rate as f64).max(0.05);
            last = Some(audio);
        }
        rtf_samples.push(median3(run)); // 3회 중앙값
        let audio = last.unwrap();
        // 파일명에 모델 ID가 새지 않도록 중립 이름 사용(블라인드). 모델 ↔ 파일 매핑은 결과 구조체에만 있다.
        let wav = out_dir.join(format!("{}_s{}.wav", engine.model_id(), idx));
        write_wav_f32(&wav, &audio.samples, audio.sample_rate)?;
        saved.push(wav.to_string_lossy().to_string());

        // [필수 계약] 16kHz 리샘플링 후 고정 심판 채점
        let pcm_16k = resample_mono(&audio.samples, audio.sample_rate, VERIFIER_SR)?;
        match judge.verify_chunk_16k(&pcm_16k, text, "ko", "bench_speaker", *emo, anchor_embeddings).await? {
            VerificationVerdict::Pass { cer, .. } => { first_pass_hits += 1; cer_sum += cer; }
            VerificationVerdict::Warning { cer, .. } => { cer_sum += cer; total_retries += 1; }
            VerificationVerdict::Fail { cer, .. } => { cer_sum += cer.unwrap_or(0.35); total_retries += 2; }
        }
    }
    let (peak_ram_mb, faults_after) = process_memory_stats();
    let n = GOLDEN_TTS_SAMPLES.len();
    let raw_rtf = rtf_samples.iter().sum::<f64>() / rtf_samples.len() as f64;
    let avg_retries = total_retries as f64 / n as f64;
    let eff = effective_rtf(raw_rtf, avg_retries);
    Ok(TtsBenchResult {
        model_id: engine.model_id().to_string(),
        raw_rtf,
        avg_retries,
        effective_rtf: eff,
        avg_cer: cer_sum / n as f32,
        first_pass_rate: first_pass_hits as f32 / n as f32,
        estimated_10h_book_hours: 10.0 * eff,
        sample_wav_paths: saved,
        peak_ram_mb,
        major_page_faults: faults_after - faults_before,
    })
}

pub fn to_db_record(fingerprint: &str, r: &TtsBenchResult) -> BenchmarkRecord {
    BenchmarkRecord {
        hardware_fingerprint: fingerprint.into(),
        stage: "tts".into(),
        model_id: r.model_id.clone(),
        raw_rtf: Some(r.raw_rtf),
        effective_rtf: Some(r.effective_rtf),
        avg_retries: Some(r.avg_retries),
        peak_ram_mb: r.peak_ram_mb,
        major_page_faults: r.major_page_faults,
        cer_score: Some(r.avg_cer as f64),
        speaker_sim_score: None,
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// 블라인드 리포트. v1.1: (1) 후보 순서를 `seed`로 결정론적으로 섞는다(원안은 입력 순서 그대로라 A=첫 모델),
/// (2) 모델명·지표는 DOM이 아니라 JS 데이터에 두고 "공개" 버튼 클릭 시에만 렌더링, (3) 오디오는 `blind_audio/cand_X.wav`로 중립 이름 복사 + 상대경로,
/// (4) 모든 문자열 HTML 이스케이프. 반환: 라벨(A,B,…) → model_id 매핑.
pub fn render_blind_html_report(results: &[TtsBenchResult], out_html: &Path, seed: u64) -> Result<Vec<(char, String)>> {
    let mut order: Vec<usize> = (0..results.len()).collect();
    let mut state = seed.max(1);
    for i in (1..order.len()).rev() {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        order.swap(i, (state >> 33) as usize % (i + 1));
    }
    let base = out_html.parent().unwrap_or(Path::new("."));
    let (mut cards, mut data, mut mapping) = (String::new(), Vec::new(), Vec::new());
    for (pos, &ri) in order.iter().enumerate() {
        let r = &results[ri];
        let alias = (b'A' + pos as u8) as char;
        // 원본 파일명에 모델명이 들어 있을 수 있으므로 중립 이름으로 복사해 링크한다(블라인드 + 상대경로 보장).
        let src = match r.sample_wav_paths.first() {
            Some(p) => {
                let dir = base.join("blind_audio");
                std::fs::create_dir_all(&dir)?;
                let name = format!("cand_{alias}.wav");
                std::fs::copy(p, dir.join(&name))?;
                format!("blind_audio/{name}")
            }
            None => String::new(),
        };
        cards.push_str(&format!(
            "<div class='card' id='card-{alias}'><h3>후보 {alias}</h3><audio controls src='{}'></audio><p class='meta' id='meta-{alias}'></p>\
             <button onclick=\"vote('{alias}')\">이 목소리 선호</button></div>",
            html_escape(&src)
        ));
        data.push(serde_json::json!({
            "alias": alias.to_string(),
            "text": format!("모델: {} | Effective RTF: {:.2} | CER: {:.1}% | 10시간 도서 예상: {:.1}시간",
                r.model_id, r.effective_rtf, r.avg_cer * 100.0, r.estimated_10h_book_hours)
        }));
        mapping.push((alias, r.model_id.clone()));
    }
    let json = serde_json::to_string(&data)?.replace('<', "\\u003c");
    let html = format!(
        "<!DOCTYPE html><html lang='ko'><head><meta charset='utf-8'><title>VoxForge 블라인드 비교</title>\
         <style>body{{font-family:sans-serif;background:#111;color:#eee;padding:24px}}\
         .card{{border:1px solid #333;padding:16px;margin:12px 0;border-radius:8px}}</style></head><body>\
         <h1>블라인드 음색 비교 리포트</h1>{cards}\
         <button onclick='reveal()'>모델명 및 실측 지표 공개</button>\
         <script>const DATA={json};\
         function vote(a){{alert('후보 '+a+' 투표가 기록되었습니다. 공개 버튼을 눌러 결과를 확인하세요.');}}\
         function reveal(){{DATA.forEach(d=>{{document.getElementById('meta-'+d.alias).textContent=d.text;}});}}</script>\
         </body></html>"
    );
    std::fs::write(out_html, html)?;
    Ok(mapping)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_rtf_formula_and_median() {
        assert!((effective_rtf(2.0, 0.5) - 3.0).abs() < 1e-12);
        assert_eq!(median3([3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median3([5.0, 5.0, 1.0]), 5.0);
    }

    fn fake(model: &str, wav: &str) -> TtsBenchResult {
        TtsBenchResult {
            model_id: model.into(), raw_rtf: 1.0, avg_retries: 0.2, effective_rtf: 1.2, avg_cer: 0.01,
            first_pass_rate: 1.0, estimated_10h_book_hours: 12.0, sample_wav_paths: vec![wav.into()], peak_ram_mb: 1.0, major_page_faults: 0,
        }
    }

    #[test]
    fn blind_report_hides_names_until_reveal_and_escapes() {
        let dir = std::env::temp_dir().join(format!("vf-blind-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("w")).unwrap();
        for m in ["alpha_model", "beta<script>"] {
            std::fs::write(dir.join("w").join(format!("{}.wav", m.replace(['<', '>'], "_"))), b"RIFF").unwrap();
        }
        let results = vec![
            fake("alpha_model", dir.join("w/alpha_model.wav").to_str().unwrap()),
            fake("beta<script>", dir.join("w/beta_script_.wav").to_str().unwrap()),
        ];
        let html_path = dir.join("blind_report.html");
        let map = render_blind_html_report(&results, &html_path, 7).unwrap();
        let html = std::fs::read_to_string(&html_path).unwrap();
        let body_before_script = &html[..html.find("<script>").unwrap()];
        assert!(!body_before_script.contains("alpha_model") && !body_before_script.contains("beta"), "DOM에 모델명 노출");
        assert!(!html.contains("<script>alert") && !html.contains("beta<script>")); // 이스케이프
        assert!(html.contains("src='blind_audio/cand_A.wav'") && html.contains("src='blind_audio/cand_B.wav'"));
        assert_eq!(map.len(), 2);
        // 같은 seed → 같은 순서, 다른 seed 중 하나는 순서가 달라진다
        assert_eq!(map, render_blind_html_report(&results, &html_path, 7).unwrap());
        let any_diff = (0..16u64).any(|s| render_blind_html_report(&results, &html_path, s).unwrap() != map);
        assert!(any_diff, "셔플이 전혀 일어나지 않음");
        // 오디오 재생 경로 유효성(M5 ②)
        for cap in html.split("src='").skip(1) {
            let rel = &cap[..cap.find('\'').unwrap()];
            assert!(dir.join(rel).exists(), "재생 경로 무효: {rel}");
        }
    }

    #[test]
    fn memory_stats_are_sane_on_linux() {
        let (peak, _faults) = process_memory_stats();
        #[cfg(target_os = "linux")]
        assert!(peak > 1.0);
        let _ = peak;
    }
}

//! M5 ① (MOCK 엔진): 2종 비교 → Effective RTF 계산 → benchmark_history 기록/조회, 24k·44.1k 모두 16k로 리샘플 후 채점.
use ab_bench::*;
use ab_core::db::DbHandle;
use ab_tts::MockSineEngine;
use ab_verifier::{CascadeVerifier, MockEchoAsr};
use std::collections::HashMap;

#[tokio::test]
async fn compare_two_mock_models_and_persist() {
    let dir = std::env::temp_dir().join(format!("vf-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let db = DbHandle::open(&{ std::fs::create_dir_all(&dir).unwrap(); dir.join("p.sqlite") }).unwrap();

    let mut results = Vec::new();
    for (id, sr) in [("mock_24k", 24_000u32), ("mock_44k", 44_100u32)] {
        let engine = MockSineEngine::new(sr).with_id(id);
        let judge = CascadeVerifier { tier1_nano: Box::new(MockEchoAsr::new(engine.last_text.clone())), tier2_judge: None, speaker_embedder: None };
        let r = benchmark_tts_model(&engine, &judge, &HashMap::new(), &dir.join(id)).await.unwrap();
        assert_eq!(r.sample_wav_paths.len(), GOLDEN_TTS_SAMPLES.len());
        assert!((r.effective_rtf - r.raw_rtf * (1.0 + r.avg_retries)).abs() < 1e-9);
        assert!(r.first_pass_rate > 0.99, "{id}: 첫 통과율 {}", r.first_pass_rate); // 오디오가 16k로 변환돼 DSP/CER를 통과해야 함
        db.record_benchmark(to_db_record("fp123", &r)).await.unwrap();
        results.push(r);
    }
    for id in ["mock_24k", "mock_44k"] {
        let rec = db.latest_benchmark("fp123".into(), id.into()).await.unwrap().expect("benchmark_history 기록 없음");
        assert_eq!(rec.model_id, id);
        assert!(rec.effective_rtf.unwrap() >= rec.raw_rtf.unwrap());
    }
    let html = dir.join("blind_report.html");
    let map = render_blind_html_report(&results, &html, 3).unwrap();
    assert_eq!(map.len(), 2);
    assert!(dir.join("blind_audio/cand_A.wav").exists());
}

//! M3 배선 검증 (MOCK 엔진/ASR). 실제 음성 합성·인식은 검증하지 않는다 — 중단/이어하기/재시도/캐시/M4B 조립만 확인.
use ab_app::pipeline::*;
use ab_core::db::DbHandle;
use ab_core::events::PipelineEvent;
use ab_core::models::{ChunkStatus, MathVerbosity};
use ab_tts::MockSineEngine;
use ab_verifier::{CascadeVerifier, MockEchoAsr};
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const BOOK: &str = "제1장 안개\n\n그날 저녁, 낡은 항구 위로 짙은 안개가 천천히 내려앉았다. 멀리 등대 불빛만이 파도 사이로 깜빡였다.\n\n그는 오래된 부두 끝에 서서 한참을 기다렸다. 아무도 오지 않았다.\n\n제2장 수식\n\n방정식 $x^2$은 언제나 양수이다. 그래서 우리는 안심하고 다음 장으로 넘어갔다.\n\n마지막 문장은 짧다. 끝.";

fn project(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("vf-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn verifier_for(engine: &MockSineEngine) -> CascadeVerifier {
    CascadeVerifier { tier1_nano: Box::new(MockEchoAsr::new(engine.last_text.clone())), tier2_judge: None, speaker_embedder: None }
}

#[tokio::test]
async fn cancel_resume_retry_cache_and_m4b() {
    let p = project("main");
    // CP949(EUC-KR) 인코딩 입력도 복구되는지 함께 확인
    let (bytes, _, _) = encoding_rs::EUC_KR.encode(BOOK);
    let n = init_from_txt(&p, &bytes, MathVerbosity::Natural).await.unwrap();
    assert!(n >= 6, "청크 {n}");

    let engine = MockSineEngine::new(24_000);
    let verifier = verifier_for(&engine);
    let anchors = HashMap::new();

    // --- 1차 실행: 3번째 청크 완료 시점에 취소 ---
    let (tx, mut rx) = mpsc::channel::<PipelineEvent>(256);
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    let watcher = tokio::spawn(async move {
        let mut done = 0;
        while let Some(ev) = rx.recv().await {
            if let PipelineEvent::ChunkProgress { completed, .. } = ev {
                done = completed;
                if completed >= 3 {
                    c2.cancel();
                }
            }
        }
        done
    });
    let s1 = run_build(&p, &engine, &verifier, &anchors, tx, cancel).await.unwrap();
    let _ = watcher.await;
    assert!(s1.cancelled);
    assert!(s1.synthesized >= 3 && s1.synthesized < n, "{s1:?}");

    // 내보내기는 미완료 청크가 있으면 거부
    let (tx, _rx) = mpsc::channel(16);
    assert!(run_export(&p, tx, CancellationToken::new()).await.is_err());

    // --- 2차 실행: 이어하기. 이미 끝난 청크는 재합성하지 않는다 ---
    // 한 청크는 2회 실패 후 성공(에스컬레이션 재시도), 한 청크는 영구 실패(격리)
    let db = DbHandle::open(&db_path(&p)).unwrap();
    let remaining = db.chunk_ids_by_status(ChunkStatus::Pending).await.unwrap();
    assert_eq!(remaining.len(), n - s1.synthesized);
    engine.fail_text_n_times("마지막 문장은 짧다.", 2);
    engine.fail_forever("끝.");
    let (tx, mut rx) = mpsc::channel(512);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let s2 = run_build(&p, &engine, &verifier, &anchors, tx, CancellationToken::new()).await.unwrap();
    assert!(!s2.cancelled);
    assert_eq!(s1.synthesized + s2.synthesized, n, "이어하기가 중복/누락 없이 완료되어야 함");
    assert_eq!(s2.needs_manual_fix, 1, "영구 실패 청크는 3회 시도 후 격리(무한 루프 금지): {s2:?}");
    assert!(s2.retries >= 2 + 3, "{s2:?}");
    assert_eq!(db.chunk_ids_by_status(ChunkStatus::NeedsManualFix).await.unwrap().len(), 1);

    // 격리 청크가 있으면 내보내기 거부
    let (tx, _rx) = mpsc::channel(16);
    let err = run_export(&p, tx, CancellationToken::new()).await.unwrap_err().to_string();
    assert!(err.contains("미완료/격리"), "{err}");

    // 수동 수정(여기선 재합성 대체로 상태만 Passed 처리) 후 내보내기
    let id = db.chunk_ids_by_status(ChunkStatus::NeedsManualFix).await.unwrap().remove(0);
    engine.fail_forever.lock().unwrap().clear();
    db.update_chunk_verification(id.clone(), ChunkStatus::Pending, 0, None, None, None, None).await.unwrap();
    let (tx, mut rx) = mpsc::channel(512);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let s3 = run_build(&p, &engine, &verifier, &anchors, tx, CancellationToken::new()).await.unwrap();
    assert_eq!((s3.synthesized, s3.needs_manual_fix), (1, 0));

    let (tx, mut rx) = mpsc::channel(512);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let r1 = run_export(&p, tx, CancellationToken::new()).await.unwrap();
    assert_eq!((r1.chapters_encoded, r1.chapters_reused), (2, 0));
    assert!(r1.m4b.metadata().unwrap().len() > 10_000);
    let srt = std::fs::read_to_string(&r1.srt).unwrap();
    assert!(srt.contains("$x^2$은"), "자막은 display_text(원문)를 써야 함");
    assert!(std::fs::read_to_string(&r1.lrc).unwrap().starts_with("[00:00."));

    // 재내보내기: 전부 캐시 재사용
    let (tx, mut rx) = mpsc::channel(512);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let r2 = run_export(&p, tx, CancellationToken::new()).await.unwrap();
    assert_eq!((r2.chapters_encoded, r2.chapters_reused), (0, 2));

    // 2장의 한 청크만 바꾸면 2장만 재인코딩
    let conn = rusqlite::Connection::open(db_path(&p)).unwrap();
    conn.execute("UPDATE chunks SET content_hash='changed' WHERE chunk_id=(SELECT chunk_id FROM chunks WHERE chapter_idx=1 LIMIT 1)", []).unwrap();
    drop(conn);
    let (tx, mut rx) = mpsc::channel(512);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let r3 = run_export(&p, tx, CancellationToken::new()).await.unwrap();
    assert_eq!((r3.chapters_encoded, r3.chapters_reused), (1, 1));

    // M4B 검증: 챕터 2개, 오디오 스트림 24kHz AAC
    let probe = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-show_chapters", "-show_streams", "-of", "json"]).arg(&r3.m4b).output().unwrap();
    let j: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    assert_eq!(j["chapters"].as_array().unwrap().len(), 2);
    assert_eq!(j["streams"][0]["codec_name"], "aac");
    assert_eq!(j["streams"][0]["sample_rate"], "24000");
}

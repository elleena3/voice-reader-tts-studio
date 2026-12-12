//! M1 합격 ③: DbHandle 멀티 태스크 동시 갱신 데이터 손실 0건 + FK 예약 화자.
use ab_core::db::*;
use ab_core::models::*;

fn chunk(i: u32, speaker: &str) -> ScriptChunk {
    ScriptChunk {
        chunk_id: format!("c{i:04}"),
        chapter_idx: i / 50,
        seq_idx: i % 50,
        lang: "ko".into(),
        speaker_id: speaker.into(),
        speaker_confidence: 0.9,
        emotion: EmotionTag::Neutral,
        is_monologue: false,
        continuation: false,
        pause_after_ms: 300,
        text: TripleText { display_text: "원문".into(), tts_input_text: "원문".into(), verify_ref_text: "원문".into() },
        content_hash: format!("h{i}"),
        status: ChunkStatus::Pending,
        retry_count: 0,
        last_cer: None,
        last_speaker_sim: None,
        wav_path: None,
        word_timestamps_json: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_updates_lose_nothing() {
    let dir = std::env::temp_dir().join(format!("ab-db-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = DbHandle::open(&dir.join("p.sqlite")).unwrap();
    const N: u32 = 400;
    for i in 0..N {
        // 예약 화자(narrator/__ambiguous__/extra_xx)는 별도 시딩 없이 FK 통과해야 한다.
        let sp = match i % 3 {
            0 => NARRATOR_ID.to_string(),
            1 => AMBIGUOUS_ID.to_string(),
            _ => extra_pool_id(1 + (i as usize % EXTRA_POOL_SIZE)),
        };
        db.upsert_chunk(chunk(i, &sp)).await.unwrap();
    }
    let mut tasks = Vec::new();
    for i in 0..N {
        let db = db.clone();
        tasks.push(tokio::spawn(async move {
            db.update_chunk_verification(format!("c{i:04}"), ChunkStatus::Passed, (i % 4) as u8, Some(0.01), None, Some(format!("/w/{i}.wav")), None)
                .await
                .unwrap();
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    let passed = db.chunk_ids_by_status(ChunkStatus::Passed).await.unwrap();
    assert_eq!(passed.len(), N as usize, "동시 갱신 중 유실 발생");
    assert_eq!(db.chunk_ids_by_status(ChunkStatus::Pending).await.unwrap().len(), 0);
    assert_eq!(db.chunk_status("c0007".into()).await.unwrap(), Some((ChunkStatus::Passed, 3)));
}

#[tokio::test]
async fn resume_keeps_progress_only_if_hash_same() {
    let db = DbHandle::open(&std::env::temp_dir().join(format!("ab-db-resume-{}.sqlite", std::process::id()))).unwrap();
    db.upsert_chunk(chunk(1, NARRATOR_ID)).await.unwrap();
    db.update_chunk_verification("c0001".into(), ChunkStatus::Passed, 0, Some(0.0), None, Some("a.wav".into()), None).await.unwrap();
    db.upsert_chunk(chunk(1, NARRATOR_ID)).await.unwrap(); // 동일 해시 → 보존
    assert_eq!(db.chunk_status("c0001".into()).await.unwrap().unwrap().0, ChunkStatus::Passed);
    let mut changed = chunk(1, NARRATOR_ID);
    changed.content_hash = "다른해시".into();
    db.upsert_chunk(changed).await.unwrap(); // 텍스트 변경 → Pending 초기화
    assert_eq!(db.chunk_status("c0001".into()).await.unwrap().unwrap().0, ChunkStatus::Pending);
}

#[tokio::test]
async fn unknown_speaker_still_rejected_by_fk() {
    let db = DbHandle::open(&std::env::temp_dir().join(format!("ab-db-fk-{}.sqlite", std::process::id()))).unwrap();
    assert!(db.upsert_chunk(chunk(9, "no_such_character")).await.is_err());
}

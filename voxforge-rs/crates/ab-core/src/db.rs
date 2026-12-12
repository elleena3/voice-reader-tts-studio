//! 프로젝트 SQLite 저장소.
//!
//! v1.1 설계: `rusqlite::Connection`은 `!Sync`이므로 `std::sync::Mutex<ProjectDb>`로 감싸고,
//! 비동기 API는 모두 `spawn_blocking`에서 짧게 락을 잡는다(런타임 스레드에서 블로킹 I/O 금지).
use crate::models::*;
use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// 외래키 선행 삽입 문제를 피하기 위해 마이그레이션 시 항상 시딩되는 예약 화자.
pub const NARRATOR_ID: &str = "narrator";
pub const AMBIGUOUS_ID: &str = "__ambiguous__";
pub const EXTRA_POOL_SIZE: usize = 8;

pub fn extra_pool_id(n: usize) -> String {
    format!("extra_{:02}", n)
}

#[derive(Clone)]
pub struct DbHandle {
    inner: Arc<Mutex<ProjectDb>>,
}

impl DbHandle {
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self { inner: Arc::new(Mutex::new(ProjectDb::open(path)?)) })
    }

    async fn run<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&ProjectDb) -> Result<T> + Send + 'static,
    {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let guard = inner.lock().map_err(|_| anyhow!("DB 뮤텍스 poisoned"))?;
            f(&guard)
        })
        .await?
    }

    pub async fn upsert_character(&self, c: CharacterProfile) -> Result<()> {
        self.run(move |db| db.upsert_character(&c)).await
    }

    pub async fn upsert_chunk(&self, c: ScriptChunk) -> Result<()> {
        self.run(move |db| db.upsert_chunk(&c)).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_chunk_verification(
        &self,
        chunk_id: String,
        status: ChunkStatus,
        retry_count: u8,
        cer: Option<f32>,
        sim: Option<f32>,
        wav_path: Option<String>,
        timestamps_json: Option<String>,
    ) -> Result<()> {
        self.run(move |db| {
            db.update_chunk_verification(
                &chunk_id, status, retry_count, cer, sim, wav_path.as_deref(), timestamps_json.as_deref(),
            )
        })
        .await
    }

    pub async fn chunk_status(&self, chunk_id: String) -> Result<Option<(ChunkStatus, u8)>> {
        self.run(move |db| db.chunk_status(&chunk_id)).await
    }

    pub async fn chunk_ids_by_status(&self, status: ChunkStatus) -> Result<Vec<String>> {
        self.run(move |db| db.chunk_ids_by_status(status)).await
    }

    pub async fn count_chunks(&self) -> Result<usize> {
        self.run(|db| db.count_chunks()).await
    }

    pub async fn character_exists(&self, id: String) -> Result<bool> {
        self.run(move |db| db.character_exists(&id)).await
    }

    pub async fn record_benchmark(&self, rec: BenchmarkRecord) -> Result<()> {
        self.run(move |db| db.record_benchmark(&rec)).await
    }

    pub async fn latest_benchmark(&self, fingerprint: String, model_id: String) -> Result<Option<BenchmarkRecord>> {
        self.run(move |db| db.latest_benchmark(&fingerprint, &model_id)).await
    }

    pub async fn upsert_chapter_cache(&self, idx: u32, title: String, hash: String, m4a: String, dur_ms: u64) -> Result<()> {
        self.run(move |db| db.upsert_chapter_cache(idx, &title, &hash, &m4a, dur_ms)).await
    }

    pub async fn chapter_cache(&self, idx: u32) -> Result<Option<(String, String, u64)>> {
        self.run(move |db| db.chapter_cache(idx)).await
    }
}

#[derive(Debug, Clone)]
pub struct BenchmarkRecord {
    pub hardware_fingerprint: String,
    pub stage: String,
    pub model_id: String,
    pub raw_rtf: Option<f64>,
    pub effective_rtf: Option<f64>,
    pub avg_retries: Option<f64>,
    pub peak_ram_mb: f64,
    pub major_page_faults: i64,
    pub cer_score: Option<f64>,
    pub speaker_sim_score: Option<f64>,
}

pub struct ProjectDb {
    conn: Connection,
}

impl ProjectDb {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;",
        )?;
        let db = Self { conn };
        db.migrate()?;
        db.seed_reserved_speakers()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS project_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS characters (
                canonical_id TEXT PRIMARY KEY,
                display_name TEXT NOT NULL,
                aliases_json TEXT NOT NULL,
                role_type TEXT NOT NULL,
                gender TEXT NOT NULL,
                age_band TEXT NOT NULL,
                voice_prompt TEXT NOT NULL,
                anchor_wav_path TEXT NOT NULL,
                anchor_transcript TEXT NOT NULL,
                anchor_embedding BLOB,
                intense_anchor_path TEXT,
                soft_anchor_path TEXT,
                preset_fallback TEXT,
                fixed_seed INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS chunks (
                chunk_id TEXT PRIMARY KEY,
                chapter_idx INTEGER NOT NULL,
                seq_idx INTEGER NOT NULL,
                lang TEXT NOT NULL,
                speaker_id TEXT NOT NULL,
                speaker_confidence REAL NOT NULL,
                emotion TEXT NOT NULL,
                is_monologue INTEGER NOT NULL,
                continuation INTEGER NOT NULL,
                pause_after_ms INTEGER NOT NULL,
                display_text TEXT NOT NULL,
                tts_input_text TEXT NOT NULL,
                verify_ref_text TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                status TEXT NOT NULL,
                retry_count INTEGER NOT NULL DEFAULT 0,
                last_cer REAL,
                last_speaker_sim REAL,
                wav_path TEXT,
                word_timestamps_json TEXT,
                FOREIGN KEY(speaker_id) REFERENCES characters(canonical_id)
            );
            CREATE INDEX IF NOT EXISTS idx_chunks_chapter_seq ON chunks(chapter_idx, seq_idx);
            CREATE INDEX IF NOT EXISTS idx_chunks_status ON chunks(status);
            CREATE TABLE IF NOT EXISTS chapter_cache (
                chapter_idx INTEGER PRIMARY KEY,
                chapter_title TEXT NOT NULL,
                aggregate_hash TEXT NOT NULL,
                m4a_path TEXT NOT NULL,
                duration_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS benchmark_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                hardware_fingerprint TEXT NOT NULL,
                stage TEXT NOT NULL,
                model_id TEXT NOT NULL,
                raw_rtf REAL,
                effective_rtf REAL,
                avg_retries REAL,
                peak_ram_mb REAL NOT NULL,
                major_page_faults INTEGER NOT NULL,
                cer_score REAL,
                speaker_sim_score REAL,
                user_blind_votes INTEGER NOT NULL DEFAULT 0,
                measured_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS glossary_whitelist (
                term TEXT PRIMARY KEY,
                accepted_variants_json TEXT NOT NULL
            );",
        )?;
        Ok(())
    }

    fn seed_reserved_speakers(&self) -> Result<()> {
        let mut ids: Vec<(String, &str, &str)> = vec![
            (NARRATOR_ID.to_string(), "Narrator", "나레이터"),
            (AMBIGUOUS_ID.to_string(), "Narrator", "미확정 화자"),
        ];
        for n in 1..=EXTRA_POOL_SIZE {
            ids.push((extra_pool_id(n), "ExtraPool", "단역"));
        }
        for (id, role, name) in ids {
            self.conn.execute(
                "INSERT OR IGNORE INTO characters (canonical_id, display_name, aliases_json, role_type,
                    gender, age_band, voice_prompt, anchor_wav_path, anchor_transcript, fixed_seed)
                 VALUES (?1, ?2, '[]', ?3, 'unknown', 'unknown', '', '', '', 0)",
                params![id, name, role],
            )?;
        }
        Ok(())
    }

    pub fn upsert_character(&self, c: &CharacterProfile) -> Result<()> {
        let emb_bytes: Option<Vec<u8>> = c.anchor_embedding.as_ref().map(|v| {
            let mut buf = Vec::with_capacity(v.len() * 4);
            for f in v {
                buf.extend_from_slice(&f.to_le_bytes());
            }
            buf
        });
        self.conn.execute(
            "INSERT INTO characters (
                canonical_id, display_name, aliases_json, role_type, gender, age_band,
                voice_prompt, anchor_wav_path, anchor_transcript, anchor_embedding,
                intense_anchor_path, soft_anchor_path, preset_fallback, fixed_seed
            ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)
            ON CONFLICT(canonical_id) DO UPDATE SET
                display_name=excluded.display_name,
                aliases_json=excluded.aliases_json,
                role_type=excluded.role_type,
                gender=excluded.gender,
                age_band=excluded.age_band,
                voice_prompt=excluded.voice_prompt,
                anchor_wav_path=excluded.anchor_wav_path,
                anchor_transcript=excluded.anchor_transcript,
                anchor_embedding=excluded.anchor_embedding,
                intense_anchor_path=excluded.intense_anchor_path,
                soft_anchor_path=excluded.soft_anchor_path,
                preset_fallback=excluded.preset_fallback",
            params![
                c.canonical_id, c.display_name, serde_json::to_string(&c.aliases)?, c.role_type.as_str(),
                c.gender, c.age_band, c.voice_prompt, c.anchor_wav_path, c.anchor_transcript, emb_bytes,
                c.intense_anchor_path, c.soft_anchor_path, c.preset_fallback, c.fixed_seed as i64
            ],
        )?;
        Ok(())
    }

    pub fn character_exists(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM characters WHERE canonical_id=?1", [id], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// 이어하기 안전: 동일 `content_hash`면 진행 상태를 보존하고, 텍스트가 바뀌었으면 Pending으로 초기화한다.
    pub fn upsert_chunk(&self, c: &ScriptChunk) -> Result<()> {
        self.conn.execute(
            "INSERT INTO chunks (chunk_id, chapter_idx, seq_idx, lang, speaker_id, speaker_confidence, emotion,
                is_monologue, continuation, pause_after_ms, display_text, tts_input_text, verify_ref_text,
                content_hash, status, retry_count)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)
             ON CONFLICT(chunk_id) DO UPDATE SET
                chapter_idx=excluded.chapter_idx, seq_idx=excluded.seq_idx, lang=excluded.lang,
                speaker_id=excluded.speaker_id, speaker_confidence=excluded.speaker_confidence,
                emotion=excluded.emotion, is_monologue=excluded.is_monologue,
                continuation=excluded.continuation, pause_after_ms=excluded.pause_after_ms,
                display_text=excluded.display_text, tts_input_text=excluded.tts_input_text,
                verify_ref_text=excluded.verify_ref_text,
                status=CASE WHEN chunks.content_hash=excluded.content_hash THEN chunks.status ELSE 'Pending' END,
                retry_count=CASE WHEN chunks.content_hash=excluded.content_hash THEN chunks.retry_count ELSE 0 END,
                wav_path=CASE WHEN chunks.content_hash=excluded.content_hash THEN chunks.wav_path ELSE NULL END,
                content_hash=excluded.content_hash",
            params![
                c.chunk_id, c.chapter_idx, c.seq_idx, c.lang, c.speaker_id, c.speaker_confidence,
                format!("{:?}", c.emotion), c.is_monologue, c.continuation, c.pause_after_ms,
                c.text.display_text, c.text.tts_input_text, c.text.verify_ref_text,
                c.content_hash, c.status.as_str(), c.retry_count as i64
            ],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_chunk_verification(
        &self,
        chunk_id: &str,
        status: ChunkStatus,
        retry_count: u8,
        cer: Option<f32>,
        sim: Option<f32>,
        wav_path: Option<&str>,
        timestamps_json: Option<&str>,
    ) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE chunks SET status=?2, retry_count=?3, last_cer=?4, last_speaker_sim=?5,
             wav_path=COALESCE(?6, wav_path), word_timestamps_json=COALESCE(?7, word_timestamps_json)
             WHERE chunk_id=?1",
            params![chunk_id, status.as_str(), retry_count as i64, cer, sim, wav_path, timestamps_json],
        )?;
        anyhow::ensure!(n == 1, "존재하지 않는 chunk_id: {chunk_id}");
        Ok(())
    }

    pub fn chunk_status(&self, chunk_id: &str) -> Result<Option<(ChunkStatus, u8)>> {
        let r: Option<(String, i64)> = self
            .conn
            .query_row("SELECT status, retry_count FROM chunks WHERE chunk_id=?1", [chunk_id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        Ok(r.and_then(|(s, n)| ChunkStatus::parse(&s).map(|st| (st, n as u8))))
    }

    pub fn chunk_ids_by_status(&self, status: ChunkStatus) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT chunk_id FROM chunks WHERE status=?1 ORDER BY chapter_idx, seq_idx")?;
        let rows = stmt.query_map([status.as_str()], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn count_chunks(&self) -> Result<usize> {
        Ok(self.conn.query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get::<_, i64>(0))? as usize)
    }

    pub fn record_benchmark(&self, r: &BenchmarkRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO benchmark_history (hardware_fingerprint, stage, model_id, raw_rtf, effective_rtf,
                avg_retries, peak_ram_mb, major_page_faults, cer_score, speaker_sim_score, measured_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                r.hardware_fingerprint, r.stage, r.model_id, r.raw_rtf, r.effective_rtf, r.avg_retries,
                r.peak_ram_mb, r.major_page_faults, r.cer_score, r.speaker_sim_score,
                chrono::Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn latest_benchmark(&self, fingerprint: &str, model_id: &str) -> Result<Option<BenchmarkRecord>> {
        Ok(self
            .conn
            .query_row(
                "SELECT hardware_fingerprint, stage, model_id, raw_rtf, effective_rtf, avg_retries,
                        peak_ram_mb, major_page_faults, cer_score, speaker_sim_score
                 FROM benchmark_history WHERE hardware_fingerprint=?1 AND model_id=?2
                 ORDER BY id DESC LIMIT 1",
                params![fingerprint, model_id],
                |r| {
                    Ok(BenchmarkRecord {
                        hardware_fingerprint: r.get(0)?,
                        stage: r.get(1)?,
                        model_id: r.get(2)?,
                        raw_rtf: r.get(3)?,
                        effective_rtf: r.get(4)?,
                        avg_retries: r.get(5)?,
                        peak_ram_mb: r.get(6)?,
                        major_page_faults: r.get(7)?,
                        cer_score: r.get(8)?,
                        speaker_sim_score: r.get(9)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn upsert_chapter_cache(&self, idx: u32, title: &str, hash: &str, m4a: &str, dur_ms: u64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO chapter_cache (chapter_idx, chapter_title, aggregate_hash, m4a_path, duration_ms)
             VALUES (?1,?2,?3,?4,?5)
             ON CONFLICT(chapter_idx) DO UPDATE SET chapter_title=excluded.chapter_title,
                aggregate_hash=excluded.aggregate_hash, m4a_path=excluded.m4a_path,
                duration_ms=excluded.duration_ms",
            params![idx, title, hash, m4a, dur_ms as i64],
        )?;
        Ok(())
    }

    pub fn chapter_cache(&self, idx: u32) -> Result<Option<(String, String, u64)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT aggregate_hash, m4a_path, duration_ms FROM chapter_cache WHERE chapter_idx=?1",
                [idx],
                |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as u64)),
            )
            .optional()?)
    }
}

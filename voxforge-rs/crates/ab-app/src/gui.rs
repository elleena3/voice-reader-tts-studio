//! 로컬 웹 UI: `voxforge-gui`(더블클릭) → 127.0.0.1 서버 + 앱 창(Edge `--app`/기본 브라우저).
//! 외부로 노출하지 않으며(루프백 바인드), 브라우저가 닫히면(핑 중단) 스스로 종료한다.
use crate::pipeline::*;
use ab_core::db::DbHandle;
use ab_core::events::PipelineEvent;
use ab_core::models::{ChunkStatus, MathVerbosity};
use anyhow::{bail, Context, Result};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as AxPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub const PORT: u16 = 17321;
const INDEX: &str = include_str!("gui_index.html");

/// Supertonic-3 모델 파일(허깅페이스 `Supertone/supertonic-3`, OpenRAIL-M)과 대략 크기(진행률 표시용).
const ST3_FILES: &[(&str, u64)] = &[
    ("config.json", 4_000),
    ("onnx/tts.json", 8_253),
    ("onnx/unicode_indexer.json", 277_676),
    ("onnx/duration_predictor.onnx", 3_700_147),
    ("onnx/text_encoder.onnx", 36_416_150),
    ("onnx/vector_estimator.onnx", 256_534_781),
    ("onnx/vocoder.onnx", 101_424_195),
    ("voice_styles/F1.json", 292_046), ("voice_styles/F2.json", 292_423), ("voice_styles/F3.json", 290_794),
    ("voice_styles/F4.json", 291_808), ("voice_styles/F5.json", 291_479), ("voice_styles/M1.json", 291_748),
    ("voice_styles/M2.json", 292_055), ("voice_styles/M3.json", 290_198), ("voice_styles/M4.json", 291_522),
    ("voice_styles/M5.json", 291_469),
];
const ST3_BASE_URL: &str = "https://huggingface.co/Supertone/supertonic-3/resolve/main/";

const VOICES: &[(&str, &str)] = &[
    ("F1", "여성 1"), ("F2", "여성 2"), ("F3", "여성 3"), ("F4", "여성 4"), ("F5", "여성 5"),
    ("M1", "남성 1"), ("M2", "남성 2"), ("M3", "남성 3"), ("M4", "남성 4"), ("M5", "남성 5"),
];

#[derive(Clone)]
struct Job {
    kind: String,
    project: String,
    state: String, // running | done | error | cancelled
    completed: usize,
    total: usize,
    message: String,
    output: Option<String>,
    cancel: CancellationToken,
}

struct Inner {
    data_dir: PathBuf,
    models_dir: PathBuf,
    job: Mutex<Option<Job>>,
    last_ping: Mutex<Option<Instant>>,
    #[cfg(feature = "onnx")]
    engine: tokio::sync::Mutex<Option<(usize, Arc<ab_tts::supertonic::SupertonicEngine>)>>,
}
type App = Arc<Inner>;

pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("VOXFORGE_HOME") { return PathBuf::from(d); }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    if cfg!(windows) { home.join("Documents").join("VoxForge") } else { home.join("VoxForge") }
}

pub fn models_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("VOXFORGE_MODELS") { return PathBuf::from(d); }
    if let Some(d) = std::env::var_os("LOCALAPPDATA") { return PathBuf::from(d).join("VoxForge").join("models"); }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home.join(".local").join("share").join("voxforge").join("models")
}

fn st3_missing(models: &Path) -> Vec<&'static str> {
    ST3_FILES.iter().filter(|(f, _)| !models.join("st3").join(f).exists()).map(|(f, _)| *f).collect()
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()))
}

fn find_ffmpeg() -> bool {
    std::process::Command::new("ffmpeg").arg("-version").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

fn find_asr() -> Option<(PathBuf, PathBuf)> {
    let bin = exe_dir()?.join(if cfg!(windows) { "transcribe-cli.exe" } else { "transcribe-cli" });
    let model = models_dir().join("cohere-nano-q4.gguf");
    (bin.exists() && model.exists()).then_some((bin, model))
}

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({"error": msg.into()}))).into_response()
}

fn valid_name(n: &str) -> bool {
    let n = n.trim();
    !n.is_empty() && n.chars().count() <= 60 && n != "." && !n.contains("..")
        && n.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '(' | ')'))
}

fn project_path(app: &App, name: &str) -> Result<PathBuf, Response> {
    if !valid_name(name) { return Err(err(StatusCode::BAD_REQUEST, "프로젝트 이름에 쓸 수 없는 문자가 있습니다")); }
    let p = app.data_dir.join("projects").join(name.trim());
    if !db_path(&p).exists() { return Err(err(StatusCode::NOT_FOUND, "프로젝트를 찾을 수 없습니다")); }
    Ok(p)
}

fn set_job(app: &App, f: impl FnOnce(&mut Job)) {
    if let Some(j) = app.job.lock().unwrap().as_mut() { f(j); }
}

fn start_job(app: &App, kind: &str, project: &str) -> Result<CancellationToken, Response> {
    let mut g = app.job.lock().unwrap();
    if g.as_ref().is_some_and(|j| j.state == "running") {
        return Err(err(StatusCode::CONFLICT, "이미 진행 중인 작업이 있습니다"));
    }
    let cancel = CancellationToken::new();
    *g = Some(Job { kind: kind.into(), project: project.into(), state: "running".into(), completed: 0, total: 0, message: String::new(), output: None, cancel: cancel.clone() });
    Ok(cancel)
}

// ---------------------------------------------------------------- 핸들러
async fn index() -> Html<&'static str> { Html(INDEX) }

async fn ping(State(app): State<App>) -> &'static str {
    *app.last_ping.lock().unwrap() = Some(Instant::now());
    "ok"
}

async fn env_info(State(app): State<App>) -> Json<Value> {
    let missing = st3_missing(&app.models_dir);
    let ffmpeg = tokio::task::spawn_blocking(find_ffmpeg).await.unwrap_or(false);
    Json(json!({
        "version": crate::update::CURRENT,
        "data_dir": app.data_dir.display().to_string(),
        "models_dir": app.models_dir.display().to_string(),
        "tts_ready": cfg!(feature = "onnx") && missing.is_empty(),
        "tts_supported": cfg!(feature = "onnx"),
        "models_missing": missing.len(),
        "models_total_mb": ST3_FILES.iter().map(|(_, s)| s).sum::<u64>() / 1_000_000,
        "ffmpeg": ffmpeg,
        "asr": find_asr().is_some(),
        "voices": VOICES.iter().map(|(id, label)| json!({"id": id, "label": label})).collect::<Vec<_>>(),
    }))
}

async fn list_projects(State(app): State<App>) -> Json<Value> {
    let root = app.data_dir.join("projects");
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(&root) {
        for e in rd.flatten() {
            if db_path(&e.path()).exists() {
                let m4b = e.path().join("book.m4b").exists();
                out.push(json!({"name": e.file_name().to_string_lossy(), "exported": m4b}));
            }
        }
    }
    out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Json(json!({"projects": out}))
}

#[derive(Deserialize)]
struct NewProject { name: String, file: String }

async fn create_project(State(app): State<App>, Query(q): Query<NewProject>, body: Bytes) -> Response {
    if !valid_name(&q.name) { return err(StatusCode::BAD_REQUEST, "프로젝트 이름에 쓸 수 없는 문자가 있습니다(글자, 숫자, 공백, - _ . ( ) 만 가능)"); }
    let dir = app.data_dir.join("projects").join(q.name.trim());
    if dir.exists() { return err(StatusCode::CONFLICT, "같은 이름의 프로젝트가 이미 있습니다"); }
    if body.is_empty() { return err(StatusCode::BAD_REQUEST, "빈 파일입니다"); }
    let lower = q.file.to_lowercase();
    if let Err(e) = std::fs::create_dir_all(&dir) { return err(StatusCode::INTERNAL_SERVER_ERROR, format!("폴더 생성 실패: {e}")); }
    let res: Result<String> = async {
        if lower.ends_with(".epub") {
            let r = init_from_epub(&dir, &body, MathVerbosity::Natural, None).await?;
            Ok(format!("EPUB에서 {}개 문장 구간을 만들었습니다(그림 {}개는 읽지 않고 건너뜀).", r.chunks, r.dropped))
        } else if lower.ends_with(".txt") {
            let n = init_from_txt(&dir, &body, MathVerbosity::Natural).await?;
            Ok(format!("{n}개 문장 구간을 만들었습니다."))
        } else {
            bail!("지원하는 파일은 .txt, .epub 입니다")
        }
    }.await;
    match res {
        Ok(msg) => Json(json!({"ok": true, "message": msg})).into_response(),
        Err(e) => { let _ = std::fs::remove_dir_all(&dir); err(StatusCode::BAD_REQUEST, format!("{e:#}")) }
    }
}

async fn project_info(State(app): State<App>, AxPath(name): AxPath<String>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    let db = match DbHandle::open(&db_path(&p)) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let rows = match db.list_chunks(vec![]).await { Ok(r) => r, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut chapters = std::collections::BTreeSet::new();
    let mut problems = vec![];
    for r in &rows {
        *counts.entry(format!("{:?}", r.status)).or_default() += 1;
        chapters.insert(r.chapter_idx);
        if matches!(r.status, ChunkStatus::Warning | ChunkStatus::NeedsManualFix | ChunkStatus::AmbiguousSpeaker) && problems.len() < 200 {
            problems.push(json!({
                "id": r.chunk_id, "status": format!("{:?}", r.status), "text": r.display_text,
                "cer": r.last_cer, "has_audio": r.wav_path.is_some(),
            }));
        }
    }
    let chars: Vec<String> = db.list_characters().await.map(|v| v.into_iter().map(|c| c.canonical_id).collect()).unwrap_or_default();
    let settings = { let (v, st) = read_settings(&p); json!({"voice": v, "steps": st}) };
    Json(json!({
        "name": name, "chunks": rows.len(), "chapters": chapters.len(), "counts": counts,
        "problems": problems, "characters": chars, "exported": p.join("book.m4b").exists(), "mp3": p.join("book.mp3").exists(),
        "settings": settings,
    })).into_response()
}

#[derive(Deserialize)]
#[cfg_attr(not(feature = "onnx"), allow(dead_code))]
struct BuildQ { voice: Option<String>, steps: Option<usize> }

async fn start_build(State(app): State<App>, AxPath(name): AxPath<String>, Query(q): Query<BuildQ>) -> Response {
    #[cfg(not(feature = "onnx"))]
    { let _ = (&app, &name, &q); err(StatusCode::NOT_IMPLEMENTED, "이 빌드에는 음성 합성 엔진이 포함되어 있지 않습니다") }
    #[cfg(feature = "onnx")]
    {
        let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
        if !st3_missing(&app.models_dir).is_empty() { return err(StatusCode::PRECONDITION_FAILED, "먼저 음성 모델을 내려받으세요"); }
        let voice = q.voice.unwrap_or_else(|| "F2".into());
        if !VOICES.iter().any(|(v, _)| *v == voice) { return err(StatusCode::BAD_REQUEST, "알 수 없는 목소리"); }
        let cancel = match start_job(&app, "build", &name) { Ok(c) => c, Err(r) => return r };
        let _ = crate::studio::release_ambiguous(&p, None).await;
        let q_steps = q.steps.unwrap_or(5);
        let _ = std::fs::write(p.join("settings.json"), json!({"voice": voice, "steps": q_steps.clamp(2, 12)}).to_string());
        let app2 = app.clone();
        tokio::spawn(async move {
            let steps = q_steps.clamp(2, 12);
            let r = real_build(&app2, &p, &voice, steps, cancel.clone()).await;
            set_job(&app2, |j| match r {
                Ok(st) if st.cancelled => { j.state = "cancelled".into(); j.message = "중지했습니다. 다시 시작하면 이어서 변환합니다.".into(); }
                Ok(st) => { j.state = "done".into(); j.message = format!("완료: 통과 {} · 경고 {} · 수동 확인 필요 {}", st.passed, st.warned, st.needs_manual_fix); }
                Err(e) => { j.state = "error".into(); j.message = format!("{e:#}"); }
            });
        });
        Json(json!({"ok": true})).into_response()
    }
}

#[cfg(feature = "onnx")]
async fn load_engine(app: &App, steps: usize) -> Result<Arc<ab_tts::supertonic::SupertonicEngine>> {
    let mut g = app.engine.lock().await;
    if let Some((st, e)) = g.as_ref() { if *st == steps { return Ok(e.clone()); } }
    let dir = app.models_dir.join("st3");
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
    let e = tokio::task::spawn_blocking(move || {
        ab_tts::supertonic::init_runtime(None)?;
        ab_tts::supertonic::SupertonicEngine::load(&dir, threads, steps)
    }).await??;
    let e = Arc::new(e);
    *g = Some((steps, e.clone()));
    Ok(e)
}

/// 합성 엔진 + 검증기 한 벌. 받아쓰기 검증기가 없으면 "신호 검사만" 하는 검증기를 쓴다(화면에도 안내).
#[cfg(feature = "onnx")]
struct Rig { engine: Box<dyn ab_tts::TtsEngine>, verifier: ab_verifier::CascadeVerifier, voices: Vec<String> }

#[cfg(feature = "onnx")]
struct Shared(Arc<ab_tts::supertonic::SupertonicEngine>);
#[cfg(feature = "onnx")]
#[async_trait::async_trait]
impl ab_tts::TtsEngine for Shared {
    fn model_id(&self) -> &str { self.0.model_id() }
    fn supports_cloning(&self) -> bool { false }
    async fn synthesize(&self, r: &ab_tts::SynthRequest) -> Result<ab_tts::AudioBuffer> { self.0.synthesize(r).await }
}
/// 직전 합성 텍스트를 기록(에코 검증기용).
#[cfg(feature = "onnx")]
struct Recording { inner: Arc<ab_tts::supertonic::SupertonicEngine>, last: Arc<Mutex<String>> }
#[cfg(feature = "onnx")]
#[async_trait::async_trait]
impl ab_tts::TtsEngine for Recording {
    fn model_id(&self) -> &str { self.inner.model_id() }
    fn supports_cloning(&self) -> bool { false }
    async fn synthesize(&self, req: &ab_tts::SynthRequest) -> Result<ab_tts::AudioBuffer> {
        *self.last.lock().unwrap() = req.text.clone();
        self.inner.synthesize(req).await
    }
}

#[cfg(feature = "onnx")]
async fn build_rig(app: &App, steps: usize) -> Result<Rig> {
    let e = load_engine(app, steps).await?;
    let voices = e.voices();
    Ok(if let Some((bin, model)) = find_asr() {
        let asr = ab_verifier::transcribe_cli::TranscribeCliAsr { bin, model, threads: 2 };
        Rig { engine: Box::new(Shared(e)), verifier: ab_verifier::CascadeVerifier { tier1_nano: Box::new(asr), tier2_judge: None, speaker_embedder: None }, voices }
    } else {
        let last = Arc::new(Mutex::new(String::new()));
        Rig { engine: Box::new(Recording { inner: e, last: last.clone() }), verifier: ab_verifier::CascadeVerifier { tier1_nano: Box::new(ab_verifier::MockEchoAsr::new(last)), tier2_judge: None, speaker_embedder: None }, voices }
    })
}

#[cfg(feature = "onnx")]
async fn real_build(app: &App, project: &Path, voice: &str, steps: usize, cancel: CancellationToken) -> Result<BuildStats> {
    set_job(app, |j| j.message = "음성 엔진을 불러오는 중...".into());
    let rig = build_rig(app, steps).await?;
    assign_preset_voices(project, &rig.voices, voice).await?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(256);
    let app2 = app.clone();
    let progress = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            if let PipelineEvent::ChunkProgress { completed, total, .. } = ev {
                set_job(&app2, |j| { j.completed = completed; j.total = total; j.message = "소리 만드는 중...".into(); });
            }
        }
    });
    let st = run_build(project, rig.engine.as_ref(), &rig.verifier, &HashMap::new(), tx, cancel).await?;
    let _ = progress.await;
    Ok(st)
}


// ---------------------------------------------------------------- 2단계: 등장인물/목소리
async fn simple_split(State(app): State<App>, AxPath(name): AxPath<String>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    if app.job.lock().unwrap().as_ref().is_some_and(|j| j.state == "running") { return err(StatusCode::CONFLICT, "다른 작업이 진행 중입니다"); }
    match crate::analyze::run_analyze(&p, None, MathVerbosity::Natural, |_| {}).await {
        Ok(st) => Json(json!({"ok": true, "chunks": st.chunks})).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

fn char_json(c: &ab_core::models::CharacterProfile) -> Value {
    json!({"id": c.canonical_id, "name": c.display_name, "gender": c.gender, "age": c.age_band, "mood": c.voice_prompt, "voice": c.preset_fallback, "role": format!("{:?}", c.role_type)})
}

async fn list_characters(State(app): State<App>, AxPath(name): AxPath<String>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    let db = match DbHandle::open(&db_path(&p)) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let rows = db.list_chunks(vec![]).await.unwrap_or_default();
    let mut lines: HashMap<String, usize> = HashMap::new();
    for r in &rows { *lines.entry(r.speaker_id.clone()).or_default() += 1; }
    let chars = db.list_characters().await.unwrap_or_default();
    let out: Vec<Value> = chars.iter().map(|c| { let mut j = char_json(c); j["lines"] = json!(lines.get(&c.canonical_id).copied().unwrap_or(0)); j }).collect();
    Json(json!({"characters": out})).into_response()
}

#[derive(Deserialize)]
struct CharIn { id: Option<String>, name: String, gender: String, age: String, mood: String, voice: String }

async fn save_character(State(app): State<App>, AxPath(name): AxPath<String>, Json(c): Json<CharIn>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    let db = match DbHandle::open(&db_path(&p)) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let nm = c.name.trim().to_string();
    if nm.is_empty() || nm.chars().count() > 30 { return err(StatusCode::BAD_REQUEST, "이름을 1~30자로 적어 주세요"); }
    if !c.voice.is_empty() && !VOICES.iter().any(|(v, _)| *v == c.voice) { return err(StatusCode::BAD_REQUEST, "알 수 없는 목소리"); }
    let existing = db.list_characters().await.unwrap_or_default();
    let id = match &c.id {
        Some(id) if existing.iter().any(|e| &e.canonical_id == id) => id.clone(),
        _ => {
            let slug: String = nm.chars().filter(|ch| ch.is_alphanumeric()).collect();
            let mut id = format!("char_{slug}");
            let mut n = 2;
            while existing.iter().any(|e| e.canonical_id == id) { id = format!("char_{slug}{n}"); n += 1; }
            id
        }
    };
    let mut prof = existing.iter().find(|e| e.canonical_id == id).cloned().unwrap_or_else(|| ab_core::models::CharacterProfile {
        canonical_id: id.clone(), display_name: nm.clone(), aliases: vec![nm.clone()], role_type: ab_core::models::RoleType::Main,
        gender: "unknown".into(), age_band: String::new(), voice_prompt: String::new(), anchor_wav_path: String::new(), anchor_transcript: String::new(),
        anchor_embedding: None, intense_anchor_path: None, soft_anchor_path: None, preset_fallback: None, fixed_seed: nm.bytes().fold(7u64, |a, b| a.wrapping_mul(31).wrapping_add(b as u64)),
    });
    if prof.canonical_id != ab_core::db::NARRATOR_ID && prof.canonical_id != ab_core::db::AMBIGUOUS_ID { prof.display_name = nm.clone(); if !prof.aliases.contains(&nm) { prof.aliases.push(nm); } }
    prof.gender = c.gender; prof.age_band = c.age; prof.voice_prompt = c.mood;
    prof.preset_fallback = if c.voice.is_empty() { None } else { Some(c.voice) };
    match db.upsert_character(prof.clone()).await {
        Ok(()) => Json(json!({"ok": true, "character": char_json(&prof)})).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

// ---------------------------------------------------------------- 4단계: 파형 + 글자
#[derive(Deserialize)]
struct ChapterQ { chapter: Option<u32> }

async fn timeline(State(app): State<App>, AxPath(name): AxPath<String>, Query(q): Query<ChapterQ>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    let db = match DbHandle::open(&db_path(&p)) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let rows = db.list_chunks(vec![]).await.unwrap_or_default();
    let chapters = crate::studio::group_by_chapter(&rows);
    let titles: Vec<String> = std::fs::read_to_string(p.join("chapters.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let list: Vec<Value> = chapters.iter().map(|(i, r)| json!({"idx": i, "title": titles.get(*i as usize).cloned().unwrap_or_else(|| format!("{}장", i + 1)), "chunks": r.len()})).collect();
    let idx = q.chapter.unwrap_or_else(|| chapters.keys().next().copied().unwrap_or(0));
    let Some(crows) = chapters.get(&idx) else { return Json(json!({"chapters": list, "items": [], "peaks": [], "total_ms": 0, "chapter": idx})).into_response() };
    match crate::studio::build_chapter(crows, idx) {
        Ok((pcm, items)) => Json(json!({"chapters": list, "chapter": idx, "items": items, "peaks": crate::studio::peaks(&pcm, 1600), "total_ms": pcm.len() as u64 * 1000 / ab_audio::INTERNAL_SR as u64})).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

async fn chapter_wav(State(app): State<App>, AxPath((name, idx)): AxPath<(String, u32)>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    let db = match DbHandle::open(&db_path(&p)) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let rows = db.list_chunks(vec![]).await.unwrap_or_default();
    let chapters = crate::studio::group_by_chapter(&rows);
    let Some(crows) = chapters.get(&idx) else { return err(StatusCode::NOT_FOUND, "없는 챕터") };
    match crate::studio::build_chapter(crows, idx).and_then(|(pcm, _)| crate::studio::wav16_bytes(&pcm, ab_audio::INTERNAL_SR)) {
        Ok(b) => ([(header::CONTENT_TYPE, "audio/wav"), (header::CACHE_CONTROL, "no-store")], b).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

async fn listen(State(app): State<App>, AxPath((name, id)): AxPath<(String, String)>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    let Some((bin, model)) = find_asr() else {
        return err(StatusCode::PRECONDITION_FAILED, "받아쓰기 엔진(transcribe-cli)이 이 PC에 없어서 ‘다시 들어보기’를 할 수 없습니다");
    };
    let db = match DbHandle::open(&db_path(&p)) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let rows = db.list_chunks(vec![]).await.unwrap_or_default();
    let Some(row) = rows.iter().find(|r| r.chunk_id == id) else { return err(StatusCode::NOT_FOUND, "없는 문장") };
    let asr = ab_verifier::transcribe_cli::TranscribeCliAsr { bin, model, threads: 2 };
    match crate::studio::listen_chunk(&asr, row).await {
        Ok((heard, ops)) => Json(json!({"expected": row.verify_ref_text, "heard": heard, "ops": ops})).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

async fn start_edit(State(app): State<App>, AxPath(name): AxPath<String>, Json(spec): Json<crate::studio::EditSpec>) -> Response {
    #[cfg(not(feature = "onnx"))]
    { let _ = (&app, &name, &spec); err(StatusCode::NOT_IMPLEMENTED, "이 빌드에는 음성 합성 엔진이 포함되어 있지 않습니다") }
    #[cfg(feature = "onnx")]
    {
        let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
        if !st3_missing(&app.models_dir).is_empty() { return err(StatusCode::PRECONDITION_FAILED, "먼저 음성 모델을 내려받으세요"); }
        if let Some(v) = &spec.voice { if !VOICES.iter().any(|(x, _)| x == v) { return err(StatusCode::BAD_REQUEST, "알 수 없는 목소리"); } }
        let needs_ffmpeg = spec.speed != 1.0;
        if needs_ffmpeg && !tokio::task::spawn_blocking(find_ffmpeg).await.unwrap_or(false) { return err(StatusCode::PRECONDITION_FAILED, "속도 바꾸기에는 ffmpeg가 필요합니다"); }
        let cancel = match start_job(&app, "edit", &name) { Ok(c) => c, Err(r) => return r };
        let app2 = app.clone();
        tokio::spawn(async move {
            let _ = cancel;
            let r: Result<Vec<crate::studio::EditResult>> = async {
                let (voice, steps) = read_settings(&p);
                set_job(&app2, |j| j.message = "음성 엔진을 불러오는 중...".into());
                let rig = build_rig(&app2, steps).await?;
                let map = assign_preset_voices(&p, &rig.voices, &voice).await?;
                let a3 = app2.clone();
                crate::studio::apply_edit(&p, rig.engine.as_ref(), &rig.verifier, &map, &spec, move |d, t| set_job(&a3, |j| { j.completed = d; j.total = t; j.message = "고친 부분 다시 만드는 중...".into(); })).await
            }.await;
            set_job(&app2, |j| match r {
                Ok(res) => {
                    let bad = res.iter().filter(|x| x.status == "NeedsManualFix").count();
                    j.state = "done".into();
                    j.message = if bad > 0 { format!("{}곳을 고쳤지만 {}곳은 아직 원문과 다르게 들립니다. 글이나 목소리를 바꿔 보세요", res.len(), bad) } else { format!("{}곳을 고쳤습니다", res.len()) };
                }
                Err(e) => { j.state = "error".into(); j.message = format!("{e:#}"); }
            });
        });
        Json(json!({"ok": true})).into_response()
    }
}

#[derive(Deserialize)]
struct IdsIn { ids: Vec<String> }

async fn assign(State(app): State<App>, AxPath(name): AxPath<String>, Json(i): Json<AssignIn>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    let db = match DbHandle::open(&db_path(&p)) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let chars = db.list_characters().await.unwrap_or_default();
    if !chars.iter().any(|c| c.canonical_id == i.speaker) { return err(StatusCode::BAD_REQUEST, "없는 등장인물입니다"); }
    let rows = db.list_chunks(vec![]).await.unwrap_or_default();
    let mut n = 0;
    for id in &i.ids {
        let Some(r) = rows.iter().find(|r| &r.chunk_id == id) else { continue };
        if r.wav_path.is_some() { return err(StatusCode::CONFLICT, "이미 소리를 만든 문장은 4단계(듣고 고치기)에서 바꿔 주세요"); }
        if db.edit_chunk(id.clone(), ab_core::db::ChunkEdit { speaker_id: Some(i.speaker.clone()), ..Default::default() }).await.is_ok() { n += 1; }
    }
    let _ = crate::studio::release_ambiguous(&p, Some(&i.ids)).await;
    Json(json!({"ok": true, "changed": n})).into_response()
}

#[derive(Deserialize)]
struct AssignIn { ids: Vec<String>, speaker: String }

async fn dialogue_lines(State(app): State<App>, AxPath(name): AxPath<String>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    let db = match DbHandle::open(&db_path(&p)) { Ok(d) => d, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) };
    let rows = db.list_chunks(vec![]).await.unwrap_or_default();
    let lines: Vec<Value> = rows.iter().filter(|r| r.speaker_id != ab_core::db::NARRATOR_ID).take(300)
        .map(|r| json!({"id": r.chunk_id, "text": r.display_text, "speaker": r.speaker_id, "has_audio": r.wav_path.is_some()})).collect();
    let total = rows.iter().filter(|r| r.speaker_id != ab_core::db::NARRATOR_ID).count();
    Json(json!({"lines": lines, "total": total})).into_response()
}

async fn accept(State(app): State<App>, AxPath(name): AxPath<String>, Json(i): Json<IdsIn>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    match crate::studio::accept_chunks(&p, &i.ids).await { Ok(n) => Json(json!({"ok": true, "accepted": n})).into_response(), Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")) }
}

async fn requeue(State(app): State<App>, AxPath(name): AxPath<String>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    match crate::studio::requeue_failed(&p).await { Ok(n) => Json(json!({"ok": true, "requeued": n})).into_response(), Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")) }
}

async fn start_mp3(State(app): State<App>, AxPath(name): AxPath<String>, Json(o): Json<crate::studio::Mp3Opts>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    if !tokio::task::spawn_blocking(find_ffmpeg).await.unwrap_or(false) {
        return err(StatusCode::PRECONDITION_FAILED, "ffmpeg가 필요합니다. 첫 화면의 준비 단계에서 내려받으세요");
    }
    let cancel = match start_job(&app, "export", &name) { Ok(c) => c, Err(r) => return r };
    let app2 = app.clone();
    tokio::spawn(async move {
        let _ = cancel;
        set_job(&app2, |j| j.message = "MP3로 합치는 중...".into());
        let r = crate::studio::export_mp3(&p, &name, &o).await;
        set_job(&app2, |j| match r {
            Ok(v) => { j.state = "done".into(); j.message = "MP3가 완성되었습니다!".into(); j.output = v.first().map(|x| x.display().to_string()); }
            Err(e) => { j.state = "error".into(); j.message = format!("{e:#}"); }
        });
    });
    Json(json!({"ok": true})).into_response()
}

fn read_settings(project: &Path) -> (String, usize) {
    let v: Value = std::fs::read_to_string(project.join("settings.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(json!({}));
    (v["voice"].as_str().unwrap_or("F2").to_string(), v["steps"].as_u64().unwrap_or(5) as usize)
}

async fn start_export(State(app): State<App>, AxPath(name): AxPath<String>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    if !tokio::task::spawn_blocking(find_ffmpeg).await.unwrap_or(false) {
        return err(StatusCode::PRECONDITION_FAILED, "ffmpeg가 필요합니다. 첫 화면의 준비 단계에서 내려받으세요");
    }
    let cancel = match start_job(&app, "export", &name) { Ok(c) => c, Err(r) => return r };
    let app2 = app.clone();
    tokio::spawn(async move {
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let a3 = app2.clone();
        let prog = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if let PipelineEvent::ChapterCached { chapter_idx, .. } = ev { set_job(&a3, |j| { j.completed = chapter_idx as usize + 1; j.message = format!("챕터 {} 인코딩 완료", chapter_idx + 1); }); }
            }
        });
        let r = run_export(&p, tx, cancel).await;
        let _ = prog.await;
        set_job(&app2, |j| match r {
            Ok(r) => { j.state = "done".into(); j.message = "오디오북(M4B)을 만들었습니다.".into(); j.output = Some(r.m4b.display().to_string()); }
            Err(e) => { j.state = "error".into(); j.message = format!("{e:#}"); }
        });
    });
    Json(json!({"ok": true})).into_response()
}

async fn job_status(State(app): State<App>) -> Json<Value> {
    match app.job.lock().unwrap().as_ref() {
        None => Json(json!({"job": null})),
        Some(j) => Json(json!({"job": {
            "kind": j.kind, "project": j.project, "state": j.state, "completed": j.completed,
            "total": j.total, "message": j.message, "output": j.output,
        }})),
    }
}

async fn cancel_job(State(app): State<App>) -> Json<Value> {
    if let Some(j) = app.job.lock().unwrap().as_ref() { j.cancel.cancel(); }
    Json(json!({"ok": true}))
}

async fn chunk_audio(State(app): State<App>, AxPath((name, chunk)): AxPath<(String, String)>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    if !chunk.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') { return err(StatusCode::BAD_REQUEST, "잘못된 구간 ID"); }
    match std::fs::read(p.join("audio").join(format!("{chunk}.wav"))) {
        Ok(b) => ([(header::CONTENT_TYPE, "audio/wav")], b).into_response(),
        Err(_) => err(StatusCode::NOT_FOUND, "오디오가 없습니다"),
    }
}

#[derive(Deserialize)]
struct FmtQ { fmt: Option<String> }

async fn download(State(app): State<App>, AxPath(name): AxPath<String>, Query(q): Query<FmtQ>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    let fmt = if q.fmt.as_deref() == Some("mp3") { "mp3" } else { "m4b" };
    match std::fs::read(p.join(format!("book.{fmt}"))) {
        Ok(b) => {
            let mut h = HeaderMap::new();
            h.insert(header::CONTENT_TYPE, if fmt == "mp3" { "audio/mpeg" } else { "audio/mp4" }.parse().unwrap());
            let fname: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
            h.insert(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{fname}.{fmt}\"; filename*=UTF-8''{}", pct(&format!("{name}.{fmt}"))).parse().unwrap());
            (h, b).into_response()
        }
        Err(_) => err(StatusCode::NOT_FOUND, "아직 오디오북을 만들지 않았습니다"),
    }
}

fn pct(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_' { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

#[derive(Deserialize)]
#[cfg_attr(not(feature = "onnx"), allow(dead_code))]
struct PreviewQ { voice: String }

async fn preview(State(app): State<App>, Query(q): Query<PreviewQ>) -> Response {
    #[cfg(not(feature = "onnx"))]
    { let _ = (&app, &q); err(StatusCode::NOT_IMPLEMENTED, "음성 엔진 없음") }
    #[cfg(feature = "onnx")]
    {
        use ab_tts::TtsEngine;
        if !VOICES.iter().any(|(v, _)| *v == q.voice) { return err(StatusCode::BAD_REQUEST, "알 수 없는 목소리"); }
        if !st3_missing(&app.models_dir).is_empty() { return err(StatusCode::PRECONDITION_FAILED, "먼저 음성 모델을 내려받으세요"); }
        let engine = match load_engine(&app, 5).await { Ok(e) => e, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")) };
        let req = ab_tts::SynthRequest { text: "안녕하세요. 이 목소리로 책을 읽어 드릴게요.".into(), lang: "ko".into(), anchor_wav_path: None, anchor_transcript: None, preset_voice: Some(q.voice), emotion: ab_core::models::EmotionTag::Neutral, seed: 7, temperature: 0.7 };
        match engine.synthesize(&req).await {
            Ok(buf) => {
                let mut cur = std::io::Cursor::new(Vec::new());
                let spec = hound::WavSpec { channels: 1, sample_rate: buf.sample_rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
                let ok = (|| -> Result<()> {
                    let mut w = hound::WavWriter::new(&mut cur, spec)?;
                    for s in &buf.samples { w.write_sample((s.clamp(-1.0, 1.0) * 32767.0) as i16)?; }
                    w.finalize()?;
                    Ok(())
                })();
                match ok { Ok(()) => ([(header::CONTENT_TYPE, "audio/wav")], cur.into_inner()).into_response(), Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) }
            }
            Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
        }
    }
}

async fn download_models(State(app): State<App>) -> Response {
    let cancel = match start_job(&app, "models", "") { Ok(c) => c, Err(r) => return r };
    let app2 = app.clone();
    tokio::spawn(async move {
        let r = tokio::task::spawn_blocking({
            let app3 = app2.clone();
            move || fetch_models(&app3, &cancel)
        }).await;
        set_job(&app2, |j| match r {
            Ok(Ok(true)) => { j.state = "done".into(); j.message = "모델 준비 완료".into(); }
            Ok(Ok(false)) => { j.state = "cancelled".into(); j.message = "중지했습니다. 다시 누르면 이어서 받습니다.".into(); }
            Ok(Err(e)) => { j.state = "error".into(); j.message = format!("{e:#}"); }
            Err(e) => { j.state = "error".into(); j.message = e.to_string(); }
        });
    });
    Json(json!({"ok": true})).into_response()
}

/// curl로 `url`을 `part`에 받는다(취소 가능). 취소되면 false. 진행 바이트는 콜백으로 알린다.
fn download_file(url: &str, part: &Path, cancel: &CancellationToken, mut progress: impl FnMut(u64)) -> Result<bool> {
    std::fs::create_dir_all(part.parent().unwrap())?;
    let mut child = std::process::Command::new("curl")
        .args(["-fsSL", "--retry", "3", "-o"]).arg(part).arg(url)
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped())
        .spawn().context("curl 실행 실패")?;
    loop {
        if cancel.is_cancelled() { let _ = child.kill(); let _ = child.wait(); let _ = std::fs::remove_file(part); return Ok(false); }
        match child.try_wait()? {
            Some(st) => {
                if !st.success() {
                    let mut e = String::new();
                    if let Some(mut s) = child.stderr.take() { use std::io::Read; let _ = s.read_to_string(&mut e); }
                    let _ = std::fs::remove_file(part);
                    bail!("다운로드 실패({url}): {}", e.trim());
                }
                return Ok(true);
            }
            None => {
                progress(std::fs::metadata(part).map(|m| m.len()).unwrap_or(0));
                std::thread::sleep(Duration::from_millis(300));
            }
        }
    }
}

/// 없는 파일만 받는다. 임시 파일(.part)로 받은 뒤 이름을 바꾸므로 중간에 끊겨도 깨진 모델이 남지 않는다.
fn fetch_models(app: &App, cancel: &CancellationToken) -> Result<bool> {
    let total: u64 = ST3_FILES.iter().map(|(_, s)| s).sum();
    let mut done: u64 = ST3_FILES.iter().filter(|(f, _)| app.models_dir.join("st3").join(f).exists()).map(|(_, s)| s).sum();
    set_job(app, |j| { j.total = (total / 1_000_000) as usize; j.completed = (done / 1_000_000) as usize; j.message = "음성 모델 내려받는 중...".into(); });
    for (f, size) in ST3_FILES {
        let dest = app.models_dir.join("st3").join(f);
        if dest.exists() { continue; }
        let part = dest.with_extension("part");
        let base = done;
        let ok = download_file(&format!("{ST3_BASE_URL}{f}"), &part, cancel, |cur| set_job(app, |j| j.completed = ((base + cur) / 1_000_000) as usize))?;
        if !ok { return Ok(false); }
        std::fs::rename(&part, &dest)?;
        done += size;
    }
    Ok(true)
}

/// Windows용 ffmpeg(LGPL 빌드, BtbN). 내려받는 쪽(사용자 PC)에서 받아 풀므로 설치 파일에 재배포하지 않는다.
const FFMPEG_URL: &str = "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-lgpl.zip";
const FFMPEG_ZIP_MB: u64 = 180;

pub fn bin_dir() -> PathBuf {
    models_dir().parent().map(|p| p.join("bin")).unwrap_or_else(|| PathBuf::from("bin"))
}

/// zip에서 `bin/ffmpeg.exe`, `bin/ffprobe.exe`만 `dest_dir`로 꺼낸다(경로는 파일명만 사용 → 경로 탈출 불가).
pub fn extract_ffmpeg(zip_path: &Path, dest_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dest_dir)?;
    let mut z = zip::ZipArchive::new(std::fs::File::open(zip_path)?)?;
    let mut found = 0;
    for i in 0..z.len() {
        let mut f = z.by_index(i)?;
        let name = f.name().replace('\\', "/");
        let Some(base) = name.rsplit('/').next() else { continue };
        if !(name.contains("/bin/") && (base == "ffmpeg.exe" || base == "ffprobe.exe")) { continue; }
        let tmp = dest_dir.join(format!("{base}.part"));
        std::io::copy(&mut f, &mut std::fs::File::create(&tmp)?)?;
        std::fs::rename(&tmp, dest_dir.join(base))?;
        found += 1;
    }
    anyhow::ensure!(found == 2, "압축 파일에서 ffmpeg.exe/ffprobe.exe를 찾지 못했습니다");
    Ok(())
}

fn fetch_ffmpeg(app: &App, cancel: &CancellationToken) -> Result<bool> {
    let dir = bin_dir();
    let zip_part = dir.join("ffmpeg.zip.part");
    set_job(app, |j| { j.total = FFMPEG_ZIP_MB as usize; j.completed = 0; j.message = "ffmpeg 내려받는 중...".into(); });
    if !download_file(FFMPEG_URL, &zip_part, cancel, |cur| set_job(app, |j| j.completed = (cur / 1_000_000) as usize))? { return Ok(false); }
    set_job(app, |j| j.message = "압축 푸는 중...".into());
    let r = extract_ffmpeg(&zip_part, &dir);
    let _ = std::fs::remove_file(&zip_part);
    r?;
    Ok(true)
}

async fn download_ffmpeg(State(app): State<App>) -> Response {
    let cancel = match start_job(&app, "models", "") { Ok(c) => c, Err(r) => return r };
    let app2 = app.clone();
    tokio::spawn(async move {
        let r = tokio::task::spawn_blocking({ let a = app2.clone(); move || fetch_ffmpeg(&a, &cancel) }).await;
        set_job(&app2, |j| match r {
            Ok(Ok(true)) => { j.state = "done".into(); j.message = "ffmpeg 준비 완료".into(); }
            Ok(Ok(false)) => { j.state = "cancelled".into(); j.message = "중지했습니다.".into(); }
            Ok(Err(e)) => { j.state = "error".into(); j.message = format!("{e:#}"); }
            Err(e) => { j.state = "error".into(); j.message = e.to_string(); }
        });
    });
    Json(json!({"ok": true})).into_response()
}

async fn update_check() -> Json<Value> {
    match tokio::task::spawn_blocking(|| crate::update::check(10)).await {
        Ok(Ok(Some(r))) => Json(json!({"available": true, "version": r.version, "notes": r.notes})),
        Ok(Ok(None)) => Json(json!({"available": false})),
        Ok(Err(e)) => Json(json!({"available": false, "error": format!("{e:#}")})),
        Err(e) => Json(json!({"available": false, "error": e.to_string()})),
    }
}

async fn update_install(State(app): State<App>) -> Response {
    let cancel_unused = match start_job(&app, "update", "") { Ok(c) => c, Err(r) => return r };
    let _ = cancel_unused;
    let app2 = app.clone();
    tokio::spawn(async move {
        let r = tokio::task::spawn_blocking(|| -> Result<()> {
            let rel = crate::update::check(15)?.context("새 버전이 없습니다")?;
            let path = crate::update::download_verified(&rel)?;
            crate::update::launch_installer(&path)
        }).await;
        match r {
            Ok(Ok(())) => { set_job(&app2, |j| { j.state = "done".into(); j.message = "설치 프로그램을 실행했습니다. 곧 이 창이 닫힙니다.".into(); }); tokio::time::sleep(Duration::from_secs(2)).await; std::process::exit(0); }
            Ok(Err(e)) => set_job(&app2, |j| { j.state = "error".into(); j.message = format!("{e:#}"); }),
            Err(e) => set_job(&app2, |j| { j.state = "error".into(); j.message = e.to_string(); }),
        }
    });
    Json(json!({"ok": true})).into_response()
}

// ---------------------------------------------------------------- 서버
pub fn report_fatal(msg: &str) {
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("gui-error.log"), msg);
    eprintln!("VoxForge UI 오류: {msg}");
}

fn open_window(url: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x0800_0000;
        // Edge 앱 창(주소창 없는 창) → 실패하면 기본 브라우저.
        let edge = std::process::Command::new("cmd").creation_flags(NO_WINDOW).args(["/c", "start", "", "msedge", &format!("--app={url}")]).status();
        if !edge.map(|s| s.success()).unwrap_or(false) {
            let _ = std::process::Command::new("cmd").creation_flags(NO_WINDOW).args(["/c", "start", "", url]).status();
        }
    }
    #[cfg(not(windows))]
    { let _ = std::process::Command::new("xdg-open").arg(url).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn(); }
}

/// DNS 리바인딩/다른 사이트에서의 요청 위조 방지: Host는 루프백만, 변경 요청은 Origin이 같은 곳이어야 한다.
async fn guard(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let host_ok = req.headers().get(header::HOST).and_then(|h| h.to_str().ok())
        .is_some_and(|h| h == format!("127.0.0.1:{PORT}") || h == format!("localhost:{PORT}"));
    let origin_ok = match req.headers().get(header::ORIGIN).and_then(|h| h.to_str().ok()) {
        None => true,
        Some(o) => o == format!("http://127.0.0.1:{PORT}") || o == format!("http://localhost:{PORT}"),
    };
    if !host_ok || !origin_ok { return err(StatusCode::FORBIDDEN, "허용되지 않은 요청입니다"); }
    next.run(req).await
}

fn router(app: App) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/ping", get(ping))
        .route("/api/env", get(env_info))
        .route("/api/models/download", post(download_models))
        .route("/api/ffmpeg/download", post(download_ffmpeg))
        .route("/api/projects", get(list_projects).post(create_project))
        .route("/api/projects/:name", get(project_info))
        .route("/api/projects/:name/build", post(start_build))
        .route("/api/projects/:name/export", post(start_export))
        .route("/api/projects/:name/audio/:chunk", get(chunk_audio))
        .route("/api/projects/:name/download", get(download))
        .route("/api/projects/:name/split", post(simple_split))
        .route("/api/projects/:name/characters", get(list_characters).post(save_character))
        .route("/api/projects/:name/timeline", get(timeline))
        .route("/api/projects/:name/chapter/:idx", get(chapter_wav))
        .route("/api/projects/:name/listen/:id", post(listen))
        .route("/api/projects/:name/edit", post(start_edit))
        .route("/api/projects/:name/accept", post(accept))
        .route("/api/projects/:name/assign", post(assign))
        .route("/api/projects/:name/dialogue", get(dialogue_lines))
        .route("/api/projects/:name/requeue", post(requeue))
        .route("/api/projects/:name/export-mp3", post(start_mp3))
        .route("/api/job", get(job_status))
        .route("/api/job/cancel", post(cancel_job))
        .route("/api/preview", get(preview))
        .route("/api/update", get(update_check))
        .route("/api/update/install", post(update_install))
        .layer(DefaultBodyLimit::max(512 * 1024 * 1024))
        .layer(axum::middleware::from_fn(guard))
        .with_state(app)
}

pub async fn run() -> Result<()> {
    {
        let mut paths = vec![bin_dir()];
        if let Some(p) = std::env::var_os("PATH") { paths.extend(std::env::split_paths(&p)); }
        if let Ok(j) = std::env::join_paths(paths) { std::env::set_var("PATH", j); }
    }
    if let Some(dir) = exe_dir() {
        // 설치 폴더의 ffmpeg.exe/transcribe-cli.exe, onnxruntime.dll을 쓸 수 있게 한다.
        let mut paths = vec![dir.clone()];
        if let Some(p) = std::env::var_os("PATH") { paths.extend(std::env::split_paths(&p)); }
        if let Ok(j) = std::env::join_paths(paths) { std::env::set_var("PATH", j); }
        let dll = dir.join("onnxruntime.dll");
        if std::env::var_os("ORT_DYLIB_PATH").is_none() && dll.exists() { std::env::set_var("ORT_DYLIB_PATH", dll); }
    }
    let app: App = Arc::new(Inner {
        data_dir: data_dir(), models_dir: models_dir(), job: Mutex::new(None), last_ping: Mutex::new(None),
        #[cfg(feature = "onnx")]
        engine: tokio::sync::Mutex::new(None),
    });
    std::fs::create_dir_all(app.data_dir.join("projects")).context("데이터 폴더를 만들 수 없습니다")?;
    let url = format!("http://127.0.0.1:{PORT}/");
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", PORT)).await {
        Ok(l) => l,
        Err(_) => { open_window(&url); return Ok(()); } // 이미 실행 중이면 창만 다시 연다.
    };
    let no_open = std::env::var_os("VOXFORGE_NO_OPEN").is_some();
    if !no_open { open_window(&url); }
    let app2 = app.clone();
    let started = Instant::now();
    tokio::spawn(async move {
        // 창이 닫혀 핑이 끊기면(작업 중이 아닐 때) 종료. 시작 후 2분 안에 창이 안 뜨면 종료.
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if std::env::var_os("VOXFORGE_KEEP_ALIVE").is_some() { continue; }
            let busy = app2.job.lock().unwrap().as_ref().is_some_and(|j| j.state == "running");
            let last = *app2.last_ping.lock().unwrap();
            let idle = match last { Some(t) => t.elapsed() > Duration::from_secs(45), None => started.elapsed() > Duration::from_secs(120) };
            if idle && !busy { std::process::exit(0); }
        }
    });
    axum::serve(listener, router(app)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn project_names_cannot_escape_the_projects_folder() {
        for bad in ["", "  ", "..", "a/b", "a\\b", "../x", "C:evil", "a..b", &"가".repeat(61)] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        for ok in ["테스트 책", "book_1", "미분 (입력의 영향력)", "v1.2"] {
            assert!(valid_name(ok), "{ok:?}");
        }
    }
    #[test]
    fn extract_ffmpeg_takes_only_the_two_binaries() {
        let d = std::env::temp_dir().join(format!("vf-ff-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let zp = d.join("ff.zip");
        {
            use std::io::Write;
            let mut w = zip::ZipWriter::new(std::fs::File::create(&zp).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            for (n, c) in [("pkg/bin/ffmpeg.exe", "A"), ("pkg/bin/ffprobe.exe", "B"), ("pkg/bin/ffplay.exe", "C"), ("pkg/../../evil.exe", "D"), ("pkg/doc/ffmpeg.exe", "E")] {
                w.start_file(n, o).unwrap(); w.write_all(c.as_bytes()).unwrap();
            }
            w.finish().unwrap();
        }
        let out = d.join("bin");
        extract_ffmpeg(&zp, &out).unwrap();
        assert_eq!(std::fs::read(out.join("ffmpeg.exe")).unwrap(), b"A");
        assert_eq!(std::fs::read(out.join("ffprobe.exe")).unwrap(), b"B");
        assert!(!out.join("ffplay.exe").exists() && !d.join("evil.exe").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
    /// 실제 내려받은 압축 파일로 확인(수동): VOXFORGE_TEST_FFMPEG_ZIP=경로 cargo test -- --ignored
    #[test]
    #[ignore]
    fn extract_real_ffmpeg_zip() {
        let zp = std::env::var("VOXFORGE_TEST_FFMPEG_ZIP").unwrap();
        let out = std::env::temp_dir().join(format!("vf-ffreal-{}", std::process::id()));
        extract_ffmpeg(Path::new(&zp), &out).unwrap();
        assert!(std::fs::metadata(out.join("ffmpeg.exe")).unwrap().len() > 10_000_000);
        let _ = std::fs::remove_dir_all(&out);
    }
    #[test]
    fn percent_encoding_for_download_header() {
        assert_eq!(pct("책.m4b"), "%EC%B1%85.m4b");
    }
}

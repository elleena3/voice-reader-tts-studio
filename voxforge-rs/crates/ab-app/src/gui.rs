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
    engine: tokio::sync::Mutex<Option<Arc<ab_tts::supertonic::SupertonicEngine>>>,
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
    Json(json!({
        "name": name, "chunks": rows.len(), "chapters": chapters.len(), "counts": counts,
        "problems": problems, "characters": chars, "exported": p.join("book.m4b").exists(),
    })).into_response()
}

#[derive(Deserialize)]
#[cfg_attr(not(feature = "onnx"), allow(dead_code))]
struct BuildQ { voice: Option<String> }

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
        let app2 = app.clone();
        tokio::spawn(async move {
            let r = real_build(&app2, &p, &voice, cancel.clone()).await;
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
async fn load_engine(app: &App) -> Result<Arc<ab_tts::supertonic::SupertonicEngine>> {
    let mut g = app.engine.lock().await;
    if let Some(e) = g.as_ref() { return Ok(e.clone()); }
    let dir = app.models_dir.join("st3");
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
    let e = tokio::task::spawn_blocking(move || {
        ab_tts::supertonic::init_runtime(None)?;
        ab_tts::supertonic::SupertonicEngine::load(&dir, threads, 5)
    }).await??;
    let e = Arc::new(e);
    *g = Some(e.clone());
    Ok(e)
}

/// 에코 ASR이 직전 합성 텍스트를 읽을 수 있도록 기록하는 래퍼(음성 인식기가 없을 때만 사용).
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
async fn real_build(app: &App, project: &Path, voice: &str, cancel: CancellationToken) -> Result<BuildStats> {
    set_job(app, |j| j.message = "음성 엔진을 불러오는 중...".into());
    let engine = load_engine(app).await?;
    assign_preset_voices(project, &engine.voices(), voice).await?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(256);
    let app2 = app.clone();
    let progress = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            match ev {
                PipelineEvent::ChunkProgress { completed, total, .. } => set_job(&app2, |j| { j.completed = completed; j.total = total; j.message = "변환 중...".into(); }),
                PipelineEvent::StageSwitched { .. } => set_job(&app2, |j| j.message = "변환 중...".into()),
                _ => {}
            }
        }
    });
    let st = if let Some((bin, model)) = find_asr() {
        let asr = ab_verifier::transcribe_cli::TranscribeCliAsr { bin, model, threads: 2 };
        let verifier = ab_verifier::CascadeVerifier { tier1_nano: Box::new(asr), tier2_judge: None, speaker_embedder: None };
        struct Shared(Arc<ab_tts::supertonic::SupertonicEngine>);
        #[async_trait::async_trait]
        impl ab_tts::TtsEngine for Shared {
            fn model_id(&self) -> &str { self.0.model_id() }
            fn supports_cloning(&self) -> bool { false }
            async fn synthesize(&self, r: &ab_tts::SynthRequest) -> Result<ab_tts::AudioBuffer> { self.0.synthesize(r).await }
        }
        run_build(project, &Shared(engine), &verifier, &HashMap::new(), tx, cancel).await?
    } else {
        // 음성 인식기(transcribe-cli)가 없으면 받아쓰기 검증을 할 수 없다. 합성 텍스트를 그대로 되돌려
        // 받아쓰기 단계만 통과시키므로 "통과"는 무음/잘림 등 신호 검사만 통과했다는 뜻이다.
        let last = Arc::new(Mutex::new(String::new()));
        let rec = Recording { inner: engine, last: last.clone() };
        let verifier = ab_verifier::CascadeVerifier { tier1_nano: Box::new(ab_verifier::MockEchoAsr::new(last)), tier2_judge: None, speaker_embedder: None };
        run_build(project, &rec, &verifier, &HashMap::new(), tx, cancel).await?
    };
    let _ = progress.await;
    Ok(st)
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

async fn download(State(app): State<App>, AxPath(name): AxPath<String>) -> Response {
    let p = match project_path(&app, &name) { Ok(p) => p, Err(r) => return r };
    match std::fs::read(p.join("book.m4b")) {
        Ok(b) => {
            let mut h = HeaderMap::new();
            h.insert(header::CONTENT_TYPE, "audio/mp4".parse().unwrap());
            let fname: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
            h.insert(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{fname}.m4b\"; filename*=UTF-8''{}", pct(&format!("{name}.m4b"))).parse().unwrap());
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
        let engine = match load_engine(&app).await { Ok(e) => e, Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")) };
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

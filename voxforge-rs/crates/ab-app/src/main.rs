use ab_app::pipeline::*;
use ab_core::config::ModelManifest;
use ab_core::events::PipelineEvent;
use ab_core::models::MathVerbosity;
use ab_tts::MockSineEngine;
use ab_verifier::{CascadeVerifier, MockEchoAsr};
use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use std::collections::HashMap;
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(name = "voxforge", version, about = "VoxForge-RS: CPU 전용 다화자 오디오북 변환기")]
struct Cli {
    /// 모델 매니페스트 경로
    #[arg(long, global = true, default_value = "config/models.toml")]
    manifest: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// CPU/SIMD/가용RAM/Direct I/O 측정 및 최적 스택 추천
    Profile {
        #[arg(long, default_value = ".")]
        work_dir: PathBuf,
        #[arg(long)]
        multi_speaker: bool,
        #[arg(long)]
        long_book: bool,
    },
    /// 텍스트 수집: 인코딩 복구·Reflow·수식 변환·청크화 (.epub은 아직 미지원)
    Init { book: PathBuf, project_dir: PathBuf },
    /// Phase 1 대본·화자 분석 (llama-server 사이드카 필요)
    Analyze {
        project_dir: PathBuf,
        /// llama-server 바이너리 경로(생략 시 --attach-port 필요)
        #[arg(long)]
        server_bin: Option<PathBuf>,
        #[arg(long, default_value = "models/qwen35-4b-q4.gguf")]
        gguf: PathBuf,
        #[arg(long, default_value_t = 18080)]
        port: u16,
        #[arg(long, default_value_t = 4096)]
        n_ctx: u32,
        #[arg(long)]
        threads: Option<usize>,
        /// 이미 실행 중인 서버에 붙기(서버를 종료하지 않음)
        #[arg(long)]
        attach: bool,
    },
    /// 캐릭터 보이스 앵커 창조 (TTS 모델 필요)
    Anchors { project_dir: PathBuf },
    /// TTS 합성 + 역검증 + 재시도 (중단 이어하기). 실제 엔진이 없으면 `--mock`만 가능
    Build {
        project_dir: PathBuf,
        /// MOCK 사인파 엔진/ASR로 파이프라인 배선만 실행(실제 음성이 아님)
        #[arg(long)]
        mock: bool,
        /// 실제 엔진: Supertonic-3 TTS + transcribe.cpp(Cohere Nano) ASR (`--features onnx` 빌드 필요)
        #[arg(long)]
        real: bool,
        #[arg(long)]
        ort_lib: Option<PathBuf>,
        #[arg(long, default_value = "models")]
        models_dir: PathBuf,
        #[arg(long)]
        asr_bin: Option<PathBuf>,
        #[arg(long, default_value = "F1")]
        voice: String,
        #[arg(long, default_value_t = 4)]
        threads: usize,
    },
    /// 모호 화자 / 경고 / 수동 수정 구간 목록
    Review { project_dir: PathBuf },
    /// 2-Pass loudnorm 챕터 캐시 + -c copy M4B + SRT/LRC
    Export { project_dir: PathBuf },
    /// 모델 비교 벤치마크 (실제 TTS/ASR 모델 필요)
    Bench,
}

fn need_models(what: &str) -> Result<()> {
    bail!("{what}에는 외부 모델/사이드카(llama-server, qwen3-tts.cpp, ONNX 모델)가 필요합니다. 이 빌드에는 해당 백엔드 어댑터가 연결되어 있지 않습니다. 파이프라인 배선 확인은 `build --mock`을 사용하세요.")
}

async fn drain_to_stderr(mut rx: tokio::sync::mpsc::Receiver<PipelineEvent>) {
    while let Some(ev) = rx.recv().await {
        match ev {
            PipelineEvent::ChunkProgress { completed, total, .. } => eprint!("\r진행 {completed}/{total}   "),
            PipelineEvent::ChunkVerified { chunk_id, status, reason: Some(r), .. } => eprintln!("\n[{chunk_id}] {status:?}: {r}"),
            PipelineEvent::ChapterCached { chapter_idx, .. } => eprintln!("챕터 {chapter_idx} 인코딩 완료"),
            PipelineEvent::Finished { output_path } => eprintln!("\n완료: {output_path}"),
            _ => {}
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Profile { work_dir, multi_speaker, long_book } => {
            let manifest = ModelManifest::load(&cli.manifest)?;
            let snap = ab_profiler::inspect_and_benchmark(&work_dir)?;
            let profile = ab_profiler::profile_from_snapshot(&manifest, snap);
            let rec = ab_profiler::recommend_stack(&manifest, &profile, multi_speaker, long_book);
            println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "profile": profile, "recommendation": rec }))?);
        }
        Cmd::Init { book, project_dir } => {
            let ext = book.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
            if ext == "epub" {
                bail!(".epub 수집은 아직 구현되지 않았습니다(이미지 분류기 `classify_epub_image`만 준비됨). .txt를 사용하세요.");
            }
            let bytes = std::fs::read(&book).with_context(|| format!("{} 읽기 실패", book.display()))?;
            let n = init_from_txt(&project_dir, &bytes, MathVerbosity::Natural).await?;
            println!("청크 {n}개 생성 → {}", project_dir.display());
        }
        Cmd::Analyze { project_dir, server_bin, gguf, port, n_ctx, threads, attach } => {
            let llm = if attach {
                ab_app::llm_client::LlmServer::attach(port, n_ctx)
            } else {
                let bin = server_bin.context("--server-bin 또는 --attach 가 필요합니다")?;
                let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
                ab_app::llm_client::LlmServer::spawn(&bin, &gguf, port, n_ctx, threads.unwrap_or_else(|| cores.saturating_sub(2).max(2)))?
            };
            let st = ab_app::analyze::run_analyze(&project_dir, &llm, MathVerbosity::Natural, |m| eprintln!("{m}")).await?;
            println!("{st:?}");
        }
        Cmd::Anchors { .. } => need_models("`anchors`")?,
        Cmd::Bench => need_models("`bench`")?,
        Cmd::Build { project_dir, mock, real, ort_lib, models_dir, asr_bin, voice, threads } => {
            let (tx, rx) = tokio::sync::mpsc::channel(256);
            let printer = tokio::spawn(drain_to_stderr(rx));
            let cancel = CancellationToken::new();
            let c2 = cancel.clone();
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                c2.cancel();
            });
            let st = if real {
                #[cfg(feature = "onnx")]
                {
                    use ab_tts::supertonic::*;
                    init_runtime(ort_lib.as_deref())?;
                    let engine = SupertonicEngine::load(&models_dir.join("st3"), threads, 5)?.with_default_voice(&voice)?;
                    let asr = ab_verifier::transcribe_cli::TranscribeCliAsr { bin: asr_bin.context("--asr-bin 필요")?, model: models_dir.join("cohere-nano-q4.gguf"), threads };
                    let verifier = CascadeVerifier { tier1_nano: Box::new(asr), tier2_judge: None, speaker_embedder: None };
                    let map = assign_preset_voices(&project_dir, &engine.voices(), &voice).await?;
                    eprintln!("실제 엔진: Supertonic-3 + Cohere Nano ASR. 보이스 배정: {map:?}");
                    run_build(&project_dir, &engine, &verifier, &HashMap::new(), tx, cancel).await?
                }
                #[cfg(not(feature = "onnx"))]
                {
                    let _ = (ort_lib, models_dir, asr_bin, voice, threads);
                    bail!("이 바이너리는 `--features onnx` 없이 빌드되었습니다.");
                }
            } else {
                if !mock {
                    bail!("`--mock` 또는 `--real` 중 하나를 지정하세요.");
                }
                eprintln!("⚠ MOCK 모드: 사인파 엔진/에코 ASR로 파이프라인 배선만 실행합니다. 결과물은 음성이 아닙니다.");
                let engine = MockSineEngine::new(24_000);
                let verifier = CascadeVerifier { tier1_nano: Box::new(MockEchoAsr::new(engine.last_text.clone())), tier2_judge: None, speaker_embedder: None };
                run_build(&project_dir, &engine, &verifier, &HashMap::new(), tx, cancel).await?
            };
            let _ = printer.await;
            println!("\n{st:?}");
        }
        Cmd::Review { project_dir } => {
            let db = ab_core::db::DbHandle::open(&db_path(&project_dir))?;
            use ab_core::models::ChunkStatus::*;
            for r in db.list_chunks(vec![AmbiguousSpeaker, Warning, NeedsManualFix]).await? {
                println!("{}\t{:?}\tCER={}\t{}", r.chunk_id, r.status, r.last_cer.map_or("-".into(), |c| format!("{:.1}%", c * 100.0)), r.display_text.chars().take(40).collect::<String>());
            }
        }
        Cmd::Export { project_dir } => {
            let (tx, rx) = tokio::sync::mpsc::channel(256);
            let printer = tokio::spawn(drain_to_stderr(rx));
            let r = run_export(&project_dir, tx, CancellationToken::new()).await?;
            let _ = printer.await;
            println!("{} (인코딩 {} / 캐시 재사용 {})", r.m4b.display(), r.chapters_encoded, r.chapters_reused);
        }
    }
    Ok(())
}

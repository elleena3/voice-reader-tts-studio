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
    /// 텍스트 수집(.txt / .epub): 인코딩 복구·Reflow·수식 변환·청크화
    Init {
        book: PathBuf,
        project_dir: PathBuf,
        /// EPUB 그림(수식·행렬) 설명용 VLM(llama-server + mmproj) 포트. 생략하면 이미지는 제외
        #[arg(long)]
        vlm_port: Option<u16>,
    },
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
    /// 외부에서 만든 대본(Phase 1 JSON, 예: 더 큰 LLM/수작업)을 한 챕터에 반영. 원문 충실도 검증을 거친다
    ImportScript {
        project_dir: PathBuf,
        json: PathBuf,
        #[arg(long, default_value_t = 0)]
        chapter: u32,
    },
    /// 캐릭터를 사용자 제공 참조 음성으로 클로닝(Qwen3-TTS)하도록 지정
    SetVoiceRef {
        project_dir: PathBuf,
        character: String,
        wav: PathBuf,
        /// 참조 음성에서 실제로 말한 내용
        transcript: String,
        #[arg(long)]
        ort_lib: Option<PathBuf>,
        #[arg(long, default_value = "models")]
        models_dir: PathBuf,
    },
    /// 캐릭터 보이스 앵커 창조 (TTS 모델 필요)
    Anchors {
        project_dir: PathBuf,
        #[arg(long)]
        ort_lib: Option<PathBuf>,
        #[arg(long, default_value = "models")]
        models_dir: PathBuf,
        #[arg(long, default_value = "F1")]
        voice: String,
        #[arg(long, default_value_t = 4)]
        threads: usize,
    },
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
        /// 클로닝 화자용 qwen-tts 바이너리와 라이브러리 경로(콜론 구분)
        #[arg(long)]
        qwen_bin: Option<PathBuf>,
        #[arg(long)]
        qwen_libs: Option<String>,
    },
    /// 모호 화자 / 경고 / 수동 수정 구간 목록
    Review { project_dir: PathBuf },
    /// 2-Pass loudnorm 챕터 캐시 + -c copy M4B + SRT/LRC
    Export { project_dir: PathBuf },
    /// 새 버전 확인 및 설치(GitHub Releases). 설치 파일은 SHA-256 검증 후 실행
    Update {
        /// 확인만 하고 설치하지 않음
        #[arg(long)]
        check: bool,
        /// 확인 질문 없이 바로 설치
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// 모델 비교 벤치마크 (실제 TTS/ASR 모델 필요)
    Bench {
        #[arg(long)]
        ort_lib: Option<PathBuf>,
        #[arg(long, default_value = "models")]
        models_dir: PathBuf,
        #[arg(long)]
        asr_bin: Option<PathBuf>,
        #[arg(long, default_value = "bench_out")]
        out_dir: PathBuf,
        #[arg(long, default_value_t = 4)]
        threads: usize,
    },
}

#[cfg_attr(feature = "onnx", allow(dead_code))]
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

/// 하루 1회, 짧은 타임아웃으로 새 버전을 조회해 알리고, 대화형 터미널이면 바로 설치할지 묻는다.
async fn startup_update_notice() {
    use std::io::IsTerminal;
    if !ab_app::update::due_for_check() { return; }
    let found = tokio::task::spawn_blocking(|| ab_app::update::check(4)).await;
    if let Ok(Ok(Some(rel))) = found {
        eprintln!("🔔 새 버전 {} 이(가) 있습니다 (현재 {}).", rel.version, ab_app::update::CURRENT);
        if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() {
            eprint!("지금 내려받아 설치할까요? [y/N] ");
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).is_ok() && line.trim().eq_ignore_ascii_case("y") {
                if let Err(e) = install_release(&rel).await { eprintln!("업데이트 실패: {e:#}"); }
                return;
            }
        }
        eprintln!("   `voxforge update` 로 설치하세요. (알림 끄기: VOXFORGE_NO_UPDATE_CHECK=1)");
    }
}

async fn install_release(rel: &ab_app::update::Release) -> Result<()> {
    eprintln!("내려받는 중: {} ...", rel.installer_name);
    let rel2 = rel.clone();
    let path = tokio::task::spawn_blocking(move || ab_app::update::download_verified(&rel2)).await??;
    eprintln!("SHA-256 검증 완료. 설치 프로그램을 실행합니다.");
    ab_app::update::launch_installer(&path)?;
    eprintln!("설치가 끝날 때까지 이 프로그램을 종료합니다. 잠시 후 다시 실행하세요.");
    std::process::exit(0);
}

async fn run_update(check_only: bool, yes: bool) -> Result<()> {
    let found = tokio::task::spawn_blocking(|| ab_app::update::check(15)).await??;
    let Some(rel) = found else {
        println!("최신 버전입니다 ({}).", ab_app::update::CURRENT);
        return Ok(());
    };
    println!("새 버전 {} (현재 {})\n{}", rel.version, ab_app::update::CURRENT, rel.notes.trim());
    if check_only { return Ok(()); }
    if !yes {
        eprint!("설치할까요? [y/N] ");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !line.trim().eq_ignore_ascii_case("y") { println!("취소했습니다."); return Ok(()); }
    }
    install_release(&rel).await
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    let mut cli = Cli::parse();
    // 설치형 배포: 작업 폴더에 매니페스트/ONNX Runtime이 없으면 exe 옆의 것을 사용한다.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if !cli.manifest.exists() && dir.join("config/models.toml").exists() {
                cli.manifest = dir.join("config/models.toml");
            }
            let dll = dir.join("onnxruntime.dll");
            if std::env::var_os("ORT_DYLIB_PATH").is_none() && dll.exists() {
                std::env::set_var("ORT_DYLIB_PATH", dll);
            }
        }
    }
    if !matches!(cli.cmd, Cmd::Update { .. }) && std::env::var_os("VOXFORGE_NO_UPDATE_CHECK").is_none() {
        startup_update_notice().await;
    }
    match cli.cmd {
        Cmd::Update { check, yes } => run_update(check, yes).await?,
        Cmd::Profile { work_dir, multi_speaker, long_book } => {
            let manifest = ModelManifest::load(&cli.manifest)?;
            let snap = ab_profiler::inspect_and_benchmark(&work_dir)?;
            let profile = ab_profiler::profile_from_snapshot(&manifest, snap);
            let rec = ab_profiler::recommend_stack(&manifest, &profile, multi_speaker, long_book);
            println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "profile": profile, "recommendation": rec }))?);
        }
        Cmd::Init { book, project_dir, vlm_port } => {
            let ext = book.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
            let bytes = std::fs::read(&book).with_context(|| format!("{} 읽기 실패", book.display()))?;
            if ext == "epub" {
                let vl = vlm_port.map(|port| ab_app::images::LlamaVlDescriber { port });
                let r = init_from_epub(&project_dir, &bytes, MathVerbosity::Natural, vl.as_ref().map(|v| v as &dyn ab_app::images::ImageDescriber)).await?;
                println!("청크 {}개 생성 → {} (이미지: 낭독 포함 {}, 제외 {} — 상세는 image_notes.json)", r.chunks, project_dir.display(), r.described, r.dropped);
            } else {
                let n = init_from_txt(&project_dir, &bytes, MathVerbosity::Natural).await?;
                println!("청크 {n}개 생성 → {}", project_dir.display());
            }
        }
        Cmd::Analyze { project_dir, server_bin, gguf, port, n_ctx, threads, attach } => {
            let llm = if attach {
                ab_app::llm_client::LlmServer::attach(port, n_ctx)
            } else {
                let bin = server_bin.context("--server-bin 또는 --attach 가 필요합니다")?;
                let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
                ab_app::llm_client::LlmServer::spawn(&bin, &gguf, port, n_ctx, threads.unwrap_or_else(|| cores.saturating_sub(2).max(2)))?
            };
            let st = ab_app::analyze::run_analyze(&project_dir, Some(&llm), MathVerbosity::Natural, |m| eprintln!("{m}")).await?;
            println!("{st:?}");
        }
        Cmd::ImportScript { project_dir, json, chapter } => {
            let db = ab_core::db::DbHandle::open(&db_path(&project_dir))?;
            let rows = db.list_chunks(ab_core::models::ChunkStatus::ALL.to_vec()).await?;
            let source = rows.iter().filter(|r| r.chapter_idx == chapter).map(|r| r.display_text.clone()).collect::<Vec<_>>().join("\n");
            if source.is_empty() {
                bail!("챕터 {chapter}에 원문이 없습니다");
            }
            let mut resp = ab_parser::llm_analyzer::parse_llm_json(&std::fs::read_to_string(&json)?)?;
            let (warn, cov) = ab_parser::llm_analyzer::validate_against_source(&source, &mut resp);
            for w in &warn {
                eprintln!("경고: {w}");
            }
            if cov < ab_app::analyze::MIN_COVERAGE {
                bail!("원문 커버리지 {:.0}% < {:.0}%: 대본이 원문을 누락/변조했습니다(반영 안 함)", cov * 100.0, ab_app::analyze::MIN_COVERAGE * 100.0);
            }
            db.delete_chapter_chunks(chapter).await?;
            let chunks = ab_parser::llm_analyzer::ingest_llm_response(&db, chapter, 0, &resp, MathVerbosity::Natural).await?;
            println!("청크 {}개 반영(커버리지 {:.0}%)", chunks.len(), cov * 100.0);
        }
        Cmd::SetVoiceRef { project_dir, character, wav, transcript, ort_lib, models_dir } => {
            #[cfg(feature = "onnx")]
            {
                ab_tts::supertonic::init_runtime(ort_lib.as_deref())?;
                let emb = ab_verifier::wespeaker::WeSpeakerEmbedder::load(&models_dir.join("wespeaker.onnx"), 2)?;
                ab_app::anchors::set_voice_ref(&project_dir, &character, &wav, &transcript, &emb).await?;
                println!("{character}: 클로닝 화자로 지정(참조 {})", wav.display());
            }
            #[cfg(not(feature = "onnx"))]
            {
                let _ = (project_dir, character, wav, transcript, ort_lib, models_dir);
                need_models("`set-voice-ref`")?;
            }
        }
        Cmd::Anchors { project_dir, ort_lib, models_dir, voice, threads } => {
            #[cfg(feature = "onnx")]
            {
                use ab_tts::supertonic::*;
                init_runtime(ort_lib.as_deref())?;
                let engine = SupertonicEngine::load(&models_dir.join("st3"), threads, 5)?;
                let map = assign_preset_voices(&project_dir, &engine.voices(), &voice).await?;
                let emb = ab_verifier::wespeaker::WeSpeakerEmbedder::load(&models_dir.join("wespeaker.onnx"), 2)?;
                let n = ab_app::anchors::create_preset_anchors(&project_dir, &engine, &emb).await?;
                println!("보이스 배정 {map:?}\n앵커 {n}개 생성(보이스가 고유한 화자만)");
            }
            #[cfg(not(feature = "onnx"))]
            {
                let _ = (project_dir, ort_lib, models_dir, voice, threads);
                need_models("`anchors`")?;
            }
        }
        Cmd::Bench { ort_lib, models_dir, asr_bin, out_dir, threads } => {
            #[cfg(feature = "onnx")]
            {
                use ab_tts::supertonic::*;
                use ab_tts::TtsEngine;
                init_runtime(ort_lib.as_deref())?;
                let engine = SupertonicEngine::load(&models_dir.join("st3"), threads, 5)?;
                let judge = CascadeVerifier {
                    tier1_nano: Box::new(ab_verifier::transcribe_cli::TranscribeCliAsr { bin: asr_bin.context("--asr-bin 필요")?, model: models_dir.join("cohere-nano-q4.gguf"), threads }),
                    tier2_judge: None,
                    speaker_embedder: None,
                };
                let r = ab_bench::benchmark_tts_model(&engine, &judge, &HashMap::new(), &out_dir).await?;
                println!("{}", serde_json::to_string_pretty(&r)?);
                let labels = ab_bench::render_blind_html_report(std::slice::from_ref(&r), &out_dir.join("blind_report.html"), 1)?;
                eprintln!("후보가 1개뿐이라 비교 의미는 없습니다(모델 {}). 리포트: {} {labels:?}", engine.model_id(), out_dir.join("blind_report.html").display());
            }
            #[cfg(not(feature = "onnx"))]
            {
                let _ = (ort_lib, models_dir, asr_bin, out_dir, threads);
                need_models("`bench`")?;
            }
        }
        Cmd::Build { project_dir, mock, real, ort_lib, models_dir, asr_bin, voice, threads, qwen_bin, qwen_libs } => {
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
                    let map = assign_preset_voices(&project_dir, &engine.voices(), &voice).await?;
                    let anchors = ab_app::anchors::load_anchors(&project_dir).await?;
                    let wes = models_dir.join("wespeaker.onnx");
                    let embedder: Option<Box<dyn ab_verifier::SpeakerEmbedder>> = if anchors.is_empty() { None } else { Some(Box::new(ab_verifier::wespeaker::WeSpeakerEmbedder::load(&wes, 2)?)) };
                    eprintln!("실제 엔진: Supertonic-3 + Cohere Nano ASR{}. 보이스 배정: {map:?}", if embedder.is_some() { format!(" + WeSpeaker 앵커 {}개", anchors.len()) } else { " (앵커 없음: `voxforge anchors` 미실행 → 음색 검증 생략)".into() });
                    let verifier = CascadeVerifier { tier1_nano: Box::new(asr), tier2_judge: None, speaker_embedder: embedder };
                    let clone_refs = ab_app::anchors::load_clone_refs(&project_dir).await?;
                    if clone_refs.is_empty() {
                        run_build(&project_dir, &engine, &verifier, &anchors, tx, cancel).await?
                    } else {
                        let qwen = ab_tts::qwen::QwenCliEngine {
                            bin: qwen_bin.context("클로닝 화자가 있으므로 --qwen-bin 필요")?,
                            talker: models_dir.join("qwen3tts/qwen-talker-0.6b-base-Q8_0.gguf"),
                            codec: models_dir.join("qwen3tts/qwen-tokenizer-12hz-Q8_0.gguf"),
                            instruct: None,
                            id: "qwen3tts".into(),
                            lib_dirs: qwen_libs.unwrap_or_default().split(':').filter(|s| !s.is_empty()).map(PathBuf::from).collect(),
                        };
                        eprintln!("혼합 모드: 프리셋 화자=Supertonic, 클로닝 화자 {:?}=Qwen3-TTS(느림, RTF≈6)", clone_refs.keys().collect::<Vec<_>>());
                        let hybrid = ab_tts::RoutingEngine { default: Box::new(engine), cloner: Box::new(qwen), refs: clone_refs };
                        run_build(&project_dir, &hybrid, &verifier, &anchors, tx, cancel).await?
                    }
                }
                #[cfg(not(feature = "onnx"))]
                {
                    let _ = (ort_lib, models_dir, asr_bin, voice, threads, qwen_bin, qwen_libs);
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

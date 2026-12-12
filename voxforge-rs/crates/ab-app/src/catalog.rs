//! 모델 카탈로그(데이터 파일) + 내 PC 적합도 + 내려받기(이어받기·sha256 검증)·삭제.
//! 카탈로그는 `catalog.json`(바이너리에 포함)이고, "카탈로그 갱신"으로 최신본을 받아 데이터 폴더에 캐시한다.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const EMBEDDED: &str = include_str!("catalog.json");
pub const REFRESH_URL: &str = "https://raw.githubusercontent.com/elleena3/voice-reader-tts-studio/claude/clever-johnson-j2b2w0/voxforge-rs/crates/ab-app/src/catalog.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSpec { pub url: String, pub path: String, pub size: u64, #[serde(default)] pub sha256: Option<String> }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: String, pub category: String, pub name: String, pub summary: String, pub when: String, pub measured: String,
    pub license: String, pub min_ram_gb: f64, #[serde(default)] pub rank: u32,
    /// gui = 이 화면에서 바로 쓸 수 있음 · engine_missing = 받을 수는 있으나 실행 엔진이 이 PC에 없음
    #[serde(default)] pub no_recommend: bool,
    pub status: String, #[serde(default)] pub engine: Option<String>, pub files: Vec<FileSpec>, #[serde(default)] pub tests: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Category { pub id: String, pub name: String, pub what: String }
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineSpec { pub id: String, pub name: String, pub what: String, pub status: String, #[serde(default)] pub size_mb: u64, #[serde(default)] pub note: String }
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog { pub updated: String, pub categories: Vec<Category>, pub engines: Vec<EngineSpec>, pub entries: Vec<Entry> }

/// 내려받기 허용 주소: 모델은 허깅페이스, 엔진은 GitHub 릴리스만. 파일 경로는 모델 폴더 밖으로 나갈 수 없다.
pub fn validate(c: &Catalog) -> Result<()> {
    anyhow::ensure!(!c.entries.is_empty(), "빈 카탈로그");
    for e in &c.entries {
        anyhow::ensure!(!e.files.is_empty(), "{}: 파일 없음", e.id);
        for f in &e.files {
            anyhow::ensure!(f.url.starts_with("https://huggingface.co/"), "{}: 허용되지 않은 주소 {}", e.id, f.url);
            let p = Path::new(&f.path);
            anyhow::ensure!(!p.is_absolute() && p.components().all(|c| matches!(c, Component::Normal(_))), "{}: 잘못된 경로 {}", e.id, f.path);
            if let Some(h) = &f.sha256 { anyhow::ensure!(h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()), "{}: sha256 형식", e.id); }
        }
    }
    Ok(())
}

pub fn load(cache_dir: &Path) -> Catalog {
    let emb: Catalog = serde_json::from_str(EMBEDDED).expect("내장 카탈로그");
    if let Ok(s) = std::fs::read_to_string(cache_dir.join("catalog.json")) {
        if let Ok(c) = serde_json::from_str::<Catalog>(&s) {
            if validate(&c).is_ok() && c.updated > emb.updated { return c; }
        }
    }
    emb
}

pub fn refresh(cache_dir: &Path) -> Result<Catalog> {
    let out = { use ab_core::proc::Quiet; Command::new("curl").quiet() }.args(["-fsSL", "--max-time", "20", REFRESH_URL]).output().context("curl 실행 실패")?;
    anyhow::ensure!(out.status.success(), "카탈로그를 받지 못했어요(비공개 저장소이거나 인터넷 문제일 수 있어요): {}", String::from_utf8_lossy(&out.stderr).trim());
    let c: Catalog = serde_json::from_slice(&out.stdout).context("카탈로그 형식 오류")?;
    validate(&c)?;
    std::fs::create_dir_all(cache_dir)?;
    std::fs::write(cache_dir.join("catalog.json"), &out.stdout)?;
    Ok(c)
}

// ------------------------------------------------------------------ 내 PC
#[derive(Debug, Clone, Serialize)]
pub struct Hardware { pub ram_total_gb: f64, pub ram_free_gb: f64, pub cores: usize, pub avx2: bool, pub disk_free_gb: f64, pub cpu: String }

pub fn hardware(models_dir: &Path) -> Hardware {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    sys.refresh_cpu_all();
    let disks = sysinfo::Disks::new_with_refreshed_list();
    let probe = models_dir.ancestors().find(|p| p.exists()).unwrap_or(Path::new("/")).to_path_buf();
    let free = disks.iter().filter(|d| probe.starts_with(d.mount_point())).max_by_key(|d| d.mount_point().as_os_str().len()).map(|d| d.available_space()).unwrap_or(0);
    #[cfg(target_arch = "x86_64")]
    let avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let avx2 = false;
    Hardware {
        ram_total_gb: sys.total_memory() as f64 / 1e9, ram_free_gb: sys.available_memory() as f64 / 1e9,
        cores: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1), avx2,
        disk_free_gb: free as f64 / 1e9, cpu: sys.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default(),
    }
}

/// good = 내 PC에 맞음 · slow = 느릴 수 있음 · low = 메모리 부족 위험. 어느 쪽이든 받는 것은 막지 않는다.
pub fn fit(e: &Entry, hw: &Hardware) -> &'static str {
    if hw.ram_total_gb < e.min_ram_gb { "low" } else if hw.ram_total_gb < e.min_ram_gb * 1.5 || (!hw.avx2 && e.category == "llm") { "slow" } else { "good" }
}

/// 분류마다 "이 PC에서 맞고(good) 지금 쓸 수 있는(gui) 것 중 rank가 가장 높은 것", 없으면 맞는 것 중 rank 최고.
pub fn recommended(c: &Catalog, hw: &Hardware) -> Vec<String> {
    let mut out = vec![];
    for cat in &c.categories {
        let pool: Vec<&Entry> = c.entries.iter().filter(|e| e.category == cat.id && fit(e, hw) == "good" && !e.no_recommend).collect();
        let usable: Vec<&&Entry> = pool.iter().filter(|e| e.status == "gui").collect();
        let pick = if cat.id == "tts" {
            // 음성 합성은 항상 지금 쓸 수 있는 기본 모델을 추천(복제 모델은 선택 사항)
            pool.iter().find(|e| e.status == "gui").copied()
        } else if !usable.is_empty() { usable.iter().max_by_key(|e| e.rank).copied().copied() } else { pool.iter().max_by_key(|e| e.rank).copied() };
        if let Some(e) = pick { out.push(e.id.clone()); }
    }
    out
}

// ------------------------------------------------------------------ 설치 상태 / 삭제
pub fn file_ok(models: &Path, f: &FileSpec) -> bool {
    std::fs::metadata(models.join(&f.path)).map(|m| m.len() == f.size).unwrap_or(false)
}
pub fn installed(models: &Path, e: &Entry) -> bool { e.files.iter().all(|f| file_ok(models, f)) }
pub fn bytes_present(models: &Path, e: &Entry) -> u64 {
    e.files.iter().map(|f| if file_ok(models, f) { f.size } else { std::fs::metadata(models.join(format!("{}.part", f.path))).map(|m| m.len()).unwrap_or(0).min(f.size) }).sum()
}

/// 다른 설치된 모델과 공유하는 파일(예: 토크나이저)은 남기고 지운다.
pub fn delete(models: &Path, c: &Catalog, id: &str) -> Result<usize> {
    let e = c.entries.iter().find(|e| e.id == id).context("없는 모델")?;
    let shared: std::collections::HashSet<&str> = c.entries.iter().filter(|o| o.id != id && installed(models, o)).flat_map(|o| o.files.iter().map(|f| f.path.as_str())).collect();
    let mut n = 0;
    for f in &e.files {
        let p = models.join(&f.path);
        let _ = std::fs::remove_file(models.join(format!("{}.part", f.path)));
        if shared.contains(f.path.as_str()) { continue; }
        if p.exists() { std::fs::remove_file(&p)?; n += 1; }
        if let Some(d) = p.parent() { let _ = std::fs::remove_dir(d); } // 비었을 때만 지워짐
    }
    Ok(n)
}

// ------------------------------------------------------------------ 내려받기
pub fn sha256_hex(p: &Path) -> Result<String> {
    let mut h = Sha256::new();
    std::io::copy(&mut std::fs::File::open(p)?, &mut h)?;
    Ok(hex::encode(h.finalize()))
}

/// 모델 하나(파일 여러 개)를 받는다. `.part`는 취소/실패해도 남겨 두어 다음에 이어받는다(curl -C -).
/// 반환: Ok(true)=완료, Ok(false)=취소됨. `progress(받은 바이트, 전체 바이트)`.
pub fn download_entry(models: &Path, e: &Entry, cancel: &CancellationToken, mut progress: impl FnMut(u64, u64)) -> Result<bool> {
    let total: u64 = e.files.iter().map(|f| f.size).sum();
    let mut done: u64 = e.files.iter().filter(|f| file_ok(models, f)).map(|f| f.size).sum();
    progress(done, total);
    for f in &e.files {
        if file_ok(models, f) { continue; }
        let dest = models.join(&f.path);
        let part = models.join(format!("{}.part", f.path));
        std::fs::create_dir_all(dest.parent().unwrap())?;
        let base = done;
        let mut child = { use ab_core::proc::Quiet; Command::new("curl").quiet() }.args(["-fL", "--retry", "3", "-C", "-", "-sS", "-o"]).arg(&part).arg(&f.url)
            .stdout(Stdio::null()).stderr(Stdio::piped()).spawn().context("curl 실행 실패")?;
        loop {
            if cancel.is_cancelled() { let _ = child.kill(); let _ = child.wait(); return Ok(false); }
            if let Some(st) = child.try_wait()? {
                if !st.success() {
                    let mut msg = String::new();
                    if let Some(mut s) = child.stderr.take() { use std::io::Read; let _ = s.read_to_string(&mut msg); }
                    // 이미 다 받은 파일에 이어받기를 요청하면 416이 올 수 있다: 크기가 맞으면 성공으로 본다.
                    if std::fs::metadata(&part).map(|m| m.len() == f.size).unwrap_or(false) { break; }
                    bail!("{} 다운로드 실패: {}", f.path, msg.trim());
                }
                break;
            }
            progress(base + std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0).min(f.size), total);
            std::thread::sleep(Duration::from_millis(300));
        }
        let got = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if got != f.size { bail!("{}: 크기가 맞지 않아요(받은 {got} / 기대 {}). 다시 누르면 이어서 받아요", f.path, f.size); }
        if let Some(want) = &f.sha256 {
            let have = sha256_hex(&part)?;
            if !have.eq_ignore_ascii_case(want) { let _ = std::fs::remove_file(&part); bail!("{}: 파일이 손상됐어요(SHA-256 불일치). 지우고 다시 받아야 해요", f.path); }
        }
        std::fs::rename(&part, &dest)?;
        done += f.size;
        progress(done, total);
    }
    Ok(true)
}

pub fn disk_check(models: &Path, e: &Entry, hw: &Hardware) -> Result<()> {
    let need = e.files.iter().map(|f| if file_ok(models, f) { 0 } else { f.size.saturating_sub(std::fs::metadata(models.join(format!("{}.part", f.path))).map(|m| m.len()).unwrap_or(0)) }).sum::<u64>() as f64 / 1e9;
    anyhow::ensure!(need + 0.5 <= hw.disk_free_gb, "저장 공간이 부족해요(필요 약 {:.1}GB, 남은 공간 {:.1}GB)", need + 0.5, hw.disk_free_gb);
    Ok(())
}

pub fn models_root_exists(p: &Path) -> PathBuf { p.to_path_buf() }

#[cfg(test)]
mod tests {
    use super::*;
    fn cat() -> Catalog { serde_json::from_str(EMBEDDED).unwrap() }
    fn hw(ram: f64) -> Hardware { Hardware { ram_total_gb: ram, ram_free_gb: ram / 2.0, cores: 4, avx2: true, disk_free_gb: 100.0, cpu: String::new() } }
    #[test]
    fn embedded_catalog_is_valid_and_complete() {
        let c = cat();
        validate(&c).unwrap();
        for id in ["supertonic3", "qwen35_9b", "qwen35_4b", "cohere_nano_q4", "wespeaker", "qwen3tts_base"] { assert!(c.entries.iter().any(|e| e.id == id), "{id}"); }
        // 모든 항목에 쉬운 설명이 있다
        assert!(c.entries.iter().all(|e| e.summary.chars().count() > 15 && e.when.chars().count() > 5 && !e.measured.is_empty()));
    }
    #[test]
    fn fit_badges_and_recommendation_for_16gb_pc() {
        let c = cat();
        let get = |id: &str| c.entries.iter().find(|e| e.id == id).unwrap();
        assert_eq!(fit(get("qwen35_9b"), &hw(16.0)), "good");
        assert_eq!(fit(get("qwen35_9b"), &hw(12.0)), "slow");
        assert_eq!(fit(get("qwen35_9b"), &hw(8.0)), "low");
        let rec = recommended(&c, &hw(16.0));
        assert!(rec.contains(&"supertonic3".to_string()) && rec.contains(&"qwen35_9b".to_string()) && !rec.contains(&"qwen35_4b".to_string()));
        assert!(recommended(&c, &hw(8.0)).contains(&"qwen35_4b".to_string()) || !recommended(&c, &hw(8.0)).contains(&"qwen35_9b".to_string()));
    }
    #[test]
    fn rejects_foreign_hosts_and_path_escape() {
        let mut c = cat();
        c.entries[0].files[0].url = "https://evil.example/x".into();
        assert!(validate(&c).is_err());
        let mut c = cat();
        c.entries[0].files[0].path = "../../etc/passwd".into();
        assert!(validate(&c).is_err());
    }
    #[test]
    fn shared_files_survive_delete() {
        let d = std::env::temp_dir().join(format!("vf-cat-{}", std::process::id()));
        let mut c = cat();
        // 작은 가짜 파일로 두 모델이 파일 하나를 공유하는 상황을 만든다.
        for e in c.entries.iter_mut().filter(|e| e.id.starts_with("qwen3tts")) { for f in e.files.iter_mut() { f.size = 3; f.sha256 = None; } }
        for e in c.entries.iter().filter(|e| e.id.starts_with("qwen3tts")) { for f in &e.files { std::fs::create_dir_all(d.join(&f.path).parent().unwrap()).unwrap(); std::fs::write(d.join(&f.path), b"abc").unwrap(); } }
        assert!(installed(&d, c.entries.iter().find(|e| e.id == "qwen3tts_base").unwrap()));
        delete(&d, &c, "qwen3tts_base").unwrap();
        let tok = "qwen3tts/qwen-tokenizer-12hz-Q8_0.gguf";
        assert!(d.join(tok).exists(), "공유 토크나이저는 남아야 함");
        assert!(!d.join("qwen3tts/qwen-talker-0.6b-base-Q8_0.gguf").exists());
        delete(&d, &c, "qwen3tts_custom").unwrap();
        assert!(!d.join(tok).exists());
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn resume_and_sha_verification_with_local_files() {
        let d = std::env::temp_dir().join(format!("vf-dl-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let src = d.join("src.bin");
        std::fs::write(&src, vec![7u8; 200_000]).unwrap();
        let sha = sha256_hex(&src).unwrap();
        let mk = |sha: &str| Entry { id: "t".into(), category: "tts".into(), name: "t".into(), summary: String::new(), when: String::new(), measured: String::new(), license: String::new(), min_ram_gb: 1.0, rank: 1, status: "gui".into(), no_recommend: false, engine: None,
            files: vec![FileSpec { url: format!("file://{}", src.display()), path: "m/x.bin".into(), size: 200_000, sha256: Some(sha.into()) }], tests: vec![] };
        let models = d.join("models");
        // 앞부분 .part가 남아 있어도 이어받아 완성된다
        std::fs::create_dir_all(models.join("m")).unwrap();
        std::fs::write(models.join("m/x.bin.part"), vec![7u8; 50_000]).unwrap();
        let ok = download_entry(&models, &mk(&sha), &CancellationToken::new(), |_, _| {}).unwrap();
        assert!(ok && installed(&models, &mk(&sha)));
        // 해시가 틀리면 설치되지 않고 .part도 지운다
        let models2 = d.join("models2");
        let err = download_entry(&models2, &mk(&"0".repeat(64)), &CancellationToken::new(), |_, _| {}).unwrap_err().to_string();
        assert!(err.contains("SHA-256"), "{err}");
        assert!(!installed(&models2, &mk(&sha)));
        // 취소하면 false, .part는 유지(이어받기용)
        let c = CancellationToken::new(); c.cancel();
        assert!(!download_entry(&d.join("models3"), &mk(&sha), &c, |_, _| {}).unwrap());
        let _ = std::fs::remove_dir_all(&d);
    }
}

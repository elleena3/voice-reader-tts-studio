//! 자동 업데이트: GitHub Releases 조회 → 설치 파일 다운로드 → SHA-256 검증 → 설치 실행.
//!
//! HTTPS는 OS에 기본 포함된 `curl`(Windows 10+ 의 `curl.exe`)에 맡겨 TLS 의존성을 늘리지 않는다.
//! 무결성 검증은 릴리스에 함께 올라간 `.sha256`과의 대조이며(전송 오류/변조 일부 방어),
//! 코드 서명이 아니다. 서명 없는 설치 파일은 Windows SmartScreen 경고가 뜰 수 있다.
use anyhow::{bail, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const DEFAULT_REPO: &str = "elleena3/voice-reader-tts-studio";
/// 같은 저장소에 크롬 확장 등 다른 릴리스가 있을 수 있어 태그 접두사로 구분한다.
pub const TAG_PREFIX: &str = "voxforge-v";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub installer_url: String,
    pub installer_name: String,
    pub sha_url: String,
    pub notes: String,
}

pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim().trim_start_matches('v');
    let core = s.split(['-', '+']).next()?;
    let mut it = core.split('.');
    let a = it.next()?.parse().ok()?;
    let b = it.next().unwrap_or("0").parse().ok()?;
    let c = it.next().unwrap_or("0").parse().ok()?;
    if it.next().is_some() { return None; }
    Some((a, b, c))
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// 릴리스 목록 JSON에서 현재보다 새로운 최신 안정 릴리스(설치 파일 + .sha256 모두 있는 것)를 고른다.
pub fn pick_latest(releases: &Value, current: &str) -> Option<Release> {
    let mut best: Option<((u64, u64, u64), Release)> = None;
    for r in releases.as_array()? {
        if r["draft"].as_bool() == Some(true) || r["prerelease"].as_bool() == Some(true) { continue; }
        let tag = r["tag_name"].as_str()?;
        let Some(ver) = tag.strip_prefix(TAG_PREFIX) else { continue };
        let Some(vt) = parse_version(ver) else { continue };
        if !is_newer(ver, current) { continue; }
        let assets = r["assets"].as_array()?;
        let find = |pred: &dyn Fn(&str) -> bool| {
            assets.iter().find_map(|a| {
                let n = a["name"].as_str()?;
                pred(n).then(|| (n.to_string(), a["browser_download_url"].as_str().unwrap_or("").to_string()))
            })
        };
        let Some((iname, iurl)) = find(&|n| n.starts_with("voxforge-setup-") && n.ends_with(".exe")) else { continue };
        let Some((_, surl)) = find(&|n| n == format!("{iname}.sha256")) else { continue };
        if iurl.is_empty() || surl.is_empty() { continue; }
        let rel = Release {
            version: ver.to_string(),
            installer_url: iurl,
            installer_name: iname,
            sha_url: surl,
            notes: r["body"].as_str().unwrap_or("").to_string(),
        };
        if best.as_ref().is_none_or(|(bv, _)| vt > *bv) { best = Some((vt, rel)); }
    }
    best.map(|(_, r)| r)
}

fn repo() -> String {
    std::env::var("VOXFORGE_UPDATE_REPO").unwrap_or_else(|_| DEFAULT_REPO.to_string())
}

fn curl(args: &[&str], max_time: u32) -> Result<Vec<u8>> {
    let mut cmd = { use ab_core::proc::Quiet; Command::new("curl").quiet() };
    cmd.args(["-fsSL", "--max-time", &max_time.to_string(), "-H", "User-Agent: voxforge-updater"]);
    // 비공개 저장소/속도 제한용 토큰(선택).
    if let Ok(t) = std::env::var("VOXFORGE_UPDATE_TOKEN") {
        cmd.args(["-H", &format!("Authorization: Bearer {t}")]);
    }
    let out = cmd.args(args).output().context("curl 실행 실패(curl이 설치되어 있어야 합니다)")?;
    if !out.status.success() {
        bail!("다운로드 실패: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

/// 저장소의 `releases/latest.json`(GitHub Release를 못 만드는 환경용 업데이트 채널).
/// 예: {"version":"1.3.1","installer":"voxforge-setup-1.3.1.exe","notes":"..."} — 설치 파일과 .sha256은 같은 폴더.
pub const MANIFEST_URL: &str = "https://raw.githubusercontent.com/elleena3/voice-reader-tts-studio/claude/clever-johnson-j2b2w0/voxforge-rs/releases/latest.json";

fn manifest_url() -> String {
    std::env::var("VOXFORGE_UPDATE_MANIFEST").unwrap_or_else(|_| MANIFEST_URL.to_string())
}

pub fn pick_manifest(m: &Value, base_url: &str, current: &str) -> Option<Release> {
    let ver = m["version"].as_str()?;
    let name = m["installer"].as_str()?;
    // 파일명은 서버가 준 값: 경로 구분자·이상한 문자가 있으면 거부(경로 주입 방지).
    if !name.starts_with("voxforge-setup-") || !name.ends_with(".exe") || name.contains(['/', '\\', ':', '?', '#', ' ']) { return None; }
    parse_version(ver)?;
    if !is_newer(ver, current) { return None; }
    let base = base_url.rsplit_once('/')?.0;
    Some(Release {
        version: ver.to_string(),
        installer_url: format!("{base}/{name}"),
        installer_name: name.to_string(),
        sha_url: format!("{base}/{name}.sha256"),
        notes: m["notes"].as_str().unwrap_or("").to_string(),
    })
}

/// 새 버전이 있으면 `Some`. 두 채널(latest.json → GitHub Releases) 모두 실패해야 `Err`.
pub fn check(max_time: u32) -> Result<Option<Release>> {
    let murl = manifest_url();
    let m = curl(&[&murl], max_time).and_then(|b| Ok(serde_json::from_slice::<Value>(&b)?));
    if let Ok(j) = &m {
        if let Some(r) = pick_manifest(j, &murl, CURRENT) { return Ok(Some(r)); }
    }
    let url = format!("https://api.github.com/repos/{}/releases?per_page=30", repo());
    let rel = curl(&["-H", "Accept: application/vnd.github+json", &url], max_time)
        .and_then(|body| serde_json::from_slice::<Value>(&body).context("릴리스 응답 파싱 실패"));
    match rel {
        Ok(json) => Ok(pick_latest(&json, CURRENT)),
        Err(e) => if m.is_ok() { Ok(None) } else { Err(e) },
    }
}

pub fn sha256_file(p: &Path) -> Result<String> {
    let mut h = Sha256::new();
    let mut f = std::fs::File::open(p)?;
    std::io::copy(&mut f, &mut h)?;
    Ok(hex::encode(h.finalize()))
}

/// `.sha256` 파일(`<hex>  <name>` 형식 또는 hex만)에서 해시를 뽑는다.
pub fn parse_sha_file(text: &str) -> Option<String> {
    let h = text.split_whitespace().next()?.to_ascii_lowercase();
    (h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit())).then_some(h)
}

/// 설치 파일을 내려받고 해시를 검증한 뒤 경로를 반환한다. 검증 실패 시 파일을 지운다.
pub fn download_verified(rel: &Release) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join("voxforge-update");
    std::fs::create_dir_all(&dir)?;
    // 파일명은 서버가 준 값이므로 경로 구분자를 제거해 디렉터리 탈출을 막는다.
    let safe: String = rel.installer_name.chars().filter(|c| !matches!(c, '/' | '\\' | ':')).collect();
    let dest = dir.join(safe);
    let sha_text = String::from_utf8_lossy(&curl(&[&rel.sha_url], 30)?).to_string();
    let want = parse_sha_file(&sha_text).context(".sha256 파일 형식이 올바르지 않습니다")?;
    let bytes = curl(&[&rel.installer_url], 1800)?;
    std::fs::write(&dest, &bytes)?;
    let got = sha256_file(&dest)?;
    if got != want {
        let _ = std::fs::remove_file(&dest);
        bail!("SHA-256 불일치(기대 {want}, 실제 {got}). 설치를 중단했습니다.");
    }
    Ok(dest)
}

/// Windows: 설치 프로그램을 조용히(/S) 띄우고 즉시 반환한다(현재 exe는 곧 종료되어야 덮어쓸 수 있다).
#[cfg(windows)]
pub fn launch_installer(path: &Path) -> Result<()> {
    Command::new(path).arg("/S").spawn().context("설치 프로그램 실행 실패")?;
    Ok(())
}
#[cfg(not(windows))]
pub fn launch_installer(path: &Path) -> Result<()> {
    bail!("Windows가 아니므로 자동 설치를 실행하지 않습니다. 내려받은 파일: {}", path.display())
}

fn stamp_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("voxforge").join("last_update_check")
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// 하루 1회만 조회하도록 시각을 기록한다. 조회해야 하면 true.
pub fn due_for_check() -> bool {
    let p = stamp_path();
    let last: u64 = std::fs::read_to_string(&p).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    if now_secs().saturating_sub(last) < 86_400 { return false; }
    if let Some(d) = p.parent() { let _ = std::fs::create_dir_all(d); }
    let _ = std::fs::write(&p, now_secs().to_string());
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rel(tag: &str, with_sha: bool, pre: bool) -> Value {
        let n = format!("voxforge-setup-{}.exe", tag.trim_start_matches(TAG_PREFIX));
        let mut assets = vec![json!({"name": n, "browser_download_url": format!("https://x/{n}")})];
        if with_sha { assets.push(json!({"name": format!("{n}.sha256"), "browser_download_url": format!("https://x/{n}.sha256")})); }
        json!({"tag_name": tag, "draft": false, "prerelease": pre, "body": "notes", "assets": assets})
    }

    #[test]
    fn manifest_channel() {
        let base = "https://raw.example/x/releases/latest.json";
        let m = json!({"version": "1.3.1", "installer": "voxforge-setup-1.3.1.exe", "notes": "n"});
        let r = pick_manifest(&m, base, "1.3.0").unwrap();
        assert_eq!(r.installer_url, "https://raw.example/x/releases/voxforge-setup-1.3.1.exe");
        assert_eq!(r.sha_url, "https://raw.example/x/releases/voxforge-setup-1.3.1.exe.sha256");
        assert!(pick_manifest(&m, base, "1.3.1").is_none());
        let bad = json!({"version": "9.0.0", "installer": "../evil.exe"});
        assert!(pick_manifest(&bad, base, "1.0.0").is_none());
        let bad2 = json!({"version": "9.0.0", "installer": "voxforge-setup-9.exe?x=1"});
        assert!(pick_manifest(&bad2, base, "1.0.0").is_none());
    }

    #[test]
    fn version_ordering() {
        assert!(is_newer("1.10.0", "1.9.9"));
        assert!(is_newer("v2.0", "1.9.9"));
        assert!(!is_newer("1.1.0", "1.1.0"));
        assert!(!is_newer("garbage", "1.1.0"));
        assert_eq!(parse_version("1.2.3-beta+4"), Some((1, 2, 3)));
    }

    #[test]
    fn picks_highest_stable_with_checksum_and_ignores_foreign_tags() {
        let list = json!([
            rel("voxforge-v1.2.0", true, false),
            rel("voxforge-v1.3.0", true, true),   // 프리릴리스 제외
            rel("voxforge-v1.4.0", false, false), // .sha256 없음 → 제외
            rel("voxforge-v1.1.0", true, false),  // 현재 버전 → 제외
            rel("ext-v9.0.0", true, false),       // 다른 제품 태그 → 제외
            rel("voxforge-v1.2.5", true, false),
        ]);
        let r = pick_latest(&list, "1.1.0").unwrap();
        assert_eq!(r.version, "1.2.5");
        assert!(r.sha_url.ends_with(".sha256"));
        assert!(pick_latest(&list, "1.2.5").is_none());
    }

    #[test]
    fn download_verifies_checksum_and_deletes_on_mismatch() {
        let d = std::env::temp_dir().join(format!("vf-upd-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let exe = d.join("voxforge-setup-9.9.9.exe");
        std::fs::write(&exe, b"fake installer bytes").unwrap();
        let good = sha256_file(&exe).unwrap();
        let sha_ok = d.join("ok.sha256");
        let sha_bad = d.join("bad.sha256");
        std::fs::write(&sha_ok, format!("{good}  voxforge-setup-9.9.9.exe\n")).unwrap();
        std::fs::write(&sha_bad, format!("{}  x\n", "0".repeat(64))).unwrap();
        let mk = |sha: &Path| Release {
            version: "9.9.9".into(),
            installer_url: format!("file://{}", exe.display()),
            installer_name: "../voxforge-setup-9.9.9.exe".into(), // 경로 탈출 시도는 무력화되어야 함
            sha_url: format!("file://{}", sha.display()),
            notes: String::new(),
        };
        let p = download_verified(&mk(&sha_ok)).unwrap();
        assert_eq!(p.file_name().unwrap(), "..voxforge-setup-9.9.9.exe");
        assert!(p.starts_with(std::env::temp_dir().join("voxforge-update")));
        let err = download_verified(&mk(&sha_bad)).unwrap_err().to_string();
        assert!(err.contains("SHA-256 불일치"), "{err}");
        assert!(!p.exists(), "불일치 시 파일을 지워야 함");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn sha_file_formats() {
        let h = "a".repeat(64);
        assert_eq!(parse_sha_file(&format!("{h}  voxforge-setup-1.2.0.exe\n")), Some(h.clone()));
        assert_eq!(parse_sha_file(&h.to_uppercase()), Some(h));
        assert!(parse_sha_file("nothex").is_none());
    }
}

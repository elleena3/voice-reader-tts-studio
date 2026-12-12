//! M1 합격 ①: 부모 프로세스가 강제 종료(SIGKILL)돼도 사이드카 잔존 0건.
#![cfg(unix)]
use ab_core::process_guard::spawn_guarded;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn pid_alive(pid: i32) -> bool {
    // 좀비는 /proc/<pid>/stat 의 상태가 Z 이므로 "살아있음"으로 보지 않는다.
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(s) => s.rsplit(") ").next().map_or(false, |rest| !rest.starts_with('Z')),
        Err(_) => false,
    }
}

/// 헬퍼 모드: 이 테스트 바이너리를 재실행했을 때만 동작한다. tokio 블로킹 스레드에서 spawn해
/// "부모 스레드 종료로 조기 사망" 회귀도 함께 검증한다(스레드가 먼저 끝나도 사이드카는 살아 있어야 함).
#[test]
fn helper_entry() {
    if std::env::var("AB_GUARD_HELPER").is_err() {
        return;
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    let child = rt.block_on(async {
        tokio::task::spawn_blocking(|| {
            let mut c = Command::new("sleep");
            c.arg("1000");
            spawn_guarded(c).unwrap()
        })
        .await
        .unwrap()
    });
    println!("SIDECAR_PID={}", child.id());
    std::thread::sleep(Duration::from_secs(60));
}

#[test]
fn sidecar_dies_when_parent_is_sigkilled() {
    if std::env::var("AB_GUARD_HELPER").is_ok() {
        return;
    }
    let mut helper = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "helper_entry", "--nocapture", "--test-threads=1"])
        .env("AB_GUARD_HELPER", "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(helper.stdout.take().unwrap());
    let mut sidecar_pid = 0i32;
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut line = String::new();
    while Instant::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        // libtest가 "test helper_entry ... " 접두를 같은 줄에 찍으므로 find로 찾는다.
        if let Some(i) = line.find("SIDECAR_PID=") {
            sidecar_pid = line[i + "SIDECAR_PID=".len()..].trim().parse().unwrap();
            break;
        }
    }
    assert!(sidecar_pid > 0, "헬퍼가 사이드카 PID를 출력하지 않음");
    // 스포너 스레드는 살아 있으므로 spawn_blocking 스레드가 끝나도 사이드카는 살아 있어야 한다.
    std::thread::sleep(Duration::from_millis(500));
    assert!(pid_alive(sidecar_pid), "부모 생존 중인데 사이드카가 조기 사망");

    helper.kill().unwrap(); // SIGKILL
    helper.wait().unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && pid_alive(sidecar_pid) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!pid_alive(sidecar_pid), "부모 강제 종료 후 사이드카 {sidecar_pid} 잔존");
}

#[test]
fn drop_terminates_and_reaps() {
    let mut c = Command::new("sleep");
    c.arg("1000");
    let g = spawn_guarded(c).unwrap();
    let pid = g.id() as i32;
    assert!(pid_alive(pid));
    drop(g);
    assert!(!pid_alive(pid), "Drop 후 프로세스 잔존");
}

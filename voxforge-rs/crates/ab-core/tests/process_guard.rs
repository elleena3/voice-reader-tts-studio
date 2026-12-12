//! M1 합격 ①: 부모 프로세스가 강제 종료(SIGKILL)돼도 사이드카 잔존 0건.
#![cfg(target_os = "linux")]
use ab_core::process_guard::spawn_guarded;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn pid_alive(pid: i32) -> bool {
    // 좀비는 /proc/<pid>/stat 의 상태가 Z 이므로 "살아있음"으로 보지 않는다.
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(s) => s.rsplit(") ").next().is_some_and(|rest| !rest.starts_with('Z')),
        Err(_) => false,
    }
}

/// 헬퍼 모드(환경변수 `AB_GUARD_HELPER` = guarded | naive). 이 테스트 바이너리를 재실행했을 때만 동작한다.
/// 사이드카를 **짧게 사는 std 스레드에서 spawn하고 join(스레드 종료 확정)** 한 뒤에야 PID를 출력한다.
/// - guarded: `spawn_guarded`(전용 스포너 스레드) → 스폰 스레드가 죽어도 사이드카는 살아 있어야 한다.
/// - naive: 같은 스레드에서 `pre_exec`+`prctl(PDEATHSIG)`를 직접 호출 → 스레드 종료와 함께 사이드카가 죽는다(회귀 대조군).
#[test]
fn helper_entry() {
    let Ok(mode) = std::env::var("AB_GUARD_HELPER") else { return };
    let pid = std::thread::spawn(move || {
        if mode == "naive" {
            use std::os::unix::process::CommandExt;
            let mut c = Command::new("sleep");
            c.arg("1000");
            unsafe {
                c.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0);
                    Ok(())
                });
            }
            let child = c.spawn().unwrap();
            let pid = child.id();
            std::mem::forget(child);
            pid
        } else {
            let mut c = Command::new("sleep");
            c.arg("1000");
            let g = spawn_guarded(c).unwrap();
            let pid = g.id();
            std::mem::forget(g); // Drop이 죽이지 않도록: 오직 커널 가드만 검증한다
            pid
        }
    })
    .join()
    .unwrap(); // ← 스폰한 스레드는 여기서 확실히 종료됨
    println!("SIDECAR_PID={pid}");
    std::thread::sleep(Duration::from_secs(60));
}

/// (스폰 스레드 종료 후에도 사이드카 생존?, 부모 SIGKILL 후 사이드카 사망?)
fn run_helper(mode: &str) -> (bool, bool) {
    let mut helper = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "helper_entry", "--nocapture", "--test-threads=1"])
        .env("AB_GUARD_HELPER", mode)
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
    std::thread::sleep(Duration::from_millis(700));
    let alive_after_thread_exit = pid_alive(sidecar_pid);

    helper.kill().unwrap(); // 부모 SIGKILL
    helper.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && pid_alive(sidecar_pid) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let dead = !pid_alive(sidecar_pid);
    if !dead {
        unsafe { libc::kill(sidecar_pid, libc::SIGKILL) }; // 테스트 정리
    }
    (alive_after_thread_exit, dead)
}

#[test]
fn guarded_sidecar_survives_spawning_thread_exit_and_dies_with_parent() {
    if std::env::var("AB_GUARD_HELPER").is_ok() {
        return;
    }
    let (alive, dead) = run_helper("guarded");
    assert!(alive, "스폰 스레드 종료 후 사이드카가 조기 사망(PDEATHSIG 스레드 의미 회귀)");
    assert!(dead, "부모 강제 종료 후 사이드카 잔존");
}

/// 대조군: 순진하게 스레드에서 직접 prctl하면 스레드 종료 시 사이드카가 죽는다 → 위 테스트가 이 결함을 실제로 잡아낸다는 증거.
#[test]
fn naive_pdeathsig_dies_when_spawning_thread_exits() {
    if std::env::var("AB_GUARD_HELPER").is_ok() {
        return;
    }
    let (alive, _) = run_helper("naive");
    assert!(!alive, "대조군이 생존함: 테스트가 스레드 종료 경로를 검증하지 못하고 있음");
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

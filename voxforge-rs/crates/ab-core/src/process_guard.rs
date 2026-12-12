//! OS 커널 수준 사이드카 프로세스 가드.
//!
//! * Linux: `PR_SET_PDEATHSIG(SIGKILL)`. 이 신호는 "부모 *스레드*"가 종료될 때 발사되므로
//!   (v1.1 수정) tokio 워커/블로킹 스레드에서 직접 spawn하면 사이드카가 조기 사망한다.
//!   → 프로세스 수명과 같은 전용 스포너 스레드에서만 spawn 하고,
//!   `prctl` 직후 `getppid()` 재확인으로 "spawn 직전 부모 사망" 레이스를 닫는다.
//! * Windows: `CREATE_SUSPENDED` → Job Object(`KILL_ON_JOB_CLOSE`) 바인딩 → `ResumeThread`.
use std::io;
use std::process::Command;

#[cfg(target_os = "linux")]
pub use unix_impl::GuardedChild;
#[cfg(all(unix, not(target_os = "linux")))]
pub use fallback_impl::GuardedChild;
#[cfg(windows)]
pub use win_impl::GuardedChild;

pub fn spawn_guarded(cmd: Command) -> io::Result<GuardedChild> {
    GuardedChild::spawn(cmd)
}

/// Linux 외 Unix(macOS 등) 폴백: 커널 수준 보장이 **없다**. 정상 종료/Drop 시에만 자식을 회수하며,
/// 부모가 SIGKILL로 죽으면 사이드카가 남을 수 있다(문서화된 한계).
#[cfg(all(unix, not(target_os = "linux")))]
mod fallback_impl {
    use std::io;
    use std::process::{Child, Command};

    pub struct GuardedChild {
        child: Option<Child>,
    }

    impl GuardedChild {
        pub fn spawn(mut cmd: Command) -> io::Result<Self> {
            Ok(Self { child: Some(cmd.spawn()?) })
        }
        pub fn id(&self) -> u32 {
            self.child.as_ref().map_or(0, |c| c.id())
        }
        pub fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
            match self.child.as_mut() {
                Some(c) => c.try_wait(),
                None => Ok(None),
            }
        }
        pub fn terminate_and_wait(&mut self) -> io::Result<()> {
            if let Some(mut c) = self.child.take() {
                let _ = c.kill();
                c.wait()?;
            }
            Ok(())
        }
    }

    impl Drop for GuardedChild {
        fn drop(&mut self) {
            let _ = self.terminate_and_wait();
        }
    }
}

#[cfg(target_os = "linux")]
mod unix_impl {
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::sync::mpsc::{channel, Sender};
    use std::sync::{Mutex, OnceLock};

    type Job = (Command, Sender<io::Result<Child>>);
    static SPAWNER: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();

    fn spawner() -> &'static Mutex<Sender<Job>> {
        SPAWNER.get_or_init(|| {
            let (tx, rx) = channel::<Job>();
            std::thread::Builder::new()
                .name("ab-sidecar-spawner".into())
                .spawn(move || {
                    for (mut cmd, reply) in rx {
                        let parent_pid = unsafe { libc::getpid() };
                        // SAFETY: pre_exec 내부에서는 async-signal-safe 함수만 호출한다.
                        unsafe {
                            cmd.pre_exec(move || {
                                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0) != 0 {
                                    return Err(io::Error::last_os_error());
                                }
                                if libc::getppid() != parent_pid {
                                    libc::_exit(1);
                                }
                                Ok(())
                            });
                        }
                        let _ = reply.send(cmd.spawn());
                    }
                })
                .expect("스포너 스레드 생성 실패");
            Mutex::new(tx)
        })
    }

    pub struct GuardedChild {
        child: Option<Child>,
    }

    impl GuardedChild {
        pub fn spawn(cmd: Command) -> io::Result<Self> {
            let (rtx, rrx) = channel();
            spawner()
                .lock()
                .map_err(|_| io::Error::other("스포너 뮤텍스 poisoned"))?
                .send((cmd, rtx))
                .map_err(|_| io::Error::other("스포너 스레드 종료됨"))?;
            let child = rrx.recv().map_err(|_| io::Error::other("스포너 응답 없음"))??;
            Ok(Self { child: Some(child) })
        }

        pub fn id(&self) -> u32 {
            self.child.as_ref().map_or(0, |c| c.id())
        }

        pub fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
            match self.child.as_mut() {
                Some(c) => c.try_wait(),
                None => Ok(None),
            }
        }

        /// 종료시키고 회수(wait)까지 완료한다. Phase 전환 시 메모리 즉시 반환 보장용.
        pub fn terminate_and_wait(&mut self) -> io::Result<()> {
            if let Some(mut c) = self.child.take() {
                let _ = c.kill();
                c.wait()?;
            }
            Ok(())
        }
    }

    impl Drop for GuardedChild {
        fn drop(&mut self) {
            let _ = self.terminate_and_wait();
        }
    }
}

#[cfg(windows)]
mod win_impl {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::process::Command;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, GetExitCodeProcess, ResumeThread, WaitForSingleObject, CREATE_SUSPENDED,
        CREATE_UNICODE_ENVIRONMENT, INFINITE, PROCESS_INFORMATION, STARTUPINFOW,
    };

    pub struct GuardedChild {
        process: HANDLE,
        job: HANDLE,
        pid: u32,
    }

    // HANDLE은 raw 포인터/정수이지만 소유권을 이 구조체가 독점한다.
    unsafe impl Send for GuardedChild {}

    fn quote(arg: &std::ffi::OsStr) -> Vec<u16> {
        let s: Vec<u16> = arg.encode_wide().collect();
        let needs = s.is_empty() || s.iter().any(|&c| c == b' ' as u16 || c == b'\t' as u16 || c == b'"' as u16);
        if !needs {
            return s;
        }
        let mut out = vec![b'"' as u16];
        let mut backslashes = 0usize;
        for &c in &s {
            if c == b'\\' as u16 {
                backslashes += 1;
            } else if c == b'"' as u16 {
                out.extend(std::iter::repeat(b'\\' as u16).take(backslashes * 2 + 1));
                out.push(c);
                backslashes = 0;
            } else {
                out.extend(std::iter::repeat(b'\\' as u16).take(backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
        out.extend(std::iter::repeat(b'\\' as u16).take(backslashes * 2));
        out.push(b'"' as u16);
        out
    }

    impl GuardedChild {
        pub fn spawn(cmd: Command) -> io::Result<Self> {
            let mut cmdline: Vec<u16> = quote(cmd.get_program());
            for a in cmd.get_args() {
                cmdline.push(b' ' as u16);
                cmdline.extend(quote(a));
            }
            cmdline.push(0);

            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ) == 0
                {
                    let e = io::Error::last_os_error();
                    CloseHandle(job);
                    return Err(e);
                }

                let mut si: STARTUPINFOW = std::mem::zeroed();
                si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
                let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
                let ok = CreateProcessW(
                    std::ptr::null(),
                    cmdline.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
                    std::ptr::null(),
                    std::ptr::null(),
                    &si,
                    &mut pi,
                );
                if ok == 0 {
                    let e = io::Error::last_os_error();
                    CloseHandle(job);
                    return Err(e);
                }
                if AssignProcessToJobObject(job, pi.hProcess) == 0 {
                    let e = io::Error::last_os_error();
                    windows_sys::Win32::System::Threading::TerminateProcess(pi.hProcess, 1);
                    CloseHandle(pi.hThread);
                    CloseHandle(pi.hProcess);
                    CloseHandle(job);
                    return Err(e);
                }
                ResumeThread(pi.hThread);
                CloseHandle(pi.hThread);
                Ok(Self { process: pi.hProcess, job, pid: pi.dwProcessId })
            }
        }

        pub fn id(&self) -> u32 {
            self.pid
        }

        pub fn try_wait(&mut self) -> io::Result<Option<u32>> {
            unsafe {
                if WaitForSingleObject(self.process, 0) == WAIT_OBJECT_0 {
                    let mut code = 0u32;
                    GetExitCodeProcess(self.process, &mut code);
                    Ok(Some(code))
                } else {
                    Ok(None)
                }
            }
        }

        pub fn terminate_and_wait(&mut self) -> io::Result<()> {
            unsafe {
                if !self.job.is_null() {
                    TerminateJobObject(self.job, 1);
                    WaitForSingleObject(self.process, INFINITE);
                    CloseHandle(self.process);
                    CloseHandle(self.job);
                    self.process = std::ptr::null_mut();
                    self.job = std::ptr::null_mut();
                }
            }
            Ok(())
        }
    }

    impl Drop for GuardedChild {
        fn drop(&mut self) {
            let _ = self.terminate_and_wait();
        }
    }
}

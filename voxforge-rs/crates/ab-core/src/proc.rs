//! 자식 프로세스를 띄울 때 Windows에서 검은 콘솔 창이 깜빡이지 않게 한다.
//! (GUI 프로그램은 콘솔이 없어서, curl/ffmpeg 같은 콘솔 프로그램을 그냥 실행하면 실행할 때마다 창이 새로 뜬다.)
use std::process::Command;

pub trait Quiet: Sized {
    /// Windows: CREATE_NO_WINDOW 플래그. 다른 OS에서는 아무 일도 하지 않는다.
    fn quiet(self) -> Self;
}

impl Quiet for Command {
    #[cfg(windows)]
    fn quiet(mut self) -> Self {
        use std::os::windows::process::CommandExt;
        self.creation_flags(0x0800_0000);
        self
    }
    #[cfg(not(windows))]
    fn quiet(self) -> Self {
        self
    }
}

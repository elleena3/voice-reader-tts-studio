// Windows에서는 콘솔 창 없이 실행(바탕화면/시작 메뉴 바로가기용).
#![cfg_attr(windows, windows_subsystem = "windows")]

#[tokio::main]
async fn main() {
    if let Err(e) = ab_app::gui::run().await {
        ab_app::gui::report_fatal(&format!("{e:#}"));
    }
}

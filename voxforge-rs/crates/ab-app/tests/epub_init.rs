//! EPUB 수집 통합: 합성 EPUB(코드로 생성) → 챕터/청크 → DB. 실제 상용 EPUB 파일로는 아직 검증하지 않았다.
use ab_app::pipeline::*;
use ab_core::db::DbHandle;
use ab_core::models::{ChunkStatus, MathVerbosity};
use std::io::Write;

#[tokio::test]
async fn epub_chapters_become_chunks_and_titles() {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut buf);
        let o = zip::write::SimpleFileOptions::default();
        let mut add = |n: &str, b: &str| { w.start_file(n, o).unwrap(); w.write_all(b.as_bytes()).unwrap(); };
        add("META-INF/container.xml", r#"<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#);
        add("content.opf", r#"<package><manifest><item id="a" href="a.xhtml" media-type="application/xhtml+xml"/><item id="b" href="b.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="a"/><itemref idref="b"/></spine></package>"#);
        add("a.xhtml", "<html><body><h2>첫째 장</h2><p>안개가 내려앉았다. 등대 불빛이 깜빡였다.</p></body></html>");
        add("b.xhtml", "<html><body><h2>둘째 장</h2><p>그는 오래 기다렸다.</p></body></html>");
        w.finish().unwrap();
    }
    let p = std::env::temp_dir().join(format!("vf-epub-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    let r = init_from_epub(&p, &buf.into_inner(), MathVerbosity::Natural, None).await.unwrap();
    assert_eq!((r.chunks, r.dropped), (3, 0));
    let titles: Vec<String> = serde_json::from_str(&std::fs::read_to_string(p.join("chapters.json")).unwrap()).unwrap();
    assert_eq!(titles, ["첫째 장", "둘째 장"]);
    let db = DbHandle::open(&db_path(&p)).unwrap();
    let rows = db.list_chunks(vec![ChunkStatus::Pending]).await.unwrap();
    assert_eq!(rows.iter().map(|r| r.chapter_idx).collect::<Vec<_>>(), [0, 0, 1]);
}

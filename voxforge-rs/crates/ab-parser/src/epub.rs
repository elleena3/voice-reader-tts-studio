//! EPUB 수집: ZIP → `META-INF/container.xml` → OPF(manifest/spine) → 스파인 순서의 XHTML → 문단 목록.
//! 챕터 제목은 첫 `h1`~`h3`(없으면 `<title>`, 그것도 없으면 파일 순번). 이미지는 `alt`에 수식(LaTeX)이 있으면 `$…$`로 넣고,
//! 그 외 이미지는 자리표시자 문단으로 남기고(`IMG_MARK`), 호출자가 VLM 설명으로 치환하거나 제거한다(`skipped_images`는 자리표시자 수).

use anyhow::{anyhow, bail, Context, Result};
use quick_xml::events::Event;
use quick_xml::Reader;
use std::collections::HashMap;
use std::io::Read;

#[derive(Debug, Clone, PartialEq)]
pub struct EpubChapter {
    pub title: String,
    pub paragraphs: Vec<String>,
}

#[derive(Debug, Default)]
pub struct EpubBook {
    pub chapters: Vec<EpubChapter>,
    pub skipped_images: usize,
}

fn read_entry(z: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>, name: &str) -> Result<Vec<u8>> {
    let mut f = z.by_name(name).with_context(|| format!("EPUB 항목 없음: {name}"))?;
    let mut v = Vec::new();
    f.read_to_end(&mut v)?;
    Ok(v)
}

fn attr(e: &quick_xml::events::BytesStart, key: &str) -> Option<String> {
    e.attributes().flatten().find(|a| a.key.local_name().as_ref() == key.as_bytes()).and_then(|a| a.unescape_value().ok().map(|v| v.to_string()))
}

fn join_path(base_dir: &str, href: &str) -> String {
    let href = href.split('#').next().unwrap_or("");
    let mut parts: Vec<&str> = if base_dir.is_empty() { vec![] } else { base_dir.split('/').collect() };
    for seg in href.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// XHTML 한 장 → (제목, 문단들, 건너뛴 이미지 수)
/// 이미지 자리표시자(문단 하나). 형식: `\u{1}IMG:<EPUB 내부 경로>\u{1}`. 호출자가 VLM 설명으로 치환하거나 제거한다.
pub const IMG_MARK: char = '\u{1}';

pub fn image_placeholder_path(p: &str) -> Option<&str> {
    p.strip_prefix(IMG_MARK)?.strip_prefix("IMG:")?.strip_suffix(IMG_MARK)
}

/// `dir`: XHTML 파일이 있는 디렉터리(이미지 상대경로 해석용).
pub fn parse_xhtml(xhtml: &[u8], dir: &str) -> Result<(Option<String>, Vec<String>, usize)> {
    let mut r = Reader::from_reader(xhtml);
    r.config_mut().trim_text(false);
    r.config_mut().check_end_names = false;
    let (mut paras, mut cur) = (Vec::<String>::new(), String::new());
    let (mut heading, mut title_tag, mut heading_attr) = (None::<String>, None::<String>, None::<String>);
    let (mut skip_depth, mut in_head_title, mut in_heading) = (0usize, false, false);
    let mut heading_buf = String::new();
    let mut skipped = 0usize;
    let flush = |cur: &mut String, paras: &mut Vec<String>| {
        let t = cur.split_whitespace().collect::<Vec<_>>().join(" ");
        if !t.is_empty() {
            paras.push(t);
        }
        cur.clear();
    };
    let block = |n: &[u8]| matches!(n, b"p" | b"div" | b"li" | b"blockquote" | b"tr" | b"section" | b"article" | b"h1" | b"h2" | b"h3" | b"h4" | b"h5" | b"h6" | b"br" | b"hr" | b"pre");
    let mut buf = Vec::new();
    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let name = e.local_name().as_ref().to_vec();
                match name.as_slice() {
                    b"script" | b"style" | b"head" => skip_depth += 1,
                    _ => {}
                }
                if name == b"title" {
                    in_head_title = true;
                }
                if matches!(name.as_slice(), b"h1" | b"h2" | b"h3") && heading.is_none() {
                    in_heading = true;
                    heading_buf.clear();
                    // 일부 EPUB은 제목을 본문 없이 `title` 속성에만 둔다.
                    if let Some(t) = attr(&e, "title").map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
                        heading_attr = Some(t);
                    }
                }
                if name == b"img" {
                    let alt = attr(&e, "alt").unwrap_or_default();
                    let t = alt.trim();
                    if t.contains('\\') || t.contains('^') || t.contains('=') || t.contains('∑') {
                        cur.push_str(&format!(" ${t}$ "));
                    } else if let Some(src) = attr(&e, "src") {
                        skipped += 1;
                        flush(&mut cur, &mut paras);
                        paras.push(format!("{IMG_MARK}IMG:{}{IMG_MARK}", join_path(dir, &percent_decode(&src))));
                    }
                }
                if block(&name) {
                    flush(&mut cur, &mut paras);
                }
            }
            Ok(Event::End(e)) => {
                let name = e.local_name().as_ref().to_vec();
                if matches!(name.as_slice(), b"script" | b"style" | b"head") {
                    skip_depth = skip_depth.saturating_sub(1);
                }
                if name == b"title" {
                    in_head_title = false;
                }
                if in_heading && matches!(name.as_slice(), b"h1" | b"h2" | b"h3") {
                    in_heading = false;
                    let t = heading_buf.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !t.is_empty() {
                        heading = Some(t);
                    }
                }
                if block(&name) {
                    flush(&mut cur, &mut paras);
                }
            }
            Ok(Event::Text(t)) => {
                let s = t.unescape().map(|c| c.to_string()).unwrap_or_default();
                if in_head_title {
                    title_tag = Some(s.trim().to_string()).filter(|x| !x.is_empty());
                } else if skip_depth == 0 {
                    if in_heading {
                        heading_buf.push_str(&s);
                    }
                    cur.push_str(&s);
                }
            }
            Ok(Event::CData(c)) if skip_depth == 0 => cur.push_str(&String::from_utf8_lossy(&c)),
            Ok(Event::Eof) => break,
            Err(e) => return Err(anyhow!("XHTML 파싱 오류 @{}: {e}", r.buffer_position())),
            _ => {}
        }
        buf.clear();
    }
    flush(&mut cur, &mut paras);
    Ok((heading.or(heading_attr).or(title_tag), paras, skipped))
}

/// EPUB 내부 파일 바이트(이미지 추출용).
pub fn read_epub_file(bytes: &[u8], path: &str) -> Result<Vec<u8>> {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| anyhow!("EPUB(ZIP) 열기 실패: {e}"))?;
    read_entry(&mut z, path)
}

pub fn parse_epub(bytes: &[u8]) -> Result<EpubBook> {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| anyhow!("EPUB(ZIP) 열기 실패: {e}"))?;
    let container = read_entry(&mut z, "META-INF/container.xml")?;
    let mut opf_path = None;
    {
        let mut r = Reader::from_reader(container.as_slice());
        let mut b = Vec::new();
        loop {
            match r.read_event_into(&mut b) {
                Ok(Event::Start(e)) | Ok(Event::Empty(e)) if e.local_name().as_ref() == b"rootfile" => {
                    opf_path = attr(&e, "full-path");
                    break;
                }
                Ok(Event::Eof) => break,
                Err(e) => bail!("container.xml 오류: {e}"),
                _ => {}
            }
            b.clear();
        }
    }
    let opf_path = opf_path.ok_or_else(|| anyhow!("container.xml에 rootfile 없음"))?;
    let opf = read_entry(&mut z, &opf_path)?;
    let base = opf_path.rsplit_once('/').map(|x| x.0).unwrap_or("").to_string();

    let (mut manifest, mut spine): (HashMap<String, (String, String)>, Vec<String>) = (HashMap::new(), vec![]);
    let mut r = Reader::from_reader(opf.as_slice());
    let mut b = Vec::new();
    loop {
        match r.read_event_into(&mut b) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                b"item" => {
                    if let (Some(id), Some(href)) = (attr(&e, "id"), attr(&e, "href")) {
                        manifest.insert(id, (href, attr(&e, "media-type").unwrap_or_default()));
                    }
                }
                b"itemref" if attr(&e, "linear").as_deref() != Some("no") => {
                    if let Some(id) = attr(&e, "idref") {
                        spine.push(id);
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => bail!("OPF 오류: {e}"),
            _ => {}
        }
        b.clear();
    }
    if spine.is_empty() {
        bail!("OPF spine이 비어 있음");
    }
    // NCX 목차(있으면): 파일 경로 → 라벨. `<title>`이 책 제목으로 통일된 EPUB에서 챕터 제목의 최우선 출처.
    let mut toc: HashMap<String, String> = HashMap::new();
    if let Some((href, _)) = manifest.values().find(|(_, mt)| mt.contains("ncx")) {
        if let Ok(ncx) = read_entry(&mut z, &join_path(&base, &percent_decode(href))) {
            let mut r = Reader::from_reader(ncx.as_slice());
            let (mut b, mut label, mut in_text, mut in_label) = (Vec::new(), String::new(), false, false);
            loop {
                match r.read_event_into(&mut b) {
                    Ok(Event::Start(e)) => match e.local_name().as_ref() {
                        b"navLabel" => { in_label = true; label.clear(); }
                        b"text" if in_label => in_text = true,
                        _ => {}
                    },
                    Ok(Event::Empty(e)) if e.local_name().as_ref() == b"content" => {
                        if let Some(src) = attr(&e, "src") {
                            toc.entry(join_path(&base, &percent_decode(&src))).or_insert_with(|| label.trim().to_string());
                        }
                    }
                    Ok(Event::Text(t)) if in_text => label.push_str(&t.unescape().unwrap_or_default()),
                    Ok(Event::End(e)) => match e.local_name().as_ref() {
                        b"text" => in_text = false,
                        b"navLabel" => in_label = false,
                        _ => {}
                    },
                    Ok(Event::Eof) | Err(_) => break,
                    _ => {}
                }
                b.clear();
            }
        }
    }
    let mut book = EpubBook::default();
    for (n, idref) in spine.iter().enumerate() {
        let Some((href, mt)) = manifest.get(idref) else { continue };
        if !(mt.contains("html") || mt.contains("xml")) {
            continue;
        }
        let path = join_path(&base, &percent_decode(href));
        let data = read_entry(&mut z, &path)?;
        let dir = path.rsplit_once('/').map(|x| x.0).unwrap_or("");
        let (title, paras, skipped) = parse_xhtml(&data, dir)?;
        book.skipped_images += skipped;
        if paras.is_empty() {
            continue;
        }
        // 제목 문단이 본문 첫 줄과 같으면 중복 낭독을 피하려고 본문에서 뺀다
        let title = toc.get(&path).filter(|t| !t.is_empty()).cloned().or(title).unwrap_or_else(|| format!("{}", n + 1));
        let paras: Vec<String> = paras.into_iter().enumerate().filter(|(i, p)| !(*i == 0 && *p == title)).map(|(_, p)| p).collect();
        if !paras.is_empty() {
            book.chapters.push(EpubChapter { title, paragraphs: paras });
        }
    }
    if book.chapters.is_empty() {
        bail!("본문이 있는 챕터가 없음");
    }
    Ok(book)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_epub() -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let o = zip::write::SimpleFileOptions::default();
            let mut add = |name: &str, body: &str| {
                w.start_file(name, o).unwrap();
                w.write_all(body.as_bytes()).unwrap();
            };
            add("mimetype", "application/epub+zip");
            add("META-INF/container.xml", r#"<container><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#);
            add("OEBPS/content.opf", r#"<package><manifest><item id="c1" href="text/c%201.xhtml" media-type="application/xhtml+xml"/><item id="c2" href="text/c2.xhtml" media-type="application/xhtml+xml"/><item id="img" href="a.png" media-type="image/png"/></manifest><spine><itemref idref="c1"/><itemref idref="img"/><itemref idref="c2" linear="no"/><itemref idref="c2"/></spine></package>"#);
            add("OEBPS/text/c 1.xhtml", r#"<html><head><title>책</title><style>p{}</style></head><body><h1>제1장 안개</h1><p>그날 저녁, <i>짙은</i> 안개가 내려앉았다.</p><p>방정식 <img src="x.png" alt="x^2"/>은 양수이다.</p><img src="logo.png" alt="로고"/></body></html>"#);
            add("OEBPS/text/c2.xhtml", r#"<html><head><title>둘째</title></head><body><p>두 번째 장의 본문&amp;끝.</p></body></html>"#);
            w.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn parses_spine_titles_math_alt_and_percent_paths() {
        let b = parse_epub(&make_epub()).unwrap();
        assert_eq!(b.chapters.len(), 2, "linear=no 항목은 제외, c2는 한 번만(두 번째 itemref는 포함)");
        assert_eq!(b.chapters[0].title, "제1장 안개");
        assert_eq!(b.chapters[0].paragraphs[0], "그날 저녁, 짙은 안개가 내려앉았다.");
        assert!(b.chapters[0].paragraphs[1].contains("$x^2$"), "{:?}", b.chapters[0].paragraphs);
        assert_eq!(b.skipped_images, 1);
        assert!(b.chapters[0].paragraphs.iter().any(|p| image_placeholder_path(p) == Some("OEBPS/text/logo.png")), "{:?}", b.chapters[0].paragraphs);
        assert_eq!(b.chapters[1].title, "둘째");
        assert_eq!(b.chapters[1].paragraphs, vec!["두 번째 장의 본문&끝."]);
    }

    #[test]
    fn rejects_non_epub() {
        assert!(parse_epub(b"not a zip").is_err());
    }
}

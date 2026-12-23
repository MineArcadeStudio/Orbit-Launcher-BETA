//! Orbit Updates, as the web launcher loads them (src/js/news.js): the public GitHub releases of the
//! launcher and of Orbit Client (no token), news posts being releases tagged `news-...`. Bodies are
//! Markdown, split here into headings, text runs and code for the cards.

use orbit_launcher_lib::core::download::get_json;
use serde_json::Value;

pub const LAUNCHER_REPO: &str = "MineArcadeStudio/Orbit-Launcher";
pub const CLIENT_REPO: &str = "MineArcadeStudio/OrbitClient";
const FEEDS: [(&str, &str); 2] = [(LAUNCHER_REPO, "Launcher"), (CLIENT_REPO, "Orbit Client")];
const KINDS: [&str; 3] = ["News", "Launcher", "Orbit Client"];
/// Anything longer is cut; GitHub has the rest.
const BODY_LIMIT: usize = 40_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub title: String,
    /// RFC 3339.
    pub date: String,
    pub kind: String,
    pub url: String,
    pub body: String,
}

impl Entry {
    pub fn to_json(&self) -> Value {
        serde_json::json!({ "title": self.title, "date": self.date, "kind": self.kind, "url": self.url, "body": self.body })
    }

    pub fn from_json(v: &Value) -> Option<Entry> {
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from);
        Some(Entry { title: s("title")?, date: s("date")?, kind: s("kind")?, url: s("url")?, body: s("body").unwrap_or_default() })
    }

    pub fn time(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        chrono::DateTime::parse_from_rfc3339(&self.date).ok().map(|d| d.with_timezone(&chrono::Utc))
    }
}

fn trusted_article(url: &str) -> bool {
    FEEDS.iter().any(|(repo, _)| {
        url.to_ascii_lowercase().starts_with(&format!("https://github.com/{}/releases/tag/", repo.to_ascii_lowercase()))
    })
}

fn is_news_tag(tag: &str) -> bool {
    let t = tag.to_ascii_lowercase();
    t.starts_with("news-") || t.starts_with("news/")
}

/// Valid, de-duplicated, newest first, at most 40.
pub fn validate(entries: Vec<Entry>) -> Vec<Entry> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<Entry> = entries
        .into_iter()
        .filter(|e| trusted_article(&e.url) && !e.title.trim().is_empty() && e.time().is_some())
        .filter(|e| seen.insert(e.url.clone()))
        .map(|mut e| {
            e.title = e.title.trim().chars().take(180).collect();
            if !KINDS.contains(&e.kind.as_str()) {
                e.kind = "Launcher".into();
            }
            if e.body.len() > BODY_LIMIT {
                let mut cut = BODY_LIMIT;
                while !e.body.is_char_boundary(cut) {
                    cut -= 1;
                }
                e.body.truncate(cut);
            }
            e
        })
        .collect();
    out.sort_by(|a, b| b.time().cmp(&a.time()));
    out.truncate(40);
    out
}

/// One repo's releases as posts.
pub fn normalize(releases: &[Value], kind: &str) -> Vec<Entry> {
    releases
        .iter()
        .filter_map(|r| {
            let s = |k: &str| r.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
            let tag = s("tag_name");
            let draft = r.get("draft").and_then(|x| x.as_bool()).unwrap_or(false);
            let pre = r.get("prerelease").and_then(|x| x.as_bool()).unwrap_or(false);
            let date = s("published_at");
            if draft || date.is_empty() || (pre && !is_news_tag(&tag)) {
                return None;
            }
            let name = s("name");
            Some(Entry {
                title: if name.trim().is_empty() { tag.clone() } else { name },
                date,
                kind: if is_news_tag(&tag) { "News".into() } else { kind.into() },
                url: s("html_url"),
                body: s("body"),
            })
        })
        .collect()
}

/// Both feeds. Either one alone is worth showing; only both failing is an error.
pub async fn fetch(http: &reqwest::Client) -> Result<Vec<Entry>, String> {
    let mut all = Vec::new();
    let mut failures = 0;
    let mut last_error = String::new();
    for (repo, kind) in FEEDS {
        let url = format!("https://api.github.com/repos/{repo}/releases?per_page=20");
        let got = tokio::time::timeout(std::time::Duration::from_secs(10), get_json::<Vec<Value>>(http, &url)).await;
        match got {
            Ok(Ok(releases)) => all.extend(normalize(&releases, kind)),
            Ok(Err(e)) => {
                failures += 1;
                last_error = e.to_string();
            }
            Err(_) => {
                failures += 1;
                last_error = "GitHub took too long to answer.".into();
            }
        }
    }
    if failures == FEEDS.len() {
        log::warn!("news: both feeds failed: {last_error}");
        return Err(if last_error.contains("403") || last_error.contains("429") {
            "GitHub is busy right now. Try again in a few minutes.".into()
        } else {
            "Check your internet connection and try again.".into()
        });
    }
    Ok(validate(all))
}

// ---------- Markdown, split into blocks ----------

/// kind: "h" (a heading, plain), "text" (paragraphs and lists, as Markdown) or "code" (plain).
pub type Block = (&'static str, String);

const HTML_TAGS: [&str; 34] = [
    "a", "b", "i", "u", "s", "em", "strong", "br", "p", "div", "span", "img", "picture", "source", "video", "details", "summary",
    "sub", "sup", "kbd", "code", "pre", "hr", "center", "h1", "h2", "h3", "h4", "h5", "h6", "table", "tr", "td", "th",
];

/// Images, HTML tags and comments out; the rest stays Markdown.
fn clean_inline(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        // ![alt](url)
        if chars[i] == '!' && chars.get(i + 1) == Some(&'[') {
            if let Some(close) = (i + 2..chars.len()).find(|&j| chars[j] == ']') {
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(end) = (close + 2..chars.len()).find(|&j| chars[j] == ')') {
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        // HTML tags (<br>, <img ...>, </details>) go; anything else in angle brackets, like
        // `orbit-client-<version>.jar`, is text and stays (escaped for Markdown).
        if chars[i] == '<' {
            if let Some(end) = (i + 1..chars.len()).find(|&j| chars[j] == '>') {
                let inner: String = chars[i + 1..end].iter().collect();
                let name: String = inner.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
                if inner.starts_with('!') || HTML_TAGS.contains(&name.as_str()) {
                    i = end + 1;
                    continue;
                }
            }
            out.push_str("\\<");
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.trim().to_string()
}

/// Markdown marks off, for headings and the plain-text fallback.
pub fn plain(text: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // [label](url) -> label
        if c == '[' {
            if let Some(close) = (i + 1..chars.len()).find(|&j| chars[j] == ']') {
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(end) = (close + 2..chars.len()).find(|&j| chars[j] == ')') {
                        out.extend(&chars[i + 1..close]);
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        if !matches!(c, '*' | '`' | '~') && !(c == '_' && (i == 0 || i + 1 == chars.len() || !chars[i - 1].is_alphanumeric() || !chars[i + 1].is_alphanumeric())) {
            out.push(c);
        }
        i += 1;
    }
    out.replace("\\<", "<").trim().to_string()
}

fn heading(line: &str) -> Option<&str> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
        Some(line[hashes..].trim().trim_end_matches('#').trim())
    } else {
        None
    }
}

/// "- x", "* x", "+ x" -> ("- ", "x"); "3. x" / "3) x" -> ("3. ", "x").
fn list_item(line: &str) -> Option<(String, &str)> {
    for m in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(m) {
            return Some(("- ".into(), rest));
        }
    }
    let digits = line.chars().take_while(|c| c.is_ascii_digit()).count();
    if (1..=3).contains(&digits) {
        let rest = &line[digits..];
        if let Some(rest) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some((format!("{}. ", &line[..digits]), rest));
        }
    }
    None
}

fn strip_comments(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start..].find("-->") {
            Some(end) => rest = &rest[start + end + 3..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

pub fn blocks(body: &str) -> Vec<Block> {
    #[derive(PartialEq)]
    enum Run {
        None,
        Para,
        List,
    }
    let body = strip_comments(&body.replace("\r\n", "\n"));
    let mut out: Vec<Block> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut run = Run::None;
    let mut code: Option<String> = None;

    fn flush(out: &mut Vec<Block>, lines: &mut Vec<String>, run: &mut Run) {
        if !lines.is_empty() {
            out.push(("text", lines.join("\n")));
            lines.clear();
        }
        *run = Run::None;
    }

    for raw in body.lines() {
        let trimmed = raw.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            match code.take() {
                Some(c) => out.push(("code", c.trim_end().to_string())),
                None => {
                    flush(&mut out, &mut lines, &mut run);
                    code = Some(String::new());
                }
            }
            continue;
        }
        if let Some(c) = code.as_mut() {
            c.push_str(raw.trim_end());
            c.push('\n');
            continue;
        }
        let indented = raw.starts_with("  ") || raw.starts_with('\t');
        let mut t = trimmed;
        while let Some(rest) = t.strip_prefix('>') {
            t = rest.trim_start();
        }
        let t = clean_inline(t);
        if t.is_empty() {
            if run == Run::Para {
                flush(&mut out, &mut lines, &mut run);
            }
            continue;
        }
        if let Some(h) = heading(&t) {
            flush(&mut out, &mut lines, &mut run);
            let h = plain(h);
            if !h.is_empty() {
                out.push(("h", h));
            }
            continue;
        }
        if t.chars().all(|c| matches!(c, '-' | '*' | '_' | ' ')) && t.len() >= 3 {
            flush(&mut out, &mut lines, &mut run);
            continue;
        }
        if let Some((marker, rest)) = list_item(&t) {
            if run != Run::List {
                flush(&mut out, &mut lines, &mut run);
                run = Run::List;
            }
            lines.push(format!("{marker}{}", rest.trim()));
            continue;
        }
        match run {
            // A wrapped line of a list item, or of a paragraph: one line again.
            Run::List if indented => {
                if let Some(last) = lines.last_mut() {
                    last.push(' ');
                    last.push_str(&t);
                }
            }
            Run::Para => {
                if let Some(last) = lines.last_mut() {
                    last.push(' ');
                    last.push_str(&t);
                }
            }
            _ => {
                flush(&mut out, &mut lines, &mut run);
                run = Run::Para;
                lines.push(t);
            }
        }
    }
    if let Some(c) = code {
        out.push(("code", c.trim_end().to_string()));
    }
    flush(&mut out, &mut lines, &mut run);
    out
}

/// How many blocks a closed card shows: about a short paragraph's worth, at least one.
pub fn preview_len(blocks: &[Block]) -> usize {
    let mut chars = 0;
    for (i, (_, text)) in blocks.iter().enumerate() {
        if i > 0 && chars + text.len() > 420 {
            return i;
        }
        chars += text.len();
        if chars > 420 {
            return i + 1;
        }
    }
    blocks.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_markdown() {
        let b = blocks("**Big news.**\n\nSome text that\nwraps.\n\n## What's new\n- **One.** First\n  continues\n- Two\n\n<!-- hidden -->\n![img](https://x)\n```\ncode\n```\n1. a\n2) b");
        assert_eq!(b[0], ("text", "**Big news.**".to_string()));
        assert_eq!(b[1], ("text", "Some text that wraps.".to_string()));
        assert_eq!(b[2], ("h", "What's new".to_string()));
        assert_eq!(b[3], ("text", "- **One.** First continues\n- Two".to_string()));
        assert_eq!(b[4], ("code", "code".to_string()));
        assert_eq!(b[5], ("text", "1. a\n2. b".to_string()));
        assert_eq!(b.len(), 6);
    }

    #[test]
    fn keeps_angle_text() {
        assert_eq!(blocks("Get <b>orbit-client-<version>.jar</b><br>"), vec![("text", "Get orbit-client-\\<version>.jar".to_string())]);
        assert_eq!(plain("a \\<v> b"), "a <v> b");
    }

    #[test]
    fn plain_text() {
        assert_eq!(plain("**Bold** and [a link](https://x) `code` snake_case"), "Bold and a link code snake_case");
    }

    #[test]
    fn normalizes_releases() {
        let r: Vec<Value> = serde_json::from_str(r#"[
            {"tag_name":"v1","name":"One","published_at":"2026-12-01T00:00:00Z","html_url":"https://github.com/MineArcadeStudio/Orbit-Launcher/releases/tag/v1","body":"x"},
            {"tag_name":"v2-beta","prerelease":true,"published_at":"2026-12-02T00:00:00Z","html_url":"https://github.com/MineArcadeStudio/Orbit-Launcher/releases/tag/v2-beta"},
            {"tag_name":"news-1","prerelease":true,"name":"Hello","published_at":"2026-12-03T00:00:00Z","html_url":"https://github.com/MineArcadeStudio/Orbit-Launcher/releases/tag/news-1"},
            {"tag_name":"v3","published_at":"2026-12-04T00:00:00Z","html_url":"https://evil.example/releases/tag/v3"}
        ]"#).unwrap();
        let e = validate(normalize(&r, "Launcher"));
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].title, "Hello");
        assert_eq!(e[0].kind, "News");
        assert_eq!(e[1].kind, "Launcher");
    }
}

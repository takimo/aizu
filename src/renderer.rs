use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

pub fn render_with_line_numbers(markdown: &str) -> String {
    let options = Options::all();
    let events: Vec<(Event, std::ops::Range<usize>)> = Parser::new_ext(markdown, options)
        .into_offset_iter()
        .collect();

    let mut html = String::new();
    let mut in_mermaid = false;
    // 問いは右の回答欄に出すので、本文には位置の目印だけを残す
    let mut in_question = false;

    for (event, range) in &events {
        let line = line_number_at(markdown, range.start);

        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    let t = heading_tag(*level);
                    html.push_str(&format!(r#"<{t} data-line="{line}">"#));
                }
                Tag::Paragraph => {
                    html.push_str(&format!(r#"<p data-line="{line}">"#));
                }
                Tag::BlockQuote(_) => {
                    html.push_str(&format!(r#"<blockquote data-line="{line}">"#));
                }
                Tag::CodeBlock(kind) => {
                    let lang = code_block_lang(kind);
                    if lang == crate::question::LANG {
                        in_question = true;
                        let id = match kind {
                            CodeBlockKind::Fenced(info) => info.split_whitespace().nth(1),
                            CodeBlockKind::Indented => None,
                        };
                        html.push_str(&format!(
                            r#"<div class="question-anchor" data-question="{}" data-line="{line}"></div>"#,
                            escape_html(id.unwrap_or(""))
                        ));
                    } else if lang == "mermaid" {
                        in_mermaid = true;
                        html.push_str(&format!(r#"<pre class="mermaid" data-line="{line}">"#));
                    } else if lang.is_empty() {
                        html.push_str(&format!(r#"<pre data-line="{line}"><code>"#));
                    } else {
                        html.push_str(&format!(
                            r#"<pre data-line="{line}"><code class="language-{}">"#,
                            escape_html(lang)
                        ));
                    }
                }
                Tag::List(Some(start)) => {
                    html.push_str(&format!(r#"<ol start="{start}" data-line="{line}">"#));
                }
                Tag::List(None) => {
                    html.push_str(&format!(r#"<ul data-line="{line}">"#));
                }
                Tag::Item => {
                    html.push_str(&format!(r#"<li data-line="{line}">"#));
                }
                Tag::Table(_) => {
                    html.push_str(&format!(r#"<table data-line="{line}">"#));
                }
                Tag::TableHead => html.push_str("<thead><tr>"),
                Tag::TableRow => html.push_str("<tr>"),
                Tag::TableCell => html.push_str("<td>"),
                Tag::Emphasis => html.push_str("<em>"),
                Tag::Strong => html.push_str("<strong>"),
                Tag::Strikethrough => html.push_str("<del>"),
                Tag::Link {
                    dest_url, title, ..
                } => {
                    let is_external =
                        dest_url.starts_with("http://") || dest_url.starts_with("https://");
                    if is_external {
                        html.push_str(&format!(
                            r#"<a href="{}" title="{}" target="_blank" rel="noopener noreferrer">"#,
                            escape_html(dest_url),
                            escape_html(title)
                        ));
                    } else if !is_safe_link(dest_url) {
                        // 閉じタグと対応させるため a 要素は残し、href だけ出さない
                        html.push_str(&format!(r#"<a title="{}">"#, escape_html(title)));
                    } else {
                        html.push_str(&format!(
                            r#"<a href="{}" title="{}">"#,
                            escape_html(dest_url),
                            escape_html(title)
                        ));
                    }
                }
                Tag::Image {
                    dest_url, title, ..
                } => {
                    html.push_str(&format!(
                        r#"<img src="{}" alt="{}">"#,
                        escape_html(dest_url),
                        escape_html(title)
                    ));
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(level) => {
                    html.push_str(&format!("</{}>", heading_tag(*level)));
                }
                TagEnd::Paragraph => html.push_str("</p>"),
                TagEnd::BlockQuote(_) => html.push_str("</blockquote>"),
                TagEnd::CodeBlock => {
                    if in_question {
                        in_question = false;
                    } else if in_mermaid {
                        html.push_str("</pre>");
                        in_mermaid = false;
                    } else {
                        html.push_str("</code></pre>");
                    }
                }
                TagEnd::List(true) => html.push_str("</ol>"),
                TagEnd::List(false) => html.push_str("</ul>"),
                TagEnd::Item => html.push_str("</li>"),
                TagEnd::Table => html.push_str("</tbody></table>"),
                TagEnd::TableHead => html.push_str("</tr></thead><tbody>"),
                TagEnd::TableRow => html.push_str("</tr>"),
                TagEnd::TableCell => html.push_str("</td>"),
                TagEnd::Emphasis => html.push_str("</em>"),
                TagEnd::Strong => html.push_str("</strong>"),
                TagEnd::Strikethrough => html.push_str("</del>"),
                TagEnd::Link => html.push_str("</a>"),
                TagEnd::Image => {}
                _ => {}
            },
            Event::Text(_) if in_question => {}
            Event::Text(text) => {
                html.push_str(&escape_html(text));
            }
            Event::TaskListMarker(checked) => {
                if *checked {
                    html.push_str(r#"<input type="checkbox" disabled checked> "#);
                } else {
                    html.push_str(r#"<input type="checkbox" disabled> "#);
                }
            }
            Event::Code(text) => {
                html.push_str(&format!("<code>{}</code>", escape_html(text)));
            }
            Event::SoftBreak => html.push('\n'),
            Event::HardBreak => html.push_str("<br>"),
            Event::Rule => {
                html.push_str(&format!(r#"<hr data-line="{line}">"#));
            }
            _ => {}
        }
    }

    html
}

/// マークダウンソース中のバイトオフセットから1始まりの行番号を返す
pub(crate) fn line_number_at(source: &str, offset: usize) -> u32 {
    source[..offset].chars().filter(|&c| c == '\n').count() as u32 + 1
}

/// コードブロックの言語識別子を返す（Mermaidや言語ハイライト用）
pub(crate) fn code_block_lang<'a>(kind: &'a CodeBlockKind) -> &'a str {
    match kind {
        CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or(""),
        CodeBlockKind::Indented => "",
    }
}

pub(crate) fn heading_tag(level: HeadingLevel) -> &'static str {
    match level {
        HeadingLevel::H1 => "h1",
        HeadingLevel::H2 => "h2",
        HeadingLevel::H3 => "h3",
        HeadingLevel::H4 => "h4",
        HeadingLevel::H5 => "h5",
        HeadingLevel::H6 => "h6",
    }
}

/// リンク先として出力してよいURLかを返す（javascript: などを文書に書かせない）
pub(crate) fn is_safe_link(url: &str) -> bool {
    // ブラウザはURL中の制御文字や前後の空白を無視するので、取り除いてから判定する
    let url: String = url
        .chars()
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .collect();
    match url.find([':', '/', '?', '#']) {
        Some(i) if url[i..].starts_with(':') => matches!(
            url[..i].to_ascii_lowercase().as_str(),
            "http" | "https" | "mailto"
        ),
        // スキームのない相対パスやページ内リンク
        _ => true,
    }
}

pub(crate) fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulldown_cmark::CowStr;

    // --- escape_html ---

    #[test]
    fn escape_html_ampersand() {
        assert_eq!(escape_html("a & b"), "a &amp; b");
    }

    #[test]
    fn escape_html_angle_brackets() {
        assert_eq!(escape_html("<div>"), "&lt;div&gt;");
    }

    #[test]
    fn escape_html_quote() {
        assert_eq!(escape_html(r#"say "hi""#), "say &quot;hi&quot;");
    }

    #[test]
    fn escape_html_no_special_chars() {
        assert_eq!(escape_html("hello world"), "hello world");
    }

    // --- line_number_at ---

    #[test]
    fn line_number_at_first_line() {
        let src = "hello\nworld";
        assert_eq!(line_number_at(src, 0), 1);
    }

    #[test]
    fn line_number_at_second_line() {
        let src = "hello\nworld";
        assert_eq!(line_number_at(src, 6), 2);
    }

    #[test]
    fn line_number_at_empty_source() {
        assert_eq!(line_number_at("", 0), 1);
    }

    // --- code_block_lang ---

    #[test]
    fn code_block_lang_fenced_rust() {
        let kind = CodeBlockKind::Fenced(CowStr::from("rust"));
        assert_eq!(code_block_lang(&kind), "rust");
    }

    #[test]
    fn code_block_lang_fenced_mermaid() {
        let kind = CodeBlockKind::Fenced(CowStr::from("mermaid"));
        assert_eq!(code_block_lang(&kind), "mermaid");
    }

    #[test]
    fn code_block_lang_fenced_with_options() {
        // ```rust linenums="1" のような付加情報は無視して言語名だけ返す
        let kind = CodeBlockKind::Fenced(CowStr::from("rust linenums=\"1\""));
        assert_eq!(code_block_lang(&kind), "rust");
    }

    #[test]
    fn code_block_lang_fenced_empty() {
        let kind = CodeBlockKind::Fenced(CowStr::from(""));
        assert_eq!(code_block_lang(&kind), "");
    }

    #[test]
    fn code_block_lang_indented() {
        let kind = CodeBlockKind::Indented;
        assert_eq!(code_block_lang(&kind), "");
    }

    // --- heading_tag ---

    #[test]
    fn heading_tag_all_levels() {
        assert_eq!(heading_tag(HeadingLevel::H1), "h1");
        assert_eq!(heading_tag(HeadingLevel::H2), "h2");
        assert_eq!(heading_tag(HeadingLevel::H3), "h3");
        assert_eq!(heading_tag(HeadingLevel::H4), "h4");
        assert_eq!(heading_tag(HeadingLevel::H5), "h5");
        assert_eq!(heading_tag(HeadingLevel::H6), "h6");
    }

    // --- render_with_line_numbers（統合） ---

    #[test]
    fn render_heading_has_data_line() {
        let html = render_with_line_numbers("# Title");
        assert!(html.contains(r#"data-line="1""#));
        assert!(html.contains("<h1"));
    }

    #[test]
    fn render_paragraph_line_number() {
        let html = render_with_line_numbers("first\n\nsecond");
        assert!(html.contains(r#"<p data-line="1""#));
        assert!(html.contains(r#"<p data-line="3""#));
    }

    #[test]
    fn render_codeblock_language_class() {
        let html = render_with_line_numbers("```rust\nfn main() {}\n```");
        assert!(html.contains(r#"class="language-rust""#));
    }

    #[test]
    fn render_mermaid_block() {
        let html = render_with_line_numbers("```mermaid\ngraph TD\n```");
        assert!(html.contains(r#"class="mermaid""#));
        assert!(html.contains("graph TD"));
    }

    #[test]
    fn render_mermaid_escapes_html() {
        let html = render_with_line_numbers("```mermaid\n</pre><script>x()</script>\n```");
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
    }

    #[test]
    fn render_codeblock_language_is_escaped() {
        let html = render_with_line_numbers("```a\"><script>x()</script>\ncode\n```");
        assert!(!html.contains("<script>"));
    }

    #[test]
    fn render_unsafe_link_has_no_href() {
        let html = render_with_line_numbers("[x](javascript:alert)");
        assert_eq!(html, r#"<p data-line="1"><a title="">x</a></p>"#);
    }

    #[test]
    fn render_question_leaves_only_an_anchor() {
        let html = render_with_line_numbers("```question go\n- yes: <b>はい</b>\n```");
        assert_eq!(
            html,
            r#"<div class="question-anchor" data-question="go" data-line="1"></div>"#
        );
    }

    #[test]
    fn is_safe_link_by_scheme() {
        for url in [
            "https://example.com",
            "HTTP://example.com",
            "mailto:a@example.com",
            "./other.md",
            "dir/a:b.md",
            "#見出し",
            "?q=a:b",
            "",
        ] {
            assert!(is_safe_link(url), "{url}");
        }
        for url in [
            "javascript:x()",
            "JavaScript:x()",
            " javascript:x()",
            "java\nscript:x()",
            "\u{1}javascript:x()",
            "data:text/html,x",
            "vbscript:x",
        ] {
            assert!(!is_safe_link(url), "{url:?}");
        }
    }

    #[test]
    fn render_task_list_checked() {
        let html = render_with_line_numbers("- [x] done");
        assert!(html.contains(r#"type="checkbox" disabled checked"#));
    }

    #[test]
    fn render_task_list_unchecked() {
        let html = render_with_line_numbers("- [ ] todo");
        assert!(html.contains(r#"type="checkbox" disabled"#));
        assert!(!html.contains("checked>"));
    }

    #[test]
    fn render_html_escaping_in_paragraph() {
        let html = render_with_line_numbers("a < b & c > d");
        assert!(html.contains("&lt;"));
        assert!(html.contains("&amp;"));
        assert!(html.contains("&gt;"));
    }
}

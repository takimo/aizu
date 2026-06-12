use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

pub fn render_with_line_numbers(markdown: &str) -> String {
    let options = Options::all();
    let events: Vec<(Event, std::ops::Range<usize>)> =
        Parser::new_ext(markdown, options).into_offset_iter().collect();

    let mut html = String::new();
    let mut in_mermaid = false;

    for (event, range) in &events {
        let line = markdown[..range.start]
            .chars()
            .filter(|&c| c == '\n')
            .count() as u32
            + 1;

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
                    let lang = match kind {
                        CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or(""),
                        CodeBlockKind::Indented => "",
                    };
                    if lang == "mermaid" {
                        in_mermaid = true;
                        html.push_str(&format!(r#"<pre class="mermaid" data-line="{line}">"#));
                    } else if lang.is_empty() {
                        html.push_str(&format!(r#"<pre data-line="{line}"><code>"#));
                    } else {
                        html.push_str(&format!(
                            r#"<pre data-line="{line}"><code class="language-{lang}">"#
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
                Tag::Link { dest_url, title, .. } => {
                    html.push_str(&format!(
                        r#"<a href="{}" title="{}">"#,
                        escape_html(dest_url),
                        escape_html(title)
                    ));
                }
                Tag::Image { dest_url, title, .. } => {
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
                    if in_mermaid {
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
            Event::Text(text) => {
                if in_mermaid {
                    html.push_str(text);
                } else {
                    html.push_str(&escape_html(text));
                }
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

fn heading_tag(level: HeadingLevel) -> &'static str {
    match level {
        HeadingLevel::H1 => "h1",
        HeadingLevel::H2 => "h2",
        HeadingLevel::H3 => "h3",
        HeadingLevel::H4 => "h4",
        HeadingLevel::H5 => "h5",
        HeadingLevel::H6 => "h6",
    }
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

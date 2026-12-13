use std::path::Path;

use anyhow::Result;
use minijinja::{Environment, context};
use serde::Serialize;

use crate::renderer;

/// 人に示す選択肢。id は機械向け、label は表示用
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Choice {
    pub id: String,
    pub label: String,
}

/// 回答を待つページにだけ必要な情報
#[derive(Serialize)]
pub struct WaitPage<'a> {
    pub choices: &'a [Choice],
    /// CSP で許可する script の目印
    pub nonce: &'a str,
}

/// Markdown からページ全体の HTML を作る
pub fn build_html(file_path: &Path, markdown: &str, wait: Option<&WaitPage>) -> Result<String> {
    let mut env = Environment::new();
    env.add_template("aizu", include_str!("../templates/aizu.html"))?;
    let html = env.get_template("aizu")?.render(context! {
        file_name => file_name(file_path),
        file_path => file_path.to_string_lossy(),
        rendered_html => renderer::render_with_line_numbers(markdown),
        hljs_js => include_str!("../vendor/highlight.min.js"),
        hljs_css => include_str!("../vendor/highlight-github.min.css"),
        mermaid_js => include_str!("../vendor/mermaid.min.js"),
        wait => wait,
    })?;
    Ok(html)
}

pub fn file_name(file_path: &Path) -> &str {
    file_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("document.md")
}

mod renderer;

use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result};
use clap::Parser;
use minijinja::{Environment, context};

#[derive(Parser)]
#[command(
    name = "kouetsu",
    about = "マークダウンをHTMLで表示してコメントを付けるツール"
)]
struct Cli {
    /// 対象のマークダウンファイル
    file: PathBuf,

    /// 出力先（省略時は /tmp に出力）
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// ブラウザを自動で開かない
    #[arg(long)]
    no_open: bool,
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    let file_path = cli
        .file
        .canonicalize()
        .with_context(|| format!("ファイルが見つかりません: {}", cli.file.display()))?;

    let markdown = std::fs::read_to_string(&file_path)
        .with_context(|| format!("ファイルの読み込みに失敗しました: {}", file_path.display()))?;

    let rendered_html = renderer::render_with_line_numbers(&markdown);

    let file_name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("document.md");

    let file_path_str = file_path.to_string_lossy();

    let template_src = include_str!("../templates/kouetsu.html");
    let hljs_js = include_str!("../vendor/highlight.min.js");
    let hljs_css = include_str!("../vendor/highlight-github.min.css");
    let mermaid_js = include_str!("../vendor/mermaid.min.js");

    let mut env = Environment::new();
    env.add_template("kouetsu", template_src)?;
    let tmpl = env.get_template("kouetsu")?;
    let html = tmpl.render(context! {
        file_name => file_name,
        file_path => file_path_str,
        rendered_html => rendered_html,
        hljs_js => hljs_js,
        hljs_css => hljs_css,
        mermaid_js => mermaid_js,
    })?;

    let output_path = resolve_output_path(&cli.output, file_name)?;
    std::fs::write(&output_path, &html)
        .with_context(|| format!("HTMLの書き込みに失敗しました: {}", output_path.display()))?;

    eprintln!("生成しました: {}", output_path.display());

    if !cli.no_open {
        open_in_browser(&output_path)?;
    }

    Ok(())
}

fn resolve_output_path(output: &Option<PathBuf>, file_name: &str) -> Result<PathBuf> {
    match output {
        Some(path) => {
            if path.is_dir() || path.to_string_lossy().ends_with('/') {
                Ok(path.join(html_name(file_name)))
            } else {
                Ok(path.clone())
            }
        }
        None => {
            let tmp = std::env::temp_dir();
            Ok(tmp.join(html_name(file_name)))
        }
    }
}

fn html_name(file_name: &str) -> String {
    let stem = file_name.trim_end_matches(".md");
    format!("kouetsu_{stem}.html")
}

fn open_in_browser(path: &PathBuf) -> Result<()> {
    #[cfg(target_os = "macos")]
    Command::new("open")
        .arg(path)
        .spawn()
        .context("ブラウザを開けませんでした")?;

    #[cfg(target_os = "linux")]
    Command::new("xdg-open")
        .arg(path)
        .spawn()
        .context("ブラウザを開けませんでした")?;

    #[cfg(target_os = "windows")]
    Command::new("cmd")
        .args(["/C", "start", &path.to_string_lossy()])
        .spawn()
        .context("ブラウザを開けませんでした")?;

    Ok(())
}

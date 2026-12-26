use std::path::Path;

use anyhow::Result;
use minijinja::{Environment, context};
use serde::{Deserialize, Serialize};

use crate::lang::{self, Lang};
use crate::question::Question;
use crate::renderer;

/// 人に示す選択肢。id は機械向け、label は表示用
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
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
    /// LAN から開いた画面にも一覧を出すか
    pub list_on_lan: bool,
}

/// 回答ページの文言
fn text(lang: Lang) -> Result<serde_json::Value> {
    Ok(serde_json::from_str(match lang {
        Lang::En => include_str!("../templates/text.en.json"),
        Lang::Ja => include_str!("../templates/text.ja.json"),
    })?)
}

/// 一覧ページの文言
fn board_text(lang: Lang) -> Result<serde_json::Value> {
    Ok(serde_json::from_str(match lang {
        Lang::En => include_str!("../templates/board.en.json"),
        Lang::Ja => include_str!("../templates/board.ja.json"),
    })?)
}

fn environment() -> Result<Environment<'static>> {
    let mut env = Environment::new();
    env.add_template("mark.html", include_str!("../templates/mark.html"))?;
    env.add_template("aizu", include_str!("../templates/aizu.html"))?;
    env.add_template("board", include_str!("../templates/board.html"))?;
    Ok(env)
}

fn language_code(lang: Lang) -> &'static str {
    match lang {
        Lang::En => "en",
        Lang::Ja => "ja",
    }
}

/// 一覧ページの HTML を作る。中身はブラウザが取りに来る
pub fn build_board(nonce: &str) -> Result<String> {
    let lang = lang::current();
    Ok(environment()?.get_template("board")?.render(context! {
        lang => language_code(lang),
        t => board_text(lang)?,
        nonce => nonce,
    })?)
}

/// Markdown からページ全体の HTML を作る
pub fn build_html(
    file_path: &Path,
    markdown: &str,
    questions: &[Question],
    wait: Option<&WaitPage>,
) -> Result<String> {
    let lang = lang::current();
    let html = environment()?.get_template("aizu")?.render(context! {
        lang => language_code(lang),
        t => text(lang)?,
        file_name => file_name(file_path),
        file_path => file_path.to_string_lossy(),
        rendered_html => renderer::render_with_line_numbers(markdown),
        hljs_js => include_str!("../vendor/highlight.min.js"),
        hljs_css => include_str!("../vendor/highlight-github.min.css"),
        mermaid_js => include_str!("../vendor/mermaid.min.js"),
        questions => questions,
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn page_shows_the_list_over_the_lan_only_when_told() {
        let page = |list_on_lan| {
            let wait = WaitPage {
                choices: &[],
                nonce: "n",
                list_on_lan,
            };
            build_html(Path::new("a.md"), "# a", &[], Some(&wait)).unwrap()
        };
        let rule = "location.hostname !== '127.0.0.1' && !";
        assert!(page(true).contains(&format!("{rule}true;")));
        assert!(page(false).contains(&format!("{rule}false;")));
    }

    #[test]
    fn every_text_used_in_the_page_exists_in_both_languages() {
        check(include_str!("../templates/aizu.html"), text);
        check(include_str!("../templates/board.html"), board_text);
    }

    fn check(template: &str, text: fn(Lang) -> Result<serde_json::Value>) {
        let keys = |lang| -> BTreeSet<String> {
            let text = text(lang).unwrap();
            text.as_object().unwrap().keys().cloned().collect()
        };
        let used: BTreeSet<String> = ["{{ t.", "T."]
            .iter()
            .flat_map(|prefix| template.split(prefix).skip(1))
            .map(|rest| {
                rest.chars()
                    .take_while(|c| c.is_ascii_lowercase() || *c == '_')
                    .collect()
            })
            .collect();
        assert_eq!(keys(Lang::Ja), used);
        assert_eq!(keys(Lang::En), used);
    }
}

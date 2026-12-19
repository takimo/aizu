//! 文書に書かれた問い（論点）を読む
//!
//! 問いは、言語名を `question` にしたコードブロックで書く。題は直前の見出しを使う。
//!
//! ````markdown
//! ### 論点A: どこに保存するか
//!
//! 読み込みの速さを取るなら Redis、運用の手間を減らすなら Postgres です。
//!
//! ```question storage
//! - redis: Redis に移す (recommended)
//! - postgres: Postgres に索引を足す
//! ```
//! ````

use std::collections::HashSet;

use anyhow::{Result, bail};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use serde::Serialize;

use crate::renderer::line_number_at;
use crate::t;

/// コードブロックの言語名
pub const LANG: &str = "question";
const RECOMMENDED: &str = "(recommended)";

/// 人に答えてもらう問い。選択肢がなければ、言葉だけで答える
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Question {
    pub id: String,
    pub title: String,
    pub options: Vec<QuestionOption>,
    /// 文書の中での位置。本文の該当箇所を示すのに使う
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct QuestionOption {
    pub id: String,
    pub label: String,
    pub recommended: bool,
}

/// ID は `--choice` と同じ規則にする。エージェントが分岐に使うので、表示の文言とは分ける
pub fn is_valid_id(id: &str) -> bool {
    id.starts_with(|c: char| c.is_ascii_lowercase())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// 文書の問いを順に返す。書き方の誤りは、行番号を付けてエラーにする
pub fn parse(markdown: &str) -> Result<Vec<Question>> {
    let mut questions = Vec::new();
    let mut heading: Option<String> = None;
    let mut in_heading = false;
    let mut block: Option<(String, u32, String)> = None;

    for (event, range) in Parser::new_ext(markdown, Options::all()).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                in_heading = true;
                heading = Some(String::new());
            }
            Event::End(TagEnd::Heading(_)) => in_heading = false,
            Event::Text(text) | Event::Code(text) if in_heading => {
                if let Some(h) = heading.as_mut() {
                    h.push_str(&text);
                }
            }
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                let mut words = info.split_whitespace();
                if words.next() == Some(LANG) {
                    let line = line_number_at(markdown, range.start);
                    let id = words.next().unwrap_or("").to_string();
                    block = Some((id, line, String::new()));
                }
            }
            Event::Text(text) => {
                if let Some((_, _, body)) = block.as_mut() {
                    body.push_str(&text);
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((id, line, body)) = block.take() {
                    let title = heading.clone().filter(|h| !h.trim().is_empty());
                    questions.push(read_block(id, line, &body, title)?);
                }
            }
            _ => {}
        }
    }

    let mut seen = HashSet::new();
    for Question { id, line, .. } in &questions {
        if !seen.insert(id.as_str()) {
            bail!(t!(
                "{line} 行目: 問いの ID が重複しています: {id}",
                "Line {line}: the same question ID is used twice: {id}"
            ));
        }
    }
    Ok(questions)
}

fn read_block(id: String, line: u32, body: &str, title: Option<String>) -> Result<Question> {
    let example = "```question storage";
    if !is_valid_id(&id) {
        bail!(t!(
            "{line} 行目: 問いには、英小文字で始まる ID を付けてください（例: {example}）",
            "Line {line}: give the question an ID that starts with a lowercase letter (example: {example})"
        ));
    }
    let mut options: Vec<QuestionOption> = Vec::new();
    for (i, text) in body.lines().enumerate() {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let at = line + 1 + i as u32;
        let option = read_option(text).ok_or_else(|| {
            anyhow::anyhow!(t!(
                "{at} 行目: 選択肢は「- ID: ラベル」の形で書いてください（例: - redis: Redis に移す）",
                "Line {at}: write each option as \"- ID: label\" (example: - redis: Move to Redis)"
            ))
        })?;
        if options.iter().any(|o| o.id == option.id) {
            let id = &option.id;
            bail!(t!(
                "{at} 行目: 選択肢の ID が重複しています: {id}",
                "Line {at}: the same option ID is used twice: {id}"
            ));
        }
        options.push(option);
    }
    if options.iter().filter(|o| o.recommended).count() > 1 {
        bail!(t!(
            "{line} 行目: {RECOMMENDED} を付けられる選択肢は1つだけです",
            "Line {line}: only one option can be marked {RECOMMENDED}"
        ));
    }
    Ok(Question {
        title: title.unwrap_or_else(|| id.clone()),
        id,
        options,
        line,
    })
}

fn read_option(text: &str) -> Option<QuestionOption> {
    let (id, label) = text.strip_prefix("- ")?.split_once(':')?;
    let id = id.trim();
    let mut label = label.trim();
    let recommended = label.ends_with(RECOMMENDED);
    if recommended {
        label = label[..label.len() - RECOMMENDED.len()].trim_end();
    }
    (is_valid_id(id) && !label.is_empty()).then(|| QuestionOption {
        id: id.to_string(),
        label: label.to_string(),
        recommended,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(id: &str, label: &str, recommended: bool) -> QuestionOption {
        QuestionOption {
            id: id.into(),
            label: label.into(),
            recommended,
        }
    }

    #[test]
    fn reads_questions_with_the_preceding_heading_as_title() {
        let md = "# 計画\n\n### 論点A: `保存先`\n\n説明\n\n```question storage\n- redis: Redis に移す (recommended)\n\n- postgres: Postgres に索引を足す\n```\n\n```question note\n```\n";
        assert_eq!(
            parse(md).unwrap(),
            vec![
                Question {
                    id: "storage".into(),
                    title: "論点A: 保存先".into(),
                    options: vec![
                        option("redis", "Redis に移す", true),
                        option("postgres", "Postgres に索引を足す", false),
                    ],
                    line: 7,
                },
                Question {
                    id: "note".into(),
                    title: "論点A: 保存先".into(),
                    options: vec![],
                    line: 13,
                },
            ]
        );
    }

    #[test]
    fn title_falls_back_to_the_id() {
        let questions = parse("```question go\n- yes: はい\n```").unwrap();
        assert_eq!(questions[0].title, "go");
    }

    #[test]
    fn other_code_blocks_are_not_questions() {
        assert!(
            parse("```rust\n- a: b\n```\n\n    question x\n")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn mistakes_are_reported_with_the_line() {
        for (md, line) in [
            ("```question\n- a: b\n```", "1"),
            ("```question Go\n```", "1"),
            ("\n```question go\n- yes\n```", "3"),
            ("```question go\n- Yes: はい\n```", "2"),
            ("```question go\n- yes: \n```", "2"),
            ("```question go\n- yes: a\n- yes: b\n```", "3"),
            (
                "```question go\n- a: a (recommended)\n- b: b (recommended)\n```",
                "1",
            ),
            ("```question go\n```\n\n```question go\n```", "4"),
        ] {
            let error = parse(md).unwrap_err().to_string();
            assert!(
                error.starts_with(&format!("Line {line}:")),
                "{md:?}: {error}"
            );
        }
    }
}

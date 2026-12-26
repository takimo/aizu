//! 人の回答を1件だけ受け取る

use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::board;
use crate::ledger;
use crate::network;
use crate::page::Choice;
use crate::question::Question;
use crate::server::{self, Request, Response, Server, Site};
use crate::t;

/// `--lan` で `--timeout` を省略したときの上限
pub const LAN_DEFAULT_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// 選択したテキストへのコメント
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Annotation {
    pub line_start: u32,
    pub line_end: Option<u32>,
    pub quote: String,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Answered,
    Dismissed,
    Timeout,
}

/// 問いへの答え。選ばずに言葉だけで返すこともある
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub id: String,
    pub choice: Option<String>,
    #[serde(default)]
    pub text: String,
}

/// エージェントに返す結果。`--json` ではこのまま1行で出力する
#[derive(Debug, Serialize)]
pub struct Outcome {
    pub version: u32,
    pub status: Status,
    /// 問いのある文書では選択肢を出さないので、常に null
    pub action: Option<String>,
    pub comment: String,
    pub annotations: Vec<Annotation>,
    /// 問いのある文書でだけ出す。問いの順に並ぶ
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<Answer>,
}

impl Outcome {
    fn without_answer(status: Status) -> Self {
        Self {
            version: 1,
            status,
            action: None,
            comment: String::new(),
            annotations: Vec::new(),
            answers: Vec::new(),
        }
    }
}

/// ブラウザから届く本文
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum Submission {
    Answer {
        #[serde(default)]
        action: Option<String>,
        #[serde(default)]
        comment: String,
        #[serde(default)]
        annotations: Vec<Annotation>,
        #[serde(default)]
        answers: Vec<Answer>,
    },
    Dismiss,
}

/// 回答の途中でブラウザから届く知らせ。選んだ内容は送らせない
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    answered: Vec<String>,
}

/// 待っている間に起きたこと
pub enum Event {
    /// 人が画面を開いているか、問いに答えを入れた。答えを入れた問いの ID を持つ
    Progress { answered: Vec<String> },
    /// LAN からは開けなくなった
    LanClosed,
}

/// 受け付けた回答と、それを書き出せたかを返す経路
struct Accepted {
    outcome: Outcome,
    delivered: mpsc::Sender<bool>,
    responded: mpsc::Receiver<()>,
}

/// 1件の回答を待つページ
struct WaitSite {
    html: String,
    choices: Vec<Choice>,
    questions: Vec<Question>,
    answered: Mutex<bool>,
    accepted: mpsc::Sender<Accepted>,
    on_event: Box<dyn Fn(Event) + Send + Sync>,
}

impl Site for WaitSite {
    fn respond(&self, request: Request) -> std::result::Result<Response, Response> {
        match request.target() {
            ("GET", None) => Ok(Response::html(self.html.clone())),
            ("POST", Some("answer")) => {
                let body = request.read_json()?;
                let outcome = parse_submission(&body, &self.choices, &self.questions)
                    .map_err(|e| Response::text("400 Bad Request", &e.to_string()))?;
                accept(self, outcome)
            }
            // サイドパネルの一覧。LAN には、登録したネットワークだから公開したときだけ返す。
            // 人がその場で `--lan` で開いた場所では、1件の URL からほかの問いに届かないようにする
            ("GET", Some("items")) if !request.from_lan || request.from_registered_lan => {
                let ledger = ledger::directory()
                    .map_err(|e| Response::text("500 Internal Server Error", &format!("{e:#}")))?;
                board::items(&ledger, request.from_lan)
            }
            ("POST", Some("progress")) => record_progress(self, &request.read_json()?),
            _ => Err(server::not_found()),
        }
    }

    fn lan_closed(&self, reason: &str) {
        {
            let answered = self.answered.lock().unwrap_or_else(|e| e.into_inner());
            // 回答後に書くと、結果が最後の行でなくなる
            if !*answered {
                eprintln!(
                    "{}",
                    t!(
                        "{reason}ため、LAN からの受け付けを終了しました。この PC からは引き続き回答できます",
                        "Stopped accepting answers over the LAN, because {reason}. You can still answer from this computer"
                    )
                );
            }
        }
        (self.on_event)(Event::LanClosed);
    }
}

/// 最初の有効な回答か時間切れまで待つ。
/// `deliver` で結果を書き出せてから、ブラウザに成功を返す
pub fn wait(
    server: Server,
    html: String,
    choices: Vec<Choice>,
    questions: Vec<Question>,
    timeout: Option<Duration>,
    on_event: impl Fn(Event) + Send + Sync + 'static,
    deliver: impl FnOnce(&Outcome) -> Result<()>,
) -> Result<Status> {
    let (tx, rx) = mpsc::channel();
    let site = Arc::new(WaitSite {
        html,
        choices,
        questions,
        answered: Mutex::new(false),
        accepted: tx,
        on_event: Box::new(on_event),
    });
    server.start(Arc::clone(&site) as Arc<dyn Site>);

    let received =
        match timeout {
            None => Some(rx.recv().with_context(|| {
                t!("ローカルサーバーが停止しました", "The local server stopped")
            })?),
            Some(timeout) => match rx.recv_timeout(timeout) {
                Ok(accepted) => Some(accepted),
                Err(_) => {
                    let mut answered = site.answered.lock().unwrap_or_else(|e| e.into_inner());
                    // 締め切りと同時に届いた回答は捨てない
                    let last = rx.try_recv().ok();
                    *answered = true;
                    last
                }
            },
        };

    let Some(accepted) = received else {
        let outcome = Outcome::without_answer(Status::Timeout);
        deliver(&outcome)?;
        return Ok(outcome.status);
    };

    let result = deliver(&accepted.outcome);
    let _ = accepted.delivered.send(result.is_ok());
    // 応答を送り終える前にプロセスが終わらないようにする
    let _ = accepted.responded.recv_timeout(server::IO_TIMEOUT);
    result.map(|()| accepted.outcome.status)
}

fn record_progress(site: &WaitSite, body: &[u8]) -> std::result::Result<Response, Response> {
    let known = |id: &String| site.questions.iter().any(|question| &question.id == id);
    let progress = serde_json::from_slice::<Progress>(body)
        .ok()
        .filter(|progress| progress.answered.iter().all(known))
        .ok_or_else(|| {
            Response::text(
                "400 Bad Request",
                &t!(
                    "知らせの形式が正しくありません",
                    "The progress is not in the expected format"
                ),
            )
        })?;
    (site.on_event)(Event::Progress {
        answered: progress.answered,
    });
    Ok(Response::text("200 OK", &t!("受け取りました", "Received")))
}

fn accept(site: &WaitSite, outcome: Outcome) -> std::result::Result<Response, Response> {
    let (delivered_tx, delivered_rx) = mpsc::channel();
    let (responded_tx, responded_rx) = mpsc::channel();
    {
        let mut answered = site.answered.lock().unwrap_or_else(|e| e.into_inner());
        if *answered {
            return Err(Response::text(
                "409 Conflict",
                &t!("すでに回答済みです", "Already answered"),
            ));
        }
        *answered = true;
        let _ = site.accepted.send(Accepted {
            outcome,
            delivered: delivered_tx,
            responded: responded_rx,
        });
    }

    let mut response = if delivered_rx.recv().unwrap_or(false) {
        Response::text("200 OK", &t!("受け取りました", "Received"))
    } else {
        Response::text(
            "500 Internal Server Error",
            &t!("回答を出力できませんでした", "Could not output the answer"),
        )
    };
    response.written = Some(responded_tx);
    Ok(response)
}

fn parse_submission(body: &[u8], choices: &[Choice], questions: &[Question]) -> Result<Outcome> {
    let submission = serde_json::from_slice(body).map_err(|_| {
        anyhow!(t!(
            "回答の形式が正しくありません",
            "The answer is not in the expected format"
        ))
    })?;
    match submission {
        Submission::Dismiss => Ok(Outcome::without_answer(Status::Dismissed)),
        Submission::Answer {
            action,
            comment,
            annotations,
            answers,
        } => {
            let valid = if questions.is_empty() {
                answers.is_empty()
                    && action
                        .as_ref()
                        .is_some_and(|action| choices.iter().any(|c| &c.id == action))
            } else {
                action.is_none() && answers_match(&answers, questions)
            };
            if !valid {
                return Err(anyhow!(t!(
                    "選択肢にない回答か、答えていない問いがあります",
                    "The answer is not one of the choices, or a question is unanswered"
                )));
            }
            Ok(Outcome {
                version: 1,
                status: Status::Answered,
                action,
                comment,
                annotations,
                answers,
            })
        }
    }
}

/// すべての問いに、文書の順で1つずつ答えているか。選ぶか言葉で返すかのどちらかは要る
fn answers_match(answers: &[Answer], questions: &[Question]) -> bool {
    answers.len() == questions.len()
        && answers.iter().zip(questions).all(|(answer, question)| {
            let choice_ok = match &answer.choice {
                Some(choice) => question.options.iter().any(|o| &o.id == choice),
                None => !answer.text.trim().is_empty(),
            };
            answer.id == question.id && choice_ok
        })
}

/// LAN で待ち受けてよいアドレスか。インターネットに直接出るアドレスは使わせない
fn is_lan_ip(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    // 100.64.0.0/10 は Tailscale などの VPN が使う
    ip.is_private() || (a == 100 && (64..128).contains(&b))
}

/// `--lan` の値を読む。空なら自動で選ぶ
pub fn parse_lan(arg: &str) -> std::result::Result<Ipv4Addr, String> {
    let ip = if arg.is_empty() {
        network::default_route_ip().ok_or_else(|| {
            t!(
                "LAN の IP アドレスが見つかりません。--lan=192.168.0.10 のように指定してください",
                "No LAN IP address found. Specify one, such as --lan=192.168.0.10"
            )
        })?
    } else {
        arg.parse().map_err(|_| {
            t!(
                "IPv4 アドレスで指定してください（例: --lan=192.168.0.10）",
                "Specify an IPv4 address, such as --lan=192.168.0.10"
            )
        })?
    };
    if is_lan_ip(ip) {
        Ok(ip)
    } else {
        Err(t!(
            "{ip} はプライベートアドレスではないため使えません",
            "{ip} cannot be used because it is not a private address"
        ))
    }
}

/// `ID=ラベル` を選択肢として読む
pub fn parse_choice(arg: &str) -> std::result::Result<Choice, String> {
    let example = t!(
        "例: --choice revise=\"方針を再検討する\"",
        "example: --choice revise=\"Rethink the approach\""
    );
    let (id, label) = arg.split_once('=').ok_or_else(|| {
        t!(
            "ID=ラベル の形で指定してください（{example}）",
            "Use the form ID=LABEL ({example})"
        )
    })?;
    let valid_id = id.starts_with(|c: char| c.is_ascii_lowercase())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !valid_id {
        return Err(t!(
            "ID は英小文字で始め、英小文字・数字・_・- だけを使ってください（{example}）",
            "The ID must start with a lowercase letter and use only lowercase letters, digits, _ and - ({example})"
        ));
    }
    let label = label.trim();
    if label.is_empty() {
        return Err(t!(
            "ラベルが空です（{example}）",
            "The label is empty ({example})"
        ));
    }
    Ok(Choice {
        id: id.to_string(),
        label: label.to_string(),
    })
}

/// 重複している選択肢の ID を返す
pub fn duplicate_id(choices: &[Choice]) -> Option<&str> {
    let mut seen = HashSet::new();
    choices
        .iter()
        .map(|c| c.id.as_str())
        .find(|id| !seen.insert(*id))
}

pub fn default_choices() -> Vec<Choice> {
    [
        ("approve", t!("承認する", "Approve")),
        ("revise", t!("修正を依頼する", "Request changes")),
    ]
    .map(|(id, label)| Choice {
        id: id.to_string(),
        label,
    })
    .to_vec()
}

/// `90s` `30m` `2h` を読む
pub fn parse_timeout(arg: &str) -> std::result::Result<Duration, String> {
    let error = || {
        t!(
            "90s、30m、2h のように、1以上の数と単位（s / m / h）で指定してください",
            "Use a number of at least 1 and a unit (s, m or h), such as 90s, 30m or 2h"
        )
    };
    let unit = match arg.chars().last() {
        Some('s') => 1,
        Some('m') => 60,
        Some('h') => 3600,
        _ => return Err(error()),
    };
    arg[..arg.len() - 1]
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(unit))
        .filter(|secs| *secs > 0)
        .map(Duration::from_secs)
        .ok_or_else(error)
}

/// 人が読むための結果。回答がないときは None
pub fn format_text(
    outcome: &Outcome,
    choices: &[Choice],
    questions: &[Question],
) -> Option<String> {
    if outcome.status != Status::Answered {
        return None;
    }
    let mut text = String::new();
    if let Some(action) = outcome.action.as_deref() {
        let label = choices
            .iter()
            .find(|c| c.id == action)
            .map_or("", |c| c.label.as_str());
        text.push_str(&t!(
            "回答: {label} ({action})\n",
            "Answer: {label} ({action})\n"
        ));
    }
    for (i, answer) in outcome.answers.iter().enumerate() {
        let question = questions.iter().find(|q| q.id == answer.id);
        let title = question.map_or(answer.id.as_str(), |q| q.title.as_str());
        let id = &answer.id;
        if i > 0 {
            text.push('\n');
        }
        text.push_str(&format!("[{title}] ({id})\n"));
        match &answer.choice {
            Some(choice) => {
                let label = question
                    .and_then(|q| q.options.iter().find(|o| &o.id == choice))
                    .map_or("", |o| o.label.as_str());
                text.push_str(&format!("→ {label} ({choice})\n"));
            }
            None => text.push_str(&t!("→ 未決定\n", "→ Undecided\n")),
        }
        for line in answer.text.trim().lines() {
            text.push_str(&format!("  {line}\n"));
        }
    }
    if !outcome.comment.trim().is_empty() {
        text.push_str(&format!(
            "\n{}:\n{}\n",
            t!("コメント", "Comment"),
            outcome.comment.trim()
        ));
    }
    if !outcome.annotations.is_empty() {
        text.push_str(&t!("\n指摘:\n", "\nAnnotations:\n"));
    }
    for a in &outcome.annotations {
        let line = match a.line_end {
            Some(end) => format!("{}–{end}", a.line_start),
            None => a.line_start.to_string(),
        };
        text.push_str(&format!("\n[Line {line}] \"{}\"\n→ {}\n", a.quote, a.text));
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    use super::*;

    /// (状態コード, 本文)
    fn get(url: &str, route: &str) -> (u16, String) {
        let (host, token) = url
            .strip_prefix("http://")
            .unwrap()
            .split_once('/')
            .unwrap();
        let mut stream = TcpStream::connect(host).unwrap();
        write!(
            stream,
            "GET /{token}/{route} HTTP/1.1\r\nHost: {host}\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let status = response.split(' ').nth(1).unwrap().parse().unwrap();
        let body = response
            .split("\r\n\r\n")
            .nth(1)
            .unwrap_or_default()
            .to_string();
        (status, body)
    }

    fn start_site(server: Server) {
        let (tx, _rx) = mpsc::channel();
        server.start(Arc::new(WaitSite {
            html: String::new(),
            choices: Vec::new(),
            questions: Vec::new(),
            answered: Mutex::new(false),
            accepted: tx,
            on_event: Box::new(|_| {}),
        }));
    }

    #[test]
    fn list_goes_to_the_lan_only_when_opened_for_a_registered_network() {
        for registered in [true, false] {
            let server = Server::bind_with_local_lan(registered).unwrap();
            let (local, lan) = (server.url(), server.lan_url().unwrap());
            start_site(server);
            assert_eq!(get(&local, "items").0, 200);
            let (status, body) = get(&lan, "items");
            if registered {
                assert_eq!(status, 200);
                // LAN から開ける URL だけを渡す。手元用の URL は含めない
                assert!(!body.contains("127.0.0.1"), "{body}");
            } else {
                // `--lan` でその場で開いた LAN からは、ほかの問いに届かない
                assert_eq!(status, 404);
            }
        }
    }

    #[test]
    fn choice_splits_id_and_label() {
        let choice = parse_choice("go=A=B を進める").unwrap();
        assert_eq!(
            (choice.id.as_str(), choice.label.as_str()),
            ("go", "A=B を進める")
        );
    }

    #[test]
    fn choice_rejects_missing_or_invalid_id() {
        for arg in [
            "実装を進める",
            "進める=a",
            "Go=a",
            "1a=a",
            "=a",
            "go=",
            "go= ",
        ] {
            assert!(parse_choice(arg).is_err(), "{arg}");
        }
    }

    #[test]
    fn timeout_units() {
        assert_eq!(parse_timeout("90s"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_timeout("30m"), Ok(Duration::from_secs(1800)));
        assert_eq!(parse_timeout("2h"), Ok(Duration::from_secs(7200)));
        for arg in ["", "30", "0s", "-1s", "m", "1分", "99999999999999999999h"] {
            assert!(parse_timeout(arg).is_err(), "{arg}");
        }
    }

    #[test]
    fn lan_accepts_only_private_addresses() {
        for ip in ["192.168.0.80", "10.0.0.1", "172.16.0.1", "100.100.1.2"] {
            assert!(parse_lan(ip).is_ok(), "{ip}");
        }
        for ip in [
            "0.0.0.0",
            "127.0.0.1",
            "8.8.8.8",
            "100.63.0.1",
            "100.128.0.1",
            "172.32.0.1",
            "::1",
            "x",
        ] {
            assert!(parse_lan(ip).is_err(), "{ip}");
        }
    }

    #[test]
    fn duplicate_ids_are_found() {
        let mut choices = default_choices();
        assert_eq!(duplicate_id(&choices), None);
        choices.push(choices[0].clone());
        assert_eq!(duplicate_id(&choices), Some("approve"));
    }
}

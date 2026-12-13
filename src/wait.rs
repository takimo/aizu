//! 人の回答を1件だけ受け取る、ローカル専用の HTTP サーバー

use std::collections::HashSet;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::page::Choice;

const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 1024 * 1024;
/// 1リクエストの読み取りと、応答の書き込みにかけてよい時間
const IO_TIMEOUT: Duration = Duration::from_secs(10);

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

/// エージェントに返す結果。`--json` ではこのまま1行で出力する
#[derive(Debug, Serialize)]
pub struct Outcome {
    pub version: u32,
    pub status: Status,
    pub action: Option<String>,
    pub comment: String,
    pub annotations: Vec<Annotation>,
}

impl Outcome {
    fn without_answer(status: Status) -> Self {
        Self {
            version: 1,
            status,
            action: None,
            comment: String::new(),
            annotations: Vec::new(),
        }
    }
}

/// ブラウザから届く本文
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum Submission {
    Answer {
        action: String,
        #[serde(default)]
        comment: String,
        #[serde(default)]
        annotations: Vec<Annotation>,
    },
    Dismiss,
}

/// 受け付けた回答と、それを書き出せたかを返す経路
struct Accepted {
    outcome: Outcome,
    delivered: mpsc::Sender<bool>,
    responded: mpsc::Receiver<()>,
}

struct Shared {
    host: String,
    token: String,
    html: String,
    csp: String,
    choices: Vec<Choice>,
    answered: Mutex<bool>,
    accepted: mpsc::Sender<Accepted>,
}

pub struct Server {
    listener: TcpListener,
    port: u16,
    token: String,
    nonce: String,
}

impl Server {
    /// 空きポートで待ち受ける。外部の端末からは接続できない
    pub fn bind() -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .context("ローカルサーバーを起動できませんでした")?;
        let port = listener.local_addr()?.port();
        Ok(Self {
            listener,
            port,
            token: random_hex()?,
            nonce: random_hex()?,
        })
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/{}", self.port, self.token)
    }

    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    /// 最初の有効な回答か時間切れまで待つ。
    /// `deliver` で結果を書き出せてから、ブラウザに成功を返す
    pub fn wait(
        self,
        html: String,
        choices: Vec<Choice>,
        timeout: Option<Duration>,
        deliver: impl FnOnce(&Outcome) -> Result<()>,
    ) -> Result<Status> {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            host: format!("127.0.0.1:{}", self.port),
            csp: content_security_policy(&self.nonce),
            token: self.token,
            html,
            choices,
            answered: Mutex::new(false),
            accepted: tx,
        });

        let acceptor = Arc::clone(&shared);
        let listener = self.listener;
        thread::spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    // ブラウザは使わない接続も先に張るので、接続ごとに分けて処理する
                    Ok(stream) => {
                        let shared = Arc::clone(&acceptor);
                        thread::spawn(move || handle(stream, &shared));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(50)),
                }
            }
        });

        let received = match timeout {
            None => Some(rx.recv().context("ローカルサーバーが停止しました")?),
            Some(timeout) => match rx.recv_timeout(timeout) {
                Ok(accepted) => Some(accepted),
                Err(_) => {
                    let mut answered = shared.answered.lock().unwrap_or_else(|e| e.into_inner());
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
        let _ = accepted.responded.recv_timeout(IO_TIMEOUT);
        result.map(|()| accepted.outcome.status)
    }
}

struct Response {
    status: &'static str,
    content_type: &'static str,
    body: String,
}

impl Response {
    fn text(status: &'static str, body: &str) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8",
            body: body.to_string(),
        }
    }
}

struct Head {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
}

impl Head {
    /// 同じ名前のヘッダーが複数あるリクエストは、解釈が割れるので値なしとして扱う
    fn header(&self, name: &str) -> Option<&str> {
        let mut found = self
            .headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case(name));
        match (found.next(), found.next()) {
            (Some((_, value)), None) => Some(value),
            _ => None,
        }
    }
}

fn handle(mut stream: TcpStream, shared: &Shared) {
    let deadline = Instant::now() + IO_TIMEOUT;
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let Ok((head, rest)) = read_head(&mut stream, deadline) else {
        return;
    };

    let mut responded = None;
    let response = respond(&mut stream, shared, &head, rest, deadline, &mut responded)
        .unwrap_or_else(|rejection| rejection);
    let _ = write_response(&mut stream, shared, &response);
    if let Some(responded) = responded {
        let _ = responded.send(());
    }

    // 読み残しがあるまま閉じると、ブラウザに応答が届かないことがある
    let mut buf = [0; 4096];
    let mut left = MAX_BODY;
    while left > 0 {
        match read_until(&mut stream, &mut buf, deadline) {
            Ok(n) if n > 0 => left = left.saturating_sub(n),
            _ => break,
        }
    }
}

fn respond(
    stream: &mut TcpStream,
    shared: &Shared,
    head: &Head,
    body_start: Vec<u8>,
    deadline: Instant,
    responded: &mut Option<mpsc::Sender<()>>,
) -> std::result::Result<Response, Response> {
    let not_found = || Response::text("404 Not Found", "見つかりません");
    let forbidden = || Response::text("403 Forbidden", "許可されていないリクエストです");

    // DNS リバインディング対策
    if head.header("host") != Some(shared.host.as_str()) {
        return Err(forbidden());
    }
    let mut segments = head.path.trim_start_matches('/').splitn(2, '/');
    if !constant_time_eq(segments.next().unwrap_or(""), &shared.token) {
        return Err(not_found());
    }

    match (head.method.as_str(), segments.next()) {
        ("GET", None) => Ok(Response {
            status: "200 OK",
            content_type: "text/html; charset=utf-8",
            body: shared.html.clone(),
        }),
        ("POST", Some("answer")) => {
            // 他サイトからの送信対策
            if head.header("origin") != Some(format!("http://{}", shared.host).as_str()) {
                return Err(forbidden());
            }
            let media_type = head.header("content-type").unwrap_or("");
            let media_type = media_type.split(';').next().unwrap_or("").trim();
            if !media_type.eq_ignore_ascii_case("application/json") {
                return Err(Response::text(
                    "415 Unsupported Media Type",
                    "application/json で送ってください",
                ));
            }
            let length: usize = head
                .header("content-length")
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| Response::text("411 Length Required", "長さが必要です"))?;
            if length > MAX_BODY {
                return Err(Response::text("413 Content Too Large", "回答が長すぎます"));
            }
            let body = read_body(stream, body_start, length, deadline)
                .map_err(|_| Response::text("408 Request Timeout", "読み取れませんでした"))?;
            let outcome = parse_submission(&body, &shared.choices)
                .map_err(|e| Response::text("400 Bad Request", &e.to_string()))?;
            accept(shared, outcome, responded)
        }
        _ => Err(not_found()),
    }
}

fn accept(
    shared: &Shared,
    outcome: Outcome,
    responded: &mut Option<mpsc::Sender<()>>,
) -> std::result::Result<Response, Response> {
    let (delivered_tx, delivered_rx) = mpsc::channel();
    let (responded_tx, responded_rx) = mpsc::channel();
    {
        let mut answered = shared.answered.lock().unwrap_or_else(|e| e.into_inner());
        if *answered {
            return Err(Response::text("409 Conflict", "すでに回答済みです"));
        }
        *answered = true;
        let _ = shared.accepted.send(Accepted {
            outcome,
            delivered: delivered_tx,
            responded: responded_rx,
        });
    }
    *responded = Some(responded_tx);

    if delivered_rx.recv().unwrap_or(false) {
        Ok(Response::text("200 OK", "受け取りました"))
    } else {
        Err(Response::text(
            "500 Internal Server Error",
            "回答を出力できませんでした",
        ))
    }
}

fn parse_submission(body: &[u8], choices: &[Choice]) -> Result<Outcome> {
    let submission =
        serde_json::from_slice(body).map_err(|_| anyhow!("回答の形式が正しくありません"))?;
    match submission {
        Submission::Dismiss => Ok(Outcome::without_answer(Status::Dismissed)),
        Submission::Answer {
            action,
            comment,
            annotations,
        } => {
            if !choices.iter().any(|c| c.id == action) {
                return Err(anyhow!("選択肢にない回答です"));
            }
            Ok(Outcome {
                version: 1,
                status: Status::Answered,
                action: Some(action),
                comment,
                annotations,
            })
        }
    }
}

fn read_until(stream: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> std::io::Result<usize> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(ErrorKind::TimedOut.into());
    }
    stream.set_read_timeout(Some(left))?;
    stream.read(buf)
}

/// ヘッダーを読み、続けて届いていた本文の先頭と一緒に返す
fn read_head(stream: &mut TcpStream, deadline: Instant) -> Result<(Head, Vec<u8>)> {
    let mut data = Vec::new();
    let mut buf = [0; 4096];
    loop {
        let n = read_until(stream, &mut buf, deadline)?;
        if n == 0 {
            return Err(anyhow!("接続が閉じられました"));
        }
        data.extend_from_slice(&buf[..n]);

        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut request = httparse::Request::new(&mut headers);
        if let httparse::Status::Complete(end) = request.parse(&data)? {
            let head = Head {
                method: request.method.unwrap_or("").to_string(),
                path: request.path.unwrap_or("").to_string(),
                headers: request
                    .headers
                    .iter()
                    .map(|h| {
                        let value = String::from_utf8_lossy(h.value).into_owned();
                        (h.name.to_string(), value)
                    })
                    .collect(),
            };
            return Ok((head, data[end..].to_vec()));
        }
        if data.len() > MAX_HEAD {
            return Err(anyhow!("ヘッダーが長すぎます"));
        }
    }
}

fn read_body(
    stream: &mut TcpStream,
    mut body: Vec<u8>,
    length: usize,
    deadline: Instant,
) -> Result<Vec<u8>> {
    let mut buf = [0; 8192];
    while body.len() < length {
        let n = read_until(stream, &mut buf, deadline)?;
        if n == 0 {
            return Err(anyhow!("本文が途中で終わりました"));
        }
        body.extend_from_slice(&buf[..n]);
    }
    body.truncate(length);
    Ok(body)
}

fn write_response(
    stream: &mut TcpStream,
    shared: &Shared,
    response: &Response,
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {}\r\n\
         Content-Type: {}\r\n\
         Content-Length: {}\r\n\
         Content-Security-Policy: {}\r\n\
         Referrer-Policy: no-referrer\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n",
        response.status,
        response.content_type,
        response.body.len(),
        shared.csp,
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(response.body.as_bytes())?;
    stream.flush()?;
    stream.shutdown(Shutdown::Write)
}

fn content_security_policy(nonce: &str) -> String {
    // Mermaid が図に style を埋め込むため、style だけは inline を許可する
    format!(
        "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; \
         img-src https: http: data:; connect-src 'self'; base-uri 'none'; \
         form-action 'none'; frame-ancestors 'none'"
    )
}

fn random_hex() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("乱数を取得できませんでした: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// `ID=ラベル` を選択肢として読む
pub fn parse_choice(arg: &str) -> std::result::Result<Choice, String> {
    let example = "例: --choice revise=\"方針を再検討する\"";
    let (id, label) = arg
        .split_once('=')
        .ok_or_else(|| format!("ID=ラベル の形で指定してください（{example}）"))?;
    let valid_id = id.starts_with(|c: char| c.is_ascii_lowercase())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !valid_id {
        return Err(format!(
            "ID は英小文字で始め、英小文字・数字・_・- だけを使ってください（{example}）"
        ));
    }
    let label = label.trim();
    if label.is_empty() {
        return Err(format!("ラベルが空です（{example}）"));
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
    [("approve", "承認する"), ("revise", "修正を依頼する")]
        .map(|(id, label)| Choice {
            id: id.to_string(),
            label: label.to_string(),
        })
        .to_vec()
}

/// `90s` `30m` `2h` を読む
pub fn parse_timeout(arg: &str) -> std::result::Result<Duration, String> {
    let error =
        || "90s、30m、2h のように、1以上の数と単位（s / m / h）で指定してください".to_string();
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
pub fn format_text(outcome: &Outcome, choices: &[Choice]) -> Option<String> {
    let action = outcome.action.as_deref()?;
    let label = choices
        .iter()
        .find(|c| c.id == action)
        .map_or("", |c| c.label.as_str());
    let mut text = format!("回答: {label} ({action})\n");
    if !outcome.comment.trim().is_empty() {
        text.push_str(&format!("\nコメント:\n{}\n", outcome.comment.trim()));
    }
    if !outcome.annotations.is_empty() {
        text.push_str("\n指摘:\n");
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
    use super::*;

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
    fn duplicate_ids_are_found() {
        let mut choices = default_choices();
        assert_eq!(duplicate_id(&choices), None);
        choices.push(choices[0].clone());
        assert_eq!(duplicate_id(&choices), Some("approve"));
    }
}

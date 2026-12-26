//! `aizu --wait` を実際のプロセスとして起動し、HTTP で回答する

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, ChildStderr, Command, Output, Stdio};

use serde_json::{Value, json};

struct Session {
    child: Child,
    stderr: BufReader<ChildStderr>,
    host: String,
    path: String,
}

fn read_url(stderr: &mut impl BufRead) -> (String, String) {
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    let (_, url) = line.trim().split_once("http://").expect(&line);
    let (host, path) = url.split_once('/').unwrap();
    (host.to_string(), format!("/{path}"))
}

fn aizu(args: &[&str]) -> Command {
    aizu_on("tests/fixtures/basic.md", args)
}

fn aizu_on(file: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_aizu"));
    command.arg(file).args(args);
    isolate(&mut command);
    command
}

/// 開発者が登録したネットワークや言語の設定に、テストの結果が左右されないようにする
fn isolate(command: &mut Command) {
    let config = concat!(env!("CARGO_TARGET_TMPDIR"), "/no-config");
    command.env("XDG_CONFIG_HOME", config);
    command.env(
        "XDG_STATE_HOME",
        concat!(env!("CARGO_TARGET_TMPDIR"), "/state"),
    );
    command.env("AIZU_LANG", "ja");
}

impl Session {
    fn start(args: &[&str]) -> Self {
        Self::start_on("tests/fixtures/basic.md", args)
    }

    fn start_on(file: &str, args: &[&str]) -> Self {
        let mut child = aizu_on(file, &["--wait", "--no-open"])
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let (host, path) = read_url(&mut stderr);
        Self {
            host,
            path,
            child,
            stderr,
        }
    }

    /// 続けて表示される LAN 用の URL に切り替え、元の (host, path) を返す
    fn switch_to_lan(&mut self) -> (String, String) {
        let (host, path) = read_url(&mut self.stderr);
        (
            std::mem::replace(&mut self.host, host),
            std::mem::replace(&mut self.path, path),
        )
    }

    fn raw(&self, request: &str) -> String {
        let mut stream = TcpStream::connect(&self.host).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    fn get(&self, host: &str, path: &str) -> String {
        self.raw(&format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n"))
    }

    fn post(&self, path: &str, origin: &str, content_type: &str, body: &str) -> String {
        self.raw(&format!(
            "POST {path} HTTP/1.1\r\nHost: {}\r\nOrigin: {origin}\r\n\
             Content-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{body}",
            self.host,
            body.len()
        ))
    }

    fn answer(&self, body: &Value) -> String {
        self.post(
            &format!("{}/answer", self.path),
            &format!("http://{}", self.host),
            "application/json",
            &body.to_string(),
        )
    }

    fn finish(self) -> Output {
        self.child.wait_with_output().unwrap()
    }
}

fn assert_status(response: &str, status: u16) {
    assert!(
        response.starts_with(&format!("HTTP/1.1 {status} ")),
        "{}",
        response.lines().next().unwrap_or("(応答なし)")
    );
}

fn json_line(output: &Output) -> Value {
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    serde_json::from_str(&stdout).unwrap()
}

#[test]
fn answer_is_printed_as_one_json_line() {
    let s = Session::start(&["--json", "--choice", "stop=中止する"]);
    let annotation =
        json!({"line_start": 1, "line_end": null, "quote": "q", "text": "一行目\n二行目"});
    let response = s.answer(&json!({
        "kind": "answer", "action": "stop", "comment": "理由", "annotations": [annotation]
    }));
    assert_status(&response, 200);
    let output = s.finish();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        json_line(&output),
        json!({"version": 1, "status": "answered", "action": "stop",
               "comment": "理由", "annotations": [annotation]})
    );
}

#[test]
fn answer_is_printed_as_text_by_default() {
    let s = Session::start(&[]);
    s.answer(
        &json!({"kind": "answer", "action": "revise", "comment": "直して",
        "annotations": [{"line_start": 3, "line_end": 5, "quote": "q", "text": "t"}]}),
    );
    assert_eq!(
        String::from_utf8(s.finish().stdout).unwrap(),
        "回答: 修正を依頼する (revise)\n\nコメント:\n直して\n\n指摘:\n\n[Line 3–5] \"q\"\n→ t\n"
    );
}

#[test]
fn page_and_result_follow_the_language() {
    let s = Session::start(&["--lang", "en"]);
    let page = s.get(&s.host, &s.path);
    assert!(page.contains(r#"<html lang="en">"#));
    assert!(page.contains("Request changes"));
    s.answer(&json!({"kind": "answer", "action": "revise", "comment": "c"}));
    assert_eq!(
        String::from_utf8(s.finish().stdout).unwrap(),
        "Answer: Request changes (revise)\n\nComment:\nc\n"
    );
}

#[test]
fn dismiss_exits_with_3() {
    let s = Session::start(&["--json"]);
    assert_status(&s.answer(&json!({"kind": "dismiss"})), 200);
    let output = s.finish();
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(json_line(&output)["status"], "dismissed");
    assert_eq!(json_line(&output)["action"], Value::Null);
}

#[test]
fn timeout_exits_with_4() {
    let output = Session::start(&["--json", "--timeout", "1s"]).finish();
    assert_eq!(output.status.code(), Some(4));
    assert_eq!(json_line(&output)["status"], "timeout");
}

#[test]
fn page_is_served_with_protective_headers() {
    let mut s = Session::start(&["--choice", "go=<b>進める</b>"]);
    let response = s.get(&s.host, &s.path);
    assert_status(&response, 200);
    assert!(response.contains("frame-ancestors 'none'"));
    assert!(response.contains("Referrer-Policy: no-referrer"));
    assert!(response.contains("Cache-Control: no-store"));
    assert!(response.contains(r#"data-action="go">&lt;b&gt;進める"#));
    s.child.kill().unwrap();
    s.child.wait().unwrap();
}

#[test]
fn invalid_requests_are_rejected_and_do_not_end_the_wait() {
    let s = Session::start(&["--json"]);
    let origin = format!("http://{}", s.host);
    let answer = format!("{}/answer", s.path);
    let ok = r#"{"kind":"answer","action":"approve"}"#;
    let json = "application/json";

    assert_status(&s.get("evil.example", &s.path), 403);
    assert_status(&s.get(&s.host, "/"), 404);
    assert_status(&s.get(&s.host, "/00000000000000000000000000000000"), 404);
    assert_status(&s.get(&s.host, &answer), 404);
    assert_status(&s.post("/wrong/answer", &origin, json, ok), 404);
    assert_status(&s.post(&answer, "http://evil.example", json, ok), 403);
    assert_status(&s.post(&answer, "null", json, ok), 403);
    assert_status(&s.post(&answer, &origin, "text/plain", ok), 415);
    assert_status(&s.post(&answer, &origin, json, "{"), 400);
    assert_status(
        &s.answer(&json!({"kind": "answer", "action": "unknown"})),
        400,
    );
    let too_long = format!(
        "POST {answer} HTTP/1.1\r\nHost: {}\r\nOrigin: {origin}\r\n\
         Content-Type: {json}\r\nContent-Length: 1048577\r\n\r\n",
        s.host
    );
    let mut stream = TcpStream::connect(&s.host).unwrap();
    stream.write_all(too_long.as_bytes()).unwrap();
    let mut first = String::new();
    BufReader::new(stream).read_line(&mut first).unwrap();
    assert_status(&first, 413);

    assert_status(
        &s.answer(&json!({"kind": "answer", "action": "approve"})),
        200,
    );
    assert_eq!(json_line(&s.finish())["action"], "approve");
}

#[test]
fn idle_connection_does_not_block_the_answer() {
    let s = Session::start(&["--json"]);
    let _idle = TcpStream::connect(&s.host).unwrap();
    assert_status(
        &s.answer(&json!({"kind": "answer", "action": "approve"})),
        200,
    );
    assert_eq!(s.finish().status.code(), Some(0));
}

#[test]
fn only_one_of_simultaneous_answers_is_accepted() {
    let s = Session::start(&["--json"]);
    let accepted = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    // 1件目の受け付け後はプロセスが終わるので、接続できないこともある
                    let Ok(mut stream) = TcpStream::connect(&s.host) else {
                        return false;
                    };
                    let body = r#"{"kind":"answer","action":"approve"}"#;
                    let _ = write!(
                        stream,
                        "POST {}/answer HTTP/1.1\r\nHost: {h}\r\nOrigin: http://{h}\r\n\
                         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                        s.path,
                        body.len(),
                        h = s.host
                    );
                    let mut response = String::new();
                    let _ = stream.read_to_string(&mut response);
                    response.starts_with("HTTP/1.1 200 ")
                })
            })
            .collect();
        threads
            .into_iter()
            .filter_map(|t| t.join().ok())
            .filter(|ok| *ok)
            .count()
    });
    assert_eq!(accepted, 1);
    json_line(&s.finish());
}

#[test]
fn sessions_are_independent() {
    let a = Session::start(&["--json"]);
    let b = Session::start(&["--json"]);
    assert_ne!(a.host, b.host);
    // 一方のトークンは他方で使えない
    assert_status(&b.get(&b.host, &a.path), 404);
    b.answer(&json!({"kind": "answer", "action": "revise"}));
    a.answer(&json!({"kind": "answer", "action": "approve"}));
    assert_eq!(json_line(&a.finish())["action"], "approve");
    assert_eq!(json_line(&b.finish())["action"], "revise");
}

#[test]
fn unwritable_stdout_is_not_reported_as_success() {
    let mut s = Session::start(&["--json"]);
    drop(s.child.stdout.take());
    assert_status(
        &s.answer(&json!({"kind": "answer", "action": "approve"})),
        500,
    );
    assert_eq!(s.finish().status.code(), Some(1));
}

#[test]
fn lan_answer_is_accepted() {
    let mut s = Session::start(&["--json", "--lan"]);
    let (local_host, local_path) = s.switch_to_lan();
    assert!(!s.host.starts_with("127."));
    // 手元用と LAN 用のトークンは互いに使えない
    assert_status(&s.get(&s.host, &local_path), 404);
    assert_ne!(local_host, s.host);
    assert_status(&s.get(&s.host, &s.path), 200);
    assert_status(
        &s.answer(&json!({"kind": "answer", "action": "approve"})),
        200,
    );
    assert_eq!(json_line(&s.finish())["action"], "approve");
}

#[test]
fn lan_closes_after_wrong_tokens_but_local_keeps_waiting() {
    let mut s = Session::start(&["--json", "--lan"]);
    let (local_host, local_path) = s.switch_to_lan();
    // トークンの形をしていないものは数えない
    for _ in 0..10 {
        assert_status(&s.get(&s.host, "/favicon.ico"), 404);
    }
    assert_status(&s.get(&s.host, &s.path), 200);
    for i in 0..5 {
        assert_status(&s.get(&s.host, &format!("/{i:032x}")), 404);
    }
    let mut lines = String::new();
    while !lines.contains("LAN からの受け付けを終了しました") {
        assert_ne!(s.stderr.read_line(&mut lines).unwrap(), 0, "{lines}");
    }
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(TcpStream::connect(&s.host).is_err());

    (s.host, s.path) = (local_host, local_path);
    assert_status(
        &s.answer(&json!({"kind": "answer", "action": "approve"})),
        200,
    );
    assert_eq!(s.finish().status.code(), Some(0));
}

#[test]
fn local_endpoint_does_not_count_wrong_tokens() {
    let s = Session::start(&["--json"]);
    for i in 0..20 {
        assert_status(&s.get(&s.host, &format!("/{i:032x}")), 404);
    }
    assert_status(
        &s.answer(&json!({"kind": "answer", "action": "approve"})),
        200,
    );
    s.finish();
}

#[test]
fn invalid_arguments_exit_with_2() {
    for args in [
        &["--json"][..],
        &["--choice", "a=b"],
        &["--timeout", "1s"],
        &["--wait", "-o", "out.html"],
        &["--wait", "--choice", "実装を進める"],
        &["--wait", "--choice", "a=x", "--choice", "a=y"],
        &["--wait", "--timeout", "30"],
        &["--lan"],
        &["--wait", "--lan=8.8.8.8"],
        &["--wait", "--lan=0.0.0.0"],
        &["--no-lan"],
        &["--wait", "--lan", "--no-lan"],
    ] {
        let output = aizu(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn network_cannot_be_trusted_without_a_terminal() {
    let mut command = Command::new(env!("CARGO_BIN_EXE_aizu"));
    isolate(&mut command);
    let output = command
        .args(["lan", "trust"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let config = concat!(env!("CARGO_TARGET_TMPDIR"), "/no-config");
    assert!(!std::path::Path::new(config).exists());
}

const QUESTIONS: &str = "tests/fixtures/questions.md";

fn three_answers() -> Value {
    json!([
        {"id": "storage", "choice": "redis", "text": ""},
        {"id": "switch", "choice": null, "text": "利用者を少しずつ移す方向は？"},
        {"id": "cleanup", "choice": "d90", "text": "月末を挟みたい"}
    ])
}

#[test]
fn answers_to_questions_are_printed_in_json() {
    let s = Session::start_on(QUESTIONS, &["--json"]);
    let page = s.get(&s.host, &s.path);
    assert!(page.contains("Redis に移す"));
    assert!(
        !page.contains("data-action="),
        "問いのある文書に選択肢のボタンは出さない"
    );
    assert_status(
        &s.answer(&json!({"kind": "answer", "comment": "全体", "answers": three_answers()})),
        200,
    );
    let output = s.finish();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        json_line(&output),
        json!({"version": 1, "status": "answered", "action": null, "comment": "全体",
               "annotations": [], "answers": three_answers()})
    );
}

#[test]
fn answers_to_questions_are_printed_as_text_by_default() {
    let s = Session::start_on(QUESTIONS, &[]);
    s.answer(&json!({"kind": "answer", "answers": three_answers()}));
    assert_eq!(
        String::from_utf8(s.finish().stdout).unwrap(),
        "[論点A: どこに保存するか] (storage)\n→ Redis に移す (redis)\n\n\
         [論点B: どう切り替えるか] (switch)\n→ 未決定\n  利用者を少しずつ移す方向は？\n\n\
         [論点C: 古いテーブルをいつ消すか] (cleanup)\n→ 90日後に消す (d90)\n  月末を挟みたい\n"
    );
}

#[test]
fn incomplete_or_unknown_answers_are_rejected_and_do_not_end_the_wait() {
    let s = Session::start_on(QUESTIONS, &["--json"]);
    let mut answers = three_answers();
    let missing = json!([answers[0], answers[1]]);
    answers[1]["text"] = json!(" ");
    let empty = answers.clone();
    let mut answers = three_answers();
    answers[0]["choice"] = json!("mysql");
    let unknown = answers;
    for body in [
        json!({"kind": "answer", "answers": missing}),
        json!({"kind": "answer", "answers": empty}),
        json!({"kind": "answer", "answers": unknown}),
        json!({"kind": "answer", "action": "approve", "answers": three_answers()}),
        json!({"kind": "answer", "action": "approve"}),
    ] {
        assert_status(&s.answer(&body), 400);
    }
    assert_status(
        &s.answer(&json!({"kind": "answer", "answers": three_answers()})),
        200,
    );
    assert_eq!(s.finish().status.code(), Some(0));
}

#[test]
fn answers_are_rejected_for_a_document_without_questions() {
    let s = Session::start(&["--json"]);
    let body = json!({"kind": "answer", "action": "approve", "answers": three_answers()});
    assert_status(&s.answer(&body), 400);
    assert_status(&s.answer(&json!({"kind": "dismiss"})), 200);
    s.finish();
}

#[test]
fn choice_cannot_be_used_with_questions() {
    let output = aizu_on(QUESTIONS, &["--wait", "--no-open", "--choice", "go=進める"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--choice"));
}

#[test]
fn mistakes_in_questions_stop_before_waiting() {
    let dir = env!("CARGO_TARGET_TMPDIR");
    let file = format!("{dir}/bad-question.md");
    std::fs::write(&file, "```question go\n- Yes: はい\n```\n").unwrap();
    let output = aizu_on(&file, &["--wait", "--no-open"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("2 行目"));
}

/// ほかのテストの待機が混ざらないよう、専用の台帳を使う
struct Ledger(std::path::PathBuf);

impl Ledger {
    fn new(name: &str) -> Self {
        let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }

    fn wait_on(&self, file: &str) -> Session {
        let mut child = aizu_on(file, &["--wait", "--no-open", "--json"])
            .env("XDG_STATE_HOME", &self.0)
            .env("CLAUDE_CODE_SESSION_ID", "mine")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let (host, path) = read_url(&mut stderr);
        Session {
            child,
            stderr,
            host,
            path,
        }
    }

    /// 一覧ページを開く。終わらないので、使い終えたら止める
    fn board(&self) -> Session {
        let mut command = Command::new(env!("CARGO_BIN_EXE_aizu"));
        isolate(&mut command);
        let mut child = command
            .env("XDG_STATE_HOME", &self.0)
            .args(["board", "--no-open"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let (host, path) = read_url(&mut stderr);
        Session {
            child,
            stderr,
            host,
            path,
        }
    }

    fn run(&self, session: &str, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_aizu"));
        isolate(&mut command);
        command
            .env("XDG_STATE_HOME", &self.0)
            .env("CLAUDE_CODE_SESSION_ID", session)
            .args(args)
            .output()
            .unwrap()
    }

    fn list(&self) -> Value {
        json_line(&self.run("mine", &["list", "--json"]))
    }

    /// URL を表示してから台帳に載るまでには、わずかな間がある
    fn wait_until_listed(&self) -> Value {
        for _ in 0..100 {
            let list = self.list();
            if list["remaining"] == 1 {
                return list["items"][0].clone();
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("台帳に載らない");
    }
}

#[test]
fn list_follows_a_wait_from_start_to_answer() {
    let ledger = Ledger::new("ledger-answer");
    assert_eq!(
        ledger.list(),
        json!({"version": 1, "remaining": 0, "items": []})
    );
    let s = ledger.wait_on(QUESTIONS);
    let item = ledger.wait_until_listed();
    assert_eq!(item["state"], "unopened");
    assert_eq!(item["mine"], true);
    assert_eq!(item["url"], format!("http://{}{}", s.host, s.path));
    let id = item["id"].as_str().unwrap();
    let first = item["questions"][0]["id"].as_str().unwrap();

    // ページを取得しただけでは、人が見たとは数えない
    s.get(&s.host, &s.path);
    assert_eq!(ledger.list()["items"][0]["state"], "unopened");

    let progress = |body: Value| {
        s.post(
            &format!("{}/progress", s.path),
            &format!("http://{}", s.host),
            "application/json",
            &body.to_string(),
        )
    };
    assert_status(&progress(json!({"answered": ["unknown"]})), 400);
    // 何を選んだかは受け取らない
    let with_choice = json!({"answered": [first], "choice": "a"});
    assert_status(&progress(with_choice), 400);
    assert_status(&progress(json!({"answered": [first]})), 200);
    let item = &ledger.list()["items"][0];
    assert_eq!(item["state"], "opened");
    assert_eq!(item["questions"][0]["answered"], true);
    assert_eq!(item["questions"][1]["answered"], false);

    let shown = json_line(&ledger.run("other", &["show", id, "--json"]));
    assert_eq!(shown["mine"], false);
    assert_eq!(shown["document_changed"], false);
    assert_eq!(
        shown["markdown"],
        std::fs::read_to_string(QUESTIONS).unwrap()
    );
    let text = String::from_utf8(ledger.run("mine", &["list"]).stdout).unwrap();
    assert!(text.contains("残り 1件（答えていない問い 2つ）"), "{text}");
    assert!(text.contains("[途中 1/3]"), "{text}");

    let response = s.answer(&json!({"kind": "answer", "answers": three_answers()}));
    assert_status(&response, 200);
    assert_eq!(s.finish().status.code(), Some(0));
    let list = ledger.list();
    assert_eq!(list["remaining"], 0);
    assert_eq!(list["items"][0]["state"], "answered");
    assert_eq!(list["items"][0]["url"], Value::Null);
}

#[test]
fn a_killed_wait_is_listed_as_lost() {
    let ledger = Ledger::new("ledger-lost");
    let mut s = ledger.wait_on("tests/fixtures/basic.md");
    ledger.wait_until_listed();
    s.child.kill().unwrap();
    s.child.wait().unwrap();
    let list = ledger.list();
    assert_eq!(list["remaining"], 0);
    assert_eq!(list["items"][0]["state"], "lost");
}

#[test]
fn showing_an_unknown_id_fails() {
    let output = Ledger::new("ledger-unknown").run("mine", &["show", "none"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
}

#[test]
fn an_unwritable_ledger_does_not_stop_the_wait() {
    let ledger = Ledger::new("ledger-unwritable");
    std::fs::write(&ledger.0, "フォルダーではない").unwrap();
    let s = ledger.wait_on("tests/fixtures/basic.md");
    let response = s.answer(&json!({"kind": "answer", "action": "approve"}));
    assert_status(&response, 200);
    assert_eq!(json_line(&s.finish())["status"], "answered");
    std::fs::remove_file(&ledger.0).unwrap();
}

fn stop(mut session: Session) {
    session.child.kill().unwrap();
    session.child.wait().unwrap();
}

fn body(response: &str) -> &str {
    response.split_once("\r\n\r\n").unwrap().1
}

#[test]
fn board_shows_what_is_waiting_and_removes_only_what_ended() {
    let ledger = Ledger::new("ledger-board");
    let board = ledger.board();
    let items = || -> Value {
        let response = board.get(&board.host, &format!("{}/items", board.path));
        assert_status(&response, 200);
        serde_json::from_str(body(&response)).unwrap()
    };
    let remove = |id: &str, origin: &str| {
        board.post(
            &format!("{}/remove", board.path),
            origin,
            "application/json",
            &json!({"id": id}).to_string(),
        )
    };
    let origin = format!("http://{}", board.host);
    let page = board.get(&board.host, &board.path);
    assert_status(&page, 200);
    assert!(page.contains("frame-ancestors 'none'"));
    assert_eq!(items(), json!([]));

    let s = ledger.wait_on(QUESTIONS);
    let listed = ledger.wait_until_listed();
    let id = listed["id"].as_str().unwrap();
    let item = &items()[0];
    assert_eq!(item["href"], format!("http://{}{}", s.host, s.path));
    // 依頼された時刻は、端末の時計に頼らず経過で渡す。終わっても並びを保つのに使う
    assert!(
        item["started_seconds_ago"].as_u64().is_some_and(|s| s < 60),
        "{item}"
    );
    // どの端末で見ていても、開けない URL やファイルの場所は渡さない
    for hidden in ["url", "lan_url", "file"] {
        assert!(item.get(hidden).is_none(), "{hidden}");
    }
    assert_status(&remove(id, &origin), 404);
    assert_status(&remove("../x", &origin), 404);

    stop(s);
    assert_eq!(items()[0]["state"], "lost");
    assert!(items()[0]["started_seconds_ago"].is_u64());
    assert_eq!(items()[0]["href"], Value::Null);
    assert_status(&remove(id, "http://evil.example"), 403);
    assert_status(&remove(id, &origin), 200);
    assert_eq!(items(), json!([]));
    stop(board);
}

#[test]
fn answer_page_gets_the_list_only_on_this_computer() {
    let ledger = Ledger::new("ledger-side");
    let s = ledger.wait_on(QUESTIONS);
    ledger.wait_until_listed();
    let response = s.get(&s.host, &format!("{}/items", s.path));
    assert_status(&response, 200);
    let items: Value = serde_json::from_str(body(&response)).unwrap();
    // ページは、この URL で自分の1件を見分ける
    assert_eq!(items[0]["href"], format!("http://{}{}", s.host, s.path));
    stop(s);

    // LAN に渡した1件の URL から、ほかの問いに届かないようにする
    let mut lan = Session::start(&["--json", "--lan"]);
    lan.switch_to_lan();
    assert_status(&lan.get(&lan.host, &lan.path), 200);
    assert_status(&lan.get(&lan.host, &format!("{}/items", lan.path)), 404);
    stop(lan);
}

#[test]
fn board_needs_its_token() {
    let board = Ledger::new("ledger-board-token").board();
    assert_status(&board.get(&board.host, "/items"), 404);
    let guess = "/00000000000000000000000000000000/items";
    assert_status(&board.get(&board.host, guess), 404);
    let items = format!("{}/items", board.path);
    assert_status(&board.get("evil.example", &items), 403);
    stop(board);
}

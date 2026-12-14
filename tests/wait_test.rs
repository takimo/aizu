//! `aizu --wait` を実際のプロセスとして起動し、HTTP で回答する

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Output, Stdio};

use serde_json::{Value, json};

struct Session {
    child: Child,
    host: String,
    path: String,
}

fn aizu(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_aizu"));
    command.arg("tests/fixtures/basic.md").args(args);
    command
}

impl Session {
    fn start(args: &[&str]) -> Self {
        let mut child = aizu(&["--wait", "--no-open"])
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stderr.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        let (_, url) = line.trim().split_once("http://").unwrap();
        let (host, path) = url.split_once('/').unwrap();
        Self {
            host: host.to_string(),
            path: format!("/{path}"),
            child,
        }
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
fn invalid_arguments_exit_with_2() {
    for args in [
        &["--json"][..],
        &["--choice", "a=b"],
        &["--timeout", "1s"],
        &["--wait", "-o", "out.html"],
        &["--wait", "--choice", "実装を進める"],
        &["--wait", "--choice", "a=x", "--choice", "a=y"],
        &["--wait", "--timeout", "30"],
    ] {
        let output = aizu(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty());
    }
}

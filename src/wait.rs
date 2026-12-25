//! 人の回答を1件だけ受け取る、ローカル専用の HTTP サーバー

use std::collections::HashSet;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::network::{self, Lan};
use crate::page::Choice;
use crate::question::Question;
use crate::t;

const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 1024 * 1024;
/// 1リクエストの読み取りと、応答の書き込みにかけてよい時間
const IO_TIMEOUT: Duration = Duration::from_secs(10);
/// 受け口ごとに同時に処理する接続の上限
const MAX_CONNECTIONS: usize = 64;
/// LAN 側で、トークンをこの回数まちがえられたら LAN の受け口を閉じる
const MAX_WRONG_TOKENS: usize = 5;
/// LAN 側に接続がなくても、この間隔でネットワークが変わっていないかを確かめる
const NETWORK_CHECK_INTERVAL: Duration = Duration::from_secs(3);
/// 接続が続いたときに、ネットワークの確認結果を使い回す時間
const NETWORK_CHECK_REUSE: Duration = Duration::from_secs(1);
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

/// 待ち受け口。手元用と LAN 用でポートもトークンも分け、一方が漏れても他方に響かないようにする
struct Endpoint {
    host: String,
    token: String,
    lan: Option<LanGuard>,
    closed: AtomicBool,
    connections: AtomicUsize,
}

impl Endpoint {
    fn bind(ip: Ipv4Addr, lan: Option<LanGuard>) -> Result<(TcpListener, Self)> {
        let listener = TcpListener::bind((ip, 0)).with_context(|| {
            t!(
                "{ip} でサーバーを起動できませんでした",
                "Could not start the server on {ip}"
            )
        })?;
        let host = listener.local_addr()?.to_string();
        let endpoint = Self {
            host,
            token: random_hex()?,
            lan,
            closed: AtomicBool::new(false),
            connections: AtomicUsize::new(0),
        };
        Ok((listener, endpoint))
    }

    fn url(&self) -> String {
        format!("http://{}/{}", self.host, self.token)
    }
}

/// LAN 側だけに付ける制限
struct LanGuard {
    own_ip: IpAddr,
    wrong_tokens: AtomicUsize,
    device: Mutex<Option<IpAddr>>,
    same_network: Box<dyn Fn() -> bool + Send + Sync>,
    /// 最後に同じネットワークだと確かめた時刻。スリープ中も進む時計で測る
    confirmed_at: Mutex<Option<SystemTime>>,
}

impl LanGuard {
    fn new(own_ip: Ipv4Addr, same_network: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self {
            own_ip: own_ip.into(),
            wrong_tokens: AtomicUsize::new(0),
            device: Mutex::new(None),
            same_network: Box::new(same_network),
            confirmed_at: Mutex::new(None),
        }
    }

    /// 公開を始めたときのネットワークにいるか。接続が殺到しても、確認は1件ずつしか走らない
    fn on_same_network(&self) -> bool {
        let mut confirmed_at = self.confirmed_at.lock().unwrap_or_else(|e| e.into_inner());
        let recent = confirmed_at
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|elapsed| elapsed < NETWORK_CHECK_REUSE);
        if recent {
            return true;
        }
        let same = (self.same_network)();
        *confirmed_at = same.then(SystemTime::now);
        same
    }

    /// 上限に達したちょうどその1回だけ true を返す
    fn record_wrong_token(&self) -> bool {
        self.wrong_tokens.fetch_add(1, Ordering::SeqCst) + 1 == MAX_WRONG_TOKENS
    }

    /// 最初に開いた端末だけを通す。URL を盗み見られても、別の端末からは使えない
    fn admits(&self, peer: IpAddr) -> bool {
        // URL を送るアプリのプレビューなど、この PC 自身からのアクセスは端末として数えない
        if peer == self.own_ip {
            return true;
        }
        let mut device = self.device.lock().unwrap_or_else(|e| e.into_inner());
        *device.get_or_insert(peer) == peer
    }
}

struct Shared {
    html: String,
    csp: String,
    choices: Vec<Choice>,
    questions: Vec<Question>,
    answered: Mutex<bool>,
    accepted: mpsc::Sender<Accepted>,
    on_event: Box<dyn Fn(Event) + Send + Sync>,
}

pub struct Server {
    local: (TcpListener, Endpoint),
    lan: Option<(TcpListener, Endpoint)>,
    nonce: String,
}

impl Server {
    /// 空きポートで待ち受ける。`open_lan` を呼ばない限り、外部の端末からは接続できない
    pub fn bind() -> Result<Self> {
        Ok(Self {
            local: Endpoint::bind(Ipv4Addr::LOCALHOST, None)?,
            lan: None,
            nonce: random_hex()?,
        })
    }

    /// LAN の受け口を加える。失敗しても、手元の受け口はそのまま使える
    pub fn open_lan(&mut self, lan: Lan) -> Result<()> {
        let ip = lan.ip;
        let guard = LanGuard::new(ip, move || lan.is_unchanged());
        self.lan = Some(Endpoint::bind(ip, Some(guard))?);
        Ok(())
    }

    pub fn url(&self) -> String {
        self.local.1.url()
    }

    pub fn lan_url(&self) -> Option<String> {
        self.lan.as_ref().map(|(_, endpoint)| endpoint.url())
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
        questions: Vec<Question>,
        timeout: Option<Duration>,
        on_event: impl Fn(Event) + Send + Sync + 'static,
        deliver: impl FnOnce(&Outcome) -> Result<()>,
    ) -> Result<Status> {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            csp: content_security_policy(&self.nonce),
            html,
            choices,
            questions,
            answered: Mutex::new(false),
            accepted: tx,
            on_event: Box::new(on_event),
        });

        for (listener, endpoint) in [Some(self.local), self.lan].into_iter().flatten() {
            let endpoint = Arc::new(endpoint);
            if endpoint.lan.is_some() {
                let (endpoint, shared) = (Arc::clone(&endpoint), Arc::clone(&shared));
                thread::spawn(move || watch_network(&endpoint, &shared));
            }
            let shared = Arc::clone(&shared);
            thread::spawn(move || serve(listener, endpoint, shared));
        }

        let received = match timeout {
            None => Some(rx.recv().with_context(|| {
                t!("ローカルサーバーが停止しました", "The local server stopped")
            })?),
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

/// 受け口が閉じられるまで接続を受け付ける
fn serve(listener: TcpListener, endpoint: Arc<Endpoint>, shared: Arc<Shared>) {
    for stream in listener.incoming() {
        if endpoint.closed.load(Ordering::SeqCst) {
            return;
        }
        let Ok(stream) = stream else {
            thread::sleep(Duration::from_millis(50));
            continue;
        };
        if endpoint.connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            endpoint.connections.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        // ブラウザは使わない接続も先に張るので、接続ごとに分けて処理する
        let (endpoint, shared) = (Arc::clone(&endpoint), Arc::clone(&shared));
        thread::spawn(move || {
            handle(stream, &endpoint, &shared);
            endpoint.connections.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

/// 持ち運んで別のネットワークに移ったら、LAN の受け口を閉じる
fn watch_network(endpoint: &Endpoint, shared: &Shared) {
    while !endpoint.closed.load(Ordering::SeqCst) {
        close_lan_if_moved(endpoint, shared);
        thread::sleep(NETWORK_CHECK_INTERVAL);
    }
}

fn close_lan_if_moved(endpoint: &Endpoint, shared: &Shared) {
    if let Some(lan) = &endpoint.lan
        && !lan.on_same_network()
    {
        close_lan(
            endpoint,
            shared,
            &t!(
                "ネットワークが変わったか、確認できなくなった",
                "the network changed or could not be verified"
            ),
        );
    }
}

/// LAN の受け口だけを閉じる。プロセスごと止めると、同じネットワークの
/// 誰でも待機を中断できてしまうため、手元の受け口は残す
fn close_lan(endpoint: &Endpoint, shared: &Shared, reason: &str) {
    if endpoint.closed.swap(true, Ordering::SeqCst) {
        return;
    }
    {
        let answered = shared.answered.lock().unwrap_or_else(|e| e.into_inner());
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
    (shared.on_event)(Event::LanClosed);
    // 待ち受け中のスレッドを起こし、ポートを閉じさせる。アドレスがもうなければ
    // 届かないが、次に接続が来ても何も返さずに閉じる
    if let Ok(address) = endpoint.host.parse::<SocketAddr>() {
        let _ = TcpStream::connect_timeout(&address, Duration::from_secs(1));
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

fn handle(mut stream: TcpStream, endpoint: &Endpoint, shared: &Shared) {
    let deadline = Instant::now() + IO_TIMEOUT;
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let Ok((head, rest)) = read_head(&mut stream, deadline) else {
        return;
    };

    let mut responded = None;
    let response = authorize(&stream, endpoint, shared, &head)
        .and_then(|route| {
            let request = Request {
                head: &head,
                route,
                origin: format!("http://{}", endpoint.host),
                body_start: rest,
                deadline,
            };
            respond(&mut stream, shared, request, &mut responded)
        })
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

/// ここを通ったリクエストだけが、ページと回答に触れられる。トークンより後ろのパスを返す
fn authorize<'a>(
    stream: &TcpStream,
    endpoint: &Endpoint,
    shared: &Shared,
    head: &'a Head,
) -> std::result::Result<Option<&'a str>, Response> {
    close_lan_if_moved(endpoint, shared);
    if endpoint.closed.load(Ordering::SeqCst) {
        return Err(not_found());
    }
    // DNS リバインディング対策
    if head.header("host") != Some(endpoint.host.as_str()) {
        return Err(forbidden());
    }
    let mut segments = head.path.trim_start_matches('/').splitn(2, '/');
    let token = segments.next().unwrap_or("");
    if !constant_time_eq(token, &endpoint.token) {
        // favicon の取得やポートスキャンで閉じないよう、当たりうる形のものだけ数える
        let is_guess =
            token.len() == endpoint.token.len() && token.bytes().all(|b| b.is_ascii_hexdigit());
        if let Some(lan) = &endpoint.lan
            && is_guess
            && lan.record_wrong_token()
        {
            let reason = t!(
                "まちがったトークンで{MAX_WRONG_TOKENS}回アクセスされた",
                "a wrong token was used {MAX_WRONG_TOKENS} times"
            );
            close_lan(endpoint, shared, &reason);
        }
        return Err(not_found());
    }
    if let Some(lan) = &endpoint.lan {
        let peer = stream.peer_addr().map_err(|_| forbidden())?.ip();
        if !lan.admits(peer) {
            return Err(Response::text(
                "403 Forbidden",
                &t!(
                    "この URL は、最初に開いた端末でだけ使えます",
                    "This URL works only on the device that opened it first"
                ),
            ));
        }
    }
    Ok(segments.next())
}

fn not_found() -> Response {
    Response::text("404 Not Found", &t!("見つかりません", "Not found"))
}

fn forbidden() -> Response {
    Response::text(
        "403 Forbidden",
        &t!(
            "許可されていないリクエストです",
            "This request is not allowed"
        ),
    )
}

struct Request<'a> {
    head: &'a Head,
    route: Option<&'a str>,
    origin: String,
    body_start: Vec<u8>,
    deadline: Instant,
}

fn respond(
    stream: &mut TcpStream,
    shared: &Shared,
    request: Request,
    responded: &mut Option<mpsc::Sender<()>>,
) -> std::result::Result<Response, Response> {
    let head = request.head;
    match (head.method.as_str(), request.route) {
        ("GET", None) => Ok(Response {
            status: "200 OK",
            content_type: "text/html; charset=utf-8",
            body: shared.html.clone(),
        }),
        ("POST", Some("answer")) => {
            let body = read_json(stream, request)?;
            let outcome = parse_submission(&body, &shared.choices, &shared.questions)
                .map_err(|e| Response::text("400 Bad Request", &e.to_string()))?;
            accept(shared, outcome, responded)
        }
        ("POST", Some("progress")) => {
            let body = read_json(stream, request)?;
            record_progress(shared, &body)
        }
        _ => Err(not_found()),
    }
}

/// 同じページから送られた JSON だけを読む
fn read_json(stream: &mut TcpStream, request: Request) -> std::result::Result<Vec<u8>, Response> {
    let head = request.head;
    // 他サイトからの送信対策
    if head.header("origin") != Some(request.origin.as_str()) {
        return Err(forbidden());
    }
    let media_type = head.header("content-type").unwrap_or("");
    let media_type = media_type.split(';').next().unwrap_or("").trim();
    if !media_type.eq_ignore_ascii_case("application/json") {
        return Err(Response::text(
            "415 Unsupported Media Type",
            &t!("application/json で送ってください", "Send application/json"),
        ));
    }
    let length: usize = head
        .header("content-length")
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| {
            Response::text(
                "411 Length Required",
                &t!("長さが必要です", "A length is required"),
            )
        })?;
    if length > MAX_BODY {
        return Err(Response::text(
            "413 Content Too Large",
            &t!("回答が長すぎます", "The answer is too long"),
        ));
    }
    read_body(stream, request.body_start, length, request.deadline).map_err(|_| {
        Response::text(
            "408 Request Timeout",
            &t!("読み取れませんでした", "Could not read the answer"),
        )
    })
}

fn record_progress(shared: &Shared, body: &[u8]) -> std::result::Result<Response, Response> {
    let known = |id: &String| shared.questions.iter().any(|question| &question.id == id);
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
    (shared.on_event)(Event::Progress {
        answered: progress.answered,
    });
    Ok(Response::text("200 OK", &t!("受け取りました", "Received")))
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
            return Err(Response::text(
                "409 Conflict",
                &t!("すでに回答済みです", "Already answered"),
            ));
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
        Ok(Response::text("200 OK", &t!("受け取りました", "Received")))
    } else {
        Err(Response::text(
            "500 Internal Server Error",
            &t!("回答を出力できませんでした", "Could not output the answer"),
        ))
    }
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
            return Err(anyhow!(t!(
                "接続が閉じられました",
                "The connection was closed"
            )));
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
            return Err(anyhow!(t!(
                "ヘッダーが長すぎます",
                "The headers are too long"
            )));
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
            return Err(anyhow!(t!(
                "本文が途中で終わりました",
                "The body ended early"
            )));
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

pub(crate) fn random_hex() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| {
        anyhow!(t!(
            "乱数を取得できませんでした: {e}",
            "Could not get random numbers: {e}"
        ))
    })?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0, |acc, (x, y)| acc | (x ^ y))
            == 0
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
    fn lan_admits_only_the_first_device() {
        let own = Ipv4Addr::new(192, 168, 0, 80);
        let phone = IpAddr::from([192, 168, 0, 5]);
        let other = IpAddr::from([192, 168, 0, 6]);
        let guard = LanGuard::new(own, || true);
        assert!(guard.admits(own.into()));
        assert!(guard.admits(phone));
        assert!(!guard.admits(other));
        assert!(guard.admits(phone));
        assert!(guard.admits(own.into()));
    }

    #[test]
    fn lan_closes_when_the_network_changes_but_local_keeps_serving() {
        let same = Arc::new(AtomicBool::new(true));
        let guard = LanGuard::new(Ipv4Addr::LOCALHOST, {
            let same = Arc::clone(&same);
            move || same.load(Ordering::SeqCst)
        });
        let server = Server {
            local: Endpoint::bind(Ipv4Addr::LOCALHOST, None).unwrap(),
            lan: Some(Endpoint::bind(Ipv4Addr::LOCALHOST, Some(guard)).unwrap()),
            nonce: random_hex().unwrap(),
        };
        let (local, lan) = (server.url(), server.lan_url().unwrap());
        let get = |url: &str| {
            let (host, token) = url.strip_prefix("http://")?.split_once('/')?;
            let mut stream = TcpStream::connect(host).ok()?;
            write!(stream, "GET /{token} HTTP/1.1\r\nHost: {host}\r\n\r\n").ok()?;
            let mut response = String::new();
            stream.read_to_string(&mut response).ok()?;
            Some(response)
        };
        thread::spawn(move || {
            server.wait(
                "文書".to_string(),
                default_choices(),
                Vec::new(),
                None,
                |_| {},
                |_| Ok(()),
            )
        });

        assert!(get(&lan).unwrap().contains("文書"));
        same.store(false, Ordering::SeqCst);
        thread::sleep(NETWORK_CHECK_REUSE);
        // 定期の確認を待たず、接続が来た時点で文書を返さない
        assert!(!get(&lan).unwrap_or_default().contains("文書"));
        // 元のネットワークに戻っても再開しない
        same.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(get(&lan), None);
        assert!(get(&local).unwrap().contains("文書"));
    }

    #[test]
    fn duplicate_ids_are_found() {
        let mut choices = default_choices();
        assert_eq!(duplicate_id(&choices), None);
        choices.push(choices[0].clone());
        assert_eq!(duplicate_id(&choices), Some("approve"));
    }
}

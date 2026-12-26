//! 手元と LAN の受け口を持つ、ローカル専用の HTTP サーバー。回答ページと一覧ページで使う

use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow};

use crate::network::Lan;
use crate::t;

const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 1024 * 1024;
/// 1リクエストの読み取りと、応答の書き込みにかけてよい時間
pub(crate) const IO_TIMEOUT: Duration = Duration::from_secs(10);
/// 受け口ごとに同時に処理する接続の上限
const MAX_CONNECTIONS: usize = 64;
/// LAN 側で、トークンをこの回数まちがえられたら LAN の受け口を閉じる
const MAX_WRONG_TOKENS: usize = 5;
/// LAN 側に接続がなくても、この間隔でネットワークが変わっていないかを確かめる
const NETWORK_CHECK_INTERVAL: Duration = Duration::from_secs(3);
/// 接続が続いたときに、ネットワークの確認結果を使い回す時間
const NETWORK_CHECK_REUSE: Duration = Duration::from_secs(1);

/// 手元用と LAN 用の受け口。何を返すかは `Site` が決める
pub struct Server {
    local: (TcpListener, Endpoint),
    lan: Option<(TcpListener, Endpoint)>,
    nonce: String,
}

/// 受け口に載せる中身。`respond` には、トークンと端末の確認を通ったリクエストだけが届く
pub(crate) trait Site: Send + Sync + 'static {
    fn respond(&self, request: Request) -> std::result::Result<Response, Response>;
    fn lan_closed(&self, reason: &str);
}

struct Shared {
    site: Arc<dyn Site>,
    csp: String,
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
    pub fn open_lan(&mut self, lan: Lan, limit: Option<Duration>) -> Result<()> {
        let ip = lan.ip;
        let registered = lan.registered;
        let mut guard = LanGuard::new(ip, limit, move || lan.is_unchanged());
        guard.registered = registered;
        self.lan = Some(Endpoint::bind(ip, Some(guard))?);
        Ok(())
    }

    pub fn url(&self) -> String {
        self.local.1.url()
    }

    pub fn lan_url(&self) -> Option<String> {
        self.lan.as_ref().map(|(_, endpoint)| endpoint.url())
    }

    /// LAN 側もこの PC で待ち受ける。テストで LAN からの要求を再現するためのもの
    #[cfg(test)]
    pub(crate) fn bind_with_local_lan(registered: bool) -> Result<Self> {
        let mut guard = LanGuard::new(Ipv4Addr::LOCALHOST, None, || true);
        guard.registered = registered;
        Ok(Self {
            local: Endpoint::bind(Ipv4Addr::LOCALHOST, None)?,
            lan: Some(Endpoint::bind(Ipv4Addr::LOCALHOST, Some(guard))?),
            nonce: random_hex()?,
        })
    }

    /// 登録したネットワークだから LAN に公開しているか
    pub fn lan_is_registered(&self) -> bool {
        self.lan
            .as_ref()
            .and_then(|(_, endpoint)| endpoint.lan.as_ref())
            .is_some_and(|guard| guard.registered)
    }

    /// CSP で許可する script の目印
    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    /// 別のスレッドで受け付けを始める
    pub(crate) fn start(self, site: Arc<dyn Site>) {
        let shared = Arc::new(Shared {
            site,
            csp: content_security_policy(&self.nonce),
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
    }
}

pub(crate) struct Response {
    status: &'static str,
    content_type: &'static str,
    body: String,
    /// 応答を送り終えたら知らせる先
    pub written: Option<mpsc::Sender<()>>,
}

impl Response {
    fn new(status: &'static str, content_type: &'static str, body: String) -> Self {
        Self {
            status,
            content_type,
            body,
            written: None,
        }
    }

    pub fn text(status: &'static str, body: &str) -> Self {
        Self::new(status, "text/plain; charset=utf-8", body.to_string())
    }

    pub fn html(body: String) -> Self {
        Self::new("200 OK", "text/html; charset=utf-8", body)
    }

    pub fn json(body: String) -> Self {
        Self::new("200 OK", "application/json", body)
    }
}

pub(crate) struct Request<'a> {
    stream: &'a mut TcpStream,
    head: &'a Head,
    /// トークンより後ろのパス
    route: Option<&'a str>,
    /// LAN の受け口に届いたか
    pub from_lan: bool,
    /// 登録したネットワークだから開いた LAN の受け口に届いたか。
    /// ネットワークが変われば受け口ごと閉じるので、届いている間は登録した場所にいる
    pub from_registered_lan: bool,
    origin: String,
    body_start: Vec<u8>,
    deadline: Instant,
}

impl<'a> Request<'a> {
    pub fn target(&self) -> (&'a str, Option<&'a str>) {
        (self.head.method.as_str(), self.route)
    }

    /// 同じページから送られた JSON だけを読む
    pub fn read_json(self) -> std::result::Result<Vec<u8>, Response> {
        // 他サイトからの送信対策
        if self.head.header("origin") != Some(self.origin.as_str()) {
            return Err(forbidden());
        }
        let media_type = self.head.header("content-type").unwrap_or("");
        let media_type = media_type.split(';').next().unwrap_or("").trim();
        if !media_type.eq_ignore_ascii_case("application/json") {
            return Err(Response::text(
                "415 Unsupported Media Type",
                &t!("application/json で送ってください", "Send application/json"),
            ));
        }
        let length: usize = self
            .head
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
        read_body(self.stream, self.body_start, length, self.deadline).map_err(|_| {
            Response::text(
                "408 Request Timeout",
                &t!("読み取れませんでした", "Could not read the answer"),
            )
        })
    }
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
    /// この時刻を過ぎたら閉じる
    expires_at: Option<SystemTime>,
    /// 最後に同じネットワークだと確かめた時刻。スリープ中も進む時計で測る
    confirmed_at: Mutex<Option<SystemTime>>,
    /// 登録したネットワークだから開いたか
    registered: bool,
}

impl LanGuard {
    fn new(
        own_ip: Ipv4Addr,
        limit: Option<Duration>,
        same_network: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            own_ip: own_ip.into(),
            wrong_tokens: AtomicUsize::new(0),
            device: Mutex::new(None),
            same_network: Box::new(same_network),
            expires_at: limit.map(|limit| SystemTime::now() + limit),
            confirmed_at: Mutex::new(None),
            registered: false,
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

/// 持ち運んで別のネットワークに移るか、期限が来たら、LAN の受け口を閉じる
fn watch_network(endpoint: &Endpoint, shared: &Shared) {
    while !endpoint.closed.load(Ordering::SeqCst) {
        close_lan_if_needed(endpoint, shared);
        thread::sleep(NETWORK_CHECK_INTERVAL);
    }
}

fn close_lan_if_needed(endpoint: &Endpoint, shared: &Shared) {
    let Some(lan) = &endpoint.lan else {
        return;
    };
    if lan.expires_at.is_some_and(|at| SystemTime::now() >= at) {
        let reason = t!("公開の期限が来た", "the time limit was reached");
        close_lan(endpoint, shared, &reason);
    } else if !lan.on_same_network() {
        let reason = t!(
            "ネットワークが変わったか、確認できなくなった",
            "the network changed or could not be verified"
        );
        close_lan(endpoint, shared, &reason);
    }
}

/// LAN の受け口だけを閉じる。プロセスごと止めると、同じネットワークの
/// 誰でも中断できてしまうため、手元の受け口は残す
fn close_lan(endpoint: &Endpoint, shared: &Shared, reason: &str) {
    if endpoint.closed.swap(true, Ordering::SeqCst) {
        return;
    }
    shared.site.lan_closed(reason);
    // 待ち受け中のスレッドを起こし、ポートを閉じさせる。アドレスがもうなければ
    // 届かないが、次に接続が来ても何も返さずに閉じる
    if let Ok(address) = endpoint.host.parse::<SocketAddr>() {
        let _ = TcpStream::connect_timeout(&address, Duration::from_secs(1));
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

    let response = authorize(&stream, endpoint, shared, &head)
        .and_then(|route| {
            shared.site.respond(Request {
                stream: &mut stream,
                head: &head,
                route,
                from_lan: endpoint.lan.is_some(),
                from_registered_lan: endpoint.lan.as_ref().is_some_and(|guard| guard.registered),
                origin: format!("http://{}", endpoint.host),
                body_start: rest,
                deadline,
            })
        })
        .unwrap_or_else(|rejection| rejection);
    let _ = write_response(&mut stream, shared, &response);
    if let Some(written) = response.written {
        let _ = written.send(());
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
    close_lan_if_needed(endpoint, shared);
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

pub(crate) fn not_found() -> Response {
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

#[cfg(test)]
mod tests {
    use super::*;

    struct Document;

    impl Site for Document {
        fn respond(&self, _: Request) -> std::result::Result<Response, Response> {
            Ok(Response::html("文書".to_string()))
        }

        fn lan_closed(&self, _: &str) {}
    }

    /// LAN 側もこの PC で待ち受けて始め、(手元の URL, LAN の URL) を返す
    fn start(guard: LanGuard) -> (String, String) {
        let server = Server {
            local: Endpoint::bind(Ipv4Addr::LOCALHOST, None).unwrap(),
            lan: Some(Endpoint::bind(Ipv4Addr::LOCALHOST, Some(guard)).unwrap()),
            nonce: random_hex().unwrap(),
        };
        let urls = (server.url(), server.lan_url().unwrap());
        server.start(Arc::new(Document));
        urls
    }

    fn get(url: &str) -> Option<String> {
        let (host, token) = url.strip_prefix("http://")?.split_once('/')?;
        let mut stream = TcpStream::connect(host).ok()?;
        write!(stream, "GET /{token} HTTP/1.1\r\nHost: {host}\r\n\r\n").ok()?;
        let mut response = String::new();
        stream.read_to_string(&mut response).ok()?;
        Some(response)
    }

    /// どの受け口に届いたかを返す
    struct Where;

    impl Site for Where {
        fn respond(&self, request: Request) -> std::result::Result<Response, Response> {
            let place = match (request.from_lan, request.from_registered_lan) {
                (false, false) => "local",
                (true, false) => "lan",
                (true, true) => "registered-lan",
                (false, true) => "impossible",
            };
            Ok(Response::html(place.to_string()))
        }

        fn lan_closed(&self, _: &str) {}
    }

    fn body_of(url: &str) -> String {
        let response = get(url).unwrap();
        response
            .split("\r\n\r\n")
            .nth(1)
            .unwrap_or_default()
            .to_string()
    }

    #[test]
    fn requests_know_whether_the_lan_was_opened_for_a_registered_network() {
        for (registered, expected) in [(true, "registered-lan"), (false, "lan")] {
            let server = Server::bind_with_local_lan(registered).unwrap();
            assert_eq!(server.lan_is_registered(), registered);
            let (local, lan) = (server.url(), server.lan_url().unwrap());
            server.start(Arc::new(Where));
            assert_eq!(body_of(&local), "local");
            assert_eq!(body_of(&lan), expected);
        }
        assert!(!Server::bind().unwrap().lan_is_registered());
    }

    #[test]
    fn lan_admits_only_the_first_device() {
        let own = Ipv4Addr::new(192, 168, 0, 80);
        let phone = IpAddr::from([192, 168, 0, 5]);
        let other = IpAddr::from([192, 168, 0, 6]);
        let guard = LanGuard::new(own, None, || true);
        assert!(guard.admits(own.into()));
        assert!(guard.admits(phone));
        assert!(!guard.admits(other));
        assert!(guard.admits(phone));
        assert!(guard.admits(own.into()));
    }

    #[test]
    fn lan_closes_when_the_network_changes_but_local_keeps_serving() {
        let same = Arc::new(AtomicBool::new(true));
        let (local, lan) = start(LanGuard::new(Ipv4Addr::LOCALHOST, None, {
            let same = Arc::clone(&same);
            move || same.load(Ordering::SeqCst)
        }));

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
    fn lan_closes_at_the_time_limit_but_local_keeps_serving() {
        let limit = Some(Duration::from_millis(500));
        let (local, lan) = start(LanGuard::new(Ipv4Addr::LOCALHOST, limit, || true));
        assert!(get(&lan).unwrap().contains("文書"));
        thread::sleep(Duration::from_millis(600));
        assert!(!get(&lan).unwrap_or_default().contains("文書"));
        assert!(get(&local).unwrap().contains("文書"));
    }
}

//! 回答を待っている aizu の台帳。`aizu list` と `aizu show` が読む
//!
//! 1件を1ファイルにし、待っているプロセスだけが書き換える。生きているかは、待っている間
//! ずっと持つロックで判断する。強制終了でも OS が外すので、番号の再利用に惑わされない。
//! 本文と回答の中身は保存しない。

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::page::{self, Choice};
use crate::question::Question;
use crate::server;
use crate::t;
use crate::trust;
use crate::wait::{Event, Status};

/// 終わったものを一覧に残す時間
const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// まだ画面を開いていない
    Unopened,
    /// 開いたが、まだ送っていない
    Opened,
    Answered,
    Dismissed,
    Timeout,
    /// 回答の前に aizu が終了した
    Lost,
}

impl State {
    fn is_waiting(self) -> bool {
        matches!(self, State::Unopened | State::Opened)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Asked {
    id: String,
    title: String,
    /// 画面で答えを入れたか。何を答えたかは、送られるまで誰にも見せない
    answered: bool,
}

/// 台帳の1件。新しい版が項目を足しても読めるよう、知らない項目は無視する
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Record {
    id: String,
    title: String,
    state: State,
    file: PathBuf,
    project: String,
    branch: Option<String>,
    /// 起動した Claude Code のセッション
    session: Option<String>,
    /// UNIX 時刻（ミリ秒）
    started_at: u64,
    ended_at: Option<u64>,
    choices: Vec<Choice>,
    questions: Vec<Asked>,
    url: Option<String>,
    lan_url: Option<String>,
}

/// 台帳に載せる内容のうち、起動した側が知っているもの
pub struct NewEntry<'a> {
    pub file: &'a Path,
    pub markdown: &'a str,
    /// 文書を読む直前の時刻。これより後の変更は、画面に出ていない
    pub read_at: SystemTime,
    pub choices: &'a [Choice],
    pub questions: &'a [Question],
    pub url: String,
    pub lan_url: Option<String>,
}

/// 待っている間、台帳の1件を書き換える権利
pub struct Entry {
    path: PathBuf,
    record: Mutex<Record>,
    /// 閉じるとロックが外れ、終わったと見なされる
    _lock: File,
}

impl Entry {
    pub fn register(new: NewEntry) -> Result<Self> {
        Self::register_in(&directory()?, new)
    }

    fn register_in(directory: &Path, new: NewEntry) -> Result<Self> {
        create_private_directory(directory).with_context(|| cannot_write(directory))?;
        // 途切れた問いを出し直したら、古いほうは一覧から外す
        for record in read_all(directory)? {
            if record.state == State::Lost && record.file == new.file {
                remove(directory, &record.id);
            }
        }

        let id = server::random_hex()?[..8].to_string();
        let lock = private_file()
            .create_new(true)
            .open(lock_path(directory, &id))
            .with_context(|| cannot_write(directory))?;
        lock.try_lock().with_context(|| cannot_write(directory))?;

        let cwd = std::env::current_dir().unwrap_or_default();
        let (project, branch) = workspace(&cwd);
        let entry = Self {
            path: record_path(directory, &id),
            record: Mutex::new(Record {
                id,
                title: title(new.markdown).unwrap_or_else(|| printable(page::file_name(new.file))),
                state: State::Unopened,
                file: new.file.to_path_buf(),
                project: printable(&project),
                branch,
                session: current_session(),
                started_at: millis(new.read_at),
                ended_at: None,
                choices: new.choices.to_vec(),
                questions: new
                    .questions
                    .iter()
                    .map(|question| Asked {
                        id: question.id.clone(),
                        title: printable(&question.title),
                        answered: false,
                    })
                    .collect(),
                url: Some(new.url),
                lan_url: new.lan_url,
            }),
            _lock: lock,
        };
        entry.update(|_| {})?;
        Ok(entry)
    }

    /// 画面で起きたことを書く。書けなくても回答待ちは続ける
    pub fn on_event(&self, event: Event) {
        let _ = self.update(|record| match event {
            Event::Progress { answered } => {
                record.state = State::Opened;
                for question in &mut record.questions {
                    question.answered = answered.contains(&question.id);
                }
            }
            Event::LanClosed => record.lan_url = None,
        });
    }

    /// 結果を渡し終えたら書く。結果が標準出力の最後の行になるよう、失敗しても何も出さない
    pub fn finish(&self, status: Status) {
        let _ = self.update(|record| {
            record.state = match status {
                Status::Answered => State::Answered,
                Status::Dismissed => State::Dismissed,
                Status::Timeout => State::Timeout,
            };
            if status == Status::Answered {
                record.questions.iter_mut().for_each(|q| q.answered = true);
            }
            end(record);
        });
    }

    fn update(&self, change: impl FnOnce(&mut Record)) -> Result<()> {
        let mut record = self.record.lock().unwrap_or_else(|e| e.into_inner());
        // 終わったあとに届いた知らせで、待っている状態に戻さない
        if record.state.is_waiting() {
            change(&mut record);
            write(&self.path, &record)?;
        }
        Ok(())
    }
}

fn end(record: &mut Record) {
    record.ended_at = Some(millis(SystemTime::now()));
    // もう開けない URL を渡さない
    record.url = None;
    record.lan_url = None;
}

/// 一覧に出す1件
#[derive(Serialize)]
struct Item {
    id: String,
    title: String,
    state: State,
    project: String,
    branch: Option<String>,
    /// この一覧を見ているのと同じセッションが出したものか
    mine: bool,
    waiting_seconds: Option<u64>,
    ended_seconds_ago: Option<u64>,
    choices: Vec<Choice>,
    questions: Vec<Asked>,
    file: PathBuf,
    url: Option<String>,
    lan_url: Option<String>,
}

impl Item {
    fn new(record: Record, session: Option<&str>) -> Self {
        let seconds_since = |at| millis(SystemTime::now()).saturating_sub(at) / 1000;
        Self {
            mine: session.is_some() && record.session.as_deref() == session,
            waiting_seconds: record
                .state
                .is_waiting()
                .then(|| seconds_since(record.started_at)),
            ended_seconds_ago: record.ended_at.map(seconds_since),
            id: record.id,
            title: record.title,
            state: record.state,
            project: record.project,
            branch: record.branch,
            choices: record.choices,
            questions: record.questions,
            file: record.file,
            url: record.url,
            lan_url: record.lan_url,
        }
    }

    fn unanswered(&self) -> usize {
        self.questions.iter().filter(|q| !q.answered).count()
    }

    fn state_label(&self) -> String {
        match self.state {
            State::Unopened => t!("未確認", "Not opened"),
            State::Opened if self.questions.is_empty() => t!("確認中", "Opened"),
            State::Opened => {
                let all = self.questions.len();
                let done = all - self.unanswered();
                t!("途中 {done}/{all}", "In progress {done}/{all}")
            }
            State::Answered => t!("返事済み", "Answered"),
            State::Dismissed => t!("回答せずに閉じた", "Closed without an answer"),
            State::Timeout => t!("時間切れ", "Timed out"),
            State::Lost => t!("途切れた", "Interrupted"),
        }
    }

    fn format(&self) -> String {
        let (label, title, id) = (self.state_label(), &self.title, &self.id);
        let mut text = format!("[{label}] {title} ({id})\n  {}", self.project);
        if let Some(branch) = &self.branch {
            text += &format!(" / {branch}");
        }
        if let Some(seconds) = self.waiting_seconds {
            let elapsed = elapsed(seconds);
            text += &t!(" / {elapsed}前から", " / waiting for {elapsed}");
        }
        if let Some(seconds) = self.ended_seconds_ago {
            let elapsed = elapsed(seconds);
            text += &t!(" / {elapsed}前に終了", " / ended {elapsed} ago");
        }
        text.push('\n');
        if self.state.is_waiting() {
            for question in &self.questions {
                let mark = if question.answered { "x" } else { " " };
                text += &format!("  - [{mark}] {}\n", question.title);
            }
        }
        for url in [&self.url, &self.lan_url].into_iter().flatten() {
            text += &format!("  {url}\n");
        }
        text
    }
}

fn elapsed(seconds: u64) -> String {
    let (minutes, hours, days) = (seconds / 60, seconds / 3600, seconds / 86400);
    match seconds {
        0..60 => t!("{seconds}秒", "{seconds}s"),
        60..3600 => t!("{minutes}分", "{minutes}m"),
        3600..86400 => t!("{hours}時間", "{hours}h"),
        _ => t!("{days}日", "{days}d"),
    }
}

#[derive(Serialize)]
struct List {
    version: u32,
    /// 人の返事を待っている件数
    remaining: usize,
    items: Vec<Item>,
}

/// `aizu list` の出力を作る
pub fn list(json: bool) -> Result<String> {
    let session = current_session();
    let items: Vec<Item> = read_all(&directory()?)?
        .into_iter()
        .map(|record| Item::new(record, session.as_deref()))
        .collect();
    let remaining = items.iter().filter(|i| i.state.is_waiting()).count();
    if json {
        let list = List {
            version: 1,
            remaining,
            items,
        };
        return Ok(serde_json::to_string(&list)? + "\n");
    }

    let questions: usize = items
        .iter()
        .filter(|item| item.state.is_waiting())
        .map(Item::unanswered)
        .sum();
    let mut text = match (remaining, questions) {
        (0, _) => t!("残っているものはありません", "Nothing is waiting for you"),
        (_, 0) => t!("残り {remaining}件", "{remaining} waiting"),
        _ => t!(
            "残り {remaining}件（答えていない問い {questions}つ）",
            "{remaining} waiting ({questions} unanswered questions)"
        ),
    };
    text.push('\n');
    for item in &items {
        text += &format!("\n{}", item.format());
    }
    Ok(text)
}

/// 一覧ページに渡す1件。見ている端末で開ける URL だけを持たせる
#[derive(Serialize)]
pub(crate) struct BoardItem {
    id: String,
    title: String,
    state: State,
    project: String,
    branch: Option<String>,
    /// 依頼された（待ち始めた）のが何秒前か。端末の時計がずれていても並びと時刻を出せるよう、経過で渡す
    started_seconds_ago: u64,
    waiting_seconds: Option<u64>,
    ended_seconds_ago: Option<u64>,
    choices: Vec<Choice>,
    questions: Vec<Asked>,
    href: Option<String>,
}

pub(crate) fn board_items(directory: &Path, from_lan: bool) -> Result<Vec<BoardItem>> {
    let items = read_all(directory)?.into_iter().map(|record| {
        let started_seconds_ago =
            millis(SystemTime::now()).saturating_sub(record.started_at) / 1000;
        let item = Item::new(record, None);
        BoardItem {
            id: item.id,
            title: item.title,
            state: item.state,
            project: item.project,
            branch: item.branch,
            started_seconds_ago,
            waiting_seconds: item.waiting_seconds,
            ended_seconds_ago: item.ended_seconds_ago,
            choices: item.choices,
            questions: item.questions,
            href: if from_lan { item.lan_url } else { item.url },
        }
    });
    Ok(items.collect())
}

/// 終わったものを一覧から外す。待っているものは外せない
pub(crate) fn remove_ended(directory: &Path, id: &str) -> bool {
    let ended = read_all(directory).is_ok_and(|records| {
        let mut ended = records.iter().filter(|record| !record.state.is_waiting());
        ended.any(|record| record.id == id)
    });
    if ended {
        remove(directory, id);
    }
    ended
}

#[derive(Serialize)]
struct Detail {
    version: u32,
    #[serde(flatten)]
    item: Item,
    /// 画面に出したあとで文書が変わったか。消えていて読めなければ null
    document_changed: Option<bool>,
    markdown: Option<String>,
}

/// `aizu show` の出力を作る
pub fn show(id: &str, json: bool) -> Result<String> {
    let records = read_all(&directory()?)?;
    let Some(record) = records.into_iter().find(|record| record.id == id) else {
        bail!(t!(
            "{id} は台帳にありません。aizu list で ID を確かめてください",
            "{id} is not in the ledger. Run aizu list to see the IDs"
        ));
    };
    let markdown = fs::read_to_string(&record.file).ok();
    let modified = fs::metadata(&record.file).and_then(|m| m.modified()).ok();
    let detail = Detail {
        version: 1,
        document_changed: markdown
            .as_ref()
            .and(modified)
            .map(|modified| millis(modified) > record.started_at),
        markdown,
        item: Item::new(record, current_session().as_deref()),
    };
    if json {
        return Ok(serde_json::to_string(&detail)? + "\n");
    }

    let mut text = detail.item.format();
    for Choice { id, label } in &detail.item.choices {
        text += &format!("  {label} ({id})\n");
    }
    text += &format!("  {}\n", detail.item.file.display());
    if detail.document_changed == Some(true) {
        text += &t!(
            "  注意: 画面に出したあとで文書が変わっています\n",
            "  Note: the document has changed since it was opened\n"
        );
    }
    match &detail.markdown {
        Some(markdown) => text += &format!("\n---\n\n{}\n", markdown.trim_end()),
        None => text += &t!("  文書を読めません\n", "  Could not read the document\n"),
    }
    Ok(text)
}

/// 残っているものを古い順、続けて途切れたもの、終わったものを新しい順に返す。
/// 途切れたものに印を付け、古いものを消すのもここで行う
fn read_all(directory: &Path) -> Result<Vec<Record>> {
    let context = || {
        let directory = directory.display();
        t!(
            "台帳を読めません: {directory}",
            "Could not read the ledger: {directory}"
        )
    };
    let files = match fs::read_dir(directory) {
        Ok(files) => files,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(context),
    };
    let mut records = Vec::new();
    for file in files {
        let path = file.with_context(context)?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
            && let Some(record) = read(directory, &path)
        {
            records.push(record);
        }
    }
    records.sort_by_key(|record| match record.state {
        State::Unopened | State::Opened => (0, record.started_at),
        State::Lost => (1, u64::MAX - record.ended_at.unwrap_or(0)),
        _ => (2, u64::MAX - record.ended_at.unwrap_or(0)),
    });
    Ok(records)
}

/// 壊れた1件のために、ほかの件まで見えなくしない
fn read(directory: &Path, path: &Path) -> Option<Record> {
    let id = path.file_stem()?.to_str()?;
    // 読む側どうしで「生きている」と見まちがえないよう、共有ロックで確かめる。
    // 取れたら相手は終わっているので、このあと読む内容はもう変わらない
    let lock = File::open(lock_path(directory, id)).ok();
    let ended = lock
        .as_ref()
        .is_none_or(|lock| lock.try_lock_shared().is_ok());
    let mut record: Record = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    if ended && record.state.is_waiting() {
        record.state = State::Lost;
        end(&mut record);
        let _ = write(path, &record);
    }
    let expired = record.ended_at.is_some_and(|at| {
        millis(SystemTime::now()).saturating_sub(at) > RETENTION.as_millis() as u64
    });
    if expired {
        remove(directory, id);
        return None;
    }
    Some(record)
}

fn remove(directory: &Path, id: &str) {
    let _ = fs::remove_file(record_path(directory, id));
    let _ = fs::remove_file(lock_path(directory, id));
}

/// 読む側に書きかけを見せないよう、別名で書いてから置き換える
fn write(path: &Path, record: &Record) -> Result<()> {
    let temporary = path.with_extension("tmp");
    let context = || cannot_write(path);
    let mut file = private_file()
        .create(true)
        .truncate(true)
        .open(&temporary)
        .with_context(context)?;
    file.write_all(serde_json::to_string(record)?.as_bytes())
        .with_context(context)?;
    fs::rename(&temporary, path).with_context(context)
}

fn cannot_write(path: &Path) -> String {
    let path = path.display();
    t!("{path} に書けません", "Could not write to {path}")
}

pub(crate) fn directory() -> Result<PathBuf> {
    let base = trust::base_directory("XDG_STATE_HOME", ".local/state").with_context(|| {
        t!(
            "台帳の置き場所が分かりません。HOME を設定してください",
            "No place for the ledger. Set HOME"
        )
    })?;
    Ok(base.join("aizu/waits"))
}

fn record_path(directory: &Path, id: &str) -> PathBuf {
    directory.join(format!("{id}.json"))
}

fn lock_path(directory: &Path, id: &str) -> PathBuf {
    directory.join(format!("{id}.lock"))
}

/// URL を含むので、ほかのユーザーには読ませない
fn create_private_directory(path: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

fn private_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

fn current_session() -> Option<String> {
    std::env::var("CLAUDE_CODE_SESSION_ID")
        .ok()
        .filter(|session| !session.is_empty())
}

/// 作業フォルダーの名前とブランチ。worktree では、フォルダー名でなく元のリポジトリの名前を使う
fn workspace(cwd: &Path) -> (String, Option<String>) {
    let name = |path: &Path| Some(path.file_name()?.to_string_lossy().into_owned());
    let common = git(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    let project = common
        .map(PathBuf::from)
        .filter(|path| path.ends_with(".git"))
        .and_then(|path| name(path.parent()?))
        .or_else(|| name(cwd))
        .unwrap_or_default();
    (
        project,
        git(cwd, &["symbolic-ref", "--short", "-q", "HEAD"]),
    )
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let text = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// 文書の最初の見出し
fn title(markdown: &str) -> Option<String> {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
    let mut title = None::<String>;
    for event in Parser::new_ext(markdown, Options::all()) {
        match event {
            Event::Start(Tag::Heading { .. }) => title = Some(String::new()),
            Event::End(TagEnd::Heading(_)) => break,
            Event::Text(text) | Event::Code(text) => {
                if let Some(title) = title.as_mut() {
                    title.push_str(&text);
                }
            }
            _ => {}
        }
    }
    title
        .map(|title| printable(&title))
        .filter(|title| !title.is_empty())
}

/// 文書の文字で端末を操作されないよう、制御文字を除く
fn printable(text: &str) -> String {
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    text.trim().to_string()
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("aizu-ledger-{name}-{}", std::process::id());
            Self(std::env::temp_dir().join(name))
        }

        fn register(&self, file: &str) -> Entry {
            let new = NewEntry {
                file: Path::new(file),
                markdown: "# 題\u{1b}[31m `code`\n\n## 次",
                read_at: SystemTime::now(),
                choices: &[],
                questions: &[],
                url: "http://127.0.0.1:1/token".to_string(),
                lan_url: Some("http://192.168.0.2:1/token".to_string()),
            };
            Entry::register_in(&self.0, new).unwrap()
        }

        fn states(&self) -> Vec<State> {
            let records = read_all(&self.0).unwrap();
            records.iter().map(|record| record.state).collect()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn title_is_the_first_heading_without_control_characters() {
        assert_eq!(
            title("本文\n\n## 題\u{1b}[31m `code`\n\n# 次").unwrap(),
            "題[31m code"
        );
        assert_eq!(title("本文だけ"), None);
    }

    #[test]
    fn interrupted_entries_are_lost_until_the_same_file_is_asked_again() {
        let folder = Folder::new("lost");
        let first = folder.register("/a.md");
        let other = folder.register("/b.md");
        assert_eq!(folder.states(), [State::Unopened, State::Unopened]);
        drop(first);
        drop(other);
        let records = read_all(&folder.0).unwrap();
        assert!(
            records
                .iter()
                .all(|r| r.state == State::Lost && r.url.is_none())
        );

        let _again = folder.register("/a.md");
        assert_eq!(folder.states(), [State::Unopened, State::Lost]);
        // 待っているものは、同じ文書でも消さない
        let _twice = folder.register("/a.md");
        assert_eq!(folder.states().len(), 3);
    }

    #[test]
    fn finished_entries_do_not_go_back_to_waiting_and_expire() {
        let folder = Folder::new("finished");
        let entry = folder.register("/a.md");
        entry.on_event(Event::LanClosed);
        assert_eq!(read_all(&folder.0).unwrap()[0].lan_url, None);
        entry.finish(Status::Answered);
        entry.on_event(Event::Progress { answered: vec![] });
        assert_eq!(folder.states(), [State::Answered]);

        let path = entry.path.clone();
        let mut record = entry.record.lock().unwrap().clone();
        drop(entry);
        assert_eq!(folder.states(), [State::Answered]);
        record.ended_at = Some(millis(SystemTime::now() - RETENTION) - 1000);
        write(&path, &record).unwrap();
        assert_eq!(folder.states(), []);
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);
    }

    #[test]
    fn the_board_gets_only_the_url_its_device_can_open() {
        let folder = Folder::new("board");
        let entry = folder.register("/a.md");
        let href = |from_lan| {
            let mut items = board_items(&folder.0, from_lan).unwrap();
            items.remove(0).href
        };
        assert_eq!(href(false).unwrap(), "http://127.0.0.1:1/token");
        assert_eq!(href(true).unwrap(), "http://192.168.0.2:1/token");
        entry.on_event(Event::LanClosed);
        assert_eq!(href(true), None);
    }

    #[test]
    fn a_broken_file_does_not_hide_the_others() {
        let folder = Folder::new("broken");
        let _entry = folder.register("/a.md");
        fs::write(folder.0.join("broken.json"), "{").unwrap();
        assert_eq!(folder.states(), [State::Unopened]);
    }

    #[cfg(unix)]
    #[test]
    fn files_are_readable_only_by_the_owner() {
        use std::os::unix::fs::PermissionsExt;
        let folder = Folder::new("private");
        let entry = folder.register("/a.md");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder.0), 0o700);
        assert_eq!(mode(&entry.path), 0o600);
    }
}

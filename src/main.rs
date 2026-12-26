use std::ffi::OsStr;
use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

use aizu::board;
use aizu::lang::{self, Lang};
use aizu::ledger::{self, Entry, NewEntry};
use aizu::network::Lan;
use aizu::page::{self, Choice, WaitPage};
use aizu::question::{self, Question};
use aizu::server::Server;
use aizu::t;
use aizu::trust;
use aizu::wait::{self, Outcome, Status};
use anyhow::{Context, Result};
use clap::error::ErrorKind;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "aizu",
    about = "Review Markdown in your browser, and signal your AI agent to continue",
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true,
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<TopCommand>,

    /// Markdown file to review
    #[arg(required = true)]
    file: Option<PathBuf>,

    /// Where to write the HTML (default: the temporary directory)
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Do not open the browser
    #[arg(long)]
    no_open: bool,

    /// Wait for an answer in the browser, then print it to stdout
    #[arg(long, conflicts_with = "output")]
    wait: bool,

    /// Choice to offer; repeatable (default: "Approve" and "Request changes")
    #[arg(long = "choice", value_name = "ID=LABEL", requires = "wait", value_parser = wait::parse_choice)]
    choices: Vec<Choice>,

    /// Print the result as one line of JSON
    #[arg(long, requires = "wait")]
    json: bool,

    /// How long to wait, such as 90s, 30m or 2h (default: no limit, or 30m with --lan)
    #[arg(long, value_name = "DURATION", requires = "wait", value_parser = wait::parse_timeout)]
    timeout: Option<Duration>,

    /// Let other devices on the same network answer too; not encrypted
    #[arg(
        long,
        value_name = "IP",
        requires = "wait",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "",
        value_parser = wait::parse_lan
    )]
    lan: Option<Ipv4Addr>,

    /// Accept answers only from this computer, even on a trusted network
    #[arg(long, requires = "wait", conflicts_with = "lan")]
    no_lan: bool,

    /// Language of the page and messages (default: from AIZU_LANG or your locale)
    #[arg(long, global = true, value_enum)]
    lang: Option<Lang>,
}

fn command(lang: Lang) -> clap::Command {
    let command = Cli::command();
    if lang == Lang::En {
        return command;
    }
    command
        .about("マークダウンをブラウザで読み、AI エージェントに合図を返すツール")
        .mut_arg("file", |a| a.help("対象のマークダウンファイル"))
        .mut_arg("output", |a| a.help("出力先（省略時は /tmp に出力）"))
        .mut_arg("no_open", |a| a.help("ブラウザを自動で開かない"))
        .mut_arg("wait", |a| {
            a.help("ブラウザで回答されるまで待ち、結果を標準出力に出す")
        })
        .mut_arg("json", |a| a.help("結果を1行のJSONで出す"))
        .mut_arg("lan", |a| {
            a.help("同じネットワークの端末からも回答できるようにする。通信は暗号化されない")
        })
        .mut_arg("no_lan", |a| {
            a.help("登録したネットワークでも、この PC からだけ回答できるようにする")
        })
        .mut_arg("choices", |a| {
            a.value_name("ID=ラベル")
                .help("回答の選択肢（複数指定可。省略時は「承認する」「修正を依頼する」）")
        })
        .mut_arg("timeout", |a| {
            a.value_name("時間")
                .help("待つ時間の上限（例: 90s、30m、2h。省略時は無期限、--lan では30m）")
        })
        .mut_arg("lang", |a| {
            a.help("画面とメッセージの言語（省略時は AIZU_LANG かシステムの設定に従う）")
        })
        .mut_subcommand("list", |list| {
            list.about("回答を待っているものと、24時間以内に終わったものを一覧にする")
                .mut_arg("json", |a| a.help("1行の JSON で出す"))
        })
        .mut_subcommand("board", |board| {
            board
                .about("一覧をブラウザで表示する。Ctrl-C で止めるまで動く")
                .mut_arg("no_open", |a| a.help("ブラウザを自動で開かない"))
                .mut_arg("no_lan", |a| {
                    a.help("登録したネットワークでも、この PC にだけ表示する")
                })
        })
        .mut_subcommand("show", |show| {
            show.about("一覧の1件を、文書と一緒に表示する")
                .mut_arg("id", |a| a.help("aizu list に出る ID"))
                .mut_arg("json", |a| a.help("1行の JSON で出す"))
        })
        .mut_subcommand("lan", |lan| {
            lan.about("--wait のときに自動で LAN に公開するネットワークを管理する")
                .mut_subcommand("trust", |c| c.about("現在のネットワークを登録する"))
                .mut_subcommand("status", |c| {
                    c.about("現在のネットワークが登録済みかを表示する")
                })
                .mut_subcommand("forget", |c| {
                    c.about("現在のネットワークの登録を解除する")
                        .mut_arg("all", |a| a.help("すべての登録を解除する"))
                })
        })
}

/// ヘルプや引数の誤りも同じ言語で出すため、clap が読む前に `--lang` を探す
fn lang_flag() -> Option<String> {
    let mut args = std::env::args_os()
        .skip(1)
        .take_while(|arg| arg != "--")
        .map(|arg| arg.to_string_lossy().into_owned());
    while let Some(arg) = args.next() {
        if arg == "--lang" {
            return args.next();
        }
        if let Some(value) = arg.strip_prefix("--lang=") {
            return Some(value.to_string());
        }
    }
    None
}

#[derive(Subcommand)]
enum TopCommand {
    /// Manage the networks where --wait also opens to the LAN
    #[command(subcommand)]
    Lan(LanCommand),
    /// List what is waiting for your answer, and what ended in the last 24 hours
    List {
        /// Print one line of JSON
        #[arg(long)]
        json: bool,
    },
    /// Show the list in the browser, until you stop it with Ctrl-C
    Board {
        /// Do not open the browser
        #[arg(long)]
        no_open: bool,
        /// Show the list only on this computer, even on a trusted network
        #[arg(long)]
        no_lan: bool,
    },
    /// Show one item from the list, with its document
    Show {
        /// ID shown by `aizu list`
        id: String,
        /// Print one line of JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum LanCommand {
    /// Trust the current network
    Trust,
    /// Show whether the current network is trusted
    Status,
    /// Forget the current network
    Forget {
        /// Forget every trusted network
        #[arg(long)]
        all: bool,
    },
}

fn main() -> Result<ExitCode> {
    lang::init(lang_flag().as_deref());
    let matches = command(lang::current()).get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    match cli.command {
        Some(TopCommand::Lan(command)) => return manage_lan(command),
        Some(TopCommand::List { json }) => return print(&ledger::list(json)?),
        Some(TopCommand::Board { no_open, no_lan }) => return show_board(no_open, no_lan),
        Some(TopCommand::Show { id, json }) => return print(&ledger::show(&id, json)?),
        None => {}
    }
    if let Some(id) = wait::duplicate_id(&cli.choices) {
        command(lang::current())
            .error(
                ErrorKind::ValueValidation,
                t!(
                    "--choice の ID が重複しています: {id}",
                    "The same --choice ID is used twice: {id}"
                ),
            )
            .exit();
    }

    let file = cli
        .file
        .as_deref()
        .with_context(|| t!("ファイルを指定してください", "Specify a file"))?;
    let file_path = file.canonicalize().with_context(|| {
        format!(
            "{}: {}",
            t!("ファイルが見つかりません", "File not found"),
            file.display()
        )
    })?;

    let read_at = SystemTime::now();
    let markdown = std::fs::read_to_string(&file_path).with_context(|| {
        format!(
            "{}: {}",
            t!(
                "ファイルの読み込みに失敗しました",
                "Could not read the file"
            ),
            file_path.display()
        )
    })?;

    let questions =
        question::parse(&markdown).with_context(|| format!("{}", file_path.display()))?;
    if !questions.is_empty() && !cli.choices.is_empty() {
        command(lang::current())
            .error(
                ErrorKind::ArgumentConflict,
                t!(
                    "問いのある文書では --choice を使えません。問いごとの選択肢は文書に書きます",
                    "--choice cannot be used with a document that has questions. Write each question's options in the document"
                ),
            )
            .exit();
    }

    if cli.wait {
        return wait_for_answer(cli, &file_path, &markdown, read_at, questions);
    }

    let html = page::build_html(&file_path, &markdown, &questions, None)?;
    let output_path = resolve_output_path(&cli.output, page::file_name(&file_path))?;
    std::fs::write(&output_path, &html).with_context(|| {
        format!(
            "{}: {}",
            t!("HTMLの書き込みに失敗しました", "Could not write the HTML"),
            output_path.display()
        )
    })?;

    eprintln!(
        "{}: {}",
        t!("生成しました", "Created"),
        output_path.display()
    );

    if !cli.no_open {
        browser_command(output_path.as_os_str())
            .spawn()
            .with_context(|| t!("ブラウザを開けませんでした", "Could not open the browser"))?;
    }

    Ok(ExitCode::SUCCESS)
}

fn print(text: &str) -> Result<ExitCode> {
    std::io::stdout().write_all(text.as_bytes())?;
    Ok(ExitCode::SUCCESS)
}

fn manage_lan(command: LanCommand) -> Result<ExitCode> {
    match command {
        LanCommand::Trust => {
            if !trust::trust()? {
                return Ok(ExitCode::FAILURE);
            }
        }
        LanCommand::Status => trust::status()?,
        LanCommand::Forget { all } => trust::forget(all)?,
    }
    Ok(ExitCode::SUCCESS)
}

/// 登録したネットワークにいれば LAN にも公開する。人がその場で頼んだわけではないので、
/// 公開できなくても、手元での回答待ちは続ける
fn open_trusted_lan(server: &mut Server, limit: Option<Duration>) {
    let Some(network) = trust::current_trusted() else {
        return;
    };
    let name = network.ssid.clone().unwrap_or_default();
    match server.open_lan(Lan::trusted(network), limit) {
        Ok(()) => {
            eprintln!(
                "{}",
                t!(
                    "登録したネットワーク（{name}）なので、LAN にも公開します（止めるには --no-lan）",
                    "Also opening to the LAN, because this network ({name}) is trusted (use --no-lan to prevent this)"
                )
            )
        }
        Err(error) => eprintln!(
            "{}",
            t!(
                "LAN には公開できませんでした: {error:#}",
                "Could not open to the LAN: {error:#}"
            )
        ),
    }
}

fn print_lan_url(server: &Server) {
    if let Some(lan_url) = server.lan_url() {
        eprintln!(
            "{}",
            t!(
                "同じネットワークの端末から: {lan_url}",
                "From another device on this network: {lan_url}"
            )
        );
        eprintln!(
            "{}",
            t!(
                "注意: 通信は暗号化されません。公共の Wi-Fi では、文書と回答を盗み見られるおそれがあります",
                "Warning: the connection is not encrypted. On public Wi-Fi, others may be able to see the document and your answer"
            )
        );
    }
}

fn show_board(no_open: bool, no_lan: bool) -> Result<ExitCode> {
    let mut server = Server::bind()?;
    let url = server.url();
    eprintln!("{}: {url}", t!("一覧を表示しています", "Showing the list"));
    if !no_lan {
        open_trusted_lan(&mut server, Some(board::LAN_LIMIT));
    }
    print_lan_url(&server);
    board::start(server)?;
    if !no_open {
        open_url(url);
    }
    loop {
        thread::park();
    }
}

fn wait_for_answer(
    cli: Cli,
    file_path: &Path,
    markdown: &str,
    read_at: SystemTime,
    questions: Vec<Question>,
) -> Result<ExitCode> {
    // 問いのある文書では、問いに答えてから1つのボタンで送るので、選択肢は出さない
    let choices = if !questions.is_empty() {
        Vec::new()
    } else if cli.choices.is_empty() {
        wait::default_choices()
    } else {
        cli.choices
    };
    let mut server = Server::bind()?;
    // 標準エラー出力の最初の行は、手元用の URL のままにする
    eprintln!(
        "{}: {}",
        t!("回答を待っています", "Waiting for your signal"),
        server.url()
    );
    let mut timeout = cli.timeout;
    if let Some(ip) = cli.lan {
        server.open_lan(Lan::chosen(ip), None)?;
        timeout = timeout.or(Some(wait::LAN_DEFAULT_TIMEOUT));
    } else if !cli.no_lan {
        // 登録した場所にいるだけで待つ時間が短くならないよう、上限は付けない
        open_trusted_lan(&mut server, None);
    }
    print_lan_url(&server);
    let html = page::build_html(
        file_path,
        markdown,
        &questions,
        Some(&WaitPage {
            choices: &choices,
            nonce: server.nonce(),
            list_on_lan: server.lan_is_registered(),
        }),
    )?;

    // 台帳は一覧のためのものなので、書けなくても回答は待つ
    let entry = Entry::register(NewEntry {
        file: file_path,
        markdown,
        read_at,
        choices: &choices,
        questions: &questions,
        url: server.url(),
        lan_url: server.lan_url(),
    })
    .map_err(|error| {
        eprintln!(
            "{}",
            t!(
                "aizu list には出ません: {error:#}",
                "This will not appear in aizu list: {error:#}"
            )
        )
    })
    .ok()
    .map(Arc::new);

    if !cli.no_open {
        open_url(server.url());
    }

    let status = wait::wait(
        server,
        html,
        choices.clone(),
        questions.clone(),
        timeout,
        {
            let entry = entry.clone();
            move |event| {
                if let Some(entry) = &entry {
                    entry.on_event(event);
                }
            }
        },
        |outcome| {
            print_outcome(outcome, &choices, &questions, cli.json)?;
            if let Some(entry) = &entry {
                entry.finish(outcome.status);
            }
            Ok(())
        },
    )?;
    Ok(match status {
        Status::Answered => ExitCode::SUCCESS,
        Status::Dismissed => ExitCode::from(3),
        Status::Timeout => ExitCode::from(4),
    })
}

/// 結果を標準出力に出す。stderr と混ざって読まれても最後の行が結果になるよう、
/// JSON のときは補足を何も出さない
fn print_outcome(
    outcome: &Outcome,
    choices: &[Choice],
    questions: &[Question],
    json: bool,
) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    if json {
        writeln!(stdout, "{}", serde_json::to_string(outcome)?)?;
    } else if let Some(text) = wait::format_text(outcome, choices, questions) {
        stdout.write_all(text.as_bytes())?;
    } else {
        eprintln!("{}", t!("回答はありませんでした", "No answer was given"));
    }
    stdout
        .flush()
        .with_context(|| t!("結果を出力できませんでした", "Could not output the result"))
}

/// ブラウザを開けなくても、表示済みの URL から回答できるので待ち続ける
fn open_url(url: String) {
    thread::spawn(move || {
        let opened = browser_command(OsStr::new(&url))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !opened {
            eprintln!(
                "{}",
                t!(
                    "ブラウザを開けませんでした。上の URL を開いてください",
                    "Could not open the browser. Open the URL above"
                )
            );
        }
    });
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
    format!("aizu_{stem}.html")
}

#[cfg(target_os = "macos")]
fn browser_command(target: &OsStr) -> Command {
    let mut command = Command::new("open");
    command.arg(target);
    command
}

#[cfg(target_os = "windows")]
fn browser_command(target: &OsStr) -> Command {
    let mut command = Command::new("cmd");
    command.args([OsStr::new("/C"), OsStr::new("start"), target]);
    command
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn browser_command(target: &OsStr) -> Command {
    let mut command = Command::new("xdg-open");
    command.arg(target);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_japanese(command: &clap::Command) {
        let name = command.get_name();
        assert!(
            !command.get_about().unwrap().to_string().is_ascii(),
            "{name}"
        );
        for arg in command.get_arguments() {
            let help = arg.get_help().unwrap().to_string();
            assert!(!help.is_ascii(), "{name} {}", arg.get_id());
        }
        command.get_subcommands().for_each(assert_japanese);
    }

    #[test]
    fn every_help_text_has_a_japanese_version() {
        assert_japanese(&command(Lang::Ja));
    }
}

use std::ffi::OsStr;
use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::thread;
use std::time::Duration;

use aizu::network::Lan;
use aizu::page::{self, Choice, WaitPage};
use aizu::trust;
use aizu::wait::{self, Outcome, Server, Status};
use anyhow::{Context, Result};
use clap::error::ErrorKind;
use clap::{CommandFactory, Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "aizu",
    about = "マークダウンをHTMLで表示してコメントを付けるツール",
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true,
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<TopCommand>,

    /// 対象のマークダウンファイル
    #[arg(required = true)]
    file: Option<PathBuf>,

    /// 出力先（省略時は /tmp に出力）
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// ブラウザを自動で開かない
    #[arg(long)]
    no_open: bool,

    /// ブラウザで回答されるまで待ち、結果を標準出力に出す
    #[arg(long, conflicts_with = "output")]
    wait: bool,

    /// 回答の選択肢（複数指定可。省略時は「承認する」「修正を依頼する」）
    #[arg(long = "choice", value_name = "ID=ラベル", requires = "wait", value_parser = wait::parse_choice)]
    choices: Vec<Choice>,

    /// 結果を1行のJSONで出す
    #[arg(long, requires = "wait")]
    json: bool,

    /// 待つ時間の上限（例: 90s、30m、2h。省略時は無期限、--lan では30m）
    #[arg(long, value_name = "時間", requires = "wait", value_parser = wait::parse_timeout)]
    timeout: Option<Duration>,

    /// 同じネットワークの端末からも回答できるようにする。通信は暗号化されない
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

    /// 登録したネットワークでも、この PC からだけ回答できるようにする
    #[arg(long, requires = "wait", conflicts_with = "lan")]
    no_lan: bool,
}

#[derive(Subcommand)]
enum TopCommand {
    /// --wait のときに自動で LAN に公開するネットワークを管理する
    #[command(subcommand)]
    Lan(LanCommand),
}

#[derive(Subcommand)]
enum LanCommand {
    /// 現在のネットワークを登録する
    Trust,
    /// 現在のネットワークが登録済みかを表示する
    Status,
    /// 現在のネットワークの登録を解除する
    Forget {
        /// すべての登録を解除する
        #[arg(long)]
        all: bool,
    },
}

fn main() -> Result<ExitCode> {
    let cli = Cli::parse();
    if let Some(TopCommand::Lan(command)) = cli.command {
        return manage_lan(command);
    }
    if let Some(id) = wait::duplicate_id(&cli.choices) {
        Cli::command()
            .error(
                ErrorKind::ValueValidation,
                format!("--choice の ID が重複しています: {id}"),
            )
            .exit();
    }

    let file = cli.file.as_deref().context("ファイルを指定してください")?;
    let file_path = file
        .canonicalize()
        .with_context(|| format!("ファイルが見つかりません: {}", file.display()))?;

    let markdown = std::fs::read_to_string(&file_path)
        .with_context(|| format!("ファイルの読み込みに失敗しました: {}", file_path.display()))?;

    if cli.wait {
        return wait_for_answer(cli, &file_path, &markdown);
    }

    let html = page::build_html(&file_path, &markdown, None)?;
    let output_path = resolve_output_path(&cli.output, page::file_name(&file_path))?;
    std::fs::write(&output_path, &html)
        .with_context(|| format!("HTMLの書き込みに失敗しました: {}", output_path.display()))?;

    eprintln!("生成しました: {}", output_path.display());

    if !cli.no_open {
        browser_command(output_path.as_os_str())
            .spawn()
            .context("ブラウザを開けませんでした")?;
    }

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
fn open_trusted_lan(server: &mut Server) {
    let Some(network) = trust::current_trusted() else {
        return;
    };
    let name = network.ssid.clone().unwrap_or_default();
    match server.open_lan(Lan::trusted(network)) {
        Ok(()) => {
            eprintln!(
                "登録したネットワーク（{name}）なので、LAN にも公開します（止めるには --no-lan）"
            )
        }
        Err(error) => eprintln!("LAN には公開できませんでした: {error:#}"),
    }
}

fn wait_for_answer(cli: Cli, file_path: &Path, markdown: &str) -> Result<ExitCode> {
    let choices = if cli.choices.is_empty() {
        wait::default_choices()
    } else {
        cli.choices
    };
    let mut server = Server::bind()?;
    // 標準エラー出力の最初の行は、手元用の URL のままにする
    eprintln!("回答を待っています: {}", server.url());
    let mut timeout = cli.timeout;
    if let Some(ip) = cli.lan {
        server.open_lan(Lan::chosen(ip))?;
        timeout = timeout.or(Some(wait::LAN_DEFAULT_TIMEOUT));
    } else if !cli.no_lan {
        // 登録した場所にいるだけで待つ時間が短くならないよう、上限は付けない
        open_trusted_lan(&mut server);
    }
    if let Some(lan_url) = server.lan_url() {
        eprintln!("同じネットワークの端末から: {lan_url}");
        eprintln!(
            "注意: 通信は暗号化されません。公共の Wi-Fi では、文書と回答を盗み見られるおそれがあります"
        );
    }
    let html = page::build_html(
        file_path,
        markdown,
        Some(&WaitPage {
            choices: &choices,
            nonce: server.nonce(),
        }),
    )?;

    if !cli.no_open {
        open_url(server.url());
    }

    let status = server.wait(html, choices.clone(), timeout, |outcome| {
        print_outcome(outcome, &choices, cli.json)
    })?;
    Ok(match status {
        Status::Answered => ExitCode::SUCCESS,
        Status::Dismissed => ExitCode::from(3),
        Status::Timeout => ExitCode::from(4),
    })
}

/// 結果を標準出力に出す。stderr と混ざって読まれても最後の行が結果になるよう、
/// JSON のときは補足を何も出さない
fn print_outcome(outcome: &Outcome, choices: &[Choice], json: bool) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    if json {
        writeln!(stdout, "{}", serde_json::to_string(outcome)?)?;
    } else if let Some(text) = wait::format_text(outcome, choices) {
        stdout.write_all(text.as_bytes())?;
    } else {
        eprintln!("回答はありませんでした");
    }
    stdout.flush().context("結果を出力できませんでした")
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
            eprintln!("ブラウザを開けませんでした。上の URL を開いてください");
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

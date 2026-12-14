//! 画面と CLI に出す言葉の言語

use std::sync::OnceLock;

use clap::ValueEnum;

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
pub enum Lang {
    En,
    Ja,
}

static CURRENT: OnceLock<Lang> = OnceLock::new();

/// 起動時に一度だけ決める。`flag` は `--lang` の値
pub fn init(flag: Option<&str>) {
    let _ = CURRENT.set(detect(flag));
}

pub fn current() -> Lang {
    CURRENT.get().copied().unwrap_or(Lang::En)
}

fn detect(flag: Option<&str>) -> Lang {
    let variables = ["AIZU_LANG", "LC_ALL", "LC_MESSAGES", "LANG"];
    flag.map(str::to_string)
        .into_iter()
        .chain(variables.iter().filter_map(|name| std::env::var(name).ok()))
        .find(|value| !value.is_empty())
        // アプリから起動されたエージェントの環境には LANG がないことがある
        .or_else(system_locale)
        .map_or(Lang::En, |value| parse(&value))
}

/// `ja` `ja_JP.UTF-8` `ja-JP` を日本語とし、ほかはすべて英語にする
fn parse(value: &str) -> Lang {
    let language = value.split(['_', '-', '.']).next().unwrap_or("");
    if language.eq_ignore_ascii_case("ja") {
        Lang::Ja
    } else {
        Lang::En
    }
}

#[cfg(target_os = "macos")]
fn system_locale() -> Option<String> {
    let output = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleLocale"])
        .output()
        .ok()?;
    let locale = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!locale.is_empty()).then_some(locale)
}

#[cfg(not(target_os = "macos"))]
fn system_locale() -> Option<String> {
    None
}

/// 日本語と英語を並べて書き、今の言語のほうを `format!` する
#[macro_export]
macro_rules! t {
    ($ja:literal, $en:literal $(,)?) => {
        match $crate::lang::current() {
            $crate::lang::Lang::Ja => format!($ja),
            $crate::lang::Lang::En => format!($en),
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_japanese_locales_are_japanese() {
        for value in ["ja", "ja_JP.UTF-8", "ja-JP", "JA"] {
            assert_eq!(parse(value), Lang::Ja, "{value}");
        }
        for value in ["en_US.UTF-8", "C", "C.UTF-8", "POSIX", "fr_FR", "jam", ""] {
            assert_eq!(parse(value), Lang::En, "{value}");
        }
    }
}

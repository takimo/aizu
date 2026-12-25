//! LAN に自動で公開してよいネットワークの登録

use std::fs;
use std::io::{ErrorKind, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::network::{self, Network};
use crate::t;

/// 登録したネットワーク。IP アドレスは割り当てのたびに変わりうるので覚えない
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Trusted {
    ssid: String,
    router_mac: String,
}

impl Trusted {
    /// 登録できるのは、ルーターと名前が分かり、パスワードのある Wi-Fi だけ
    fn from_network(network: &Network) -> std::result::Result<Self, String> {
        let Some(ssid) = &network.ssid else {
            return Err(t!(
                "Wi-Fi 名を確認できません",
                "the Wi-Fi name is not available"
            ));
        };
        if !network.encrypted {
            return Err(t!(
                "暗号化されていない Wi-Fi です",
                "the Wi-Fi is not encrypted"
            ));
        }
        if !network.ip.is_private() {
            return Err(t!(
                "プライベートアドレスではありません",
                "the IP address is not private"
            ));
        }
        Ok(Self {
            ssid: ssid.clone(),
            router_mac: network.router_mac.clone(),
        })
    }
}

/// いまのネットワークが登録済みなら返す。少しでも確認できなければ None にする
pub fn current_trusted() -> Option<Network> {
    let trusted = match load(&config_path()?) {
        Ok(trusted) => trusted,
        Err(error) => {
            eprintln!(
                "{}",
                t!(
                    "登録したネットワークを読めないため、LAN には公開しません: {error:#}",
                    "Not opening to the LAN, because the trusted networks could not be read: {error:#}"
                )
            );
            return None;
        }
    };
    // 登録していない人の起動では、ネットワークを調べない
    if trusted.is_empty() {
        return None;
    }
    network::current().filter(|network| is_trusted(network, &trusted))
}

fn is_trusted(network: &Network, trusted: &[Trusted]) -> bool {
    Trusted::from_network(network).is_ok_and(|current| trusted.contains(&current))
}

/// 人が端末で確認したときだけ登録する。登録したら true を返す
pub fn trust() -> Result<bool> {
    let path = require_config_path()?;
    let mut trusted = load(&path)?;
    let current = require_current()?;
    if trusted.contains(&current) {
        println!(
            "{}: {}",
            t!("登録済みです", "Already trusted"),
            current.ssid
        );
        return Ok(true);
    }
    // エージェントやスクリプトが、人の知らないうちに登録するのを防ぐ
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!(t!(
            "登録には確認が必要です。ターミナルで直接実行してください",
            "Trusting a network needs your confirmation. Run this directly in a terminal"
        ));
    }

    println!(
        "{}: {}",
        t!("現在のネットワーク", "Current network"),
        current.ssid
    );
    println!(
        "{}",
        t!(
            "ここでは --wait を付けて起動するたびに、同じネットワークの端末からも\n回答できるようになります。通信は暗号化されません。",
            "Every time you run aizu with --wait here, other devices on this network\nwill also be able to answer. The connection is not encrypted."
        )
    );
    print!(
        "{} [y/N] ",
        t!(
            "自宅など、使う人を信頼できるネットワークですか？ 登録する場合は y",
            "Do you trust everyone on this network, such as at home?"
        )
    );
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        println!("{}", t!("登録しませんでした", "Not trusted"));
        return Ok(false);
    }

    trusted.push(current);
    save(&path, &trusted)?;
    println!(
        "{}",
        t!(
            "登録しました。解除するには aizu lan forget を実行してください",
            "Trusted. To undo this, run: aizu lan forget"
        )
    );
    Ok(true)
}

pub fn status() -> Result<()> {
    let trusted = load(&require_config_path()?)?;
    match require_current() {
        Ok(current) if trusted.contains(&current) => {
            let ssid = current.ssid;
            println!(
                "{}",
                t!(
                    "現在のネットワーク: {ssid}（登録済み）",
                    "Current network: {ssid} (trusted)"
                )
            );
            println!(
                "{}",
                t!(
                    "--wait で起動すると、同じネットワークの端末からも回答できます",
                    "With --wait, other devices on this network can also answer"
                )
            );
        }
        Ok(current) => {
            let ssid = current.ssid;
            println!(
                "{}",
                t!(
                    "現在のネットワーク: {ssid}（未登録）",
                    "Current network: {ssid} (not trusted)"
                )
            );
            println!(
                "{}",
                t!(
                    "--wait で起動しても、この PC からだけ回答できます",
                    "With --wait, only this computer can answer"
                )
            );
        }
        Err(error) => {
            println!("{error:#}");
            println!(
                "{}",
                t!(
                    "--wait で起動しても、この PC からだけ回答できます",
                    "With --wait, only this computer can answer"
                )
            );
        }
    }
    if !trusted.is_empty() {
        println!("\n{}:", t!("登録したネットワーク", "Trusted networks"));
        for network in &trusted {
            let Trusted { ssid, router_mac } = network;
            println!(
                "{}",
                t!(
                    "- {ssid}（ルーター {router_mac}）",
                    "- {ssid} (router {router_mac})"
                )
            );
        }
    }
    Ok(())
}

pub fn forget(all: bool) -> Result<()> {
    let path = require_config_path()?;
    if all {
        // 中身が壊れていても消せるように、読まずに上書きする
        save(&path, &[])?;
        println!(
            "{}",
            t!("すべての登録を解除しました", "Forgot all trusted networks")
        );
        return Ok(());
    }
    let mut trusted = load(&path)?;
    let current = require_current().with_context(|| {
        t!(
            "現在のネットワークを特定できません。すべて解除するには --all を付けてください",
            "Could not identify the current network. Use --all to forget every network"
        )
    })?;
    let before = trusted.len();
    trusted.retain(|network| *network != current);
    if trusted.len() == before {
        println!(
            "{}: {}",
            t!("登録されていません", "Not a trusted network"),
            current.ssid
        );
        return Ok(());
    }
    save(&path, &trusted)?;
    println!(
        "{}: {}",
        t!("登録を解除しました", "Forgot network"),
        current.ssid
    );
    Ok(())
}

fn require_current() -> Result<Trusted> {
    if !cfg!(target_os = "macos") {
        bail!(t!(
            "ネットワークの登録は、いまのところ macOS だけで使えます",
            "Trusting networks currently works only on macOS"
        ));
    }
    let network = network::current().with_context(|| t!("現在のネットワークを特定できません。Wi-Fi につながっているか、VPN を使っていないかを確認してください", "Could not identify the current network. Check that you are on Wi-Fi and not using a VPN"))?;
    Trusted::from_network(&network).map_err(|reason| {
        anyhow::anyhow!(t!(
            "このネットワークは登録できません: {reason}",
            "This network cannot be trusted: {reason}"
        ))
    })
}

/// XDG の環境変数が指す場所。なければホームの下の `fallback`
pub(crate) fn base_directory(variable: &str, fallback: &str) -> Option<PathBuf> {
    let absolute = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    absolute(variable).or_else(|| Some(absolute("HOME")?.join(fallback)))
}

fn config_path() -> Option<PathBuf> {
    let base = base_directory("XDG_CONFIG_HOME", ".config")?;
    Some(base.join("aizu/trusted-networks.json"))
}

fn require_config_path() -> Result<PathBuf> {
    config_path().with_context(|| {
        t!(
            "設定の保存先が分かりません。HOME を設定してください",
            "No place to save settings. Set HOME"
        )
    })
}

fn load(path: &Path) -> Result<Vec<Trusted>> {
    let path_name = path.display();
    let context = || t!("{path_name} を読めません", "Could not read {path_name}");
    match fs::read(path) {
        Ok(json) => serde_json::from_slice(&json).with_context(context),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).with_context(context),
    }
}

fn save(path: &Path, trusted: &[Trusted]) -> Result<()> {
    let path_name = path.display();
    let context = || {
        t!(
            "{path_name} に保存できません",
            "Could not save to {path_name}"
        )
    };
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory).with_context(context)?;
    }
    // 途中で止まっても、壊れた登録を残さない
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_string_pretty(trusted)? + "\n").with_context(context)?;
    fs::rename(&temporary, path).with_context(context)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> Network {
        Network {
            ip: [192, 168, 0, 80].into(),
            router_mac: "0:11:22:aa:bb:cc".to_string(),
            ssid: Some("Home".to_string()),
            encrypted: true,
        }
    }

    #[test]
    fn trusts_only_the_same_encrypted_wifi() {
        let trusted = [Trusted::from_network(&home()).unwrap()];
        assert!(is_trusted(&home(), &trusted));
        assert!(!is_trusted(&home(), &[]));
        // 割り当てられるアドレスは変わってよい
        let ip = [192, 168, 0, 81].into();
        assert!(is_trusted(&Network { ip, ..home() }, &trusted));

        let others = [
            Network {
                ssid: Some("Cafe".to_string()),
                ..home()
            },
            Network {
                ssid: None,
                ..home()
            },
            Network {
                router_mac: "0:11:22:aa:bb:cd".to_string(),
                ..home()
            },
            Network {
                encrypted: false,
                ..home()
            },
            Network {
                ip: [203, 0, 113, 1].into(),
                ..home()
            },
        ];
        for other in others {
            assert!(!is_trusted(&other, &trusted), "{other:?}");
        }
    }

    #[test]
    fn saved_networks_are_read_back_and_broken_files_are_errors() {
        let directory = std::env::temp_dir().join(format!("aizu-trust-{}", std::process::id()));
        let path = directory.join("aizu/trusted-networks.json");
        assert_eq!(load(&path).unwrap(), []);
        let trusted = [Trusted::from_network(&home()).unwrap()];
        save(&path, &trusted).unwrap();
        assert_eq!(load(&path).unwrap(), trusted);
        fs::write(&path, "{").unwrap();
        assert!(load(&path).is_err());
        fs::remove_dir_all(directory).unwrap();
    }
}

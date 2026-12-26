//! いまつながっているネットワークの見分け

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
#[cfg(target_os = "macos")]
use std::{process::Command, thread, time::Duration};

/// 文書用の予約アドレス。経路を調べるためだけに使い、何も送らない
const OUTSIDE: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);

/// 外向きの通信に使っているネットワーク。どれかが変われば、別の場所に移ったとみなす
#[derive(Clone, Debug, PartialEq)]
pub struct Network {
    pub ip: Ipv4Addr,
    pub router_mac: String,
    pub ssid: Option<String>,
    /// パスワードのある Wi-Fi か
    pub encrypted: bool,
}

/// LAN に公開するアドレスと、公開を始めるときのネットワーク
pub struct Lan {
    pub ip: Ipv4Addr,
    network: Option<Network>,
    /// 登録したネットワークだから公開したか。人がその場で `--lan` で選んだときは false
    pub registered: bool,
}

impl Lan {
    /// 人が `--lan` で選んだアドレス。VPN のアドレスや macOS 以外では、ネットワークを特定できない
    pub fn chosen(ip: Ipv4Addr) -> Self {
        let network = current().filter(|network| network.ip == ip);
        Self {
            ip,
            network,
            registered: false,
        }
    }

    /// 登録済みだと確かめたネットワーク
    pub fn trusted(network: Network) -> Self {
        Self {
            ip: network.ip,
            network: Some(network),
            registered: true,
        }
    }

    /// 公開を始めたときのネットワークに、いまもつながっているか
    pub fn is_unchanged(&self) -> bool {
        match &self.network {
            Some(initial) => current().as_ref() == Some(initial),
            // 特定できないときは、アドレスの有無だけを見る
            None => UdpSocket::bind((self.ip, 0)).is_ok(),
        }
    }
}

/// 外向きの通信に使われるアドレス。UDP の connect は宛先を決めるだけで、何も送信しない
pub fn default_route_ip() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((OUTSIDE, 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    }
}

/// ルーターまで特定できたときだけ返す
#[cfg(target_os = "macos")]
pub fn current() -> Option<Network> {
    let ip = default_route_ip()?;
    let route = run("/sbin/route", &["-n", "get", &OUTSIDE.to_string()])?;
    let interface = only_value(&route, "interface:")?;
    let gateway: Ipv4Addr = only_value(&route, "gateway:")?.parse().ok()?;
    let summary = run("/usr/sbin/ipconfig", &["getsummary", interface]).unwrap_or_default();
    Some(Network {
        ip,
        router_mac: router_mac(gateway)?,
        ssid: parse_ssid(&summary),
        encrypted: is_encrypted(&summary),
    })
}

#[cfg(not(target_os = "macos"))]
pub fn current() -> Option<Network> {
    None
}

#[cfg(target_os = "macos")]
fn router_mac(gateway: Ipv4Addr) -> Option<String> {
    let look_up = || parse_mac(&run("/usr/sbin/arp", &["-n", &gateway.to_string()])?);
    look_up().or_else(|| {
        // しばらく通信がないと記録が消える。ルーターに1バイト送り、OS に調べ直させる
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
        socket.send_to(&[0], (gateway, 9)).ok()?;
        thread::sleep(Duration::from_millis(300));
        look_up()
    })
}

#[cfg(target_os = "macos")]
fn run(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// `prefix` で始まる行がちょうど1つのときだけ、その値を返す
#[cfg(any(target_os = "macos", test))]
fn only_value<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let mut found = text
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix(prefix));
    match (found.next(), found.next()) {
        (Some(value), None) => Some(value.trim()),
        _ => None,
    }
}

/// `? (192.168.0.1) at 0:11:22:aa:bb:cc on en1 ...` から MAC アドレスを読む
#[cfg(any(target_os = "macos", test))]
fn parse_mac(arp: &str) -> Option<String> {
    let mac = arp.split_once(" at ")?.1.split_whitespace().next()?;
    (mac.split(':').count() == 6).then(|| mac.to_ascii_lowercase())
}

/// `ipconfig getsummary` から Wi-Fi 名を読む。この出力には DHCP サーバーが決めた文字列も
/// 混ざるので、同じ見出しが複数あるときは偽装を疑って値なしとする
#[cfg(any(target_os = "macos", test))]
fn parse_ssid(summary: &str) -> Option<String> {
    only_value(summary, "SSID : ")
        .filter(|ssid| {
            !ssid.is_empty() && *ssid != "<redacted>" && !ssid.contains(char::is_control)
        })
        .map(str::to_string)
}

/// WEP や、パスワードなしで使える OWE は含めない
#[cfg(any(target_os = "macos", test))]
fn is_encrypted(summary: &str) -> bool {
    only_value(summary, "Security : ").is_some_and(|security| security.starts_with("WPA"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_is_read_only_when_resolved() {
        assert_eq!(
            parse_mac("? (192.168.0.1) at 0:11:22:AA:bb:cc on en1 ifscope [ethernet]").as_deref(),
            Some("0:11:22:aa:bb:cc")
        );
        for text in [
            "",
            "192.168.0.1 (192.168.0.1) -- no entry",
            "? (192.168.0.1) at (incomplete) on en1 ifscope [ethernet]",
        ] {
            assert_eq!(parse_mac(text), None, "{text}");
        }
    }

    #[test]
    fn ssid_is_ignored_when_hidden_or_ambiguous() {
        let summary = "  BSSID : <redacted>\n  SSID : My Home : 5G\n  Security : WPA3_SAE\n";
        assert_eq!(parse_ssid(summary).as_deref(), Some("My Home : 5G"));
        for text in [
            "  BSSID : x\n",
            "  SSID : <redacted>\n",
            "  SSID : Home\n  SSID : Cafe\n",
            "  SSID : Home\u{1b}[2J\n",
        ] {
            assert_eq!(parse_ssid(text), None, "{text}");
        }
    }

    #[test]
    fn only_wpa_counts_as_encrypted() {
        assert!(is_encrypted("  Security : WPA3_SAE\n"));
        assert!(is_encrypted("  Security : WPA2_PSK\n"));
        for text in [
            "",
            "  Security : NONE\n",
            "  Security : WEP\n",
            "  Security : OWE\n",
            "  Security : WPA2_PSK\n  Security : NONE\n",
        ] {
            assert!(!is_encrypted(text), "{text}");
        }
    }

    #[test]
    fn missing_address_counts_as_changed() {
        assert!(Lan::chosen(Ipv4Addr::LOCALHOST).is_unchanged());
        assert!(!Lan::chosen(Ipv4Addr::new(192, 0, 2, 5)).is_unchanged());
    }
}

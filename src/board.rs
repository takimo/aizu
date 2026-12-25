//! 台帳の一覧をブラウザで見せる。回答はそれぞれの aizu のページで受け取る

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use serde::Deserialize;

use crate::ledger;
use crate::page;
use crate::server::{self, Request, Response, Server, Site};
use crate::t;

/// LAN に見せておく時間。回答ページと違い、一覧には自然な終わりがない
pub const LAN_LIMIT: Duration = Duration::from_secs(8 * 60 * 60);

struct Board {
    html: String,
    ledger: PathBuf,
}

/// 一覧を見せ始める。止めるまで、別のスレッドで動き続ける
pub fn start(server: Server) -> Result<()> {
    let board = Board {
        html: page::build_board(server.nonce())?,
        ledger: ledger::directory()?,
    };
    server.start(Arc::new(board));
    Ok(())
}

/// 台帳の一覧を返す。回答ページのサイドパネルも同じものを使う
pub(crate) fn items(ledger: &Path, from_lan: bool) -> std::result::Result<Response, Response> {
    ledger::board_items(ledger, from_lan)
        .and_then(|items| Ok(serde_json::to_string(&items)?))
        .map(Response::json)
        .map_err(|e| Response::text("500 Internal Server Error", &format!("{e:#}")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Remove {
    id: String,
}

impl Site for Board {
    fn respond(&self, request: Request) -> std::result::Result<Response, Response> {
        match request.target() {
            ("GET", None) => Ok(Response::html(self.html.clone())),
            ("GET", Some("items")) => items(&self.ledger, request.from_lan),
            ("POST", Some("remove")) => {
                let removed = serde_json::from_slice::<Remove>(&request.read_json()?)
                    .is_ok_and(|remove| ledger::remove_ended(&self.ledger, &remove.id));
                if removed {
                    Ok(Response::text("200 OK", &t!("外しました", "Removed")))
                } else {
                    Err(server::not_found())
                }
            }
            _ => Err(server::not_found()),
        }
    }

    fn lan_closed(&self, reason: &str) {
        eprintln!(
            "{}",
            t!(
                "{reason}ため、LAN への公開を終了しました。この PC からは引き続き見られます",
                "Stopped showing the list on the LAN, because {reason}. You can still see it on this computer"
            )
        );
    }
}

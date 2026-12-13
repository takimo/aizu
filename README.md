# aizu

Your signal to continue.

Named after the Japanese word 合図 (*aizu*), meaning a signal or cue.

> AIが説明し、人が合図する。

aizu は、Markdown ファイルをブラウザで表示し、選択したテキストにコメントを付けられる CLI レビューツールです。
付けたコメントは、AI エージェント向けの指示プロンプトとしてまとめてコピーできます。

## 特徴

- テキストを選択してコメント追加・編集・削除
- シンタックスハイライト（highlight.js）
- Mermaid ダイアグラム描画（コード/プレビュー切り替え対応）
- コメントをファイルパス付きのプロンプトとしてワンクリックコピー
- サーバー不要の単独 HTML ファイルとして生成

## インストール

[Rust](https://www.rust-lang.org/tools/install) が必要です。

```bash
cargo install --git https://github.com/takimo/aizu
```

> [!WARNING]
> crates.io にある `aizu` は、このプロジェクトとは無関係の別パッケージです。
> `cargo install aizu` ではこのツールは入りません。

### ソースからビルド

```bash
git clone https://github.com/takimo/aizu
cd aizu
cargo install --path .
```

### 旧名 kouetsu からの移行

このツールは以前 `kouetsu` という名前でした。オプションと操作方法は変わっていません。
設定ファイルや保存データはないため、移行作業は旧コマンドの削除だけです。

```bash
cargo uninstall kouetsu
```

出力先を省略したときのファイル名は `kouetsu_<名前>.html` から `aizu_<名前>.html` に変わりました。
このファイル名を参照しているスクリプトがあれば書き換えてください。

## 使い方

```bash
# 一時ディレクトリに HTML を生成してブラウザで開く
aizu document.md

# 出力先を指定する
aizu document.md -o ./
aizu document.md -o review.html

# ブラウザを開かずに生成だけ行う
aizu document.md --no-open
```

ブラウザが開いたら、テキストを選択して「コメントを追加」ボタンからコメントを付けられます。
すべてのコメントを付け終わったら「プロンプトをコピー」ボタンで以下の形式の指示文がコピーされます。

```
以下のファイルを確認し、指摘をもとに修正してください。

ファイル: /path/to/document.md

---

[Line 3] "対象テキスト"
→ コメント内容
```

コメントは開いているページの中だけにあります。ページを閉じたり再読み込みしたりすると消えるので、その前にコピーしてください。

## 今後の構想（未実装）

AI エージェントが説明資料と選択肢を提示し、人がブラウザで選んだ回答を受け取って作業を再開できる仕組みを検討しています。
**現在のバージョンでは利用できません。** 設計案は [docs/design/wait-for-signal.md](docs/design/wait-for-signal.md) にあります。

## ライセンス

MIT — ただし以下のサードパーティライブラリを含みます。

- [highlight.js](https://github.com/highlightjs/highlight.js) — BSD 3-Clause
- [mermaid](https://github.com/mermaid-js/mermaid) — MIT

詳細は [vendor/LICENSES.md](vendor/LICENSES.md) を参照してください。

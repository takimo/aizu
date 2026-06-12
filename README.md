# kouetsu（校閲）

Markdownファイルをブラウザで表示し、テキストを選択してコメントを付けることができるCLIレビューツールです。
付けたコメントはまとめてAIエージェント向けの指示プロンプトとしてコピーできます。

## 特徴

- テキストを選択してコメント追加・編集・削除
- シンタックスハイライト（highlight.js）
- Mermaidダイアグラム描画（コード/プレビュー切り替え対応）
- コメントをファイルパス付きのプロンプトとしてワンクリックコピー
- サーバー不要の単独HTMLファイルとして生成

## インストール

### cargo install（推奨）

```bash
cargo install kouetsu
```

### ソースからビルド

```bash
git clone https://github.com/takimo/kouetsu
cd kouetsu
cargo install --path .
```

## 使い方

```bash
# /tmp に HTML を生成してブラウザで開く
kouetsu document.md

# 出力先を指定する
kouetsu document.md -o ./
kouetsu document.md -o review.html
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

## ライセンス

MIT — ただし以下のサードパーティライブラリを含みます。

- [highlight.js](https://github.com/highlightjs/highlight.js) — BSD 3-Clause
- [mermaid](https://github.com/mermaid-js/mermaid) — MIT

詳細は [vendor/LICENSES.md](vendor/LICENSES.md) を参照してください。

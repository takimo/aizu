# マークダウン描画テスト

## 見出し

# H1見出し
## H2見出し
### H3見出し
#### H4見出し
##### H5見出し
###### H6見出し

---

## テキスト装飾

**太字** と *イタリック* と ~~取り消し線~~ と`インラインコード`

**太字の中に *イタリック* 混在**

---

## リスト

### 番号なし

- 項目A
  - ネスト1
    - ネスト2
- 項目B
- 項目C

### 番号あり

1. 最初
2. 次
3. 最後

### タスクリスト

- [x] 完了済み
- [ ] 未完了
- [x] これも完了

---

## コードブロック

### 言語指定なし

```
plain text code block
no syntax highlighting
```

### Rust

```rust
fn greet(name: &str) -> String {
    format!("Hello, {}!", name)
}

fn main() {
    println!("{}", greet("world"));
}
```

### TypeScript

```typescript
interface User {
  id: number;
  name: string;
}

const greet = (user: User): string => `Hello, ${user.name}!`;
```

### SQL

```sql
SELECT u.name, COUNT(o.id) AS order_count
FROM users u
LEFT JOIN orders o ON o.user_id = u.id
WHERE u.created_at > '2024-01-01'
GROUP BY u.id
ORDER BY order_count DESC;
```

### Shell

```bash
kouetsu document.md -o ./output/
```

---

## Mermaid

### フローチャート

```mermaid
flowchart TD
    A[開始] --> B{条件分岐}
    B -->|Yes| C[処理A]
    B -->|No| D[処理B]
    C --> E[終了]
    D --> E
```

### シーケンス図

```mermaid
sequenceDiagram
    participant User
    participant CLI
    participant Browser

    User->>CLI: kouetsu doc.md
    CLI->>CLI: マークダウン変換
    CLI->>Browser: HTML生成・起動
    Browser-->>User: レビュー画面表示
```

### ER図

```mermaid
erDiagram
    USER {
        int id
        string name
        string email
    }
    ORDER {
        int id
        int user_id
        datetime created_at
    }
    USER ||--o{ ORDER : "has"
```

---

## テーブル

| 言語 | 用途 | 難易度 |
|------|------|--------|
| Rust | システム | 高 |
| TypeScript | フロントエンド | 中 |
| Python | スクリプト | 低 |

### 左寄せ・中央・右寄せ

| 左寄せ | 中央寄せ | 右寄せ |
|:-------|:--------:|-------:|
| aaa    | bbb      | ccc    |
| ddd    | eee      | fff    |

---

## 引用

> 単純な引用文です。

> 複数行の引用文です。
> 二行目もここに続きます。

> **ネストした引用**
>
> > さらにネスト

---

## リンクと画像

[GitHub](https://github.com)

![代替テキスト](https://via.placeholder.com/150)

---

## 水平線

---

***

___

---

## HTMLエンティティ・特殊文字

`&amp;` `&lt;` `&gt;` `&quot;`

記号: © ® ™ → ← ↑ ↓

---

## 長い段落

Lorem ipsum dolor sit amet, consectetur adipiscing elit. Sed do eiusmod tempor incididunt ut labore et dolore magna aliqua. Ut enim ad minim veniam, quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea commodo consequat.

日本語の長文テスト。マークダウンで書かれたドキュメントをHTMLで表示し、Wordの校閲機能のように指摘箇所を選択してコメントを添えることができます。最終的にコピーボタンを押すとagentに渡せる指示プロンプトが生成されます。

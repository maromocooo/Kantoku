# Security Policy

[日本語は下にあります](#日本語)

## Reporting a vulnerability

Please report security problems privately. Do not open a public issue, pull request or discussion for them.

Use GitHub's private vulnerability reporting:

1. Open the **Security** tab of this repository.
2. Click **Report a vulnerability**.
3. Fill in the form and submit it.

Direct link: https://github.com/maromocooo/Kantoku/security/advisories/new

It helps to include:

- what you found, and what an attacker could do with it
- steps to reproduce: the commands, a minimal script or repository, and the expected and actual result
- the commit you tested and your OS
- a fix or a workaround, if you have one in mind

Please do not put real secrets or other people's personal data in a report.

## What to expect

Kantoku is maintained by one person, so there is no guaranteed response time. Reports are read and answered through the advisory you opened. A confirmed problem is fixed on the latest development commit, and the advisory is published after the fix.

## Supported versions

Kantoku has no tagged releases yet. Only the latest development commit receives fixes.

## Scope

Examples of what is in scope:

- the watcher and the fix loop (`kantoku watch`, `kantoku fix`), which run rerun scripts and coding agents
- the daemon (`kantoku daemon`) and its local state and log files
- notifications, and the desktop app (macOS)

Kantoku runs the rerun scripts stored in the repository it watches, and starts coding agents there, with your user's permissions. Treat a repository you watch as code you run.

## Known limitations

- **The agent mark stops accidents, not a determined agent.** Kantoku marks the developer agent's process (environment variable `DAIHON_AGENT`), and Daihon refuses human records (`daihon check`, `daihon approve`, the page's record buttons) from a marked environment. Human records are also noted in a log inside the git directory, so the fix loop can tell a person's record from a rewritten state file. An agent that deliberately removes the mark, writes that log itself, or sends a record to a page a person is serving can still make a record that looks human. A stronger form (signing human records with a key the agent cannot read, or running the agent without write access to the state) is not built yet.

## 日本語

### 脆弱性の知らせ方

セキュリティの問題は、公開の Issue・pull request・Discussion には書かず、非公開で知らせてください。

GitHub の Private vulnerability reporting を使います。

1. このリポジトリの **Security** タブを開く。
2. **Report a vulnerability** を押す。
3. フォームに書いて送る。

直接のリンク: https://github.com/maromocooo/Kantoku/security/advisories/new

書いてあると助かること:

- 何を見つけたか。攻撃する人に何ができるか
- 再現の手順（打ったコマンド、最小のスクリプトやリポジトリ、期待した結果と実際の結果）
- 試した commit と OS
- 直し方や回避策の案（あれば）

本物の鍵や、ほかの人の個人の情報は、知らせの中に書かないでください。

### 知らせたあと

Kantoku は 1 人で保守しているので、返事までの時間は約束できません。やり取りは、開いてもらったアドバイザリの中で行います。確かめられた問題は、開発中の最新の commit で直し、直したあとにアドバイザリを公開します。

### 直す対象の版

Kantoku には、まだ版のタグがありません。直すのは、開発中の最新の commit だけです。

### 対象の例

- 見張りと修正ループ（`kantoku watch`・`kantoku fix`）。再実行用スクリプトとコーディングエージェントを動かす
- デーモン（`kantoku daemon`）と、その手元の状態とログのファイル
- 通知と、デスクトップのアプリ（macOS）

Kantoku は、見張るリポジトリに置かれた再実行用スクリプトを実行し、そこでコーディングエージェントを起動します。どちらも、あなたの利用者の権限で動きます。見張るリポジトリは、自分で実行するコードと同じに扱ってください。

### 分かっている限界

- **エージェントの目印は、うっかりを止める仕組みで、わざと逃れる開発役は止められません。** Kantoku は開発役のプロセスに目印（環境変数 `DAIHON_AGENT`）を付け、Daihon は目印のある環境からの人の記録（`daihon check`・`daihon approve`・ページの記録のボタン）を断ります。人の記録は git の管理フォルダの中の控えにも残り、修正ループは、人の記録と、状態のファイルの書き換えを見分けます。ただ、目印をわざと外す、控えを自分で書く、人が出しているページに記録を送る、といったことをする開発役は、人の記録に見えるものを作れます。強い形（開発役が読めない鍵で人の記録に署名する、開発役を状態に書けない権限で動かす）は、まだ作っていません。

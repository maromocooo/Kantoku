---
id: session-start
---

## 概要
作業を始めるときに名前をつけてセッションを作り、あとで一覧から見つけられるようにする。
どのセッションが新しいかも一覧で分かるようにする。

## 要件
- r1: 名前を 1 つ渡すだけでセッションを作れる
- r2: 作ったセッションは一覧に名前で出る
- r3: 一覧でどれが新しいか分かる

## ステップ

### Step 1: セッションを作って一覧に出す
- [auto] s1-c1: 空の `SAMPLE_CLI_HOME` で `sample-cli init demo` を実行する → 終了コード 0 で `initialized session: demo` と出る
  - covers: r1
- [auto] s1-c2: 続けて `sample-cli list` を実行する → 出力の行に `demo` がある
  - covers: r2
- [auto] s1-c3: `sample-cli init older` のあと `sample-cli init newer` を実行し、`sample-cli list` を実行する → 各行に作成日時が出て、`newer` が `older` より上に並ぶ
  - covers: r3

### Step 2: 同じ名前では作らない
- [auto] s2-c1: `sample-cli init demo` をもう一度実行する → 終了コード 1 で `already exists: demo` と出て、元のセッションの中身は変わらない
  - covers: r1

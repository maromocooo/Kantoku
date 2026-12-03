---
id: session-handoff
hosts:
  - desk
  - laptop
---

## 概要
片方のマシンで作業していたセッションを、もう片方のマシンへ引き継ぎ、そこで同じ状態から再開する。
2 台のあいだで自動で同期されるのは git のリポジトリだけ、という前提で成り立たせる。

## 要件
- r1: 引き継ぎ先のマシンの名前を指定して引き継げる
- r2: 引き継いだ記録は、git のリポジトリを通して引き継ぎ先に届く
- r3: 引き継ぎ先で再開すると、引き継ぎ元での状態が戻る

## ステップ

### Step 1: 引き継ぎを記録する
- [auto] s1-c1: `sample-cli init demo` のあと `sample-cli handoff demo --target laptop` を実行する → 終了コード 0 で `handed off: demo -> laptop` と出る
  - covers: r1
- [auto] s1-c2: 続けて `sample-cli status demo` を実行する → 出力に `target: laptop` がある
  - covers: r1

### Step 2: 引き継ぎ先で再開する
- [auto] s2-c1: 引き継ぎ元で引き継ぎを記録して push し、もう 1 台で pull してから `sample-cli resume demo` を実行する → 終了コード 0 で `resumed demo on target: laptop` と出る
  - covers: r2, r3
- [manual:feel] s2-c2: ノート PC で pull してから `sample-cli resume demo` を実行する → 待たされたと感じずに、引き継ぎ元での作業ディレクトリと状態が出る
  - covers: r3
  - title: ノート PC で再開したとき、待たされずに元の状態が戻るか

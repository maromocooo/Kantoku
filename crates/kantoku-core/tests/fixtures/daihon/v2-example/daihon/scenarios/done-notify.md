---
id: done-notify
---

## 概要
時間のかかるコマンドをセッションにひもづけて走らせ、終わったらデスクトップの通知で知る。
ほかの作業をしていても、終わったことと成否が分かるようにする。

## 要件
- r1: コマンドが終わったら、成否と一緒に通知が出る
- r2: 通知の許可がないときは、黙って失敗せずに端末へ理由を出す

## ステップ

### Step 1: 初めて通知を出す
- [manual:os-dialog] [foundation] s1-c1: 通知を許可していない状態で `sample-cli watch demo -- sleep 1` を実行し、出てきた OS の確認で許可する → 「demo が終わりました」の通知が出る
  - covers: r1
  - title: 初めての通知を OS の確認で許可すると、終わりの通知が出るか
- [auto] s1-c2: `SAMPLE_CLI_NOTIFY=file` をつけて `sample-cli watch demo -- sleep 1` を実行する → 通知の記録ファイルに `demo が終わりました` が 1 行増える
  - covers: r1
- [auto] s1-c3: `SAMPLE_CLI_NOTIFY=denied` をつけて `sample-cli watch demo -- true` を実行する → 終了コード 0 のまま、標準エラーに `通知の許可がありません` と出る
  - covers: r2

### Step 2: 失敗も通知で分かる
- [auto] s2-c1: `SAMPLE_CLI_NOTIFY=file` をつけて `sample-cli watch demo -- false` を実行する → 通知の記録ファイルに `demo が失敗しました（終了コード 1）` が 1 行増える
  - covers: r1
- [manual:visual] s2-c2: 実機で `sample-cli watch demo -- false` を実行し、通知センターを開く → 題名に `demo`、本文に「失敗」と終了コードが、読める大きさで出ている
  - covers: r1
  - title: 失敗の通知が、読める大きさで出るか

---
id: onboarding
title: alpha の利用者が初回起動から SQLite 永続記憶つきでチャットできる
priority: P0
status: failed
last_checked_at: 2026-11-25T10:00:00+09:00
last_checked_by: codex
notified_pass_at: null
tags:
  - e2e
  - memory
---

## 概要
アプリを起動し、俯瞰エージェントとチャットする。会話は SQLite に保存され、ト書きの条件も守られる。

## ステップ

### Step 1: 起動
- status: passed

- [x] [auto] s1-c1: アプリがビルド・起動できる

### Step 2: チャット送受信
- status: failed
- failed_check: s2-c1

- [!] [auto] s2-c1: チャット入力から俯瞰エージェントへ送信し応答を受け取れる
  - reason: 応答が返らずタイムアウトした
- [ ] [manual] s2-c2: 実機で自然に会話できる

### Step 3: 記憶の再利用
- status: pending

- [ ] [auto] s3-c1: 再起動後に過去の会話を参照できる

---
daihon: 2
project: sample-cli
title: 試験台 CLI
---

# 試験台 CLI

Daihon v2 の見本のための架空のプロダクト。`examples/sample-project/` の sample-cli を広げたもの。

## 目的
ターミナルで作業セッションを作り、別のマシンへ引き継いで続きから再開できるようにする小さな CLI。
長い作業が終わったことを知らせ、ショートカット 1 つで直前の作業に戻れるようにする。

## 対象
- 個人で開発をしていて、ターミナルで作業する人（`personas/` を参照）

## 環境
- macOS と Linux のターミナル
- セッションの記録は `SAMPLE_CLI_HOME`（既定は `.sample-cli-state/`）に JSON で置く

## 対象外
- クラウドへの同期や、アカウントの登録が要る機能

## 制約
- 外部のサービスにデータを送らない

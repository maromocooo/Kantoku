# シナリオ一覧

試験台 CLI で、ペルソナが何をするかを 1 行ずつ並べる。詳細（要件と手順）は着手が近いものだけ `scenarios/<id>.md` に書く。

## シナリオ

### セッション
- `session-start` [P0] @solo-dev: 作業セッションを作り、一覧で確かめる
- `session-handoff` [P0] @two-machine-dev: 別のマシン向けにセッションを引き継ぎ、そのマシンで続きから再開する
  - risk: multi-machine
  - after: session-start
- `session-archive` [P3] @solo-dev @two-machine-dev: 終わったセッションを片づけて、一覧を短く保つ
  - after: session-start

### 知らせと呼び出し
- `done-notify` [P1] @solo-dev: 長い作業が終わったら、デスクトップの通知で知る
  - risk: os-permission
  - after: spike:notify-permission
- `hotkey-resume` [P2] @solo-dev: キーボードショートカット 1 つで、直前のセッションの状態を呼び出す
  - risk: input-device, os-permission, no-prior-art
  - after: spike:global-hotkey
  - tags: experimental

## 見送り
- `cloud-sync` [P2] @two-machine-dev: セッションをクラウドに同期して、どのマシンからでも開く
  - reason: アカウントの登録と外部サービスへの送信が要り、spec.md の制約に反する。2 台のあいだは session-handoff で足りる
- `session-share-link`: セッションを他の人に URL で共有する
  - reason: どのペルソナも他の人と作業を分けない。使う人が出てきたらペルソナから足す
